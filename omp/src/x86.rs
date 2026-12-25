//! Finds the atomic instructions in a program's machine code.
//!
//! Where threads change one number together a compiler puts an atomic instruction right there, and calls nothing.
//! So the code itself is all that tells if a program does so, and how large such numbers are. For that this reads
//! x86-64 instructions, but only as far as to know where the next one begins.

/// How many bytes the largest number has that this code changes atomically. 1 if there is none.
pub fn largest_atomic(code: &[u8]) -> u64 {
    let (mut at, mut most) = (0, 1);
    while at < code.len() {
        match read(&code[at..]) {
            Some((len, atomic)) => {
                at += len;
                most = most.max(atomic);
            }
            // What is no instruction is most likely some data, after which the right place is soon found again.
            None => at += 1,
        }
    }
    most
}

/// The length of the first instruction.
pub fn len(code: &[u8]) -> Option<usize> {
    read(code).map(|it| it.0)
}

/// Whether the first instruction changes memory atomically. An exchange always does.
pub fn is_atomic(code: &[u8]) -> bool {
    let op = code.iter().find(|byte| !matches!(byte, 0x66 | 0xf2 | 0xf3 | 0x40..=0x4f));
    read(code).map_or(false, |(_, size)| size > 0) || matches!(op, Some(0x86 | 0x87))
}

/// The length of the first instruction, and the bytes of the number that it changes atomically or 0.
fn read(code: &[u8]) -> Option<(usize, u64)> {
    let mut at = 0;
    let (mut lock, mut half, mut short) = (false, false, false);
    loop {
        match code.get(at)? {
            0xf0 => lock = true,
            0x66 => half = true,
            0x67 => short = true,
            0xf2 | 0xf3 | 0x2e | 0x36 | 0x3e | 0x26 | 0x64 | 0x65 => {}
            _ => break,
        }
        at += 1;
    }
    let mut wide = false;
    if code.get(at)? & 0xf0 == 0x40 {
        wide = code[at] & 8 != 0;
        at += 1;
    }
    // A number in the instruction has this many bytes, if it is not a short one.
    let number = if half && !wide { 2 } else { 4 };
    let op = *code.get(at)?;
    at += 1;
    let next = |at: usize| code.get(at).copied();
    // Whether a byte follows that says which registers and memory it is about, and how many bytes come at the end.
    let (more, end) = match op {
        0x0f => {
            let op = next(at)?;
            at += 1;
            match op {
                0x38 | 0x3a => {
                    at += 1;
                    (true, usize::from(op == 0x3a))
                }
                0x80..=0x8f => (false, 4),
                0x05..=0x09 | 0x0b | 0x0e | 0x30..=0x37 | 0x77 | 0xa0..=0xa2 | 0xa8..=0xaa | 0xc8..=0xcf => (false, 0),
                0x70..=0x73 | 0xa4 | 0xac | 0xba | 0xc2 | 0xc4..=0xc6 => (true, 1),
                _ => (true, 0),
            }
        }
        // The newer instructions for many numbers at once. None of them is atomic.
        0xc5 | 0xc4 | 0x62 => {
            let (map, skip) = match op {
                0xc5 => (1, 1),
                0xc4 => (next(at)? & 0x1f, 2),
                _ => (next(at)? & 7, 3),
            };
            let op = next(at + skip)?;
            at += skip + 1;
            match (map, op) {
                (1, 0x77) => (false, 0),
                (3, _) | (1, 0x70..=0x73 | 0xc2 | 0xc4..=0xc6) => (true, 1),
                _ => (true, 0),
            }
        }
        0x00..=0x3f => match op & 7 {
            0..=3 => (true, 0),
            4 => (false, 1),
            5 => (false, number),
            _ => return None,
        },
        0x50..=0x5f | 0x6c..=0x6f | 0x90..=0x99 | 0x9b..=0x9f | 0xa4..=0xa7 | 0xaa..=0xaf => (false, 0),
        0x63 | 0x84..=0x8f | 0xd0..=0xd3 | 0xd8..=0xdf | 0xfe | 0xff => (true, 0),
        0x68 | 0xa9 => (false, number),
        0x69 | 0x81 | 0xc7 => (true, number),
        0x6a | 0x70..=0x7f | 0xa8 | 0xb0..=0xb7 | 0xcd | 0xe0..=0xe7 | 0xeb => (false, 1),
        0x6b | 0x80 | 0x83 | 0xc0 | 0xc1 | 0xc6 => (true, 1),
        0xa0..=0xa3 => (false, if short { 4 } else { 8 }),
        0xb8..=0xbf => (false, if wide { 8 } else { number }),
        0xc2 | 0xca => (false, 2),
        0xc8 => (false, 3),
        0xe8 | 0xe9 => (false, 4),
        0xc3 | 0xc9 | 0xcb | 0xcc | 0xcf | 0xd7 | 0xec..=0xef | 0xf1 | 0xf4 | 0xf5 | 0xf8..=0xfd => (false, 0),
        // Only the first two of these have a number.
        0xf6 => (true, usize::from(next(at)? >> 3 & 7 < 2)),
        0xf7 => (true, if next(at)? >> 3 & 7 < 2 { number } else { 0 }),
        _ => return None,
    };
    let last = at - 1;
    let mut memory = false;
    if more {
        let what = next(at)?;
        at += 1;
        let (mode, mut base) = (what >> 6, what & 7);
        memory = mode != 3;
        if memory && base == 4 {
            base = next(at)? & 7;
            at += 1;
        }
        at += match mode {
            0 if base == 5 => 4,
            1 => 1,
            2 => 4,
            _ => 0,
        };
    }
    let len = at + end;
    let pair = code[last] == 0xc7 && op == 0x0f;
    let size = match () {
        _ if !lock || !memory => 0,
        _ if pair => 8 << u32::from(wide),
        _ if code[last] & 1 == 0 && !(op == 0x0f && matches!(code[last], 0xba)) => 1,
        _ if wide => 8,
        _ => number as u64,
    };
    (len <= code.len()).then_some((len, size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn sizes_of_atomics() {
        let nop = 0x90;
        for (code, size) in [
            (&[0xf0, 0x48, 0x0f, 0xb1, 0x14, 0x25, 0, 0, 0, 0][..], 8), // lock cmpxchg %rdx, 0
            (&[0xf0, 0x01, 0x07], 4),                                   // lock add %eax, (%rdi)
            (&[0xf0, 0x48, 0x83, 0x45, 0xe8, 0x01], 8),                 // lock addq $1, -24(%rbp)
            (&[0xf0, 0x66, 0x41, 0xff, 0x00], 2),                       // lock incw (%r8)
            (&[0xf0, 0xfe, 0x07], 1),                                   // lock incb (%rdi)
            (&[0xf0, 0x48, 0x0f, 0xc7, 0x0f], 16),                      // lock cmpxchg16b (%rdi)
            (&[0x48, 0x8b, 0x45, 0xf0, 0x48, 0x01, 0x45, 0xe8], 1),     // mov -16(%rbp), %rax; add %rax, -24(%rbp)
        ] {
            let code: Vec<u8> = code.iter().copied().chain([nop; 4]).collect();
            assert_eq!(largest_atomic(&code), size, "{code:x?}");
        }
    }

    /// Reads large programs like binutils does, if that is here.
    #[test]
    fn same_as_objdump() {
        let own = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        for file in [&own, "/lib/x86_64-linux-gnu/libc.so.6", "/lib/x86_64-linux-gnu/libgomp.so.1"] {
            let dump = |what: &[&str]| {
                let it = Command::new("objdump").args(what).arg(file).output().ok()?;
                Some(String::from_utf8_lossy(&it.stdout).into_owned())
            };
            let Some(heads) = dump(&["-h"]) else { return };
            let Some(line) = heads.lines().find(|line| line.split_whitespace().nth(1) == Some(".text")) else {
                continue;
            };
            let word = |n: usize| usize::from_str_radix(line.split_whitespace().nth(n).unwrap(), 16).unwrap();
            let (size, start, from) = (word(2), word(3), word(5));
            let whole = std::fs::read(file).unwrap();
            let code = &whole[from..from + size];
            let text = dump(&["-d", "-j", ".text", "--no-show-raw-insn", "-w"]).unwrap();
            let theirs: Vec<(usize, &str)> = text
                .lines()
                .filter_map(|line| line.trim().split_once(":\t"))
                .filter_map(|(at, what)| Some((usize::from_str_radix(at, 16).ok()? - start, what)))
                .collect();
            let mut ours = std::collections::HashMap::new();
            let mut at = 0;
            while at < code.len() {
                let (len, atomic) = read(&code[at..]).unwrap_or((1, 0));
                ours.insert(at, atomic);
                at += len;
            }
            let wrong: Vec<_> = theirs
                .iter()
                .filter(|(at, what)| ours.get(at).map(|atomic| *atomic > 0) != Some(what.starts_with("lock ")))
                .collect();
            let locks = theirs.iter().filter(|(_, what)| what.starts_with("lock ")).count();
            println!("{file}: {} instructions, {locks} atomic, {} read wrongly", theirs.len(), wrong.len());
            assert!(!theirs.is_empty() && wrong.len() * 10_000 <= theirs.len(), "{:x?}", &wrong[..wrong.len().min(20)]);
        }
    }
}
