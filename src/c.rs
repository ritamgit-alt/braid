//! Braid for other languages.
//!
//! Every function that can fail returns null or a negative number, and then `braid_error` says why.
//! Pointers come from this library and are given back to it. A handle is used by one thread at a time.

use crate::{join, Arena, Gate, Refused, Report, Rule, Waiting};
use std::cell::RefCell;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;
use std::{ptr, slice};

type Failure = Box<dyn std::error::Error>;

thread_local! {
    static ERROR: RefCell<CString> = RefCell::default();
}

fn say(error: impl ToString) {
    let text = error.to_string().replace('\0', "?");
    ERROR.with(|place| *place.borrow_mut() = CString::new(text).unwrap_or_default());
}

/// Runs `work`. A failure or a panic becomes `bad`, with its text kept for `braid_error`.
fn guard<T>(bad: T, work: impl FnOnce() -> Result<T, Failure>) -> T {
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(Ok(good)) => good,
        Ok(Err(error)) => {
            say(error);
            bad
        }
        Err(_) => {
            say("Braid itself failed. This is a bug in Braid");
            bad
        }
    }
}

unsafe fn text<'a>(at: *const c_char) -> Result<&'a str, Failure> {
    Ok(CStr::from_ptr(at).to_str()?)
}

/// What went wrong last on this thread. It holds until the next call that fails.
#[no_mangle]
pub extern "C" fn braid_error() -> *const c_char {
    ERROR.with(|place| place.borrow().as_ptr())
}

/// Room for `len` bytes.
#[no_mangle]
pub extern "C" fn braid_arena(len: u64) -> *mut Arena {
    guard(ptr::null_mut(), || Ok(Box::into_raw(Box::new(Arena::new(usize::try_from(len)?)?))))
}

/// # Safety
/// `arena` is from `braid_arena`.
#[no_mangle]
pub unsafe extern "C" fn braid_memory(arena: *mut Arena) -> *mut u8 {
    (*arena).memory().as_mut_ptr()
}

/// Lays out an array and returns where it starts. `rule`: 0 one writer, 1 whole sums, 2 float sums.
///
/// # Safety
/// `arena` is from `braid_arena`.
#[no_mangle]
pub unsafe extern "C" fn braid_allocate(arena: *mut Arena, len: u64, grain: u32, rule: u32) -> i64 {
    guard(-1, || {
        let rule = match rule {
            0 => Rule::One,
            1 => Rule::SumWhole,
            2 => Rule::SumFloat,
            _ => return Err("there is no such rule".into()),
        };
        let at = (*arena).allocate(usize::try_from(len)?, grain, rule);
        Ok(at.ok_or("Braid's memory has no room for this array")? as i64)
    })
}

/// # Safety
/// `arena` is from `braid_arena`.
#[no_mangle]
pub unsafe extern "C" fn braid_settle(arena: *mut Arena) -> i32 {
    guard(-1, || Ok((*arena).settle().map(|()| 0)?))
}

/// # Safety
/// `arena` is from `braid_arena`.
#[no_mangle]
pub unsafe extern "C" fn braid_undo(arena: *mut Arena) -> i32 {
    guard(-1, || Ok((*arena).undo().map(|()| 0)?))
}

/// Opens a gate at `host`, on a port the system picks.
///
/// # Safety
/// `host` is a C string.
#[no_mangle]
pub unsafe extern "C" fn braid_gate(host: *const c_char) -> *mut Gate {
    guard(ptr::null_mut(), || Ok(Box::into_raw(Box::new(Gate::open((text(host)?, 0))?))))
}

/// Writes the gate's 16-byte token, and returns its port.
///
/// # Safety
/// `gate` is from `braid_gate`, and `token` has room for 16 bytes.
#[no_mangle]
pub unsafe extern "C" fn braid_gate_port(gate: *mut Gate, token: *mut [u8; 16]) -> i32 {
    guard(-1, || {
        *token = (*gate).token();
        Ok((*gate).port()?.into())
    })
}

/// # Safety
/// `gate` is from `braid_gate`, and is not used again.
#[no_mangle]
pub unsafe extern "C" fn braid_gate_close(gate: *mut Gate) {
    drop(Box::from_raw(gate));
}

/// Starts to take the reports of copies 1 to `copies - 1`.
///
/// # Safety
/// `gate` is from `braid_gate`, and is not used again. `arena` is from `braid_arena`.
#[no_mangle]
pub unsafe extern "C" fn braid_receive(gate: *mut Gate, arena: *const Arena, copies: u32) -> *mut Waiting {
    let gate = *Box::from_raw(gate);
    guard(ptr::null_mut(), || Ok(Box::into_raw(Box::new(gate.receive(copies, (*arena).most())?))))
}

/// Waits up to `milliseconds` and writes the numbers of the copies still to wait for, at most `room`
/// of them. Returns how many there are. It is time for `braid_join` when there are none.
///
/// # Safety
/// `waiting` is from `braid_receive`, and `missing` has room for `room` numbers.
#[no_mangle]
pub unsafe extern "C" fn braid_wait(waiting: *const Waiting, milliseconds: u32, missing: *mut u32, room: u32) -> i32 {
    guard(-1, || {
        let still = (*waiting).wait(Duration::from_millis(milliseconds.into()));
        for (i, copy) in still.iter().take(room as usize).enumerate() {
            *missing.add(i) = *copy;
        }
        Ok(still.len() as i32)
    })
}

/// Whether a copy has said that it failed: 1 or 0. Then nothing will be merged, and `braid_join` says why.
///
/// # Safety
/// `waiting` is from `braid_receive`.
#[no_mangle]
pub unsafe extern "C" fn braid_failed(waiting: *const Waiting) -> i32 {
    guard(-1, || Ok((*waiting).failed().into()))
}

/// From now on only the next life of copy `copy` can report. Returns which that is, from 1, or 0 if the copy has
/// reported after all.
///
/// # Safety
/// `waiting` is from `braid_receive`.
#[no_mangle]
pub unsafe extern "C" fn braid_again(waiting: *const Waiting, copy: u32) -> i32 {
    guard(-1, || Ok((*waiting).again(copy).unwrap_or(0) as i32))
}

/// # Safety
/// `waiting` is from `braid_receive`, and is not used again.
#[no_mangle]
pub unsafe extern "C" fn braid_give_up(waiting: *mut Waiting) {
    drop(Box::from_raw(waiting));
}

/// What `braid_join` found.
#[repr(C)]
#[derive(Default)]
pub struct Joined {
    /// Bytes of elements that all copies changed.
    pub changed: u64,
    /// Where the conflict is.
    pub at: u64,
    /// How many copies are in conflict, or 1 for the copy that failed or is missing.
    pub copies: u32,
}

/// Merges the reports and this copy's own changes. Returns 0 when it did, 1 when copies are in
/// conflict, 2 when a copy failed and 3 when one is missing. The numbers of those copies are in
/// `who`, and `braid_error` has the message of the copy that failed. Only 0 changes the memory.
///
/// # Safety
/// `waiting` is from `braid_receive`, and is not used again. `arena` is from `braid_arena`,
/// `joined` can be written, and `who` has room for one number for each copy.
#[no_mangle]
pub unsafe extern "C" fn braid_join(arena: *mut Arena, waiting: *mut Waiting, joined: *mut Joined, who: *mut u32) -> i32 {
    let waiting = *Box::from_raw(waiting);
    guard(-1, || {
        *joined = Joined::default();
        let reports = waiting.finish();
        // A copy's own message says more than that another copy is missing.
        for (copy, report) in (1..).zip(&reports) {
            if let Some(Report::Failed(message)) = report {
                (*joined).copies = 1;
                *who = copy;
                say(message);
                return Ok(2);
            }
        }
        let mut patches = vec![(*arena).patch(0)?];
        for (copy, report) in (1..).zip(reports) {
            match report {
                Some(Report::Done(patch)) => patches.push(patch),
                _ => {
                    (*joined).copies = 1;
                    *who = copy;
                    return Ok(3);
                }
            }
        }
        (*joined).changed = patches.iter().map(|patch| patch.changed() as u64).sum();
        match (*arena).take_in(patches)? {
            Ok(()) => Ok(0),
            Err(Refused::Conflict { at, copies }) => {
                (*joined).at = at;
                (*joined).copies = copies.len() as u32;
                ptr::copy_nonoverlapping(copies.as_ptr(), who, copies.len());
                Ok(1)
            }
            Err(refused) => Err(refused.into()),
        }
    })
}

/// Sends what copy `copy` changed in this life to the gate, and returns once it is there.
///
/// # Safety
/// `arena` is from `braid_arena`, `host` is a C string, and `token` has 16 bytes.
#[no_mangle]
pub unsafe extern "C" fn braid_send(
    arena: *const Arena, host: *const c_char, port: u16, token: *const [u8; 16], copy: u32, life: u32, seconds: u32,
) -> i32 {
    guard(-1, || {
        let report = Report::Done((*arena).patch(copy)?);
        let long = Duration::from_secs(seconds.into());
        Ok(join::send((text(host)?, port), *token, copy, life, &report, long).map(|()| 0)?)
    })
}

/// Tells the gate that copy `copy` failed, with a message of `len` bytes.
///
/// # Safety
/// `host` is a C string, `token` has 16 bytes and `message` has `len`.
#[no_mangle]
pub unsafe extern "C" fn braid_send_failure(
    host: *const c_char, port: u16, token: *const [u8; 16], copy: u32, life: u32, message: *const u8, len: u64,
    seconds: u32,
) -> i32 {
    guard(-1, || {
        let message = String::from_utf8_lossy(slice::from_raw_parts(message, len as usize));
        let long = Duration::from_secs(seconds.into());
        let report = Report::Failed(message.into_owned());
        Ok(join::send((text(host)?, port), *token, copy, life, &report, long).map(|()| 0)?)
    })
}
