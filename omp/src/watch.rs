//! Notices that a thread waits for another one in a loop of its own.
//!
//! With OpenMP a program may do that: one thread looks at a variable again and again until another one has changed
//! it. Here the other one never runs meanwhile. Such a loop gives itself away, as all registers stay the same.

use crate::region;
use crate::sys::*;
use std::ffi::{c_int, c_void};
use std::ptr::{addr_of, addr_of_mut, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// How much the main thread has to work between two looks. While it sleeps nothing wakes it.
const EVERY: i64 = 250_000_000;
/// How many looks in a row may find nothing new.
const PATIENCE: usize = 8;
/// A loop with a call in it can be found at several places.
const PLACES: usize = 4;
/// Without the address of the instruction, but with the part that every processor has for floating point numbers.
type Registers = ([usize; 16], [u64; 48]);

static TIMER: AtomicUsize = AtomicUsize::new(usize::MAX);
static mut SEEN: [Registers; PLACES] = [([0; 16], [0; 48]); PLACES];
static mut NEW: usize = 0;
static mut OLD: usize = 0;

/// Looks at the thread that calls this from now on.
pub fn start() {
    stop();
    unsafe {
        let handler = Handler {
            handler: on_tick as *const () as usize,
            mask: [0; 16],
            // The thread can stop inside of the handler.
            flags: SA_SIGINFO | SA_NODEFER | SA_RESTART,
            restorer: 0,
        };
        sigaction(SIGNAL, &handler, null_mut());
        let event = Event { value: 0, signal: SIGNAL, notify: THREAD, thread: gettid(), rest: [0; 11] };
        let mut timer = 0;
        if timer_create(THREAD_TIME, &event, &mut timer) == 0 {
            let every = [0, EVERY];
            timer_settime(timer, 0, &[every, every], null_mut());
            TIMER.store(timer, Relaxed);
        }
    }
}

pub fn stop() {
    let timer = TIMER.swap(usize::MAX, Relaxed);
    if timer != usize::MAX {
        // In a copy that is a process it isn't there.
        unsafe { timer_delete(timer) };
    }
}

unsafe extern "C" fn on_tick(_: c_int, _: *const c_void, context: *const usize) {
    if !region::is_with_program() {
        OLD = 0;
        return;
    }
    let mut now: Registers = ([0; 16], [0; 48]);
    now.0.copy_from_slice(std::slice::from_raw_parts(context.add(5), 16));
    // What the last instructions of the old kind were, which can differ, takes the first 32 bytes.
    let floats = *context.add(5 + 23) as *const u64;
    if !floats.is_null() {
        now.1.copy_from_slice(std::slice::from_raw_parts(floats.add(4), 48));
    }
    if (*addr_of!(SEEN)).contains(&now) {
        OLD += 1;
    } else {
        (*addr_of_mut!(SEEN))[NEW % PLACES] = now;
        (NEW, OLD) = (NEW + 1, 0);
    }
    if OLD >= PATIENCE {
        OLD = 0;
        region::waits_itself();
    }
}
