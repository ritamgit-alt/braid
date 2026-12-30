//! What becomes of a parallel region: whether it is split, and how the pieces come together again.
//!
//! All threads of a region run on the program's main thread, one after the other: see `threads`. Most regions are over
//! in no time, and then nothing else happens. If the first thread takes long, the machine forks. The program and its
//! copies share what is left: the other threads, or the pieces of the loop that the first one is in. In a copy a
//! thread runs until it needs the others, because of a barrier, a sum of all threads, or the end of a loop. There
//! it stops. When all have stopped the program takes in what the copies changed, and their threads as they are.
//! Those go on in the program, where everyone's changes are now, until the next part that takes long.
//!
//! This may go wrong at any point: a copy is lost for good, two copies change the same byte, or the region does
//! something that can't be done like this. Then the memory is set back to where it was, and the region runs with the
//! threads of the program's own OpenMP library in this one machine, as it would have without Braid. So the result is
//! right either way.

use crate::files::Files;
use crate::real;
use crate::heap::{self, Blocks, BRAID, LATER, MARK, MEMBER, PROGRAM, RESTS, TEAM, WHO};
use crate::home::{Home, Who};
use crate::hub::{hub, Board, Done, Piece, Rope};
use crate::sys;
use crate::threads::{self, Body, Inner, Stop, Thread};
use crate::world::{largest_atomic, Back, World};
use crate::{variables, watch};
use braid::Patch;
use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::os::fd::FromRawFd;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Who answers when the program calls its OpenMP library.
static MODE: AtomicU8 = AtomicU8::new(REAL);
/// The library itself.
const REAL: u8 = 0;
/// This, in the program, where everyone's changes are.
const HOME: u8 = 1;
/// This, in the program and in every copy, while the work is shared.
const SPLIT: u8 = 2;

/// How long the first thread is in a loop before it is decided what to do with the rest.
const TRY: Duration = Duration::from_millis(300);
/// How often in a row a copy that is lost is made again.
const AGAIN: u32 = 2;

/// How many machines a region is split into. 0 if Braid does nothing here.
static COPIES: AtomicU32 = AtomicU32::new(0);
/// How many threads the program is told that there are.
static THREADS: AtomicU32 = AtomicU32::new(0);
/// Whether the program has as many threads as without Braid, and whether it was said that more would help.
static AS_IT_IS: AtomicBool = AtomicBool::new(false);
static HINTED: AtomicBool = AtomicBool::new(false);

/// Where some turns of a loop start and end, as the program counts.
pub type Turns = (u64, u64);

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

    /// How many pieces they are, if each is as small as the program wants.
    fn pieces(&self) -> u64 {
        self.count / self.chunk + u64::from(self.count % self.chunk != 0)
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
    /// How often it was tried and had too little for machines at any time.
    vain: u32,
}

impl Known {
    fn learn(&mut self, why: Refusal) {
        // Nobody to ask for machines says nothing about the region.
        if rests() {
            return;
        }
        self.vain += u32::from(why.is_none());
        self.never = why;
    }
}

/// A loop of the region whose pieces are handed out, in the order in which every thread comes to them.
#[derive(Clone, Copy)]
struct Place {
    turns: Loop,
    /// How many of them were handed out.
    at: u64,
    /// What is left is too little to share it.
    short: bool,
    /// What its threads do in it that they can't do apart.
    why: Option<&'static str>,
}

impl Place {
    fn new(turns: Loop) -> Place {
        Place { turns, at: 0, short: false, why: None }
    }
}

/// Where the thread that runs took its first piece since it goes on.
#[derive(Clone, Copy)]
struct Began {
    place: usize,
    at: u64,
    time: Instant,
}

/// What is shared.
#[derive(Clone, Copy)]
enum Job {
    /// The pieces of this loop. Every copy has one thread for it.
    Pieces(usize),
    /// The threads themselves.
    Whole,
}

#[allow(clippy::large_enum_variant)]
enum Role {
    Nobody,
    Program { home: Home, made: Vec<u32> },
    Copy(Rope),
}

struct State {
    world: Option<World>,
    known: HashMap<usize, Known>,
    /// The region's code, and what it is called with.
    code: Option<(Body, *mut c_void)>,
    threads: Vec<Thread>,
    /// Which of them runs.
    now: usize,
    places: Vec<Place>,
    /// The loop whose pieces are shared with copies.
    shared: Option<usize>,
    began: Option<Began>,
    /// Until when nothing is split.
    rest: Option<Instant>,
    /// How many single sections were begun, and what the last one gives to all.
    singles: u32,
    single: usize,
    /// How many locks and critical sections the thread that runs is in.
    holds: u32,
    /// Whether all that the region did can still be undone.
    undoable: bool,
    role: Role,
    why: String,
}

struct Main(UnsafeCell<Option<State>>);
/// Used by the main thread alone.
unsafe impl Sync for Main {}
static STATE: Main = Main(UnsafeCell::new(None));

/// Each use takes it anew, as another thread may have changed it since the last one stopped.
fn state() -> &'static mut State {
    unsafe { &mut *STATE.0.get() }.get_or_insert_with(|| State {
        world: None,
        known: HashMap::new(),
        code: None,
        threads: Vec::new(),
        now: 0,
        places: Vec::new(),
        shared: None,
        began: None,
        rest: None,
        singles: 0,
        single: 0,
        holds: 0,
        undoable: false,
        role: Role::Nobody,
        why: String::new(),
    })
}

fn thread() -> &'static mut Thread {
    let state = state();
    &mut state.threads[state.now]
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
    // Otherwise it would take one with its first output, maybe in the middle of what is undone later.
    listen(unsafe { sys::isatty(1) } == 1);
    // A high number, so that the program's files get those that they have without Braid.
    let errors = unsafe { sys::fcntl(2, sys::DUPLICATE, 200) };
    if errors >= 0 {
        ERRORS.store(errors, Relaxed);
    }
    let threads = match number("BRAID_THREADS") {
        Some(threads) => threads.max(copies),
        // Every one of them has to be there in every region, also in those that run with real threads. That can take
        // many times as long if they are more than the processors and wait for each other.
        None if variables::are_there() => {
            AS_IT_IS.store(true, Relaxed);
            0
        }
        None => 4 * copies,
    };
    THREADS.store(threads.min(threads::MOST as u32), Relaxed);
    COPIES.store(copies, Relaxed);
}

/// From now on the program does as it likes with threads of its own, and Braid keeps out.
pub fn keep_out() {
    COPIES.store(0, Relaxed);
}

pub fn threads() -> Option<u32> {
    (COPIES.load(Relaxed) > 0).then(usual)
}

/// How many processors the program is told that there are, if that is not the truth.
pub fn processors() -> Option<u32> {
    threads().filter(|_| !AS_IT_IS.load(Relaxed))
}

/// How many threads a region has if it doesn't say so.
fn usual() -> u32 {
    if THREADS.load(Relaxed) == 0 {
        // Not known at the start, as the real library may begin after this one.
        THREADS.store(unsafe { real!(omp_get_max_threads: fn() -> c_int)() }.max(1) as u32, Relaxed);
    }
    THREADS.load(Relaxed)
}

/// Says once that a long region could be split into more copies.
fn hint(threads: usize) {
    let copies = COPIES.load(Relaxed);
    if AS_IT_IS.load(Relaxed) && threads < copies as usize && !HINTED.swap(true, Relaxed) {
        say(&format!(
            "each thread of it has variables of its own, so it has {} threads, as without Braid. BRAID_THREADS={} \
             gives all {copies} copies something to do, but is slow if its threads often wait for each other",
            usual(),
            4 * copies
        ));
    }
}

pub fn set_threads(count: u32) {
    if COPIES.load(Relaxed) > 0 && count > 0 {
        THREADS.store(count, Relaxed);
    }
}

pub fn is_real() -> bool {
    MODE.load(Relaxed) == REAL
}

/// Whether the work is shared at the moment, so that this may be a copy.
fn is_split() -> bool {
    MODE.load(Relaxed) == SPLIT
}

/// Whether the program's own code runs here on the main thread, in a region that is not left to the real library.
pub fn is_with_program() -> bool {
    !is_real() && WHO.load(Relaxed) >= MEMBER && is_main()
}

/// The same while the work is shared.
pub fn is_apart() -> bool {
    is_split() && is_with_program()
}

/// The standard error as it was when the program began. What goes to the usual one can be undone.
static ERRORS: AtomicI32 = AtomicI32::new(2);

fn say(text: &str) {
    write_to(ERRORS.load(Relaxed), format!("braid: {text}\n").as_bytes());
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

/// The least time that has to be left to share it.
fn least() -> Duration {
    let said = std::env::var("BRAID_LEAST").ok().and_then(|text| text.parse().ok());
    said.map_or(Duration::from_secs(3), Duration::from_secs_f64)
}

fn is_main() -> bool {
    heap::MAIN.load(Relaxed) == unsafe { sys::pthread_self() } as usize
}

fn try_it(body: Body, threads: u32) -> bool {
    let good = COPIES.load(Relaxed) >= 2 && is_real() && is_main() && (2..=threads::MOST as u32).contains(&threads);
    // A region inside of one that runs with threads is theirs.
    if !good || unsafe { real!(omp_in_parallel: fn() -> c_int)() } != 0 {
        return false;
    }
    !rests() && state().known.get(&(body as usize)).map_or(true, |known| known.never.is_none() && !known.quick)
}

/// Whether nothing is split for now, as there was nobody to ask for machines.
fn rests() -> bool {
    state().rest.is_some_and(|until| Instant::now() < until)
}

fn known(body: Body) -> &'static mut Known {
    state().known.entry(body as usize).or_default()
}

/// Leaves it to the real library, and sees if it takes long enough to try it next time. If it does and can't be
/// split, it is time to say why.
unsafe fn leave_it(body: Body, count: u32, real: impl FnOnce()) {
    if is_real() && is_main() && real!(omp_in_parallel: fn() -> c_int)() == 0 {
        variables::to_real(count);
    }
    let start = Instant::now();
    real();
    if COPIES.load(Relaxed) > 0 && is_real() && is_main() {
        // With a thread on each processor. If they were fewer it was less, and the next try finds out.
        let processors = real!(omp_get_num_procs: fn() -> c_int)();
        let known = known(body);
        known.quick = known.vain > 2 || least() > start.elapsed() * processors.max(1) as u32;
        if !known.quick {
            hint(count as usize);
        }
        if let (false, false, Some(why)) = (known.quick, known.said, &known.never) {
            say(&format!("{} runs in one machine: {why}", name(body)));
            known.said = true;
        }
    }
}

fn asked_for(threads: u32) -> u32 {
    if threads > 0 { threads } else { usual() }
}

/// How many threads to ask the real library for: what the program wants, or as many as fit this machine if it only
/// repeats what it was told. But a thread with variables of its own has to be there again.
pub fn few(asked: u32) -> u32 {
    match COPIES.load(Relaxed) {
        0 => asked,
        _ if variables::are_there() => asked_for(asked),
        _ if asked == usual() => 0,
        _ => asked,
    }
}

/// Why something is not done. None if it is only not worth it.
type Refusal = Option<String>;

/// A parallel region. `real` runs it with threads.
pub unsafe fn parallel(body: Body, data: *mut c_void, asked: u32, caller: usize, real: impl FnOnce()) {
    whole(body, data, asked, None, caller, real);
}

/// One that is nothing but sections, of which `turns` has the numbers.
pub unsafe fn parallel_sections(
    body: Body, data: *mut c_void, asked: u32, turns: Loop, caller: usize, real: impl FnOnce(),
) {
    whole(body, data, asked, Some(turns), caller, real);
}

unsafe fn whole(
    body: Body, data: *mut c_void, asked: u32, turns: Option<Loop>, caller: usize, real: impl FnOnce(),
) {
    let count = asked_for(asked);
    if !try_it(body, count) {
        return leave_it(body, count, real);
    }
    WHO.store(BRAID, Relaxed);
    variables::from_real(count);
    assemble(body, data, count, turns);
    let start = Instant::now();
    let done = Undo::open(caller).map_err(Some).and_then(|mut undo| {
        let done = conduct(&mut undo, None);
        undo.close(done.is_ok());
        chat(|| {
            let (all, own) = (start.elapsed().as_millis(), undo.alone.as_millis());
            format!("{} was tried for {all} ms, and its threads ran for {own}", name(body))
        });
        done.map(|()| undo.shared)
    });
    WHO.store(PROGRAM, Relaxed);
    match done {
        Ok(shared) => {
            known(body).quick = shared.is_zero() && start.elapsed() < TRY / 2;
            variables::ran_here();
        }
        Err(why) => {
            known(body).learn(why);
            leave_it(body, count, real);
        }
    }
}

/// A parallel region that is nothing but a loop whose pieces are handed out. `real` runs what is left of it with
/// threads, so the first thread can begin before the memory is looked at.
pub unsafe fn parallel_loop(
    body: Body, data: *mut c_void, asked: u32, turns: Loop, caller: usize, real: impl FnOnce(Loop),
) {
    let count = asked_for(asked);
    if !try_it(body, count) {
        return leave_it(body, count, || real(turns));
    }
    variables::from_real(count);
    assemble(body, data, count, Some(turns));
    let start = Instant::now();
    go_on(0, HOME, PROGRAM);
    let place = state().places[0];
    let rest = turns.after(place.at);
    if rest.count == 0 {
        known(body).quick = start.elapsed() < TRY / 2;
        return variables::ran_here();
    }
    let done = match (place.why, state().left_of_loop(0)) {
        (Some(what), _) => Err(Some(format!("it uses {what} in its loop"))),
        (None, left) if left < least() => Err(None),
        (None, left) => {
            WHO.store(BRAID, Relaxed);
            let done = Undo::open(caller).map_err(Some).and_then(|mut undo| {
                let done = conduct(&mut undo, Some(left));
                undo.close(done.is_ok());
                done
            });
            WHO.store(PROGRAM, Relaxed);
            done
        }
    };
    if let Err(why) = done {
        known(body).learn(why);
        // The first thread is out of the loop, and does what comes after it.
        state().places[0].at = turns.count;
        go_on(0, HOME, PROGRAM);
        leave_it(body, count, || real(rest));
    } else {
        variables::ran_here();
    }
}

fn assemble(body: Body, data: *mut c_void, count: u32, turns: Option<Loop>) {
    let state = state();
    state.code = Some((body, data));
    state.threads = (0..count).map(|number| Thread::new(number, u32::from(turns.is_some()))).collect();
    state.places = turns.map(Place::new).into_iter().collect();
    (state.singles, state.single, state.undoable) = (0, 0, false);
    state.why.clear();
}

/// Lets a thread go on until it stops.
unsafe fn go_on(index: usize, mode: u8, who: u32) -> Stop {
    let state = state();
    let (body, data) = state.code.expect("there is no region");
    (state.now, state.began, state.holds) = (index, None, 0);
    let thread: *mut Thread = &mut state.threads[index];
    MODE.store(mode, Relaxed);
    let before = WHO.swap(who, Relaxed);
    (*thread).go_on(body, data);
    WHO.store(before, Relaxed);
    MODE.store(REAL, Relaxed);
    self::state().threads[index].stop
}

/// Brings all threads to the end of the region. `left` is how much there is to do for the first one, if it was tried
/// already.
unsafe fn conduct(undo: &mut Undo, mut left: Option<Duration>) -> Result<(), Refusal> {
    loop {
        let threads = &mut state().threads;
        // First what has to be done here, so that these can go on with the others.
        let order = [Stop::Home, Stop::New, Stop::Free, Stop::Loop];
        let ready = |stop: Stop| threads.iter().enumerate().filter(move |it| it.1.stop == stop).map(|it| it.0);
        let ready: Vec<usize> = order.into_iter().flat_map(ready).collect();
        let Some((first, others)) = ready.split_first() else {
            // Nobody can go on, so all have come to the barrier, or to the end.
            let waiting: Vec<_> = threads.iter_mut().filter(|it| it.stop == Stop::Barrier).collect();
            if waiting.is_empty() {
                return Ok(());
            }
            waiting.into_iter().for_each(|it| it.stop = Stop::Free);
            continue;
        };
        let (first, before) = (*first, threads[*first].stop);
        let others = |stop| others.iter().copied().filter(move |index| state().threads[*index].stop == stop);
        // So much that it is worth it if all have as much to do. One that is alone goes on to its end.
        let enough = if before == Stop::Home { Duration::ZERO } else { least() / ready.len() as u32 };
        let start = Instant::now();
        watch::until((ready.len() > 1).then(|| start + enough));
        let stop = if left.is_some() { Stop::Loop } else { go_on(first, HOME, MEMBER) };
        watch::until(None);
        let took = start.elapsed();
        if ready.len() > 1 {
            undo.alone += took;
        }
        let (job, members, left) = match stop {
            Stop::Failed => return Err(Some(std::mem::take(&mut state().why))),
            Stop::Loop | Stop::Free if others(Stop::Home).next().is_some() => continue,
            // It has more to do than what it took until now, and so have the others.
            Stop::Free => (Job::Whole, ready.clone(), took * ready.len() as u32),
            Stop::Loop => {
                let place = state().threads[first].place();
                if let Some(what) = state().places[place].why {
                    return Err(Some(format!("it uses {what} in its loop")));
                }
                let left = left.take().unwrap_or_else(|| state().left_of_loop(place));
                (Job::Pieces(place), [first].into_iter().chain(ready[1..].iter().copied()).collect(), left)
            }
            // As far as anyone knows the others have as much to do up to there.
            _ => {
                let members: Vec<usize> = others(before).collect();
                let left = took * members.len() as u32;
                (Job::Whole, members, left)
            }
        };
        if left >= least() && members.len() > 1 && COPIES.load(Relaxed) > 1 {
            let body = state().code.map_or_else(String::new, |code| name(code.0));
            chat(|| format!("{body} would take {:.1} s more alone", left.as_secs_f64()));
            hint(members.len());
            let start = Instant::now();
            let (copies, changed, worked) = split(job, &members, undo).map_err(Some)?;
            let took = start.elapsed();
            undo.shared += took;
            undo.helped |= hub().board().helped();
            // Soon there was no thread left that could go on, with almost nothing done, or before any copy came.
            let soon = if undo.helped { left / (2 * copies) } else { left / 2 };
            if worked < soon && state().threads.iter().any(|thread| thread.stop == Stop::Home) {
                return Err(Some("again and again its threads do what only one can do at a time".into()));
            }
            let took = took.as_secs_f64();
            chat(|| format!("{body} ran in {copies} copies for {took:.1} s, and {changed} bytes came home"));
            continue;
        }
        if let Job::Pieces(place) = job {
            state().places[place].short = true;
        }
        // One thread at a time is slower than all in one machine, so that must not go on for long. The first time
        // there is too little for machines nothing much is lost.
        if undo.shared.is_zero() && (left > TRY / 6 || undo.alone > TRY) {
            return Err(None);
        }
        if undo.alone > TRY + undo.shared {
            return Err(Some("too much of it can't be done by all threads at the same time".into()));
        }
    }
}

impl State {
    /// How long the thread that was just in this loop would need for the rest.
    fn left_of_loop(&self, place: usize) -> Duration {
        let (Some(began), Place { turns, at, .. }) = (self.began, self.places[place]) else { return Duration::ZERO };
        let done = (at - began.at).max(1);
        began.time.elapsed().mul_f64((turns.count - at) as f64 / done as f64)
    }

    /// Whether the thread that runs has a piece of the loop that it came to last.
    fn is_in_loop(&self) -> bool {
        self.began.is_some_and(|began| began.place == self.threads[self.now].place())
    }
}

/// Stops the thread that runs. It returns when the thread goes on.
unsafe fn stop(why: Stop) {
    Thread::stop(thread(), why);
}

unsafe fn fail(why: String) -> ! {
    state().why = why;
    stop(Stop::Failed);
    unreachable!("a thread that failed goes on")
}

/// Here the code of a region ends for a thread.
pub unsafe fn end() -> ! {
    stop(Stop::Done);
    unreachable!("a thread goes on after its end")
}

/// The next instruction changes a number of all threads, so the thread waits until it is at home. False in a loop
/// that is shared: there it goes on, and in the end it shows whether others have changed the same number.
pub unsafe fn stop_at_atomic() -> bool {
    let waits = !state().is_in_loop();
    if waits {
        stop(Stop::Home);
    }
    waits
}

/// Which thread this is, and of how many, while the region is not left to the real library.
pub fn place() -> (u32, u32) {
    let thread = thread();
    if thread.inner.depth > 0 { (0, 1) } else { (thread.number, state().threads.len() as u32) }
}

/// A loop whose pieces are handed out begins for this thread. Its first piece, if there is any.
pub unsafe fn enter(turns: Loop) -> Option<Piece> {
    let thread = thread();
    if thread.inner.depth > 0 {
        thread.inner = Inner { open: turns.count > 0, start: turns.start, end: turns.end, ..thread.inner };
        return next();
    }
    thread.loops += 1;
    let place = thread.place();
    while place >= state().places.len() && is_split() {
        // Nobody was here yet, so nobody shares it out.
        stop(Stop::Home);
    }
    if place >= state().places.len() {
        state().places.push(Place::new(turns));
    }
    next()
}

/// The next piece of the loop that this thread is in, or None once there is no more.
pub unsafe fn next() -> Option<Piece> {
    loop {
        let (thread, state) = (thread(), state());
        if thread.inner.depth > 0 {
            return std::mem::take(&mut thread.inner.open).then_some((thread.inner.start, thread.inner.end));
        }
        let index = thread.place();
        let place = state.places.get_mut(index)?;
        let turns = place.turns;
        if is_split() && state.shared == Some(index) {
            state.began.get_or_insert_with(|| Began { place: index, at: 0, time: Instant::now() });
            let who = WHO.swap(BRAID, Relaxed);
            let piece = state.take();
            WHO.store(who, Relaxed);
            match piece {
                Ok(Some((from, to))) => {
                    return Some(turns.place((from * turns.chunk, turns.count.min(to * turns.chunk))));
                }
                // What comes after the loop needs what all threads did in it.
                Ok(None) => stop(Stop::Loop),
                Err(why) => fail(why),
            }
            continue;
        }
        if place.at == turns.count {
            state.began = None;
            return None;
        }
        if is_split() {
            stop(Stop::Home);
            continue;
        }
        let began = match state.began {
            Some(began) if began.place == index => began,
            _ => Began { place: index, at: place.at, time: Instant::now() },
        };
        state.began = Some(began);
        if place.at > began.at && !place.short && began.time.elapsed() >= TRY {
            stop(Stop::Loop);
            // Whoever let it go on did not find a better way.
            continue;
        }
        let piece = (place.at, turns.count.min(place.at + turns.chunk));
        place.at = piece.1;
        return Some(turns.place(piece));
    }
}

/// This thread waits for all others.
pub unsafe fn barrier() {
    if thread().inner.depth == 0 {
        stop(Stop::Barrier);
    }
}

/// This thread does something that only one can do at a time, or only the program itself. So it goes home for that,
/// where one runs at a time.
pub unsafe fn at_home(what: &'static str) {
    while is_split() {
        if state().is_in_loop() {
            fail(format!("it uses {what} in its loop"));
        }
        stop(Stop::Home);
    }
    let state = state();
    if state.is_in_loop() {
        let place = thread().place();
        state.places[place].why.get_or_insert(what);
    }
}

/// The region does something for which there have to be real threads. Where it can't be undone any more one thread
/// does it alone, as the real library has it outside of a region.
pub unsafe fn with_threads<T>(what: &'static str, real: impl FnOnce() -> T) -> T {
    if state().undoable || is_split() {
        fail(format!("it uses {what}"));
    }
    at_home(what);
    MODE.store(REAL, Relaxed);
    let done = real();
    MODE.store(HOME, Relaxed);
    done
}

/// Whether the thread that runs can be stopped in the middle of what it does, and go on elsewhere.
pub fn can_stop() -> bool {
    MODE.load(Relaxed) == HOME && state().holds == 0 && !state().is_in_loop()
}

pub unsafe fn stop_here() {
    stop(Stop::Free);
}

/// From now on this thread has what others may wait for.
pub unsafe fn hold(what: &'static str) {
    at_home(what);
    state().holds += 1;
}

pub fn let_go() {
    let holds = &mut state().holds;
    *holds = holds.saturating_sub(1);
}

/// This thread waits for something that only another one can do, and does not say so to the library.
pub unsafe fn waits_itself() -> ! {
    fail("a thread waits for another one in a loop of its own".into())
}

/// A lock is held by a thread that can't go on before this one does.
pub unsafe fn is_locked() -> ! {
    fail("a thread stops while it holds a lock".into())
}

/// Whether this thread is the one for a section that only one does.
pub unsafe fn single() -> bool {
    if thread().inner.depth > 0 {
        return true;
    }
    at_home("a single section");
    let (thread, state) = (thread(), state());
    thread.singles += 1;
    let first = thread.singles > state.singles;
    state.singles = state.singles.max(thread.singles);
    first
}

/// What the thread that did a single section gives to all others.
pub fn give(data: usize) {
    state().single = data;
}

pub fn given() -> usize {
    state().single
}

/// A region inside of this one. It has one thread, as OpenMP has it if nobody asks for more.
pub unsafe fn inside(body: Body, data: *mut c_void, turns: Option<Loop>) {
    let before = thread().inner;
    let (open, start, end) = turns.map_or((false, 0, 0), |it| (it.count > 0, it.start, it.end));
    thread().inner = Inner { depth: before.depth + 1, open, start, end };
    body(data);
    thread().inner = before;
}

/// Shares the work with copies, and brings all together. Returns how many there were, how much they changed, and how
/// long there was something to do for the program itself.
unsafe fn split(job: Job, members: &[usize], undo: &mut Undo) -> Result<(u32, usize, Duration), String> {
    let hub = hub();
    let start = Instant::now();
    // What is still to be written would be written by every copy, and changes the program's memory.
    sys::fflush(null_mut());
    undo.settle()?;
    chat(|| format!("its memory was taken as the base in {} ms", start.elapsed().as_millis()));
    let copies = COPIES.load(Relaxed).min(members.len() as u32);
    let mut home = Home::new()?;
    let mut token = [0; 16];
    let random = File::open("/dev/urandom").and_then(|mut it| it.read_exact(&mut token));
    random.map_err(|error| format!("no random numbers: {error}"))?;
    let gate = TcpListener::bind((home.listens(), 0)).and_then(|gate| {
        gate.set_nonblocking(true)?;
        gate.local_addr().map(|address| (gate, address.port()))
    });
    let (gate, port) = gate.map_err(|error| format!("it can't listen for its copies: {error}"))?;
    let state = state();
    let count = match job {
        Job::Whole => members.len() as u64,
        Job::Pieces(place) => {
            let place = &mut state.places[place];
            (place.turns, place.at) = (place.turns.after(place.at), 0);
            place.turns.pieces()
        }
    };
    state.shared = if let Job::Pieces(place) = job { Some(place) } else { None };
    let start = Instant::now();
    let who = match home.fork(copies) {
        Ok(who) => who,
        Err(why) => {
            home.stop(false);
            if home.is_away() {
                // The next regions would wait for it as long as this one did.
                let rest = 10 * start.elapsed();
                say(&format!("{why}. Nothing is split for the next {} s", rest.as_secs()));
                state.rest = Some(Instant::now() + rest);
            }
            return Err(why);
        }
    };
    if who.number > 0 {
        drop(gate);
        let copy = Copy { job, members: members.to_vec(), home, who, port, token };
        threads::leave_for(be_a_copy, Box::into_raw(Box::new(copy)).cast());
    }
    let forked = Instant::now();
    chat(|| format!("it was forked in {} ms", (forked - start).as_millis()));
    let most = state.world.as_ref().map_or(0, World::most) + (1 << 36);
    hub.open(Board::new(copies, count, 1, token, most), gate, home.sign_of_life());
    state.role = Role::Program { home, made: vec![0; copies as usize] };
    let mark = MARK.swap(TEAM[0].with(|blocks| blocks.used), Relaxed);
    let done = share(job, members, 0).map(|_| Instant::now()).and_then(|ended| {
        let bytes = self::state().join(job, undo)?;
        chat(|| format!("when each one worked, and its pieces: {}", hub.board().story(start, [forked, ended])));
        Ok((copies, bytes, ended - forked))
    });
    MARK.store(mark, Relaxed);
    hub.close();
    let state = self::state();
    state.shared = None;
    if let Role::Program { mut home, .. } = std::mem::replace(&mut state.role, Role::Nobody) {
        home.stop(done.is_ok());
    }
    done
}

/// Does this member's share. Returns the threads that went on here.
unsafe fn share(job: Job, members: &[usize], number: u32) -> Result<Vec<usize>, String> {
    let run = |index: usize| match go_on(index, SPLIT, MEMBER + number) {
        Stop::Failed => Err(std::mem::take(&mut state().why)),
        _ => Ok(()),
    };
    if let Job::Pieces(_) = job {
        let index = members[number as usize];
        return run(index).map(|()| vec![index]);
    }
    let mut ran = Vec::new();
    while let Some((from, to)) = state().take()? {
        for index in &members[from as usize..to as usize] {
            run(*index)?;
            ran.push(*index);
        }
    }
    Ok(ran)
}

impl State {
    fn take(&mut self) -> Result<Option<Piece>, String> {
        if let Role::Copy(rope) = &mut self.role {
            return rope.take().map_err(|error| format!("the link to the program ended: {error}"));
        }
        self.look()?;
        Ok(hub().board().take(0))
    }

    /// Whether anything is wrong with the copies. The lost ones are made again. Returns those that are at work.
    fn look(&mut self) -> Result<Vec<u32>, String> {
        let Role::Program { home, made } = &mut self.role else { return Ok(Vec::new()) };
        // In this order: a copy that has ended and is missing after that will never report.
        let ended = home.ended()?;
        let mut board = hub().board();
        if let Some(why) = &board.failed {
            return Err(why.clone());
        }
        let missing = board.missing();
        for number in &missing {
            let life = board.life(*number);
            let why = match board.gone.iter().find(|it| (it.0, it.1) == (*number, life)) {
                Some((.., why)) => format!("its link ended: {why}"),
                None if ended.contains(number) => "its machine stopped".into(),
                None if board.is_late(*number) => "it never came".into(),
                None => continue,
            };
            made[*number as usize] += 1;
            if made[*number as usize] > AGAIN || !home.again(*number, board.again(*number)) {
                return Err(format!("copy {number} was lost, as {why}"));
            }
            chat(|| format!("copy {number} was lost, as {why}, and is made again"));
        }
        Ok(missing)
    }

    /// Waits for all, and takes in what they changed, and their threads. Returns how many bytes that were.
    fn join(&mut self, job: Job, undo: &mut Undo) -> Result<usize, String> {
        while !self.look()?.is_empty() {
            drop(hub().wait(hub().board()));
        }
        let (all, taken) = {
            let mut board = hub().board();
            (board.done.iter_mut().filter_map(Option::take).collect::<Vec<Done>>(), board.taken())
        };
        let world = self.world.as_mut().unwrap();
        let (mut changed, mut rest) = (vec![world.patch(0)?], Vec::new());
        for Done { patch, heap, freed, said, threads } in all {
            changed.push(patch);
            rest.push((heap, freed, said, threads));
        }
        if let Some(at) = overlap(&changed, largest_atomic) {
            return Err(format!("more than one copy changes {}", world.name(at)));
        }
        let bytes = changed.iter().map(Patch::changed).sum();
        undo.back.push(world.before(&changed));
        if let Err(refused) = world.take_in(changed)? {
            let braid::Refused::Conflict { at, copies } = refused else { return Err(refused.to_string()) };
            return Err(format!("copies {copies:?} change {}", world.name(at)));
        }
        unsafe { sys::fflush(null_mut()) };
        for (number, ((from, bytes), freed, said, threads)) in (1..).zip(rest) {
            heap::take_home(number, from, &bytes).ok_or("a copy's new memory is not where it can be")?;
            LATER.lock().unwrap().extend(freed);
            for (file, text) in (1..).zip(said) {
                write_to(file, &text);
            }
            for (thread, stack) in threads {
                let place = self.threads.get_mut(thread.number as usize).ok_or("a copy has a thread too many")?;
                *place = thread;
                if !thread.put_back(&stack) {
                    return Err("a thread's stack is not where it can be".into());
                }
            }
        }
        if let Job::Pieces(place) = job {
            // Some are left if all threads stopped before they came to the loop.
            let place = &mut self.places[place];
            let taken = taken.ok_or("some pieces of the loop were lost")?;
            place.at = place.turns.count.min(taken * place.turns.chunk);
        }
        Ok(bytes)
    }
}

/// Where two copies changed what can't be put together: the same byte, or bytes of one number.
///
/// Two copies that add to one number can both change bytes that the other one left as they were. Put together, those
/// would be a number that no thread ever had. Threads can work on one number like that only with atomic instructions,
/// so in a program that has none for numbers of this size, these are small things next to each other.
fn overlap(changed: &[Patch], largest_atomic: impl Fn() -> u64) -> Option<u64> {
    const LARGEST: u64 = 16;
    let all = changed.iter().enumerate();
    let all = all.flat_map(|(who, patch)| patch.runs().map(move |(at, bytes)| (at, at + bytes.len() as u64, who)));
    let mut all: Vec<_> = all.collect();
    // They are in order already for each copy, of which this one makes use.
    all.sort();
    let mut size = None;
    // The run that goes furthest so far, and the one of another copy that does.
    let (mut far, mut other) = ((0, usize::MAX), (0, usize::MAX));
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

/// How the program gets back to where it was when this was opened. Until it is closed the C library's malloc rests.
struct Undo {
    caller: usize,
    blocks: Blocks,
    /// What leads from each base to the one before it.
    back: Vec<Back>,
    threads: Vec<(Thread, Vec<u8>)>,
    places: Vec<Place>,
    files: Files,
    output: Output,
    /// How long one thread ran alone, and how long the work was shared.
    alone: Duration,
    shared: Duration,
    /// Whether a copy has ever had anything to do.
    helped: bool,
}

impl Undo {
    fn open(caller: usize) -> Result<Undo, String> {
        if variables::are_elsewhere() {
            return Err("a library of it has variables of which each thread has its own".into());
        }
        // What the program has printed already is no part of it.
        unsafe { sys::fflush(null_mut()) };
        let state = state();
        if state.world.is_none() {
            state.world = Some(World::new()?);
        }
        state.world.as_mut().unwrap().settle(caller)?;
        state.undoable = true;
        let blocks = TEAM[0].with(|blocks| *blocks);
        RESTS.store(true, Relaxed);
        MARK.store(blocks.used, Relaxed);
        watch::start();
        Ok(Undo {
            caller,
            blocks,
            back: Vec::new(),
            threads: state.threads.iter().map(|thread| (*thread, thread.save())).collect(),
            places: state.places.clone(),
            files: Files::now(ERRORS.load(Relaxed)),
            output: Output::keep()?,
            alone: Duration::ZERO,
            shared: Duration::ZERO,
            helped: false,
        })
    }

    /// Takes the memory as it is now as the base.
    fn settle(&mut self) -> Result<(), String> {
        let world = state().world.as_mut().unwrap();
        self.back.push(world.way_back()?);
        world.settle(self.caller)
    }

    /// All stays as it is now if it is good, and becomes what it was if not.
    fn close(&mut self, good: bool) {
        watch::stop();
        self.output.let_go(good);
        let later = std::mem::take(&mut *LATER.lock().unwrap());
        RESTS.store(false, Relaxed);
        MARK.store(0, Relaxed);
        let state = state();
        state.undoable = false;
        if good {
            return heap::catch_up(later);
        }
        self.files.go_back();
        TEAM[0].with(|blocks| *blocks = self.blocks);
        let world = state.world.as_mut().unwrap();
        let mut back = world.undo().is_ok() && self.back.iter().rev().all(|back| world.go_back(back));
        state.places = std::mem::take(&mut self.places);
        for (index, (thread, stack)) in self.threads.iter().enumerate() {
            state.threads[index] = *thread;
            back = back && thread.put_back(stack);
        }
        if !back {
            say("the program can't go on, as some of its memory is not there any more");
            unsafe { sys::_exit(70) };
        }
    }
}

/// What the program prints while that can still be undone.
struct Output([Option<(c_int, File)>; 2]);

impl Output {
    fn keep() -> Result<Output, String> {
        let keep = |file: c_int| unsafe {
            // How far it is would be of no use later, and does no harm twice.
            if file == 2 && sys::isatty(file) == 1 {
                return Ok(None);
            }
            let before = sys::dup(file);
            // It may be closed.
            if before < 0 { Ok(None) } else { memory_for(file).map(|kept| Some((before, kept))) }
        };
        Ok(Output([keep(1)?, keep(2)?]))
    }

    fn let_go(&mut self, good: bool) {
        unsafe { sys::fflush(null_mut()) };
        for (file, kept) in (1..).zip(&mut self.0) {
            let Some((before, kept)) = kept.take() else { continue };
            unsafe {
                sys::dup2(before, file);
                sys::close(before);
            }
            if good {
                write_to(file, &read_back(kept));
            }
        }
    }
}

/// From now on what goes to this file goes to memory.
fn memory_for(file: c_int) -> Result<File, String> {
    unsafe {
        let memory = sys::memfd_create(b"braid-said\0".as_ptr().cast(), 1);
        if memory < 0 || sys::dup2(memory, file) != file {
            return Err(format!("no file for what it prints: {}", std::io::Error::last_os_error()));
        }
        Ok(File::from_raw_fd(memory))
    }
}

/// Gives the C library a buffer for the standard output that is not part of the program's memory.
fn listen(by_line: bool) {
    const BUFFER: usize = 1 << 16;
    const BY_LINE: c_int = 1;
    let buffer = Box::leak(vec![0; BUFFER].into_boxed_slice());
    unsafe { sys::setvbuf(sys::stdout, buffer.as_mut_ptr(), if by_line { BY_LINE } else { 0 }, BUFFER) };
}

fn read_back(mut file: File) -> Vec<u8> {
    let mut text = Vec::new();
    let _ = file.seek(SeekFrom::Start(0)).and_then(|_| file.read_to_end(&mut text));
    text
}

/// What a copy has to know when it begins.
struct Copy {
    job: Job,
    members: Vec<usize>,
    home: Home,
    who: Who,
    port: u16,
    token: [u8; 16],
}

/// The whole life of a copy. It has a stack of its own, as it may not write to the program's.
unsafe extern "C" fn be_a_copy(copy: *mut c_void) {
    let Copy { job, members, mut home, who, port, token } = *Box::from_raw(copy.cast::<Copy>());
    let Who { number, life, host } = who;
    let quit = |why: String| -> ! {
        say(&format!("copy {number}: {why}"));
        sys::_exit(1)
    };
    // What it prints goes to memory and comes home with the rest. Nobody would read it where the copy is.
    let said = [1, 2].map(|file| memory_for(file).unwrap_or_else(|why| quit(why)));
    listen(false);
    let rope = Rope::new(&host, port, &token, number, life);
    let rope = rope.unwrap_or_else(|error| quit(format!("it can't reach the program at {host}: {error}")));
    let state = state();
    state.role = Role::Copy(rope);
    let world = state.world.as_mut().unwrap();
    world.part().unwrap_or_else(|why| quit(why));
    // After a loop that the compiler has shared out nothing is called when the threads put a sum together.
    threads::guard(world.guarded().into_iter());
    let from = TEAM[number as usize].with(|blocks| {
        blocks.renew();
        blocks.used
    });
    MARK.store(from, Relaxed);
    LATER.lock().unwrap().clear();
    let files = Files::now(ERRORS.load(Relaxed));
    watch::start();
    let mut ran = share(job, &members, number);
    watch::stop();
    // This writes what is still to be written, so that it shows.
    sys::fflush(null_mut());
    if ran.is_ok() && files != Files::now(ERRORS.load(Relaxed)) {
        ran = Err("it uses a file".into());
    }
    let state = self::state();
    let Role::Copy(rope) = &mut state.role else { quit("it is no copy".into()) };
    let ran = ran.unwrap_or_else(|why| {
        rope.failed(&why);
        home.leave();
        sys::_exit(1)
    });
    let end = TEAM[number as usize].with(|blocks| blocks.used);
    let done = Done {
        patch: state.world.as_ref().unwrap().patch(number).unwrap_or_else(|why| quit(why)),
        heap: (from, std::slice::from_raw_parts(from as *const u8, end - from).to_vec()),
        freed: std::mem::take(&mut *LATER.lock().unwrap()),
        said: said.map(read_back),
        threads: ran.iter().map(|index| (state.threads[*index], state.threads[*index].save())).collect(),
    };
    if let Err(error) = rope.done(&done) {
        quit(format!("the program did not take what it did: {error}"));
    }
    home.leave();
    sys::_exit(0)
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
    let overlap = |changed: &[&Patch], size| {
        let all = |patches: &[&Patch]| patches.iter().map(|it| (*it).clone()).collect::<Vec<_>>();
        overlap(&all(changed), || size)
    };
    let (left, right) = (patch(0, &[(0, 4), (100, 108)]), patch(1, &[(4, 8), (108, 112)]));
    assert_eq!(overlap(&[&left, &right], 1), None);
    assert_eq!(overlap(&[&left, &right], 4), None);
    assert_eq!(overlap(&[&left, &right], 8), Some(0));
    assert_eq!(overlap(&[&right, &patch(2, &[(8, 16), (120, 121)])], 8), None);
    // One copy's long run is over many of another one's, and a third one comes in between.
    let (long, short) = (patch(0, &[(0, 1000)]), patch(1, &[(2000, 2008)]));
    assert_eq!(overlap(&[&long, &short, &patch(2, &[(992, 993)])], 1), Some(992));
    assert_eq!(overlap(&[&long, &short, &patch(2, &[(1000, 1001)])], 8), None);
}
