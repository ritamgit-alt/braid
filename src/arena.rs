//! Memory that knows which of its pages the program wrote since the fork.
//!
//! virtax's guest kernel is built without userfaultfd and without soft-dirty bits, and write
//! protection makes read(2) into a protected page fail with EFAULT. So the program works in a
//! private mapping of a memory file. The first write to a page, by the program or by the kernel
//! for it, gives the program a page of its own, and the file keeps what was there. Then
//! /proc/self/pagemap tells the two kinds of page apart, and the file is the base to compare with.
//!
//! Where there is no pagemap, every page counts as written. That is slower and never wrong.

use crate::patch::{merge, Layout, Patch, Refused, Region, Rule, PAGE};
use std::ffi::{c_int, c_long, c_void};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::{ptr, slice};

extern "C" {
    fn mmap(at: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
    fn munmap(at: *mut c_void, len: usize) -> c_int;
    fn sysconf(name: c_int) -> c_long;
}

const READ_WRITE: c_int = 1 | 2;
const SHARED: c_int = 1;
/// With MAP_NORESERVE: Linux otherwise takes the whole view for memory that will be used, and refuses
/// one larger than the machine's memory, though most of it is never written.
const PRIVATE: c_int = 2 | if cfg!(target_os = "macos") { 0x40 } else { 0x4000 };
const FIXED: c_int = 0x10;
const PAGE_SIZE: c_int = if cfg!(target_os = "macos") { 29 } else { 30 };

pub struct Arena {
    file: File,
    /// The file itself: the memory as it was at the fork.
    base: *mut u8,
    /// The program's view of it, always at the same address.
    mine: *mut u8,
    len: usize,
    used: usize,
    layout: Layout,
}

impl Arena {
    /// Room for `len` bytes, all zero. Only what is written takes memory.
    pub fn new(len: usize) -> io::Result<Arena> {
        let page = unsafe { sysconf(PAGE_SIZE) } as usize;
        if cfg!(target_os = "linux") && page != PAGE {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Braid needs pages of 4 KiB"));
        }
        let len = up_to(len.max(1), page).ok_or(io::ErrorKind::InvalidInput)?;
        let file = memory_file()?;
        file.set_len(len as u64)?;
        let base = map(&file, ptr::null_mut(), len, SHARED)?;
        let mine = map(&file, ptr::null_mut(), len, PRIVATE).map_err(|error| {
            unsafe { munmap(base.cast(), len) };
            error
        })?;
        Ok(Arena { file, base, mine, len, used: 0, layout: Layout::default() })
    }

    /// Lays out room for an array, and returns where it starts. None when it does not fit or its
    /// elements can't have this rule.
    pub fn allocate(&mut self, len: usize, grain: u32, rule: Rule) -> Option<usize> {
        let at = self.used;
        let end = up_to(at.checked_add(len)?, PAGE)?;
        let region = Region { at: at as u64, len: len as u64, grain, rule };
        if end > self.len || !self.layout.add(region) {
            return None;
        }
        self.used = end;
        Some(at)
    }

    pub fn memory(&mut self) -> &mut [u8] {
        unsafe { slice::from_raw_parts_mut(self.mine, self.len) }
    }

    /// The most bytes that a copy's report can take.
    pub fn most(&self) -> u64 {
        Patch::most(self.used)
    }

    /// The pages the program wrote since the base was set, in order. A page may be listed though
    /// it was not written. One that was written is never missing.
    pub fn written(&self) -> io::Result<Vec<usize>> {
        let pages = self.used / PAGE;
        if !cfg!(target_os = "linux") {
            return Ok((0..pages).collect());
        }
        let mut map = File::open("/proc/self/pagemap")?;
        map.seek(SeekFrom::Start((self.mine as usize / PAGE * 8) as u64))?;
        let mut entries = vec![0; pages * 8];
        map.read_exact(&mut entries)?;
        let written = |entry: &[u8]| is_written(u64::from_ne_bytes(entry.try_into().unwrap()));
        Ok(entries.chunks_exact(8).enumerate().filter(|(_, e)| written(e)).map(|(page, _)| page).collect())
    }

    /// What this copy changed since the base was set.
    pub fn patch(&self, copy: u32) -> io::Result<Patch> {
        let written = self.written()?;
        let (base, mine) = unsafe {
            (slice::from_raw_parts(self.base, self.used), slice::from_raw_parts(self.mine, self.used))
        };
        Ok(Patch::new(copy, &self.layout, base, mine, &written))
    }

    /// Makes the memory as it is now the base. This comes right before a fork.
    pub fn settle(&mut self) -> io::Result<()> {
        for page in self.written()? {
            let at = page * PAGE;
            unsafe {
                let (mine, base) = (self.mine.add(at), self.base.add(at));
                // Pages that are the same stay untouched, so they take no memory.
                if slice::from_raw_parts(mine, PAGE) != slice::from_raw_parts(base, PAGE) {
                    ptr::copy_nonoverlapping(mine, base, PAGE);
                }
            }
        }
        self.undo()
    }

    /// Takes in every patch, this copy's own among them, or leaves the memory as it is.
    pub fn take_in(&mut self, patches: Vec<Patch>) -> io::Result<Result<(), Refused>> {
        let base = unsafe { slice::from_raw_parts_mut(self.base, self.used) };
        if let Err(refused) = merge(base, &self.layout, patches) {
            return Ok(Err(refused));
        }
        self.undo().map(Ok)
    }

    /// Gives up what the program wrote since the base was set.
    pub fn undo(&mut self) -> io::Result<()> {
        // In place of the old view, at its address. The kernel does it in one step.
        map(&self.file, self.mine, self.len, PRIVATE | FIXED).map(drop)
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        unsafe {
            munmap(self.base.cast(), self.len);
            munmap(self.mine.cast(), self.len);
        }
    }
}

/// Whether a pagemap entry is of a page the program has for itself: it is in memory or swapped
/// out, and is neither the file's nor shared.
pub fn is_written(entry: u64) -> bool {
    const PRESENT_OR_SWAPPED: u64 = 1 << 63 | 1 << 62;
    const FILE_OR_SHARED: u64 = 1 << 61;
    entry & PRESENT_OR_SWAPPED != 0 && entry & FILE_OR_SHARED == 0
}

/// The next multiple of `size`, a power of two.
fn up_to(len: usize, size: usize) -> Option<usize> {
    Some(len.checked_add(size - 1)? & !(size - 1))
}

fn map(file: &File, at: *mut u8, len: usize, flags: c_int) -> io::Result<*mut u8> {
    let at = unsafe { mmap(at.cast(), len, READ_WRITE, flags, file.as_raw_fd(), 0) };
    match at as isize {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(at.cast()),
    }
}

#[cfg(target_os = "linux")]
fn memory_file() -> io::Result<File> {
    use std::os::fd::FromRawFd;
    extern "C" {
        fn memfd_create(name: *const std::ffi::c_char, flags: std::ffi::c_uint) -> c_int;
    }
    const CLOEXEC: std::ffi::c_uint = 1;
    match unsafe { memfd_create(b"braid\0".as_ptr().cast(), CLOEXEC) } {
        -1 => Err(io::Error::last_os_error()),
        file => Ok(unsafe { File::from_raw_fd(file) }),
    }
}

/// Elsewhere, where Braid is only developed, a file without a name does.
#[cfg(not(target_os = "linux"))]
fn memory_file() -> io::Result<File> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!("braid-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let path = std::env::temp_dir().join(name);
    let file = File::options().read(true).write(true).create_new(true).open(&path)?;
    std::fs::remove_file(path)?;
    Ok(file)
}
