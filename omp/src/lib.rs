//! Runs the parallel regions of an OpenMP program in many virtax machines, without a change to the program.
//!
//! The program is started with this library in front of GCC's libgomp, by LD_PRELOAD. When one of its parallel
//! regions turns out to take long, the machine it runs in is forked. Every copy goes on with other threads of the
//! same region in the same memory, and at the end their changes are merged. `region` says how, `threads` what goes
//! from one machine to another, `world` what is merged.

#![allow(clippy::missing_safety_doc)]
// `open` takes any number of arguments in C, and gets the same registers as with three. Older compilers don't ask.
#![allow(unknown_lints, invalid_runtime_symbol_definitions)]

mod files;
mod gomp;
mod heap;
mod home;
mod hub;
mod region;
mod sys;
mod threads;
mod variables;
mod watch;
mod world;
mod x86;

use std::sync::atomic::Ordering;

#[used]
#[cfg_attr(target_os = "linux", link_section = ".init_array")]
#[cfg_attr(target_os = "macos", link_section = "__DATA,__mod_init_func")]
static BEGIN: extern "C" fn() = begin;

extern "C" fn begin() {
    heap::MAIN.store(unsafe { sys::pthread_self() } as usize, Ordering::Relaxed);
    world::remember_early();
    variables::find();
    region::begin();
}

/// Whether the code at this address is of this library or of an OpenMP library.
fn is_known(at: usize) -> bool {
    let (file, own) = (sys::symbol(at).0, sys::symbol(is_known as *const () as usize).0);
    file == own || file.contains("libgomp")
}
