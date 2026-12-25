//! Memory for the program while it is split, and for Braid itself.
//!
//! The C library's malloc keeps its lists in memory that would be merged, and its anchors in memory that would
//! not. So it rests from the moment the memory is taken as the base until all is merged or undone. Meanwhile the
//! program and each copy take new memory from places of their own, which lie apart in every one of them. What a
//! copy leaves there comes home to the same addresses, so pointers to it stay right.
//!
//! What this library needs itself never comes from the program's memory, which can be set back at any time.

use crate::sys::*;
use std::alloc::{GlobalAlloc, Layout};
use std::cell::UnsafeCell;
use std::ffi::{c_int, c_void};
use std::ptr::{self, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

/// As many as a fork can have.
pub const PLACES: usize = 64;
/// How much each has, in addresses. Only what is used takes memory.
const PLACE: usize = 1 << 34;
const CLASSES: usize = 48;
const HEAD: usize = 16;

/// Blocks have sizes that are powers of two. In front of what it hands out are the block's class and its start.
#[derive(Clone, Copy)]
pub struct Blocks {
    pub start: usize,
    /// What is behind this was never used.
    pub used: usize,
    end: usize,
    free: [usize; CLASSES],
}

pub struct Heap {
    lock: AtomicBool,
    blocks: UnsafeCell<Blocks>,
}

unsafe impl Sync for Heap {}

impl Heap {
    const fn new() -> Heap {
        let blocks = Blocks { start: 0, used: 0, end: 0, free: [0; CLASSES] };
        Heap { lock: AtomicBool::new(false), blocks: UnsafeCell::new(blocks) }
    }

    pub fn with<T>(&self, what: impl FnOnce(&mut Blocks) -> T) -> T {
        while self.lock.swap(true, Ordering::Acquire) {
            std::hint::spin_loop();
        }
        let done = what(unsafe { &mut *self.blocks.get() });
        self.lock.store(false, Ordering::Release);
        done
    }

    fn holds(&self, at: usize) -> bool {
        // Both are set once, before any block is handed out.
        let blocks = unsafe { &*self.blocks.get() };
        (blocks.start..blocks.end).contains(&at)
    }

    unsafe fn alloc(&self, len: usize, align: usize) -> *mut c_void {
        let align = align.max(HEAD);
        let more = if align > HEAD { align } else { 0 };
        let Some(whole) = len.checked_add(HEAD + more).and_then(usize::checked_next_power_of_two) else {
            return null_mut();
        };
        let class = whole.trailing_zeros().max(5) as usize;
        let start = self.with(|blocks| {
            if blocks.start == 0 {
                blocks.reserve(PLACE);
            }
            let start = *blocks.free.get(class)?;
            if start != 0 {
                blocks.free[class] = *(start as *const usize);
                return Some(start);
            }
            let start = blocks.used;
            let end = start.checked_add(1 << class).filter(|end| *end <= blocks.end)?;
            blocks.used = end;
            Some(start)
        });
        let Some(start) = start else { return null_mut() };
        let at = (start + HEAD + align - 1) & !(align - 1);
        *((at - HEAD) as *mut [usize; 2]) = [class, start];
        at as *mut c_void
    }

    unsafe fn free(&self, at: usize) {
        let [class, start] = *((at - HEAD) as *const [usize; 2]);
        if class >= 18 {
            // Whole pages, and not the one with the link to the next free block.
            let (from, to) = ((start + 2 * 4096 - 1) & !4095, (start + (1 << class)) & !4095);
            madvise(from as *mut c_void, to - from, DONTNEED);
        }
        self.with(|blocks| {
            *(start as *mut usize) = blocks.free[class];
            blocks.free[class] = start;
        });
    }
}

unsafe fn room(at: usize) -> usize {
    let [class, start] = *((at - HEAD) as *const [usize; 2]);
    start + (1 << class) - at
}

impl Blocks {
    fn reserve(&mut self, len: usize) {
        let flags = PRIVATE | ANONYMOUS | NORESERVE;
        let at = unsafe { mmap(null_mut(), len, READ_WRITE, flags, -1, 0) };
        if at as isize != -1 {
            // The first page has the block that starts at a page's edge, whatever its class.
            self.start = (at as usize + 4095) & !4095;
            self.used = self.start;
            self.end = at as usize + len;
        }
    }

    /// Nothing more is taken from blocks that were used before.
    pub fn renew(&mut self) {
        self.free = [0; CLASSES];
    }

    pub fn end(&self) -> usize {
        self.end
    }
}

/// Braid's own.
pub static OWN: Heap = Heap::new();
#[allow(clippy::declare_interior_mutable_const)]
const EMPTY: Heap = Heap::new();
/// One for the program and one for each copy, by number.
pub static TEAM: [Heap; PLACES] = [EMPTY; PLACES];

/// Who runs on the program's main thread.
pub static WHO: AtomicU32 = AtomicU32::new(PROGRAM);
pub const PROGRAM: u32 = 0;
pub const BRAID: u32 = 1;
/// The program while it is split, or a copy: this and its number.
pub const MEMBER: u32 = 2;
/// Whether the C library's malloc has to rest.
pub static RESTS: AtomicBool = AtomicBool::new(false);
pub static MAIN: AtomicUsize = AtomicUsize::new(0);
/// What was freed while that had to wait.
pub static LATER: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Reserves the addresses for all, or says that there are not enough.
pub fn reserve() -> bool {
    crate::threads::reserve() && TEAM.iter().all(|heap| heap.with(|blocks| {
        if blocks.start == 0 {
            blocks.reserve(PLACE);
        }
        blocks.start != 0
    }))
}

fn heap() -> Option<&'static Heap> {
    let who = WHO.load(Ordering::Relaxed);
    if who == PROGRAM {
        return None;
    }
    let main = unsafe { pthread_self() } as usize == MAIN.load(Ordering::Relaxed);
    Some(if main && who >= MEMBER { &TEAM[(who - MEMBER) as usize] } else { &OWN })
}

fn holder(at: usize) -> Option<(usize, &'static Heap)> {
    if OWN.holds(at) {
        return Some((usize::MAX, &OWN));
    }
    TEAM.iter().enumerate().find(|(_, heap)| heap.holds(at))
}

struct Own;

unsafe impl GlobalAlloc for Own {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        OWN.alloc(layout.size(), layout.align()).cast()
    }

    unsafe fn dealloc(&self, at: *mut u8, _: Layout) {
        OWN.free(at as usize)
    }
}

#[global_allocator]
static OURS: Own = Own;

#[no_mangle]
pub unsafe extern "C" fn malloc(len: usize) -> *mut c_void {
    match heap() {
        None => __libc_malloc(len),
        Some(heap) => heap.alloc(len, HEAD),
    }
}

#[no_mangle]
pub unsafe extern "C" fn calloc(count: usize, len: usize) -> *mut c_void {
    let Some(heap) = heap() else { return __libc_calloc(count, len) };
    let Some(len) = count.checked_mul(len) else { return null_mut() };
    let at = heap.alloc(len, HEAD);
    if !at.is_null() {
        ptr::write_bytes(at.cast::<u8>(), 0, len);
    }
    at
}

#[no_mangle]
pub unsafe extern "C" fn realloc(old: *mut c_void, len: usize) -> *mut c_void {
    let from = holder(old as usize);
    if old.is_null() {
        return malloc(len);
    }
    if from.is_none() && !RESTS.load(Ordering::Relaxed) {
        return __libc_realloc(old, len);
    }
    if len == 0 {
        free(old);
        return null_mut();
    }
    let had = malloc_usable_size(old);
    // A block of the program's that has room enough stays, also while malloc rests.
    if len <= had && (from.is_none() || len >= had / 4) {
        return old;
    }
    let new = malloc(len);
    if !new.is_null() {
        ptr::copy_nonoverlapping(old.cast::<u8>(), new.cast(), had.min(len));
        free(old);
    }
    new
}

#[no_mangle]
pub unsafe extern "C" fn free(at: *mut c_void) {
    if at.is_null() {
        return;
    }
    match holder(at as usize) {
        Some((usize::MAX, heap)) => heap.free(at as usize),
        // While it is split everyone gives back only what is its own, and what is new.
        Some((place, heap)) if !RESTS.load(Ordering::Relaxed) || is_new(place, at as usize) => heap.free(at as usize),
        None if !RESTS.load(Ordering::Relaxed) => __libc_free(at),
        _ => LATER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(at as usize),
    }
}

/// Where the new part of the own place starts.
pub static MARK: AtomicUsize = AtomicUsize::new(0);

fn is_new(place: usize, at: usize) -> bool {
    WHO.load(Ordering::Relaxed) == MEMBER + place as u32 && at >= MARK.load(Ordering::Relaxed)
}

/// Takes in the new memory of a copy, at the addresses where the copy had it.
pub fn take_home(number: usize, from: usize, bytes: &[u8]) -> Option<()> {
    TEAM.get(number)?.with(|blocks| {
        let end = from.checked_add(bytes.len()).filter(|end| from == blocks.used && *end <= blocks.end)?;
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), from as *mut u8, bytes.len()) };
        blocks.used = end;
        Some(())
    })
}

/// Frees what had to wait.
pub fn catch_up(all: Vec<usize>) {
    for at in all {
        unsafe { free(at as *mut c_void) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn memalign(align: usize, len: usize) -> *mut c_void {
    match heap() {
        None => __libc_memalign(align, len),
        Some(heap) => heap.alloc(len, align),
    }
}

#[no_mangle]
pub unsafe extern "C" fn aligned_alloc(align: usize, len: usize) -> *mut c_void {
    memalign(align, len)
}

#[no_mangle]
pub unsafe extern "C" fn posix_memalign(to: *mut *mut c_void, align: usize, len: usize) -> c_int {
    const INVALID: c_int = 22;
    const NO_MEMORY: c_int = 12;
    if !align.is_power_of_two() || align % std::mem::size_of::<usize>() != 0 {
        return INVALID;
    }
    let at = memalign(align, len);
    if at.is_null() {
        return NO_MEMORY;
    }
    *to = at;
    0
}

#[no_mangle]
pub unsafe extern "C" fn valloc(len: usize) -> *mut c_void {
    memalign(4096, len)
}

#[no_mangle]
pub unsafe extern "C" fn malloc_usable_size(at: *mut c_void) -> usize {
    match holder(at as usize) {
        Some(_) => room(at as usize),
        None if at.is_null() => 0,
        None => crate::real!(malloc_usable_size: fn(*mut c_void) -> usize)(at),
    }
}
