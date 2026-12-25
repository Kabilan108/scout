//! Files for a run, described in JSON and the same every time, times included.

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::fs::{AtFlags, CWD, Mode, Timespec, Timestamps};
use serde::Deserialize;

use crate::Result;

/// 2020-03-01 12:00:00 UTC. Every entry without a time of its own is a minute newer than the one before.
pub const FIRST: Duration = Duration::new(1_583_064_000, 123_456_789);

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    /// Relative. A slash at the end makes a folder. "%ff" stands for that byte.
    pub path: String,
    pub text: Option<String>,
    /// This many bytes that don't repeat, instead of `text`.
    pub bytes: Option<usize>,
    /// Target of a symlink, taken as it is.
    pub link: Option<String>,
    /// An earlier path this is a hard link to.
    pub same_as: Option<String>,
    #[serde(default)]
    pub pipe: bool,
    /// Octal, "0644".
    pub mode: Option<String>,
    /// Seconds since the epoch.
    pub modified: Option<u64>,
}

pub fn decode(path: &str) -> Result<PathBuf> {
    let mut bytes = Vec::new();
    let mut rest = path.as_bytes();
    while let [first, tail @ ..] = rest {
        rest = tail;
        if *first == b'%' {
            let digits = tail.get(..2).and_then(|d| std::str::from_utf8(d).ok()).ok_or_else(|| format!("{path}: a bare %"))?;
            bytes.push(u8::from_str_radix(digits, 16)?);
            rest = &tail[2..];
        } else {
            bytes.push(*first);
        }
    }
    let decoded = PathBuf::from(OsString::from_vec(bytes));
    let stays_inside = decoded.components().all(|c| matches!(c, std::path::Component::Normal(_)));
    if stays_inside { Ok(decoded) } else { Err(format!("{path}: must be relative and without ..").into()) }
}

pub fn set_time(path: &Path, time: Duration) -> Result<()> {
    let time = Timespec { tv_sec: i64::try_from(time.as_secs())?, tv_nsec: i64::from(time.subsec_nanos()) };
    let times = Timestamps { last_access: time, last_modification: time };
    Ok(rustix::fs::utimensat(CWD, path, &times, AtFlags::SYMLINK_NOFOLLOW)?)
}

/// `root` must exist, and gets a fixed time as well. Missing parent folders are made too.
pub fn build(root: &Path, items: &[Item]) -> Result<()> {
    let mut finish: Vec<(PathBuf, Duration, Option<u32>)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let relative = decode(&item.path)?;
        let path = root.join(&relative);
        let is_folder = item.path.ends_with('/');
        for parent in relative.ancestors().skip(usize::from(!is_folder)).filter(|p| !p.as_os_str().is_empty()) {
            let folder = root.join(parent);
            if !folder.is_dir() {
                fs::create_dir_all(&folder)?;
            }
            if !finish.iter().any(|(done, ..)| *done == folder) {
                finish.push((folder, FIRST, Some(0o755)));
            }
        }
        if let Some(target) = &item.link {
            symlink(target, &path)?;
        } else if let Some(first) = &item.same_as {
            fs::hard_link(root.join(decode(first)?), &path)?;
        } else if item.pipe {
            rustix::fs::mknodat(CWD, &path, rustix::fs::FileType::Fifo, Mode::from_raw_mode(0o644), 0)?;
        } else if let Some(size) = item.bytes {
            fs::write(&path, noise(size))?;
        } else if !is_folder {
            fs::write(&path, item.text.as_deref().unwrap_or(""))?;
        }
        let mode = item.mode.as_deref().map(|m| u32::from_str_radix(m, 8)).transpose()?;
        let default =
            if item.link.is_some() || item.same_as.is_some() { None } else { Some(if is_folder { 0o755 } else { 0o644 }) };
        let time = item.modified.map_or(FIRST + Duration::from_secs(60 * index as u64), Duration::from_secs);
        finish.retain(|(done, ..)| *done != path);
        // A hard link keeps the time and mode of the first name.
        if item.same_as.is_none() {
            finish.push((path, time, mode.or(default)));
        }
    }
    // The deepest first, since making an entry changes its folder's time, and a locked folder hides what's in it.
    finish.sort_by_key(|(path, ..)| std::cmp::Reverse(path.components().count()));
    for (path, time, mode) in finish {
        if let Some(mode) = mode {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        }
        set_time(&path, time)?;
    }
    set_time(root, FIRST)
}

fn noise(size: usize) -> Vec<u8> {
    let mut random = Random(size as u64);
    let mut out: Vec<u8> = std::iter::repeat_with(|| random.next().to_le_bytes()).take(size / 8 + 1).flatten().collect();
    out.truncate(size);
    out
}

/// splitmix64: small, and the same everywhere.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n.max(1) as u64).unwrap_or(0)
    }
    pub fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.below(from.len())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside() {
        assert_eq!(decode("a%20b/c").unwrap(), Path::new("a b/c"));
        for outside in ["/etc", "../x", "a/../b", "a%", "a%2e%2e/%2e%2e", "%2fetc"] {
            assert!(decode(outside).is_err() || decode(outside).unwrap().starts_with("a.."), "{outside}");
        }
    }
}
