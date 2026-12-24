//! Renames that never replace anything, and creating new entries.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{DirBuilder, OpenOptions};
use std::io;
use std::os::fd::AsFd;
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
    } else {
        match linkat(&from_folder, from, &to_folder, to, AtFlags::empty()) {
            Ok(()) => {
                return unlinkat(&from_folder, from, AtFlags::empty()).inspect_err(|_| sys::remove_ours(&to_folder, to, &source));
            }
            Err(Errno::EXIST) => return Err(Errno::EXIST),
            // No hard links here either.
            Err(_) => {
                let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
                openat(&to_folder, to, flags, Mode::RUSR | Mode::WUSR)?;
            }
        }
    }
    let reserved = Stat::at(&to_folder, to)?;
    if !source.is_folder() && reserved.size > 0 {
        return Err(Errno::EXIST);
    }
    renameat(from_folder, from, &to_folder, to).inspect_err(|_| sys::remove_ours(&to_folder, to, &reserved))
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

/// Renames every pair, staging so that swaps and cycles work. Never replaces a path that isn't
/// itself being renamed away. Returns the applied pairs and the problems.
pub fn rename_all(renames: &[(PathBuf, PathBuf)]) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    match staged(renames) {
        Ok(staged) => finish(staged),
        Err(errors) => (Vec::new(), errors),
    }
}

struct Staged<'a> {
    from: &'a Path,
    temp: PathBuf,
    to: &'a Path,
}

/// Moves everything out of the way, or puts it all back.
fn staged(renames: &[(PathBuf, PathBuf)]) -> std::result::Result<Vec<Staged<'_>>, Vec<String>> {
    let sources: HashSet<&Path> = renames.iter().map(|(from, _)| from.as_path()).collect();
    let moving: HashSet<&Path> = renames.iter().filter(|(from, to)| from != to).map(|(from, _)| from.as_path()).collect();
    let mut targets = HashSet::new();
    for (from, to) in renames {
        if let Err(error) = from.symlink_metadata() {
            return Err(vec![format!("{}: {}", base_name(from), os_message(&error))]);
        }
        if !targets.insert(to.as_path()) {
            return Err(vec![format!("two entries would be named {}", base_name(to))]);
        }
        if !sources.contains(to.as_path()) && to.symlink_metadata().is_ok() {
            return Err(vec![format!("{} already exists", base_name(to))]);
        }
        // Its staged name would stop working once the folder around it is renamed.
        if from != to
            && let Some(folder) = from.ancestors().skip(1).find(|folder| moving.contains(folder))
        {
            return Err(vec![format!("{} is inside {}, which is being renamed too", base_name(from), base_name(folder))]);
        }
    }

    let mut staged: Vec<Staged<'_>> = Vec::new();
    for (from, to) in renames.iter().filter(|(from, to)| from != to) {
        let temp = from.file_name().zip(from.parent());
        let temp = temp.and_then(|(name, folder)| unique_destination(folder, &sys::hidden_name(name, "rename")));
        let result = match &temp {
            Some(temp) => rename_no_replace(from, temp),
            None => Err(Errno::EXIST.into()),
        };
        match (result, temp) {
            (Ok(()), Some(temp)) => staged.push(Staged { from, temp, to }),
            (result, _) => {
                let problem = result.err().map(|e| os_message(&e)).unwrap_or_default();
                let mut errors = vec![format!("{}: {problem}", base_name(from))];
                errors.extend(staged.iter().rev().filter_map(put_back));
                return Err(errors);
            }
        }
    }
    Ok(staged)
}

fn finish(staged: Vec<Staged<'_>>) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    let mut done = Vec::new();
    let mut errors = Vec::new();
    for item in staged {
        match rename_no_replace(&item.temp, item.to) {
            Ok(()) => done.push((item.from.to_owned(), item.to.to_owned())),
            Err(error) => {
                errors.push(format!("{} → {}: {}", base_name(item.from), base_name(item.to), os_message(&error)));
                errors.extend(put_back(&item));
            }
        }
    }
    (done, errors)
}

fn put_back(item: &Staged<'_>) -> Option<String> {
    let failed = rename_no_replace(&item.temp, item.from).is_err();
    failed.then(|| format!("{} was left as {}", base_name(item.from), base_name(&item.temp)))
}

/// Creates a file or a folder, and its missing parents. Fails with `AlreadyExists` for anything already
/// there, a dangling symlink included.
pub fn create(path: &Path, folder: bool) -> io::Result<()> {
    if path.symlink_metadata().is_ok() {
        return Err(Errno::EXIST.into());
    }
    path.parent().map_or(Ok(Vec::new()), make_folders)?;
    if folder { DirBuilder::new().create(path) } else { OpenOptions::new().write(true).create_new(true).open(path).map(drop) }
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
