//! The threads of a parallel region, as something that can be stopped here and go on elsewhere.
//!
//! None of them is a thread for the kernel. Each is a stack, on which the program's main thread runs the region's code
//! until that has to wait for others. Then the registers are put on the stack, and the main thread goes on with
//! another one. All that is left of a stopped thread is memory: once that is brought to another machine that was
//! forked from the same program, to the same addresses, the thread goes on there as if nothing had happened.
//!
//! In a copy a thread also has to stop where it changes a number together with others. What the compiler puts there
//! is a single instruction. So a copy may not write to the memory where such numbers are, and when a thread tries,
//! the kernel says so. If it is an atomic instruction the thread stops right in front of it. The kernel has put all
//! registers on its stack by then, and when the thread goes on at home, it begins with that instruction.

use crate::sys::*;
use crate::{variables, x86};
use std::ffi::{c_int, c_void};
use std::ptr::{addr_of, addr_of_mut, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub type Body = unsafe extern "C" fn(*mut c_void);

/// The most threads a region can have, and one more stack for a copy itself.
pub const MOST: usize = 512;
/// The addresses for each. Only what is used takes memory.
const SIZE: usize = 64 << 20;
const PAGE: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Stop {
    /// It has not begun.
    New,
    /// It can go on.
    Free,
    /// It can go on, but only at home.
    Home,
    /// It wanted another piece of a loop. In a copy there was none left.
    Loop,
    /// It waits until all others are here too.
    Barrier,
    Done,
    Failed,
}

/// A loop inside of a parallel region that is itself inside of one, so this thread has all of it.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
#[repr(C)]
pub struct Inner {
    pub depth: u32,
    pub open: bool,
    pub start: u64,
    pub end: u64,
}

/// What has to be known of a thread besides its stack. It is sent as it is, between machines that are the same.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct Thread {
    pub number: u32,
    pub stop: Stop,
    /// How many loops and how many single sections it came to.
    pub loops: u32,
    pub singles: u32,
    pub inner: Inner,
    sp: usize,
}

/// Where the stacks are.
static START: AtomicUsize = AtomicUsize::new(0);
/// Where the one that made this thread go on waits.
static mut BEHIND: usize = 0;

extern "C" {
    fn braid_switch(from: *mut usize, to: usize);
    fn braid_begin();
}

/// Reserves the addresses for all stacks.
pub fn reserve() -> bool {
    let flags = PRIVATE | ANONYMOUS | NORESERVE;
    let at = unsafe { mmap(null_mut(), (MOST + 1) * SIZE, READ_WRITE, flags, -1, 0) };
    if at as isize == -1 {
        return false;
    }
    // What is under each stack can't be written, so that one that is too deep does not go on in the next.
    let good = (0..=MOST).all(|number| unsafe { mprotect(at.add(number * SIZE), PAGE, 0) } == 0);
    START.store(at as usize, Relaxed);
    good
}

/// The memory of all stacks. It is no part of what is compared and merged.
pub fn span() -> (usize, usize) {
    let start = START.load(Relaxed);
    (start, start + (MOST + 1) * SIZE)
}

/// Where the addresses of this thread end. Its own variables are up there, and its stack is below them.
pub fn end(number: usize) -> usize {
    START.load(Relaxed) + (number + 1) * SIZE
}

fn top(number: usize) -> usize {
    end(number) - variables::size()
}

/// Makes a stack on which `body` begins as soon as someone switches to it.
unsafe fn prepare(number: usize, body: Body, data: *mut c_void) -> usize {
    // As `braid_switch` leaves it: how floating point numbers are rounded, r15 to r12, rbx, rbp, and where to.
    let frame = [floats(), 0, 0, data as usize, body as usize, 0, 0, braid_begin as *const () as usize];
    let at = top(number) - std::mem::size_of_val(&frame);
    (at as *mut [usize; 8]).write(frame);
    at
}

impl Thread {
    pub fn new(number: u32, loops: u32) -> Thread {
        Thread { number, stop: Stop::New, loops, singles: 0, inner: Inner::default(), sp: 0 }
    }

    /// Which of the region's loops it came to last.
    pub fn place(&self) -> usize {
        (self.loops as usize).wrapping_sub(1)
    }

    /// Runs this thread until it stops. `body` is where a new one begins.
    pub unsafe fn go_on(&mut self, body: Body, data: *mut c_void) {
        let number = self.number as usize;
        if self.stop == Stop::New {
            self.sp = prepare(number, body, data);
            variables::prepare(number, end(number));
        }
        let behind = BEHIND;
        variables::enter(number, end(number));
        braid_switch(addr_of_mut!(BEHIND), self.sp);
        variables::leave();
        BEHIND = behind;
    }

    /// Stops this thread, on which this runs. It returns when the thread goes on, maybe in another process.
    pub unsafe fn stop(this: *mut Thread, why: Stop) {
        (*this).stop = why;
        braid_switch(addr_of_mut!((*this).sp), BEHIND);
    }

    fn depth(&self) -> usize {
        // One that has not begun or has nothing more to do has nothing on its stack.
        if matches!(self.stop, Stop::New | Stop::Done) { 0 } else { top(self.number as usize) - self.sp }
    }

    /// What is on its stack, and then what is in its own variables.
    pub fn save(&self) -> Vec<u8> {
        let (number, depth) = (self.number as usize, self.depth());
        let stack = unsafe { std::slice::from_raw_parts((top(number) - depth) as *const u8, depth) };
        [stack, &variables::save(number, end(number))].concat()
    }

    /// Puts that back. False if it does not fit there.
    pub fn put_back(&self, saved: &[u8]) -> bool {
        let number = self.number as usize;
        let most = SIZE - 2 * PAGE - variables::size();
        if number >= MOST || self.sp > top(number) || self.depth() > saved.len().min(most) {
            return false;
        }
        let (stack, own) = saved.split_at(self.depth());
        unsafe { std::ptr::copy_nonoverlapping(stack.as_ptr(), (top(number) - stack.len()) as *mut u8, stack.len()) };
        variables::put_back(number, end(number), own)
    }

    pub fn as_bytes(&self) -> Vec<u8> {
        let words: [u64; 7] = [
            u64::from(self.number) | (self.stop as u64) << 32,
            u64::from(self.loops) | u64::from(self.singles) << 32,
            u64::from(self.inner.depth),
            u64::from(self.inner.open),
            self.inner.start,
            self.inner.end,
            self.sp as u64,
        ];
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Thread> {
        let words: Vec<u64> = bytes.chunks_exact(8).map(|it| u64::from_le_bytes(it.try_into().unwrap())).collect();
        let [one, two, depth, open, start, end, sp] = *words else { return None };
        let stops = [Stop::New, Stop::Free, Stop::Home, Stop::Loop, Stop::Barrier, Stop::Done];
        Some(Thread {
            number: one as u32,
            stop: *stops.iter().find(|stop| **stop as u64 == one >> 32)?,
            loops: two as u32,
            singles: (two >> 32) as u32,
            inner: Inner { depth: depth as u32, open: open != 0, start, end },
            sp: sp as usize,
        })
    }
}

/// Goes on with `body` on the stack that no thread has, and never comes back.
pub unsafe fn leave_for(body: Body, data: *mut c_void) -> ! {
    let mut nobody = 0;
    braid_switch(&mut nobody, prepare(MOST, body, data));
    _exit(1)
}

/// Here a thread's stack ends.
#[no_mangle]
unsafe extern "C" fn braid_end() -> ! {
    crate::region::end()
}

fn floats() -> usize {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let mut both = [0u32; 2];
        std::arch::asm!("stmxcsr [{0}]", "fnstcw [{0} + 4]", in(reg) both.as_mut_ptr());
        both[0] as usize | (both[1] as usize) << 32
    }
    #[cfg(not(target_arch = "x86_64"))]
    0
}

// A function has to keep these registers for its caller, and how floating point numbers are rounded. The others are
// nobody's when it is called.
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".globl braid_switch",
    "braid_switch:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "sub rsp, 8",
    "stmxcsr [rsp]",
    "fnstcw [rsp + 4]",
    "mov [rdi], rsp",
    "mov rsp, rsi",
    "ldmxcsr [rsp]",
    "fldcw [rsp + 4]",
    "add rsp, 8",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    // Where a new stack begins, with the body in r12 and its data in r13.
    ".globl braid_begin",
    "braid_begin:",
    "xor ebp, ebp",
    "mov rdi, r13",
    "call r12",
    "call braid_end",
    "ud2",
);

/// What a copy may not write to before it was looked at: page by page from the first address to the second.
static mut GUARDED: [(usize, usize); 64] = [(0, 0); 64];
/// How often a write was let through.
static mut LET: usize = 0;

/// From now on a thread of this copy stops before its first atomic instruction in these places.
pub unsafe fn guard(spans: impl Iterator<Item = (usize, usize)>) {
    let guarded = &mut *addr_of_mut!(GUARDED);
    for (place, (from, to)) in guarded.iter_mut().zip(spans) {
        if mprotect(from as *mut c_void, to - from, READ) == 0 {
            *place = (from, to);
        }
    }
    let handler = Handler {
        handler: on_write as *const () as usize,
        mask: [0; 16],
        // The thread can stop inside of the handler, and another one can come here meanwhile.
        flags: SA_SIGINFO | SA_NODEFER,
        restorer: 0,
    };
    sigaction(SIGSEGV, &handler, null_mut());
}

unsafe extern "C" fn on_write(_: c_int, info: *const usize, context: *const usize) {
    // struct siginfo has the address as its third word. In ucontext the registers begin at the sixth, and the
    // address of the instruction is the 17th of them.
    let (at, code) = (*info.add(2), *context.add(5 + 16));
    let guarded = &*addr_of!(GUARDED);
    let Some((_, end)) = guarded.iter().find(|it| (it.0..it.1).contains(&at)) else {
        // A mistake of the program. Without a handler the same happens again, and ends this copy.
        let nothing = Handler { handler: 0, mask: [0; 16], flags: 0, restorer: 0 };
        sigaction(SIGSEGV, &nothing, null_mut());
        return;
    };
    // An instruction has at most 15 bytes, and all of them can be read, as it was just tried.
    let len = 15.min(PAGE - code % PAGE);
    let mut bytes = [0x90; 15];
    std::ptr::copy_nonoverlapping(code as *const u8, bytes.as_mut_ptr(), len);
    if len < 15 && x86::len(&bytes[..len]).is_none() {
        std::ptr::copy_nonoverlapping((code + len) as *const u8, bytes.as_mut_ptr().add(len), 15 - len);
    }
    if x86::is_atomic(&bytes) && crate::region::stop_at_atomic() {
        return;
    }
    // The more is written, the larger the parts that are let through, as the kernel can keep only so many apart.
    LET += 1;
    let len = match LET {
        0..=256 => PAGE,
        257..=1024 => 64 * PAGE,
        _ => 4096 * PAGE,
    };
    let from = at & !(PAGE - 1);
    mprotect(from as *mut c_void, len.min(end - from), READ_WRITE);
}
