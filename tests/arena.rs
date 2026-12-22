//! Real memory, written in every way a program writes it, held against a plain copy.
//!
//! On Linux this is the test that Braid stands on: the kernel must name exactly the pages that
//! were written. Elsewhere every page counts as written, and only what follows is tested.

use braid::patch::PAGE;
use braid::{Arena, Refused, Rule};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

mod random;
use random::Random;

const PAGES: usize = 96;

fn hold(arena: &Arena, wrote: &BTreeSet<usize>, when: &str) {
    let found: BTreeSet<usize> = arena.written().unwrap().into_iter().collect();
    if cfg!(target_os = "linux") {
        assert_eq!(&found, wrote, "{when}");
    } else {
        assert!(found.is_superset(wrote), "{when}");
    }
}

#[test]
fn a_thousand_rounds_of_writes_are_all_found() {
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    let mut arena = Arena::new(PAGES * PAGE).unwrap();
    assert_eq!(arena.allocate(PAGES * PAGE, 1, Rule::One), Some(0));
    let start = arena.memory().as_ptr();
    let mut noise = File::open("/dev/urandom").unwrap();
    let (mut to, mut from) = UnixStream::pair().unwrap();
    let mut base = vec![0; PAGES * PAGE];
    let mut sum = 0u64;
    for round in 0..1_000 {
        let (mut mine, mut wrote) = (base.clone(), BTreeSet::new());
        for _ in 0..random.below(24) {
            let at = random.below(PAGES * PAGE - 1);
            let most = [8, 300, 3 * PAGE][random.below(3)];
            let len = 1 + random.below(most).min(PAGES * PAGE - at - 1);
            let place = at..at + len;
            let memory = &mut arena.memory()[place.clone()];
            let len = match random.below(5) {
                // The program writes.
                0 => {
                    memory.fill(random.next() as u8);
                    len
                }
                1 => {
                    memory[0] ^= 1;
                    1
                }
                // The kernel writes for it, which is where write protection fails.
                2 => {
                    noise.read_exact(memory).unwrap();
                    len
                }
                3 => {
                    let some = len.min(4096);
                    to.write_all(&vec![round as u8; some]).unwrap();
                    from.read_exact(&mut memory[..some]).unwrap();
                    some
                }
                // It only reads, which must not count.
                _ => {
                    sum += memory.iter().map(|byte| u64::from(*byte)).sum::<u64>();
                    continue;
                }
            };
            mine[place.clone()].copy_from_slice(&arena.memory()[place]);
            wrote.extend(at / PAGE..=(at + len - 1) / PAGE);
        }
        hold(&arena, &wrote, &format!("round {round}"));
        assert!(arena.memory() == mine, "round {round}");
        match random.below(4) {
            0 => arena.undo().unwrap(),
            1 => {
                arena.settle().unwrap();
                base = mine;
            }
            _ => {
                let patch = arena.patch(0).unwrap();
                assert_eq!(arena.take_in(vec![patch]).unwrap(), Ok(()));
                base = mine;
            }
        }
        assert!(arena.memory() == base, "round {round}: the memory after it");
        assert_eq!(arena.memory().as_ptr(), start, "arrays would point elsewhere");
        // That read touched every page and wrote none.
        hold(&arena, &BTreeSet::new(), "after a read of everything");
    }
    assert!(sum > 0);
}

#[test]
fn a_refused_merge_leaves_both_the_memory_and_the_base() {
    let mut arena = Arena::new(PAGE).unwrap();
    arena.allocate(PAGE, 1, Rule::One).unwrap();
    arena.memory()[7] = 1;
    arena.settle().unwrap();
    arena.memory()[7] = 2;
    let (mine, other) = (arena.patch(0).unwrap(), arena.patch(1).unwrap());
    let refused = arena.take_in(vec![mine, other]).unwrap();
    assert_eq!(refused, Err(Refused::Conflict { at: 7, copies: vec![0, 1] }));
    assert_eq!(arena.memory()[7], 2, "what the program wrote");
    arena.undo().unwrap();
    assert_eq!(arena.memory()[7], 1, "what was there at the fork");
}

#[test]
fn an_arena_can_be_larger_than_the_machines_memory() {
    let mut arena = Arena::new(64 << 30).unwrap();
    let at = arena.allocate(PAGE, 1, Rule::One).unwrap();
    arena.memory()[at] = 7;
    arena.settle().unwrap();
    arena.memory()[at] = 8;
    assert!(arena.written().unwrap().contains(&0));
    arena.undo().unwrap();
    assert_eq!(arena.memory()[at], 7);
}

#[test]
fn arrays_start_on_pages_and_never_overlap() {
    let mut arena = Arena::new(4 * PAGE).unwrap();
    assert_eq!(arena.allocate(1, 1, Rule::One), Some(0));
    assert_eq!(arena.allocate(PAGE + 8, 8, Rule::SumFloat), Some(PAGE));
    assert_eq!(arena.allocate(0, 1, Rule::One), None);
    assert_eq!(arena.allocate(usize::MAX - 5, 1, Rule::One), None);
    let room = arena.memory().len() - 3 * PAGE;
    assert_eq!(arena.allocate(room + 1, 1, Rule::One), None);
    assert_eq!(arena.allocate(room, 1, Rule::One), Some(3 * PAGE));
    assert_eq!(arena.allocate(1, 1, Rule::One), None);
}

#[test]
fn only_a_page_of_the_programs_own_counts_as_written() {
    use braid::arena::is_written;
    assert!(is_written(1 << 63));
    assert!(is_written(1 << 62), "written, then swapped out");
    assert!(!is_written(1 << 63 | 1 << 61), "read, so still the file's");
    assert!(!is_written(0), "never touched");
}
