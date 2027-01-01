//! Names that are random. A bulk rename that can neither finish nor go back leaves a file as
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
    mode: u32,
    size: u64,
    modified: (i64, i64),
    content: Vec<u8>,
}

type Found = (Identity, OsString);

/// New names for the entries below `root` whose own are random: ".a.scout-rename-#1" and so on, ordered
/// by what each is. Nothing changes on disk.
pub fn numbered(root: &Path) -> Result<BTreeMap<PathBuf, OsString>> {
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
            let Some(plain) = without_staging(name.as_bytes()) else { continue };
            let content = if data.is_file() && data.len() < 1 << 20 { fs::read(root.join(&path))? } else { Vec::new() };
            let modified = (data.mtime(), data.mtime_nsec());
            let identity = Identity { mode: data.mode(), size: data.len(), modified, content };
            groups.entry((folder.clone(), plain.to_vec())).or_default().push((identity, name));
        }
    }
    let mut names = BTreeMap::new();
    for ((folder, plain), mut group) in groups {
        group.sort();
        for (i, (_, name)) in group.into_iter().enumerate() {
            let to = with(OsStr::from_bytes(&plain), format!("-#{}", i + 1).as_bytes());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_numbered_by_content() {
        let root = tempfile::tempdir().unwrap();
        let hidden = [".x.scout-rename-0123abcd", ".x.scout-rename-00000000", ".x.scout-partial-0123abcd"];
        for (name, content) in hidden.into_iter().zip(["b", "a", "c"]).chain([(".x.scout-rename-notes", ""), ("n-57", "")]) {
            fs::write(root.path().join(name), content).unwrap();
            fs::File::open(root.path().join(name)).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
        }
        let numbered = numbered(root.path()).unwrap();
        let new = hidden.map(|name| numbered.get(Path::new(name)).and_then(|n| n.to_str()));
        assert_eq!(new, [Some(".x.scout-rename-#2"), Some(".x.scout-rename-#1"), Some(".x.scout-partial-#1")]);
        assert_eq!(numbered.len(), 3);
    }
}
