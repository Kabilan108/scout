//! Hidden copies in progress. Another job that met one would take it for something finished: it could
//! delete it or carry half of it away, and the job making it would then remove the source.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rustix::fs::{CWD, FlockOperation, flock};
use rustix::io::{Errno, Result};

use super::sys::{self, Stat};

pub(super) const STILL_COPYING: &str = "is still being copied";
/// What [`sys::hidden_name`] is told for these copies.
pub(super) const PARTIAL: &str = "partial";

/// Device and inode of every copy that this process is making, until its source has been dealt with.
static LIVE: Mutex<BTreeSet<(u64, u64)>> = Mutex::new(BTreeSet::new());

fn live() -> MutexGuard<'static, BTreeSet<(u64, u64)>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn id(stat: &Stat) -> (u64, u64) {
    (stat.stamp.dev, stat.stamp.ino)
}

/// Marks a copy as live while it exists.
pub(super) struct Staging {
    id: (u64, u64),
    open: OwnedFd,
}

impl Staging {
    /// `made` has just been made under its hidden name. The lock tells other scout processes, and goes
    /// away by itself if this one is killed.
    pub fn new(made: &OwnedFd) -> Result<Self> {
        let open = rustix::io::fcntl_dupfd_cloexec(made, 0)?;
        // Not every network file system can lock a folder, but this process still knows it then.
        if flock(&open, FlockOperation::NonBlockingLockExclusive) == Err(Errno::WOULDBLOCK) {
            // Another process is already deleting it.
            return Err(Errno::BUSY);
        }
        let id = id(&Stat::of(&open)?);
        live().insert(id);
        Ok(Self { id, open })
    }

    pub fn file(&self) -> BorrowedFd<'_> {
        self.open.as_fd()
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        live().remove(&self.id);
    }
}

/// Known from this process, by whatever name.
pub(super) fn is_live(stat: &Stat) -> bool {
    live().contains(&id(stat))
}

/// Another process is making it.
pub(super) fn is_locked(folder: &OwnedFd, name: &OsStr) -> bool {
    looks_staged(name) && flock(folder, FlockOperation::NonBlockingLockShared) == Err(Errno::WOULDBLOCK)
}

fn looks_staged(name: &OsStr) -> bool {
    let ending = format!(".scout-{PARTIAL}-");
    name.as_bytes().windows(ending.len()).any(|part| part == ending.as_bytes())
}

/// Whether the path, which has to be a resolved one, is a live copy or somewhere inside one.
pub(super) fn holds(path: &Path) -> bool {
    let known = !live().is_empty();
    path.ancestors().any(|path| {
        let staged = path.file_name().filter(|name| looks_staged(name));
        (known && Stat::at(CWD, path).is_ok_and(|stat| is_live(&stat)))
            || staged.is_some_and(|name| sys::open_folder(CWD, path).is_ok_and(|folder| is_locked(&folder, name)))
    })
}
