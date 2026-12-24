//! Walks a tree breadth first for `Ctrl-f`. Owner: C2. Qt source: finder.cpp.

use std::path::{Path, PathBuf};

use crate::Cancel;

pub const LIMIT: usize = 300_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Relative to the root.
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Blocks; run it on a worker. Hands over batches as it goes. Returns whether `limit` cut it short.
pub fn walk(
    _root: &Path,
    _include_hidden: bool,
    _limit: usize,
    _cancel: &Cancel,
    _batch: &dyn Fn(Vec<Found>),
) -> bool {
    todo!("C2")
}

/// Folders never searched, such as .git and /proc.
pub fn skips(_folder: &Path) -> bool {
    todo!("C2")
}
