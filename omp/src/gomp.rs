//! The functions of GCC's OpenMP library that a compiled program calls. Each goes on to the real one, unless the
//! region it is called from runs here.

use crate::region::{self, at_home, barrier, enter, hold, is_real, let_go, next, single, with_threads, Loop};
use crate::sys::{self, Start};
use crate::threads::Body;
use crate::{is_known, real, world};
use std::ffi::{c_int, c_long, c_uint, c_ulong, c_void};
use std::hint::black_box;

type Data = *mut c_void;

/// How many threads to ask the real library for: what the program wants, or as many as fit this machine if it
/// only repeats what it was told.
fn few(threads: c_uint) -> c_uint {
    if Some(threads) == region::threads() { 0 } else { threads }
}

/// An address below which nothing on the stack is the program's, as long as the function that has it runs.
macro_rules! here {
    () => {{
        let here = 0u8;
        black_box(&here) as *const u8 as usize
    }};
}

/// A region with loops of all kinds, and other things.
#[no_mangle]
pub unsafe extern "C" fn GOMP_parallel(body: Body, data: Data, threads: c_uint, flags: c_uint) {
    if !is_real() {
        return region::inside(body, data, None);
    }
    region::parallel(body, data, threads, here!(), || {
        real!(GOMP_parallel: fn(Body, Data, c_uint, c_uint))(body, data, few(threads), flags)
    });
}

/// `parallel for`, for each way to hand out a loop's turns.
macro_rules! parallel_loops {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            body: Body, data: Data, threads: c_uint, start: c_long, end: c_long, step: c_long, chunk: c_long,
            flags: c_uint,
        ) {
            let turns = Loop::new(start, end, step, chunk);
            if !is_real() {
                return region::inside(body, data, Some(turns));
            }
            region::parallel_loop(body, data, threads, turns, here!(), |rest| {
                let real = real!($name: fn(Body, Data, c_uint, c_long, c_long, c_long, c_long, c_uint));
                real(body, data, few(threads), rest.start as c_long, end, step, chunk, flags)
            });
        }
    )*};
}

parallel_loops! {
    GOMP_parallel_loop_dynamic GOMP_parallel_loop_guided
    GOMP_parallel_loop_nonmonotonic_dynamic GOMP_parallel_loop_nonmonotonic_guided
}

/// The same if the user says how, which here is one turn after the other.
macro_rules! parallel_loops_runtime {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            body: Body, data: Data, threads: c_uint, start: c_long, end: c_long, step: c_long, flags: c_uint,
        ) {
            let turns = Loop::new(start, end, step, 1);
            if !is_real() {
                return region::inside(body, data, Some(turns));
            }
            region::parallel_loop(body, data, threads, turns, here!(), |rest| {
                let real = real!($name: fn(Body, Data, c_uint, c_long, c_long, c_long, c_uint));
                real(body, data, few(threads), rest.start as c_long, end, step, flags)
            });
        }
    )*};
}

parallel_loops_runtime! {
    GOMP_parallel_loop_runtime GOMP_parallel_loop_nonmonotonic_runtime GOMP_parallel_loop_maybe_nonmonotonic_runtime
}

/// `parallel sections`: a loop over the sections, which begin with 1.
#[no_mangle]
pub unsafe extern "C" fn GOMP_parallel_sections(
    body: Body, data: Data, threads: c_uint, count: c_uint, flags: c_uint,
) {
    let turns = Loop::new(1, c_long::from(count) + 1, 1, 1);
    if !is_real() {
        return region::inside(body, data, Some(turns));
    }
    // The real one can't begin with a later section, so this one has to be undone as a whole if it is not split.
    region::parallel_sections(body, data, threads, turns, here!(), || {
        real!(GOMP_parallel_sections: fn(Body, Data, c_uint, c_uint, c_uint))(body, data, few(threads), count, flags)
    });
}

unsafe fn hand_out(piece: Option<region::Turns>, start: *mut c_long, end: *mut c_long) -> bool {
    piece.map(|piece| (*start, *end) = (piece.0 as c_long, piece.1 as c_long)).is_some()
}

macro_rules! starts {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            start: c_long, end: c_long, step: c_long, chunk: c_long, from: *mut c_long, to: *mut c_long,
        ) -> bool {
            if is_real() {
                let real = real!($name: fn(c_long, c_long, c_long, c_long, *mut c_long, *mut c_long) -> bool);
                return real(start, end, step, chunk, from, to);
            }
            hand_out(enter(Loop::new(start, end, step, chunk)), from, to)
        }
    )*};
}

starts! {
    GOMP_loop_dynamic_start GOMP_loop_guided_start
    GOMP_loop_nonmonotonic_dynamic_start GOMP_loop_nonmonotonic_guided_start
}

macro_rules! starts_runtime {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            start: c_long, end: c_long, step: c_long, from: *mut c_long, to: *mut c_long,
        ) -> bool {
            if is_real() {
                let real = real!($name: fn(c_long, c_long, c_long, *mut c_long, *mut c_long) -> bool);
                return real(start, end, step, from, to);
            }
            hand_out(enter(Loop::new(start, end, step, 1)), from, to)
        }
    )*};
}

starts_runtime! {
    GOMP_loop_runtime_start GOMP_loop_nonmonotonic_runtime_start GOMP_loop_maybe_nonmonotonic_runtime_start
}

/// The same for numbers without signs. `up` says which way the loop goes.
macro_rules! starts_unsigned {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            up: bool, start: u64, end: u64, step: u64, chunk: u64, from: *mut u64, to: *mut u64,
        ) -> bool {
            if is_real() {
                let real = real!($name: fn(bool, u64, u64, u64, u64, *mut u64, *mut u64) -> bool);
                return real(up, start, end, step, chunk, from, to);
            }
            hand_out(enter(Loop::unsigned(up, start, end, step, chunk)), from.cast(), to.cast())
        }
    )*};
}

starts_unsigned! {
    GOMP_loop_ull_dynamic_start GOMP_loop_ull_guided_start
    GOMP_loop_ull_nonmonotonic_dynamic_start GOMP_loop_ull_nonmonotonic_guided_start
}

macro_rules! starts_unsigned_runtime {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            up: bool, start: u64, end: u64, step: u64, from: *mut u64, to: *mut u64,
        ) -> bool {
            if is_real() {
                let real = real!($name: fn(bool, u64, u64, u64, *mut u64, *mut u64) -> bool);
                return real(up, start, end, step, from, to);
            }
            hand_out(enter(Loop::unsigned(up, start, end, step, 1)), from.cast(), to.cast())
        }
    )*};
}

starts_unsigned_runtime! {
    GOMP_loop_ull_runtime_start GOMP_loop_ull_nonmonotonic_runtime_start
    GOMP_loop_ull_maybe_nonmonotonic_runtime_start
}

macro_rules! nexts {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name(start: *mut c_long, end: *mut c_long) -> bool {
            if is_real() {
                return real!($name: fn(*mut c_long, *mut c_long) -> bool)(start, end);
            }
            hand_out(next(), start, end)
        }
    )*};
}

nexts! {
    GOMP_loop_dynamic_next GOMP_loop_guided_next GOMP_loop_runtime_next
    GOMP_loop_nonmonotonic_dynamic_next GOMP_loop_nonmonotonic_guided_next GOMP_loop_nonmonotonic_runtime_next
    GOMP_loop_maybe_nonmonotonic_runtime_next
    GOMP_loop_ull_dynamic_next GOMP_loop_ull_guided_next GOMP_loop_ull_runtime_next
    GOMP_loop_ull_nonmonotonic_dynamic_next GOMP_loop_ull_nonmonotonic_guided_next
    GOMP_loop_ull_nonmonotonic_runtime_next GOMP_loop_ull_maybe_nonmonotonic_runtime_next
}

/// Which section comes next, or 0.
fn section(piece: Option<region::Turns>) -> c_uint {
    piece.map_or(0, |piece| piece.0 as c_uint)
}

#[no_mangle]
pub unsafe extern "C" fn GOMP_sections_start(count: c_uint) -> c_uint {
    if is_real() {
        return real!(GOMP_sections_start: fn(c_uint) -> c_uint)(count);
    }
    section(enter(Loop::new(1, c_long::from(count) + 1, 1, 1)))
}

#[no_mangle]
pub unsafe extern "C" fn GOMP_sections_next() -> c_uint {
    if is_real() {
        return real!(GOMP_sections_next: fn() -> c_uint)();
    }
    section(next())
}

#[no_mangle]
pub unsafe extern "C" fn GOMP_single_start() -> bool {
    if is_real() {
        return real!(GOMP_single_start: fn() -> bool)();
    }
    single()
}

/// Null for the thread that does the section, and for the others what that one gives them.
#[no_mangle]
pub unsafe extern "C" fn GOMP_single_copy_start() -> Data {
    if is_real() {
        return real!(GOMP_single_copy_start: fn() -> Data)();
    }
    if single() { std::ptr::null_mut() } else { region::given() as Data }
}

#[no_mangle]
pub unsafe extern "C" fn GOMP_single_copy_end(data: Data) {
    if is_real() {
        return real!(GOMP_single_copy_end: fn(Data))(data);
    }
    region::give(data as usize);
}

/// What one of the threads does while others wait, or all wait for each other. `$here` does the same here.
macro_rules! waits {
    ($($name:ident() $(-> $back:ty)?, $here:expr;)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name() $(-> $back)? {
            if is_real() {
                return real!($name: fn() $(-> $back)?)();
            }
            $here
        }
    )*};
}

waits! {
    GOMP_barrier(), barrier();
    GOMP_loop_end(), barrier();
    GOMP_sections_end(), barrier();
    GOMP_loop_end_nowait(), ();
    GOMP_sections_end_nowait(), ();
    // Whether the rest was called off, which it never is.
    GOMP_barrier_cancel() -> bool, { barrier(); false };
    GOMP_loop_end_cancel() -> bool, { barrier(); false };
    GOMP_sections_end_cancel() -> bool, { barrier(); false };
    GOMP_critical_start(), hold("a critical section");
    GOMP_critical_end(), let_go();
    GOMP_atomic_start(), hold("atomic operations");
    GOMP_atomic_end(), let_go();
}

#[no_mangle]
pub unsafe extern "C" fn GOMP_critical_name_start(name: *mut Data) {
    if is_real() {
        return real!(GOMP_critical_name_start: fn(*mut Data))(name);
    }
    hold("a critical section");
}

#[no_mangle]
pub unsafe extern "C" fn GOMP_critical_name_end(name: *mut Data) {
    if is_real() {
        return real!(GOMP_critical_name_end: fn(*mut Data))(name);
    }
    let_go();
}

/// Locks are memory like any other, so at home the real functions do what is right. But nobody can wait there.
/// `$got` says whether a try got the lock, by what it returned.
macro_rules! locks {
    ($($set:ident($back:ty) $test:ident $unset:ident, $got:expr;)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $set(lock: Data) -> $back {
            if !region::is_with_program() {
                return real!($set: fn(Data) -> $back)(lock);
            }
            hold("a lock");
            let got: fn(c_int) -> bool = $got;
            if !got(real!($test: fn(Data) -> c_int)(lock)) {
                region::is_locked();
            }
            <$back>::default()
        }

        #[no_mangle]
        pub unsafe extern "C" fn $test(lock: Data) -> c_int {
            let (ours, got): (bool, fn(c_int) -> bool) = (region::is_with_program(), $got);
            if ours {
                hold("a lock");
            }
            let answer = real!($test: fn(Data) -> c_int)(lock);
            if ours && !got(answer) {
                let_go();
            }
            answer
        }

        #[no_mangle]
        pub unsafe extern "C" fn $unset(lock: Data) -> $back {
            if region::is_with_program() {
                let_go();
            }
            real!($unset: fn(Data) -> $back)(lock)
        }
    )*};
}

locks! {
    omp_set_lock(()) omp_test_lock omp_unset_lock, |answer| answer != 0;
    omp_set_nest_lock(()) omp_test_nest_lock omp_unset_nest_lock, |answer| answer != 0;
    pthread_mutex_lock(c_int) pthread_mutex_trylock pthread_mutex_unlock, |answer| answer == 0;
    pthread_spin_lock(c_int) pthread_spin_trylock pthread_spin_unlock, |answer| answer == 0;
}

/// What is left to the real library with all its threads.
macro_rules! left {
    ($($what:literal: $($name:ident($($of:ty),*) $(-> $back:ty)?;)*)*) => {$($(
        left!(@ $what, $name [$($of),*] [$($back)?] a b c d e f g h i j k l);
    )*)*};
    // Gives a name to each argument.
    (@ $what:literal, $name:ident [$($of:ty),*] [$($back:ty)?] $($letter:ident)*) => {
        left!(@@ $what, $name [$($of,)*] [$($letter)*] [] [$($back)?]);
    };
    (@@ $what:literal, $name:ident [$of:ty, $($ofs:ty,)*] [$letter:ident $($letters:ident)*] [$($done:tt)*]
     $back:tt) => {
        left!(@@ $what, $name [$($ofs,)*] [$($letters)*] [$($done)* ($letter: $of)] $back);
    };
    (@@ $what:literal, $name:ident [] $letters:tt [$(($letter:ident: $of:ty))*] [$($back:ty)?]) => {
        #[no_mangle]
        #[allow(clippy::too_many_arguments)]
        pub unsafe extern "C" fn $name($($letter: $of),*) $(-> $back)? {
            let real = || real!($name: fn($($of),*) $(-> $back)?)($($letter),*);
            if is_real() { real() } else { with_threads($what, real) }
        }
    };
}

type Copy = Option<unsafe extern "C" fn(Data, Data)>;
type Longs = *mut c_long;
type Unsigned = *mut u64;

left! {
    "tasks":
    GOMP_task(Body, Data, Copy, c_long, c_long, bool, c_uint, *mut Data, c_int, Data);
    GOMP_taskloop(Body, Data, Copy, c_long, c_long, c_uint, c_ulong, c_int, c_long, c_long, c_long);
    GOMP_taskloop_ull(Body, Data, Copy, c_long, c_long, c_uint, c_ulong, c_int, u64, u64, u64);
    GOMP_taskwait();
    GOMP_taskwait_depend(*mut Data);
    GOMP_taskyield();
    GOMP_taskgroup_start();
    GOMP_taskgroup_end();
    GOMP_taskgroup_reduction_register(Data);
    GOMP_taskgroup_reduction_unregister(Data);
    GOMP_task_reduction_remap(usize, usize, *mut Data);
    GOMP_workshare_task_reduction_unregister(bool);
    GOMP_parallel_reductions(Body, Data, c_uint, c_uint) -> c_uint;
    GOMP_loop_start(c_long, c_long, c_long, c_long, c_long, Longs, Longs, Data, *mut Data) -> bool;
    GOMP_loop_ull_start(bool, u64, u64, u64, c_long, u64, Unsigned, Unsigned, Data, *mut Data) -> bool;
    GOMP_sections2_start(c_uint, Data, *mut Data) -> c_uint;
    GOMP_scope_start(Data);
    "an ordered loop":
    GOMP_ordered_start();
    GOMP_ordered_end();
    GOMP_loop_ordered_static_start(c_long, c_long, c_long, c_long, Longs, Longs) -> bool;
    GOMP_loop_ordered_dynamic_start(c_long, c_long, c_long, c_long, Longs, Longs) -> bool;
    GOMP_loop_ordered_guided_start(c_long, c_long, c_long, c_long, Longs, Longs) -> bool;
    GOMP_loop_ordered_runtime_start(c_long, c_long, c_long, Longs, Longs) -> bool;
    GOMP_loop_ordered_start(c_long, c_long, c_long, c_long, c_long, Longs, Longs, Data, *mut Data) -> bool;
    GOMP_loop_ull_ordered_static_start(bool, u64, u64, u64, u64, Unsigned, Unsigned) -> bool;
    GOMP_loop_ull_ordered_dynamic_start(bool, u64, u64, u64, u64, Unsigned, Unsigned) -> bool;
    GOMP_loop_ull_ordered_guided_start(bool, u64, u64, u64, u64, Unsigned, Unsigned) -> bool;
    GOMP_loop_ull_ordered_runtime_start(bool, u64, u64, u64, Unsigned, Unsigned) -> bool;
    GOMP_loop_doacross_static_start(c_uint, Longs, c_long, Longs, Longs) -> bool;
    GOMP_loop_doacross_dynamic_start(c_uint, Longs, c_long, Longs, Longs) -> bool;
    GOMP_loop_doacross_guided_start(c_uint, Longs, c_long, Longs, Longs) -> bool;
    GOMP_loop_doacross_runtime_start(c_uint, Longs, Longs, Longs) -> bool;
    "a loop of a rare kind":
    GOMP_loop_static_start(c_long, c_long, c_long, c_long, Longs, Longs) -> bool;
    GOMP_loop_ull_static_start(bool, u64, u64, u64, u64, Unsigned, Unsigned) -> bool;
    "a target":
    GOMP_teams(c_uint, c_uint);
    GOMP_target_ext(c_int, Data, usize, *mut Data, *mut usize, *mut u16, c_uint, *mut Data, *mut Data);
}

#[no_mangle]
pub unsafe extern "C" fn omp_get_thread_num() -> c_int {
    if is_real() {
        return real!(omp_get_thread_num: fn() -> c_int)();
    }
    region::place().0 as c_int
}

#[no_mangle]
pub unsafe extern "C" fn omp_get_num_threads() -> c_int {
    if is_real() {
        return real!(omp_get_num_threads: fn() -> c_int)();
    }
    region::place().1 as c_int
}

#[no_mangle]
pub unsafe extern "C" fn omp_in_parallel() -> c_int {
    if is_real() {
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
pub unsafe extern "C" fn pthread_create(thread: *mut c_ulong, attr: *const c_void, start: Start, data: Data) -> c_int {
    let done = real!(pthread_create: fn(*mut c_ulong, *const c_void, Start, Data) -> c_int)(thread, attr, start, data);
    if done == 0 {
        world::add_stack(*thread);
        if !is_known(start as usize) {
            region::keep_out();
        }
    }
    done
}

/// What has to do with files is done at home. In a copy it would be lost with the copy.
macro_rules! files {
    ($($name:ident($($arg:ident: $of:ty),*) -> $back:ty $(, except $here:expr)?;)*) => {$(
        #[no_mangle]
        pub unsafe extern "C" fn $name($($arg: $of),*) -> $back {
            if region::is_apart() $(&& !$here)? {
                at_home("a file");
            }
            real!($name: fn($($of),*) -> $back)($($arg),*)
        }
    )*};
}

type Text = *const std::ffi::c_char;
type From = *const c_void;

files! {
    read(file: c_int, to: Data, len: usize) -> isize;
    pread(file: c_int, to: Data, len: usize, at: i64) -> isize;
    pread64(file: c_int, to: Data, len: usize, at: i64) -> isize;
    write(file: c_int, from: From, len: usize) -> isize, except (file == 1 || file == 2);
    pwrite(file: c_int, from: From, len: usize, at: i64) -> isize;
    pwrite64(file: c_int, from: From, len: usize, at: i64) -> isize;
    send(file: c_int, from: From, len: usize, flags: c_int) -> isize;
    recv(file: c_int, to: Data, len: usize, flags: c_int) -> isize;
    // What comes last is only there for some flags. Then it is in the same register as here.
    open(path: Text, flags: c_int, rights: c_uint) -> c_int;
    open64(path: Text, flags: c_int, rights: c_uint) -> c_int;
    openat(folder: c_int, path: Text, flags: c_int, rights: c_uint) -> c_int;
    openat64(folder: c_int, path: Text, flags: c_int, rights: c_uint) -> c_int;
    fopen(path: Text, how: Text) -> Data;
    fopen64(path: Text, how: Text) -> Data;
    fclose(file: Data) -> c_int;
    fread(to: Data, size: usize, count: usize, file: Data) -> usize;
    fwrite(from: From, size: usize, count: usize, file: Data) -> usize, except is_said(file);
    fputs(text: Text, file: Data) -> c_int, except is_said(file);
}

unsafe fn is_said(file: Data) -> bool {
    file == sys::stdout || file == sys::stderr
}
