//! Extended attributes, access lists and modes of copies.

use std::ffi::OsStr;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;

use rustix::fs::{FileType, Mode, fchmod, flistxattr};
use rustix::io::{Errno, Result};

use super::run::{GetAttribute, SetAttribute};
use super::sys::Stat;
use crate::{display_name, os_message};

const ACCESS_LIST: &[u8] = b"system.posix_acl_access";
const ACCESS_LISTS: &[u8] = b"system.posix_acl_";

/// The user's own attributes and the access lists. The others belong to the system the file is on: labels, and
/// capabilities, which a copy doesn't get for the same reason that it isn't setuid.
#[derive(Default, PartialEq)]
pub(super) struct Attributes(Vec<(Vec<u8>, Vec<u8>)>);

impl Attributes {
    pub fn read(get: &GetAttribute, file: impl AsFd) -> Result<Self> {
        let names = match read_all(|buffer| flistxattr(&file, buffer)) {
            Err(Errno::OPNOTSUPP | Errno::NOSYS) => return Ok(Self::default()),
            other => other?,
        };
        let mut attributes = Vec::new();
        for name in names.split(|&b| b == 0) {
            if name.starts_with(b"user.") || name.starts_with(ACCESS_LISTS) {
                match read_all(|buffer| get(file.as_fd(), name, buffer)) {
                    Ok(value) => attributes.push((name.to_vec(), value)),
                    // Removed meanwhile.
                    Err(Errno::NODATA) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        // A list can take away the owner's right to write, which the others need. By name otherwise, since file systems
        // give them in any order, and these are compared.
        attributes.sort_by_cached_key(|(name, _)| (name.starts_with(ACCESS_LISTS), name.clone()));
        Ok(Self(attributes))
    }

    /// Gives a finished copy of `source` its attributes and then exactly its mode. Returns what the copy can't take:
    /// "copied without user.tag (Operation not supported)". `moving` is for a copy that replaces its source.
    pub fn finish(&self, set: &SetAttribute, copy: impl AsFd, source: &Stat, moving: bool) -> Option<String> {
        let mut lost = Vec::new();
        let mut why = None;
        let mut list_lost = false;
        for (name, value) in &self.0 {
            if let Err(error) = set(copy.as_fd(), name, value) {
                why.get_or_insert(error);
                lost.push(described(name));
                list_lost |= name == ACCESS_LIST;
            }
        }
        let mut mode = source.mode;
        // Without its list, the group bits would let in everyone the list kept out.
        if list_lost {
            mode -= Mode::RWXG | Mode::RWXO;
        }
        // A copy belongs to whoever made it, and must not lend that user's rights to others. A move keeps them where the
        // owner or the group stays.
        let made = Stat::of(&copy).ok().filter(|_| moving);
        if source.kind == FileType::RegularFile {
            if made.is_none_or(|made| made.uid != source.uid) {
                mode -= Mode::SUID;
            }
            if made.is_none_or(|made| made.gid != source.gid) {
                mode -= Mode::SGID;
            }
        }
        // After the list, whose write changes the mode. The source's mode agrees with its list, so this leaves the list as
        // it was. Some file systems have no modes to set, and the copy is complete without one.
        let _ = fchmod(&copy, mode);
        if moving {
            let kept = Stat::of(&copy).map_or(Mode::empty(), |made| made.mode);
            for (bit, name) in [(Mode::SUID, "its setuid bit"), (Mode::SGID, "its setgid bit")] {
                if source.mode.contains(bit) && !kept.contains(bit) {
                    why.get_or_insert(Errno::PERM);
                    lost.push(name.into());
                }
            }
        }
        let why = os_message(&why?.into());
        let alone = if list_lost { ", so only its owner has access" } else { "" };
        Some(format!("copied without {}{alone} ({why})", lost.join(", ")))
    }
}

fn described(name: &[u8]) -> String {
    match name {
        ACCESS_LIST => "its access control list".into(),
        name if name.starts_with(ACCESS_LISTS) => "its default access control list".into(),
        name => display_name(OsStr::from_bytes(name)),
    }
}

fn read_all(read: impl Fn(&mut [u8]) -> Result<usize>) -> Result<Vec<u8>> {
    loop {
        let mut bytes = vec![0; read(&mut [])?];
        if bytes.is_empty() {
            return Ok(bytes);
        }
        match read(&mut bytes) {
            // It has grown since.
            Err(Errno::RANGE) => {}
            other => {
                bytes.truncate(other?);
                return Ok(bytes);
            }
        }
    }
}
