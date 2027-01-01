//! Copy, move, trash, delete and restore. Qt source: fileops.cpp.
//! This is where user data can be lost: see "Invariants" in CLAUDE.md.

mod across;
mod busy;
mod copy;
mod metadata;
mod queue;
mod remove;
mod rename;
mod run;
mod staging;
mod sys;
#[cfg(test)]
mod tests;
mod trash;
mod walk;

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::diagnostics::{self, Operation};
use crate::undo::FileStamp;
use crate::{Cancel, display_name};
use run::{Host, Run};

pub use busy::{Busy, IdleTask, busy_message, busy_rename, busy_with};
pub use rename::{RECOVERY_NEEDED, check_renames, create, rename_all, rename_no_replace, rename_unchanged};
pub(crate) use sys::Stat;
pub(crate) use trash::clean;
pub use trash::{home_trash, trash_info_path, trash_original_path};

const INSIDE_ITSELF: &str = "cannot put a folder inside itself";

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

impl Job {
    pub fn kind(&self) -> TaskKind {
        match self {
            Job::Copy { .. } => TaskKind::Copy,
            Job::Move { .. } => TaskKind::Move,
            Job::Link { .. } => TaskKind::Link,
            Job::Trash { .. } => TaskKind::Trash,
            Job::Delete { .. } => TaskKind::Delete,
            Job::Restore { .. } => TaskKind::Restore,
        }
    }

    pub fn sources(&self) -> Vec<&Path> {
        match self {
            Job::Copy { sources, .. }
            | Job::Move { sources, .. }
            | Job::Link { sources, .. }
            | Job::Trash { sources, .. }
            | Job::Delete { sources } => sources.iter().map(PathBuf::as_path).collect(),
            Job::Restore { moves } => moves.iter().map(|(from, _)| from.as_path()).collect(),
        }
    }

    /// "notes.md" or "3 items"
    pub(crate) fn what(&self) -> String {
        match self.sources()[..] {
            [source] => base_name(source),
            ref sources => format!("{} items", sources.len()),
        }
    }

    /// Restores trashed items to where they came from.
    pub fn restore_trashed(paths: &[PathBuf]) -> Result<Self, String> {
        let mut moves = Vec::new();
        let mut not_trashed = Vec::new();
        for path in paths {
            match trash_original_path(path) {
                Some(original) => moves.push((path.clone(), original)),
                None => not_trashed.push(base_name(path)),
            }
        }
        match (moves.is_empty(), not_trashed.is_empty()) {
            (false, _) => Ok(Job::Restore { moves }),
            (true, true) => Err("nothing to restore".into()),
            (true, false) => Err(format!("not in the trash: {}", not_trashed.join(", "))),
        }
    }
}

impl TaskKind {
    fn operation(self) -> Operation {
        match self {
            TaskKind::Copy => Operation::Copy,
            TaskKind::Move => Operation::Move,
            TaskKind::Link => Operation::Link,
            TaskKind::Trash => Operation::Trash,
            TaskKind::Delete => Operation::Delete,
            TaskKind::Restore => Operation::Restore,
        }
    }
    pub(crate) fn done(self) -> &'static str {
        match self {
            TaskKind::Copy => "copied",
            TaskKind::Move => "moved",
            TaskKind::Link => "linked",
            TaskKind::Trash => "trashed",
            TaskKind::Delete => "deleted",
            TaskKind::Restore => "restored",
        }
    }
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
    /// The path being worked on, or "writing to the disk…".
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

fn next_id() -> TaskId {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    TaskId(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// How many tasks of this process haven't ended.
static UNENDED: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// Waits until every task of this process has ended, whoever started it. False if `limit` is over first.
pub fn wait_for_all(limit: Duration) -> bool {
    let (count, ended) = &UNENDED;
    let count = count.lock().unwrap_or_else(PoisonError::into_inner);
    let waited = ended.wait_timeout_while(count, limit, |count| *count > 0);
    *waited.unwrap_or_else(PoisonError::into_inner).0 == 0
}

struct Unended;

impl Unended {
    fn new() -> Self {
        *UNENDED.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Self
    }
}

impl Drop for Unended {
    fn drop(&mut self) {
        *UNENDED.0.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        UNENDED.1.notify_all();
    }
}

/// A running or finished job. Clones watch the same one.
#[derive(Clone)]
pub struct Task {
    inner: Arc<Shared>,
}

struct Shared {
    id: TaskId,
    job: Job,
    /// What the job's sources were when it was given.
    stamps: Vec<Option<FileStamp>>,
    /// What each source has to be when its turn comes, for undo.
    recorded: Option<Vec<FileStamp>>,
    cancel: Cancel,
    progress: Mutex<Progress>,
    ended: Condvar,
}

impl Shared {
    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Task {
    /// Starts `job` on its own thread. At most two run at once, and never two that work on the same files;
    /// the others wait their turn. `changed` is called from that thread, about every 100 ms while there are
    /// changes, and once more after the last one.
    pub fn start(job: Job, changed: impl Fn() + Send + Sync + 'static) -> Self {
        Self::start_recorded(Host::default(), job, None, changed)
    }

    /// Like [`Task::start`], but leaves alone, and reports, every source that isn't what `recorded` says when its turn
    /// comes. Undo looked at them before, and the task can wait or take long.
    pub fn start_undo(job: Job, recorded: Vec<FileStamp>, changed: impl Fn() + Send + Sync + 'static) -> Self {
        Self::start_recorded(Host::default(), job, Some(recorded), changed)
    }

    #[cfg(test)]
    fn start_on(host: Host, job: Job, changed: impl Fn() + Send + Sync + 'static) -> Self {
        Self::start_recorded(host, job, None, changed)
    }

    fn start_recorded(
        host: Host,
        job: Job,
        recorded: Option<Vec<FileStamp>>,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let id = next_id();
        let progress = Progress { total_items: job.sources().len(), ..Progress::default() };
        // In this order, every task that ends after the first look counts.
        let ended_before = queue::QUEUE.ended();
        let stamps = job.sources().into_iter().map(FileStamp::of).collect();
        let turn = queue::QUEUE.enter(id, ended_before, queue::Claims::named(&job));
        let (cancel, progress, ended) = (Cancel::default(), Mutex::new(progress), Condvar::new());
        let inner = Arc::new(Shared { id, job, stamps, recorded, cancel, progress, ended });
        let changed = Arc::new(changed);
        let unended = Unended::new();
        let work = {
            let (shared, changed) = (Arc::clone(&inner), Arc::clone(&changed));
            move || {
                let ended = catch_unwind(AssertUnwindSafe(|| {
                    if turn.wait(|| (host.look_up)(&shared.job)) {
                        let mut run = Run::new(&shared, host, &*changed);
                        run.others_ran = turn.others_ran();
                        run.job(&shared.job);
                    }
                }));
                drop(turn);
                shared.end(ended.is_err().then(|| "scout failed unexpectedly; see scout.log".to_owned()));
                drop(unended);
                changed();
            }
        };
        if let Err(error) = std::thread::Builder::new().name("scout-task".into()).spawn(work) {
            inner.end(Some(format!("could not start: {}", crate::os_message(&error))));
            changed();
        }
        Self { inner }
    }

    pub fn id(&self) -> TaskId {
        self.inner.id
    }
    pub fn job(&self) -> &Job {
        &self.inner.job
    }
    pub fn kind(&self) -> TaskKind {
        self.job().kind()
    }
    /// "Copying 3 items to folder"
    pub fn title(&self) -> String {
        let title = format!("{} {}", self.verb(), self.job().what());
        match self.job() {
            Job::Copy { into, .. } | Job::Move { into, .. } | Job::Link { into, .. } => {
                format!("{title} to {}", base_name(into))
            }
            Job::Trash { .. } | Job::Delete { .. } | Job::Restore { .. } => title,
        }
    }
    pub fn verb(&self) -> &'static str {
        match self.kind() {
            TaskKind::Copy => "Copying",
            TaskKind::Move => "Moving",
            TaskKind::Link => "Linking",
            TaskKind::Trash => "Trashing",
            TaskKind::Delete => "Deleting",
            TaskKind::Restore => "Restoring",
        }
    }
    pub fn progress(&self) -> Progress {
        self.inner.progress().clone()
    }
    pub fn fraction(&self) -> f64 {
        let p = self.inner.progress();
        if p.state != TaskState::Running {
            1.0
        } else if p.total_bytes > 0 {
            (p.done_bytes as f64 / p.total_bytes as f64).clamp(0.0, 1.0)
        } else if p.total_items > 0 {
            p.done_items as f64 / p.total_items as f64
        } else {
            0.0
        }
    }
    /// What the status bar says once it has ended; empty while running.
    pub fn summary(&self) -> String {
        let p = self.inner.progress();
        let verb = self.verb().to_lowercase();
        match p.state {
            TaskState::Running => String::new(),
            TaskState::Done => {
                let count = self.job().sources().len();
                format!("{} {count} item{}", self.kind().done(), if count == 1 { "" } else { "s" })
            }
            TaskState::Failed => {
                let more = match p.errors.len() {
                    0 | 1 => String::new(),
                    n => format!(" (+{} more, see tasks: w)", n - 1),
                };
                format!("{verb} failed: {}{more}", p.errors.first().map_or("", String::as_str))
            }
            TaskState::Cancelled => format!("{verb} cancelled"),
        }
    }
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
        queue::QUEUE.cancel(self.inner.id);
    }
    /// Blocks until it ends, or returns `None` after `limit`. Quitting must not hang on a dead network mount.
    pub fn wait(&self, limit: Duration) -> Option<Progress> {
        let running = |p: &mut Progress| p.state == TaskState::Running;
        let waited = self.inner.ended.wait_timeout_while(self.inner.progress(), limit, running);
        let progress = waited.unwrap_or_else(PoisonError::into_inner).0;
        (progress.state != TaskState::Running).then(|| progress.clone())
    }
}

impl Shared {
    fn end(&self, problem: Option<String>) {
        let mut p = self.progress();
        p.errors.extend(problem);
        p.current.clear();
        p.state = if self.cancel.is_cancelled() {
            TaskState::Cancelled
        } else if p.errors.is_empty() {
            TaskState::Done
        } else {
            TaskState::Failed
        };
        let outcome = match p.state {
            TaskState::Cancelled => diagnostics::Outcome::Cancelled,
            TaskState::Failed => diagnostics::Outcome::Failed,
            TaskState::Done | TaskState::Running => diagnostics::Outcome::Done,
        };
        drop(p);
        self.ended.notify_all();
        diagnostics::operation(self.job.kind().operation(), outcome);
    }
}

/// The last part of a path, for messages.
pub(crate) fn base_name(path: &Path) -> String {
    path.file_name().map(display_name).unwrap_or_default()
}

/// First free "name", "name (2)", ... in `folder`.
pub fn unique_destination(folder: &Path, name: &OsStr) -> Option<PathBuf> {
    let free = |path: &Path| path.symlink_metadata().is_err();
    let plain = folder.join(name);
    if free(&plain) {
        return Some(plain);
    }
    (2..10_000).map(|n| folder.join(numbered_name(name, n))).find(|p| free(p))
}

/// "name (n).ext"
fn numbered_name(name: &OsStr, n: u32) -> OsString {
    let (stem, extension) = split_extension(name.as_bytes());
    OsString::from_vec([stem, format!(" ({n})").as_bytes(), extension].concat())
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
/// `target` is `source` or below it, with symlinks in `target` resolved: copying `source` there would copy it into itself.
pub fn is_same_or_inside(target: &Path, source: &Path) -> bool {
    if target.starts_with(source) {
        return true;
    }
    // Copying or moving a symlink never touches what it points to.
    if !source.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return false;
    }
    match (target.canonicalize(), source.canonicalize()) {
        (Ok(target), Ok(source)) => target.starts_with(source),
        _ => false,
    }
}
