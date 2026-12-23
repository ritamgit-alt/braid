//! What one copy changed since the fork, and how the changes of many copies go together.

use std::fmt;
use std::ops::Range;

/// The unit in which memory is looked at. Regions start on its edges.
pub const PAGE: usize = 4096;

/// What happens when several copies changed one element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// At most one copy may change an element. Two are a conflict.
    One,
    /// What each copy added to the element is added up, as whole numbers that wrap around.
    SumWhole,
    /// The same for floating-point numbers. They are added in the order of the copies' numbers,
    /// so the result does not depend on which copy was done first.
    SumFloat,
}

/// Part of the memory whose elements have one size and one rule. One array is one region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub at: u64,
    pub len: u64,
    /// The size of one element in bytes. An element is never merged in parts: from 1 and 256 in
    /// two copies, merging bytes would make 257, which neither of them wrote.
    pub grain: u32,
    pub rule: Rule,
}

impl Region {
    fn end(&self) -> u64 {
        self.at + self.len
    }
}

/// The regions, in order and apart. Every copy has the same ones: they are laid out before the fork.
#[derive(Debug, Clone, Default)]
pub struct Layout(Vec<Region>);

impl Layout {
    /// Adds a region behind the others. It says no to one that breaks the rules above.
    pub fn add(&mut self, region: Region) -> bool {
        let grain = match region.rule {
            Rule::One => matches!(region.grain, 1 | 2 | 4 | 8 | 16),
            Rule::SumWhole => matches!(region.grain, 1 | 2 | 4 | 8),
            Rule::SumFloat => matches!(region.grain, 4 | 8),
        };
        let good = grain
            && region.len > 0
            && region.at % PAGE as u64 == 0
            && region.len % u64::from(region.grain) == 0
            && region.at.checked_add(region.len).is_some()
            && self.0.last().map_or(true, |last| last.end() <= region.at);
        if good {
            self.0.push(region);
        }
        good
    }

    pub fn regions(&self) -> &[Region] {
        &self.0
    }

    /// The region that holds all of `run`, when the run also keeps to its elements.
    fn holds(&self, run: Run) -> Option<&Region> {
        let next = self.0.partition_point(|region| region.at <= run.at);
        let region = self.0.get(next.checked_sub(1)?)?;
        let grain = u64::from(region.grain);
        let whole = (run.at - region.at) % grain == 0 && u64::from(run.len) % grain == 0;
        (whole && run.end() <= region.end()).then_some(region)
    }
}

/// Runs of whole elements that differ from the memory at the fork, with their new bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    pub copy: u32,
    /// In order and apart, so runs that overlap are always from two copies.
    runs: Vec<Run>,
    data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    at: u64,
    len: u32,
}

impl Run {
    fn end(self) -> u64 {
        self.at + u64::from(self.len)
    }
}

impl Patch {
    /// What differs between `base` and `mine` in the pages `written`, which are in rising order.
    pub fn new(copy: u32, layout: &Layout, base: &[u8], mine: &[u8], written: &[usize]) -> Patch {
        assert_eq!(base.len(), mine.len());
        Patch::over(copy, layout, written, |place| (&base[place.clone()], &mine[place]))
    }

    /// The same for memory that is not in one piece. `both` gives a part of the base, never more than a page of
    /// one region, and that part as it is now.
    pub fn over<'a>(
        copy: u32, layout: &Layout, written: &[usize], both: impl Fn(Range<usize>) -> (&'a [u8], &'a [u8]),
    ) -> Patch {
        let mut patch = Patch { copy, runs: Vec::new(), data: Vec::new() };
        for region in layout.regions() {
            let (at, end) = (region.at as usize, region.end() as usize);
            let from = written.partition_point(|page| (page + 1) * PAGE <= at);
            // A run may go on over a page's edge, but not over a region's.
            let first = patch.runs.len();
            for page in written[from..].iter().take_while(|page| **page * PAGE < end) {
                let place = page * PAGE..((page + 1) * PAGE).min(end);
                let at = place.start;
                let (base, mine) = both(place);
                if base == mine {
                    continue;
                }
                match region.grain {
                    1 => patch.compare::<1>(first, at, base, mine),
                    2 => patch.compare::<2>(first, at, base, mine),
                    4 => patch.compare::<4>(first, at, base, mine),
                    8 => patch.compare::<8>(first, at, base, mine),
                    _ => patch.compare::<16>(first, at, base, mine),
                }
            }
        }
        patch
    }

    fn compare<const GRAIN: usize>(&mut self, first: usize, at: usize, base: &[u8], mine: &[u8]) {
        let same = |i: usize| base[i..i + GRAIN] == mine[i..i + GRAIN];
        let mut i = 0;
        while i < base.len() {
            if same(i) {
                i += GRAIN;
                continue;
            }
            let from = i;
            while i < base.len() && !same(i) {
                i += GRAIN;
            }
            self.push(first, (at + from) as u64, &mine[from..i]);
        }
    }

    fn push(&mut self, first: usize, at: u64, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        let len = bytes.len() as u32;
        if let Some(last) = self.runs[first..].last_mut() {
            if last.end() == at {
                if let Some(longer) = last.len.checked_add(len) {
                    last.len = longer;
                    return;
                }
            }
        }
        self.runs.push(Run { at, len });
    }

    /// What the copy changed: where each run starts, and its new bytes. They are in order and apart.
    pub fn runs(&self) -> impl Iterator<Item = (u64, &[u8])> + '_ {
        self.pieces().map(|(run, place)| (run.at, &self.data[place]))
    }

    /// How many bytes of elements the copy changed.
    pub fn changed(&self) -> usize {
        self.data.len()
    }

    /// The most bytes a patch of `memory` bytes can take when it is encoded.
    pub fn most(memory: usize) -> u64 {
        // The worst is every second one-byte element: 12 bytes to say where, for 1 of data.
        HEAD as u64 + memory as u64 * 7
    }

    /// Little-endian: magic, copy, runs, bytes of data, the runs, the data.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEAD + self.runs.len() * 12 + self.data.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.copy.to_le_bytes());
        out.extend_from_slice(&(self.runs.len() as u64).to_le_bytes());
        out.extend_from_slice(&(self.data.len() as u64).to_le_bytes());
        for run in &self.runs {
            out.extend_from_slice(&run.at.to_le_bytes());
            out.extend_from_slice(&run.len.to_le_bytes());
        }
        out.extend_from_slice(&self.data);
        out
    }

    /// Reads a patch. Bytes that are cut short, too long or break a patch's rules are refused.
    pub fn decode(bytes: &[u8]) -> Option<Patch> {
        let mut left = bytes;
        if &take(&mut left)? != MAGIC {
            return None;
        }
        let copy = u32::from_le_bytes(take(&mut left)?);
        let count = u64::from_le_bytes(take(&mut left)?);
        let size = u64::from_le_bytes(take(&mut left)?);
        // Held against what is there before anything is allocated for it.
        if count.checked_mul(12)?.checked_add(size)? != left.len() as u64 {
            return None;
        }
        let mut runs = Vec::with_capacity(count as usize);
        let (mut end, mut total) = (0, 0);
        for _ in 0..count {
            let run = Run {
                at: u64::from_le_bytes(take(&mut left)?),
                len: u32::from_le_bytes(take(&mut left)?),
            };
            if run.len == 0 || run.at < end {
                return None;
            }
            end = run.at.checked_add(u64::from(run.len))?;
            total += u64::from(run.len);
            runs.push(run);
        }
        (total == size).then(|| Patch { copy, runs, data: left.to_vec() })
    }

    /// Each run with its place in the data.
    fn pieces(&self) -> impl Iterator<Item = (Run, Range<usize>)> + '_ {
        self.runs.iter().scan(0, |from, run| {
            let place = *from..*from + run.len as usize;
            *from = place.end;
            Some((*run, place))
        })
    }
}

const MAGIC: &[u8; 4] = b"BRD2";
const HEAD: usize = 24;

fn take<const N: usize>(left: &mut &[u8]) -> Option<[u8; N]> {
    let taken = left.get(..N)?.try_into().ok()?;
    *left = &left[N..];
    Some(taken)
}

/// Why patches do not go together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// These copies all changed the element at this byte. It is the first such element.
    Conflict { at: u64, copies: Vec<u32> },
    /// This copy's patch does not keep to the regions and their elements.
    Misplaced(u32),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Conflict { at, copies } => {
                write!(f, "copies {copies:?} all changed the element at byte {at}")
            }
            Refused::Misplaced(copy) => {
                write!(f, "the patch of copy {copy} does not fit the memory's layout")
            }
        }
    }
}

impl std::error::Error for Refused {}

fn check(size: usize, layout: &Layout, patches: &[Patch]) -> Result<(), Refused> {
    let mut all: Vec<(Run, u32)> = Vec::new();
    for patch in patches {
        for run in &patch.runs {
            match layout.holds(*run) {
                Some(region) if region.end() <= size as u64 => {
                    if region.rule == Rule::One {
                        all.push((*run, patch.copy));
                    }
                }
                _ => return Err(Refused::Misplaced(patch.copy)),
            }
        }
    }
    all.sort_unstable_by_key(|(run, _)| run.at);
    // Up to the first overlap the runs lie one after another, so it is with the run just before.
    for pair in all.windows(2) {
        let at = pair[1].0.at;
        if at < pair[0].0.end() {
            let covers = |(run, _): &&(Run, u32)| run.at <= at && at < run.end();
            let mut copies: Vec<u32> = all.iter().filter(covers).map(|(_, copy)| *copy).collect();
            copies.sort_unstable();
            return Err(Refused::Conflict { at, copies });
        }
    }
    Ok(())
}

/// Puts every patch into `memory`, which is as it was at the fork, or changes nothing.
pub fn merge(memory: &mut [u8], layout: &Layout, mut patches: Vec<Patch>) -> Result<(), Refused> {
    check(memory.len(), layout, &patches)?;
    patches.sort_by_key(|patch| patch.copy);
    let sums = |run: Run| layout.holds(run).filter(|region| region.rule != Rule::One);
    if patches.len() > 1 {
        // First each copy's sums become what it added, while the memory is still the old one.
        for patch in &mut patches {
            let pieces: Vec<_> = patch.pieces().collect();
            for (run, place) in pieces {
                if let Some(region) = sums(run) {
                    let old = &memory[run.at as usize..run.end() as usize];
                    each(region, &mut patch.data[place], old, |new, old| new - old, u64::wrapping_sub);
                }
            }
        }
    }
    let alone = patches.len() == 1;
    for patch in &patches {
        for (run, place) in patch.pieces() {
            let to = &mut memory[run.at as usize..run.end() as usize];
            match sums(run) {
                Some(region) if !alone => {
                    each(region, to, &patch.data[place], |old, added| old + added, u64::wrapping_add)
                }
                _ => to.copy_from_slice(&patch.data[place]),
            }
        }
    }
    Ok(())
}

/// `to = with(to, from)` for each element of a region that sums.
fn each(region: &Region, to: &mut [u8], from: &[u8], float: fn(f64, f64) -> f64, whole: fn(u64, u64) -> u64) {
    let grain = region.grain as usize;
    for (to, from) in to.chunks_exact_mut(grain).zip(from.chunks_exact(grain)) {
        match (region.rule, grain) {
            (Rule::SumFloat, 4) => {
                // Doubles hold the sum or difference of two singles well enough to round it once.
                let [a, b] = [&*to, from].map(|x| f64::from(f32::from_ne_bytes(x.try_into().unwrap())));
                to.copy_from_slice(&(float(a, b) as f32).to_ne_bytes());
            }
            (Rule::SumFloat, _) => {
                let [a, b] = [&*to, from].map(|x| f64::from_ne_bytes(x.try_into().unwrap()));
                to.copy_from_slice(&float(a, b).to_ne_bytes());
            }
            _ => {
                // The low bytes of a wrapping sum are the wrapping sum of the low bytes.
                let [a, b] = [&*to, from].map(|x| {
                    let mut wide = [0; 8];
                    wide[..grain].copy_from_slice(x);
                    u64::from_le_bytes(wide)
                });
                to.copy_from_slice(&whole(a, b).to_le_bytes()[..grain]);
            }
        }
    }
}
