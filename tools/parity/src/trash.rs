//! Names in a trash. Qt adds the file's inode number to a name that is taken ("note.txt-82462217"),
//! which differs from run to run.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use crate::Result;

/// "note.txt" of "note.txt-82462217". Shorter numbers are left alone: they are more likely part of the name.
fn without_inode(name: &[u8]) -> Option<&[u8]> {
    let dash = name.iter().rposition(|&b| b == b'-')?;
    (name.len() - dash > 5 && dash > 0 && name[dash + 1..].iter().all(u8::is_ascii_digit)).then(|| &name[..dash])
}

/// Renames "note.txt-82462217" to "note.txt-#1" and so on, ordered by where each came from, along with its info file.
pub fn number_names(trash: &Path) -> Result<()> {
    let (files, infos) = (trash.join("files"), trash.join("info"));
    if !files.is_dir() || !infos.is_dir() {
        return Ok(());
    }
    let mut by_name: BTreeMap<Vec<u8>, Vec<(Vec<u8>, OsString)>> = BTreeMap::new();
    for item in fs::read_dir(&files)? {
        let name = item?.file_name();
        if let Some(plain) = without_inode(name.as_bytes()) {
            let info = fs::read(infos.join(with(&name, b".trashinfo"))).unwrap_or_default();
            let origin = info.split(|&b| b == b'\n').find(|l| l.starts_with(b"Path=")).unwrap_or_default().to_vec();
            by_name.entry(plain.to_vec()).or_default().push((origin, name));
        }
    }
    for (plain, mut names) in by_name {
        names.sort();
        for (i, (_, name)) in names.iter().enumerate() {
            let to = with(OsStr::from_bytes(&plain), format!("-#{}", i + 1).as_bytes());
            fs::rename(files.join(name), files.join(&to))?;
            let info = infos.join(with(name, b".trashinfo"));
            if info.exists() {
                fs::rename(info, infos.join(with(&to, b".trashinfo")))?;
            }
        }
    }
    Ok(())
}

fn with(name: &OsStr, end: &[u8]) -> OsString {
    OsString::from_vec([name.as_bytes(), end].concat())
}

/// The same for a path a program printed: the number becomes "#".
pub fn without_number(path: &str, trash: &str) -> String {
    let Some(name) = path.strip_prefix(trash).and_then(|p| p.strip_prefix("/files/")) else { return path.to_owned() };
    let (first, rest) = name.split_once('/').map_or((name, String::new()), |(first, rest)| (first, format!("/{rest}")));
    match without_inode(first.as_bytes()) {
        Some(plain) => format!("{trash}/files/{}-#{rest}", String::from_utf8_lossy(plain)),
        None => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_inode_numbers_are_dropped() {
        assert_eq!(without_number("/t/files/a.txt-82462217/in", "/t"), "/t/files/a.txt-#/in");
        for kept in ["/t/files/a-2024", "/t/files/a.txt (2)", "/x/files/a-82462217", "/t/files/-82462217"] {
            assert_eq!(without_number(kept, "/t"), kept);
        }
    }

    #[test]
    fn names_are_numbered_by_origin() {
        let trash = tempfile::tempdir().unwrap();
        for folder in ["files", "info"] {
            fs::create_dir(trash.path().join(folder)).unwrap();
        }
        for (name, origin) in [("n-111111", "/z/n"), ("n-999999", "/a/n"), ("n", "/b/n")] {
            fs::write(trash.path().join("files").join(name), origin).unwrap();
            fs::write(trash.path().join(format!("info/{name}.trashinfo")), format!("[Trash Info]\nPath={origin}\n")).unwrap();
        }
        number_names(trash.path()).unwrap();
        let read = |name: &str| fs::read_to_string(trash.path().join(name)).unwrap();
        assert_eq!((read("files/n-#1"), read("files/n-#2"), read("files/n")), ("/a/n".into(), "/z/n".into(), "/b/n".into()));
        assert!(read("info/n-#1.trashinfo").contains("Path=/a/n"));
    }
}
