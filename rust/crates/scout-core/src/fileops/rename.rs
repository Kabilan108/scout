//! Renames that never replace anything, and creating new entries.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{DirBuilder, OpenOptions};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, RenameFlags, linkat, mkdirat, openat, renameat, renameat_with, unlinkat};
use rustix::io::{Errno, Result};

use super::run::{Run, Step};
use super::sys::{self, Place, Stat};
use super::{base_name, unique_destination};
use crate::undo::FileStamp;
use crate::{display_name, os_message};

/// Fails with `AlreadyExists` instead of replacing.
pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    Ok(rename_at(CWD, from.as_os_str(), CWD, to.as_os_str())?)
}

pub(super) fn rename_at(from_folder: impl AsFd, from: &OsStr, to_folder: impl AsFd, to: &OsStr) -> Result<()> {
    match renameat_with(&from_folder, from, &to_folder, to, RenameFlags::NOREPLACE) {
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => rename_by_reservation(from_folder, from, to_folder, to),
        other => other,
    }
}

/// For file systems without RENAME_NOREPLACE: takes the new name first, which fails if it exists,
/// then renames over that. A plain rename only replaces an empty folder, so one that somebody fills
/// in the meantime is safe.
pub(super) fn rename_by_reservation(from_folder: impl AsFd, from: &OsStr, to_folder: impl AsFd, to: &OsStr) -> Result<()> {
    let source = Stat::at(&from_folder, from)?;
    if source.is_folder() {
        mkdirat(&to_folder, to, Mode::RWXU)?;
        let reserved = sys::open_real_path(&to_folder, to)?;
        return rename_over(from_folder, from, to_folder, to, &reserved);
    }
    match linkat(&from_folder, from, &to_folder, to, AtFlags::empty()) {
        Ok(()) => unlinkat(&from_folder, from, AtFlags::empty()).inspect_err(|_| {
            // Then both names stay, which loses nothing, and the first error is the one to report.
            let _ = sys::remove_ours(&to_folder, to, &source);
        }),
        // No hard links here either, or no more of them for this file.
        Err(Errno::PERM | Errno::OPNOTSUPP | Errno::NOSYS | Errno::INVAL | Errno::MLINK) => {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
            let reserved = openat(&to_folder, to, flags, Mode::RUSR | Mode::WUSR)?;
            rename_over(from_folder, from, to_folder, to, &reserved)
        }
        Err(error) => Err(error),
    }
}

/// Renames over the empty entry that `reserved` has open, unless another one has taken its place or
/// somebody has written to it. While it is open, no other entry can get its inode.
pub(super) fn rename_over(
    from_folder: impl AsFd,
    from: &OsStr,
    to_folder: impl AsFd,
    to: &OsStr,
    reserved: &OwnedFd,
) -> Result<()> {
    let ours = Stat::of(reserved)?;
    match Stat::at(&to_folder, to) {
        Ok(now) if now.same_file(&ours) && (now.is_folder() || now.size == 0) => {}
        _ => return Err(Errno::EXIST),
    }
    renameat(from_folder, from, &to_folder, to).inspect_err(|_| {
        // An empty entry stays at worst, and the first error is the one to report.
        let _ = sys::remove_ours(&to_folder, to, &ours);
    })
}

/// Renames to the first free variant of `name` in `into`, which `folder` has open.
pub(super) fn move_to_unique(run: &Run<'_>, from: &Place, folder: impl AsFd, into: &Path, name: &OsStr) -> Result<PathBuf> {
    // Each try can lose the name to another program.
    for _ in 0..64 {
        let Some(to) = unique_destination(into, name) else { break };
        run.step(Step::Rename, &to);
        match rename_at(&from.folder, &from.name, &folder, to.file_name().ok_or(Errno::INVAL)?) {
            Ok(()) => return Ok(to),
            Err(Errno::EXIST) => {}
            Err(error) => return Err(error),
        }
    }
    Err(Errno::EXIST)
}

/// What the errors about entries begin with that are neither where they were nor where they should be.
pub const RECOVERY_NEEDED: &str = "recovery needed: ";

/// Device and inode, which tell an entry however it is reached, through another mount too.
type Identity = (u64, u64);

/// Looks for what would stop [`rename_all`], changing nothing. Returns what each source is, for
/// [`rename_unchanged`].
pub fn check_renames(renames: &[(PathBuf, PathBuf)]) -> std::result::Result<Vec<FileStamp>, String> {
    Ok(plan(renames)?.into_iter().map(|planned| planned.stamp).collect())
}

/// Renames every pair, also when they swap names or pass them on in a circle. Never replaces a path that isn't
/// itself being renamed away. Returns the applied pairs and the problems.
///
/// After a problem, everything is as before. An entry that can't be put back is named among the problems, after
/// [`RECOVERY_NEEDED`], and returned with the place where it is, unless it has changed there since.
pub fn rename_all(renames: &[(PathBuf, PathBuf)]) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    rename_with(&mut rename_no_replace, renames, None)
}

/// The same, but changes nothing unless each source still is what `stamps` says.
pub fn rename_unchanged(renames: &[(PathBuf, PathBuf)], stamps: &[FileStamp]) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    rename_with(&mut rename_no_replace, renames, Some(stamps))
}

pub(super) type Rename<'a> = dyn FnMut(&Path, &Path) -> io::Result<()> + 'a;

pub(super) fn rename_with(
    rename: &mut Rename<'_>,
    renames: &[(PathBuf, PathBuf)],
    expected: Option<&[FileStamp]>,
) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    let plan = plan(renames).and_then(|plan| {
        let other = plan.iter().enumerate().find(|(i, planned)| expected.is_some_and(|e| e.get(*i) != Some(&planned.stamp)));
        other.map_or(Ok(()), |(i, _)| Err(changed(&renames[i].0))).map(|()| plan)
    });
    let plan = match plan {
        Ok(plan) => plan,
        Err(problem) => return (Vec::new(), vec![problem]),
    };
    let moves = renames.iter().zip(plan).filter(|(_, planned)| planned.from != planned.to);
    let moves = moves.map(|(given, planned)| Move { given, now: planned.from.clone(), stamp: planned.stamp, planned }).collect();
    let mut work = Renames { rename, moves, steps: Vec::new() };
    match work.in_order() {
        Ok(()) => (work.moves.into_iter().map(|m| m.given.clone()).collect(), Vec::new()),
        Err(problem) => {
            work.put_back();
            let (done, left) = work.not_put_back();
            (done, [vec![problem], left].concat())
        }
    }
}

fn changed(from: &Path) -> String {
    format!("{} has changed since", base_name(from))
}

/// Where a pair's paths lead, so that every entry has one spelling, and what the source is.
struct Planned {
    from: PathBuf,
    to: PathBuf,
    stamp: FileStamp,
}

fn plan(renames: &[(PathBuf, PathBuf)]) -> std::result::Result<Vec<Planned>, String> {
    let mut walks: HashMap<&Path, Walk> = HashMap::new();
    for path in renames.iter().flat_map(|(from, to)| [from, to]) {
        path_problem(path)?;
        let folder = path.parent().unwrap_or(path);
        walks.entry(folder).or_insert_with(|| walk(folder));
    }
    let walk = |path: &Path| &walks[path.parent().unwrap_or(path)];
    let real = |path: &PathBuf| walk(path).real.join(path.file_name().unwrap_or_default());
    let real: Vec<(PathBuf, PathBuf)> = renames.iter().map(|(from, to)| (real(from), real(to))).collect();
    let sources: HashSet<&Path> = real.iter().map(|(from, _)| from.as_path()).collect();
    let identity = |stamp: &FileStamp| (stamp.dev, stamp.ino);
    let moving = renames.iter().zip(&real).filter(|(_, (from, to))| from != to);
    let moving: HashMap<Identity, &Path> =
        moving.filter_map(|((from, _), _)| Some((identity(&FileStamp::of(from)?), from.as_path()))).collect();
    let (mut targets, mut seen, mut files) = (HashSet::new(), HashSet::new(), HashMap::new());
    let mut stamps = Vec::new();
    for ((from, to), (real, real_to)) in renames.iter().zip(&real) {
        let name = base_name(from);
        let stamp = Stat::at(CWD, from).map_err(|error| format!("{name}: {}", os_message(&error.into())))?.stamp;
        if !targets.insert(real_to) {
            return Err(format!("two entries would be named {}", base_name(to)));
        }
        if !sources.contains(real_to.as_path()) && to.symlink_metadata().is_ok() {
            return Err(format!("{} already exists", base_name(to)));
        }
        // Paths through an entry stop leading there once it is renamed, and marks and undo would follow them.
        let on_the_way = walk(from).passed.iter().chain(&walk(to).passed);
        if real != real_to
            && let Some(renamed) = on_the_way.into_iter().find_map(|entry| moving.get(entry))
        {
            return Err(format!("{name} is inside {}, which is being renamed too", base_name(renamed)));
        }
        if !seen.insert(real) {
            return Err(format!("{name} is listed twice"));
        }
        // Hard links, or one entry through two mounts.
        if let Some(other) = files.insert(identity(&stamp), from) {
            return Err(format!("{name} is the same file as {}", base_name(other)));
        }
        stamps.push(stamp);
    }
    Ok(real.into_iter().zip(stamps).map(|((from, to), stamp)| Planned { from, to, stamp }).collect())
}

/// Why `path` can't be renamed or be a new name.
fn path_problem(path: &Path) -> std::result::Result<(), String> {
    let name = sys::last_name(path);
    if path.as_os_str().as_bytes().contains(&0) || matches!(name, b"" | b"." | b"..") {
        let shown = display_name(OsStr::from_bytes(name)).replace('\0', "?");
        return Err(format!("{shown} is not a usable name"));
    }
    if !path.is_absolute() || path.as_os_str().as_bytes().ends_with(b"/") {
        return Err(format!("{} is not a usable path", path.display()));
    }
    Ok(())
}

/// Where a folder path leads, followed one entry at a time as the kernel does.
struct Walk {
    /// With symlinks resolved, as far as the folder exists.
    real: PathBuf,
    /// Every entry on the way, symlinks included.
    passed: Vec<Identity>,
}

fn walk(folder: &Path) -> Walk {
    const MOST_LINKS: usize = 40;
    let parts = |path: &Path| path.components().rev().map(|part| part.as_os_str().to_owned()).collect::<Vec<_>>();
    // The next one is at the end.
    let mut left = parts(folder);
    let (mut real, mut passed, mut links) = (PathBuf::from("/"), Vec::new(), 0);
    while let Some(part) = left.pop() {
        if part == ".." {
            real.pop();
            continue;
        }
        // A symlink's target may begin at the root, and then this does too.
        let entry = real.join(&part);
        let stat = Stat::at(CWD, &entry).ok();
        // The root is on every way, and is never renamed.
        passed.extend(stat.filter(|_| part != "/").map(|stat| (stat.stamp.dev, stat.stamp.ino)));
        let link = stat.filter(|stat| stat.kind == FileType::Symlink && links < MOST_LINKS);
        if let Some(target) = link.and_then(|_| std::fs::read_link(&entry).ok()) {
            links += 1;
            left.extend(parts(&target));
            continue;
        }
        real = entry;
        if !stat.is_some_and(|stat| stat.is_folder()) {
            real.extend(left.into_iter().rev());
            break;
        }
    }
    Walk { real, passed }
}

struct Move<'a> {
    given: &'a (PathBuf, PathBuf),
    planned: Planned,
    /// Where the entry is by now, and what it is.
    now: PathBuf,
    stamp: FileStamp,
}

impl Move<'_> {
    fn is_there(&self) -> bool {
        FileStamp::of(&self.now) == Some(self.stamp)
    }

    fn moved_to(&mut self, to: PathBuf) {
        // A rename changes the change time, which stands in for the birth time on some file systems.
        if let Some(now) = FileStamp::of(&to).filter(|now| (now.dev, now.ino) == (self.stamp.dev, self.stamp.ino)) {
            self.stamp = now;
        }
        self.now = to;
    }
}

struct Renames<'a, 'r> {
    rename: &'a mut Rename<'r>,
    moves: Vec<Move<'a>>,
    /// Every rename that was made: which move it was for, from where, and to where.
    steps: Vec<(usize, PathBuf, PathBuf)>,
}

impl Renames<'_, '_> {
    /// Each rename waits until its new name is free. Only a circle needs a hidden name, and only one at a time, so
    /// little is left out of sight if scout is killed.
    fn in_order(&mut self) -> std::result::Result<(), String> {
        let from = |m: &Move| m.planned.from.clone();
        let heir: HashMap<PathBuf, usize> = self.moves.iter().enumerate().map(|(i, m)| (m.planned.to.clone(), i)).collect();
        let mut taken: HashSet<PathBuf> = self.moves.iter().map(from).collect();
        let mut left = vec![true; self.moves.len()];
        let mut ready: Vec<usize> = (0..self.moves.len()).rev().filter(|&i| !taken.contains(&self.moves[i].planned.to)).collect();
        let mut first_left = 0;
        loop {
            while let Some(i) = ready.pop() {
                let (from, to) = self.moves[i].given;
                let what = format!("{} → {}", base_name(from), base_name(to));
                self.step(i, self.moves[i].planned.to.clone(), &what)?;
                left[i] = false;
                let from = &self.moves[i].planned.from;
                if taken.remove(from) {
                    ready.extend(heir.get(from));
                }
            }
            while left.get(first_left) == Some(&false) {
                first_left += 1;
            }
            let Some(waiting) = self.moves.get(first_left) else { return Ok(()) };
            let (from, what) = (waiting.planned.from.clone(), base_name(&waiting.given.0));
            let hidden = from.with_file_name(sys::hidden_name(from.file_name().unwrap_or_default(), "rename"));
            self.step(first_left, hidden, &what)?;
            taken.remove(&from);
            ready.extend(heir.get(&from));
        }
    }

    fn step(&mut self, index: usize, to: PathBuf, what: &str) -> std::result::Result<(), String> {
        let moving = &mut self.moves[index];
        if !moving.is_there() {
            return Err(changed(&moving.given.0));
        }
        (self.rename)(&moving.now, &to).map_err(|error| format!("{what}: {}", os_message(&error)))?;
        self.steps.push((index, moving.now.clone(), to.clone()));
        moving.moved_to(to);
        Ok(())
    }

    /// Takes back the last step first.
    fn put_back(&mut self) {
        while let Some((index, from, to)) = self.steps.pop() {
            let moving = &mut self.moves[index];
            // It isn't there if a later step of its own couldn't be taken back, or if another file has taken its place.
            if moving.now == to && moving.is_there() && (self.rename)(&to, &from).is_ok() {
                moving.moved_to(from);
            }
        }
    }

    /// The entries that aren't where they were, as pairs for marks and undo to follow, and what to say about them.
    fn not_put_back(&self) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
        let (mut follow, mut said) = (Vec::new(), Vec::new());
        for moved in self.moves.iter().filter(|m| m.now != m.planned.from) {
            let (from, to) = moved.given;
            let hidden = || from.with_file_name(moved.now.file_name().unwrap_or_default());
            let place = if moved.now == moved.planned.to { to.clone() } else { hidden() };
            let (was, is) = (from.display(), place.display());
            if moved.is_there() {
                said.push(format!("{RECOVERY_NEEDED}{was} is now at {is}"));
                follow.push((from.clone(), place));
            } else {
                said.push(format!("{RECOVERY_NEEDED}{was} was moved to {is} and has changed there since"));
            }
        }
        (follow, said)
    }
}

/// Creates a file or a folder, and its missing parents. Fails with `AlreadyExists` for anything already
/// there, a dangling symlink included. A failure leaves no new parents behind.
pub fn create(path: &Path, folder: bool) -> io::Result<()> {
    if path.symlink_metadata().is_ok() {
        return Err(Errno::EXIST.into());
    }
    let parents = path.parent().map_or(Ok(Vec::new()), make_folders)?;
    let created = if folder {
        DirBuilder::new().create(path)
    } else {
        OpenOptions::new().write(true).create_new(true).open(path).map(drop)
    };
    created.inspect_err(|_| remove_empty(&parents))
}

/// Creates a folder and its missing parents. Returns the ones it made, topmost first.
pub(super) fn make_folders(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let missing: Vec<&Path> =
        folder.ancestors().take_while(|f| !f.as_os_str().is_empty() && f.symlink_metadata().is_err()).collect();
    let mut made = Vec::new();
    for folder in missing.into_iter().rev() {
        match DirBuilder::new().create(folder) {
            Ok(()) => made.push(folder.to_owned()),
            // Another program was faster.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && folder.is_dir() => {}
            Err(error) => {
                remove_empty(&made);
                return Err(error);
            }
        }
    }
    Ok(made)
}

/// Takes back what [`make_folders`] made. One that somebody has put something into stays.
pub(super) fn remove_empty(made: &[PathBuf]) {
    for folder in made.iter().rev() {
        if std::fs::remove_dir(folder).is_err() {
            break;
        }
    }
}
