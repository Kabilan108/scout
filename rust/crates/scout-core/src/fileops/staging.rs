//! Hidden copies in progress. Another job that met one would take it for something finished: it could
//! delete it or carry half of it away, and the job making it would then remove the source.

use std::ffi::OsStr;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rustix::fs::{CWD, FlockOperation, Mode, OFlags, flock, openat};
use rustix::io::{Errno, Result};

use super::sys::Stat;

pub(super) const STILL_COPYING: &str = "is still being copied";
/// What [`super::sys::hidden_name`] is told for these copies.
pub(super) const PARTIAL: &str = "partial";

/// Device and inode of every copy that this process is making, until its source has been dealt with.
static LIVE: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

fn live() -> MutexGuard<'static, Vec<(u64, u64)>> {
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
        live().push(id);
        Ok(Self { id, open })
    }

    pub fn file(&self) -> BorrowedFd<'_> {
        self.open.as_fd()
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let mut live = live();
        if let Some(place) = live.iter().position(|id| *id == self.id) {
            live.swap_remove(place);
        }
    }
}

/// Whether this is a copy that is still being made: by this process, which knows it by any name, or by another one,
/// which holds the lock on its hidden name.
pub(super) fn is_live(parent: impl AsFd, name: &OsStr, stat: &Stat) -> bool {
    live().contains(&id(stat)) || (looks_staged(name) && is_locked(parent, name))
}

fn is_locked(parent: impl AsFd, name: &OsStr) -> bool {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let opened = openat(parent, name, flags, Mode::empty());
    opened.is_ok_and(|copy| flock(copy, FlockOperation::NonBlockingLockShared) == Err(Errno::WOULDBLOCK))
}

fn looks_staged(name: &OsStr) -> bool {
    let ending = format!(".scout-{PARTIAL}-");
    Path::new(name).file_name().is_some_and(|name| name.as_bytes().windows(ending.len()).any(|part| part == ending.as_bytes()))
}

/// Whether the path, which has to be a resolved one, is a live copy or somewhere inside one.
pub(super) fn holds(path: &Path) -> bool {
    path.ancestors().any(|path| Stat::at(CWD, path).is_ok_and(|stat| is_live(CWD, path.as_os_str(), &stat)))
}
