//! Names that are random. Qt adds the file's inode number to a name that is taken in the trash
//! ("note.txt-82462217"). A bulk rename that can neither finish nor go back leaves a file as
//! ".note.txt.scout-rename-0123abcd", and a copy that can't be cleaned up is a ".scout-partial-".

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::Result;

const STAGING: [&[u8]; 2] = [b".scout-rename-", b".scout-partial-"];

/// Tells entries with one name apart, the same way in both trees.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Identity {
    origin: Vec<u8>,
    mode: u32,
    size: u64,
    modified: (i64, i64),
    content: Vec<u8>,
}

type Found = (Identity, OsString);

type Found = (Identity, OsString);

/// New names for the entries below `root` whose own are random: "note.txt-#1" and so on, ordered by
/// where each came from, then by what each is. Nothing changes on disk.
pub fn numbered(root: &Path) -> Result<BTreeMap<PathBuf, OsString>> {
    let trash = Path::new(".local/share/Trash");
    let (trashed, infos) = (trash.join("files"), trash.join("info"));
    // By folder and by the name without what is random in it.
    let mut groups: BTreeMap<(PathBuf, Vec<u8>), Vec<Found>> = BTreeMap::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(folder) = pending.pop() {
        for item in fs::read_dir(root.join(&folder))? {
            let name = item?.file_name();
            let path = folder.join(&name);
            let data = root.join(&path).symlink_metadata()?;
            if data.is_dir() {
                pending.push(path.clone());
            }
            let number = format!("-{}", data.ino());
            let in_trash = if folder == trashed { name.as_bytes().strip_suffix(number.as_bytes()) } else { None };
            let Some(plain) = in_trash.or_else(|| without_staging(name.as_bytes())) else { continue };
            let info = fs::read(root.join(&infos).join(with(&name, b".trashinfo"))).unwrap_or_default();
            let origin = info.split(|&b| b == b'\n').find(|l| l.starts_with(b"Path=")).unwrap_or_default().to_vec();
            let content = if data.is_file() && data.len() < 1 << 20 { fs::read(root.join(&path))? } else { Vec::new() };
            let modified = (data.mtime(), data.mtime_nsec());
            let identity = Identity { origin, mode: data.mode(), size: data.len(), modified, content };
            groups.entry((folder.clone(), plain.to_vec())).or_default().push((identity, name));
        }
    }
    let mut names = BTreeMap::new();
    for ((folder, plain), mut group) in groups {
        group.sort();
        for (i, (_, name)) in group.into_iter().enumerate() {
            let to = with(OsStr::from_bytes(&plain), format!("-#{}", i + 1).as_bytes());
            if folder == trashed {
                names.insert(infos.join(with(&name, b".trashinfo")), with(&to, b".trashinfo"));
            }
            names.insert(folder.join(name), to);
        }
    }
    Ok(names)
}

/// ".a.scout-rename" of ".a.scout-rename-0123abcd".
fn without_staging(name: &[u8]) -> Option<&[u8]> {
    let (start, digits) = name.split_at_checked(name.len().checked_sub(8)?)?;
    (digits.iter().all(u8::is_ascii_hexdigit) && STAGING.iter().any(|s| start.ends_with(s))).then(|| &start[..start.len() - 1])
}

fn with(name: &OsStr, end: &[u8]) -> OsString {
    OsString::from_vec([name.as_bytes(), end].concat())
}

/// Where a program says it moved `from`: "note.txt-82462217" becomes "note.txt-#".
pub fn without_number(from: &str, to: &str, trash: &str) -> String {
    let name = from.rsplit_once('/').map_or(from, |(_, name)| name);
    let plain = format!("{trash}/files/{name}");
    let number = to.strip_prefix(&plain).and_then(|rest| rest.strip_prefix('-'));
    if number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        format!("{plain}-#")
    } else {
        to.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_numbers_added_by_the_trash_are_dropped() {
        assert_eq!(without_number("/a/n.txt", "/t/files/n.txt-57", "/t"), "/t/files/n.txt-#");
        for (from, to) in
            [("/a/n-57", "/t/files/n-57"), ("/a/n", "/t/files/n (2)"), ("/a/n", "/x/files/n-57"), ("/a/n", "/t/files/n-")]
        {
            assert_eq!(without_number(from, to, "/t"), to);
        }
    }

    #[test]
    fn names_are_numbered_by_origin_then_content() {
        let root = tempfile::tempdir().unwrap();
        let path = |name: &str| root.path().join(".local/share/Trash").join(name);
        for folder in ["files", "info"] {
            fs::create_dir_all(path(folder)).unwrap();
        }
        // The same file trashed twice from the same place, one from elsewhere, and a name that only looks numbered.
        let mut names = Vec::new();
        for (i, (origin, content)) in [("/z/n", "b"), ("/a/n", "late"), ("/a/n", "a"), ("/b/n", "plain")].iter().enumerate() {
            fs::write(path("files/new"), content).unwrap();
            let ino = path("files/new").metadata().unwrap().ino();
            let name = if i == 3 { "n-7".to_owned() } else { format!("n-{ino}") };
            fs::File::open(path("files/new")).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
            fs::rename(path("files/new"), path(&format!("files/{name}"))).unwrap();
            fs::write(path(&format!("info/{name}.trashinfo")), format!("[Trash Info]\nPath={origin}\n")).unwrap();
            names.push(name);
        }
        fs::write(root.path().join(".x.scout-rename-0123abcd"), "").unwrap();
        fs::write(root.path().join(".x.scout-rename-notes"), "").unwrap();
        let numbered = numbered(root.path()).unwrap();
        let new = |path: String| numbered.get(Path::new(&path)).map(|n| n.to_str().unwrap());
        let trashed = |i: usize| new(format!(".local/share/Trash/files/{}", names[i]));
        assert_eq!([trashed(0), trashed(1), trashed(2), trashed(3)], [Some("n-#3"), Some("n-#2"), Some("n-#1"), None]);
        assert_eq!(new(format!(".local/share/Trash/info/{}.trashinfo", names[0])), Some("n-#3.trashinfo"));
        assert_eq!(new(".x.scout-rename-0123abcd".into()), Some(".x.scout-rename-#1"));
        assert_eq!(numbered.len(), 7);
    }
}
