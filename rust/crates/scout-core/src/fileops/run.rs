//! Carries out a job, one source after another.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::{CWD, Gid, Mode, XattrFlags, fchmod, fchown, fgetxattr, flistxattr, fsetxattr, symlinkat, syncfs};
use rustix::io::{Errno, Result};

use super::across::{Move, Waiting};
use super::copy::{Staged, measure, stage};
use super::queue::Claims;
use super::remove::{Which, remove};
use super::rename::{make_folders, move_to_unique, remove_empty, rename_at};
use super::staging::{self, STILL_COPYING};
use super::sys::{self, Place, Stat};
use super::trash::{mount_top, trash, trash_info_path};
use super::{INSIDE_ITSELF, Job, Progress, Shared, is_same_or_inside, unique_destination};
use crate::undo::FileStamp;
use crate::{Cancel, os_message};

const WRITING: &str = "writing to the disk…";
const REPLACED: &str = "changed while waiting for another task, so nothing was done with it";

pub(super) const LEFT_ALONE: &str = "changed since, so it was left alone";

/// Moments when another program can get in between, each with the path it is about. Tests do just that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// About to add up the size of this source entry.
    Measure,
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
    /// Made the copy of this source folder, and is about to open it.
    Made,
    /// About to wait for the disk.
    Sync,
}

pub(super) type MountTop = dyn Fn(&Path) -> Option<PathBuf> + Send;
pub(super) type OnStep = dyn Fn(Step, &Path, &Cancel) + Send;
pub(super) type Sync = dyn Fn(BorrowedFd<'_>) -> Result<()> + Send;
/// Gives an open file or folder an extended attribute: its name, then its value.
pub(super) type SetAttribute = dyn Fn(BorrowedFd<'_>, &[u8], &[u8]) -> Result<()> + Send;

/// Reads the names of the extended attributes, each with a NUL after it, or their size into an empty buffer.
pub(super) type ListAttributes = dyn Fn(BorrowedFd<'_>, &mut [u8]) -> Result<usize> + Send;
/// Reads an extended attribute by its name, or its size into an empty buffer.
pub(super) type GetAttribute = dyn Fn(BorrowedFd<'_>, &[u8], &mut [u8]) -> Result<usize> + Send;
/// Gives an open file or folder to a group.
pub(super) type SetGroup = dyn Fn(BorrowedFd<'_>, u32) -> Result<()> + Send;
/// Gives an open file or folder a mode.
pub(super) type SetMode = dyn Fn(BorrowedFd<'_>, Mode) -> Result<()> + Send;
pub(super) type LookUp = dyn Fn(&Job) -> Claims + Send;

/// What a job needs from around it.
pub(super) struct Host {
    /// The top folder of a folder's mount, which can have its own trash.
    pub mount_top: Box<MountTop>,
    pub step: Box<OnStep>,
    pub sync: Box<Sync>,
    pub set_attribute: Box<SetAttribute>,
    pub list_attributes: Box<ListAttributes>,
    pub get_attribute: Box<GetAttribute>,
    pub set_group: Box<SetGroup>,
    pub set_mode: Box<SetMode>,
    /// What a job is going to work on. Can hang on a dead network mount.
    pub look_up: Box<LookUp>,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            mount_top: Box::new(mount_top),
            step: Box::new(|_, _, _| {}),
            sync: Box::new(|file| syncfs(file)),
            set_attribute: Box::new(|file, name, value| fsetxattr(file, name, value, XattrFlags::empty())),
            list_attributes: Box::new(|file, buffer| flistxattr(file, buffer)),
            get_attribute: Box::new(|file, name, buffer| fgetxattr(file, name, buffer)),
            set_group: Box::new(|file, group| fchown(file, None, Some(Gid::from_raw(group)))),
            set_mode: Box::new(|file, mode| fchmod(file, mode)),
            look_up: Box::new(Claims::of),
        }
    }
}

pub(super) struct Run<'a> {
    shared: &'a Shared,
    pub host: Host,
    changed: &'a dyn Fn(),
    told: Cell<Option<Instant>>,
    /// Other tasks have run since this one was given.
    pub others_ran: bool,
    /// What undo recorded of the item that is being worked on.
    pub recorded: Cell<Option<FileStamp>>,
    /// Files of which this task has dealt with a name already.
    pub renamed: RefCell<HashSet<sys::Identity>>,
    pub waiting: RefCell<Waiting>,
}

impl<'a> Run<'a> {
    pub fn new(shared: &'a Shared, host: Host, changed: &'a dyn Fn()) -> Self {
        Self {
            shared,
            host,
            changed,
            told: Cell::new(None),
            others_ran: false,
            recorded: Cell::new(None),
            renamed: RefCell::default(),
            waiting: RefCell::default(),
        }
    }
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
    /// Everything on the file system, since a sync for each file and folder would take many times as long. It also
    /// covers the renames, and works where a folder can't be synced by itself.
    pub fn sync(&self, file: BorrowedFd<'_>) -> Result<()> {
        // Nothing changes while it takes its time, so this has to be shown now.
        self.told.set(None);
        self.update(|p| p.current = WRITING.to_owned());
        self.step(Step::Sync, Path::new(""));
        (self.host.sync)(file)
    }
    pub fn working_on(&self, path: &Path) {
        self.update(|p| p.current = path.display().to_string());
    }
    pub fn error(&self, path: &Path, message: &str) {
        self.error_at(&staging::final_path(path), message);
    }
    /// With the path as it is, even if that is a hidden name.
    pub fn error_at(&self, path: &Path, message: &str) {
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
                self.each(sources, Some(into), |source| self.copy(source, into));
            }
            Job::Move { sources, into } => self.each(sources, Some(into), |source| self.move_into(source, into)),
            Job::Link { sources, into } => self.each(sources, Some(into), |source| self.link(source, into)),
            Job::Trash { sources, trash } => self.each(sources, None, |source| self.trash(source, trash)),
            Job::Delete { sources } => self.each(sources, None, |source| {
                if let Some(source) = self.reported(source, Place::find(source)) {
                    remove(self, &source, Which::Everything);
                }
            }),
            Job::Restore { moves } => self.each(moves, None, |(from, to)| self.restore(from, to)),
        }
    }

    fn each<T: Source>(&self, items: &[T], into: Option<&Path>, act: impl Fn(&T)) {
        // Once, before anything is done, since one item can change what the next one finds. A link only names its source, and
        // undo has looked at its items itself.
        let check = self.others_ran && !matches!(self.shared.job, Job::Link { .. }) && self.shared.recorded.is_none();
        let given = items.iter().zip(&self.shared.stamps);
        let replaced: Vec<bool> = given.map(|(item, given)| check && FileStamp::of(item.path()) != *given).collect();
        for (index, (item, replaced)) in items.iter().zip(replaced).enumerate() {
            let source = item.path();
            let target = item.target().map(Path::to_owned).or_else(|| Some(into?.join(source.file_name()?)));
            // Before anything is looked up or made for this item, which could depend on them.
            if !target.as_ref().is_some_and(|target| self.waiting.borrow().goes_with(source, target)) {
                self.finish_moves();
            }
            if self.cancelled() {
                break;
            }
            self.working_on(source);
            let waiting = self.waiting.borrow().len();
            if replaced {
                self.error(source, REPLACED);
            // The source itself may be a symlink, which says nothing about where it leads.
            } else if staging::holds(&sys::resolved_entry(source)) {
                self.error(source, STILL_COPYING);
            } else if target.is_some_and(|target| staging::holds(&sys::resolved_entry(&target))) {
                // Its owner may yet remove it with everything in it.
                self.error(source, "the destination is still being copied");
            } else if !self.is_expected(index, source) {
                self.error(source, LEFT_ALONE);
            } else {
                act(item);
                self.renamed.borrow_mut().extend(self.recorded.get().map(|stamp| (stamp.dev, stamp.ino)));
            }
            if self.waiting.borrow().len() == waiting {
                self.done();
            }
        }
        self.finish_moves();
    }

    /// Undo looked at the item before the task began, and this is right before its turn.
    fn is_expected(&self, index: usize, source: &Path) -> bool {
        let Some(recorded) = &self.shared.recorded else { return true };
        self.recorded.set(recorded.get(index).copied());
        self.recorded.get().is_some() && Stat::at(CWD, source).is_ok_and(|now| self.is_as_recorded(&now))
    }

    /// Whether this is what undo recorded of the item that is being worked on. True for any other task.
    pub fn is_as_recorded(&self, now: &Stat) -> bool {
        let renamed = |stamp: &FileStamp| self.renamed.borrow().contains(&(stamp.dev, stamp.ino));
        self.recorded.get().is_none_or(|stamp| now.has_stamp(&stamp, renamed(&stamp)))
    }

    pub fn done(&self) {
        self.update(|p| p.done_items += 1);
    }

    fn reported<T>(&self, path: &Path, result: Result<T>) -> Option<T> {
        result.map_err(|error| self.os_error(path, error)).ok()
    }

    fn copy(&self, source: &Path, into: &Path) {
        if is_same_or_inside(into, source) {
            return self.error(source, INSIDE_ITSELF);
        }
        if !self.is_folder(source, into) {
            return;
        }
        let Some(from) = self.reported(source, Place::find(source)) else { return };
        let Some(staged) = stage(self, &from, into, &from.name, false) else { return };
        if let Some(to) = staged.place(self, &from, into, None) {
            self.update(|p| p.created.push(to));
            self.report_lost(&staged);
        }
    }

    pub fn report_lost(&self, staged: &Staged) {
        staged.lost.iter().for_each(|(path, lost)| self.error(path, lost));
    }

    fn move_into(&self, source: &Path, into: &Path) {
        if is_same_or_inside(into, source) {
            return self.error(source, INSIDE_ITSELF);
        }
        if source.parent() == Some(into) || !self.is_folder(source, into) {
            return;
        }
        let Some(from) = self.reported(source, Place::find(source)) else { return };
        let renamed = sys::open_path(into).and_then(|folder| move_to_unique(self, &from, &folder, into, &from.name));
        if renamed == Err(Errno::XDEV) {
            let (source, into) = (source.to_owned(), into.to_owned());
            self.move_across(Move { source, from, into, exact: None, info: None, parents: Vec::new() });
        } else if let Some(to) = self.reported(source, renamed) {
            self.moved(source, to);
        }
    }

    pub fn moved(&self, from: &Path, to: PathBuf) {
        self.update(|p| {
            p.created.push(to.clone());
            p.moved.push((from.to_owned(), to));
        });
    }

    /// Says so if there is no such folder, or `source` would seem to be what is missing.
    fn is_folder(&self, source: &Path, into: &Path) -> bool {
        let there = into.is_dir();
        if !there {
            self.error(source, &format!("no such folder: {}", into.components().collect::<PathBuf>().display()));
        }
        there
    }

    fn link(&self, source: &Path, into: &Path) {
        if !self.is_folder(source, into) {
            return;
        }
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
        match trash(source, home, self) {
            Ok(trashed) => self.update(|p| p.moved.push((source.to_owned(), trashed))),
            Err(problem) => self.error(source, &problem),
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
        match sys::open_path(parent).and_then(|folder| rename_at(&from.folder, &from.name, &folder, name)) {
            Ok(()) => {
                // A leftover info file does no harm.
                if let Some(info) = info {
                    let _ = std::fs::remove_file(info);
                }
                return self.moved(source, to.to_owned());
            }
            Err(Errno::XDEV) => {
                let (source, into, exact) = (source.to_owned(), parent.to_owned(), Some(name.to_owned()));
                return self.move_across(Move { source, from, into, exact, info, parents });
            }
            Err(Errno::EXIST) => self.error(source, &format!("{} already exists", to.display())),
            Err(error) => self.os_error(source, error),
        }
        remove_empty(&parents);
    }
}

trait Source {
    fn path(&self) -> &Path;
    /// Where it alone is going.
    fn target(&self) -> Option<&Path> {
        None
    }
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
    fn target(&self) -> Option<&Path> {
        Some(&self.1)
    }
}
