//! Files on the clipboard, in the formats Nautilus and Dolphin use. Owner: C4. Qt source: clipboard.cpp.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

pub const URI_LIST: &str = "text/uri-list";
pub const GNOME_COPIED: &str = "x-special/gnome-copied-files";
pub const KDE_CUT: &str = "application/x-kde-cutselection";
/// Offer it as "text/plain;charset=utf-8" too, as Qt does on Wayland.
pub const PLAIN: &str = "text/plain";
const PLAIN_UTF8: &str = "text/plain;charset=utf-8";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardFiles {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

impl ClipboardFiles {
    /// `(MIME type, bytes)`, byte for byte what the Qt build offers for valid UTF-8 names.
    pub fn encode(&self) -> Vec<(&'static str, Vec<u8>)> {
        let mut uris = String::new();
        let mut gnome = String::from(if self.cut { "cut" } else { "copy" });
        let mut plain = Vec::new();
        for (i, path) in self.paths.iter().enumerate() {
            let url = file_url(path);
            uris.push_str(&url);
            uris.push_str("\r\n");
            gnome.push('\n');
            gnome.push_str(&url);
            if i > 0 {
                plain.push(b'\n');
            }
            plain.extend_from_slice(path.as_os_str().as_bytes());
        }
        let mut formats = vec![(URI_LIST, uris.into_bytes()), (GNOME_COPIED, gnome.into_bytes())];
        if self.cut {
            formats.push((KDE_CUT, b"1".to_vec()));
        }
        formats.push((PLAIN, plain));
        formats
    }

    /// `read` fetches one format, or `None` when it isn't offered. Only the format that names the
    /// files can say they were cut, and plain text can't: a move nobody asked for loses files.
    /// Looks on the disk: plain text counts only when every line is an existing path.
    pub fn decode(read: &mut dyn FnMut(&str) -> Option<Vec<u8>>) -> Option<Self> {
        if let Some(gnome) = read(GNOME_COPIED) {
            let mut lines = gnome.split(|&b| b == b'\n').map(<[u8]>::trim_ascii);
            let cut = lines.next() == Some(b"cut");
            let paths: Vec<_> = lines.filter_map(path_from_url_bytes).collect();
            if !paths.is_empty() {
                return Some(Self { paths, cut });
            }
        }
        let uris = read(URI_LIST);
        if let Some(uris) = &uris {
            let lines = uris.split(|&b| b == b'\n').map(<[u8]>::trim_ascii);
            let paths: Vec<_> = lines.filter_map(path_from_url_bytes).collect();
            if !paths.is_empty() {
                return Some(Self { paths, cut: read(KDE_CUT).as_deref() == Some(b"1") });
            }
        }
        // Some programs offer bare paths as text/uri-list, and Qt reads that as text when there is no other.
        let text = read(PLAIN).or_else(|| read(PLAIN_UTF8)).or(uris)?;
        let paths: Option<Vec<_>> = text.split(|&b| b == b'\n').filter(|line| !line.is_empty()).map(existing_path).collect();
        paths.filter(|paths| !paths.is_empty()).map(|paths| Self { paths, cut: false })
    }
}

/// The path a line of plain text names, if it is there.
fn existing_path(line: &[u8]) -> Option<PathBuf> {
    let line = std::str::from_utf8(line).map_or_else(|_| line.trim_ascii(), |text| text.trim().as_bytes());
    let path = if line.starts_with(b"file://") {
        path_from_url_bytes(line)?
    } else {
        Some(line).filter(|line| line.starts_with(b"/")).map(|line| PathBuf::from(OsString::from_vec(line.to_vec())))?
    };
    path.exists().then_some(path)
}

/// "file:///a%20b". Keeps the bytes of names that aren't valid UTF-8.
pub fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    path.as_os_str().as_bytes().iter().for_each(|&b| push_url_byte(&mut url, b));
    url
}

pub(crate) fn push_url_byte(url: &mut String, byte: u8) {
    if byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&byte) {
        url.push(char::from(byte));
    } else {
        url.push_str(&format!("%{byte:02X}"));
    }
}

/// `None` for anything but the URL of a possible file on this machine.
pub fn path_from_url(url: &str) -> Option<PathBuf> {
    path_from_url_bytes(url.as_bytes())
}

fn path_from_url_bytes(url: &[u8]) -> Option<PathBuf> {
    let (scheme, rest) = url.split_at_checked(5)?;
    if !scheme.eq_ignore_ascii_case(b"file:") {
        return None;
    }
    let path = match rest.strip_prefix(b"//") {
        Some(rest) => {
            let (host, path) = rest.split_at(rest.iter().position(|&b| b == b'/')?);
            (host.is_empty() || host.eq_ignore_ascii_case(b"localhost")).then_some(path)?
        }
        None => rest,
    };
    let path = path.split(|b| b"?#".contains(b)).next()?;
    if !path.starts_with(b"/") {
        return None;
    }
    let digit = |at: usize| path.get(at).and_then(|&b| char::from(b).to_digit(16));
    let mut out = Vec::with_capacity(path.len());
    let mut i = 0;
    while i < path.len() {
        match (path[i], digit(i + 1), digit(i + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                i += 3;
            }
            (byte, ..) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    // No file name has one, and C would cut the path short there.
    (!out.contains(&0)).then(|| OsString::from_vec(out).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn round_trip(files: &ClipboardFiles, keep: &[&str]) -> Option<ClipboardFiles> {
        let offered: HashMap<_, _> = files.encode().into_iter().filter(|(format, _)| keep.contains(format)).collect();
        ClipboardFiles::decode(&mut |format| offered.get(format).cloned())
    }

    #[test]
    fn files_are_encoded_for_nautilus_and_dolphin() {
        let files = ClipboardFiles { paths: vec!["/tmp/a b".into(), "/tmp/c".into()], cut: true };
        let formats: HashMap<_, _> = files.encode().into_iter().collect();
        assert_eq!(formats[URI_LIST].split(|&b| b == b'\n').filter(|l| !l.is_empty()).count(), 2);
        assert!(formats[GNOME_COPIED].starts_with(b"cut\nfile:///tmp/a%20b"));
        assert_eq!(round_trip(&files, &[GNOME_COPIED]), Some(files.clone()));
        assert_eq!(round_trip(&files, &[URI_LIST, KDE_CUT]), Some(files.clone()));
        assert_eq!(round_trip(&files, &[URI_LIST]).unwrap(), ClipboardFiles { cut: false, ..files.clone() });
        // Plain text names only files that are there.
        assert_eq!(round_trip(&files, &[PLAIN]), None);
        let folder = tempfile::tempdir().unwrap();
        let paths: Vec<_> = ["a b", "c"].map(|name| folder.path().join(name)).to_vec();
        paths.iter().for_each(|p| std::fs::write(p, "x").unwrap());
        let files = ClipboardFiles { paths, cut: true };
        assert_eq!(round_trip(&files, &[PLAIN]), Some(ClipboardFiles { cut: false, ..files }));
    }

    #[test]
    fn only_the_format_that_names_the_files_can_cut_them() {
        let decode = |offered: &[(&str, &str)]| {
            let find = |format: &str| offered.iter().find(|(name, _)| *name == format);
            ClipboardFiles::decode(&mut |format| find(format).map(|(_, bytes)| bytes.as_bytes().to_vec())).unwrap()
        };
        let web = "https://x.example/a\r\n";
        for offered in [
            &[(GNOME_COPIED, "cut"), (PLAIN, "/")][..],
            &[(GNOME_COPIED, "cut\nhttps://x.example/a"), (PLAIN, "/")],
            &[(URI_LIST, web), (KDE_CUT, "1"), (PLAIN, "/")],
            &[(GNOME_COPIED, "cut"), (URI_LIST, web), (KDE_CUT, "1"), (PLAIN, "/")],
            &[(URI_LIST, "/\r\n"), (KDE_CUT, "1")],
        ] {
            assert_eq!(decode(offered), ClipboardFiles { paths: vec!["/".into()], cut: false }, "{offered:?}");
        }
        assert!(!decode(&[(GNOME_COPIED, "cut"), (URI_LIST, "file:///a")]).cut);
        assert!(decode(&[(GNOME_COPIED, "copy"), (URI_LIST, "file:///a"), (KDE_CUT, "1")]).cut);
    }

    #[test]
    fn names_that_are_not_utf8_survive_every_format() {
        let folder = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> =
            [&b"caf\xe9 %41"[..], b"\xff\xfe#?"].map(|name| folder.path().join(std::ffi::OsStr::from_bytes(name))).to_vec();
        paths.iter().for_each(|p| std::fs::write(p, "x").unwrap());
        for cut in [false, true] {
            let files = ClipboardFiles { paths: paths.clone(), cut };
            assert_eq!(round_trip(&files, &[GNOME_COPIED]), Some(files.clone()));
            assert_eq!(round_trip(&files, &[URI_LIST, KDE_CUT]), Some(files.clone()));
            assert_eq!(round_trip(&files, &[PLAIN]).unwrap().paths, paths);
        }
    }

    #[test]
    fn text_from_wayland_is_read_as_paths() {
        let mut read = |format: &str| (format == PLAIN_UTF8).then(|| b"/\n".to_vec());
        assert_eq!(ClipboardFiles::decode(&mut read), Some(ClipboardFiles { paths: vec!["/".into()], cut: false }));
    }

    #[test]
    fn only_urls_of_files_here_have_a_path() {
        let path = |url| path_from_url(url).map(|p| p.into_os_string().into_vec());
        assert_eq!(path("file:///a%20b?x#y").unwrap(), b"/a b");
        assert_eq!(path("FILE:/a").unwrap(), b"/a");
        assert_eq!(path("file://LocalHost/a").unwrap(), b"/a");
        assert_eq!(path("file:///100%/%zz%+f%e9%4").unwrap(), b"/100%/%zz%+f\xe9%4");
        for url in [
            "",
            "file:",
            "file://",
            "file:a",
            "file://other/a",
            "file://localhostess/a",
            "https://a/b",
            "/a",
            "f\u{e9}le:/a",
            "file:///a%00",
            "file:///a%00/b",
        ] {
            assert_eq!(path(url), None, "{url}");
        }
    }
}
