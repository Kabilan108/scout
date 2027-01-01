//! The files. Each process has one of its own, so sessions that overlap never write to the same one, and starts another
//! every day, so that whole files can go once they are too old.

use std::fs::DirBuilder;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, FileType, FlockOperation, Mode, OFlags};
use serde_json::{Value, json};

pub const DAY: i64 = 24 * 3600;
/// No record gets older than this while any scout runs.
pub const KEEP: i64 = 14 * DAY;
/// Old files are looked for this often, and go this much early.
pub const PRUNE: i64 = 3600;
pub const MOST_IN_A_FILE: u64 = 1024 * 1024;
pub const MOST_IN_ALL: u64 = 32 * 1024 * 1024;

/// "1793229601-1793200000-4242.jsonl": when the file was begun, when its process was, and that one's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Name {
    pub began: i64,
    pub session: (i64, u32),
}

impl Name {
    fn text(self) -> String {
        format!("{}-{}-{}.jsonl", self.began, self.session.0, self.session.1)
    }

    /// `None` for every name that isn't exactly what [`Name::text`] gives: such files aren't ours to read or remove.
    pub fn parse(text: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(text).ok()?;
        let mut parts = text.strip_suffix(".jsonl")?.split('-');
        let name =
            Self { began: parts.next()?.parse().ok()?, session: (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?) };
        (name.text() == text).then_some(name)
    }
}

/// The folder, made if it is missing. Only the user can look inside.
fn make_folder(path: &Path) -> io::Result<OwnedFd> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match DirBuilder::new().mode(0o700).create(path) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let folder = open_folder(path)?;
    if rustix::fs::fstat(&folder)?.st_mode & 0o777 != 0o700 {
        rustix::fs::fchmod(&folder, Mode::from_raw_mode(0o700))?;
    }
    Ok(folder)
}

pub fn open_folder(path: &Path) -> io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(rustix::fs::open(path, flags, Mode::empty())?)
}

/// Every diagnostics file with its size, oldest first.
pub fn files(folder: BorrowedFd) -> io::Result<Vec<(Name, u64)>> {
    let mut files = Vec::new();
    for entry in rustix::fs::Dir::read_from(folder)? {
        let entry = entry?;
        let Some(name) = Name::parse(entry.file_name().to_bytes()) else { continue };
        let Ok(stat) = rustix::fs::statat(folder, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW) else { continue };
        if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile {
            files.push((name, u64::try_from(stat.st_size).unwrap_or(0)));
        }
    }
    files.sort_unstable();
    Ok(files)
}

/// Opens one for reading, and says whether its process still has it open.
pub fn open(folder: BorrowedFd, name: Name) -> io::Result<(OwnedFd, bool)> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = rustix::fs::openat(folder, name.text(), flags, Mode::empty())?;
    let is_written = rustix::fs::flock(&file, FlockOperation::NonBlockingLockShared) == Err(rustix::io::Errno::WOULDBLOCK);
    Ok((file, is_written))
}

/// Removes files with records older than [`KEEP`], those from a future that a wrong clock made, and the oldest ones
/// while all together take more than `most`.
pub fn prune(folder: BorrowedFd, now: i64, most: u64) -> io::Result<()> {
    let files = files(folder)?;
    let mut size: u64 = files.iter().map(|(_, size)| size).sum();
    for (name, its_size) in files {
        let is_old = name.began <= now - KEEP + PRUNE || name.began > now + DAY;
        if is_old || size > most {
            rustix::fs::unlinkat(folder, name.text(), AtFlags::empty())?;
            size -= its_size;
        }
    }
    Ok(())
}

/// For a scout that records nothing: what an earlier one recorded still gets no older.
pub fn prune_if_there(path: &Path, now: i64) {
    if let Ok(folder) = open_folder(path) {
        // Tried again by the next scout.
        let _ = prune(folder.as_fd(), now, MOST_IN_ALL);
    }
}

struct Open {
    file: OwnedFd,
    began: i64,
    size: u64,
}

pub struct Store {
    path: PathBuf,
    session: (i64, u32),
    /// The first line of each file.
    header: Value,
    open: Option<Open>,
    pruned: i64,
    /// A line was cut short, so the next one starts on a line of its own.
    torn: bool,
    /// Lines that couldn't be written since the last that could.
    lost: u64,
    /// Told about each file that is opened.
    opened: fn(BorrowedFd),
}

impl Store {
    pub fn new(path: PathBuf, session: (i64, u32), header: Value, opened: fn(BorrowedFd)) -> Self {
        Self { path, session, header, open: None, pruned: i64::MIN, torn: false, lost: 0, opened }
    }

    /// Appends the lines. One that can't be written is dropped and counted.
    pub fn write(&mut self, lines: &[Value], now: i64) -> io::Result<()> {
        let result = self.try_write(lines, now);
        if let Err((_, lost)) = &result {
            self.lost += *lost as u64;
        }
        result.map_err(|(error, _)| error)
    }

    fn try_write(&mut self, lines: &[Value], now: i64) -> Result<(), (io::Error, usize)> {
        let all = |error| (error, lines.len());
        self.ready(now).map_err(all)?;
        if self.lost > 0 {
            let lost = json!({ "e": "lost", "t": now, "n": self.lost });
            self.append(&lost).map_err(all)?;
            self.lost = 0;
        }
        for (written, line) in lines.iter().enumerate() {
            self.append(line).map_err(|error| (error, lines.len() - written))?;
        }
        Ok(())
    }

    /// Opens the file to write to, another one when it is a day old, full, or was removed.
    fn ready(&mut self, now: i64) -> io::Result<()> {
        let fits = |open: &Open| {
            let is_there = rustix::fs::fstat(&open.file).is_ok_and(|stat| stat.st_nlink > 0);
            (open.began..open.began + DAY).contains(&now) && open.size < MOST_IN_A_FILE && is_there
        };
        let is_ready = self.open.as_ref().is_some_and(fits);
        if is_ready && (self.pruned..self.pruned.saturating_add(PRUNE)).contains(&now) {
            return Ok(());
        }
        let folder = make_folder(&self.path)?;
        prune(folder.as_fd(), now, MOST_IN_ALL)?;
        self.pruned = now;
        if is_ready {
            return Ok(());
        }
        self.open = None;
        let name = Name { began: now, session: self.session };
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::APPEND | OFlags::CLOEXEC;
        let file = rustix::fs::openat(&folder, name.text(), flags, Mode::from_raw_mode(0o600))?;
        // Held for as long as the process lives, which tells a session that runs from one that broke off. Without
        // locks on this file system, one that runs looks broken off.
        let _ = rustix::fs::flock(&file, FlockOperation::LockExclusive);
        (self.opened)(file.as_fd());
        self.open = Some(Open { file, began: now, size: 0 });
        self.torn = false;
        let header = self.header.clone();
        self.append(&header)
    }

    fn append(&mut self, line: &Value) -> io::Result<()> {
        let Some(open) = &mut self.open else { return Err(io::ErrorKind::NotFound.into()) };
        let text = format!("{}{line}\n", if self.torn { "\n" } else { "" });
        let mut rest = text.as_bytes();
        while !rest.is_empty() {
            match rustix::io::write(&open.file, rest) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    rest = &rest[n..];
                    open.size += n as u64;
                    self.torn = !rest.is_empty();
                }
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

/// This start of the computer, told apart from others by eight digits that mean nothing else.
pub fn boot() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok().map(|id| id.chars().take(8).collect())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn store(path: &Path, session: (i64, u32)) -> Store {
        Store::new(path.into(), session, json!({ "e": "session" }), |_| {})
    }

    fn names(path: &Path) -> Vec<Name> {
        files(open_folder(path).unwrap().as_fd()).unwrap().into_iter().map(|(name, _)| name).collect()
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn only_the_user_can_read_them() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("a/diagnostics");
        store(&path, (NOW, 1)).write(&[json!({})], NOW).unwrap();
        let file = path.join(names(&path)[0].text());
        assert_eq!((mode(&path), mode(&file)), (0o700, 0o600));
        // A folder that was there, and is open to others.
        fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
        store(&path, (NOW, 2)).write(&[json!({})], NOW).unwrap();
        assert_eq!(mode(&path), 0o700);
    }

    #[test]
    fn a_link_in_place_of_the_folder_is_refused() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("elsewhere")).unwrap();
        symlink("elsewhere", root.path().join("diagnostics")).unwrap();
        assert!(store(&root.path().join("diagnostics"), (NOW, 1)).write(&[json!({})], NOW).is_err());
        assert_eq!(fs::read_dir(root.path().join("elsewhere")).unwrap().count(), 0);
    }

    #[test]
    fn a_long_session_keeps_nothing_older_than_two_weeks() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("diagnostics");
        let mut store = store(&path, (NOW, 7));
        for hour in 0..24 * 40 {
            let now = NOW + hour * 3600;
            store.write(&[json!({ "t": now })], now).unwrap();
            let oldest = names(&path)[0].began;
            assert!(now - oldest < KEEP, "after {hour} hours");
        }
        assert!(names(&path).len() >= 13, "and no more is removed than has to be");
    }

    #[test]
    fn only_diagnostics_files_are_ever_removed() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("diagnostics");
        fs::create_dir(&path).unwrap();
        let old = Name { began: 5, session: (5, 5) }.text();
        let kept = ["5-5-5.jsonl.bak", "05-5-5.jsonl", "notes", "5-5.jsonl", "+5-5-5.jsonl", "5-5-5-5.jsonl"];
        for name in kept {
            fs::write(path.join(name), "").unwrap();
        }
        fs::write(root.path().join("mine"), "").unwrap();
        fs::create_dir(path.join("6-6-6.jsonl")).unwrap();
        symlink(root.path().join("mine"), path.join("7-7-7.jsonl")).unwrap();
        fs::write(path.join(&old), "").unwrap();
        fs::write(path.join(Name { began: NOW + 2 * DAY, session: (5, 5) }.text()), "").unwrap();
        prune_if_there(&path, NOW);
        assert!(names(&path).is_empty());
        assert_eq!(fs::read_dir(&path).unwrap().count(), kept.len() + 2);
        assert!(root.path().join("mine").exists());
    }

    #[test]
    fn the_oldest_make_room() {
        let root = tempfile::tempdir().unwrap();
        for began in 1..=4 {
            fs::write(root.path().join(Name { began: NOW + began, session: (NOW, 1) }.text()), [b'x'; 100]).unwrap();
        }
        let folder = open_folder(root.path()).unwrap();
        prune(folder.as_fd(), NOW + 9, 250).unwrap();
        assert_eq!(names(root.path()).iter().map(|n| n.began - NOW).collect::<Vec<_>>(), [3, 4]);
    }

    #[test]
    fn a_full_or_removed_file_is_followed_by_another() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("diagnostics");
        let mut store = store(&path, (NOW, 1));
        let long = json!("x".repeat(MOST_IN_A_FILE as usize));
        store.write(&[long], NOW).unwrap();
        store.write(&[json!(2)], NOW + 1).unwrap();
        assert_eq!(names(&path).len(), 2);
        fs::remove_dir_all(&path).unwrap();
        store.write(&[json!(3)], NOW + 2).unwrap();
        let text = fs::read_to_string(path.join(names(&path)[0].text())).unwrap();
        assert_eq!(text, "{\"e\":\"session\"}\n3\n");
    }

    #[test]
    fn what_could_not_be_written_is_counted() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("diagnostics");
        fs::write(&path, "in the way").unwrap();
        let mut store = store(&path, (NOW, 1));
        assert!(store.write(&[json!(1), json!(2)], NOW).is_err());
        assert!(store.write(&[json!(3)], NOW).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "in the way");
        fs::remove_file(&path).unwrap();
        store.write(&[json!(4)], NOW).unwrap();
        let text = fs::read_to_string(path.join(names(&path)[0].text())).unwrap();
        assert!(text.contains("\"n\":3") && text.ends_with("\n4\n"), "{text}");
    }

    #[test]
    fn a_line_cut_short_by_a_full_disk_spoils_no_other() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("diagnostics");
        let mut store = store(&path, (NOW, 1));
        store.write(&[json!(1)], NOW).unwrap();
        let file = path.join(names(&path)[0].text());
        // /dev/full refuses everything, as a full disk does.
        let full = rustix::fs::open("/dev/full", OFlags::WRONLY, Mode::empty()).unwrap();
        let real = std::mem::replace(&mut store.open.as_mut().unwrap().file, full);
        assert_eq!(store.append(&json!(2)).unwrap_err().kind(), io::ErrorKind::StorageFull);
        store.open.as_mut().unwrap().file = real;
        fs::write(&file, format!("{}{{\"cut", fs::read_to_string(&file).unwrap())).unwrap();
        store.torn = true;
        store.write(&[json!(3)], NOW).unwrap();
        assert!(fs::read_to_string(&file).unwrap().ends_with("{\"cut\n3\n"));
    }

    #[test]
    fn a_file_in_use_is_told_from_one_left_behind() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("diagnostics");
        let mut store = store(&path, (NOW, 1));
        store.write(&[json!(1)], NOW).unwrap();
        let folder = open_folder(&path).unwrap();
        let is_written = || open(folder.as_fd(), names(&path)[0]).unwrap().1;
        assert!(is_written());
        drop(store);
        assert!(!is_written());
    }
}
