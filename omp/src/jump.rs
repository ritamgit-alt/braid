//! A call that can be left from anywhere inside, like setjmp and longjmp. The frames between are dropped as they
//! are, so whoever leaves may hold nothing there.

use std::ffi::c_void;

pub type Body = unsafe extern "C" fn(*mut c_void);

extern "C" {
    fn braid_call(body: Body, data: *mut c_void, way_out: *mut usize) -> i32;
    fn braid_leave(way_out: usize) -> !;
}

static mut WAY_OUT: usize = 0;

/// Whether the body came to its end.
pub unsafe fn call(body: Body, data: *mut c_void) -> bool {
    braid_call(body, data, std::ptr::addr_of_mut!(WAY_OUT)) == 0
}

/// Ends the `call` that this runs in. Only the thread that made it may do that.
pub unsafe fn leave() -> ! {
    braid_leave(WAY_OUT)
}

// What a function has to keep for its caller is pushed, and the stack is at a multiple of 16 for the call.
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".globl braid_call",
    "braid_call:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "sub rsp, 8",
    "mov [rdx], rsp",
    "mov rax, rdi",
    "mov rdi, rsi",
    "call rax",
    "xor eax, eax",
    "2:",
    "add rsp, 8",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    ".globl braid_leave",
    "braid_leave:",
    "mov rsp, rdi",
    "mov eax, 1",
    "jmp 2b",
);
