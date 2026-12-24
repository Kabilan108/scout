//! What `uu` takes back. Owner: C1. Qt source: UndoStep, pushUndo, undo and onTaskFinished in mainwindow.cpp.

use std::path::{Path, PathBuf};

use crate::fileops::{Job, Progress, TaskId};

/// Device, inode and birth time. Inode numbers alone get reused right away.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileStamp {
    pub dev: u64,
    pub ino: u64,
    pub born_ns: i64,
}

impl FileStamp {
    /// Doesn't follow symlinks. `None` when nothing is there.
    pub fn of(_path: &Path) -> Option<Self> {
        todo!("C1")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoKind {
    Moves,
    Renames,
    Restored,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoItem {
    pub original: PathBuf,
    pub current: PathBuf,
    /// Of `current` when recorded. Undo leaves the item alone if it no longer matches; `None` never matches.
    pub stamp: Option<FileStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoStep {
    pub kind: UndoKind,
    pub description: String,
    pub items: Vec<UndoItem>,
}

/// What the app must do to take a step back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoAction {
    /// Start this task. An undone copy goes to the trash.
    Run(Job),
    /// Apply with `rename_all`.
    Rename(Vec<(PathBuf, PathBuf)>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    Gone,
    Replaced,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undone {
    pub description: String,
    pub action: Option<UndoAction>,
    /// Items left alone.
    pub skipped: Vec<(PathBuf, SkipReason)>,
}

#[derive(Debug, Default)]
pub struct UndoStack {
    #[expect(dead_code, reason = "C1 implements the stack")]
    steps: Vec<UndoStep>,
}

impl UndoStack {
    /// Undone copies go to this trash instead of the user's. Tests use it.
    pub fn with_trash(_trash: PathBuf) -> Self {
        todo!("C1")
    }
    /// Records a finished task, if it can be undone and wasn't started by an undo.
    pub fn record_task(&mut self, _id: TaskId, _job: &Job, _progress: &Progress) {
        todo!("C1")
    }
    pub fn record_renames(&mut self, _applied: &[(PathBuf, PathBuf)]) {
        todo!("C1")
    }
    /// The app calls this with the task it started for [`UndoAction::Run`], so that undoing isn't itself undone.
    pub fn mark_undo_task(&mut self, _id: TaskId) {
        todo!("C1")
    }
    pub fn len(&self) -> usize {
        todo!("C1")
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn undo(&mut self) -> Option<Undone> {
        todo!("C1")
    }
}
