//! The functions of GCC's OpenMP library that a compiled program calls. Each goes on to the real one, unless the
//! region it is called from is tried or split.

use crate::jump::Body;
use crate::real;
use crate::region::{self, never_apart, next, together, Loop};
use std::ffi::{c_int, c_long, c_uint, c_ulong, c_void};
use std::hint::black_box;

/// `parallel for`, for each way to hand out a loop's turns.
macro_rules! parallel_loops {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            body: Body, data: *mut c_void, threads: c_uint, start: c_long, end: c_long, step: c_long, chunk: c_long,
            flags: c_uint,
        ) {
            let real = real!($name: fn(Body, *mut c_void, c_uint, c_long, c_long, c_long, c_long, c_uint));
            // All from here up is the caller's, or stays as it is until this returns.
            let here = 0u8;
            let turns = Loop::new(start, end, step, chunk);
            region::parallel_loop(body, data, threads, turns, black_box(&here) as *const u8 as usize, |rest| {
                real(body, data, few(threads), rest.start as c_long, end, step, chunk, flags)
            });
        }
    )*};
}

parallel_loops! {
    GOMP_parallel_loop_dynamic GOMP_parallel_loop_guided
    GOMP_parallel_loop_nonmonotonic_dynamic GOMP_parallel_loop_nonmonotonic_guided
}

/// How many threads to ask the real library for: what the program wants, or as many as fit this machine if it
/// only repeats what it was told.
fn few(threads: c_uint) -> c_uint {
    if Some(threads) == region::threads() { 0 } else { threads }
}

/// Any other region. The loops in it are of the kinds below, or the compiler has shared them out by itself.
#[no_mangle]
pub unsafe extern "C" fn GOMP_parallel(body: Body, data: *mut c_void, threads: c_uint, flags: c_uint) {
    let real = real!(GOMP_parallel: fn(Body, *mut c_void, c_uint, c_uint));
    if !region::is_real() {
        never_apart("a parallel region inside");
        return real(body, data, 1, flags);
    }
    let here = 0u8;
    region::parallel(body, data, threads, black_box(&here) as *const u8 as usize, || {
        real(body, data, few(threads), flags)
    });
}

macro_rules! starts {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            start: c_long, end: c_long, step: c_long, chunk: c_long, from: *mut c_long, to: *mut c_long,
        ) -> bool {
            if region::is_real() {
                let real = real!($name: fn(c_long, c_long, c_long, c_long, *mut c_long, *mut c_long) -> bool);
                return real(start, end, step, chunk, from, to);
            }
            let Some(piece) = region::enter(Loop::new(start, end, step, chunk)) else { return false };
            (*from, *to) = (piece.0 as c_long, piece.1 as c_long);
            true
        }
    )*};
}

starts! {
    GOMP_loop_dynamic_start GOMP_loop_guided_start
    GOMP_loop_nonmonotonic_dynamic_start GOMP_loop_nonmonotonic_guided_start
}

/// The same for numbers without signs. `up` says which way the loop goes.
macro_rules! starts_unsigned {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            up: bool, start: u64, end: u64, step: u64, chunk: u64, from: *mut u64, to: *mut u64,
        ) -> bool {
            if region::is_real() {
                let real = real!($name: fn(bool, u64, u64, u64, u64, *mut u64, *mut u64) -> bool);
                return real(up, start, end, step, chunk, from, to);
            }
            let Some(piece) = region::enter(Loop::unsigned(up, start, end, step, chunk)) else { return false };
            (*from, *to) = piece;
            true
        }
    )*};
}

starts_unsigned! {
    GOMP_loop_ull_dynamic_start GOMP_loop_ull_guided_start
    GOMP_loop_ull_nonmonotonic_dynamic_start GOMP_loop_ull_nonmonotonic_guided_start
}

macro_rules! nexts {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(start: *mut c_long, end: *mut c_long) -> bool {
            if region::is_real() {
                return real!($name: fn(*mut c_long, *mut c_long) -> bool)(start, end);
            }
            let Some(piece) = next() else { return false };
            (*start, *end) = (piece.0 as c_long, piece.1 as c_long);
            true
        }
    )*};
}

nexts! {
    GOMP_loop_dynamic_next GOMP_loop_guided_next
    GOMP_loop_nonmonotonic_dynamic_next GOMP_loop_nonmonotonic_guided_next
    GOMP_loop_ull_dynamic_next GOMP_loop_ull_guided_next
    GOMP_loop_ull_nonmonotonic_dynamic_next GOMP_loop_ull_nonmonotonic_guided_next
}

#[no_mangle]
pub unsafe extern "C" fn GOMP_loop_end_nowait() {
    if region::is_real() {
        real!(GOMP_loop_end_nowait: fn())()
    }
}

/// What the threads of a region do together. In the end of a loop the copies take turns, and need not wait.
macro_rules! togethers {
    ($($name:ident($($arg:ident: $of:ty),*) $(-> $back:ty)?, $what:expr;)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name($($arg: $of),*) $(-> $back)? {
            if !region::is_real() {
                together($what);
            }
            real!($name: fn($($of),*) $(-> $back)?)($($arg),*)
        }
    )*};
}

togethers! {
    GOMP_critical_start(), "a critical section";
    GOMP_critical_end(), "a critical section";
    GOMP_critical_name_start(name: *mut *mut c_void), "a critical section";
    GOMP_critical_name_end(name: *mut *mut c_void), "a critical section";
    GOMP_atomic_start(), "atomic operations";
    GOMP_atomic_end(), "atomic operations";
    omp_set_lock(lock: *mut c_void), "a lock";
    omp_unset_lock(lock: *mut c_void), "a lock";
    omp_test_lock(lock: *mut c_void) -> c_int, "a lock";
    omp_set_nest_lock(lock: *mut c_void), "a lock";
    omp_unset_nest_lock(lock: *mut c_void), "a lock";
    omp_test_nest_lock(lock: *mut c_void) -> c_int, "a lock";
}

/// The same for what the end of a loop can't have either.
macro_rules! never_aparts {
    ($($name:ident($($arg:ident: $of:ty),*) $(-> $back:ty)?, $what:expr;)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name($($arg: $of),*) $(-> $back)? {
            if !region::is_real() {
                never_apart($what);
            }
            real!($name: fn($($of),*) $(-> $back)?)($($arg),*)
        }
    )*};
}

never_aparts! {
    GOMP_barrier(), "a barrier";
    GOMP_ordered_start(), "an ordered section";
    GOMP_ordered_end(), "an ordered section";
    GOMP_single_start() -> bool, "a single section";
    GOMP_single_copy_start() -> *mut c_void, "a single section";
    GOMP_single_copy_end(data: *mut c_void), "a single section";
    GOMP_sections_start(count: c_uint) -> c_uint, "sections";
    GOMP_sections_next() -> c_uint, "sections";
    GOMP_sections_end(), "sections";
    GOMP_sections_end_nowait(), "sections";
    GOMP_loop_end(), "a barrier";
    GOMP_taskwait(), "tasks";
    GOMP_taskyield(), "tasks";
    GOMP_taskgroup_start(), "tasks";
    GOMP_taskgroup_end(), "tasks";
}

#[no_mangle]
pub unsafe extern "C" fn omp_get_thread_num() -> c_int {
    if region::is_real() {
        return real!(omp_get_thread_num: fn() -> c_int)();
    }
    region::place().0 as c_int
}

#[no_mangle]
pub unsafe extern "C" fn omp_get_num_threads() -> c_int {
    if region::is_real() {
        return real!(omp_get_num_threads: fn() -> c_int)();
    }
    region::place().1 as c_int
}

#[no_mangle]
pub unsafe extern "C" fn omp_in_parallel() -> c_int {
    if region::is_real() {
        return real!(omp_in_parallel: fn() -> c_int)();
    }
    1
}

#[no_mangle]
pub unsafe extern "C" fn omp_get_max_threads() -> c_int {
    region::threads().map_or_else(|| real!(omp_get_max_threads: fn() -> c_int)(), |threads| threads as c_int)
}

#[no_mangle]
pub unsafe extern "C" fn omp_get_num_procs() -> c_int {
    region::threads().map_or_else(|| real!(omp_get_num_procs: fn() -> c_int)(), |threads| threads as c_int)
}

#[no_mangle]
pub unsafe extern "C" fn omp_set_num_threads(threads: c_int) {
    let set = real!(omp_set_num_threads: fn(c_int));
    if region::threads().is_none() {
        return set(threads);
    }
    region::set_threads(threads.max(0) as u32);
    // Where a region runs in one machine after all, more threads than it has processors would not help.
    set(threads.min(real!(omp_get_num_procs: fn() -> c_int)()));
}

/// Threads of the program's own would be missing in the memory that is taken as the base.
#[no_mangle]
pub unsafe extern "C" fn pthread_create(
    thread: *mut c_ulong, attr: *const c_void, start: crate::sys::Start, data: *mut c_void,
) -> c_int {
    let real = real!(pthread_create: fn(*mut c_ulong, *const c_void, crate::sys::Start, *mut c_void) -> c_int);
    let done = real(thread, attr, start, data);
    if done == 0 {
        crate::world::add_stack(*thread);
        if !crate::is_known(start as usize) {
            region::keep_out();
        }
    }
    done
}
