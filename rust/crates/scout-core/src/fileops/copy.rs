//! Copies a tree under a hidden name next to its destination, then moves it into place.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{
    CWD, FileType, Mode, OFlags, copy_file_range, fcntl_getfl, fcntl_setfl, futimens, mkdirat, openat, readlinkat, symlinkat,
};
use rustix::io::Errno;

use super::metadata::Attributes;
use super::remove::{Which, remove};
use super::rename::{move_to_unique, rename_at};
use super::run::{Run, Step};
use super::staging::{self, PARTIAL, STILL_COPYING, Staging};
use super::sys::{self, Place, Stat};
use super::walk::{OpenFolders, Outcome, Visit, Visitor, walk};
use super::{INSIDE_ITSELF, unique_destination};
use crate::os_message;

const UNSUPPORTED: &str = "unsupported file type";
const IN_KERNEL: usize = 8 << 20;
const BUFFER: usize = 1 << 20;

/// What each source entry looked like just before it was copied. Entries are told apart by where they
/// are in the tree and not by inode, so the names of a hard-linked file are judged one by one.
#[derive(Default)]
pub(super) struct Copied {
    entries: HashMap<(EntryId, OsString), Original>,
    ids: usize,
}

/// 0 is above the top of the tree.
type EntryId = usize;

struct Original {
    id: EntryId,
    stat: Stat,
    attributes: Attributes,
}

impl Copied {
    fn new_id(&mut self) -> EntryId {
        self.ids += 1;
        self.ids
    }

    /// The entry's id, if `now` still shows what was copied. A folder's own time changes as entries
    /// come and go, so its contents have to be checked one by one instead.
    ///
    /// Two kinds of writes to a file are lost all the same. Linux can't remove a file on the condition that it hasn't
    /// changed, so one that lands between this look and the removal goes unseen. And a program that has the file mapped
    /// into memory can change it without the file's time changing until the kernel next writes the page back.
    pub fn unchanged(&self, run: &Run<'_>, folder: BorrowedFd<'_>, parent: EntryId, name: &OsStr, now: &Stat) -> Option<EntryId> {
        let Original { id, stat: then, attributes } = self.entries.get(&(parent, name.to_owned()))?;
        let same = now.is_still(then)
            && (then.kind, then.mode, then.uid, then.gid) == (now.kind, now.mode, now.uid, now.gid)
            && (now.is_folder() || (then.modified, then.size) == (now.modified, now.size))
            // The change time wouldn't do. It also changes when another name of the file is removed, and where the clock is
            // coarse it misses what comes right after the copy.
            && attributes_of(run, folder, name, now).is_ok_and(|now| now == *attributes);
        same.then_some(*id)
    }

    /// The same for the top of the tree. True if it is gone, which removing it will report.
    pub fn top_unchanged(&self, run: &Run<'_>, top: &Place) -> bool {
        let now = Stat::at(&top.folder, &top.name);
        now.map_or(true, |now| self.unchanged(run, top.folder.as_fd(), 0, &top.name, &now).is_some())
    }

    /// What was copied as the top of the tree.
    pub fn top(&self, top: &Place) -> Option<&Stat> {
        self.entries.get(&(0, top.name.clone())).map(|original| &original.stat)
    }
}

pub(super) fn attributes_of(run: &Run<'_>, folder: BorrowedFd<'_>, name: &OsStr, now: &Stat) -> rustix::io::Result<Attributes> {
    let file = match now.kind {
        FileType::RegularFile => open_file(folder, name)?,
        FileType::Directory => sys::open_folder(folder, name)?,
        // Copies of the others get none.
        _ => return Ok(Attributes::default()),
    };
    if !Stat::of(&file)?.same_file(now) {
        return Err(Errno::STALE);
    }
    Attributes::read(&run.host, &file)
}

/// A complete copy that still has its hidden name.
pub(super) struct Staged {
    place: Place,
    /// What it looked like when it was made.
    made: Stat,
    pub copied: Copied,
    /// What it couldn't keep of the source: the source entry, and what is missing.
    pub lost: Vec<(PathBuf, String)>,
    /// Keeps other jobs away from it. A symlink has no contents to protect.
    staging: Option<Staging>,
}

/// Copies `from` under a hidden name in `into`. After a failure nothing is left behind, and the errors
/// have been reported. `moving` says that the copy is going to replace the source.
pub(super) fn stage(run: &Run<'_>, from: &Place, into: &Path, name: &OsStr, moving: bool) -> Option<Staged> {
    let hidden = sys::hidden_name(name, PARTIAL);
    let Some(path) = unique_destination(into, &hidden) else {
        run.error(&from.path, &format!("no free name in {}", into.display()));
        return None;
    };
    let place = match Place::find(&path) {
        Ok(place) => place,
        Err(error) => {
            // A source that can't be copied is the first thing to go wrong, so it is also what gets reported.
            match readable(from) {
                Ok(true) => run.os_error(&path, error),
                Ok(false) => run.error(&from.path, UNSUPPORTED),
                Err(error) => run.os_error(&from.path, error),
            }
            return None;
        }
    };
    let mut copier = Copier {
        run,
        from: &from.path,
        staged: &place,
        made: OpenFolders::default(),
        levels: Vec::new(),
        copied: Copied::default(),
        moving,
        lost: Vec::new(),
        claimed: None,
        staging: None,
        buffer: Vec::new(),
    };
    let complete = walk(from, &mut copier);
    let Copier { copied, lost, claimed, staging, .. } = copier;
    let staged = Staged { place, made: claimed?, copied, lost, staging };
    if complete {
        return Some(staged);
    }
    staged.discard(run);
    None
}

impl Staged {
    /// Renames it to `exact`, or to the first free variant of `from`'s name. Like [`stage`] after a failure.
    pub fn place(&self, run: &Run<'_>, from: &Place, into: &Path, exact: Option<&OsStr>) -> Option<PathBuf> {
        let placed = match exact {
            None => move_to_unique(run, &self.place, &self.place.folder, into, &from.name),
            Some(name) => {
                let to = into.join(name);
                run.step(Step::Rename, &to);
                rename_at(&self.place.folder, &self.place.name, &self.place.folder, name).map(|()| to)
            }
        };
        match placed {
            Ok(to) => return Some(to),
            Err(Errno::EXIST) => {
                let name = exact.unwrap_or(&from.name);
                run.error(&from.path, &format!("{} already exists", Path::new(name).display()));
            }
            Err(error) => run.os_error(&from.path, error),
        }
        self.discard(run);
        None
    }

    pub fn discard(&self, run: &Run<'_>) {
        if !remove(run, &self.place, Which::Staged(&self.made)) {
            // By the name it has, or nobody could find it.
            run.error_at(&self.place.path, "partial copy left behind");
        }
    }

    /// Writes it, and everything else on its file system, to the disk.
    pub fn sync(&self, run: &Run<'_>) -> rustix::io::Result<()> {
        match &self.staging {
            // Opened before anything was written, so it reports every write that failed since.
            Some(staging) => run.sync(staging.file()),
            None => {
                let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
                run.sync(openat(&self.place.folder, c".", flags, Mode::empty())?.as_fd())
            }
        }
    }

    /// Whether the copy can be found there. The folder it was put into may have been moved away meanwhile.
    pub fn is_at(&self, path: &Path) -> bool {
        Stat::at(CWD, path).is_ok_and(|now| now.same_file(&self.made))
    }

    pub fn has_file(&self) -> bool {
        self.staging.is_some()
    }

    pub fn device(&self) -> u64 {
        self.made.stamp.dev
    }
}

struct Copier<'a> {
    run: &'a Run<'a>,
    from: &'a Path,
    staged: &'a Place,
    /// The copies of the folders the walk is in.
    made: OpenFolders,
    /// The folders the walk is in, as they were when opened.
    levels: Vec<(EntryId, Stat, Attributes)>,
    copied: Copied,
    moving: bool,
    lost: Vec<(PathBuf, String)>,
    /// What was made under the hidden name, and has to be cleaned up after a failure.
    claimed: Option<Stat>,
    staging: Option<Staging>,
    buffer: Vec<u8>,
}

impl Visitor for Copier<'_> {
    fn visit(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Visit {
        if self.run.cancelled() {
            return Visit::Done(Outcome::Stop);
        }
        self.run.working_on(path);
        self.run.step(Step::Copy, path);
        let copied = Stat::at(parent, name).map_err(|e| self.error(path, e)).and_then(|stat| match stat.kind {
            _ if !self.is_own(&stat) && staging::is_live(parent, name, &stat) => {
                self.run.error(path, STILL_COPYING);
                Err(())
            }
            FileType::Symlink => self.copy_symlink(parent, name, path).map(|stat| (stat, Attributes::default(), None)),
            FileType::Directory => {
                self.copy_folder(parent, name, path).map(|(folder, stat, attributes)| (stat, attributes, Some(folder)))
            }
            FileType::RegularFile => self.copy_file(parent, name, path).map(|(stat, attributes)| (stat, attributes, None)),
            _ => {
                self.run.error(path, UNSUPPORTED);
                Err(())
            }
        });
        match copied {
            Ok((stat, attributes, Some(folder))) => {
                let id = self.copied.new_id();
                self.levels.push((id, stat, attributes));
                Visit::Enter(folder, stat)
            }
            Ok((stat, attributes, None)) => {
                let id = self.copied.new_id();
                self.record(name, Original { id, stat, attributes });
                Visit::Done(Outcome::Ok)
            }
            Err(()) => Visit::Done(Outcome::Failed),
        }
    }

    fn leave(&mut self, _parent: BorrowedFd<'_>, name: &OsStr, path: &Path, ok: bool) -> Outcome {
        let made = match self.made.pop() {
            Ok(made) => made,
            Err(error) => {
                self.run.os_error(&self.copy_of(path), error);
                return Outcome::Stop;
            }
        };
        let Some((id, stat, attributes)) = self.levels.pop() else { return Outcome::Stop };
        if !ok {
            return Outcome::Failed;
        }
        self.finish(&attributes, &made, &stat, path);
        // Some file systems have no times to set. The copy is complete without them.
        let _ = futimens(&made, &stat.times());
        self.record(name, Original { id, stat, attributes });
        Outcome::Ok
    }

    fn error(&mut self, path: &Path, error: Errno) {
        self.run.os_error(path, error);
    }
}

/// `Err(())` means that the error has been reported.
impl Copier<'_> {
    fn record(&mut self, name: &OsStr, original: Original) {
        let parent = self.levels.last().map_or(0, |(id, ..)| *id);
        self.copied.entries.insert((parent, name.to_owned()), original);
    }

    /// Remembers what was just made, if it is the top of the copy.
    fn claim(&mut self, made: Stat) {
        if self.levels.is_empty() {
            self.claimed = Some(made);
        }
    }

    /// The destination can turn up below the source through a bind mount, or because it was moved there.
    fn is_own(&self, stat: &Stat) -> bool {
        self.claimed.is_some_and(|staged| stat.same_file(&staged))
    }

    /// Keeps other jobs away from the top of the copy.
    fn protect(&mut self, made: &OwnedFd) -> rustix::io::Result<()> {
        if self.levels.is_empty() {
            self.staging = Some(Staging::new(made)?);
        }
        Ok(())
    }

    fn attributes_error(&self, path: &Path, error: Errno) {
        self.run.error(path, &format!("its extended attributes could not be copied: {}", os_message(&error.into())));
    }

    fn finish(&mut self, attributes: &Attributes, made: &OwnedFd, source: &Stat, path: &Path) {
        let lost = attributes.finish(&self.run.host, made, source, self.moving);
        self.lost.extend(lost.into_iter().map(|lost| (path.to_owned(), lost)));
    }

    /// Where the copy of a source entry goes: the open folder and the name in it.
    fn target<'n>(&'n self, name: &'n OsStr) -> (BorrowedFd<'n>, &'n OsStr) {
        match self.made.current() {
            Some(folder) => (folder, name),
            None => (self.staged.folder.as_fd(), &self.staged.name),
        }
    }

    fn copy_of(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(self.from) {
            Ok(below) if !below.as_os_str().is_empty() => self.staged.path.join(below),
            _ => self.staged.path.clone(),
        }
    }

    fn target_error(&self, path: &Path) -> impl Fn(Errno) {
        move |error| self.run.os_error(&self.copy_of(path), error)
    }

    fn copy_symlink(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Result<Stat, ()> {
        self.run.step(Step::Open, path);
        // Through one descriptor, so that the record belongs to the link that was read.
        let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let read = openat(parent, name, flags, Mode::empty())
            .and_then(|link| Ok((Stat::of(&link)?, readlinkat(&link, c"", Vec::new())?)));
        let (stat, link) = read.map_err(|e| self.error(path, e))?;
        let (folder, copy) = self.target(name);
        symlinkat(&link, folder, copy).map_err(self.target_error(path))?;
        let made = Stat::at(folder, copy).map_err(self.target_error(path))?;
        self.claim(made);
        Ok(stat)
    }

    fn copy_folder(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Result<(OwnedFd, Stat, Attributes), ()> {
        // Before anything is made for it, which it may not need.
        self.run.step(Step::Open, path);
        let opened = sys::open_folder(parent, name).and_then(|folder| Ok((Stat::of(&folder)?, folder)));
        let (stat, source) = opened.map_err(|e| self.error(path, e))?;
        if self.is_own(&stat) {
            self.run.error(path, INSIDE_ITSELF);
            return Err(());
        }
        let attributes = Attributes::read(&self.run.host, &source).map_err(|e| self.attributes_error(path, e))?;

        // Nobody else gets in before the access list is there, and the owner's rights let entries be added.
        let (folder, copy) = self.target(name);
        mkdirat(folder, copy, Mode::RWXU).map_err(self.target_error(path))?;
        let made_stat = Stat::at(folder, copy).map_err(self.target_error(path))?;
        self.run.step(Step::Made, path);
        let made = sys::open_folder(folder, copy)
            .and_then(|made| if Stat::of(&made)?.is_still(&made_stat) { Ok(made) } else { Err(Errno::STALE) });
        self.claim(made_stat);
        let made = made.map_err(self.target_error(path))?;
        self.protect(&made).map_err(self.target_error(path))?;
        self.made.push(made, made_stat);
        Ok((source, stat, attributes))
    }

    fn copy_file(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Result<(Stat, Attributes), ()> {
        let opened = open_file(parent, name).and_then(|file| Ok((Stat::of(&file)?, file)));
        let (stat, input) = opened.map_err(|e| self.error(path, e))?;
        if stat.kind != FileType::RegularFile {
            self.run.error(path, UNSUPPORTED);
            return Err(());
        }
        let attributes = Attributes::read(&self.run.host, &input).map_err(|e| self.attributes_error(path, e))?;
        let (folder, copy) = self.target(name);
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let output = openat(folder, copy, flags, Mode::RUSR | Mode::WUSR).map_err(self.target_error(path))?;
        let made = Stat::of(&output).map_err(self.target_error(path))?;
        self.claim(made);
        self.protect(&output).map_err(self.target_error(path))?;

        let mut buffer = std::mem::take(&mut self.buffer);
        let written = match self.copy_bytes(&input, &output, path, &mut buffer) {
            Ok(()) => {
                self.finish(&attributes, &output, &stat, path);
                // As for folders.
                let _ = futimens(&output, &stat.times());
                sys::close(output).map_err(self.target_error(path))
            }
            Err(error) => {
                if let Some(error) = error {
                    self.error(path, error);
                }
                Err(())
            }
        };
        self.buffer = buffer;
        if written.is_err() {
            let (folder, copy) = self.target(name);
            // If this fails, removing the whole partial copy reports it.
            let _ = sys::remove_ours(folder, copy, &made);
        }
        written.map(|()| (stat, attributes))
    }

    /// `Err(None)` means cancelled.
    fn copy_bytes(&self, input: &OwnedFd, output: &OwnedFd, path: &Path, buffer: &mut Vec<u8>) -> Result<(), Option<Errno>> {
        let mut in_kernel = true;
        loop {
            self.run.step(Step::Bytes, path);
            if self.run.cancelled() {
                return Err(None);
            }
            let copied = if in_kernel {
                match copy_file_range(input, None, output, None, IN_KERNEL) {
                    Ok(n) if n > 0 => n,
                    // Some file systems answer 0 for files they can only read the ordinary way, so `read` decides.
                    Ok(_) | Err(Errno::XDEV | Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP) => {
                        in_kernel = false;
                        continue;
                    }
                    Err(Errno::INTR) => continue,
                    Err(error) => return Err(Some(error)),
                }
            } else {
                buffer.resize(BUFFER, 0);
                match rustix::io::read(input, &mut buffer[..]) {
                    Ok(0) => return Ok(()),
                    Ok(n) => {
                        sys::write_all(output, &buffer[..n])?;
                        n
                    }
                    Err(Errno::INTR) => continue,
                    Err(error) => return Err(Some(error)),
                }
            };
            self.run.update(|p| p.done_bytes += copied as u64);
        }
    }
}

pub(super) fn open_file(parent: BorrowedFd<'_>, name: &OsStr) -> rustix::io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    // A pipe that took the file's place would block the open for good.
    let file = match openat(parent, name, flags | OFlags::NONBLOCK, Mode::empty()) {
        // Another program holds a lease on the file. An ordinary open waits until it is given up.
        Err(Errno::AGAIN) => return openat(parent, name, flags, Mode::empty()),
        other => other?,
    };
    // Reading should wait for the data, though.
    fcntl_setfl(&file, fcntl_getfl(&file)? - OFlags::NONBLOCK)?;
    Ok(file)
}

/// False for a type of file that is never copied.
fn readable(from: &Place) -> rustix::io::Result<bool> {
    match Stat::at(&from.folder, &from.name)?.kind {
        FileType::RegularFile => open_file(from.folder.as_fd(), &from.name).map(|_| true),
        kind => Ok(matches!(kind, FileType::Directory | FileType::Symlink)),
    }
}

/// The size of the regular files in a tree. What can't be read is left out, since copying it will report that.
pub(super) fn measure(run: &Run<'_>, top: &Place) -> u64 {
    struct Measure<'a>(&'a Run<'a>, u64);
    impl Visitor for Measure<'_> {
        fn visit(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Visit {
            if self.0.cancelled() {
                return Visit::Done(Outcome::Stop);
            }
            self.0.step(Step::Measure, path);
            match Stat::at(parent, name) {
                Ok(stat) if stat.is_folder() => {
                    let opened = sys::open_folder(parent, name).and_then(|folder| Ok((Stat::of(&folder)?, folder)));
                    if let Ok((stat, folder)) = opened {
                        return Visit::Enter(folder, stat);
                    }
                }
                Ok(stat) if stat.kind == FileType::RegularFile => self.1 += stat.size,
                _ => {}
            }
            Visit::Done(Outcome::Ok)
        }
        fn leave(&mut self, _parent: BorrowedFd<'_>, _name: &OsStr, _path: &Path, _ok: bool) -> Outcome {
            Outcome::Ok
        }
        fn error(&mut self, _path: &Path, _error: Errno) {}
    }
    let mut measure = Measure(run, 0);
    walk(top, &mut measure);
    measure.1
}
