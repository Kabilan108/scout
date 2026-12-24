//! Paths marked for a bulk operation, across folders and tabs. Owner: C2.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    paths: BTreeSet<PathBuf>,
}

impl Marks {
    pub fn contains(&self, path: &Path) -> bool {
        self.paths.contains(path)
    }
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
    pub fn len(&self) -> usize {
        self.paths.len()
    }
    /// In the order the user sees: the order files are pasted, renamed and passed to actions.
    pub fn paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<_> = self.paths.iter().cloned().collect();
        paths.sort_by_cached_key(|path| crate::listing::natural_key(path.as_os_str()));
        paths
    }
    pub fn set(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.paths = paths.into_iter().collect();
    }
    /// In no particular order.
    pub fn iter(&self) -> impl Iterator<Item = &Path> {
        self.paths.iter().map(PathBuf::as_path)
    }
    pub fn toggle(&mut self, path: &Path) {
        if !self.paths.remove(path) {
            self.paths.insert(path.into());
        }
    }
    pub fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.paths.extend(paths);
    }
    pub fn remove(&mut self, path: &Path) {
        self.paths.remove(path);
    }
    pub fn clear(&mut self) {
        self.paths.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn listed_in_natural_order() {
        let mut marks = Marks::default();
        marks.add(["/b/file10", "/b/file2", "/a/z", "/b/File3"].map(PathBuf::from));
        marks.toggle(Path::new("/a/z"));
        marks.toggle(Path::new("/c"));
        let odd = PathBuf::from(OsStr::from_bytes(b"/b/\xff"));
        marks.toggle(&odd);
        assert_eq!(
            marks.paths(),
            ["/b/file2", "/b/File3", "/b/file10"].map(PathBuf::from).into_iter().chain([odd, "/c".into()]).collect::<Vec<_>>()
        );
        marks.remove(Path::new("/c"));
        assert_eq!((marks.len(), marks.contains(Path::new("/c"))), (4, false));
        marks.clear();
        assert!(marks.is_empty());
    }
}
