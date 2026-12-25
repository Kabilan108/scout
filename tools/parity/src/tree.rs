//! Two directory trees, compared entry by entry.
//!
//! Compared: names as bytes, types, permission bits, modification times to the nanosecond, sizes,
//! contents, link targets, which names are hard links of each other, and trash info files by meaning.
//! Not compared: owners, access, change and birth times, extended attributes, and how many blocks a
//! file takes up, so a sparse file equals one full of zeros.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Folder,
    File,
    Link(PathBuf),
    Other(&'static str),
}

#[derive(Debug)]
struct Entry {
    /// Where it is, which [`Tree::with_names`] doesn't change.
    at: PathBuf,
    kind: Kind,
    mode: u32,
    /// Nanoseconds since the epoch.
    modified: i128,
    size: u64,
    /// Every name of the same file inside the tree, if there is more than one.
    names: Vec<PathBuf>,
}

pub struct Tree {
    root: PathBuf,
    entries: BTreeMap<PathBuf, Entry>,
}

/// From when to when a program ran, in nanoseconds since the epoch.
#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub since: i128,
    pub until: i128,
}

impl Span {
    fn contains(self, time: i128) -> bool {
        (self.since..=self.until).contains(&time)
    }
}

/// A tree and when the program that changed it ran. Times "during the run" equal each other.
pub struct Side {
    pub tree: Tree,
    pub during: Option<Span>,
}

impl Tree {
    pub fn read(root: &Path) -> Result<Self> {
        let mut entries = BTreeMap::new();
        let mut by_inode: BTreeMap<(u64, u64), Vec<PathBuf>> = BTreeMap::new();
        let mut pending = vec![PathBuf::new()];
        while let Some(folder) = pending.pop() {
            let trouble = |path: &Path, e: io::Error| format!("can't read {:?}: {e}", root.join(path));
            for item in fs::read_dir(root.join(&folder)).map_err(|e| trouble(&folder, e))? {
                let path = folder.join(item?.file_name());
                let data = root.join(&path).symlink_metadata().map_err(|e| trouble(&path, e))?;
                let kind = kind_of(&root.join(&path), &data)?;
                if kind == Kind::Folder {
                    pending.push(path.clone());
                } else if data.nlink() > 1 {
                    by_inode.entry((data.dev(), data.ino())).or_default().push(path.clone());
                }
                let modified = i128::from(data.mtime()) * 1_000_000_000 + i128::from(data.mtime_nsec());
                entries.insert(
                    path.clone(),
                    Entry { at: path, kind, mode: data.mode() & 0o7777, modified, size: data.len(), names: Vec::new() },
                );
            }
        }
        for mut names in by_inode.into_values().filter(|names| names.len() > 1) {
            names.sort();
            for name in &names {
                if let Some(entry) = entries.get_mut(name) {
                    entry.names.clone_from(&names);
                }
            }
        }
        Ok(Tree { root: root.to_owned(), entries })
    }

    /// Reports `modes` instead of what [`unlock`] changed them to.
    pub fn with_modes(mut self, modes: &BTreeMap<PathBuf, u32>) -> Self {
        for (path, mode) in modes {
            if let Some(entry) = self.entries.get_mut(path) {
                entry.mode = *mode;
            }
        }
        self
    }
}

impl Tree {
    /// Gives entries, and what is below them, other names.
    pub fn with_names(mut self, names: &BTreeMap<PathBuf, OsString>) -> Self {
        let renamed = |path: &Path| {
            let mut old = PathBuf::new();
            path.components().fold(PathBuf::new(), |new, part| {
                old.push(part);
                new.join(names.get(&old).map_or(part.as_os_str(), OsString::as_os_str))
            })
        };
        self.entries = std::mem::take(&mut self.entries)
            .into_iter()
            .map(|(path, mut entry)| {
                for name in &mut entry.names {
                    *name = renamed(name);
                }
                entry.names.sort();
                (renamed(&path), entry)
            })
            .collect();
        self
    }
}

fn kind_of(path: &Path, data: &Metadata) -> io::Result<Kind> {
    let kind = data.file_type();
    Ok(if kind.is_dir() {
        Kind::Folder
    } else if kind.is_file() {
        Kind::File
    } else if kind.is_symlink() {
        Kind::Link(fs::read_link(path)?)
    } else if kind.is_fifo() {
        Kind::Other("pipe")
    } else if kind.is_socket() {
        Kind::Other("socket")
    } else {
        Kind::Other("device")
    })
}

/// Makes everything below `root` readable to its owner, and returns the modes that took away.
pub fn unlock(root: &Path) -> Result<BTreeMap<PathBuf, u32>> {
    let mut modes = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(folder) = pending.pop() {
        for item in fs::read_dir(&folder)? {
            let path = item?.path();
            let data = path.symlink_metadata()?;
            let needed = if data.is_dir() { 0o700 } else { 0o400 };
            if (data.is_dir() || data.is_file()) && data.mode() & needed != needed {
                modes.insert(path.strip_prefix(root)?.to_owned(), data.mode() & 0o7777);
                fs::set_permissions(&path, fs::Permissions::from_mode(data.mode() | needed))?;
            }
            if data.is_dir() {
                pending.push(path);
            }
        }
    }
    Ok(modes)
}

impl Entry {
    fn describe(&self) -> &'static str {
        match self.kind {
            Kind::Folder => "a folder",
            Kind::File => "a file",
            Kind::Link(_) => "a symlink",
            Kind::Other(what) => what,
        }
    }
}

pub fn compare(a: &Side, b: &Side) -> Vec<String> {
    let mut out = Vec::new();
    for (path, entry) in &a.tree.entries {
        match b.tree.entries.get(path) {
            Some(other) => compare_entries(path, (a, entry), (b, other), &mut out),
            None => out.push(format!("{path:?}: {} only in A", entry.describe())),
        }
    }
    for (path, entry) in b.tree.entries.iter().filter(|(path, _)| !a.tree.entries.contains_key(*path)) {
        out.push(format!("{path:?}: {} only in B", entry.describe()));
    }
    out.sort();
    out
}

fn compare_entries(path: &Path, (a, one): (&Side, &Entry), (b, two): (&Side, &Entry), out: &mut Vec<String>) {
    let mut differs = |what: &str, one: String, two: String| out.push(format!("{path:?}: {what}: {one} in A, {two} in B"));
    match (&one.kind, &two.kind) {
        (Kind::Link(to), Kind::Link(other)) if to != other => differs("target", format!("{to:?}"), format!("{other:?}")),
        (Kind::Link(_), Kind::Link(_)) => {}
        (x, y) if x != y => return differs("type", one.describe().into(), two.describe().into()),
        _ => {}
    }
    // Where trashed files came from is nobody else's business, so Rust hides it. In rust/differences.md.
    let private_info = one.at.extension().is_some_and(|e| e == "trashinfo") && (one.mode, two.mode) == (0o644, 0o600);
    if one.mode != two.mode && !private_info {
        differs("mode", format!("{:04o}", one.mode), format!("{:04o}", two.mode));
    }
    let during = |side: &Side, entry: &Entry| side.during.is_some_and(|span| span.contains(entry.modified));
    if one.modified != two.modified && !(during(a, one) && during(b, two)) {
        let show = |side: &Side, entry: &Entry| {
            let when = stamp(entry.modified);
            if during(side, entry) { format!("{when} (during the run)") } else { when }
        };
        differs("modified", show(a, one), show(b, two));
    }
    if one.names != two.names {
        let show = |entry: &Entry| if entry.names.is_empty() { "none".into() } else { format!("{:?}", entry.names) };
        differs("hard links", show(one), show(two));
    }
    if one.kind != Kind::File {
        return;
    }
    let (first, second) = (a.tree.root.join(&one.at), b.tree.root.join(&two.at));
    if let (true, Some(span_a), Some(span_b)) = (is_trash_info(path), a.during, b.during) {
        let read = |path: &Path, span: Span| fs::read(path).map(|text| without_date(&text, span));
        match (read(&first, span_a), read(&second, span_b)) {
            (Ok(x), Ok(y)) if x == y && x.windows(BAD_DATE.len()).any(|w| w == BAD_DATE) => {
                differs("trash info", "no date from during the run".into(), "none either".into());
            }
            (Ok(x), Ok(y)) if x == y => {}
            (Ok(x), Ok(y)) => differs(
                "trash info",
                format!("{:?}", x.escape_ascii().to_string()),
                format!("{:?}", y.escape_ascii().to_string()),
            ),
            (x, y) => differs("trash info", format!("{:?}", x.err()), format!("{:?}", y.err())),
        }
    } else if one.size != two.size {
        differs("size", one.size.to_string(), two.size.to_string());
    } else {
        match first_difference(&first, &second) {
            Ok(None) => {}
            Ok(Some((at, x, y))) => differs(&format!("content at byte {at}"), format!("{x:#04x}"), format!("{y:#04x}")),
            Err(e) => out.push(format!("{path:?}: can't compare the contents: {e}")),
        }
    }
}

/// "<trash>/info/<name>.trashinfo"
fn is_trash_info(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "trashinfo") && path.parent().is_some_and(|p| p.ends_with("info"))
}

const BAD_DATE: &[u8] = b"<not during the run>";

/// A trash info file whose date is replaced by whether it falls in `span`, in UTC. Others are kept and marked.
fn without_date(text: &[u8], span: Span) -> Vec<u8> {
    // The file holds whole seconds.
    let span = Span { since: span.since.div_euclid(1_000_000_000) * 1_000_000_000, ..span };
    let lines = text.split(|&b| b == b'\n').map(|line| match line.strip_prefix(b"DeletionDate=") {
        Some(value) if parse_date(value).is_some_and(|date| span.contains(date)) => b"DeletionDate=<during the run>".to_vec(),
        Some(_) => [line, BAD_DATE].concat(),
        None => line.to_vec(),
    });
    lines.collect::<Vec<_>>().join(&b'\n')
}

/// "2026-12-24T17:55:01" as nanoseconds since the epoch, if there is such a moment in UTC.
fn parse_date(text: &[u8]) -> Option<i128> {
    let like = b"0000-00-00T00:00:00";
    let shaped =
        text.len() == like.len() && text.iter().zip(like).all(|(c, l)| if *l == b'0' { c.is_ascii_digit() } else { c == l });
    if !shaped {
        return None;
    }
    let number = |from: usize, to: usize| text[from..to].iter().fold(0i128, |n, c| n * 10 + i128::from(c - b'0'));
    let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
    let (hour, minute, second) = (number(11, 13), number(14, 16), number(17, 19));
    // Howard Hinnant's days-from-civil.
    let shifted = if month > 2 { year } else { year - 1 };
    let (era, yoe) = (shifted.div_euclid(400), shifted.rem_euclid(400));
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let time = (days * 86400 + hour * 3600 + minute * 60 + second) * 1_000_000_000;
    // Month 13, 30 February and 25 o'clock come back as something else.
    (stamp(time).as_bytes()[..19].iter().zip(text).all(|(a, b)| a == b || (*a == b' ' && *b == b'T'))).then_some(time)
}

fn first_difference(a: &Path, b: &Path) -> io::Result<Option<(u64, u8, u8)>> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let (mut x, mut y) = (vec![0; 1 << 20], vec![0; 1 << 20]);
    let mut at = 0;
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(None);
        }
        b.read_exact(&mut y[..n])?;
        if let Some(i) = (0..n).find(|&i| x[i] != y[i]) {
            return Ok(Some((at + i as u64, x[i], y[i])));
        }
        at += n as u64;
    }
}

/// "2020-03-01 12:00:00.123456789", in UTC.
pub fn stamp(nanoseconds: i128) -> String {
    let seconds = nanoseconds.div_euclid(1_000_000_000);
    let (days, left) = (seconds.div_euclid(86400), seconds.rem_euclid(86400));
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let (year, day) = (yoe + era * 400 + i128::from(month <= 2), doy - (153 * mp + 2) / 5 + 1);
    let fraction = nanoseconds.rem_euclid(1_000_000_000);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{fraction:09}", left / 3600, left / 60 % 60, left % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{self, Item};
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    const TREE: &str = r#"[
        {"path": "dir/file.txt", "text": "hello"},
        {"path": "dir/%ff%fe", "text": "bytes"},
        {"path": "dir/other.txt", "text": "world"},
        {"path": "link", "link": "dir/file.txt"},
        {"path": "one", "text": "x"},
        {"path": "two", "same_as": "one"},
        {"path": "three", "same_as": "one"},
        {"path": "locked/", "mode": "0000"},
        {"path": "Trash/info/a.trashinfo", "text": "[Trash Info]\nPath=/a\nDeletionDate=2020-01-01T00:00:00\n"}
    ]"#;

    fn pair() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let items: Vec<Item> = serde_json::from_str(TREE).unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        for root in [&a, &b] {
            fs::create_dir(root).unwrap();
            fixture::build(root, &items).unwrap();
        }
        (dir, a, b)
    }

    fn now() -> i128 {
        i128::try_from(std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()).unwrap()
    }

    fn differences(a: &Path, b: &Path, since: Option<i128>) -> Vec<String> {
        let during = since.map(|since| Span { since, until: now() });
        let side = |root: &Path| {
            let modes = unlock(root).unwrap();
            Side { tree: Tree::read(root).unwrap().with_modes(&modes), during }
        };
        compare(&side(a), &side(b))
    }

    fn keep_time(path: &Path, change: impl FnOnce()) {
        let time = path.symlink_metadata().unwrap().modified().unwrap();
        change();
        File::open(path).unwrap().set_modified(time).unwrap();
    }

    #[test]
    fn equal_trees_have_no_differences() {
        let (_dir, a, b) = pair();
        assert_eq!(differences(&a, &b, None), [""; 0]);
    }

    /// Each planted change is reported, and nothing else is.
    #[test]
    fn every_kind_of_difference_is_found() {
        type Plant = fn(&Path);
        let plants: [(&str, Plant); 10] = [
            ("\"dir/file.txt\": content at byte 4: 0x6f in A, 0x21 in B", |b| {
                let path = b.join("dir/file.txt");
                keep_time(&path, || fs::write(&path, "hell!").unwrap());
            }),
            ("\"dir/file.txt\": size: 5 in A, 6 in B", |b| {
                let path = b.join("dir/file.txt");
                keep_time(&path, || fs::write(&path, "hello!").unwrap());
            }),
            ("\"dir/file.txt\": mode: 0644 in A, 0600 in B", |b| {
                fs::set_permissions(b.join("dir/file.txt"), fs::Permissions::from_mode(0o600)).unwrap();
            }),
            ("\"dir/file.txt\": modified: 2020-03-01 12:00:00.123456789 in A, 2020-03-01 12:00:00.123456790 in B", |b| {
                let time = std::time::UNIX_EPOCH + std::time::Duration::new(1_583_064_000, 123_456_790);
                File::open(b.join("dir/file.txt")).unwrap().set_modified(time).unwrap();
            }),
            ("\"link\": target: \"dir/file.txt\" in A, \"dir/file.tx\" in B", |b| relink(b, "dir/file.tx")),
            ("\"dir/\\xFF\\xFE\": a file only in A", |b| {
                keep_time(&b.join("dir"), || fs::remove_file(b.join("dir").join(OsStr::from_bytes(b"\xff\xfe"))).unwrap());
            }),
            ("\"new\": a folder only in B", |b| fs::create_dir(b.join("new")).unwrap()),
            ("\"locked\": mode: 0000 in A, 0100 in B", |b| {
                fs::set_permissions(b.join("locked"), fs::Permissions::from_mode(0o100)).unwrap();
            }),
            ("\"dir/other.txt\": type: a file in A, a folder in B", |b| {
                keep_time(&b.join("dir"), || {
                    fs::remove_file(b.join("dir/other.txt")).unwrap();
                    fs::create_dir(b.join("dir/other.txt")).unwrap();
                });
            }),
            ("\"Trash/info/a.trashinfo\": content at byte 18: 0x2f in A, 0x3f in B", |b| {
                let path = b.join("Trash/info/a.trashinfo");
                keep_time(&path, || fs::write(&path, fs::read_to_string(&path).unwrap().replace("=/a", "=?a")).unwrap());
            }),
        ];
        for (expected, plant) in plants {
            let (_dir, a, b) = pair();
            plant(&b);
            assert_eq!(differences(&a, &b, None), [expected]);
        }
    }

    fn relink(root: &Path, target: &str) {
        let time = root.join("link").symlink_metadata().unwrap().modified().unwrap();
        fs::remove_file(root.join("link")).unwrap();
        std::os::unix::fs::symlink(target, root.join("link")).unwrap();
        fixture::set_time(&root.join("link"), time.duration_since(std::time::UNIX_EPOCH).unwrap()).unwrap();
    }

    #[test]
    fn a_hard_link_replaced_by_a_copy_is_found() {
        let (_dir, a, b) = pair();
        let time = b.join("two").symlink_metadata().unwrap().modified().unwrap();
        fs::remove_file(b.join("two")).unwrap();
        fs::write(b.join("two"), "x").unwrap();
        File::open(b.join("two")).unwrap().set_modified(time).unwrap();
        let found = differences(&a, &b, None);
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found[2].starts_with("\"two\": hard links: [\"one\", \"three\", \"two\"] in A, none in B"), "{found:?}");
    }

    #[test]
    fn times_during_the_run_equal_each_other_but_not_older_ones() {
        let (_dir, a, b) = pair();
        for root in [&a, &b] {
            keep_time(&root.join("Trash/info"), || fs::remove_file(root.join("Trash/info/a.trashinfo")).unwrap());
        }
        let since = Some(1_600_000_000_000_000_000);
        let now =
            |root: &Path, name: &str| File::open(root.join(name)).unwrap().set_modified(std::time::SystemTime::now()).unwrap();
        now(&a, "one");
        assert_eq!(differences(&a, &b, since).iter().filter(|d| d.contains("modified")).count(), 3);
        std::thread::sleep(std::time::Duration::from_millis(5));
        now(&b, "one");
        assert_eq!(differences(&a, &b, since), [""; 0]);
        assert_eq!(differences(&a, &b, None).len(), 3);
    }

    #[test]
    fn trash_info_dates_only_count_without_a_start_time() {
        let (_dir, a, b) = pair();
        let path = b.join("Trash/info/a.trashinfo");
        let rewrite = |from: &str, to: &str| {
            let text = fs::read_to_string(&path).unwrap().replace(from, to);
            keep_time(&path, || fs::write(&path, text).unwrap());
        };
        assert_eq!(differences(&a, &b, None), [""; 0]);
        // From 2019 on, so that A's date is fine.
        let since = Some(1_546_300_800_000_000_000);
        rewrite("2020-01-01T00", "2020-10-10T23");
        assert_eq!(differences(&a, &b, since), [""; 0]);
        assert_eq!(differences(&a, &b, None).len(), 1);
        let mut last = "2020-10-10T23:00:00";
        for wrong in [
            "1970-01-01T00:00:00",
            "2020-99-10T23:00:00",
            "2023-02-29T00:00:00",
            "2020-10-10T24:00:00",
            "2999-01-01T00:00:00",
            "2020/10/10 23:00:00",
            "",
        ] {
            rewrite(last, wrong);
            let found = differences(&a, &b, since);
            assert!(found.len() == 1 && found[0].contains("not during the run"), "{wrong}: {found:?}");
            last = if wrong.is_empty() { "DeletionDate=" } else { wrong };
        }
    }

    #[test]
    fn a_date_that_is_wrong_on_both_sides_is_still_wrong() {
        let (_dir, a, b) = pair();
        let found = differences(&a, &b, Some(1_600_000_000_000_000_000));
        assert_eq!(found, ["\"Trash/info/a.trashinfo\": trash info: no date from during the run in A, none either in B"]);
    }

    #[test]
    fn a_time_in_the_future_is_not_during_the_run() {
        let (_dir, a, b) = pair();
        let set = |root: &Path, ahead: u64| {
            let time = std::time::SystemTime::now() + std::time::Duration::from_secs(ahead);
            File::open(root.join("dir/file.txt")).unwrap().set_modified(time).unwrap();
        };
        set(&a, 0);
        set(&b, 1000);
        let found = differences(&a, &b, Some(1_546_300_800_000_000_000));
        assert!(found.len() == 1 && found[0].contains("modified"), "{found:?}");
    }

    #[test]
    fn renamed_entries_take_what_is_below_along() {
        let (_dir, a, b) = pair();
        keep_time(&b, || fs::rename(b.join("dir"), b.join("dir-1")).unwrap());
        let names = BTreeMap::from([("dir-1".into(), "dir".into())]);
        let side = |root: &Path, names| {
            let modes = unlock(root).unwrap();
            Side { tree: Tree::read(root).unwrap().with_modes(&modes).with_names(names), during: None }
        };
        assert_eq!(compare(&side(&a, &BTreeMap::new()), &side(&b, &names)), [""; 0]);
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date(b"2024-02-29T01:02:03").map(stamp).as_deref(), Some("2024-02-29 01:02:03.000000000"));
        assert_eq!(parse_date(b"1970-01-01T00:00:00"), Some(0));
        assert_eq!(parse_date(b"2023-02-29T00:00:00"), None);
    }

    #[test]
    fn stamps() {
        assert_eq!(stamp(1_709_164_800_000_000_001), "2024-02-29 00:00:00.000000001");
        assert_eq!(stamp(-1), "1969-12-31 23:59:59.999999999");
    }
}
