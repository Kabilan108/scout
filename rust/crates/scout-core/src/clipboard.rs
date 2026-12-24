//! Files on the clipboard, in the formats Nautilus and Dolphin use. Owner: C4. Qt source: clipboard.cpp.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

pub const URI_LIST: &str = "text/uri-list";
pub const GNOME_COPIED: &str = "x-special/gnome-copied-files";
pub const KDE_CUT: &str = "application/x-kde-cutselection";
/// Offer it as "text/plain;charset=utf-8" too, as Qt does on Wayland.
pub const PLAIN: &str = "text/plain";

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
pub fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&b) {
            url.push(char::from(b));
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    url
}
/// `None` for anything but a file URL on this machine.
pub fn path_from_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file:")?;
    let path = match rest.strip_prefix("//") {
        Some(rest) => rest.strip_prefix("localhost").unwrap_or(rest),
        None => rest,
    };
    let path = path.split(['?', '#']).next()?;
    if !path.starts_with('/') {
        return None;
    }
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| path.get(i + 1..i + 3)).flatten();
        if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(OsString::from_vec(out).into())
}
