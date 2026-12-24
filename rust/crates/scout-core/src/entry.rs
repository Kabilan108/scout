//! One listed file, and how it is described. Owner: C2. Qt source: dirmodel.cpp.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use rustix::fd::{AsFd, BorrowedFd};
use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, Stat, StatxFlags};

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

    /// Resolves `.` and `..` by name, before any symlink is followed. A trailing slash asks for the
    /// folder a symlink leads to, and stays in the path and the name.
    pub fn stat(path: &Path) -> io::Result<Self> {
        let asks_for_folder = path.as_os_str().as_bytes().ends_with(b"/");
        let mut path = clean_absolute(path)?;
        let (folder, inside) = match (path.parent(), path.file_name()) {
            (Some(folder), Some(name)) if !asks_for_folder => (folder.to_owned(), name.to_owned()),
            _ => (path.clone(), ".".into()),
        };
        if asks_for_folder && path.parent().is_some() {
            path.as_mut_os_string().push("/");
        }
        let name = if inside == "." { path.clone().into_os_string() } else { inside.clone() };
        // O_PATH also opens folders that may be entered but not listed.
        let folder = rustix::fs::openat(CWD, &folder, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        let mut entry = Self::default();
        entry.fill_at(folder.as_fd(), inside.as_os_str())?;
        Ok(Self { name, path, ..entry })
    }

    /// Reads everything but `name` and `path`, following a link to describe its target.
    pub(crate) fn fill_at<P: rustix::path::Arg + Copy>(&mut self, folder: BorrowedFd<'_>, name: P) -> rustix::io::Result<()> {
        let own = rustix::fs::statat(folder, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if !FileType::from_raw_mode(own.st_mode).is_symlink() {
            self.fill(&own);
            return Ok(());
        }
        self.is_symlink = true;
        self.link_target =
            rustix::fs::readlinkat(folder, name, Vec::new()).ok().map(|t| OsString::from_vec(t.into_bytes()).into());
        match rustix::fs::statat(folder, name, AtFlags::empty()) {
            Ok(target) => self.fill(&target),
            Err(_) => {
                self.fill(&own);
                self.is_broken_link = true;
            }
        }
        self.mode = (self.mode & !S_IFMT) | FileType::Symlink.as_raw_mode();
        Ok(())
    }

    fn fill(&mut self, stat: &Stat) {
        let kind = FileType::from_raw_mode(stat.st_mode);
        self.is_dir = kind.is_dir();
        self.is_regular = kind.is_file();
        self.is_executable = kind.is_file() && stat.st_mode & 0o111 != 0;
        self.size = u64::try_from(stat.st_size).unwrap_or(0);
        self.mtime = stat.st_mtime;
        self.mode = stat.st_mode;
        self.uid = stat.st_uid;
        self.gid = stat.st_gid;
    }
}

fn clean_absolute(path: &Path) -> io::Result<PathBuf> {
    let mut clean = PathBuf::new();
    for part in std::path::absolute(path)?.components() {
        match part {
            Component::ParentDir => _ = clean.pop(),
            part => clean.push(part),
        }
    }
    Ok(clean)
}

const S_IFMT: u32 = 0o170_000;

/// What follows the last dot, in lowercase. Names like `.bashrc` and `Makefile` have none.
pub(crate) fn extension(name: &OsStr) -> Option<String> {
    let name = name.to_string_lossy();
    let dot = name.rfind('.').filter(|dot| *dot > 0)?;
    // Letter by letter: `str::to_lowercase` treats a final Greek sigma specially, Qt does not.
    Some(name[dot + 1..].chars().flat_map(char::to_lowercase).collect())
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
    Directory,
    File,
    Executable,
    Image,
    Video,
    Audio,
    Archive,
    Document,
    Code,
    Symlink,
    Broken,
}

impl EntryKind {
    pub fn of(entry: &FileEntry) -> Self {
        if entry.is_broken_link {
            return Self::Broken;
        }
        if entry.is_dir {
            return Self::Directory;
        }
        if entry.is_executable {
            return Self::Executable;
        }
        let known = extension(&entry.name).and_then(|e| Self::of_extension(&e));
        known.unwrap_or(if entry.is_symlink { Self::Symlink } else { Self::File })
    }

    #[rustfmt::skip]
    fn of_extension(extension: &str) -> Option<Self> {
        Some(match extension {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "tif" | "tiff" | "ico" | "avif" | "heic" | "heif" | "jxl"
            | "xcf" | "psd" | "raw" | "cr2" | "nef" | "dng" => Self::Image,
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "flv" | "wmv" | "mpg" | "mpeg" | "ogv" => Self::Video,
            "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "wma" | "aiff" => Self::Audio,
            "zip" | "tar" | "gz" | "tgz" | "xz" | "txz" | "bz2" | "tbz2" | "zst" | "7z" | "rar" | "iso" | "deb" | "rpm" | "jar"
            | "apk" | "lz" | "lzma" | "cpio" | "ar" | "whl" | "nar" => Self::Archive,
            "pdf" | "epub" | "doc" | "docx" | "odt" | "xls" | "xlsx" | "ods" | "ppt" | "pptx" | "odp" | "md" | "txt" | "rtf"
            | "tex" | "org" | "rst" => Self::Document,
            "c" | "h" | "cpp" | "hpp" | "cc" | "cxx" | "rs" | "go" | "py" | "js" | "ts" | "tsx" | "jsx" | "zig" | "lua" | "nix"
            | "sh" | "bash" | "zsh" | "fish" | "rb" | "java" | "kt" | "swift" | "cs" | "json" | "yaml" | "yml" | "toml" | "xml"
            | "html" | "css" | "scss" | "sql" | "vim" | "el" | "hs" | "ml" | "ex" | "exs" | "erl" | "dart" | "php" | "pl" | "r"
            | "jl" | "cmake" | "mk" | "ini" | "conf" => Self::Code,
            _ => return None,
        })
    }
}

/// Seconds since the epoch, following symlinks. `None` where the file system doesn't record it.
pub fn birth_time(path: &Path) -> Option<i64> {
    let stat = rustix::fs::statx(CWD, path, AtFlags::empty(), StatxFlags::BTIME).ok()?;
    let recorded = StatxFlags::from_bits_retain(stat.stx_mask).contains(StatxFlags::BTIME);
    (recorded && stat.stx_btime.tv_sec >= 0).then_some(stat.stx_btime.tv_sec)
}

/// User and group names, or the numbers for unknown ones.
pub fn owner_group(uid: u32, gid: u32) -> (String, String) {
    use nix::unistd::{Gid, Group, Uid, User};
    let user = User::from_uid(Uid::from_raw(uid)).ok().flatten().map(|u| u.name);
    let group = Group::from_gid(Gid::from_raw(gid)).ok().flatten().map(|g| g.name);
    (user.unwrap_or_else(|| uid.to_string()), group.unwrap_or_else(|| gid.to_string()))
}

/// "drwxr-xr-x"
pub fn permission_string(mode: u32) -> String {
    let kind = match FileType::from_raw_mode(mode) {
        FileType::Symlink => 'l',
        FileType::Directory => 'd',
        FileType::CharacterDevice => 'c',
        FileType::BlockDevice => 'b',
        FileType::Fifo => 'p',
        FileType::Socket => 's',
        _ => '-',
    };
    let mut text = String::from(kind);
    for (shift, special, set) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = mode >> shift;
        text.push(if bits & 4 != 0 { 'r' } else { '-' });
        text.push(if bits & 2 != 0 { 'w' } else { '-' });
        text.push(match (mode & special != 0, bits & 1 != 0) {
            (true, true) => set,
            (true, false) => set.to_ascii_uppercase(),
            (false, true) => 'x',
            (false, false) => '-',
        });
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn named(name: &str) -> FileEntry {
        FileEntry { name: name.into(), is_regular: true, ..Default::default() }
    }

    #[test]
    fn describes_files_folders_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("run.sh"), "hello").unwrap();
        std::fs::set_permissions(root.join("run.sh"), PermissionsExt::from_mode(0o750)).unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        symlink("sub", root.join("to-sub")).unwrap();
        symlink("run.sh", root.join("to-file")).unwrap();
        symlink("gone", root.join("dangling")).unwrap();

        let file = FileEntry::stat(&root.join("run.sh")).unwrap();
        assert_eq!((file.name.to_str(), &file.path), (Some("run.sh"), &root.join("run.sh")));
        assert_eq!((file.size, file.is_regular, file.is_executable, file.is_dir), (5, true, true, false));
        assert_eq!(permission_string(file.mode), "-rwxr-x---");
        assert!(file.mtime > 1_700_000_000);

        let folder = FileEntry::stat(&root.join("to-sub")).unwrap();
        assert!(folder.is_dir && folder.is_symlink && !folder.is_broken_link && !folder.is_executable);
        assert_eq!(folder.link_target.as_deref(), Some(Path::new("sub")));
        assert_eq!(permission_string(folder.mode).chars().next(), Some('l'));

        let file = FileEntry::stat(&root.join("to-file")).unwrap();
        assert!(file.is_symlink && file.is_regular && file.is_executable);
        assert_eq!(file.size, 5);

        let broken = FileEntry::stat(&root.join("dangling")).unwrap();
        assert!(broken.is_symlink && broken.is_broken_link && !broken.is_regular && !broken.is_dir);
        assert_eq!(broken.link_target.as_deref(), Some(Path::new("gone")));

        let missing = FileEntry::stat(&root.join("nothing")).unwrap_err();
        assert_eq!(crate::os_message(&missing), "No such file or directory");
        let top = FileEntry::stat(Path::new("/")).unwrap();
        assert_eq!((top.name.to_str(), top.path.to_str(), top.is_dir), (Some("/"), Some("/"), true));
    }

    #[test]
    fn dots_and_slashes_resolve_as_in_qt() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("a/b/c")).unwrap();
        std::fs::write(root.join("a/f"), "").unwrap();
        symlink("a/b", root.join("l")).unwrap();
        for (folder, mode) in [("a", 0o711), ("a/b", 0o722), ("a/b/c", 0o733)] {
            std::fs::set_permissions(root.join(folder), PermissionsExt::from_mode(mode)).unwrap();
        }
        let root = root.to_str().unwrap();
        for (given, path, name, mode) in [
            ("a/b/..", "a", Some("a"), 0o711),
            ("a/b/.", "a/b", Some("b"), 0o722),
            ("a/b/../", "a/", None, 0o711),
            ("a//b/../../a/b", "a/b", Some("b"), 0o722),
            ("a/", "a/", None, 0o711),
            ("l/", "l/", None, 0o722),
            ("l/../a", "a", Some("a"), 0o711),
        ] {
            let entry = FileEntry::stat(Path::new(&format!("{root}/{given}"))).unwrap();
            let path = format!("{root}/{path}");
            assert_eq!(entry.path.as_os_str(), &*path, "{given}");
            assert_eq!(entry.name, name.unwrap_or(&path), "{given}");
            assert_eq!((entry.mode & 0o777, entry.is_dir, entry.is_symlink), (mode, true, false), "{given}");
        }
        assert!(FileEntry::stat(Path::new(&format!("{root}/l"))).unwrap().is_symlink);
        assert!(FileEntry::stat(Path::new(&format!("{root}/a/f/"))).is_err());
        assert_eq!(FileEntry::stat(Path::new("/..")).unwrap().path, Path::new("/"));
    }

    #[test]
    fn describes_files_in_folders_that_cannot_be_listed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), "abc").unwrap();
        std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o100)).unwrap();
        let entry = FileEntry::stat(&dir.path().join("f"));
        std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o700)).unwrap();
        assert_eq!(entry.unwrap().size, 3);
    }

    #[test]
    fn keeps_names_that_are_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OsStr::from_bytes(b"caf\xe9.PNG"));
        std::fs::write(&path, "").unwrap();
        let entry = FileEntry::stat(&path).unwrap();
        assert_eq!((&entry.path, entry.name.as_bytes()), (&path, &b"caf\xe9.PNG"[..]));
        assert_eq!(EntryKind::of(&entry), EntryKind::Image);
    }

    #[test]
    fn kinds_follow_state_before_extension() {
        for (name, kind) in [
            ("a.png", EntryKind::Image),
            ("a.JPG", EntryKind::Image),
            ("a.mkv", EntryKind::Video),
            ("a.opus", EntryKind::Audio),
            ("a.tar.gz", EntryKind::Archive),
            ("a.md", EntryKind::Document),
            ("a.rs", EntryKind::Code),
            ("a.unknown", EntryKind::File),
            ("png", EntryKind::File),
            (".png", EntryKind::File),
            ("a.", EntryKind::File),
        ] {
            assert_eq!(EntryKind::of(&named(name)), kind, "{name}");
        }
        assert_eq!(EntryKind::of(&FileEntry { is_executable: true, ..named("a.sh") }), EntryKind::Executable);
        assert_eq!(EntryKind::of(&FileEntry { is_dir: true, is_symlink: true, ..named("a.png") }), EntryKind::Directory);
        assert_eq!(EntryKind::of(&FileEntry { is_symlink: true, ..named("a.png") }), EntryKind::Image);
        assert_eq!(EntryKind::of(&FileEntry { is_symlink: true, ..named("a") }), EntryKind::Symlink);
        assert_eq!(EntryKind::of(&FileEntry { is_symlink: true, is_broken_link: true, ..named("a.png") }), EntryKind::Broken);
    }

    #[test]
    fn sizes() {
        assert_eq!([28, 8000, 352_256].map(human_size), ["28 B", "7.8 K", "344 K"]);
    }

    #[test]
    fn birth_times_and_owners() {
        let dir = tempfile::tempdir().unwrap();
        match birth_time(dir.path()) {
            Some(born) => assert!(born > 1_700_000_000),
            None => println!("this file system records no birth times"),
        }
        assert_eq!(birth_time(&dir.path().join("missing")), None);
        assert_eq!(owner_group(0, 0), ("root".into(), "root".into()));
        assert_eq!(owner_group(4_000_000_001, 4_000_000_002), ("4000000001".into(), "4000000002".into()));
    }
}
