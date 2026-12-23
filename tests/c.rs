//! What other languages rely on when they get the order of things wrong, or a copy is gone.

use braid::c::*;
use std::ffi::CStr;
use std::ptr::null_mut;

const HOST: *const std::ffi::c_char = b"127.0.0.1\0".as_ptr().cast();

fn error() -> String {
    unsafe { CStr::from_ptr(braid_error()) }.to_str().unwrap().to_owned()
}

/// A program of three copies in one process: copy 1 reports, and copy 2 does what `last` says.
fn program(last: impl FnOnce(u16, *const [u8; 16])) -> (i32, u32, Vec<u8>) {
    unsafe {
        let arena = braid_arena(4096);
        assert_eq!(braid_allocate(arena, 8, 1, 0), 0);
        assert_eq!(braid_settle(arena), 0);
        let (gate, mut token) = (braid_gate(HOST), [0; 16]);
        let port = braid_gate_port(gate, &mut token) as u16;
        let waiting = braid_receive(gate, arena, 3);
        assert_eq!(braid_send(arena, HOST, port, &token, 1, 0, 5), 0);
        last(port, &token);
        *braid_memory(arena) = 7;
        let (mut joined, mut who) = (Joined::default(), [9; 3]);
        let found = braid_join(arena, waiting, &mut joined, who.as_mut_ptr());
        // What is in the base shows once the program's own writes are given up.
        assert_eq!(braid_undo(arena), 0);
        let memory = std::slice::from_raw_parts(braid_memory(arena), 8).to_vec();
        (found, who[0], memory)
    }
}

#[test]
fn a_missing_copy_never_passes_for_one_that_changed_nothing() {
    assert_eq!(program(|_, _| ()), (3, 2, vec![0; 8]));
}

#[test]
fn a_failed_copy_is_named_and_its_message_kept() {
    let failed = program(|port, token| unsafe {
        assert_eq!(braid_send_failure(HOST, port, token, 2, 0, b"bad row".as_ptr(), 7, 5), 0);
    });
    assert_eq!(failed, (2, 2, vec![0; 8]));
    assert_eq!(error(), "bad row");
}

#[test]
fn it_merges_when_all_are_there() {
    let merged = program(|port, token| unsafe {
        let arena = braid_arena(4096);
        assert_eq!(braid_allocate(arena, 8, 1, 0), 0);
        *braid_memory(arena).add(3) = 5;
        assert_eq!(braid_send(arena, HOST, port, token, 2, 0, 5), 0);
    });
    assert_eq!(merged, (0, 9, vec![7, 0, 0, 5, 0, 0, 0, 0]));
}

#[test]
fn a_copy_that_is_made_again_counts_and_the_lost_one_does_not() {
    unsafe {
        let arena = braid_arena(4096);
        assert_eq!(braid_allocate(arena, 8, 1, 0), 0);
        assert_eq!(braid_settle(arena), 0);
        let (gate, mut token) = (braid_gate(HOST), [0; 16]);
        let port = braid_gate_port(gate, &mut token) as u16;
        let waiting = braid_receive(gate, arena, 2);
        assert_eq!(braid_again(waiting, 1), 1);
        let send = |value, life| {
            let copy = braid_arena(4096);
            assert_eq!(braid_allocate(copy, 8, 1, 0), 0);
            *braid_memory(copy).add(3) = value;
            braid_send(copy, HOST, port, &token, 1, life, 5)
        };
        assert_eq!(send(4, 0), -1);
        assert!(error().contains("given up as lost"), "{}", error());
        assert_eq!(send(5, 1), 0);
        // It has reported, so it is not lost any more.
        assert_eq!(braid_again(waiting, 1), 0);
        let (mut joined, mut who) = (Joined::default(), [9; 2]);
        assert_eq!(braid_join(arena, waiting, &mut joined, who.as_mut_ptr()), 0);
        assert_eq!(*braid_memory(arena).add(3), 5);
    }
}

#[test]
fn what_fails_says_why() {
    unsafe {
        assert_eq!(braid_gate(b"no such host.\0".as_ptr().cast()), null_mut());
        assert!(!error().is_empty());
        let arena = braid_arena(4096);
        assert_eq!(braid_allocate(arena, 8, 1, 7), -1);
        assert_eq!(error(), "there is no such rule");
        assert_eq!(braid_allocate(arena, 1 << 40, 1, 0), -1);
        assert!(error().contains("no room"));
    }
}
