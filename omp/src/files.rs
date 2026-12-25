//! How far the program is in each of its files.
//!
//! A region that is undone reads and writes all of it again, so its files have to be back where they were. And what
//! a copy does to a file would be lost, or done twice, so nothing may have changed there at the end.

use crate::sys;
use std::ffi::c_int;
use std::fs;
use std::os::unix::fs::MetadataExt;

#[derive(PartialEq)]
struct Open {
    file: c_int,
    at: i64,
    len: u64,
    changed: (i64, i64),
}

#[derive(PartialEq)]
pub struct Files(Vec<Open>);

impl Files {
    /// All that are open and have a place to go back to. Without `errors`, where Braid itself writes.
    pub fn now(errors: c_int) -> Files {
        let stat = |file: c_int| fs::metadata(format!("/proc/self/fd/{file}")).ok();
        let which = |it: &fs::Metadata| (it.dev(), it.ino());
        let ours = stat(errors).map(|it| which(&it));
        let names = fs::read_dir("/proc/self/fd").into_iter().flatten().flatten();
        let mut all: Vec<Open> = names
            .filter_map(|name| {
                let file = name.file_name().to_str()?.parse().ok()?;
                let is_ours = fs::read_link(name.path()).ok()?.to_str()?.starts_with("/memfd:braid");
                let it = stat(file).filter(|it| it.is_file() && !is_ours && Some(which(it)) != ours)?;
                let at = unsafe { sys::lseek(file, 0, sys::FROM_HERE) };
                Some(Open { file, at, len: it.len(), changed: (it.mtime(), it.mtime_nsec()) })
            })
            .collect();
        all.sort_unstable_by_key(|it| it.file);
        Files(all)
    }

    pub fn go_back(&self) {
        for it in &self.0 {
            unsafe { sys::lseek(it.file, it.at, sys::FROM_START) };
        }
    }
}
