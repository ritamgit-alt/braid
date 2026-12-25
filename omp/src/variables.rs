//! Variables of which each thread has its own: `threadprivate`, and `thread_local` in C++.
//!
//! The processor finds them through the register fs, and the compiler has put that straight into the program. So each
//! of a region's threads gets an area like the one that the C library made for the main thread, and fs points there
//! while it runs. Thread 0 is the main thread and has that one.
//!
//! What a thread leaves in its variables is there in the next region. Some regions are left to the real library, with
//! real threads. So the values are handed over whenever the program goes from one kind of region to the other.

use crate::sys::*;
use crate::{real, world};
use std::ffi::{c_int, c_uint, c_void};
use std::ptr::{addr_of, addr_of_mut, null_mut};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const PAGE: usize = 4096;

/// All that is found before the program begins, as distances from where fs points.
struct Kind {
    /// Where fs points for the main thread. 0 if the program has no such variables.
    main: usize,
    /// How far the variables of all libraries go down, and the C library's own things go up.
    down: usize,
    up: usize,
    /// How far down the program's own start, how many bytes they are, and with what they begin.
    own: usize,
    len: usize,
    image: (usize, usize),
    /// A library of the program's has some too. These are found in another way.
    others: bool,
}

static mut KIND: Kind = Kind { main: 0, down: 0, up: 0, own: 0, len: 0, image: (0, 0), others: false };
/// Whether the last region ran with the real library's threads, and whether any has run here.
static REAL: AtomicBool = AtomicBool::new(false);
static OURS: AtomicBool = AtomicBool::new(false);

fn kind() -> &'static Kind {
    unsafe { &*addr_of!(KIND) }
}

/// Called once, before the program begins.
pub fn find() {
    struct Found {
        first: bool,
        lowest: usize,
        kind: Kind,
        own: Vec<world::Span>,
    }
    extern "C" fn each(it: *const Loaded, _: usize, found: *mut c_void) -> c_int {
        const THREAD_VARIABLES: u32 = 7;
        const LOAD: u32 = 1;
        let (it, found) = unsafe { (&*it, &mut *found.cast::<Found>()) };
        let parts = unsafe { std::slice::from_raw_parts(it.parts, it.count.into()) };
        let is_program = std::mem::take(&mut found.first);
        let Some(part) = parts.iter().find(|part| part.kind == THREAD_VARIABLES && part.len > 0) else { return 0 };
        let start = it.base + parts.iter().find(|part| part.kind == LOAD).map_or(0, |part| part.at as usize);
        if it.variables != 0 {
            found.lowest = found.lowest.min(it.variables);
        }
        if is_program {
            let image = (it.base + part.at as usize, part.file_len as usize);
            found.kind = Kind { own: it.variables, len: part.len as usize, image, ..EMPTY };
        } else if found.own.iter().any(|span| (span.0..span.1).contains(&start)) {
            found.kind.others = true;
        }
        0
    }
    const EMPTY: Kind = Kind { main: 0, down: 0, up: 0, own: 0, len: 0, image: (0, 0), others: false };
    let mut found = Found { first: true, lowest: usize::MAX, kind: EMPTY, own: world::own() };
    unsafe {
        dl_iterate_phdr(each, addr_of_mut!(found).cast());
        let mut kind = found.kind;
        if kind.len > 0 {
            let main = here();
            // What the C library keeps for a thread has another size in each version, and the library says it.
            let size = dlsym(null_mut(), "_thread_db_sizeof_pthread\0".as_ptr().cast()).cast::<u32>();
            let size = if size.is_null() { 2304 } else { (*size as usize).clamp(1024, PAGE) };
            (kind.main, kind.down, kind.up, kind.own) = (main, main - found.lowest, size, main - kind.own);
        }
        *addr_of_mut!(KIND) = kind;
    }
}

pub fn are_there() -> bool {
    kind().main != 0
}

pub fn are_elsewhere() -> bool {
    kind().others
}

/// How many bytes one more thread takes for them.
pub fn size() -> usize {
    let round = |len: usize| (len + PAGE - 1) & !(PAGE - 1);
    if are_there() { round(kind().down) + round(kind().up + PAGE) } else { 0 }
}

/// Where fs has to point for a thread whose area ends there. It is at the same place in its page as the main thread's,
/// so everything has the alignment that it needs.
fn place(number: usize, end: usize) -> usize {
    let (kind, page) = (kind(), !(PAGE - 1));
    if number == 0 { kind.main } else { end - ((kind.up + 2 * PAGE - 1) & page) + (kind.main & !page) }
}

fn is_ready(at: usize) -> bool {
    // What fs points to is the address itself.
    unsafe { *(at as *const usize) == at }
}

/// Makes the area as the main thread's is now, all but the program's own variables.
unsafe fn renew(at: usize) {
    let Kind { main, down, up, own, len, .. } = *kind();
    let copy = |from: usize, to: usize| std::ptr::copy_nonoverlapping((main + from) as *const u8, (at + from) as _, to);
    // Distances down are taken as very large numbers here, and the sums come out right.
    copy(0usize.wrapping_sub(down), down - own);
    copy(0usize.wrapping_sub(own).wrapping_add(len), own - len);
    copy(0, up);
    *(at as *mut usize) = at;
}

fn own(at: usize) -> *mut u8 {
    (at - kind().own) as *mut u8
}

/// Before a thread begins with a region.
pub unsafe fn prepare(number: usize, end: usize) {
    let at = place(number, end);
    if !are_there() || number == 0 {
        return;
    }
    if !is_ready(at) {
        let (image, len) = kind().image;
        std::ptr::copy_nonoverlapping(image as *const u8, own(at), len);
        std::ptr::write_bytes(own(at).add(len), 0, kind().len - len);
    }
    renew(at);
}

/// From now on this thread's are used.
pub unsafe fn enter(number: usize, end: usize) {
    if are_there() {
        point(place(number, end));
    }
}

/// From now on the main thread's are used.
pub unsafe fn leave() {
    if are_there() {
        point(kind().main);
    }
}

/// What is in this thread's own. Nothing if it never had any.
pub fn save(number: usize, end: usize) -> Vec<u8> {
    let at = place(number, end);
    if !are_there() || !is_ready(at) {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(own(at), kind().len) }.to_vec()
}

pub fn put_back(number: usize, end: usize, bytes: &[u8]) -> bool {
    let at = place(number, end);
    if !are_there() || bytes.is_empty() {
        if are_there() && number > 0 {
            unsafe { *(at as *mut usize) = 0 };
        }
        return bytes.is_empty();
    }
    if bytes.len() != kind().len {
        return false;
    }
    unsafe {
        if number > 0 {
            renew(at);
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), own(at), bytes.len());
    }
    true
}

/// Runs this in each of the real library's threads.
unsafe fn in_each(body: unsafe extern "C" fn(*mut c_void), count: u32) {
    let run = real!(GOMP_parallel: fn(unsafe extern "C" fn(*mut c_void), *mut c_void, c_uint, c_uint));
    run(body, null_mut(), count, 0);
}

unsafe fn who() -> usize {
    real!(omp_get_thread_num: fn() -> c_int)() as usize
}

/// Before a region that runs here.
pub unsafe fn from_real(count: u32) {
    unsafe extern "C" fn take(_: *mut c_void) {
        let number = who();
        if number > 0 {
            let at = place(number, crate::threads::end(number));
            renew(at);
            std::ptr::copy_nonoverlapping(own(here()), own(at), kind().len);
        }
    }
    if are_there() && REAL.load(Relaxed) {
        in_each(take, count);
    }
}

/// Once a region has run here to its end.
pub fn ran_here() {
    REAL.store(false, Relaxed);
    OURS.store(true, Relaxed);
}

/// Before a region that runs with the real library's threads.
pub unsafe fn to_real(count: u32) {
    unsafe extern "C" fn give(_: *mut c_void) {
        let number = who();
        let at = place(number, crate::threads::end(number));
        if number > 0 && is_ready(at) {
            std::ptr::copy_nonoverlapping(own(at), own(here()), kind().len);
        }
    }
    if are_there() && OURS.swap(false, Relaxed) {
        in_each(give, count);
    }
    REAL.store(true, Relaxed);
}

/// Where fs points.
fn here() -> usize {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let at: usize;
        std::arch::asm!("mov {}, fs:[0]", out(reg) at, options(nostack, readonly, preserves_flags));
        at
    }
    #[cfg(not(target_arch = "x86_64"))]
    0
}

unsafe fn point(_at: usize) {
    #[cfg(target_arch = "x86_64")]
    {
        const ARCH_PRCTL: usize = 158;
        const SET_FS: usize = 0x1002;
        std::arch::asm!("syscall", inlateout("rax") ARCH_PRCTL => _, in("rdi") SET_FS, in("rsi") _at,
            out("rcx") _, out("r11") _, options(nostack));
    }
}
