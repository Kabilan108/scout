//! Reading, sorting and watching folders. Qt source: dirmodel.cpp.

mod vigil;
mod watcher;

use std::borrow::Cow;
use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::io;
use std::ops::Range;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use icu_properties::props::GeneralCategory;
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, ResolveFlags};

use crate::Cancel;
use crate::entry::{FileEntry, extension};
use crate::matcher::{category, fold_unit};

pub use vigil::Vigil;
pub use watcher::FolderWatcher;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Modified,
    Extension,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewOptions {
    pub sort: SortKey,
    pub reverse: bool,
    pub dirs_first: bool,
    pub show_hidden: bool,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self { sort: SortKey::Name, reverse: false, dirs_first: true, show_hidden: false }
    }
}

impl ViewOptions {
    /// True if both put entries in the same order.
    pub fn sorts_as(self, other: Self) -> bool {
        (self.sort, self.reverse, self.dirs_first) == (other.sort, other.reverse, other.dirs_first)
    }
}

/// Digits compare as numbers and letters without case. Only equal names are equal.
pub fn natural_compare(a: &OsStr, b: &OsStr) -> Ordering {
    natural_key(a).cmp(&natural_key(b))
}

/// Bytes that sort as [`natural_compare`] does, for sorting many names.
pub fn natural_key(name: &OsStr) -> Vec<u8> {
    let mut key = Vec::with_capacity(name.len() * 2 + 8);
    push_natural_key(name, &mut key);
    key
}

/// The folded name with numbers behind their length, then the name itself to break ties.
/// Names hold no NUL, so NUL ends each part and no key is the start of another.
fn push_natural_key(name: &OsStr, key: &mut Vec<u8>) {
    let text = name.to_string_lossy();
    let mut units = text.encode_utf16().peekable();
    while let Some(unit) = units.next() {
        let Some(zero) = zero_of(unit) else {
            push_unit(key, fold_unit(unit));
            continue;
        };
        // A number sorts among letters as its script's zero does. Comparing its first digit
        // there instead, as Qt does, gives no consistent order when scripts mix.
        push_unit(key, zero);
        let count_at = key.len();
        key.push(0);
        let mut count: u32 = 0;
        let mut digit = Some(unit);
        while let Some(unit) = digit {
            if count > 0 || unit != u16::from(b'0') {
                count += 1;
                push_unit(key, unit);
            }
            digit = units.next_if(|u| zero_of(*u) == Some(zero));
        }
        match u8::try_from(count) {
            Ok(short) if short < u8::MAX => key[count_at] = short,
            _ => drop(key.splice(count_at..=count_at, [u8::MAX].into_iter().chain(count.to_be_bytes()))),
        }
    }
    key.push(0);
    if text.bytes().any(|b| b >= 0xF0) {
        text.encode_utf16().for_each(|unit| push_unit(key, unit));
    } else {
        key.extend_from_slice(text.as_bytes());
    }
    key.push(0);
    if let Cow::Owned(_) = text {
        key.extend_from_slice(name.as_encoded_bytes());
        key.push(0);
    }
}

/// UTF-8's encoding, applied to surrogates too, so bytes sort as UTF-16 units do.
fn push_unit(key: &mut Vec<u8>, unit: u16) {
    let [_, low] = unit.to_be_bytes();
    let last = 0x80 | (low & 0x3F);
    match unit {
        0..0x80 => key.push(low),
        0x80..0x800 => key.extend([0xC0 | (unit >> 6) as u8, last]),
        _ => key.extend([0xE0 | (unit >> 12) as u8, 0x80 | ((unit >> 6) & 0x3F) as u8, last]),
    }
}

/// For a decimal digit of any script, that script's zero.
fn zero_of(unit: u16) -> Option<u16> {
    let is_digit = |u: u16| if u < 0x80 { (0x30..0x3A).contains(&u) } else { category(u) == GeneralCategory::DecimalNumber };
    is_digit(unit).then(|| (unit - 9..unit).rev().take_while(|u| is_digit(*u)).last().unwrap_or(unit))
}

/// A folder that can't be read to its end is an error, not a shorter list. A file that can't be
/// examined, having just gone or sitting in a folder without `x`, is listed by name alone.
pub fn list_directory(path: &Path) -> io::Result<Vec<FileEntry>> {
    Ok(list_unless_cancelled(path, &Cancel::default())?.unwrap_or_default())
}

/// As [`list_directory`], and `None` once cancelled.
pub fn list_unless_cancelled(path: &Path, cancel: &Cancel) -> io::Result<Option<Vec<FileEntry>>> {
    if cancel.is_cancelled() {
        return Ok(None);
    }
    read_folder(open_folder(path)?, path, cancel)
}

/// As [`list_directory`], with a watch that began before the first name was read. No watch means that a change
/// since then would go unseen.
pub fn list_watched(path: &Path) -> (io::Result<Vec<FileEntry>>, Option<Vigil>) {
    let (listed, vigil) = list_watched_unless_cancelled(path, &Cancel::default());
    (listed.map(Option::unwrap_or_default), vigil)
}

/// As [`list_watched`]. `Ok(None)` once cancelled.
pub fn list_watched_unless_cancelled(path: &Path, cancel: &Cancel) -> (io::Result<Option<Vec<FileEntry>>>, Option<Vigil>) {
    let folder = match open_folder(path) {
        Ok(folder) => folder,
        Err(error) => return (Err(error.into()), None),
    };
    let vigil = folder.fd().ok().and_then(Vigil::begin);
    (read_folder(folder, path, cancel), vigil)
}

fn read_folder(mut folder: Dir, path: &Path, cancel: &Cancel) -> io::Result<Option<Vec<FileEntry>>> {
    let mut entries = Vec::new();
    while let Some(found) = folder.read() {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let found = found?;
        let name = found.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let mut entry = FileEntry { name: OsString::from_vec(name.to_bytes().to_vec()), ..Default::default() };
        entry.path = path.join(&entry.name);
        let _listed_by_name_alone = entry.fill_at(folder.fd()?, name);
        entries.push(entry);
    }
    Ok(Some(entries))
}

const OPEN_FOLDER: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC);

fn open_folder(path: &Path) -> rustix::io::Result<Dir> {
    Dir::new(rustix::fs::openat(CWD, path, OPEN_FOLDER, Mode::empty())?)
}

/// The folders open on the way down a tree.
#[derive(Clone)]
pub(crate) struct Trail(Rc<TrailStep>);

struct TrailStep {
    top: Rc<OwnedFd>,
    /// Device and inode.
    folder: (u64, u64),
    above: Option<Trail>,
}

impl Trail {
    /// Opens a folder of the tree at `top`, given by its path from there. `above` is the trail of
    /// the folder it was found in, `None` for the top itself, which alone may be a symlink: one
    /// further down took a folder's place since that was listed. A mount can put a folder inside
    /// itself; that is an error too.
    pub(crate) fn open(above: Option<&Self>, top: &Path, relative: &Path) -> rustix::io::Result<(Dir, Self)> {
        let (folder, top) = match above {
            None => {
                let folder = rustix::fs::openat(CWD, top, OPEN_FOLDER, Mode::empty())?;
                let top = Rc::new(rustix::io::fcntl_dupfd_cloexec(&folder, 0)?);
                (folder, top)
            }
            Some(above) => {
                let inside = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS;
                let top = Rc::clone(&above.0.top);
                (rustix::fs::openat2(&*top, relative, OPEN_FOLDER, Mode::empty(), inside)?, top)
            }
        };
        let stat = rustix::fs::fstat(&folder)?;
        let id = (stat.st_dev, stat.st_ino);
        let mut step = above;
        while let Some(Self(passed)) = step {
            if passed.folder == id {
                return Err(rustix::io::Errno::LOOP);
            }
            step = passed.above.as_ref();
        }
        Ok((Dir::new(folder)?, Self(Rc::new(TrailStep { top, folder: id, above: above.cloned() }))))
    }
}

struct SortRow {
    after_folders: bool,
    /// The size or time, turned around so the largest comes first.
    amount: u64,
    key: Range<usize>,
    index: usize,
}

pub fn sort_entries(entries: &mut [FileEntry], options: ViewOptions) {
    let mut keys = Vec::with_capacity(entries.len() * 48);
    let mut rows: Vec<SortRow> = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let start = keys.len();
        if options.sort == SortKey::Extension {
            push_natural_key(OsStr::new(&extension(&entry.name).unwrap_or_default()), &mut keys);
        }
        push_natural_key(&entry.name, &mut keys);
        let amount = match options.sort {
            SortKey::Size => !entry.size,
            SortKey::Modified => !(entry.mtime.cast_unsigned() ^ (1 << 63)),
            SortKey::Name | SortKey::Extension => 0,
        };
        rows.push(SortRow { after_folders: options.dirs_first && !entry.is_dir, amount, key: start..keys.len(), index });
    }
    rows.sort_unstable_by(|a, b| {
        let order = a.amount.cmp(&b.amount).then_with(|| keys[a.key.clone()].cmp(&keys[b.key.clone()]));
        let order = if options.reverse { order.reverse() } else { order };
        a.after_folders.cmp(&b.after_folders).then(order).then(a.index.cmp(&b.index))
    });
    let mut unsorted: Vec<FileEntry> = entries.iter_mut().map(std::mem::take).collect();
    for (slot, row) in entries.iter_mut().zip(rows) {
        *slot = std::mem::take(&mut unsorted[row.index]);
    }
}

/// Size of the regular files at and below `path`, not following links. Folders that can't be read
/// count as empty. `progress` gets the running total. Cancelling returns what was counted so far.
pub fn count_tree(path: &Path, cancel: &Cancel, progress: &dyn Fn(u64)) -> u64 {
    const REPORT_EVERY: usize = 4096;
    if cancel.is_cancelled() {
        return 0;
    }
    let Ok(top) = rustix::fs::statat(CWD, path, AtFlags::SYMLINK_NOFOLLOW) else { return 0 };
    let size_of = |stat: &rustix::fs::Stat| match FileType::from_raw_mode(stat.st_mode) {
        FileType::RegularFile => u64::try_from(stat.st_size).unwrap_or(0),
        _ => 0,
    };
    if !FileType::from_raw_mode(top.st_mode).is_dir() {
        let total = size_of(&top);
        progress(total);
        return total;
    }
    let mut total: u64 = 0;
    let mut seen = 0;
    let mut folders = vec![(PathBuf::new(), None)];
    while let Some((relative, above)) = folders.pop() {
        if cancel.is_cancelled() {
            return total;
        }
        let Ok((mut folder, trail)) = Trail::open(above.as_ref(), path, &relative) else { continue };
        while let Some(Ok(found)) = folder.read() {
            if cancel.is_cancelled() {
                return total;
            }
            let name = found.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let mut kind = found.file_type();
            if matches!(kind, FileType::RegularFile | FileType::Unknown)
                && let Ok(stat) = folder.fd().and_then(|fd| rustix::fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW))
            {
                kind = FileType::from_raw_mode(stat.st_mode);
                total = total.saturating_add(size_of(&stat));
            }
            if kind.is_dir() {
                folders.push((relative.join(OsStr::from_bytes(name.to_bytes())), Some(trail.clone())));
            }
            seen += 1;
            if seen % REPORT_EVERY == 0 {
                progress(total);
            }
        }
        progress(total);
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn compare(a: &str, b: &str) -> Ordering {
        natural_compare(OsStr::new(a), OsStr::new(b))
    }

    #[test]
    fn natural_order() {
        assert_eq!(compare("file2.txt", "file10.txt"), Ordering::Less);
        assert_eq!(compare("Alpha", "beta"), Ordering::Less);
        assert_ne!(compare("a01", "a1"), Ordering::Equal);
        assert_eq!(compare(&"9".repeat(300), &format!("1{}", "0".repeat(300))), Ordering::Less);
        assert_eq!(compare(&"9".repeat(254), &"1".repeat(255)), Ordering::Less);
    }

    #[test]
    fn order_is_consistent_for_any_names() {
        let names = [
            "", "0", "00", "9", "10", "a", "A", "٣", "١١", "1٣", "é", "\u{ffff}", "😀", "\u{fffd}", "ß", "ẞ", "a0", "a00b", "a0b",
        ];
        let mut names: Vec<OsString> = names.iter().map(OsString::from).collect();
        names.extend([b"\xff".to_vec(), b"\xfe".to_vec(), b"a\xff1".to_vec()].map(OsString::from_vec));
        for a in &names {
            for b in &names {
                assert_eq!(natural_compare(a, b), natural_compare(b, a).reverse());
                assert_eq!(natural_compare(a, b) == Ordering::Equal, a == b);
                for c in &names {
                    if natural_compare(a, b).is_lt() && natural_compare(b, c).is_lt() {
                        assert!(natural_compare(a, c).is_lt(), "{a:?} {b:?} {c:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn lists_every_entry() {
        let dir = tempfile::tempdir().unwrap();
        let odd = OsStr::from_bytes(b"\xff.txt");
        fs::write(dir.path().join(odd), "abc").unwrap();
        fs::write(dir.path().join(".hidden"), "").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        symlink("sub", dir.path().join("link")).unwrap();
        symlink("nowhere", dir.path().join("broken")).unwrap();
        let mut entries = list_directory(dir.path()).unwrap();
        sort_entries(&mut entries, ViewOptions::default());
        let names: Vec<&OsStr> = entries.iter().map(|e| e.name.as_os_str()).collect();
        assert_eq!(names, [OsStr::new("link"), OsStr::new("sub"), OsStr::new(".hidden"), OsStr::new("broken"), odd]);
        assert!(entries[0].is_symlink && entries[3].is_broken_link);
        assert_eq!((entries[4].size, &entries[4].path), (3, &dir.path().join(odd)));
        assert_eq!(entries, entries.iter().map(|e| FileEntry::stat(&e.path).unwrap()).collect::<Vec<_>>());
    }

    #[test]
    fn listing_errors_say_why() {
        let dir = tempfile::tempdir().unwrap();
        let message = |path: &Path| crate::os_message(&list_directory(path).unwrap_err());
        assert_eq!(message(&dir.path().join("gone")), "No such file or directory");
        fs::write(dir.path().join("file"), "").unwrap();
        assert_eq!(message(&dir.path().join("file")), "Not a directory");
        let locked = dir.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("inside"), "abc").unwrap();
        fs::set_permissions(&locked, PermissionsExt::from_mode(0o000)).unwrap();
        if nix::unistd::geteuid().is_root() {
            println!("skipped: root can read any folder");
            return;
        }
        assert_eq!(message(&locked), "Permission denied");
        fs::set_permissions(&locked, PermissionsExt::from_mode(0o400)).unwrap();
        let entries = list_directory(&locked).unwrap();
        assert_eq!((entries.len(), entries[0].name.to_str(), entries[0].size), (1, Some("inside"), 0));
        fs::set_permissions(&locked, PermissionsExt::from_mode(0o700)).unwrap();
    }

    #[test]
    fn counts_regular_files_once_and_never_through_links() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("a/b");
        fs::create_dir_all(&deep).unwrap();
        fs::write(dir.path().join("one"), "12345").unwrap();
        fs::write(deep.join("two"), "123").unwrap();
        symlink(dir.path(), deep.join("loop")).unwrap();
        symlink("one", dir.path().join("link")).unwrap();
        let reports = RefCell::new(Vec::new());
        let count = |path: &Path, cancel: &Cancel| count_tree(path, cancel, &|total| reports.borrow_mut().push(total));
        assert_eq!(count(dir.path(), &Cancel::default()), 8);
        assert_eq!(reports.borrow().last(), Some(&8));
        assert!(reports.borrow().is_sorted());
        assert_eq!(count(&dir.path().join("one"), &Cancel::default()), 5);
        assert_eq!(count(&dir.path().join("link"), &Cancel::default()), 0);
        assert_eq!(count(&dir.path().join("missing"), &Cancel::default()), 0);
        let cancel = Cancel::default();
        cancel.cancel();
        assert_eq!(count(dir.path(), &cancel), 0);
    }

    #[test]
    fn counting_stops_at_the_largest_number() {
        // Only tmpfs, of what this is likely to run on, takes files this large.
        let dir = tempfile::tempdir_in("/dev/shm").or_else(|_| tempfile::tempdir()).unwrap();
        for name in ["a", "b", "c"] {
            let file = fs::File::create(dir.path().join(name)).unwrap();
            if let Err(error) = file.set_len(i64::MAX.cast_unsigned()) {
                println!("skipped: no file system for huge sparse files ({error})");
                return;
            }
        }
        assert_eq!(count_tree(dir.path(), &Cancel::default(), &|_| {}), u64::MAX);
    }

    #[test]
    fn trees_are_not_left_or_entered_twice() {
        let dir = tempfile::tempdir().unwrap();
        let (top, link) = (dir.path().join("top"), dir.path().join("link"));
        fs::create_dir_all(top.join("sub")).unwrap();
        symlink("top", &link).unwrap();
        let open = |above, relative: &str| Trail::open(above, &link, Path::new(relative));
        let (_, trail) = open(None, "").unwrap();
        let (_, below) = open(Some(&trail), "sub").unwrap();
        // The same folder again, as a mount of `top` inside `sub` would give.
        assert!(open(Some(&below), ".").is_err());
        assert!(open(Some(&below), "sub").is_err());
        assert!(open(Some(&trail), "sub").is_ok());
        symlink(dir.path(), top.join("out")).unwrap();
        assert!(open(Some(&trail), "out").is_err());

        // A folder on the way becomes a link.
        fs::create_dir_all(top.join("a/b")).unwrap();
        fs::create_dir_all(dir.path().join("elsewhere/b")).unwrap();
        let (_, a) = open(Some(&trail), "a").unwrap();
        assert!(open(Some(&a), "a/b").is_ok());
        fs::rename(top.join("a"), top.join("moved")).unwrap();
        for target in ["../elsewhere", "moved"] {
            symlink(target, top.join("a")).unwrap();
            assert!(open(Some(&a), "a/b").is_err(), "{target}");
            fs::remove_file(top.join("a")).unwrap();
        }
    }
}
