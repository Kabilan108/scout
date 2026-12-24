//! Reading, sorting and watching folders. Owner: C2. Qt source: dirmodel.cpp.

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use crate::Cancel;
use crate::entry::FileEntry;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Modified,
    Extension,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewOptions {
    pub sort: SortKey,
    pub reverse: bool,
    pub dirs_first: bool,
    pub show_hidden: bool,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            sort: SortKey::Name,
            reverse: false,
            dirs_first: true,
            show_hidden: false,
        }
    }
}

pub fn natural_compare(_a: &OsStr, _b: &OsStr) -> Ordering {
    todo!("C2")
}

pub fn list_directory(_path: &Path) -> io::Result<Vec<FileEntry>> {
    todo!("C2")
}

pub fn sort_entries(_entries: &mut [FileEntry], _options: ViewOptions) {
    todo!("C2")
}

/// Size of everything below `path`, not following links. `progress` gets the running total.
pub fn count_tree(_path: &Path, _cancel: &Cancel, _progress: &dyn Fn(u64)) -> u64 {
    todo!("C2")
}

/// Watches a changing set of folders and calls back, debounced, with the ones that changed.
/// The callback runs on the watcher's thread.
pub struct FolderWatcher {}

impl FolderWatcher {
    pub fn new(_changed: impl Fn(Vec<PathBuf>) + Send + 'static) -> io::Result<Self> {
        todo!("C2")
    }
    /// Replaces the watched set. Folders that can't be watched are skipped.
    pub fn watch(&mut self, _folders: &[PathBuf]) {
        todo!("C2")
    }
}
