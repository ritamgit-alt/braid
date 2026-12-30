//! What is used of the C library and its loader.

use std::ffi::{c_char, c_int, c_short, c_ulong, c_void, CStr};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Asks fcntl for another number of a file, from a given one up, that is closed when a program is started.
pub const DUPLICATE: c_int = 1030;
pub const READ: c_int = 1;
pub const READ_WRITE: c_int = 1 | 2;
pub const SHARED: c_int = 0x01;
pub const PRIVATE: c_int = 0x02;
pub const FIXED: c_int = 0x10;
pub const ANONYMOUS: c_int = 0x20;
/// Linux otherwise takes the whole of a mapping for memory that will be used.
pub const NORESERVE: c_int = 0x4000;
pub const DONTNEED: c_int = 4;
pub const PUNCH_HOLE: c_int = 1 | 2;
pub const NEXT: *mut c_void = -1isize as *mut c_void;
pub const POLLIN: c_short = 1;
pub const POLLOUT: c_short = 4;
pub const SIGKILL: c_int = 9;
pub const NOHANG: c_int = 1;
pub const SIGSEGV: c_int = 11;
pub const SA_SIGINFO: c_int = 4;
pub const SA_NODEFER: c_int = 0x4000_0000;
pub const SA_RESTART: c_int = 0x1000_0000;
/// One of those that have no meaning of their own.
pub const SIGNAL: c_int = 58;
/// The time that the calling thread has worked.
pub const THREAD_TIME: c_int = 3;
/// A timer's signal goes to one thread.
pub const THREAD: c_int = 4;
pub const FROM_START: c_int = 0;
pub const FROM_HERE: c_int = 1;

/// A type of C whose size is enough to know.
#[repr(C, align(16))]
pub struct Room([u8; 256]);

impl Room {
    pub const fn new() -> Room {
        Room([0; 256])
    }
}

#[repr(C)]
pub struct Symbol {
    pub file: *const c_char,
    pub base: *mut c_void,
    pub name: *const c_char,
    pub at: *mut c_void,
}

/// struct dl_phdr_info
#[repr(C)]
pub struct Loaded {
    pub base: usize,
    pub name: *const c_char,
    pub parts: *const Part,
    pub count: u16,
    pub loaded: u64,
    pub unloaded: u64,
    pub number: usize,
    /// Where the calling thread has the variables of this file that each thread has for itself.
    pub variables: usize,
}

#[repr(C)]
pub struct Part {
    pub kind: u32,
    pub flags: u32,
    pub offset: u64,
    pub at: u64,
    pub physical: u64,
    pub file_len: u64,
    pub len: u64,
    pub align: u64,
}

/// struct sigaction
#[repr(C)]
pub struct Handler {
    pub handler: usize,
    pub mask: [u64; 16],
    pub flags: c_int,
    pub restorer: usize,
}

/// struct sigevent
#[repr(C)]
pub struct Event {
    pub value: usize,
    pub signal: c_int,
    pub notify: c_int,
    pub thread: c_int,
    pub rest: [c_int; 11],
}

#[repr(C)]
pub struct Poll {
    pub file: c_int,
    pub events: c_short,
    pub found: c_short,
}

pub type Start = extern "C" fn(*mut c_void) -> *mut c_void;

extern "C" {
    pub fn mmap(at: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
    pub fn mprotect(at: *mut c_void, len: usize, prot: c_int) -> c_int;
    pub fn sigaction(signal: c_int, new: *const Handler, old: *mut Handler) -> c_int;
    pub fn madvise(at: *mut c_void, len: usize, advice: c_int) -> c_int;
    pub fn memfd_create(name: *const c_char, flags: u32) -> c_int;
    pub fn fallocate(file: c_int, mode: c_int, at: i64, len: i64) -> c_int;
    pub fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    pub fn dladdr(at: *const c_void, symbol: *mut Symbol) -> c_int;
    pub fn dl_iterate_phdr(
        each: extern "C" fn(*const Loaded, usize, *mut c_void) -> c_int, data: *mut c_void,
    ) -> c_int;
    pub fn pthread_self() -> c_ulong;
    pub fn pthread_getattr_np(thread: c_ulong, attr: *mut Room) -> c_int;
    pub fn pthread_attr_getstack(attr: *const Room, at: *mut usize, len: *mut usize) -> c_int;
    pub fn pthread_attr_destroy(attr: *mut Room) -> c_int;
    pub fn poll(files: *mut Poll, count: c_ulong, milliseconds: c_int) -> c_int;
    pub fn fork() -> c_int;
    pub fn setsid() -> c_int;
    pub fn waitpid(process: c_int, status: *mut c_int, options: c_int) -> c_int;
    pub fn kill(process: c_int, signal: c_int) -> c_int;
    pub fn _exit(code: c_int) -> !;
    pub fn dup(file: c_int) -> c_int;
    pub fn dup2(from: c_int, to: c_int) -> c_int;
    pub fn close(file: c_int) -> c_int;
    pub fn isatty(file: c_int) -> c_int;
    pub fn lseek(file: c_int, at: i64, from: c_int) -> i64;
    pub fn gettid() -> c_int;
    pub fn timer_create(clock: c_int, event: *const Event, timer: *mut usize) -> c_int;
    pub fn timer_settime(timer: usize, flags: c_int, new: *const [[i64; 2]; 2], old: *mut [[i64; 2]; 2]) -> c_int;
    pub fn timer_delete(timer: usize) -> c_int;
    pub fn fcntl(file: c_int, what: c_int, ...) -> c_int;
    pub fn fflush(stream: *mut c_void) -> c_int;
    pub fn setvbuf(stream: *mut c_void, buffer: *mut c_char, mode: c_int, len: usize) -> c_int;
    pub fn setsockopt(file: c_int, level: c_int, name: c_int, value: *const c_void, len: u32) -> c_int;
    pub static stdout: *mut c_void;
    pub static stderr: *mut c_void;

    pub fn __libc_malloc(len: usize) -> *mut c_void;
    pub fn __libc_calloc(count: usize, len: usize) -> *mut c_void;
    pub fn __libc_realloc(old: *mut c_void, len: usize) -> *mut c_void;
    pub fn __libc_memalign(align: usize, len: usize) -> *mut c_void;
    pub fn __libc_free(old: *mut c_void);
}

/// The function of that name in the libraries behind this one. `known` keeps where it is.
pub fn real(known: &AtomicUsize, name: &str) -> usize {
    let mut at = known.load(Ordering::Relaxed);
    if at == 0 {
        assert!(name.ends_with('\0'));
        at = unsafe { dlsym(NEXT, name.as_ptr().cast()) } as usize;
        if at == 0 {
            eprintln!("braid: the program calls {}, and no library has it", name.trim_end_matches('\0'));
            unsafe { _exit(127) };
        }
        known.store(at, Ordering::Relaxed);
    }
    at
}

/// The same with its type: real!(name: fn(arguments) -> result).
#[macro_export]
macro_rules! real {
    ($name:ident: fn($($of:ty),*) $(-> $back:ty)?) => {{
        static KNOWN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let at = $crate::sys::real(&KNOWN, concat!(stringify!($name), "\0"));
        std::mem::transmute::<usize, unsafe extern "C" fn($($of),*) $(-> $back)?>(at)
    }};
}

/// The file that the code at this address is from, and the function if it has a name there.
pub fn symbol(at: usize) -> (String, Option<String>) {
    let (none, nowhere) = (std::ptr::null(), std::ptr::null_mut());
    let mut it = Symbol { file: none, base: nowhere, name: none, at: nowhere };
    if unsafe { dladdr(at as *const c_void, &mut it) } == 0 {
        return (String::new(), None);
    }
    let text = |at: *const c_char| {
        (!at.is_null()).then(|| unsafe { CStr::from_ptr(at) }.to_string_lossy().into_owned())
    };
    let file = text(it.file).unwrap_or_default();
    let name = text(it.name).or_else(|| look_up(&file, at.wrapping_sub(it.base as usize), at));
    (file, name)
}

/// The loader knows only what a program offers to its libraries. Its file has the other names, if they were not
/// taken out.
fn look_up(file: &str, offset: usize, at: usize) -> Option<String> {
    let bytes = std::fs::read(file).or_else(|_| std::fs::read("/proc/self/exe")).ok()?;
    let number = |at: usize, len: usize| {
        let mut wide = [0; 8];
        wide[..len].copy_from_slice(bytes.get(at..at + len)?);
        Some(u64::from_le_bytes(wide) as usize)
    };
    if bytes.get(..5)? != b"\x7fELF\x02" {
        return None;
    }
    // A program that is always loaded at one place has whole addresses in its file.
    const ALWAYS_THERE: usize = 2;
    let at = if number(16, 2)? == ALWAYS_THERE { at } else { offset };
    let (sections, size, count) = (number(40, 8)?, number(58, 2)?, number(60, 2)?);
    let place = |section: usize| {
        let head = sections + section * size;
        Some((number(head + 24, 8)?, number(head + 32, 8)?))
    };
    const SYMBOLS: usize = 2;
    let table = (0..count).find(|section| number(sections + section * size + 4, 4) == Some(SYMBOLS))?;
    let ((from, len), (names, _)) = (place(table)?, place(number(sections + table * size + 40, 4)?)?);
    let found = (from..from + len).step_by(24).find(|entry| {
        let (start, len) = (number(entry + 8, 8).unwrap_or(0), number(entry + 16, 8).unwrap_or(0));
        (start..start + len).contains(&at)
    })?;
    let name = bytes.get(names + number(found, 4)?..)?;
    let end = name.iter().position(|byte| *byte == 0)?;
    Some(String::from_utf8_lossy(&name[..end]).into_owned())
}
