//! Moves to another file system: copy, write the copy to the disk, and only then remove the source.
//!
//! Waiting for the disk takes about as long for many files as for one, so moves wait for it together.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::io::Result;

use super::copy::{Staged, measure, stage};
use super::remove::{Which, remove};
use super::rename::remove_empty;
use super::run::{LEFT_ALONE, Run};
use super::sys::{Place, Stat};
use crate::os_message;

const LEFTOVERS: &str = "copied, but the original could not be fully removed";
const AT_ONCE: usize = 64;
/// Cancelling takes back what is still waiting, so that must not be much work.
const LONGEST_WAIT: Duration = Duration::from_secs(3);

pub(super) struct Move {
    /// As the job names it, for the records.
    pub source: PathBuf,
    pub from: Place,
    pub into: PathBuf,
    /// The only name it may get; otherwise it takes the first free variant of its own.
    pub exact: Option<OsString>,
    /// The `.trashinfo` file of a trashed item.
    pub info: Option<PathBuf>,
    /// Folders that were made for it.
    pub parents: Vec<PathBuf>,
}

impl Move {
    fn target(&self) -> PathBuf {
        self.into.join(self.exact.as_ref().unwrap_or(&self.from.name))
    }
}

/// Copied, but not in place yet.
#[derive(Default)]
pub(super) struct Waiting {
    moves: Vec<(Move, Staged)>,
    since: Option<Instant>,
}

impl Waiting {
    /// Whether the next item may be copied before these are in place. It may if it can't have anything to do with
    /// them: it comes from the same folder as they do and goes to the same one, under another name.
    pub fn goes_with(&self, source: &Path, target: &Path) -> bool {
        let Some((first, _)) = self.moves.first() else { return true };
        let same_name = |a: &Path, b: &Path| lowercase_name(a) == lowercase_name(b);
        self.moves.len() < AT_ONCE
            && self.since.is_some_and(|since| since.elapsed() < LONGEST_WAIT)
            && source.parent() == first.source.parent()
            && target.parent() == Some(&first.into)
            && !self.moves.iter().any(|(m, _)| same_name(source, &m.source) || same_name(target, &m.target()))
    }

    pub fn len(&self) -> usize {
        self.moves.len()
    }
}

/// Some file systems ignore case.
fn lowercase_name(path: &Path) -> Option<String> {
    path.file_name().map(|name| name.to_string_lossy().to_lowercase())
}

impl Run<'_> {
    /// Copies the item, and leaves the rest to [`Self::finish_moves`].
    pub fn move_across(&self, next: Move) {
        let bytes = measure(self, &next.from);
        // Measuring a large folder takes a while, and so would copying what has taken its place.
        // For any other task, a source that is gone is only that, which copying it will report.
        if self.recorded.get().is_some()
            && !Stat::at(&next.from.folder, &next.from.name).is_ok_and(|now| self.is_as_recorded(&now))
        {
            self.error(&next.source, LEFT_ALONE);
            return remove_empty(&next.parents);
        }
        self.update(|p| p.total_bytes += bytes);
        let name = next.exact.as_ref().unwrap_or(&next.from.name);
        let Some(staged) = stage(self, &next.from, &next.into, name, true) else { return remove_empty(&next.parents) };
        // Swapped between the last look at it and now. Then this is a copy of something else.
        if !staged.copied.top(&next.from).is_some_and(|copied| self.is_as_recorded(copied)) {
            self.error(&next.source, LEFT_ALONE);
            staged.discard(self);
            return remove_empty(&next.parents);
        }
        let mut waiting = self.waiting.borrow_mut();
        waiting.since.get_or_insert_with(Instant::now);
        waiting.moves.push((next, staged));
    }

    /// Puts what is waiting in place and removes the sources. After cancelling, or when the disk reports an error,
    /// takes the copies back instead.
    pub fn finish_moves(&self) {
        let moves = self.waiting.take().moves;
        if moves.is_empty() {
            return;
        }
        let written = if self.cancelled() { Ok(()) } else { self.sync_all(moves.iter().map(|(_, staged)| staged)) };
        if written.is_err() || self.cancelled() {
            if let Err(error) = written {
                let problem =
                    format!("not moved, because the copy could not be written to the disk: {}", os_message(&error.into()));
                moves.iter().for_each(|(m, _)| self.failed(m, &problem));
            }
            moves.iter().for_each(|(_, staged)| staged.discard(self));
            // Several may have been going to the same new folder.
            moves.iter().rev().for_each(|(m, _)| remove_empty(&m.parents));
            return;
        }

        let mut placed = Vec::new();
        let mut unused = Vec::new();
        for (m, staged) in moves {
            match staged.place(self, &m.from, &m.into, m.exact.as_deref()) {
                Some(to) => placed.push((m, staged, to)),
                None => {
                    self.done();
                    unused.push(m.parents);
                }
            }
        }
        unused.iter().rev().for_each(|parents| remove_empty(parents));
        // The new names have to be on the disk as well, or a power cut would leave the files under the hidden ones.
        // From here on, cancelling would only leave some files in both places.
        let written = self.sync_all(placed.iter().map(|(_, staged, _)| staged));
        for (m, staged, to) in placed {
            let kept = if let Err(error) = written {
                Some(format!("the copy could not be written to the disk: {}", os_message(&error.into())))
            } else if !staged.is_at(&to) {
                Some("the copy was moved or deleted meanwhile".into())
            // Removing the original would lose for good what the copy couldn't keep.
            } else if !staged.lost.is_empty() {
                Some("the copy lacks some of its metadata".into())
            } else if !staged.copied.top_unchanged(self, &m.from) {
                Some("it changed during the move".into())
            } else {
                None
            };
            if let Some(why) = kept {
                if staged.is_at(&to) {
                    self.update(|p| p.created.push(to));
                }
                self.failed(&m, &format!("copied, but the original was kept: {why}"));
                self.report_lost(&staged);
                continue;
            }
            let removed = remove(self, &m.from, Which::Copied(&staged.copied));
            if !removed {
                self.error(&m.source, LEFTOVERS);
            }
            // A partly restored item stays listed in the trash. A leftover info file does no harm.
            if let Some(info) = m.info.filter(|_| removed) {
                let _ = std::fs::remove_file(info);
            }
            self.moved(&m.source, to);
            self.done();
        }
    }

    fn failed(&self, m: &Move, problem: &str) {
        self.error(&m.source, problem);
        self.done();
    }

    /// Once for each file system, through the copy that was begun first. A sync only reports what has failed since
    /// its descriptor was opened, and symlinks have none.
    fn sync_all<'a>(&self, copies: impl Iterator<Item = &'a Staged>) -> Result<()> {
        let (mut copies, links): (Vec<&Staged>, Vec<&Staged>) = copies.partition(|staged| staged.has_file());
        copies.extend(links);
        let mut done = HashSet::new();
        copies.into_iter().try_for_each(|staged| if done.insert(staged.device()) { staged.sync(self) } else { Ok(()) })
    }
}
