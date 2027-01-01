//! Deletes trees, and the source of a move that had to copy.

use std::ffi::OsStr;
use std::os::fd::BorrowedFd;
use std::path::Path;

use rustix::fs::{AtFlags, unlinkat};
use rustix::io::Errno;

use super::copy::Copied;
use super::run::{Run, Step};
use super::staging::{self, STILL_COPYING};
use super::sys::{self, Place, Stat};
use super::walk::{Outcome, Visit, Visitor, walk};

#[derive(Clone, Copy)]
pub(super) enum Which<'a> {
    /// What the user asked to delete. The only kind that can be cancelled.
    Everything,
    /// Only what was copied and hasn't changed since, so that anything added or edited meanwhile survives.
    Copied(&'a Copied),
    /// An unfinished copy, which looked like this when scout made it. Its folders may already have
    /// restrictive modes. Anything that has taken its name since stays.
    Staged(&'a Stat),
}

/// False if anything is left. The errors have been reported.
pub(super) fn remove(run: &Run<'_>, top: &Place, which: Which<'_>) -> bool {
    let above = match Stat::of(&top.folder) {
        Ok(above) => above,
        Err(error) => {
            run.os_error(&top.path, error);
            return false;
        }
    };
    walk(top, &mut Remover { run, which, above, levels: Vec::new() })
}

struct Remover<'a> {
    run: &'a Run<'a>,
    which: Which<'a>,
    /// The folder that the top of the tree is in. What is mounted below it isn't part of the tree.
    above: Stat,
    /// The ids in `Copied` of the folders the walk is in.
    levels: Vec<usize>,
}

impl Remover<'_> {
    /// Why an entry has to stay, whatever the user asked for.
    fn protected(&self, parent: BorrowedFd<'_>, name: &OsStr, stat: &Stat) -> Option<&'static str> {
        if stat.is_mounted_below(&self.above) {
            Some("is a mount point")
        } else if !matches!(self.which, Which::Staged(_)) && staging::is_live(parent, name, stat) {
            Some(STILL_COPYING)
        } else {
            None
        }
    }

    /// Its id in `Copied`, or 0 if anything may go. `None`, with a message, if it isn't what was copied any more.
    fn id_if_unchanged(&self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path, stat: &Stat) -> Option<usize> {
        let Which::Copied(copied) = self.which else { return Some(0) };
        let above = self.levels.last().copied().unwrap_or(0);
        let id = copied.unchanged(self.run, parent, above, name, stat);
        if id.is_none() {
            self.run.error(path, "changed during the move, so it was left in place");
        }
        id
    }

    fn failed(&self, path: &Path, error: Errno) -> Outcome {
        self.run.os_error(path, error);
        Outcome::Failed
    }

    fn unlink(&self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path, flags: AtFlags) -> Outcome {
        match unlinkat(parent, name, flags) {
            Ok(()) => Outcome::Ok,
            Err(error) => self.failed(path, error),
        }
    }
}

impl Visitor for Remover<'_> {
    fn visit(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Visit {
        if matches!(self.which, Which::Everything) && self.run.cancelled() {
            return Visit::Done(Outcome::Stop);
        }
        self.run.step(Step::Remove, path);
        let staged = match self.which {
            Which::Staged(ours) if self.levels.is_empty() => Some(ours),
            _ => None,
        };
        let stat = match Stat::at(parent, name) {
            Ok(stat) if staged.is_some_and(|ours| !stat.is_still(ours)) => return Visit::Done(Outcome::Ok),
            Err(Errno::NOENT) if staged.is_some() => return Visit::Done(Outcome::Ok),
            Ok(stat) => stat,
            Err(error) => return Visit::Done(self.failed(path, error)),
        };
        if let Some(reason) = self.protected(parent, name, &stat) {
            self.run.error(path, reason);
            return Visit::Done(Outcome::Failed);
        }
        let Some(id) = self.id_if_unchanged(parent, name, path, &stat) else { return Visit::Done(Outcome::Failed) };
        if !stat.is_folder() {
            return Visit::Done(self.unlink(parent, name, path, AtFlags::empty()));
        }
        self.run.step(Step::Open, path);
        let opened = match self.which {
            Which::Staged(_) => sys::open_own_folder(parent, name, &stat),
            Which::Everything | Which::Copied(_) => sys::open_folder(parent, name),
        };
        match opened.and_then(|folder| Ok((Stat::of(&folder)?, folder))) {
            Ok((opened, folder)) if opened.same_file(&stat) => {
                self.levels.push(id);
                Visit::Enter(folder, opened)
            }
            Ok(_) | Err(Errno::STALE) => {
                self.run.error(path, "changed while deleting");
                Visit::Done(Outcome::Failed)
            }
            Err(error) => Visit::Done(self.failed(path, error)),
        }
    }

    fn leave(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path, ok: bool) -> Outcome {
        self.levels.pop();
        if !ok {
            return Outcome::Failed;
        }
        // Emptying it took time, in which its mode or attributes can have changed. If it is gone, unlinking says so.
        if let Ok(stat) = Stat::at(parent, name)
            && self.id_if_unchanged(parent, name, path, &stat).is_none()
        {
            return Outcome::Failed;
        }
        self.unlink(parent, name, path, AtFlags::REMOVEDIR)
    }

    fn error(&mut self, path: &Path, error: Errno) {
        self.run.os_error(path, error);
    }
}
