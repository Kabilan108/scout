//! Carries out a job, one source after another.

use std::cell::Cell;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::{CWD, symlinkat};
use rustix::io::{Errno, Result};

use super::copy::{copy_into_place, measure};
use super::remove::{Which, remove};
use super::rename::{make_folders, move_to_unique, remove_empty, rename_at};
use super::sys::{self, Place};
use super::trash::{mount_top, trash, trash_info_path};
use super::{INSIDE_ITSELF, Job, Progress, Shared, is_same_or_inside, unique_destination};
use crate::{Cancel, os_message};

const LEFTOVERS: &str = "copied, but the original could not be fully removed";

/// Moments when another program can get in between, each with the path it is about. Tests do just that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// About to copy this source entry.
    Copy,
    /// About to copy another piece of this source file.
    Bytes,
    /// About to rename to this name, which was free a moment ago.
    Rename,
    /// About to look at this entry and remove it.
    Remove,
    /// Saw a folder or a symlink here, and is about to open it.
    Open,
}

pub(super) type MountTop = dyn Fn(&Path) -> Option<PathBuf> + Send;
pub(super) type OnStep = dyn Fn(Step, &Path, &Cancel) + Send;

/// What a job needs from around it.
pub(super) struct Host {
    /// The top folder of a folder's mount, which can have its own trash.
    pub mount_top: Box<MountTop>,
    pub step: Box<OnStep>,
}

impl Default for Host {
    fn default() -> Self {
        Self { mount_top: Box::new(mount_top), step: Box::new(|_, _, _| {}) }
    }
}

pub(super) struct Run<'a> {
    pub shared: &'a Shared,
    pub host: Host,
    pub changed: &'a dyn Fn(),
    pub told: Cell<Option<Instant>>,
}

impl Run<'_> {
    pub fn cancelled(&self) -> bool {
        self.shared.cancel.is_cancelled()
    }
    pub fn step(&self, step: Step, path: &Path) {
        (self.host.step)(step, path, &self.shared.cancel);
    }
    pub fn update(&self, change: impl FnOnce(&mut Progress)) {
        change(&mut self.shared.progress());
        if self.told.get().is_none_or(|told| told.elapsed() >= Duration::from_millis(100)) {
            self.told.set(Some(Instant::now()));
            (self.changed)();
        }
    }
    pub fn working_on(&self, path: &Path) {
        self.update(|p| p.current = path.display().to_string());
    }
    pub fn error(&self, path: &Path, message: &str) {
        self.update(|p| p.errors.push(format!("{}: {message}", path.display())));
    }
    pub fn os_error(&self, path: &Path, error: Errno) {
        self.error(path, &os_message(&error.into()));
    }

    pub fn job(&self, job: &Job) {
        match job {
            Job::Copy { sources, into } => {
                let bytes =
                    sources.iter().filter_map(|source| Place::find(source).ok()).map(|source| measure(self, &source)).sum();
                self.update(|p| p.total_bytes = bytes);
                self.each(sources, |source| self.copy(source, into));
            }
            Job::Move { sources, into } => self.each(sources, |source| self.move_into(source, into)),
            Job::Link { sources, into } => self.each(sources, |source| self.link(source, into)),
            Job::Trash { sources, trash } => self.each(sources, |source| self.trash(source, trash)),
            Job::Delete { sources } => self.each(sources, |source| {
                if let Some(source) = self.reported(source, Place::find(source)) {
                    remove(self, &source, Which::Everything);
                }
            }),
            Job::Restore { moves } => self.each(moves, |(from, to)| self.restore(from, to)),
        }
    }

    fn each<T: Source>(&self, items: &[T], act: impl Fn(&T)) {
        for item in items {
            if self.cancelled() {
                break;
            }
            self.working_on(item.path());
            act(item);
            self.update(|p| p.done_items += 1);
        }
    }

    fn reported<T>(&self, path: &Path, result: Result<T>) -> Option<T> {
        result.map_err(|error| self.os_error(path, error)).ok()
    }

    fn copy(&self, source: &Path, into: &Path) {
        if is_same_or_inside(into, source) {
            return self.error(source, INSIDE_ITSELF);
        }
        let from = self.reported(source, Place::find(source));
        if let Some((to, _)) = from.and_then(|from| copy_into_place(self, &from, into, None)) {
            self.update(|p| p.created.push(to));
        }
    }

    fn move_into(&self, source: &Path, into: &Path) {
        if is_same_or_inside(into, source) {
            return self.error(source, INSIDE_ITSELF);
        }
        if source.parent() == Some(into) {
            return;
        }
        let Some(from) = self.reported(source, Place::find(source)) else { return };
        let to = match sys::open_path(into).and_then(|folder| move_to_unique(self, &from, &folder, into, &from.name)) {
            Err(Errno::XDEV) => self.move_across(&from, into, None).map(|moved| moved.to),
            result => self.reported(source, result),
        };
        if let Some(to) = to {
            self.moved(source, to);
        }
    }

    fn moved(&self, from: &Path, to: PathBuf) {
        self.update(|p| {
            p.created.push(to.clone());
            p.moved.push((from.to_owned(), to));
        });
    }

    fn move_across(&self, from: &Place, into: &Path, exact: Option<&OsStr>) -> Option<MovedAcross> {
        let bytes = measure(self, from);
        self.update(|p| p.total_bytes += bytes);
        let (to, copied) = copy_into_place(self, from, into, exact)?;
        let source_removed = remove(self, from, Which::Copied(&copied));
        if !source_removed {
            self.error(&from.path, LEFTOVERS);
        }
        Some(MovedAcross { to, source_removed })
    }

    fn link(&self, source: &Path, into: &Path) {
        let Some(name) = source.file_name() else { return self.os_error(source, Errno::INVAL) };
        let mut problem = Errno::EXIST;
        // Each try can lose the name to another program.
        for _ in 0..64 {
            let Some(link) = unique_destination(into, name) else { break };
            self.step(Step::Rename, &link);
            match symlinkat(source, CWD, &link) {
                Ok(()) => return self.update(|p| p.created.push(link)),
                Err(Errno::EXIST) => {}
                Err(error) => {
                    problem = error;
                    break;
                }
            }
        }
        self.os_error(source, problem);
    }

    fn trash(&self, source: &Path, home: &Path) {
        match trash(source, home, &self.host.mount_top) {
            Ok(trashed) => self.update(|p| p.moved.push((source.to_owned(), trashed))),
            Err(_) => self.error(source, "could not move to trash"),
        }
    }

    fn restore(&self, source: &Path, to: &Path) {
        let (Some(name), Some(parent)) = (to.file_name(), to.parent()) else {
            return self.error(source, "no destination");
        };
        let Some(from) = self.reported(source, Place::find(source)) else { return };
        let info = trash_info_path(source);
        // When this fails, so does the rename, and reports it.
        let parents = make_folders(parent).unwrap_or_default();
        self.step(Step::Rename, to);
        let moved = match sys::open_path(parent).and_then(|folder| rename_at(&from.folder, &from.name, &folder, name)) {
            Ok(()) => Some(MovedAcross { to: to.to_owned(), source_removed: true }),
            Err(Errno::XDEV) => self.move_across(&from, parent, Some(name)),
            Err(Errno::EXIST) => {
                self.error(source, &format!("{} already exists", to.display()));
                None
            }
            Err(error) => {
                self.os_error(source, error);
                None
            }
        };
        let Some(moved) = moved else { return remove_empty(&parents) };
        // A partly restored item stays listed in the trash. A leftover info file does no harm.
        if let Some(info) = info.filter(|_| moved.source_removed) {
            let _ = std::fs::remove_file(info);
        }
        self.moved(source, moved.to);
    }
}

struct MovedAcross {
    to: PathBuf,
    source_removed: bool,
}

trait Source {
    fn path(&self) -> &Path;
}
impl Source for PathBuf {
    fn path(&self) -> &Path {
        self
    }
}
impl Source for (PathBuf, PathBuf) {
    fn path(&self) -> &Path {
        &self.0
    }
}
