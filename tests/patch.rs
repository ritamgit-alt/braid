//! Random copies on random arrays, held against a plain model that has none of Braid's code.

use braid::patch::{merge, PAGE};
use braid::{Layout, Patch, Refused, Region, Rule};

mod random;
use random::Random;

const ROUNDS: u64 = 6_000;

struct Array {
    region: Region,
    elements: usize,
}

fn arrays(random: &mut Random) -> (Vec<Array>, Layout, usize) {
    let (mut arrays, mut layout, mut at) = (Vec::new(), Layout::default(), 0);
    for _ in 0..1 + random.below(4) {
        let rule = [Rule::One, Rule::One, Rule::SumWhole, Rule::SumFloat][random.below(4)];
        let grain = match rule {
            Rule::One => 1 << random.below(5),
            Rule::SumWhole => 1 << random.below(4),
            Rule::SumFloat => 4 << random.below(2),
        };
        // Some end in the middle of a page, some just at its edge, some go on into the next.
        let elements = match random.below(3) {
            0 => 1 + random.below(40),
            1 => PAGE / grain,
            _ => PAGE / grain + 1 + random.below(40),
        };
        let region = Region { at: at as u64, len: (elements * grain) as u64, grain: grain as u32, rule };
        assert!(layout.add(region));
        arrays.push(Array { region, elements });
        at += (elements * grain + PAGE - 1) / PAGE * PAGE;
    }
    (arrays, layout, at)
}

/// Small numbers, so that writes often change part of an element or nothing, and float sums are exact.
fn value(random: &mut Random, array: &Array) -> Vec<u8> {
    let grain = array.region.grain as usize;
    match (array.region.rule, grain) {
        (Rule::SumFloat, 4) => (random.below(9) as f32 - 4.0).to_ne_bytes().to_vec(),
        (Rule::SumFloat, _) => (random.below(9) as f64 - 4.0).to_ne_bytes().to_vec(),
        _ => (0..grain).map(|_| [0, 1, 255][random.below(3)]).collect(),
    }
}

fn number(bytes: &[u8]) -> u64 {
    bytes.iter().rev().fold(0, |sum, byte| sum << 8 | u64::from(*byte))
}

/// What the element is after copies left `new` in place of `old`, or None for a conflict.
fn model(array: &Array, old: &[u8], new: &[&[u8]]) -> Option<Vec<u8>> {
    match (array.region.rule, new) {
        (_, []) => Some(old.to_vec()),
        (_, [one]) => Some(one.to_vec()),
        (Rule::One, _) => None,
        (Rule::SumWhole, _) => {
            let sum = new.iter().fold(number(old), |sum, x| sum.wrapping_add(number(x)).wrapping_sub(number(old)));
            Some(sum.to_le_bytes()[..old.len()].to_vec())
        }
        (Rule::SumFloat, _) if old.len() == 4 => {
            let float = |x: &[u8]| f32::from_ne_bytes(x.try_into().unwrap());
            Some(new.iter().fold(float(old), |sum, x| sum + float(x) - float(old)).to_ne_bytes().to_vec())
        }
        (Rule::SumFloat, _) => {
            let float = |x: &[u8]| f64::from_ne_bytes(x.try_into().unwrap());
            Some(new.iter().fold(float(old), |sum, x| sum + float(x) - float(old)).to_ne_bytes().to_vec())
        }
    }
}

/// Returns how many rounds had a conflict.
fn rounds(seed: u64, clashes: bool) -> u64 {
    let mut random = Random(seed);
    let mut conflicts = 0;
    for round in 0..ROUNDS {
        let (arrays, layout, size) = arrays(&mut random);
        let mut base = vec![0; size];
        for array in &arrays {
            for element in base[array.region.at as usize..].chunks_mut(array.region.grain as usize).take(array.elements) {
                element.copy_from_slice(&value(&mut random, array));
            }
        }
        let count = 1 + random.below(6);
        let mut copies = vec![base.clone(); count];
        for array in &arrays {
            for turn in 0..random.below(80) {
                let element = random.below(array.elements);
                // Without clashes, each element belongs to one copy. A sum belongs to all.
                let own = !clashes && array.region.rule == Rule::One;
                let copy = if own { element % count } else { random.below(count) };
                let grain = array.region.grain as usize;
                let run = if turn % 8 == 0 && !own { 1 + random.below(20) } else { 1 };
                for element in element..(element + run).min(array.elements) {
                    let at = array.region.at as usize + element * grain;
                    copies[copy][at..at + grain].copy_from_slice(&value(&mut random, array));
                }
            }
        }

        let (mut wanted, mut conflict) = (base.clone(), None);
        for array in &arrays {
            let grain = array.region.grain as usize;
            for element in 0..array.elements {
                let at = array.region.at as usize + element * grain;
                let place = at..at + grain;
                let old = &base[place.clone()];
                let who: Vec<u32> =
                    (0..count as u32).filter(|c| &copies[*c as usize][place.clone()] != old).collect();
                let new: Vec<&[u8]> = who.iter().map(|c| &copies[*c as usize][place.clone()]).collect();
                match model(array, old, &new) {
                    Some(value) => wanted[place].copy_from_slice(&value),
                    None => {
                        conflict.get_or_insert(Refused::Conflict { at: at as u64, copies: who });
                    }
                }
            }
        }

        let every: Vec<usize> = (0..size / PAGE).collect();
        let mut patches: Vec<Patch> = (0..count)
            .map(|c| Patch::new(c as u32, &layout, &base, &copies[c], &every))
            .map(|patch| Patch::decode(&patch.encode()).expect("a patch reads back"))
            .collect();
        for patch in &patches {
            assert!(patch.encode().len() as u64 <= Patch::most(size));
        }
        // The order in which the copies answer must not matter.
        for i in (1..patches.len()).rev() {
            patches.swap(i, random.below(i + 1));
        }
        let mut memory = base.clone();
        match (merge(&mut memory, &layout, patches), conflict) {
            (Ok(()), None) => assert!(memory == wanted, "seed {seed} round {round}: wrong memory"),
            (Err(got), Some(want)) => {
                assert_eq!(got, want, "seed {seed} round {round}");
                assert!(memory == base, "a refused merge changed the memory");
                conflicts += 1;
            }
            (got, want) => panic!("seed {seed} round {round}: got {got:?}, wanted {want:?}"),
        }
    }
    conflicts
}

#[test]
fn copies_that_keep_apart_always_merge() {
    assert_eq!(rounds(0x9E37_79B9_7F4A_7C15, false), 0);
}

#[test]
fn every_conflict_is_found_with_every_copy_in_it() {
    let conflicts = rounds(0xD1B5_4A32_D192_ED03, true);
    // Both kinds have to turn up often, or this test shows nothing.
    assert!((ROUNDS / 20..ROUNDS * 19 / 20).contains(&conflicts), "{conflicts} conflicts");
}

fn layout(len: u64, grain: u32, rule: Rule) -> Layout {
    let mut layout = Layout::default();
    assert!(layout.add(Region { at: 0, len, grain, rule }));
    layout
}

/// 1e16 + 1 is 1e16 in a double, so here another order gives another sum.
#[test]
fn a_float_sum_does_not_depend_on_who_was_first() {
    let layout = layout(8, 8, Rule::SumFloat);
    let patch = |copy: u32| {
        let mine: f64 = [1e16, 1.0, -1e16, 1.0][copy as usize];
        Patch::new(copy, &layout, &0f64.to_ne_bytes(), &mine.to_ne_bytes(), &[0])
    };
    let sum = |order: [u32; 4]| {
        let mut memory = 0f64.to_ne_bytes();
        merge(&mut memory, &layout, order.map(patch).to_vec()).unwrap();
        f64::from_ne_bytes(memory)
    };
    assert_eq!(1e16 + 1.0 - 1e16 + 1.0, 1.0);
    assert_eq!(1e16 - 1e16 + 1.0 + 1.0, 2.0);
    for order in [[0, 1, 2, 3], [0, 2, 1, 3], [3, 2, 1, 0], [2, 0, 3, 1]] {
        assert_eq!(sum(order), 1.0, "{order:?}");
    }
}

/// Merging bytes instead of elements would build a number that no copy wrote.
#[test]
fn a_number_is_never_torn() {
    let mut memory = 0u32.to_le_bytes();
    let base = memory;
    let write = |grain, copy, number: u32| {
        Patch::new(copy, &layout(4, grain, Rule::One), &base, &number.to_le_bytes(), &[0])
    };
    let refused = merge(&mut memory, &layout(4, 4, Rule::One), vec![write(4, 0, 1), write(4, 1, 256)]);
    assert_eq!(refused, Err(Refused::Conflict { at: 0, copies: vec![0, 1] }));
    assert_eq!(memory, base);
    // This is what it would do with bytes.
    merge(&mut memory, &layout(4, 1, Rule::One), vec![write(1, 0, 1), write(1, 1, 256)]).unwrap();
    assert_eq!(u32::from_le_bytes(memory), 257);
}

#[test]
fn a_patch_that_does_not_fit_the_layout_is_refused() {
    let (base, mine) = ([0; 64], [1; 64]);
    let patch = |copy, len, grain| Patch::new(copy, &layout(len, grain, Rule::One), &base, &mine, &[0]);
    let try_it = |size: usize, len, grain, patch| merge(&mut vec![0; size], &layout(len, grain, Rule::One), vec![patch]);
    assert_eq!(try_it(64, 64, 8, patch(3, 64, 8)), Ok(()));
    assert_eq!(try_it(64, 32, 8, patch(3, 64, 8)), Err(Refused::Misplaced(3)), "past the array");
    assert_eq!(try_it(64, 64, 16, patch(3, 40, 8)), Err(Refused::Misplaced(3)), "part of an element");
    assert_eq!(try_it(32, 64, 8, patch(3, 64, 8)), Err(Refused::Misplaced(3)), "past the memory");
}

#[test]
fn a_layout_takes_only_what_can_be_merged() {
    let add = |at, len, grain, rule| Layout::default().add(Region { at, len, grain, rule });
    assert!(add(0, 32, 16, Rule::One));
    assert!(!add(0, 32, 16, Rule::SumFloat), "no sums of complex numbers");
    assert!(!add(0, 32, 2, Rule::SumFloat), "nor of half floats");
    assert!(!add(0, 32, 3, Rule::One) && !add(0, 32, 0, Rule::One) && !add(0, 32, 32, Rule::One));
    assert!(!add(0, 0, 1, Rule::One) && !add(0, 7, 2, Rule::One) && !add(8, 32, 1, Rule::One));
    let mut layout = layout(5000, 1, Rule::One);
    assert!(!layout.add(Region { at: 4096, len: 1, grain: 1, rule: Rule::One }), "over another");
}

#[test]
fn damaged_patches_never_panic_and_cut_ones_are_refused() {
    let mut random = Random(0xA076_1D64_78BD_642F);
    let mut layout = layout(PAGE as u64, 2, Rule::One);
    assert!(layout.add(Region { at: PAGE as u64, len: 512, grain: 8, rule: Rule::SumFloat }));
    let base = vec![0; 2 * PAGE];
    let mut mine = base.clone();
    for _ in 0..60 {
        mine[random.below(PAGE + 512)] = 7;
    }
    let good = Patch::new(1, &layout, &base, &mine, &[0, 1]).encode();
    for cut in 0..good.len() {
        assert_eq!(Patch::decode(&good[..cut]), None);
    }
    let mut read = 0;
    for _ in 0..200_000 {
        let mut bad = good.clone();
        for _ in 0..1 + random.below(4) {
            let at = random.below(bad.len());
            bad[at] = random.next() as u8;
        }
        if let Some(patch) = Patch::decode(&bad) {
            // What still reads as a patch must be safe to use.
            let _ = merge(&mut base.clone(), &layout, vec![patch.clone(), patch]);
            read += 1;
        }
    }
    assert!(read > 1_000, "only {read} got as far as the merge");
}
