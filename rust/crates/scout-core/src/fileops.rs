//! Copy, move, trash, delete and restore. Owner: C1. Qt source: fileops.cpp.
//! This is where user data can be lost: see "Invariants" in CLAUDE.md.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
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
    /// `trash` is [`home_trash`] in the app and a temporary folder in every test.
    Trash {
        sources: Vec<PathBuf>,
        trash: PathBuf,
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

/// Unique within the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskId(pub u64);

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
    pub fn id(&self) -> TaskId {
        todo!("C1")
    }
    pub fn job(&self) -> &Job {
        &self.inner
    }
    pub fn kind(&self) -> TaskKind {
        todo!("C1")
    }
    /// "Copying 3 items to folder"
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
    /// Blocks until it ends, or returns `None` after `limit`. Quitting must not hang on a dead network mount.
    pub fn wait(&self, _limit: std::time::Duration) -> Option<Progress> {
        todo!("C1")
    }
}

/// First free "name", "name (2)", ... in `folder`.
pub fn unique_destination(folder: &Path, name: &OsStr) -> Option<PathBuf> {
    let free = |path: &Path| path.symlink_metadata().is_err();
    let plain = folder.join(name);
    if free(&plain) {
        return Some(plain);
    }
    let (stem, extension) = split_extension(name.as_bytes());
    (2..10_000)
        .map(|i| folder.join(OsString::from_vec([stem, format!(" ({i})").as_bytes(), extension].concat())))
        .find(|p| free(p))
}

/// The extension starts at the last dot, or covers both parts of names like "a.tar.gz".
fn split_extension(name: &[u8]) -> (&[u8], &[u8]) {
    for double in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if name.len() > double.len() && name[name.len() - double.len()..].eq_ignore_ascii_case(double.as_bytes()) {
            return name.split_at(name.len() - double.len());
        }
    }
    match name.iter().rposition(|&b| b == b'.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, b""),
    }
}
/// Fails with `AlreadyExists` instead of replacing.
pub fn rename_no_replace(_from: &Path, _to: &Path) -> io::Result<()> {
    todo!("C1")
}
/// `target` is `source` or below it, with symlinks in `target` resolved: copying `source` there would copy it into itself.
pub fn is_same_or_inside(_target: &Path, _source: &Path) -> bool {
    todo!("C1")
}
/// Where a file in a trash (`<trash>/files/<name>`) came from.
pub fn trash_original_path(_trashed: &Path) -> Option<PathBuf> {
    todo!("C1")
}
/// $XDG_DATA_HOME/Trash
pub fn home_trash() -> PathBuf {
    let set = |name| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let data = set("XDG_DATA_HOME").unwrap_or_else(|| set("HOME").unwrap_or_else(|| "/".into()).join(".local/share"));
    data.join("Trash")
}

/// Renames every pair, staging so that swaps and cycles work. Never replaces a path that isn't
/// itself being renamed away. Returns the applied pairs and the problems.
pub fn rename_all(_renames: &[(PathBuf, PathBuf)]) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    todo!("C1")
}
/// Creates a file or a folder, and its missing parents. Fails with `AlreadyExists` for anything already
/// there, a dangling symlink included.
pub fn create(_path: &Path, _folder: bool) -> io::Result<()> {
    todo!("C1")
}
