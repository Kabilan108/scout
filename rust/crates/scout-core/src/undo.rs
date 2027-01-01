//! What `uu` takes back. Qt source: UndoStep, pushUndo, undo and onTaskFinished in mainwindow.cpp.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rustix::fs::CWD;

use crate::fileops::Busy;
use crate::fileops::{Job, Progress, Stat, TaskId, TaskKind, base_name, busy_message, busy_rename, home_trash};

const KEPT_STEPS: usize = 100;

/// Device, inode and birth time. Inode numbers alone get reused right away.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileStamp {
    pub dev: u64,
    pub ino: u64,
    /// The change time where the file system has no birth times.
    pub born_ns: i64,
}

impl FileStamp {
    /// Doesn't follow symlinks. `None` when nothing is there.
    pub fn of(path: &Path) -> Option<Self> {
        Stat::at(CWD, path).ok().map(|stat| stat.stamp)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoKind {
    /// Moved or trashed. They go back to where they were.
    Moves,
    Renames,
    /// Copied, linked or restored. They go to the trash.
    Restored,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoItem {
    /// Empty for [`UndoKind::Restored`], which has nowhere to go back to.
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
    /// Start this task with [`Task::start_undo`]. An undone copy goes to the trash.
    ///
    /// [`Task::start_undo`]: crate::fileops::Task::start_undo
    Run(Job, Vec<FileStamp>),
    /// Apply with `rename_unchanged`. The stamps tell what was looked at here.
    Rename(Vec<(PathBuf, PathBuf)>, Vec<FileStamp>),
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
    /// Why something can't be renamed back now. Then nothing was done, and the step is still there.
    pub busy: Option<Busy>,
}

impl Undone {
    /// "can't undo moved 2 items: a.txt (gone), b.txt (replaced) changed since"
    pub fn problem(&self) -> Option<String> {
        if let Some(busy) = self.busy {
            return Some(busy_message(&format!("undo {}", self.description), busy));
        }
        let skipped: Vec<String> = self
            .skipped
            .iter()
            .map(|(path, reason)| match reason {
                SkipReason::Gone => format!("{} (gone)", base_name(path)),
                SkipReason::Replaced => format!("{} (replaced)", base_name(path)),
            })
            .collect();
        (!skipped.is_empty()).then(|| format!("can't undo {}: {} changed since", self.description, skipped.join(", ")))
    }

    /// What the status bar says about the action: for a task when it starts, for renames once they worked.
    pub fn message(&self) -> Option<String> {
        self.action.as_ref().map(|action| match action {
            UndoAction::Run(Job::Trash { .. }, _) => format!("undoing {} (moving to the trash)…", self.description),
            UndoAction::Run(..) => format!("undoing {}…", self.description),
            UndoAction::Rename(..) => format!("undid {}", self.description),
        })
    }
}

#[derive(Debug, Default)]
pub struct UndoStack {
    steps: Vec<UndoStep>,
    /// Started by an undo and not finished yet.
    undoing: HashSet<TaskId>,
    trash: Option<PathBuf>,
}

impl UndoStack {
    /// Undone copies go to this trash instead of the user's. Tests use it.
    pub fn with_trash(trash: PathBuf) -> Self {
        Self { trash: Some(trash), ..Self::default() }
    }

    /// Records a finished task, if it can be undone and wasn't started by an undo.
    pub fn record_task(&mut self, id: TaskId, job: &Job, progress: &Progress) {
        if self.undoing.remove(&id) {
            return;
        }
        let (kind, pairs) = match job.kind() {
            TaskKind::Move | TaskKind::Trash => (UndoKind::Moves, progress.moved.clone()),
            TaskKind::Copy | TaskKind::Link | TaskKind::Restore => {
                (UndoKind::Restored, progress.created.iter().map(|path| (PathBuf::new(), path.clone())).collect())
            }
            TaskKind::Delete => return,
        };
        self.push(kind, format!("{} {}", job.kind().done(), job.what()), pairs);
    }

    pub fn record_renames(&mut self, applied: &[(PathBuf, PathBuf)]) {
        let description = match applied {
            [(from, _)] => format!("rename {}", base_name(from)),
            _ => format!("{} renames", applied.len()),
        };
        self.push(UndoKind::Renames, description, applied.to_vec());
    }

    fn push(&mut self, kind: UndoKind, description: String, pairs: Vec<(PathBuf, PathBuf)>) {
        if pairs.is_empty() {
            return;
        }
        let items = pairs.into_iter().map(|(original, current)| {
            let stamp = FileStamp::of(&current);
            UndoItem { original, current, stamp }
        });
        self.steps.push(UndoStep { kind, description, items: items.collect() });
        let excess = self.steps.len().saturating_sub(KEPT_STEPS);
        self.steps.drain(..excess);
    }

    /// The app calls this with the task it started for [`UndoAction::Run`], so that undoing isn't itself undone.
    pub fn mark_undo_task(&mut self, id: TaskId) {
        self.undoing.insert(id);
    }

    pub fn len(&self) -> usize {
        self.steps.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Takes the last step off the stack, unless a task is in the way. `None` when there is nothing to undo.
    pub fn undo(&mut self) -> Option<Undone> {
        let step = self.steps.pop()?;
        let mut back = Vec::new();
        let mut stamps = Vec::new();
        let mut skipped = Vec::new();
        for UndoItem { original, current, stamp } in &step.items {
            match FileStamp::of(current) {
                None => skipped.push((current.clone(), SkipReason::Gone)),
                Some(now) if Some(now) != *stamp => skipped.push((current.clone(), SkipReason::Replaced)),
                Some(now) => {
                    back.push((current.clone(), original.clone()));
                    stamps.push(now);
                }
            }
        }
        // The others wait in the queue, as tasks.
        if step.kind == UndoKind::Renames
            && let Some((_, busy)) = busy_rename(&back)
        {
            let description = step.description.clone();
            self.steps.push(step);
            return Some(Undone { description, action: None, skipped: Vec::new(), busy: Some(busy) });
        }
        let UndoStep { kind, description, .. } = step;
        let action = (!back.is_empty()).then(|| match kind {
            UndoKind::Moves => UndoAction::Run(Job::Restore { moves: back }, stamps),
            UndoKind::Renames => UndoAction::Rename(back, stamps),
            UndoKind::Restored => {
                let sources = back.into_iter().map(|(current, _)| current).collect();
                UndoAction::Run(Job::Trash { sources, trash: self.trash.clone().unwrap_or_else(home_trash) }, stamps)
            }
        });
        Some(Undone { description, action, skipped, busy: None })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;
    use crate::fileops::{Task, TaskState, rename_all, rename_unchanged};

    struct Setup {
        tree: TempDir,
        stack: UndoStack,
    }

    impl Setup {
        fn new() -> Self {
            let tree = tempfile::Builder::new().prefix("scout-test-").tempdir().unwrap();
            for name in ["notes.md", "file2.txt", "file10.txt"] {
                fs::write(tree.path().join(name), name).unwrap();
            }
            fs::create_dir(tree.path().join("beta")).unwrap();
            let stack = UndoStack::with_trash(tree.path().join("Trash"));
            Self { tree, stack }
        }
        fn path(&self, name: &str) -> PathBuf {
            self.tree.path().join(name)
        }
        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.path(name)).unwrap_or_else(|_| "(missing)".into())
        }
        fn start(job: Job) -> (Task, Progress) {
            let task = Task::start(job, || {});
            let progress = task.wait(Duration::from_secs(300)).expect("the task ends");
            (task, progress)
        }
        /// Runs a job as the user's own.
        fn run(&mut self, job: Job) -> Progress {
            let (task, progress) = Self::start(job);
            self.stack.record_task(task.id(), task.job(), &progress);
            progress
        }
        fn move_to_beta(&mut self, names: &[&str]) {
            let sources = names.iter().map(|name| self.path(name)).collect();
            assert_eq!(self.run(Job::Move { sources, into: self.path("beta") }).state, TaskState::Done);
        }
        fn copy_to_beta(&mut self, name: &str) {
            let job = Job::Copy { sources: vec![self.path(name)], into: self.path("beta") };
            assert_eq!(self.run(job).state, TaskState::Done);
        }
        fn rename(&mut self, from: &str, to: &str) {
            let (done, errors) = rename_all(&[(self.path(from), self.path(to))]);
            assert_eq!(errors, [""; 0]);
            self.stack.record_renames(&done);
        }
        /// Undoes the last step the way the app does.
        fn undo(&mut self) -> (Undone, Option<Progress>) {
            let undone = self.stack.undo().expect("there is something to undo");
            let progress = match undone.action.clone() {
                None => None,
                Some(UndoAction::Rename(renames, stamps)) => {
                    assert_eq!(rename_unchanged(&renames, &stamps).1, [""; 0]);
                    None
                }
                Some(UndoAction::Run(job, stamps)) => {
                    let task = Task::start_undo(job, stamps, || {});
                    let progress = task.wait(Duration::from_secs(300)).expect("the task ends");
                    self.stack.mark_undo_task(task.id());
                    self.stack.record_task(task.id(), task.job(), &progress);
                    Some(progress)
                }
            };
            (undone, progress)
        }
    }

    /// Within one clock tick, a new file can get the inode and the birth time of one just deleted.
    fn let_a_tick_pass() {
        std::thread::sleep(Duration::from_millis(20));
    }

    #[test]
    fn undo_trash_move_rename_and_copy() {
        let mut s = Setup::new();
        let trash = s.path("Trash");
        s.run(Job::Trash { sources: vec![s.path("notes.md")], trash: trash.clone() });
        assert_eq!((s.read("notes.md"), s.stack.len()), ("(missing)".into(), 1));
        assert_eq!(fs::read_dir(trash.join("info")).unwrap().count(), 1);
        let (undone, _) = s.undo();
        assert_eq!(undone.message().unwrap(), "undoing trashed notes.md…");
        assert_eq!((undone.problem(), s.read("notes.md")), (None, "notes.md".into()));
        assert_eq!(fs::read_dir(trash.join("info")).unwrap().count(), 0);
        // Undoing isn't itself something to undo.
        assert!(s.stack.is_empty());

        s.move_to_beta(&["file2.txt", "notes.md"]);
        assert_eq!(s.read("beta/file2.txt"), "file2.txt");
        assert_eq!(s.undo().0.message().unwrap(), "undoing moved 2 items…");
        assert_eq!((s.read("file2.txt"), s.read("beta/file2.txt")), ("file2.txt".into(), "(missing)".into()));

        s.rename("file10.txt", "ten.txt");
        assert_eq!(s.read("ten.txt"), "file10.txt");
        assert_eq!(s.undo().0.message().unwrap(), "undid rename file10.txt");
        assert_eq!((s.read("file10.txt"), s.read("ten.txt")), ("file10.txt".into(), "(missing)".into()));

        s.copy_to_beta("file10.txt");
        assert_eq!(s.undo().0.message().unwrap(), "undoing copied file10.txt (moving to the trash)…");
        assert_eq!((s.read("file10.txt"), s.read("beta/file10.txt")), ("file10.txt".into(), "(missing)".into()));
        assert_eq!(s.read("Trash/files/file10.txt"), "file10.txt");

        let job = Job::Link { sources: vec![s.path("notes.md")], into: s.path("beta") };
        s.run(job);
        s.undo();
        assert_eq!((s.read("notes.md"), s.read("beta/notes.md")), ("notes.md".into(), "(missing)".into()));
        assert_eq!(s.stack.undo(), None);
    }

    #[test]
    fn undo_does_not_replace_a_new_file() {
        let mut s = Setup::new();
        s.move_to_beta(&["file2.txt"]);
        fs::write(s.path("file2.txt"), "newer").unwrap();
        let (_, progress) = s.undo();
        assert_eq!(progress.unwrap().state, TaskState::Failed);
        assert_eq!((s.read("file2.txt"), s.read("beta/file2.txt")), ("newer".into(), "file2.txt".into()));
    }

    #[test]
    fn undo_leaves_replaced_files_alone() {
        let mut s = Setup::new();
        s.copy_to_beta("notes.md");
        let_a_tick_pass();
        fs::remove_file(s.path("beta/notes.md")).unwrap();
        fs::write(s.path("beta/notes.md"), "someone else's file").unwrap();
        let (undone, _) = s.undo();
        assert_eq!(undone.skipped, [(s.path("beta/notes.md"), SkipReason::Replaced)]);
        assert_eq!((undone.action.as_ref(), undone.message()), (None, None));
        assert_eq!(undone.problem().unwrap(), "can't undo copied notes.md: notes.md (replaced) changed since");
        assert_eq!(s.read("beta/notes.md"), "someone else's file");

        // A renamed file that was renamed again by someone else stays put.
        s.rename("file2.txt", "two.txt");
        fs::rename(s.path("two.txt"), s.path("elsewhere.txt")).unwrap();
        fs::write(s.path("two.txt"), "new").unwrap();
        assert_eq!(s.undo().0.action, None);
        assert_eq!((s.read("file2.txt"), s.read("two.txt")), ("(missing)".into(), "new".into()));

        // The rest of a step is still undone.
        s.move_to_beta(&["file10.txt", "notes.md"]);
        fs::remove_file(s.path("beta/file10.txt")).unwrap();
        let (undone, _) = s.undo();
        assert_eq!(undone.problem().unwrap(), "can't undo moved 2 items: file10.txt (gone) changed since");
        assert_eq!((s.read("file10.txt"), s.read("notes.md")), ("(missing)".into(), "notes.md".into()));
    }

    #[test]
    fn the_stamp_tells_a_file_from_its_replacement() {
        let s = Setup::new();
        let path = s.path("notes.md");
        let old = FileStamp::of(&path).unwrap();
        fs::write(&path, "edited").unwrap();
        fs::rename(&path, s.path("moved")).unwrap();
        assert_eq!(FileStamp::of(&s.path("moved")), Some(old));
        let_a_tick_pass();
        fs::remove_file(s.path("moved")).unwrap();
        // The file system is free to use the same inode number again at once.
        fs::write(&path, "new").unwrap();
        assert_ne!(FileStamp::of(&path), Some(old));
        std::os::unix::fs::symlink("nowhere", s.path("dangling")).unwrap();
        assert!(FileStamp::of(&s.path("dangling")).is_some());
        assert_eq!(FileStamp::of(&s.path("nowhere")), None);
    }

    #[test]
    fn what_is_recorded() {
        let mut s = Setup::new();
        s.run(Job::Delete { sources: vec![s.path("notes.md")] });
        s.run(Job::Move { sources: vec![s.path("missing")], into: s.path("beta") });
        s.stack.record_renames(&[]);
        assert!(s.stack.is_empty());

        // What a failed or cancelled task got done can still be undone.
        let failed = s.run(Job::Copy { sources: vec![s.path("missing"), s.path("file2.txt")], into: s.path("beta") });
        assert_eq!((failed.state, s.stack.len()), (TaskState::Failed, 1));
        s.undo();
        assert_eq!(s.read("beta/file2.txt"), "(missing)");

        let renames = [(s.path("a"), s.path("b")), (s.path("c"), s.path("d"))];
        for _ in 0..KEPT_STEPS + 5 {
            s.stack.record_renames(&renames);
        }
        assert_eq!(s.stack.len(), KEPT_STEPS);
        let undone = s.stack.undo().unwrap();
        assert_eq!(undone.problem().unwrap(), "can't undo 2 renames: b (gone), d (gone) changed since");
    }
}
