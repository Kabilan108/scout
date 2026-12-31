//! Renames and new entries are made at once, without a place in the queue, so they are refused where a task is at work.
//! Qt source: TaskManager::busyWith in fileops.cpp, busyRename in mainwindow.cpp.

use std::path::{Path, PathBuf};

use super::queue::{Claims, Folders, QUEUE, Turn};
use super::{Job, next_id, staging};

/// "can't rename notes.md while a task is using it; try again when it finishes"
pub fn busy_message(what: &str) -> String {
    format!("can't {what} while a task is using it; try again when it finishes")
}

/// Whether an unfinished task of any window takes or makes `path`, something inside it, or a folder it is in.
pub fn is_busy(path: &Path) -> bool {
    are_busy(&[path], &mut Folders::look_up())
}

/// The first of the renames that a task is in the way of.
pub fn busy_rename(renames: &[(PathBuf, PathBuf)]) -> Option<&(PathBuf, PathBuf)> {
    let mut folders = Folders::look_up();
    renames.iter().find(|(from, to)| are_busy(&[from, to], &mut folders))
}

/// Looks up only these paths, which the caller is about to change anyway, and none of a task.
fn are_busy(paths: &[&Path], folders: &mut Folders) -> bool {
    // The task that makes a hidden copy claims only the final name, and may belong to another scout.
    let unfinished = |path: &&Path| {
        let entry = folders.resolved_entry(path);
        staging::looks_unfinished(&entry) && staging::holds(&entry)
    };
    paths.iter().any(unfinished) || (!QUEUE.is_empty() && QUEUE.is_busy(&Claims::of_entries(paths, folders)))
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
}
