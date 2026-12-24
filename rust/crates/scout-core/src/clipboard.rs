//! Files on the clipboard, in the formats Nautilus and Dolphin use. Owner: C4. Qt source: clipboard.cpp.

use std::path::{Path, PathBuf};

pub const URI_LIST: &str = "text/uri-list";
pub const GNOME_COPIED: &str = "x-special/gnome-copied-files";
pub const KDE_CUT: &str = "application/x-kde-cutselection";
pub const PLAIN: &str = "text/plain;charset=utf-8";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardFiles {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

impl ClipboardFiles {
    /// `(MIME type, bytes)`, byte for byte what the Qt build offers for valid UTF-8 names.
    pub fn encode(&self) -> Vec<(&'static str, Vec<u8>)> {
        todo!("C4")
    }
    /// `read` fetches one format, or `None` when it isn't offered.
    pub fn decode(_read: &mut dyn FnMut(&str) -> Option<Vec<u8>>) -> Option<Self> {
        todo!("C4")
    }
}

/// "file:///a%20b". Keeps the bytes of names that aren't valid UTF-8.
pub fn file_url(_path: &Path) -> String {
    todo!("C4")
}
pub fn path_from_url(_url: &str) -> Option<PathBuf> {
    todo!("C4")
}
