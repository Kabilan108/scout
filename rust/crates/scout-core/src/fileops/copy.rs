//! Copies a tree under a hidden name next to its destination, then moves it into place.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{
    FileType, Mode, OFlags, copy_file_range, fchmod, fcntl_getfl, fcntl_setfl, futimens, mkdirat, openat, readlinkat, symlinkat,
};
use rustix::io::Errno;

use super::remove::{Which, remove};
use super::rename::{move_to_unique, rename_at};
use super::run::{Run, Step};
use super::sys::{self, Place, Stat};
use super::walk::{OpenFolders, Outcome, Visit, Visitor, walk};
use super::{INSIDE_ITSELF, unique_destination};

const UNSUPPORTED: &str = "unsupported file type";
const IN_KERNEL: usize = 8 << 20;
const BUFFER: usize = 1 << 20;

/// What each source entry looked like just before it was copied. Entries are told apart by where they
/// are in the tree and not by inode, so the names of a hard-linked file are judged one by one.
#[derive(Default)]
pub(super) struct Copied {
    entries: HashMap<(EntryId, OsString), (EntryId, Stat)>,
    ids: usize,
}

/// 0 is above the top of the tree.
type EntryId = usize;

impl Copied {
    fn new_id(&mut self) -> EntryId {
        self.ids += 1;
        self.ids
    }

    /// The entry's id, if `now` still shows what was copied. A folder's own time changes as entries
    /// come and go, so its contents have to be checked one by one instead.
    pub fn unchanged(&self, parent: EntryId, name: &OsStr, now: &Stat) -> Option<EntryId> {
        let (id, then) = self.entries.get(&(parent, name.to_owned()))?;
        let same = then.stamp == now.stamp
            && then.kind == now.kind
            && (now.is_folder() || (then.modified, then.size) == (now.modified, now.size));
        same.then_some(*id)
    }
}

/// Where the copy ended up. `exact` is the only name it may get; otherwise it takes the first free
/// variant of its own. After a failure nothing is left behind, and the errors have been reported.
pub(super) fn copy_into_place(run: &Run<'_>, from: &Place, into: &Path, exact: Option<&OsStr>) -> Option<(PathBuf, Copied)> {
    let name = exact.unwrap_or(&from.name);
    let hidden = sys::hidden_name(name, "partial");
    let Some(path) = unique_destination(into, &hidden) else {
        run.error(&from.path, &format!("no free name in {}", into.display()));
        return None;
    };
    let staged = match Place::find(&path) {
        Ok(staged) => staged,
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
        staged: &staged,
        made: OpenFolders::default(),
        levels: Vec::new(),
        copied: Copied::default(),
        claimed: None,
        buffer: Vec::new(),
    };
    if walk(from, &mut copier) {
        let placed = match exact {
            None => move_to_unique(run, &staged, &staged.folder, into, name),
            Some(name) => {
                let to = into.join(name);
                run.step(Step::Rename, &to);
                rename_at(&staged.folder, &staged.name, &staged.folder, name).map(|()| to)
            }
        };
        match placed {
            Ok(to) => return Some((to, copier.copied)),
            Err(Errno::EXIST) => run.error(&from.path, &format!("{} already exists", Path::new(name).display())),
            Err(error) => run.os_error(&from.path, error),
        }
    }
    if let Some(ours) = copier.claimed
        && !remove(run, &staged, Which::Staged(&ours))
    {
        run.error(&staged.path, "partial copy left behind");
    }
    None
}

struct Copier<'a> {
    run: &'a Run<'a>,
    from: &'a Path,
    staged: &'a Place,
    /// The copies of the folders the walk is in.
    made: OpenFolders,
    /// The folders the walk is in, as they were when opened.
    levels: Vec<(EntryId, Stat)>,
    copied: Copied,
    /// What was made under the hidden name, and has to be cleaned up after a failure.
    claimed: Option<Stat>,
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
            FileType::Symlink => self.copy_symlink(parent, name, path).map(|stat| (stat, None)),
            FileType::Directory => self.copy_folder(parent, name, path, &stat).map(|(folder, stat)| (stat, Some(folder))),
            FileType::RegularFile => self.copy_file(parent, name, path).map(|stat| (stat, None)),
            _ => {
                self.run.error(path, UNSUPPORTED);
                Err(())
            }
        });
        match copied {
            Ok((stat, Some(folder))) => {
                let id = self.copied.new_id();
                self.levels.push((id, stat));
                Visit::Enter(folder, stat)
            }
            Ok((stat, None)) => {
                let id = self.copied.new_id();
                self.record(name, id, stat);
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
        let Some((id, stat)) = self.levels.pop() else { return Outcome::Stop };
        if !ok {
            return Outcome::Failed;
        }
        // Some file systems have no modes or times to set. The copy is complete without them.
        let _ = fchmod(&made, stat.mode);
        let _ = futimens(&made, &stat.times());
        self.record(name, id, stat);
        Outcome::Ok
    }

    fn error(&mut self, path: &Path, error: Errno) {
        self.run.os_error(path, error);
    }
}

/// `Err(())` means that the error has been reported.
impl Copier<'_> {
    fn record(&mut self, name: &OsStr, id: EntryId, stat: Stat) {
        let parent = self.levels.last().map_or(0, |(id, _)| *id);
        self.copied.entries.insert((parent, name.to_owned()), (id, stat));
    }

    /// Remembers what was just made, if it is the top of the copy.
    fn claim(&mut self, made: Stat) {
        if self.levels.is_empty() {
            self.claimed = Some(made);
        }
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

    fn copy_folder(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path, stat: &Stat) -> Result<(OwnedFd, Stat), ()> {
        // Owner access lets entries be added, and removed again after a failure. The real mode comes last.
        let (folder, copy) = self.target(name);
        mkdirat(folder, copy, stat.mode | Mode::RWXU).map_err(self.target_error(path))?;
        let made_stat = Stat::at(folder, copy).map_err(self.target_error(path))?;
        let made = sys::open_folder(folder, copy);
        self.claim(made_stat);
        let made = made.map_err(self.target_error(path))?;

        self.run.step(Step::Open, path);
        let opened = sys::open_folder(parent, name).and_then(|folder| Ok((Stat::of(&folder)?, folder)));
        let (stat, source) = opened.map_err(|e| self.error(path, e))?;
        // The destination can turn up below the source through a bind mount, or be moved there by now.
        if self.claimed.is_some_and(|staged| stat.same_file(&staged)) {
            self.run.error(path, INSIDE_ITSELF);
            return Err(());
        }
        self.made.push(made, made_stat);
        Ok((source, stat))
    }

    fn copy_file(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Result<Stat, ()> {
        let opened = open_file(parent, name).and_then(|file| Ok((Stat::of(&file)?, file)));
        let (stat, input) = opened.map_err(|e| self.error(path, e))?;
        if stat.kind != FileType::RegularFile {
            self.run.error(path, UNSUPPORTED);
            return Err(());
        }
        let (folder, copy) = self.target(name);
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let output = openat(folder, copy, flags, stat.mode).map_err(self.target_error(path))?;
        let made = Stat::of(&output).map_err(self.target_error(path))?;
        self.claim(made);

        let mut buffer = std::mem::take(&mut self.buffer);
        let written = match self.copy_bytes(&input, &output, path, &mut buffer) {
            Ok(()) => {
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
        written.map(|()| stat)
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
        fn visit(&mut self, parent: BorrowedFd<'_>, name: &OsStr, _path: &Path) -> Visit {
            if self.0.cancelled() {
                return Visit::Done(Outcome::Stop);
            }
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
