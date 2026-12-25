//! Moves to another file system: copy, write the copy to the disk, and only then remove the source.
//!
//! Waiting for the disk takes about as long for many files as for one, so moves wait for it together.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rustix::io::Result;

use super::copy::{Staged, measure, stage};
use super::remove::{Which, remove};
use super::rename::remove_empty;
use super::run::Run;
use super::sys::Place;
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

/// Copied, but not in place yet.
#[derive(Default)]
pub(super) struct Waiting {
    moves: Vec<(Move, Staged)>,
    since: Option<Instant>,
}

impl Waiting {
    /// Whether anything waiting could make a difference to a move from `source` to `target`.
    fn touches(&self, next: &Move) -> bool {
        let target = |m: &Move| m.into.join(m.exact.as_ref().unwrap_or(&m.from.name));
        let next = [next.source.clone(), target(next)];
        self.moves.iter().any(|(m, _)| {
            let waiting = [m.source.clone(), target(m)];
            waiting.iter().any(|a| next.iter().any(|b| a.starts_with(b) || b.starts_with(a)))
        })
    }

    fn is_full(&self) -> bool {
        self.moves.len() >= AT_ONCE || self.since.is_some_and(|since| since.elapsed() >= LONGEST_WAIT)
    }
}

impl Run<'_> {
    pub fn move_across(&self, next: Move) {
        if self.waiting.borrow().touches(&next) {
            self.finish_moves();
        }
        let bytes = measure(self, &next.from);
        self.update(|p| p.total_bytes += bytes);
        let name = next.exact.as_ref().unwrap_or(&next.from.name);
        let Some(staged) = stage(self, &next.from, &next.into, name) else { return remove_empty(&next.parents) };
        let mut waiting = self.waiting.borrow_mut();
        waiting.since.get_or_insert_with(Instant::now);
        waiting.moves.push((next, staged));
        let full = waiting.is_full();
        drop(waiting);
        if full {
            self.finish_moves();
        }
    }

    /// Puts what is waiting in place and removes the sources. After cancelling, or when the disk reports an error,
    /// takes the copies back instead.
    pub fn finish_moves(&self) {
        let moves = self.waiting.take().moves;
        if moves.is_empty() {
            return;
        }
        let written = if self.cancelled() { Ok(()) } else { self.sync_all(moves.iter().map(|(_, staged)| staged)) };
        if let Err(error) = written {
            let problem = format!("not moved, because the copy could not be written to the disk: {}", os_message(&error.into()));
            moves.iter().for_each(|(m, _)| self.error(&m.source, &problem));
        }
        if written.is_err() || self.cancelled() {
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
                None => unused.push(m.parents),
            }
        }
        unused.iter().rev().for_each(|parents| remove_empty(parents));
        // The new names have to be on the disk as well, or a power cut would leave the files under the hidden ones.
        // From here on, cancelling would only leave some files in both places.
        let written = self.sync_all(placed.iter().map(|(_, staged, _)| staged));
        for (m, staged, to) in placed {
            if let Err(error) = written {
                let problem = format!(
                    "copied, but the original was kept, because the copy could not be written to the disk: {}",
                    os_message(&error.into())
                );
                self.error(&m.source, &problem);
                self.update(|p| p.created.push(to));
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
        }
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
