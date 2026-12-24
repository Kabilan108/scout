//! Walks a tree breadth first for `Ctrl-f`. Owner: C2. Qt source: finder.cpp.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, FileType};

use crate::Cancel;
use crate::listing::Trail;

pub const LIMIT: usize = 300_000;

const BATCH_EVERY: Duration = Duration::from_millis(40);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Relative to the root.
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Blocks; run it on a worker. Hands over batches as it goes, and none once cancelled. Returns whether
/// `limit` cut it short. Folders that can't be read are passed over.
pub fn walk(root: &Path, include_hidden: bool, limit: usize, cancel: &Cancel, batch: &dyn Fn(Vec<Found>)) -> bool {
    walk_batched(root, include_hidden, limit, cancel, batch, BATCH_EVERY)
}

fn walk_batched(
    root: &Path,
    include_hidden: bool,
    limit: usize,
    cancel: &Cancel,
    batch: &dyn Fn(Vec<Found>),
    every: Duration,
) -> bool {
    if limit == 0 {
        return true;
    }
    let mut folders = VecDeque::from([(PathBuf::new(), None)]);
    let mut pending = Vec::new();
    let mut count = 0;
    let mut flushed = Instant::now();
    while let Some((relative, above)) = folders.pop_front() {
        if cancel.is_cancelled() {
            return false;
        }
        let Ok((mut folder, trail)) = Trail::open(above.as_ref(), root, &relative) else { continue };
        while let Some(Ok(entry)) = folder.read() {
            if cancel.is_cancelled() {
                return false;
            }
            let name = entry.file_name();
            let bytes = name.to_bytes();
            if matches!(bytes, b"." | b"..") || (!include_hidden && bytes.starts_with(b".")) {
                continue;
            }
            let kind = match entry.file_type() {
                FileType::Unknown => folder
                    .fd()
                    .and_then(|fd| rustix::fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW))
                    .map_or(FileType::Unknown, |stat| FileType::from_raw_mode(stat.st_mode)),
                known => known,
            };
            let path = relative.join(OsStr::from_bytes(bytes));
            if kind.is_dir() {
                if skips(&root.join(&path)) {
                    continue;
                }
                folders.push_back((path.clone(), Some(trail.clone())));
            }
            pending.push(Found { path, is_dir: kind.is_dir() });
            count += 1;
            if count >= limit {
                batch(pending);
                return true;
            }
            if flushed.elapsed() >= every {
                batch(std::mem::take(&mut pending));
                flushed = Instant::now();
            }
        }
    }
    if !pending.is_empty() && !cancel.is_cancelled() {
        batch(pending);
    }
    false
}

/// Folders never searched, such as .git and /proc.
pub fn skips(folder: &Path) -> bool {
    const NAMES: [&str; 16] = [
        ".git",
        ".hg",
        ".svn",
        ".jj",
        "node_modules",
        ".direnv",
        ".venv",
        "__pycache__",
        ".mypy_cache",
        ".ruff_cache",
        ".pytest_cache",
        ".zig-cache",
        ".cache",
        ".npm",
        ".cargo",
        ".rustup",
    ];
    const PLACES: [&str; 6] = ["/proc", "/sys", "/dev", "/run", "/nix/store", "/tmp"];
    let name = folder.file_name().unwrap_or_default();
    NAMES.iter().any(|n| name == *n)
        || name.as_bytes().starts_with(b".Trash")
        || PLACES.iter().any(|p| folder == Path::new(p))
        || folder.ends_with(".local/share/Trash")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn found(root: &Path, include_hidden: bool, limit: usize) -> (Vec<Found>, bool) {
        let all = RefCell::new(Vec::new());
        let truncated = walk(root, include_hidden, limit, &Cancel::default(), &|batch| all.borrow_mut().extend(batch));
        (all.into_inner(), truncated)
    }

    #[test]
    fn walks_breadth_first_past_skipped_folders() {
        let dir = tempfile::tempdir().unwrap();
        let odd = OsStr::from_bytes(b"\xff");
        for folder in ["a/b/c", ".git/objects", ".config", "node_modules/x"] {
            fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        for file in ["top", "a/one", "a/b/two", ".git/HEAD", ".config/scout"] {
            fs::write(dir.path().join(file), "").unwrap();
        }
        fs::write(dir.path().join("a/b/c").join(odd), "").unwrap();
        symlink(".", dir.path().join("loop")).unwrap();

        let (all, truncated) = found(dir.path(), false, LIMIT);
        assert!(!truncated);
        let depths: Vec<usize> = all.iter().map(|f| f.path.components().count()).collect();
        assert!(depths.is_sorted(), "{all:?}");
        let mut paths: Vec<(PathBuf, bool)> = all.into_iter().map(|f| (f.path, f.is_dir)).collect();
        paths.sort();
        let expected = [("a", true), ("a/b", true), ("a/b/c", true)].map(|(p, d)| (PathBuf::from(p), d));
        let files = ["a/b/two", "a/one", "loop", "top"].map(|p| (PathBuf::from(p), false));
        let mut expected: Vec<_> = expected.into_iter().chain(files).chain([(Path::new("a/b/c").join(odd), false)]).collect();
        expected.sort();
        assert_eq!(paths, expected);

        let (hidden, _) = found(dir.path(), true, LIMIT);
        assert!(hidden.iter().any(|f| f.path == Path::new(".config/scout")));
        assert!(!hidden.iter().any(|f| f.path.starts_with(".git") || f.path.starts_with("node_modules")));
    }

    #[test]
    fn stops_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..10 {
            fs::write(dir.path().join(i.to_string()), "").unwrap();
        }
        let (all, truncated) = found(dir.path(), false, 4);
        assert_eq!((all.len(), truncated), (4, true));
        assert_eq!(found(dir.path(), false, 0), (Vec::new(), true));
        let (all, truncated) = found(dir.path(), false, 11);
        assert_eq!((all.len(), truncated), (10, false));
        assert_eq!(found(&dir.path().join("missing"), false, 4), (Vec::new(), false));
    }

    #[test]
    fn stops_in_the_middle_of_a_folder_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..10 {
            fs::write(dir.path().join(i.to_string()), "").unwrap();
        }
        let cancel = Cancel::default();
        let batches = RefCell::new(Vec::new());
        let cancelling = |batch: Vec<Found>| {
            batches.borrow_mut().push(batch.len());
            cancel.cancel();
        };
        assert!(!walk_batched(dir.path(), false, LIMIT, &cancel, &cancelling, Duration::ZERO));
        assert_eq!(batches.into_inner(), [1]);
    }
}
