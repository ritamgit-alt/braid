//! What becomes of a parallel region: whether it is split, and how the pieces come together again.
//!
//! A region runs on the main thread alone at first. Most are over in no time, and then nothing else happens. If
//! it takes longer, the machine forks, and the copies and the program share what is left of it. In the end the
//! program has everyone's changes in its memory, just as if threads had made them.
//!
//! This may go wrong at any point: a copy is lost for good, two copies change the same byte, or the region does
//! something that can't be done apart, like waiting for the other threads in its middle. Then the memory is set
//! back to where it was split, and what was left of the region runs with the threads of the program's own OpenMP
//! library in this one machine, as it would have without Braid. So the result is right either way.

use crate::heap::{self, Blocks, BRAID, LATER, MARK, MEMBER, PROGRAM, RESTS, TEAM, WHO};
use crate::home::{Home, Who};
use crate::hub::{hub, Board, Done, Piece, Rope};
use crate::jump::{call, leave, Body};
use crate::sys;
use crate::world::{largest_atomic, World};
use braid::Patch;
use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::os::fd::{AsRawFd, FromRawFd};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Who answers when the program calls its OpenMP library.
static MODE: AtomicU8 = AtomicU8::new(REAL);
/// The library itself.
const REAL: u8 = 0;
/// This, while the program tries how long the region takes.
const ALONE: u8 = 1;
/// This, in the program and in every copy, once it is split.
const SPLIT: u8 = 2;

/// How long a region is tried.
const TRY: Duration = Duration::from_millis(300);
/// How often in a row a copy that is lost is made again.
const AGAIN: u32 = 2;

/// How many machines a region is split into. 0 if Braid does nothing here.
static COPIES: AtomicU32 = AtomicU32::new(0);
/// How many threads the program is told that there are.
static THREADS: AtomicU32 = AtomicU32::new(0);

/// The turns of a loop that are left. Its numbers can be signed or not: they wrap around either way.
#[derive(Clone, Copy, Debug)]
pub struct Loop {
    pub start: u64,
    pub end: u64,
    pub step: u64,
    /// The smallest piece the program wants, in turns.
    pub chunk: u64,
    pub count: u64,
}

impl Loop {
    /// From `start` to before `end`, for a program that counts with signs.
    pub fn new(start: i64, end: i64, step: i64, chunk: i64) -> Loop {
        let any = if step > 0 { start < end } else { start > end };
        let count = if any { (end.abs_diff(start) - 1) / step.unsigned_abs().max(1) + 1 } else { 0 };
        Loop { start: start as u64, end: end as u64, step: step as u64, chunk: chunk.max(1) as u64, count }
    }

    /// The same for one that counts without. If it goes down, so does the step.
    pub fn unsigned(up: bool, start: u64, end: u64, step: u64, chunk: u64) -> Loop {
        let (any, by) = if up { (start < end, step) } else { (start > end, step.wrapping_neg()) };
        let count = if any { (end.abs_diff(start) - 1) / by.max(1) + 1 } else { 0 };
        Loop { start, end, step, chunk: chunk.max(1), count }
    }

    /// Where these turns start and end, as the program counts.
    fn place(&self, (from, to): Piece) -> Piece {
        let at = |turn: u64| self.start.wrapping_add(self.step.wrapping_mul(turn));
        (at(from), if to == self.count { self.end } else { at(to) })
    }

    fn after(&self, turns: u64) -> Loop {
        Loop { start: self.place((turns, turns)).0, count: self.count - turns, ..*self }
    }
}

/// What is known of a region from before, by the address of its code.
#[derive(Default)]
struct Known {
    /// Why it can't be split.
    never: Option<String>,
    /// Whether that was said.
    said: bool,
    /// It was over so soon that it isn't worth a try.
    quick: bool,
}

/// What is left of a region, to be shared.
#[derive(Clone, Copy)]
enum Rest {
    /// Turns of its only loop. In it the program is `thread`, and after it all the others up to `end`, for which
    /// nothing is left.
    Loop { turns: Loop, thread: u32, end: u32 },
    /// Threads, from this one to before that one. Each does its whole part, and none needs another.
    Threads(u32, u32),
}

impl Rest {
    fn count(&self) -> u64 {
        match self {
            Rest::Loop { turns, .. } => turns.count / turns.chunk + u64::from(turns.count % turns.chunk != 0),
            Rest::Threads(from, to) => u64::from(to - from),
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum Member {
    Nobody,
    Program { home: Home, made: Vec<u32> },
    Copy { rope: Rope, number: u32, changed: Option<Patch> },
}

struct State {
    world: Option<World>,
    known: HashMap<usize, Known>,
    /// The loop of this region, and how far it is.
    turns: Option<Loop>,
    at: u64,
    since: Instant,
    /// The numbers the program's code gets when it asks: which thread this is, and of how many.
    me: u32,
    threads: u32,
    member: Member,
    /// Whether the region is nothing but its loop, so that it is in it from the start.
    only: bool,
    /// Whether this thread is in its loop, or behind it.
    entered: bool,
    /// Whether the region can be left in the middle, as the memory can be set back.
    safe: bool,
    /// All of the loop is done. What comes now is done in turns, so there is nothing to wait for.
    last: bool,
    why: String,
}

struct Main(UnsafeCell<Option<State>>);
/// Used by the main thread alone.
unsafe impl Sync for Main {}
static STATE: Main = Main(UnsafeCell::new(None));

fn state() -> &'static mut State {
    unsafe { &mut *STATE.0.get() }.get_or_insert_with(|| State {
        world: None,
        known: HashMap::new(),
        turns: None,
        at: 0,
        since: Instant::now(),
        me: 0,
        threads: 1,
        member: Member::Nobody,
        only: false,
        entered: false,
        safe: false,
        last: false,
        why: String::new(),
    })
}

fn number(name: &str) -> Option<u32> {
    std::env::var(name).ok()?.trim().parse().ok()
}

/// Called before the program begins.
pub fn begin() {
    let copies = number("BRAID_TEAM").unwrap_or(0).min(heap::PLACES as u32);
    if copies < 2 || !heap::reserve() {
        return;
    }
    THREADS.store(number("BRAID_THREADS").unwrap_or(4 * copies).max(copies), Relaxed);
    COPIES.store(copies, Relaxed);
}

/// From now on the program does as it likes with threads of its own, and Braid keeps out.
pub fn keep_out() {
    COPIES.store(0, Relaxed);
}

pub fn threads() -> Option<u32> {
    (COPIES.load(Relaxed) > 0).then(|| THREADS.load(Relaxed))
}

pub fn set_threads(count: u32) {
    if COPIES.load(Relaxed) > 0 && count > 0 {
        THREADS.store(count, Relaxed);
    }
}

pub fn is_real() -> bool {
    MODE.load(Relaxed) == REAL
}

/// Which thread this is, and of how many, while the region is not left to the real library.
pub fn place() -> (u32, u32) {
    (state().me, state().threads)
}

fn say(text: &str) {
    eprintln!("braid: {text}");
}

fn chat(text: impl FnOnce() -> String) {
    if std::env::var_os("BRAID_LOG").is_some() {
        say(&text());
    }
}

fn name(body: Body) -> String {
    let (file, name) = sys::symbol(body as usize);
    let file = file.rsplit('/').next().unwrap_or("?").to_owned();
    name.unwrap_or_else(|| format!("{file}, region at {:#x}", body as usize))
}

/// The least time a region has to have left to be split.
fn least() -> Duration {
    let said = std::env::var("BRAID_LEAST").ok().and_then(|text| text.parse().ok());
    said.map_or(Duration::from_secs(3), Duration::from_secs_f64)
}

fn try_it(body: Body) -> bool {
    if COPIES.load(Relaxed) < 2 || !is_real() || unsafe { sys::pthread_self() } as usize != heap::MAIN.load(Relaxed) {
        return false;
    }
    // A region inside of one that runs with threads is theirs.
    if unsafe { crate::real!(omp_in_parallel: fn() -> c_int)() } != 0 {
        return false;
    }
    state().known.get(&(body as usize)).map_or(true, |known| known.never.is_none() && !known.quick)
}

/// Remembers that a region can't be split.
fn never(body: Body, why: String) {
    state().known.entry(body as usize).or_default().never = Some(why);
}

/// Leaves it to the real library, and sees if it takes long enough to try it next time. If it does and can't be
/// split, it is time to say why.
fn leave_it(body: Body, real: impl FnOnce()) {
    let start = Instant::now();
    real();
    if COPIES.load(Relaxed) > 0 && is_real() && unsafe { sys::pthread_self() } as usize == heap::MAIN.load(Relaxed) {
        let known = state().known.entry(body as usize).or_default();
        // With a thread on each processor. If they were fewer it was less, and the next try finds out.
        let processors = unsafe { crate::real!(omp_get_num_procs: fn() -> c_int)() };
        known.quick = least() > start.elapsed() * processors.max(1) as u32;
        if let (false, false, Some(why)) = (known.quick, known.said, &known.never) {
            say(&format!("{} runs in one machine: {why}", name(body)));
            known.said = true;
        }
    }
}

/// `parallel for` with a loop whose pieces are handed out. `real` runs what is left of the loop with threads.
pub unsafe fn parallel_loop(
    body: Body, data: *mut c_void, asked: u32, turns: Loop, caller: usize, real: impl FnOnce(Loop),
) {
    if !try_it(body) {
        return leave_it(body, || real(turns));
    }
    let state = state();
    let threads = if asked > 0 { asked } else { THREADS.load(Relaxed) };
    (state.turns, state.at, state.since) = (Some(turns), 0, Instant::now());
    (state.me, state.threads, state.last) = (0, threads, false);
    (state.only, state.entered, state.safe) = (true, true, false);
    state.why.clear();
    MODE.store(ALONE, Relaxed);
    // As thread 0, which happens to be the first and to stop early. Its part is then done, sums and all.
    body(data);
    MODE.store(REAL, Relaxed);
    let state = self::state();
    let (took, rest) = (state.since.elapsed(), turns.after(state.at));
    if rest.count == 0 {
        state.known.entry(body as usize).or_default().quick = took < TRY / 2;
        return;
    }
    if !state.why.is_empty() {
        never(body, state.why.clone());
        return leave_it(body, || real(rest));
    }
    let left = took.mul_f64(rest.count as f64 / state.at as f64);
    if left < least() {
        return real(rest);
    }
    let copies = COPIES.load(Relaxed).min(threads);
    chat(|| format!("{} would take {:.1} s more alone", name(body), left.as_secs_f64()));
    if copies < 2 || !split(body, data, Rest::Loop { turns: rest, thread: 0, end: 1 }, copies, caller) {
        leave_it(body, || real(rest));
    }
}

/// Any other parallel region. The compiler shares out the loops in it by the number of each thread, or asks for
/// pieces of a loop. `real` runs all of it with threads.
pub unsafe fn parallel(body: Body, data: *mut c_void, asked: u32, caller: usize, real: impl FnOnce()) {
    if !try_it(body) {
        return leave_it(body, real);
    }
    let threads = if asked > 0 { asked } else { THREADS.load(Relaxed) };
    if threads < 3 {
        return leave_it(body, real);
    }
    WHO.store(BRAID, Relaxed);
    state().only = false;
    let tried = try_first(body, data, threads, caller);
    let left = match tried {
        Ok(Some((rest, undo))) => {
            let copies = COPIES.load(Relaxed).min(threads - 1);
            let good = split(body, data, rest, copies, caller);
            WHO.store(BRAID, Relaxed);
            let done = undo.close(good);
            WHO.store(PROGRAM, Relaxed);
            if let Err(why) = done {
                say(&format!("{} can't go on, as its memory can't be set back: {why}", name(body)));
                sys::_exit(70);
            }
            !good
        }
        Ok(None) => false,
        Err(why) => {
            WHO.store(PROGRAM, Relaxed);
            if let Some(why) = why {
                never(body, why);
            }
            true
        }
    };
    WHO.store(PROGRAM, Relaxed);
    if left {
        leave_it(body, real);
    }
}

/// Runs the first thread's part. If much is left, it says what, and how to undo that part. Otherwise either all is
/// done, or nothing has happened and it says why, if that is for good.
unsafe fn try_first(
    body: Body, data: *mut c_void, threads: u32, caller: usize,
) -> Result<Option<(Rest, Undo)>, Option<String>> {
    let state = state();
    if state.world.is_none() {
        state.world = Some(World::new()?);
    }
    state.world.as_mut().unwrap().settle(caller)?;
    let mut undo = Undo::open();
    (state.turns, state.at, state.since) = (None, 0, Instant::now());
    (state.me, state.threads, state.last) = (0, threads, false);
    state.why.clear();
    let mut good = work(body, data, ALONE, 0);
    let state = self::state();
    let took = state.since.elapsed();
    let copies = COPIES.load(Relaxed).min(threads - 1);
    let (rest, left) = match state.turns.map(|turns| (turns, turns.after(state.at))) {
        Some((_, turns)) if turns.count > 0 => {
            let left = took.mul_f64(turns.count as f64 / state.at.max(1) as f64);
            (Rest::Loop { turns, thread: copies, end: threads }, left)
        }
        // The loop is done, so there is little left for the others.
        Some(_) => (Rest::Threads(1, threads), Duration::ZERO),
        None => (Rest::Threads(1, threads), took * (threads - 1)),
    };
    if good && left >= least() {
        chat(|| format!("{} would take {:.1} s more alone", name(body), left.as_secs_f64()));
        undo.back = Some(state.world.as_ref().unwrap().way_back()?);
        return Ok(Some((rest, undo)));
    }
    // So little that threads would not help.
    if good && left < TRY / 6 {
        for thread in 1..threads {
            self::state().me = thread;
            good = good && work(body, data, ALONE, 0);
        }
        if good {
            self::state().known.entry(body as usize).or_default().quick = true;
            undo.close(true)?;
            return Ok(None);
        }
    }
    let why = self::state().why.clone();
    undo.close(false)?;
    Err((!good).then_some(why))
}

/// How the program's memory gets back to where it was when this was opened. Until it is closed the C library's
/// malloc rests.
struct Undo {
    before: Blocks,
    mark: usize,
    /// What the program wanted to free before.
    later: Vec<usize>,
    /// If the base was taken anew since: what leads from there to the one before.
    back: Option<Patch>,
}

impl Undo {
    fn open() -> Undo {
        let before = TEAM[0].with(|blocks| *blocks);
        RESTS.store(true, Relaxed);
        let mark = MARK.swap(before.used, Relaxed);
        Undo { before, mark, later: std::mem::take(&mut *LATER.lock().unwrap()), back: None }
    }

    /// The memory stays as it is now if all went well, and becomes what it was if not.
    fn close(mut self, good: bool) -> Result<(), String> {
        let new = std::mem::replace(&mut *LATER.lock().unwrap(), std::mem::take(&mut self.later));
        MARK.store(self.mark, Relaxed);
        // The first one that was opened is the last one to be closed.
        RESTS.store(self.mark != 0, Relaxed);
        if good {
            if self.mark == 0 {
                heap::catch_up(new);
            } else {
                LATER.lock().unwrap().extend(new);
            }
            return Ok(());
        }
        TEAM[0].with(|blocks| *blocks = self.before);
        let world = state().world.as_mut().unwrap();
        world.undo()?;
        if let Some(back) = self.back {
            if !world.fits(&back) {
                return Err("some of it is not there any more".into());
            }
            world.apply(&back);
        }
        Ok(())
    }
}

/// A loop in a region begins for this thread. Its first piece, if there is any.
pub unsafe fn enter(turns: Loop) -> Option<Piece> {
    let state = state();
    if !state.last {
        let more = state.entered;
        state.entered = true;
        match state.turns {
            _ if more => stop_or_note("more than one loop"),
            None if MODE.load(Relaxed) == ALONE && state.me == 0 => state.turns = Some(turns),
            None => stop_or_note("a loop that only some threads have"),
            Some(_) => {}
        }
    }
    next()
}

/// The next piece of the region's loop, or None once there is no more for this thread.
pub unsafe fn next() -> Option<Piece> {
    let state = state();
    let turns = state.turns?;
    if MODE.load(Relaxed) == ALONE {
        if state.at == turns.count || (state.at > 0 && state.since.elapsed() >= TRY) {
            state.last = true;
            return None;
        }
        let piece = (state.at, turns.count.min(state.at + turns.chunk));
        state.at = piece.1;
        return Some(turns.place(piece));
    }
    if state.last {
        return None;
    }
    let who = WHO.swap(BRAID, Relaxed);
    let piece = state.take();
    WHO.store(who, Relaxed);
    match piece {
        Ok(piece) => {
            piece.map(|(from, to)| turns.place((from * turns.chunk, turns.count.min(to * turns.chunk))))
        }
        Err(why) => give_up(why),
    }
}

/// The region does something for which its threads need each other.
pub unsafe fn together(what: &str) {
    let state = state();
    if !state.last {
        stop_or_note(what);
    }
}

/// One thread alone can do it, but copies can't.
unsafe fn stop_or_note(what: &str) {
    let state = state();
    let why = format!("it uses {what}");
    if MODE.load(Relaxed) == SPLIT || state.safe {
        give_up(why);
    }
    if state.why.is_empty() {
        state.why = why;
    }
}

/// The same for what can't be done in the end either.
pub unsafe fn never_apart(what: &str) {
    // Only the program has everyone's changes there.
    state().last &= matches!(state().member, Member::Program { .. });
    together(what);
}

unsafe fn give_up(why: String) -> ! {
    state().why = why;
    leave()
}

/// Forks, does this one's share, and brings all together. False if it had to be undone.
unsafe fn split(body: Body, data: *mut c_void, rest: Rest, copies: u32, caller: usize) -> bool {
    WHO.store(BRAID, Relaxed);
    let start = Instant::now();
    let done = try_split(body, data, rest, copies, caller);
    WHO.store(PROGRAM, Relaxed);
    let state = state();
    state.member = Member::Nobody;
    match done {
        Ok(changed) => chat(|| {
            let (name, took) = (name(body), start.elapsed().as_secs_f64());
            format!("{name} ran in {copies} copies for {took:.1} s, and {changed} bytes came home")
        }),
        Err(why) => never(body, why),
    }
    state.why.is_empty()
}

unsafe fn try_split(
    body: Body, data: *mut c_void, rest: Rest, copies: u32, caller: usize,
) -> Result<usize, String> {
    let state = state();
    state.why = "it could not be split".into();
    // What is still to be written would be written by every copy.
    sys::fflush(null_mut());
    let hub = hub();
    if state.world.is_none() {
        state.world = Some(World::new()?);
    }
    let start = Instant::now();
    let world = state.world.as_mut().unwrap();
    world.settle(caller)?;
    chat(|| format!("its memory was taken as the base in {} ms", start.elapsed().as_millis()));
    let mut home = Home::new()?;
    let mut token = [0; 16];
    let random = File::open("/dev/urandom").and_then(|mut it| it.read_exact(&mut token));
    random.map_err(|error| format!("no random numbers: {error}"))?;
    let gate = TcpListener::bind((home.listens(), 0)).and_then(|gate| {
        gate.set_nonblocking(true)?;
        gate.local_addr().map(|address| (gate, address.port()))
    });
    let (gate, port) = gate.map_err(|error| format!("it can't listen for its copies: {error}"))?;
    let start = Instant::now();
    let who = match home.fork(copies) {
        Ok(who) => who,
        Err(why) => {
            home.stop(false);
            return Err(why);
        }
    };
    (state.at, state.last) = (0, false);
    if let Rest::Loop { turns, thread, .. } = rest {
        state.turns = Some(turns);
        state.me = if who.number > 0 { who.number } else { thread };
    }
    if who.number > 0 {
        drop(gate);
        be_a_copy(body, data, rest, home, who, port, &token);
    }
    chat(|| format!("it was forked in {} ms", start.elapsed().as_millis()));
    hub.open(Board::new(copies, rest.count(), 1, token, world.most() + (1 << 36)), gate, home.sign_of_life());
    state.member = Member::Program { home, made: vec![0; copies as usize] };
    let undo = Undo::open();
    let good = share(body, data, rest, 0);
    let state = self::state();
    hub.close();
    undo.close(good)?;
    let result = if good {
        state.why.clear();
        Ok(state.at as usize)
    } else {
        Err(state.why.clone())
    };
    if let Member::Program { home, .. } = &mut state.member {
        home.stop(good);
    }
    result
}

/// Does this member's share of what is left. False if it gave up.
unsafe fn share(body: Body, data: *mut c_void, rest: Rest, number: u32) -> bool {
    let from = match rest {
        Rest::Threads(from, _) => from,
        Rest::Loop { thread, end, .. } => {
            let mut good = work(body, data, SPLIT, number);
            // The threads that no copy was have no loop left, but maybe something before or after it.
            for thread in thread + 1..if number == 0 { end } else { 0 } {
                state().me = thread;
                good = good && work(body, data, SPLIT, number);
            }
            return good;
        }
    };
    loop {
        match state().take() {
            Ok(Some(piece)) => {
                for thread in piece.0..piece.1 {
                    state().me = from + thread as u32;
                    if !work(body, data, SPLIT, number) {
                        return false;
                    }
                }
            }
            Ok(None) => return true,
            Err(why) => {
                state().why = why;
                return false;
            }
        }
    }
}

/// Runs the region's code once as this member of the team. False if it gave up.
unsafe fn work(body: Body, data: *mut c_void, mode: u8, number: u32) -> bool {
    let state = state();
    (state.entered, state.safe) = (state.only, true);
    if mode == ALONE {
        state.last = false;
    }
    MODE.store(mode, Relaxed);
    WHO.store(MEMBER + number, Relaxed);
    let good = call(body, data);
    WHO.store(BRAID, Relaxed);
    MODE.store(REAL, Relaxed);
    good
}

impl State {
    fn take(&mut self) -> Result<Option<Piece>, String> {
        let lost = |error: std::io::Error| format!("the link to the program ended: {error}");
        match &mut self.member {
            Member::Copy { rope, number, changed, .. } => {
                if let Some(piece) = rope.take().map_err(lost)? {
                    return Ok(Some(piece));
                }
                if self.turns.is_none() {
                    // Threads that are done as a whole have no end of their loop where they could take turns.
                    return Ok(None);
                }
                let world = self.world.as_mut().unwrap();
                *changed = Some(world.patch(*number)?);
                for patch in rope.turn().map_err(lost)? {
                    if !world.fits(&patch) {
                        return Err("another copy's changes don't fit this memory".into());
                    }
                    world.apply(&patch);
                }
                world.fix_again()?;
            }
            _ => {
                self.look()?;
                if let Some(piece) = hub().board().take(0) {
                    return Ok(Some(piece));
                }
                self.join()?;
            }
        }
        self.last = true;
        Ok(None)
    }

    /// Whether anything is wrong with the copies. The lost ones are made again.
    fn look(&mut self) -> Result<Vec<u32>, String> {
        let Member::Program { home, made } = &mut self.member else { return Ok(Vec::new()) };
        // In this order: a copy that has ended and is missing after that will never report.
        let ended = home.ended()?;
        let mut board = hub().board();
        if let Some(why) = &board.failed {
            return Err(why.clone());
        }
        let missing = board.missing();
        for number in &missing {
            let life = board.life(*number);
            if !board.gone.contains(&(*number, life)) && !ended.contains(number) {
                continue;
            }
            made[*number as usize] += 1;
            if made[*number as usize] > AGAIN || !home.again(*number, board.again(*number)) {
                return Err(format!("copy {number} was lost"));
            }
            chat(|| format!("copy {number} was lost, and is made again"));
        }
        Ok(missing)
    }

    /// Waits for all, and takes in what they did.
    fn join(&mut self) -> Result<(), String> {
        while !self.look()?.is_empty() {
            drop(hub().wait(hub().board()));
        }
        let all: Vec<Done> = hub().board().done.iter_mut().filter_map(Option::take).collect();
        let world = self.world.as_mut().unwrap();
        let (mut changed, mut ends, mut rest) = (vec![world.patch(0)?], Vec::new(), Vec::new());
        for done in all {
            let [patch, end] = done.patches;
            changed.push(patch);
            ends.push(end);
            rest.push((done.heap, done.freed, done.said));
        }
        if let Some(at) = overlap(&changed, &ends, largest_atomic) {
            return Err(format!("more than one copy changes {}", world.name(at)));
        }
        if !ends.iter().all(|end| world.fits(end)) {
            return Err("a copy's changes don't fit this memory".into());
        }
        self.at = changed.iter().chain(&ends).map(|patch| patch.changed() as u64).sum();
        // Each turn has what the ones before it did, and so has the last one that changed a byte. They were taken in
        // the order that the copies had them, which the board knows.
        let ends = hub().board().turns();
        if let Err(refused) = world.take_in(changed)? {
            let braid::Refused::Conflict { at, copies } = refused else { return Err(refused.to_string()) };
            return Err(format!("copies {copies:?} change {}", world.name(at)));
        }
        ends.iter().for_each(|end| world.apply(end));
        unsafe { sys::fflush(null_mut()) };
        for (number, ((from, bytes), freed, said)) in (1..).zip(rest) {
            heap::take_home(number, from, &bytes).ok_or("a copy's new memory is not where it can be")?;
            LATER.lock().unwrap().extend(freed);
            for (file, text) in (1..).zip(said) {
                write_to(file, &text);
            }
        }
        Ok(())
    }
}

/// Where two copies changed what can't be put together: the same byte, or bytes of one number.
///
/// Two copies that add to one number can both change bytes that the other one left as they were. Put together, those
/// would be a number that no thread ever had. Threads can work on one number like that only with atomic instructions,
/// so in a program that has none for numbers of this size, these are small things next to each other.
fn overlap(changed: &[Patch], ends: &[Patch], largest_atomic: impl Fn() -> u64) -> Option<u64> {
    const LARGEST: u64 = 16;
    // The turns are one after the other, so among themselves they are as one.
    let turns = ends.iter().map(|end| (usize::MAX, end));
    let all = changed.iter().enumerate().chain(turns);
    let all = all.flat_map(|(who, patch)| patch.runs().map(move |(at, bytes)| (at, at + bytes.len() as u64, who)));
    let mut all: Vec<_> = all.collect();
    // They are in order already for each copy, of which this one makes use.
    all.sort();
    let mut size = None;
    // The run that goes furthest so far, and the one of another copy that does.
    let (mut far, mut other) = ((0, usize::MAX - 1), (0, usize::MAX - 1));
    for (at, end, who) in all {
        let before = if far.1 == who { other.0 } else { far.0 };
        if at < before {
            return Some(at);
        }
        if before > 0 && at / LARGEST == (before - 1) / LARGEST {
            let size = *size.get_or_insert_with(&largest_atomic);
            if at / size == (before - 1) / size {
                return Some(at / size * size);
            }
        }
        if far.1 == who {
            far.0 = far.0.max(end);
        } else if end >= far.0 {
            (other, far) = (far, (end, who));
        } else if end > other.0 {
            other = (end, who);
        }
    }
    None
}

fn write_to(file: c_int, text: &[u8]) {
    let mut file = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(file) });
    let _ = file.write_all(text);
}

/// The whole life of a copy.
unsafe fn be_a_copy(
    body: Body, data: *mut c_void, rest: Rest, mut home: Home, who: Who, port: u16, token: &[u8; 16],
) -> ! {
    let Who { number, life, host } = who;
    let quit = |why: String| -> ! {
        say(&format!("copy {number}: {why}"));
        sys::_exit(1)
    };
    // Also what the C library frees of its own is part of the memory that is merged.
    RESTS.store(true, Relaxed);
    let said = listen_to_myself().unwrap_or_else(|why| quit(why));
    let rope = Rope::new(&host, port, token, number, life);
    let rope = rope.unwrap_or_else(|error| quit(format!("it can't reach the program at {host}: {error}")));
    state().world.as_mut().unwrap().part().unwrap_or_else(|why| quit(why));
    let from = TEAM[number as usize].with(|blocks| {
        blocks.renew();
        blocks.used
    });
    MARK.store(from, Relaxed);
    LATER.lock().unwrap().clear();
    let state = state();
    state.member = Member::Copy { rope, number, changed: None };
    let good = share(body, data, rest, number);
    let state = self::state();
    let Member::Copy { rope, changed, .. } = &mut state.member else { quit("it is no copy".into()) };
    if !good {
        rope.failed(&state.why);
        home.leave();
        sys::_exit(1);
    }
    sys::fflush(null_mut());
    let world = state.world.as_mut().unwrap();
    let finish = || -> Result<Done, String> {
        // Without a loop it had no turn, and all it did is one thing.
        let now = world.patch(number)?;
        let nothing = || Patch::over(number, &braid::Layout::default(), &[], |_| (&[], &[]));
        let patches = match changed.take() {
            Some(changed) => [changed, now],
            None => [now, nothing()],
        };
        let end = TEAM[number as usize].with(|blocks| blocks.used);
        let bytes = std::slice::from_raw_parts(from as *const u8, end - from).to_vec();
        let freed = std::mem::take(&mut *LATER.lock().unwrap());
        Ok(Done { patches, heap: (from, bytes), freed, said: said.map(read_back) })
    };
    let done = finish().unwrap_or_else(|why| quit(why));
    if let Err(error) = rope.done(&done) {
        quit(format!("the program did not take what it did: {error}"));
    }
    home.leave();
    sys::_exit(0)
}

/// What a copy prints goes into files, and comes home with the rest. Nobody would read it where the copy is.
fn listen_to_myself() -> Result<[File; 2], String> {
    const BUFFER: usize = 1 << 16;
    let file = |to: c_int| unsafe {
        let file = sys::memfd_create(b"braid-said\0".as_ptr().cast(), 1);
        if file < 0 || sys::dup2(file, to) != to {
            return Err(format!("no file for what it prints: {}", std::io::Error::last_os_error()));
        }
        Ok(File::from_raw_fd(file))
    };
    let files = [file(1)?, file(2)?];
    // The old buffer is part of the memory that is merged.
    let buffer = Box::leak(vec![0; BUFFER].into_boxed_slice());
    unsafe { sys::setvbuf(sys::stdout, buffer.as_mut_ptr(), 0, BUFFER) };
    Ok(files)
}

fn read_back(mut file: File) -> Vec<u8> {
    let mut text = Vec::new();
    let _ = file.seek(SeekFrom::Start(0)).and_then(|_| file.read_to_end(&mut text));
    let _ = file.as_raw_fd();
    text
}

#[test]
fn copies_that_change_one_number_are_found() {
    const PAGE: usize = 4096;
    let base = vec![0; PAGE];
    let mut layout = braid::Layout::default();
    assert!(layout.add(braid::Region { at: 0, len: PAGE as u64, grain: 1, rule: braid::Rule::One }));
    let patch = |copy: u32, changes: &[(usize, usize)]| {
        let mut mine = base.clone();
        changes.iter().for_each(|(from, to)| mine[*from..*to].fill(1));
        Patch::new(copy, &layout, &base, &mine, &[0])
    };
    let overlap = |changed: &[&Patch], ends: &[&Patch], size| {
        let all = |patches: &[&Patch]| patches.iter().map(|it| (*it).clone()).collect::<Vec<_>>();
        overlap(&all(changed), &all(ends), || size)
    };
    let (left, right) = (patch(0, &[(0, 4), (100, 108)]), patch(1, &[(4, 8), (108, 112)]));
    assert_eq!(overlap(&[&left, &right], &[], 1), None);
    assert_eq!(overlap(&[&left, &right], &[], 4), None);
    assert_eq!(overlap(&[&left, &right], &[], 8), Some(0));
    assert_eq!(overlap(&[&right, &patch(2, &[(8, 16), (120, 121)])], &[], 8), None);
    // One copy's long run is over many of another one's, and a third one comes in between.
    let (long, short) = (patch(0, &[(0, 1000)]), patch(1, &[(2000, 2008)]));
    assert_eq!(overlap(&[&long, &short, &patch(2, &[(992, 993)])], &[], 1), Some(992));
    assert_eq!(overlap(&[&long, &short, &patch(2, &[(1000, 1001)])], &[], 8), None);
    // Turns see each other's changes, but none sees what another copy did in its loop.
    assert_eq!(overlap(&[&long], &[&right, &right], 1), Some(4));
    assert_eq!(overlap(&[&long], &[&patch(1, &[(1000, 1008)]), &patch(2, &[(1000, 1004)])], 8), None);
}
