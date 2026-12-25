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
    if let Err(problem) = check(renames) {
        return (Vec::new(), vec![problem]);
    }
    let moves: Vec<&(PathBuf, PathBuf)> = renames.iter().filter(|(from, to)| from != to).collect();
    let mut steps = Vec::new();
    match rename_in_order(&moves, &mut steps) {
        Ok(()) => (moves.into_iter().cloned().collect(), Vec::new()),
        Err(problem) => {
            let put_back = |(from, to): &(PathBuf, PathBuf)| {
                let failed = rename_no_replace(to, from).is_err();
                failed.then(|| format!("{} was left as {}", base_name(from), base_name(to)))
            };
            (Vec::new(), std::iter::once(problem).chain(steps.iter().rev().filter_map(put_back)).collect())
        }
    }
}

fn check(renames: &[(PathBuf, PathBuf)]) -> std::result::Result<(), String> {
    let sources: HashSet<&Path> = renames.iter().map(|(from, _)| from.as_path()).collect();
    let moving: HashMap<PathBuf, &Path> =
        renames.iter().filter(|(from, to)| from != to).map(|(from, _)| (sys::resolved_entry(from), from.as_path())).collect();
    let mut targets = HashSet::new();
    for (from, to) in renames {
        if let Err(error) = from.symlink_metadata() {
            return Err(format!("{}: {}", base_name(from), os_message(&error)));
        }
        if !targets.insert(to.as_path()) {
            return Err(format!("two entries would be named {}", base_name(to)));
        }
        if !sources.contains(to.as_path()) && to.symlink_metadata().is_ok() {
            return Err(format!("{} already exists", base_name(to)));
        }
        // Its path would stop working once the folder around it is renamed.
        if from != to
            && let Some(folder) = sys::resolved_entry(from).ancestors().skip(1).find_map(|folder| moving.get(folder))
        {
            return Err(format!("{} is inside {}, which is being renamed too", base_name(from), base_name(folder)));
        }
    }
    Ok(())
}

/// Each rename waits until its new name is free. Only a circle needs a hidden name, and only one at a time, so
/// little is left out of sight if scout is killed. `steps` gets every rename that was made.
pub(super) fn rename_in_order(
    moves: &[&(PathBuf, PathBuf)],
    steps: &mut Vec<(PathBuf, PathBuf)>,
) -> std::result::Result<(), String> {
    let mut rename = |from: &Path, to: &Path, problem: &dyn Fn(&str) -> String| match rename_no_replace(from, to) {
        Ok(()) => {
            steps.push((from.to_owned(), to.to_owned()));
            Ok(())
        }
        Err(error) => Err(problem(&os_message(&error))),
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
            rename(now.as_deref().unwrap_or(from), to, &|e| format!("{} → {}: {e}", base_name(from), base_name(to)))?;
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
        let temp = temp.ok_or_else(|| format!("{}: {}", base_name(from), os_message(&Errno::EXIST.into())))?;
        rename(from, &temp, &|e| format!("{}: {e}", base_name(from)))?;
        hidden = Some((first_left, temp));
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
