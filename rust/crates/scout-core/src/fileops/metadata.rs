//! Extended attributes, access lists and modes of copies.

use std::ffi::OsStr;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;

use rustix::fs::{FileType, Mode, fchmod};
use rustix::io::{Errno, Result};

use super::run::Host;
use super::sys::Stat;
use crate::entry::owner_group;
use crate::{display_name, os_message};

const ACCESS_LIST: &[u8] = b"system.posix_acl_access";
const ACCESS_LISTS: &[u8] = b"system.posix_acl_";

/// The user's own attributes and the access lists. The others belong to the system the file is on: labels, and
/// capabilities, which a copy doesn't get for the same reason that it isn't setuid.
#[derive(Default, PartialEq)]
pub(super) struct Attributes {
    copied: Vec<(Vec<u8>, Vec<u8>)>,
    capabilities: bool,
}

impl Attributes {
    pub fn read(host: &Host, file: impl AsFd) -> Result<Self> {
        let names = match read_all(|buffer| (host.list_attributes)(file.as_fd(), buffer)) {
            Err(Errno::OPNOTSUPP | Errno::NOSYS) => return Ok(Self::default()),
            other => other?,
        };
        let mut attributes = Vec::new();
        for name in names.split(|&b| b == 0) {
            if name.starts_with(b"user.") || name.starts_with(ACCESS_LISTS) {
                match read_all(|buffer| (host.get_attribute)(file.as_fd(), name, buffer)) {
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
        Ok(Self { copied: attributes, capabilities: names.split(|&b| b == 0).any(|name| name == b"security.capability") })
    }

    /// Gives a finished copy of `source` its group, its attributes and then its mode. Returns what the copy can't take:
    /// "copied without user.tag (Operation not supported)". `moving` is for a copy that replaces its source.
    pub fn finish(&self, host: &Host, copy: impl AsFd, source: &Stat, moving: bool) -> Vec<String> {
        let copy = copy.as_fd();
        // The group's rights were meant for the original's group, which the user may give the copy if they are in it, as
        // `cp -p` does. Before the mode, since this can take away setuid and setgid.
        let mut made = Stat::of(copy).ok();
        let mut refused = Errno::PERM;
        if made.is_some_and(|made| made.gid != source.gid) {
            refused = (host.set_group)(copy, source.gid).err().unwrap_or(refused);
            made = Stat::of(copy).ok();
        }
        let group_kept = made.is_some_and(|made| made.gid == source.gid);

        let mut lost = Vec::new();
        let mut why = None;
        let mut list_lost = false;
        let mut default_narrowed = false;
        for (name, value) in &self.copied {
            // Or the new group would have the old one's rights until the mode is set, and with a folder's default list for
            // good, in all that is made there.
            let narrowed = (name.starts_with(ACCESS_LISTS) && !group_kept).then(|| narrowed_list(value));
            if let Err(error) = (host.set_attribute)(copy, name, narrowed.as_ref().unwrap_or(value)) {
                why.get_or_insert(error);
                lost.push(described(name));
                list_lost |= name == ACCESS_LIST;
            } else if name != ACCESS_LIST {
                default_narrowed |= narrowed.is_some_and(|narrowed| narrowed != *value);
            }
        }
        if moving && self.capabilities {
            why.get_or_insert(Errno::PERM);
            lost.push("its file capabilities".into());
        }
        let mut mode = source.mode;
        // Without its list, the group bits would let in everyone the list kept out.
        if list_lost {
            mode -= Mode::RWXG | Mode::RWXO;
        }
        // In another group, its members get no more than everybody else.
        let narrowed = mode - (Mode::RWXG - Mode::from_raw_mode((mode & Mode::RWXO).as_raw_mode() << 3));
        let group_narrowed = !group_kept && (narrowed != mode || default_narrowed);
        if !group_kept {
            mode = narrowed;
        }
        // A copy belongs to whoever made it, and must not lend that user's rights to others. A move keeps them where the
        // owner or the group stays. A folder's setgid bit hands its group on to what is made in it, so it only stays with
        // that group.
        let is_file = source.kind == FileType::RegularFile;
        if is_file && !(moving && made.is_some_and(|made| made.uid == source.uid)) {
            mode -= Mode::SUID;
        }
        if !group_kept || (is_file && !moving) {
            mode -= Mode::SGID;
        }
        // After the list, whose write changes the mode. This leaves the list as it was set. Some file systems have no modes
        // to set, and the copy is complete without one.
        let _ = fchmod(copy, mode);
        if moving {
            let kept = Stat::of(copy).map_or(Mode::empty(), |made| made.mode);
            for (bit, name) in [(Mode::SUID, "its setuid bit"), (Mode::SGID, "its setgid bit")] {
                if source.mode.contains(bit) && !kept.contains(bit) {
                    why.get_or_insert(Errno::PERM);
                    lost.push(name.into());
                }
            }
        }
        let mut said = Vec::new();
        if let Some(why) = why {
            let alone = if list_lost { ", so only its owner has access" } else { "" };
            said.push(format!("copied without {}{alone} ({})", lost.join(", "), os_message(&why.into())));
        }
        if group_narrowed {
            let name = |group: u32| owner_group(0, group).1;
            let new = made.map_or("its new group".into(), |made| format!("group {}", name(made.gid)));
            let why = os_message(&refused.into());
            said.push(format!("copied without its group {}, so {new} gets only what others get ({why})", name(source.gid)));
        }
        said
    }
}

/// The access list in which the group has no more than everybody else, as changing the mode afterwards would leave it: that
/// changes the most that anyone but the owner may do, and the group's own rights only where the list names nobody else.
fn narrowed_list(list: &[u8]) -> Vec<u8> {
    const GROUP: u16 = 0x04;
    const MOST: u16 = 0x10;
    const OTHERS: u16 = 0x20;
    // After the version, for each entry: what it is for, its rights, and the user or group, in little endian.
    const VERSION: usize = 4;
    const ENTRY: usize = 8;
    let mut list = list.to_vec();
    let number = |entry: &[u8], at: usize| u16::from_le_bytes([entry[at], entry[at + 1]]);
    let entries = || list.get(VERSION..).unwrap_or_default().as_chunks::<ENTRY>().0.iter();
    let place = |tag: u16| entries().position(|entry| number(entry, 0) == tag);
    if let Some((others, group)) = place(OTHERS).zip(place(MOST).or_else(|| place(GROUP))) {
        let rights = |index: usize| VERSION + index * ENTRY + 2;
        let narrowed = number(&list, rights(group)) & number(&list, rights(others));
        list[rights(group)..][..2].copy_from_slice(&narrowed.to_le_bytes());
    }
    list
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
