//! Walks a tree through open folders, never following a symlink. It uses no recursion and few
//! descriptors, so a very deep tree can't exhaust either.

use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;

use rustix::io::{Errno, Result};

use super::sys::{self, Place, Stat};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Ok,
    /// The walk goes on, but every folder above has failed too.
    Failed,
    /// Ends the walk at once.
    Stop,
}

pub(super) enum Visit {
    /// Go through this folder's entries next.
    Enter(OwnedFd, Stat),
    Done(Outcome),
}

pub(super) trait Visitor {
    fn visit(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Visit;
    /// Everything in the folder has been visited. `ok` is false if any of it failed.
    fn leave(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path, ok: bool) -> Outcome;
    fn error(&mut self, path: &Path, error: Errno);
}

/// False if anything failed or the walk was stopped.
pub(super) fn walk(top: &Place, visitor: &mut impl Visitor) -> bool {
    struct Level {
        name: OsString,
        children: std::vec::IntoIter<OsString>,
        ok: bool,
    }
    let mut path = top.path.clone();
    let mut folders = OpenFolders::default();
    let mut levels: Vec<Level> = Vec::new();
    let mut next = Some(top.name.clone());
    loop {
        let outcome = if let Some(name) = next {
            match visitor.visit(folders.current().unwrap_or(top.folder.as_fd()), &name, &path) {
                Visit::Enter(folder, stat) => {
                    let (children, error) = sys::children(&folder);
                    if let Some(error) = error {
                        visitor.error(&path, error);
                    }
                    folders.push(folder, stat);
                    levels.push(Level { name, children: children.into_iter(), ok: error.is_none() });
                    None
                }
                Visit::Done(outcome) => Some(outcome),
            }
        } else if let Some(level) = levels.pop() {
            if let Err(error) = folders.pop() {
                visitor.error(&path, error);
                return false;
            }
            Some(visitor.leave(folders.current().unwrap_or(top.folder.as_fd()), &level.name, &path, level.ok))
        } else {
            return false;
        };
        if let Some(outcome) = outcome {
            if outcome == Outcome::Stop {
                return false;
            }
            let Some(level) = levels.last_mut() else { return outcome == Outcome::Ok };
            level.ok &= outcome == Outcome::Ok;
            path.pop();
        }
        next = levels.last_mut().and_then(|level| level.children.next());
        if let Some(name) = &next {
            path.push(name);
        }
    }
}

/// The folders from the top of a tree to the current one. The deepest stay open. The others are
/// found again through "..", and only accepted if they are still the same folders.
#[derive(Default)]
pub(super) struct OpenFolders {
    levels: Vec<(Option<OwnedFd>, Stat)>,
}

impl OpenFolders {
    const KEPT: usize = 32;

    pub fn push(&mut self, folder: OwnedFd, stat: Stat) {
        self.levels.push((Some(folder), stat));
        if let Some(far) = self.levels.len().checked_sub(Self::KEPT + 1) {
            self.levels[far].0 = None;
        }
    }

    /// `None` at the top.
    pub fn current(&self) -> Option<BorrowedFd<'_>> {
        self.levels.last()?.0.as_ref().map(AsFd::as_fd)
    }

    /// Goes up and returns the folder it left. After an error the parent isn't open, `current` would be
    /// wrong, and the walk has to end.
    pub fn pop(&mut self) -> Result<OwnedFd> {
        let left = self.levels.pop().and_then(|(folder, _)| folder).ok_or(Errno::BADF)?;
        if let Some((slot @ None, stat)) = self.levels.last_mut() {
            let parent = sys::open_folder(&left, c"..")?;
            if !Stat::of(&parent)?.same_file(stat) {
                return Err(Errno::STALE);
            }
            *slot = Some(parent);
        }
        Ok(left)
    }
}
