//! One listed file, and how it is described. Owner: C2. Qt source: dirmodel.cpp.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileEntry {
    pub name: OsString,
    pub path: PathBuf,
    /// True for symlinks to folders too.
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_broken_link: bool,
    pub is_executable: bool,
    /// Of the link's target, for symlinks.
    pub is_regular: bool,
    pub size: u64,
    /// Seconds since the epoch.
    pub mtime: i64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub link_target: Option<PathBuf>,
}

impl FileEntry {
    pub fn is_hidden(&self) -> bool {
        self.name.as_encoded_bytes().starts_with(b".")
    }
    pub fn stat(_path: &Path) -> io::Result<Self> {
        todo!("C2")
    }
}

/// Device, inode and birth time. Inode numbers alone get reused right away.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileStamp {
    pub dev: u64,
    pub ino: u64,
    pub born_ns: i64,
}

impl FileStamp {
    /// Doesn't follow symlinks. `None` when nothing is there.
    pub fn of(_path: &Path) -> Option<Self> {
        todo!("C1")
    }
}

pub fn human_size(_bytes: u64) -> String {
    todo!("C2")
}

/// "drwxr-xr-x"
pub fn permission_string(_mode: u32) -> String {
    todo!("C2")
}
