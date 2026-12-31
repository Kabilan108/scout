//! Renames and new entries are made at once, without a place in the queue, so they are refused where a task is at work.
//! Qt source: TaskManager::busyWith in fileops.cpp, busyRename in mainwindow.cpp.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::queue::{Claims, Folders, QUEUE, Turn};
use super::{Job, next_id, staging};

/// How long a check holds up the window.
pub(super) const LOOK_UP: Duration = Duration::from_millis(200);

/// Why a rename or a new entry has to wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busy {
    /// A task that hasn't ended takes or makes it.
    InUse,
    /// A task hasn't looked up yet where its paths lead, which could be there.
    Starting,
}

impl Busy {
    pub fn reason(self) -> &'static str {
        match self {
            Busy::InUse => "a task is using it",
            Busy::Starting => "a task is still starting",
        }
    }
}

/// "can't rename notes.md while a task is using it; try again when it finishes"
pub fn busy_message(what: &str, busy: Busy) -> String {
    format!("can't {what} while {}; try again when it finishes", busy.reason())
}

/// Whether an unfinished task of any window takes or makes `path`, something inside it, or a folder it is in.
/// Waits up to [`LOOK_UP`] for tasks that are about to look up their paths.
pub fn busy_with(path: &Path) -> Option<Busy> {
    are_busy(&[path])
}

/// The same for all the renames together: which of them has to wait, and why.
pub fn busy_rename(renames: &[(PathBuf, PathBuf)]) -> Option<(&Path, Busy)> {
    first_busy(renames, are_busy, is_in_use)
}

pub(super) fn first_busy<'a>(
    renames: &'a [(PathBuf, PathBuf)],
    mut are_busy: impl FnMut(&[&Path]) -> Option<Busy>,
    is_in_use: impl Fn(&[&Path]) -> bool,
) -> Option<(&'a Path, Busy)> {
    let (first, _) = renames.first()?;
    let paths: Vec<&Path> = renames.iter().flat_map(|(from, to)| [from.as_path(), to]).collect();
    loop {
        match are_busy(&paths)? {
            Busy::Starting => return Some((first, Busy::Starting)),
            Busy::InUse => {
                if let Some((from, _)) = renames.iter().find(|(from, to)| is_in_use(&[from, to])) {
                    return Some((from, Busy::InUse));
                }
                // That task has just ended, so ask again.
            }
        }
    }
}

fn are_busy(paths: &[&Path]) -> Option<Busy> {
    // Only these paths, which the caller is about to change anyway, and none of a task.
    let claims = || Claims::of_entries(paths, &mut Folders::look_up());
    QUEUE.busy_with(claims, LOOK_UP).or_else(|| is_unfinished(paths).then_some(Busy::InUse))
}

fn is_in_use(paths: &[&Path]) -> bool {
    QUEUE.in_use(&Claims::of_entries(paths, &mut Folders::look_up())) || is_unfinished(paths)
}

/// Whether one of them is a copy that is still being made, or whose original isn't gone yet, or in one. The task claims
/// only the name it asked for, which is neither the hidden one nor "name (2)", and it may belong to another scout.
fn is_unfinished(paths: &[&Path]) -> bool {
    let mut folders = Folders::look_up();
    paths.iter().any(|path| {
        let entry = folders.resolved_entry(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
        (staging::looks_unfinished(&entry) || staging::is_making_any()) && staging::holds(&entry)
    })
}

/// A running task that never does anything. Tests look at what keeps away from it.
pub struct IdleTask(#[allow(dead_code)] Turn<'static>);

impl IdleTask {
    /// Blocks while other tasks use the same files.
    pub fn start(job: &Job) -> Self {
        let turn = QUEUE.enter(next_id(), QUEUE.ended(), Claims::named(job));
        turn.wait(|| Claims::of(job));
        Self(turn)
    }

    /// One that never gets to look up its paths, as on a dead network mount.
    pub fn stuck(job: &Job) -> Self {
        Self(QUEUE.enter(next_id(), QUEUE.ended(), Claims::named(job)))
    }
}
