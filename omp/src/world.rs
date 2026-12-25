//! All memory that the threads of an OpenMP program share, as it was at one moment and as it is now.
//!
//! That is every page of the process that can be written and is not for one thread or one library alone: the heap,
//! the program's global variables, and what is on the main thread's stack from the caller of the parallel region
//! up. It works as in `braid::arena`: each piece becomes a private mapping of a memory file, at the address where
//! it was. The first write to a page gives the process a page of its own, and the file keeps the old one.
//!
//! The unit is the byte, as in C, where two threads may write neighbouring bytes of one word. If two copies
//! changed the same byte the program would have a race with threads, or it uses atomics. Then nothing is merged.

use crate::hub::LISTENER;
use crate::sys::*;
use crate::{heap, sys};
use braid::arena::is_written;
use braid::patch::{merge, PAGE};
use braid::{Layout, Patch, Refused, Region, Rule};
use std::ffi::{c_int, c_void, CStr};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::{atomic::Ordering::Relaxed, Mutex};
use std::time::{Duration, Instant};
use std::{ptr, slice};

/// As much as the file can hold. It takes only what is in it.
const LEN: usize = 1 << 40;
/// The first part of the file is for the stack, which is copied and not mapped: this runs on it.
const STACK: usize = 1 << 30;
const NAME: &CStr = unsafe { CStr::from_bytes_with_nul_unchecked(b"braid-world\0") };

/// From the first address to the one behind the last.
pub type Span = (usize, usize);

struct View {
    /// Where it is in the file.
    at: usize,
    mine: usize,
    len: usize,
}

pub struct World {
    file: File,
    base: *mut u8,
    /// What is behind this in the file was never used.
    next: usize,
    /// Where the pieces are in the file, each as it was made.
    pieces: Vec<Span>,
    views: Vec<View>,
    /// From the caller's frame to the end.
    stack: Span,
    layout: Layout,
}

/// The stacks of all threads but the main one, and how many there are.
static STACKS: Mutex<Vec<Span>> = Mutex::new(Vec::new());
/// What the loader had mapped before the program began: the main thread's variables, and its own lists.
static EARLY: Mutex<Vec<Span>> = Mutex::new(Vec::new());

/// Something that happened on the system's side, with what was tried.
fn system(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

/// Remembers the stack of a new thread.
pub fn add_stack(thread: std::ffi::c_ulong) {
    let (mut attr, mut at, mut len) = (Room::new(), 0, 0);
    unsafe {
        if pthread_getattr_np(thread, &mut attr) == 0 {
            pthread_attr_getstack(&attr, &mut at, &mut len);
            pthread_attr_destroy(&mut attr);
        }
    }
    STACKS.lock().unwrap().push((at, at + len));
}

/// Called once, before the program begins.
pub fn remember_early() {
    let theirs = objects().1;
    let early = maps().unwrap_or_default().into_iter().filter(|it| it.is_ours() && it.path.is_empty());
    *EARLY.lock().unwrap() = early.flat_map(|it| without(it.span, &theirs)).collect();
}

/// Waits until the real library's threads sleep. When a region is over for the program they are still on their way to
/// where they wait for the next one, and sign in there. If one did that while the memory is copied and put elsewhere,
/// it would be lost, and all would wait for that thread forever.
fn wait_for_rest() -> Result<(), String> {
    let until = Instant::now() + Duration::from_millis(500);
    let mut before = None;
    loop {
        let now = sleepers();
        // Twice the same: one that slept when it was looked at may have been woken by one that was looked at later.
        if now.is_some() && now == before {
            return Ok(());
        }
        if Instant::now() > until {
            return Err("its other threads don't go to sleep after a region, as with OMP_WAIT_POLICY=active".into());
        }
        before = now;
        std::thread::sleep(Duration::from_micros(50));
    }
}

/// Where each of the other threads sleeps, or None if one does not, or not as if it waited for others.
fn sleepers() -> Option<Vec<(c_int, String)>> {
    const FUTEX: &str = "202";
    let awake = [unsafe { gettid() }, LISTENER.load(Relaxed)];
    let mut all = Vec::new();
    for task in fs::read_dir("/proc/self/task").ok()? {
        let number: c_int = task.ok()?.file_name().to_str()?.parse().ok()?;
        if awake.contains(&number) {
            continue;
        }
        // The number of the system call that it is in and what it was given, or `running`.
        let call = fs::read_to_string(format!("/proc/self/task/{number}/syscall")).ok()?;
        let mut words = call.split(' ');
        if words.next()? != FUTEX {
            return None;
        }
        all.push((number, words.next()?.to_owned()));
    }
    Some(all)
}

struct Mapped {
    span: Span,
    shared: bool,
    writable: bool,
    runs: bool,
    at: usize,
    path: String,
}

impl Mapped {
    fn is_ours(&self) -> bool {
        self.writable && !self.shared
    }
}

fn maps() -> Option<Vec<Mapped>> {
    let text = fs::read_to_string("/proc/self/maps").ok()?;
    let line = |line: &str| {
        let mut words = line.splitn(6, ' ');
        let (from, to) = words.next()?.split_once('-')?;
        let number = |text| usize::from_str_radix(text, 16).ok();
        let rights = words.next()?;
        let at = number(words.next()?)?;
        let path = words.nth(2).unwrap_or("").trim().to_owned();
        let (shared, writable, runs) = (rights.ends_with('s'), rights.starts_with("rw"), rights.starts_with("r-x"));
        Some(Mapped { span: (number(from)?, number(to)?), shared, writable, runs, at, path })
    };
    text.lines().map(line).collect()
}

/// The memory of the system's libraries and of this one, and that of the program and its own libraries.
fn objects() -> (Vec<Span>, Vec<Span>) {
    struct Found(Vec<Span>, Vec<Span>);
    extern "C" fn each(it: *const Loaded, _: usize, found: *mut c_void) -> c_int {
        let (it, found) = unsafe { (&*it, &mut *found.cast::<Found>()) };
        let name = unsafe { it.name.as_ref() }.map(|name| unsafe { CStr::from_ptr(name) }.to_string_lossy());
        let name = name.unwrap_or_default();
        let parts = unsafe { slice::from_raw_parts(it.parts, it.count.into()) };
        let here = each as *const () as usize;
        let spans = |part: &Part| {
            let at = it.base + part.at as usize;
            (at & !(PAGE - 1), (at + part.len as usize + PAGE - 1) & !(PAGE - 1))
        };
        const LOAD: u32 = 1;
        let spans: Vec<Span> = parts.iter().filter(|part| part.kind == LOAD).map(spans).collect();
        let system = ["/lib", "/usr/lib"].iter().any(|start| name.starts_with(start))
            || ["libgomp", "libomp", "libiomp", "linux-vdso"].iter().any(|part| name.contains(part))
            || spans.iter().any(|span| (span.0..span.1).contains(&here));
        if system { &mut found.0 } else { &mut found.1 }.extend(spans);
        0
    }
    let mut found = Found(Vec::new(), Vec::new());
    unsafe { dl_iterate_phdr(each, ptr::addr_of_mut!(found).cast()) };
    (found.0, found.1)
}

/// The memory of the program and of its own libraries.
pub fn own() -> Vec<Span> {
    objects().1
}

/// What is left of a span without others.
fn without(span: Span, others: &[Span]) -> Vec<Span> {
    let mut left = vec![span];
    for other in others {
        left = left
            .into_iter()
            .flat_map(|it| [(it.0, it.1.min(other.0)), (it.0.max(other.1), it.1)])
            .filter(|it| it.0 < it.1)
            .collect();
    }
    left.dedup();
    left
}

/// Where the code of the program is, of its own libraries, and of the one for mathematics.
pub fn code() -> Vec<Span> {
    let own = objects().1;
    let is_code = |it: &Mapped| {
        let name = it.path.rsplit('/').next().unwrap_or("");
        it.runs && (name.starts_with("libm.") || own.iter().any(|span| span.0 < it.span.1 && it.span.0 < span.1))
    };
    maps().unwrap_or_default().into_iter().filter(is_code).map(|it| it.span).collect()
}

/// How large the numbers are that the program or a library of its own changes atomically. 1 if it has none.
pub fn largest_atomic() -> u64 {
    let code = code().into_iter().map(|(from, to)| unsafe { slice::from_raw_parts(from as *const u8, to - from) });
    code.map(crate::x86::largest_atomic).max().unwrap_or(1)
}

/// Bytes as they were, and where.
pub struct Back {
    places: Vec<(u64, usize)>,
    bytes: Vec<u8>,
}

impl Back {
    fn new<'a>(runs: impl Iterator<Item = (u64, &'a [u8])>) -> Back {
        let mut back = Back { places: Vec::new(), bytes: Vec::new() };
        for (at, bytes) in runs {
            back.places.push((at, bytes.len()));
            back.bytes.extend_from_slice(bytes);
        }
        back
    }

    fn runs(&self) -> impl Iterator<Item = (u64, &[u8])> {
        let mut from = 0;
        self.places.iter().map(move |(at, len)| {
            from += len;
            (*at, &self.bytes[from - len..from])
        })
    }
}

impl World {
    pub fn new() -> Result<World, String> {
        let file = unsafe { memfd_create(NAME.as_ptr(), 1) };
        if file < 0 {
            return Err(system("no memory file"));
        }
        let file = unsafe { File::from_raw_fd(file) };
        file.set_len(LEN as u64).map_err(|error| format!("no memory file: {error}"))?;
        let base = unsafe { mmap(ptr::null_mut(), LEN, READ_WRITE, SHARED | NORESERVE, file.as_raw_fd(), 0) };
        if base as isize == -1 {
            return Err(system("no view of the memory file"));
        }
        let (pieces, views) = (Vec::new(), Vec::new());
        Ok(World { file, base: base.cast(), next: STACK, pieces, views, stack: (0, 0), layout: Layout::default() })
    }

    /// Takes the memory as it is now for the base. `caller` is an address in the frame that called the region, or
    /// just below it. Only this thread may run.
    pub fn settle(&mut self, caller: usize) -> Result<(), String> {
        self.look(caller)?;
        self.fix()?;
        self.renew()
    }

    /// From now on this copy has a base of its own. Copies that are processes share the file.
    pub fn part(&mut self) -> Result<(), String> {
        let flags = PRIVATE | FIXED | NORESERVE;
        let base = unsafe { mmap(self.base.cast(), LEN, READ_WRITE, flags, self.file.as_raw_fd(), 0) };
        if base == self.base.cast() { Ok(()) } else { Err(system("no base of its own")) }
    }

    /// Finds the pieces. The kernel knows best what the program has mapped by now.
    fn look(&mut self, caller: usize) -> Result<(), String> {
        wait_for_rest()?;
        let threads = fs::read_dir("/proc/self/task").map_or(0, |all| all.count());
        let stacks = STACKS.lock().unwrap().clone();
        if threads != stacks.len() + 1 {
            return Err("some of its threads have ended, and their memory can't be told apart any more".into());
        }
        let mut others = objects().0;
        others.extend(stacks);
        others.extend(EARLY.lock().unwrap().iter());
        others.push(crate::threads::span());
        others.push(heap::OWN.with(|blocks| (blocks.start & !(PAGE - 1), blocks.end())));
        for place in &heap::TEAM {
            place.with(|blocks| {
                blocks.used = (blocks.used + PAGE - 1) & !(PAGE - 1);
                others.push((blocks.used, blocks.end()));
            });
        }
        let maps = maps().ok_or("/proc/self/maps can't be read")?;
        let (mut views, mut new, mut top) = (Vec::<View>::new(), Vec::new(), 0);
        for it in maps.iter().filter(|it| it.is_ours()) {
            let (from, to) = it.span;
            if it.path == "[stack]" {
                top = to;
            } else if it.path.contains(NAME.to_str().unwrap()) {
                // A piece that the program made longer goes on in the file where something else may be.
                let whole = self.pieces.iter().any(|piece| piece.0 <= it.at && it.at + (to - from) <= piece.1);
                if whole {
                    views.push(View { at: it.at, mine: from, len: to - from });
                } else {
                    new.push((from, to));
                }
            } else {
                new.extend(without(it.span, &others));
            }
        }
        if !(caller < top && top - caller <= STACK) {
            return Err("the region is not called from the main thread's stack".into());
        }
        views.sort_unstable_by_key(|view| view.at);
        while let Some(two) = views.windows(2).position(|two| two[0].at + two[0].len > two[1].at) {
            let view = views.remove(two + 1);
            new.push((view.mine, view.mine + view.len));
        }
        // What the program has given back takes no memory here either.
        let gone = |piece: &Span| !views.iter().any(|view| view.at < piece.1 && piece.0 < view.at + view.len);
        for piece in self.pieces.iter().filter(|piece| gone(piece)) {
            let (at, len) = (piece.0 as i64, (piece.1 - piece.0) as i64);
            unsafe { fallocate(self.file.as_raw_fd(), PUNCH_HOLE, at, len) };
        }
        self.pieces.retain(|piece| !gone(piece));
        let there: Vec<_> = new.iter().map(|span| present(*span)).collect::<Result<_, _>>()?;
        let need = there.iter().map(Vec::len).sum::<usize>() * PAGE;
        let free = available().ok_or("/proc/meminfo can't be read")?;
        // Now for the base, and later once more for what is written.
        if need > free / 10 * 9 {
            let (need, free) = (need >> 20, free >> 20);
            return Err(format!("it needs {need} MiB for a second copy of its memory, and {free} are free"));
        }
        for (span, there) in new.into_iter().zip(there) {
            views.push(self.adopt(span, &there)?);
        }
        self.views = views;
        self.stack = (caller, top);
        Ok(())
    }

    /// Puts the file behind memory that is in use, with what is in it.
    fn adopt(&mut self, (from, to): Span, there: &[usize]) -> Result<View, String> {
        let (at, len) = (self.next, to - from);
        // With a gap, so that the kernel never sees two pieces as one.
        self.next = (at + len + PAGE + (1 << 20) - 1) & !((1 << 20) - 1);
        if self.next > LEN {
            return Err("the memory file is full".into());
        }
        for page in there {
            let offset = page * PAGE;
            unsafe { copy_page(from + offset, self.base as usize + at + offset) };
        }
        self.map(from, at, len)?;
        self.pieces.push((at, at + len));
        Ok(View { at, mine: from, len })
    }

    fn map(&self, to: usize, at: usize, len: usize) -> Result<(), String> {
        let flags = PRIVATE | FIXED | NORESERVE;
        let done = unsafe { mmap(to as *mut c_void, len, READ_WRITE, flags, self.file.as_raw_fd(), at as i64) };
        if done as usize == to { Ok(()) } else { Err(system("memory can't be mapped")) }
    }

    /// Copies these pages to the base, and the stack.
    fn keep(&mut self, written: &[usize]) {
        for at in written.iter().map(|page| page * PAGE).filter(|at| *at >= STACK) {
            unsafe { copy_page(self.mine(at), self.base as usize + at) };
        }
        let (from, to) = self.stack;
        unsafe { ptr::copy_nonoverlapping(from as *const u8, self.base, to - from) };
    }

    /// Makes the memory as it is now the base.
    fn fix(&mut self) -> Result<(), String> {
        let written = self.written()?;
        self.keep(&written);
        self.layout = Layout::default();
        let mut add = |at: usize, len: usize| {
            let good = self.layout.add(Region { at: at as u64, len: len as u64, grain: 1, rule: Rule::One });
            assert!(good, "the pieces of the memory overlap");
        };
        add(0, self.stack.1 - self.stack.0);
        self.views.iter().for_each(|view| add(view.at, view.len));
        Ok(())
    }

    /// Gives up what was written since the base was taken.
    pub fn undo(&mut self) -> Result<(), String> {
        let (from, to) = self.stack;
        unsafe { ptr::copy_nonoverlapping(self.base, from as *mut u8, to - from) };
        self.renew()
    }

    fn renew(&self) -> Result<(), String> {
        self.views.iter().try_for_each(|view| self.map(view.mine, view.at, view.len))
    }

    /// Where in the process this place of the file is.
    fn mine(&self, at: usize) -> usize {
        if at < STACK {
            return self.stack.0 + at;
        }
        let view = &self.views[self.views.partition_point(|view| view.at <= at) - 1];
        view.mine + (at - view.at)
    }

    /// The pages of the file that may have been changed in the process, in order.
    fn written(&self) -> Result<Vec<usize>, String> {
        let mut all: Vec<usize> = (0..(self.stack.1 - self.stack.0 + PAGE - 1) / PAGE).collect();
        for view in &self.views {
            let entries = pagemap((view.mine, view.mine + view.len))?;
            all.extend((view.at / PAGE..).zip(entries).filter(|(_, entry)| is_written(*entry)).map(|(page, _)| page));
        }
        Ok(all)
    }

    /// What was changed since the base was taken.
    pub fn patch(&self, copy: u32) -> Result<Patch, String> {
        let written = self.written()?;
        Ok(Patch::over(copy, &self.layout, &written, |place| unsafe {
            let base = slice::from_raw_parts(self.base.add(place.start), place.len());
            (base, slice::from_raw_parts(self.mine(place.start) as *const u8, place.len()))
        }))
    }

    /// What leads from the memory as it is now to the base, also once that is a later one.
    pub fn way_back(&self) -> Result<Back, String> {
        let written = self.written()?;
        let patch = Patch::over(0, &self.layout, &written, |place| unsafe {
            let base = slice::from_raw_parts(self.base.add(place.start), place.len());
            (slice::from_raw_parts(self.mine(place.start) as *const u8, place.len()), base)
        });
        Ok(Back::new(patch.runs()))
    }

    /// What leads back to the base from what it will be with these patches.
    pub fn before(&self, patches: &[Patch]) -> Back {
        let base = |at: u64, len| unsafe { slice::from_raw_parts(self.base.add(at as usize), len) };
        Back::new(patches.iter().flat_map(Patch::runs).map(|(at, bytes)| (at, base(at, bytes.len()))))
    }

    /// Where the program's global variables are, and what is on the main thread's stack.
    pub fn guarded(&self) -> Vec<Span> {
        let own = objects().1;
        let global = |view: &&View| own.iter().any(|span| span.0 <= view.mine && view.mine < span.1);
        let stack = (self.stack.0 & !(PAGE - 1), self.stack.1);
        self.views.iter().filter(global).map(|view| (view.mine, view.mine + view.len)).chain([stack]).collect()
    }

    /// Takes in every patch, the program's own among them, or says why that can't be and changes nothing.
    pub fn take_in(&mut self, patches: Vec<Patch>) -> Result<Result<(), Refused>, String> {
        let end = self.views.last().map_or(STACK, |view| view.at + view.len);
        let base = unsafe { slice::from_raw_parts_mut(self.base, end) };
        if let Err(refused) = merge(base, &self.layout, patches) {
            return Ok(Err(refused));
        }
        self.undo().map(Ok)
    }

    /// Goes a way back that `way_back` or `before` has found. False if some of the memory is not there any more.
    pub fn go_back(&mut self, back: &Back) -> bool {
        let there = |(at, bytes): (u64, &[u8])| {
            let end = at + bytes.len() as u64;
            self.layout.regions().iter().any(|region| region.at <= at && end <= region.at + region.len)
        };
        if !back.runs().all(there) {
            return false;
        }
        for (at, bytes) in back.runs() {
            // A run can go on over the edge of a page, but not over that of a piece.
            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), self.mine(at as usize) as *mut u8, bytes.len()) };
        }
        true
    }

    /// The most bytes a patch of this memory can take.
    pub fn most(&self) -> u64 {
        let all = self.stack.1 - self.stack.0 + self.views.iter().map(|view| view.len).sum::<usize>();
        Patch::most(all)
    }

    /// Says for a person what is at this place of the file.
    pub fn name(&self, at: u64) -> String {
        let mine = self.mine(at as usize);
        if (at as usize) < STACK {
            return format!("a local variable, {} bytes above the region's caller", at);
        }
        match sys::symbol(mine) {
            (_, Some(name)) => format!("the global variable {name}"),
            (file, None) if !file.is_empty() => format!("a global variable of {file}"),
            _ => format!("memory at {mine:#x}"),
        }
    }
}

unsafe fn copy_page(from: usize, to: usize) {
    let (from, to) = (from as *const u8, to as *mut u8);
    // Pages that are the same stay untouched, so they take no memory.
    if slice::from_raw_parts(from, PAGE) != slice::from_raw_parts(to, PAGE) {
        ptr::copy_nonoverlapping(from, to, PAGE);
    }
}

/// The kernel's entries for the pages of a span.
fn pagemap(span: Span) -> Result<Vec<u64>, String> {
    let read = || {
        let mut file = File::open("/proc/self/pagemap")?;
        file.seek(SeekFrom::Start((span.0 / PAGE * 8) as u64))?;
        let mut entries = vec![0; (span.1 - span.0) / PAGE];
        let bytes = unsafe { slice::from_raw_parts_mut(entries.as_mut_ptr().cast::<u8>(), entries.len() * 8) };
        file.read_exact(bytes).map(|()| entries)
    };
    read().map_err(|error: std::io::Error| format!("/proc/self/pagemap can't be read: {error}"))
}

/// The pages of a span, from 0, that have anything in them.
fn present(span: Span) -> Result<Vec<usize>, String> {
    const PRESENT_OR_SWAPPED: u64 = 3 << 62;
    Ok((0..).zip(pagemap(span)?).filter(|(_, entry)| entry & PRESENT_OR_SWAPPED != 0).map(|(page, _)| page).collect())
}

fn available() -> Option<usize> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find_map(|line| line.strip_prefix("MemAvailable:"))?;
    line.trim().trim_end_matches(" kB").parse::<usize>().ok().map(|kib| kib << 10)
}
