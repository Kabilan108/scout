//! Renames that never replace anything, and creating new entries.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{DirBuilder, OpenOptions};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, CWD, Mode, OFlags, RenameFlags, linkat, mkdirat, openat, renameat, renameat_with, unlinkat};
use rustix::io::{Errno, Result};

use super::run::{Run, Step};
use super::sys::{self, Place, Stat};
use super::{base_name, unique_destination};
use crate::os_message;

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

/// Renames every pair, also when they swap names or pass them on in a circle. Never replaces a path that isn't
/// itself being renamed away. Returns the applied pairs and the problems. After a problem, everything is as before.
pub fn rename_all(renames: &[(PathBuf, PathBuf)]) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    // Where the paths lead, since a folder can be named in several ways.
    let real: Vec<(PathBuf, PathBuf)> =
        renames.iter().map(|(from, to)| (sys::resolved_entry(from), sys::resolved_entry(to))).collect();
    if let Err(problem) = check(renames, &real) {
        return (Vec::new(), vec![problem]);
    }
    let (given, moves): (Vec<_>, Vec<_>) = renames.iter().zip(&real).filter(|(_, (from, to))| from != to).unzip();
    let mut steps = Vec::new();
    match rename_in_order(&moves, &mut steps) {
        Ok(()) => (given.into_iter().cloned().collect(), Vec::new()),
        Err(problem) => (Vec::new(), [vec![problem], put_back(&moves, &steps)].concat()),
    }
}

/// One rename that was made, for `moves[index]`.
pub(super) struct Renamed {
    index: usize,
    pub from: PathBuf,
    pub to: PathBuf,
    entry: Stat,
}

/// Takes back the last step first. Returns where the entries are for which that didn't work.
pub(super) fn put_back(moves: &[&(PathBuf, PathBuf)], steps: &[Renamed]) -> Vec<String> {
    let mut places: Vec<&Path> = moves.iter().map(|(from, _)| from.as_path()).collect();
    steps.iter().for_each(|step| places[step.index] = &step.to);
    for step in steps.iter().rev() {
        // It isn't there if a later step couldn't be taken back, or if somebody has put another file in its place.
        let is_there = Stat::at(CWD, &step.to).is_ok_and(|now| now.is_still(&step.entry));
        if is_there && rename_no_replace(&step.to, &step.from).is_ok() {
            places[step.index] = &step.from;
        }
    }
    let left = moves.iter().zip(places).filter(|((from, _), place)| from != place);
    left.map(|((from, _), place)| format!("{} was left as {}", base_name(from), base_name(place))).collect()
}

fn check(renames: &[(PathBuf, PathBuf)], real: &[(PathBuf, PathBuf)]) -> std::result::Result<(), String> {
    let sources: HashSet<&Path> = real.iter().map(|(from, _)| from.as_path()).collect();
    let moving = renames.iter().zip(real).filter(|(_, (from, to))| from != to);
    let moving: HashMap<&Path, &Path> = moving.map(|((from, _), (real, _))| (real.as_path(), from.as_path())).collect();
    let mut passed = HashSet::new();
    let mut targets = HashSet::new();
    let mut seen = HashSet::new();
    for ((from, to), (real, real_to)) in renames.iter().zip(real) {
        if let Err(error) = from.symlink_metadata() {
            return Err(format!("{}: {}", base_name(from), os_message(&error)));
        }
        if !targets.insert(real_to) {
            return Err(format!("two entries would be named {}", base_name(to)));
        }
        if !sources.contains(real_to.as_path()) && to.symlink_metadata().is_ok() {
            return Err(format!("{} already exists", base_name(to)));
        }
        // Paths through a folder stop working once it is renamed.
        let around = |path: &Path| path.ancestors().skip(1).find_map(|folder| moving.get(folder).copied());
        if real != real_to
            && let Some(folder) = around(real)
                .or_else(|| around(real_to))
                .or_else(|| [from, to].into_iter().find_map(|path| renamed_on_the_way(path, &moving, &mut passed)))
        {
            return Err(format!("{} is inside {}, which is being renamed too", base_name(from), base_name(folder)));
        }
        if !seen.insert(real) {
            return Err(format!("{} is listed twice", base_name(from)));
        }
    }
    Ok(())
}

/// The first of the `moving` entries that `path` leads through, symlinks and what they lead through included. Marks and
/// undo would follow such a path to other files afterwards. `passed` holds the entries that are known to stay.
fn renamed_on_the_way<'a>(path: &Path, moving: &HashMap<&Path, &'a Path>, passed: &mut HashSet<PathBuf>) -> Option<&'a Path> {
    let mut left: Vec<PathBuf> = path.parent().map(Path::to_owned).into_iter().collect();
    while let Some(folder) = left.pop() {
        for above in folder.ancestors().filter(|above| above.file_name().is_some()) {
            let entry = sys::resolved_entry(above);
            if let Some(renamed) = moving.get(entry.as_path()) {
                return Some(renamed);
            }
            if passed.insert(entry.clone())
                && let Some((target, beside)) = std::fs::read_link(&entry).ok().zip(entry.parent())
            {
                left.push(beside.join(target));
            }
        }
    }
    None
}

/// Each rename waits until its new name is free. Only a circle needs a hidden name, and only one at a time, so
/// little is left out of sight if scout is killed. `steps` gets every rename that was made.
pub(super) fn rename_in_order(moves: &[&(PathBuf, PathBuf)], steps: &mut Vec<Renamed>) -> std::result::Result<(), String> {
    let mut rename = |index: usize, from: &Path, to: &Path| -> io::Result<()> {
        let entry = Stat::at(CWD, from)?;
        rename_no_replace(from, to)?;
        steps.push(Renamed { index, from: from.to_owned(), to: to.to_owned(), entry });
        Ok(())
    };
    let heir: HashMap<&Path, usize> = moves.iter().enumerate().map(|(i, (_, to))| (to.as_path(), i)).collect();
    let mut taken: HashSet<&Path> = moves.iter().map(|(from, _)| from.as_path()).collect();
    let mut left: Vec<bool> = vec![true; moves.len()];
    // Where an entry of a circle waits meanwhile.
    let mut hidden: Option<(usize, PathBuf)> = None;
    let mut ready: Vec<usize> = (0..moves.len()).rev().filter(|&i| !taken.contains(moves[i].1.as_path())).collect();
    let mut first_left = 0;
    loop {
        while let Some(i) = ready.pop() {
            let (from, to) = moves[i];
            let now = hidden.take_if(|(waiting, _)| *waiting == i).map(|(_, path)| path);
            rename(i, now.as_deref().unwrap_or(from), to)
                .map_err(|e| format!("{} → {}: {}", base_name(from), base_name(to), os_message(&e)))?;
            left[i] = false;
            if taken.remove(from.as_path()) {
                ready.extend(heir.get(from.as_path()));
            }
        }
        while left.get(first_left) == Some(&false) {
            first_left += 1;
        }
        let Some((from, _)) = moves.get(first_left) else { return Ok(()) };
        let name = from.file_name().zip(from.parent());
        let temp = name.and_then(|(name, folder)| unique_destination(folder, &sys::hidden_name(name, "rename")));
        let made = temp.ok_or(Errno::EXIST.into()).and_then(|temp| rename(first_left, from, &temp).map(|()| temp));
        hidden = Some((first_left, made.map_err(|e| format!("{}: {}", base_name(from), os_message(&e)))?));
        taken.remove(from.as_path());
        ready.extend(heir.get(from.as_path()));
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
