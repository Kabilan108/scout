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

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "K", "M", "G", "T", "P"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < 5 {
        value /= 1024.0;
        unit += 1;
    }
    match unit {
        0 => format!("{bytes} B"),
        // `{:.1}` alone would round 1.25 to 1.2.
        _ if value < 10.0 => format!("{:.1} {}", (value * 10.0).round() / 10.0, UNITS[unit]),
        _ => format!("{} {}", value.round(), UNITS[unit]),
    }
}

/// What the columns, the finder and the info card color and label a file as. Qt source: columnview.cpp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Folder,
    BrokenLink,
    Image,
    Video,
    Audio,
    Archive,
    Document,
    Code,
    Executable,
    Other,
}

impl EntryKind {
    /// C2 adds or renames variants to match columnview.cpp's kinds, and says so in the report.
    pub fn of(_entry: &FileEntry) -> Self {
        todo!("C2")
    }
}

/// Seconds since the epoch, following symlinks. `None` where the file system doesn't record it.
pub fn birth_time(_path: &Path) -> Option<i64> {
    todo!("C2")
}

/// User and group names, or the numbers for unknown ones.
pub fn owner_group(_uid: u32, _gid: u32) -> (String, String) {
    todo!("C2")
}

/// "drwxr-xr-x"
pub fn permission_string(_mode: u32) -> String {
    todo!("C2")
}
