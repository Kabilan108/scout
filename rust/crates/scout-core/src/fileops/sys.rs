//! The system calls behind the file operations. All of them work on names in open folders.

use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, Statx, StatxFlags, StatxTimestamp, Timespec, Timestamps, fchmod, openat, statx,
    unlinkat,
};
use rustix::io::{Errno, Result};
use rustix::path::Arg;

use crate::undo::FileStamp;

const FOLDER: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC);

#[derive(Clone, Copy, Debug)]
pub(crate) struct Stat {
    pub stamp: FileStamp,
    pub kind: FileType,
    pub mode: Mode,
    pub uid: u32,
    pub size: u64,
    pub accessed: Timespec,
    pub modified: Timespec,
    mount: Option<u64>,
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
            size: raw.stx_size,
            accessed: timespec(raw.stx_atime),
            modified: timespec(raw.stx_mtime),
            mount: has(StatxFlags::MNT_ID).then_some(raw.stx_mnt_id),
        })
    }

    pub fn is_folder(&self) -> bool {
        self.kind == FileType::Directory
    }
    pub fn same_file(&self, other: &Self) -> bool {
        (self.stamp.dev, self.stamp.ino) == (other.stamp.dev, other.stamp.ino)
    }
    pub fn same_mount(&self, other: &Self) -> bool {
        (self.stamp.dev, self.mount) == (other.stamp.dev, other.mount)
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

/// Follows symlinks. The result is only good for reaching entries, and needs no read permission.
pub(crate) fn open_path(folder: &Path) -> Result<OwnedFd> {
    openat(CWD, folder, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
}

/// Never follows a symlink that took the folder's place.
pub(crate) fn open_folder(parent: impl AsFd, name: impl Arg) -> Result<OwnedFd> {
    openat(parent, name, FOLDER | OFlags::NOFOLLOW, Mode::empty())
}

/// Opens a folder scout made itself so that its entries can be removed, whatever its mode.
pub(crate) fn open_own_folder(parent: BorrowedFd<'_>, name: &OsStr) -> Result<OwnedFd> {
    let folder = match open_folder(parent, name) {
        Err(Errno::ACCESS) => {
            let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let closed = openat(parent, name, flags, Mode::empty())?;
            // A path descriptor can't be passed to fchmod, and chmodat would follow a symlink.
            rustix::fs::chmod(format!("/proc/self/fd/{}", closed.as_raw_fd()), Mode::RWXU)?;
            open_folder(parent, name)?
        }
        other => other?,
    };
    if !Stat::of(&folder)?.mode.contains(Mode::RWXU) {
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

/// Removes `name` if it is still the entry that `ours` describes. An error leaves it in place.
pub(crate) fn remove_ours(folder: impl AsFd, name: &OsStr, ours: &Stat) {
    if Stat::at(&folder, name).is_ok_and(|now| now.same_file(ours)) {
        let flags = if ours.is_folder() { AtFlags::REMOVEDIR } else { AtFlags::empty() };
        let _ = unlinkat(&folder, name, flags);
    }
}

/// ".NAME.scout-PURPOSE-1a2b3c4d"
pub(crate) fn hidden_name(name: &OsStr, purpose: &str) -> OsString {
    use std::hash::{BuildHasher, Hasher};
    // Each RandomState has new random keys.
    let random = std::hash::RandomState::new().build_hasher().finish() as u32;
    let mut hidden = OsString::from(".");
    hidden.push(name);
    hidden.push(format!(".scout-{purpose}-{random:08x}"));
    hidden
}

pub(crate) fn is_absolute(path: &OsStr) -> bool {
    path.as_bytes().starts_with(b"/")
}
