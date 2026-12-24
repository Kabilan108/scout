//! Copy, move, trash, delete and restore. Owner: C1. Qt source: fileops.cpp.
//! This is where user data can be lost: see "Invariants" in CLAUDE.md.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskKind {
    Copy,
    Move,
    Link,
    Trash,
    Delete,
    /// Moves each source to an exact path; undo uses it.
    Restore,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    Copy {
        sources: Vec<PathBuf>,
        into: PathBuf,
    },
    Move {
        sources: Vec<PathBuf>,
        into: PathBuf,
    },
    Link {
        sources: Vec<PathBuf>,
        into: PathBuf,
    },
    Trash {
        sources: Vec<PathBuf>,
    },
    Delete {
        sources: Vec<PathBuf>,
    },
    /// `(from, exactly here)`
    Restore {
        moves: Vec<(PathBuf, PathBuf)>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskState {
    #[default]
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub state: TaskState,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_items: usize,
    pub done_items: usize,
    pub current: String,
    pub errors: Vec<String>,
    /// Where copied, moved, linked and restored items ended up.
    pub created: Vec<PathBuf>,
    /// `(from, to)` for moves, trashing and restores.
    pub moved: Vec<(PathBuf, PathBuf)>,
}

/// A running or finished job. Clones watch the same one.
#[derive(Clone)]
pub struct Task {
    inner: Arc<Job>,
}

impl Task {
    /// Starts `job` on its own thread. `changed` is called from it, at most every 100 ms while
    /// running and once more after the last change.
    pub fn start(_job: Job, _changed: impl Fn() + Send + Sync + 'static) -> Self {
        todo!("C1")
    }
    pub fn job(&self) -> &Job {
        &self.inner
    }
    pub fn kind(&self) -> TaskKind {
        todo!("C1")
    }
    /// "Copy 3 items to folder", as the Qt build words it.
    pub fn title(&self) -> String {
        todo!("C1")
    }
    pub fn verb(&self) -> &'static str {
        todo!("C1")
    }
    pub fn progress(&self) -> Progress {
        todo!("C1")
    }
    pub fn fraction(&self) -> f64 {
        todo!("C1")
    }
    pub fn cancel(&self) {
        todo!("C1")
    }
    /// Blocks until it ends.
    pub fn wait(&self) -> Progress {
        todo!("C1")
    }
}

/// First free "name", "name (2)", ... in `folder`.
pub fn unique_destination(_folder: &Path, _name: &std::ffi::OsStr) -> Option<PathBuf> {
    todo!("C1")
}
/// Fails with `AlreadyExists` instead of replacing.
pub fn rename_no_replace(_from: &Path, _to: &Path) -> io::Result<()> {
    todo!("C1")
}
/// `folder` is `other` or below it, with symlinks in `folder` resolved.
pub fn is_same_or_inside(_folder: &Path, _other: &Path) -> bool {
    todo!("C1")
}
/// Where a file in a trash (`<trash>/files/<name>`) came from.
pub fn trash_original_path(_trashed: &Path) -> Option<PathBuf> {
    todo!("C1")
}
/// $XDG_DATA_HOME/Trash
pub fn home_trash() -> PathBuf {
    todo!("C1")
}

/// Renames every pair, staging so that swaps and cycles work. Never replaces a path that isn't
/// itself being renamed away. Returns the applied pairs and the problems.
pub fn rename_all(_renames: &[(PathBuf, PathBuf)]) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    todo!("C1")
}
/// Creates a file, or a folder for a trailing slash, with missing parents. Never replaces.
pub fn create(_path: &Path, _folder: bool) -> io::Result<()> {
    todo!("C1")
}
