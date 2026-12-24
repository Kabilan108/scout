//! What `uu` takes back. Owner: C1. Qt source: UndoStep, pushUndo, undo and onTaskFinished in mainwindow.cpp.

use std::path::PathBuf;

use crate::entry::FileStamp;
use crate::fileops::{Job, Progress};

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
    /// Of `current` when recorded. Undo leaves the item alone if it no longer matches.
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undone {
    pub description: String,
    pub action: Option<UndoAction>,
    /// Items left alone, because something else is there now.
    pub skipped: Vec<PathBuf>,
}

#[derive(Debug, Default)]
pub struct UndoStack {
    #[expect(dead_code, reason = "C1 implements the stack")]
    steps: Vec<UndoStep>,
}

impl UndoStack {
    /// Records a finished task, if it can be undone.
    pub fn record_task(&mut self, _job: &Job, _progress: &Progress) {
        todo!("C1")
    }
    pub fn record_renames(&mut self, _applied: &[(PathBuf, PathBuf)]) {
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
