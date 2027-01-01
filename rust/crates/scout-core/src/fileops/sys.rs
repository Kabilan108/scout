//! The system calls behind the file operations. All of them work on names in open folders.

use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, Statx, StatxFlags, StatxTimestamp, Timespec, Timestamps, fchmod, openat, statx,
    unlinkat,
};
use rustix::io::{Errno, Result};
use rustix::path::Arg;

use crate::undo::FileStamp;

const LONGEST_NAME: usize = 255;
const FOLDER: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC);

#[derive(Clone, Copy, Debug)]
pub(crate) struct Stat {
    pub stamp: FileStamp,
    pub kind: FileType,
    pub mode: Mode,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub accessed: Timespec,
    pub modified: Timespec,
    mount: Option<u64>,
    has_birth_time: bool,
}

impl Stat {
    /// Doesn't follow symlinks.
    pub fn at(folder: impl AsFd, name: impl Arg) -> Result<Self> {
        Self::read(folder, name, AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT)
    }
    pub fn of(file: impl AsFd) -> Result<Self> {
        Self::read(file, c"", AtFlags::EMPTY_PATH)
    }
    fn read(folder: impl AsFd, name: impl Arg, flags: AtFlags) -> Result<Self> {
        let wanted = StatxFlags::BASIC_STATS | StatxFlags::BTIME | StatxFlags::MNT_ID;
        let raw: Statx = statx(folder, name, flags, wanted)?;
        let has = |flag: StatxFlags| raw.stx_mask & flag.bits() != 0;
        let mode = u32::from(raw.stx_mode);
        // Without a birth time, the change time at least tells a new file from the old one.
        let born = if has(StatxFlags::BTIME) { raw.stx_btime } else { raw.stx_ctime };
        Ok(Self {
            stamp: FileStamp {
                dev: rustix::fs::makedev(raw.stx_dev_major, raw.stx_dev_minor),
                ino: raw.stx_ino,
                born_ns: born.tv_sec.wrapping_mul(1_000_000_000).wrapping_add(i64::from(born.tv_nsec)),
            },
            kind: FileType::from_raw_mode(mode),
            mode: Mode::from_raw_mode(mode),
            uid: raw.stx_uid,
            gid: raw.stx_gid,
            size: raw.stx_size,
            accessed: timespec(raw.stx_atime),
            modified: timespec(raw.stx_mtime),
            mount: has(StatxFlags::MNT_ID).then_some(raw.stx_mnt_id),
            has_birth_time: has(StatxFlags::BTIME),
        })
    }

    pub fn is_folder(&self) -> bool {
        self.kind == FileType::Directory
    }
    pub fn same_file(&self, other: &Self) -> bool {
        (self.stamp.dev, self.stamp.ino) == (other.stamp.dev, other.stamp.ino)
    }
    /// Whether this is the entry that `ours` described earlier. Its other times may have changed. Without birth times that
    /// can't tell it from another one that got its inode number.
    pub fn is_still(&self, ours: &Self) -> bool {
        self.same_file(ours) && (self.stamp.born_ns == ours.stamp.born_ns || !self.has_birth_time)
    }
    /// Whether this is the entry that `stamp` was taken of. `renamed` says that the task has moved another name of the same
    /// file since, which changes the time that stands in for a missing birth time.
    pub fn has_stamp(&self, stamp: &FileStamp, renamed: bool) -> bool {
        self.stamp == *stamp || renamed && !self.has_birth_time && (self.stamp.dev, self.stamp.ino) == (stamp.dev, stamp.ino)
    }
    pub fn same_mount(&self, other: &Self) -> bool {
        (self.stamp.dev, self.mount) == (other.stamp.dev, other.mount)
    }
    /// Whether a mount begins somewhere between `above` and this. Subvolumes belong to the mount they are in, as far
    /// as the kernel tells the two apart.
    pub fn is_mounted_below(&self, above: &Self) -> bool {
        match (self.mount, above.mount) {
            (Some(here), Some(there)) => here != there,
            _ => self.stamp.dev != above.stamp.dev,
        }
    }
    pub fn times(&self) -> Timestamps {
        Timestamps { last_access: self.accessed, last_modification: self.modified }
    }
}

fn timespec(t: StatxTimestamp) -> Timespec {
    Timespec { tv_sec: t.tv_sec, tv_nsec: t.tv_nsec.into() }
}

/// A name in an open folder. Work on it isn't redirected when a folder above it is renamed or replaced.
#[derive(Debug)]
pub(crate) struct Place {
    pub folder: OwnedFd,
    pub name: OsString,
    /// For messages and records.
    pub path: PathBuf,
}

impl Place {
    /// The entry itself doesn't have to exist.
    pub fn find(path: &Path) -> Result<Self> {
        let name = path.file_name().ok_or(if path.as_os_str().is_empty() { Errno::NOENT } else { Errno::INVAL })?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        Ok(Self { folder: open_path(parent)?, name: name.to_owned(), path: path.to_owned() })
    }
}

/// An absolute path with symlinks resolved, as far as it exists.
pub(crate) fn resolved(path: &Path) -> PathBuf {
    let known = path.ancestors().find_map(|above| Some((above.canonicalize().ok()?, path.strip_prefix(above).ok()?)));
    known.map_or_else(|| path.to_owned(), |(real, rest)| real.join(rest))
}

/// Device and inode, which tell an entry however it is reached, through another mount too.
pub(crate) type Identity = (u64, u64);

/// Where a folder path leads, followed one entry at a time as the kernel does.
pub(crate) struct Way {
    /// With symlinks resolved, as far as the folder exists.
    pub real: PathBuf,
    /// Every entry on the way, symlinks and what they lead through included.
    pub passed: Vec<(PathBuf, Identity)>,
}

pub(crate) fn way_to(folder: &Path) -> Way {
    const MOST_LINKS: usize = 40;
    // Backwards, so that the next one is at the end.
    let parts = |path: &Path| {
        let parts = path.components().rev().filter(|part| *part != Component::CurDir);
        parts.map(|part| part.as_os_str().to_owned()).collect::<Vec<_>>()
    };
    let mut left = parts(folder);
    let (mut real, mut passed, mut links) = (PathBuf::from("/"), Vec::new(), 0);
    while let Some(part) = left.pop() {
        if part == ".." {
            real.pop();
            continue;
        }
        // A symlink's target may begin at the root, and then this does too.
        let entry = real.join(&part);
        let stat = Stat::at(CWD, &entry).ok();
        // The root is on every way, and is never renamed.
        passed.extend(stat.filter(|_| part != "/").map(|stat| (entry.clone(), (stat.stamp.dev, stat.stamp.ino))));
        let link = stat.filter(|stat| stat.kind == FileType::Symlink && links < MOST_LINKS);
        if let Some(target) = link.and_then(|_| std::fs::read_link(&entry).ok()) {
            links += 1;
            left.extend(parts(&target));
            continue;
        }
        real = entry;
        if !stat.is_some_and(|stat| stat.is_folder()) {
            real.extend(left.into_iter().rev());
            break;
        }
    }
    Way { real, passed }
}

/// One path for each entry, however it is reached. The entry itself may be a symlink.
pub(crate) fn resolved_entry(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    path.parent().zip(path.file_name()).map_or_else(|| path.clone(), |(parent, name)| resolved(parent).join(name))
}

/// What is after the last slash, but for slashes at the end. `Path::file_name` gives "folder" for "folder/." instead.
pub(crate) fn last_name(path: &Path) -> &[u8] {
    let path = path.as_os_str().as_bytes();
    let end = path.iter().rposition(|&b| b != b'/').map_or(0, |last| last + 1);
    path[..end].rsplit(|&b| b == b'/').next().unwrap_or_default()
}

/// Follows symlinks. The result is only good for reaching entries, and needs no read permission.
pub(crate) fn open_path(folder: &Path) -> Result<OwnedFd> {
    openat(CWD, folder, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
}

/// Like [`open_path`], but fails for a symlink.
pub(crate) fn open_real_path(parent: impl AsFd, name: impl Arg) -> Result<OwnedFd> {
    openat(parent, name, OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())
}

/// Never follows a symlink that took the folder's place.
pub(crate) fn open_folder(parent: impl AsFd, name: impl Arg) -> Result<OwnedFd> {
    openat(parent, name, FOLDER | OFlags::NOFOLLOW, Mode::empty())
}

/// Opens a folder scout made itself so that its entries can be removed, whatever its mode. `Errno::STALE`
/// means that another one has taken the place of `ours`, whose mode is then left as it is.
pub(crate) fn open_own_folder(parent: BorrowedFd<'_>, name: &OsStr, ours: &Stat) -> Result<OwnedFd> {
    let check = |folder: &OwnedFd| Stat::of(folder).and_then(|now| if now.is_still(ours) { Ok(now) } else { Err(Errno::STALE) });
    let folder = match open_folder(parent, name) {
        Err(Errno::ACCESS) => {
            let closed = open_real_path(parent, name)?;
            check(&closed)?;
            // A path descriptor can't be passed to fchmod, and chmodat would follow a symlink.
            rustix::fs::chmod(format!("/proc/self/fd/{}", closed.as_raw_fd()), Mode::RWXU)?;
            open_folder(parent, name)?
        }
        other => other?,
    };
    if !check(&folder)?.mode.contains(Mode::RWXU) {
        fchmod(&folder, Mode::RWXU)?;
    }
    Ok(folder)
}

/// The names that could be read, and the error that ended the reading early.
pub(crate) fn children(folder: &OwnedFd) -> (Vec<OsString>, Option<Errno>) {
    let mut names = Vec::new();
    let read = (|| {
        // Not `Dir::read_from`: that opens ".", which a folder without search permission refuses.
        for entry in Dir::new(rustix::io::fcntl_dupfd_cloexec(folder, 0)?)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                names.push(OsString::from_vec(name.to_vec()));
            }
        }
        Ok(())
    })();
    (names, read.err())
}

pub(crate) fn write_all(file: impl AsFd, mut bytes: &[u8]) -> Result<()> {
    while !bytes.is_empty() {
        match rustix::io::write(&file, bytes) {
            Ok(0) => return Err(Errno::IO),
            Ok(n) => bytes = &bytes[n..],
            Err(Errno::INTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Network file systems report failed writes only here, and dropping the descriptor would lose that.
#[allow(unsafe_code)]
pub(crate) fn close(file: OwnedFd) -> Result<()> {
    // SAFETY: `into_raw_fd` gives up the only owner of an open descriptor, and nothing uses it afterwards.
    unsafe { rustix::io::try_close(file.into_raw_fd()) }
}

/// Removes `name` if it is still the entry that `ours` describes. An error means that it is still there.
pub(crate) fn remove_ours(folder: impl AsFd, name: &OsStr, ours: &Stat) -> Result<()> {
    match Stat::at(&folder, name) {
        Ok(now) if now.is_still(ours) => {
            unlinkat(&folder, name, if ours.is_folder() { AtFlags::REMOVEDIR } else { AtFlags::empty() })
        }
        Ok(_) | Err(Errno::NOENT) => Ok(()),
        Err(error) => Err(error),
    }
}

/// ".NAME.scout-PURPOSE-1a2b3c4d", with NAME cut short where the whole would be too long for a file name.
pub(crate) fn hidden_name(name: &OsStr, purpose: &str) -> OsString {
    use std::hash::{BuildHasher, Hasher};
    // Each RandomState has new random keys.
    let random = std::hash::RandomState::new().build_hasher().finish() as u32;
    let ending = format!(".scout-{purpose}-{random:08x}");
    let name = name.as_bytes();
    let mut kept = name.len().min(LONGEST_NAME - 1 - ending.len());
    // Not in the middle of a character: some file systems only take valid UTF-8.
    for _ in 0..3 {
        kept -= usize::from(name.get(kept).is_some_and(|b| b & 0xC0 == 0x80));
    }
    OsString::from_vec([b".", &name[..kept], ending.as_bytes()].concat())
}

pub(crate) fn is_absolute(path: &OsStr) -> bool {
    path.as_bytes().starts_with(b"/")
}
