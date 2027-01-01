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
        let mut mode = source.mode;
        let mut listed = false;
        let mut group_narrowed = false;
        for (name, value) in &self.copied {
            // In another group, its members get no more than everybody else. A folder's default list counts too, for what is
            // made there later.
            let narrowed = if name.starts_with(ACCESS_LISTS) && !group_kept { narrowed(value) } else { None };
            if let Err(error) = (host.set_attribute)(copy, name, narrowed.as_ref().map_or(value, |narrowed| &narrowed.list)) {
                why.get_or_insert(error);
                lost.push(described(name));
                list_lost |= name == ACCESS_LIST;
            } else if let Some(narrowed) = narrowed {
                group_narrowed |= narrowed.is_less;
                if name == ACCESS_LIST {
                    listed = true;
                    mode = (mode - Mode::RWXG) | narrowed.group_bits;
                }
            }
        }
        if moving && self.capabilities {
            why.get_or_insert(Errno::PERM);
            lost.push("its file capabilities".into());
        }
        // Without its list, the group bits would let in everyone the list kept out.
        if list_lost {
            mode -= Mode::RWXG | Mode::RWXO;
        }
        // Without a list, or with one in a form this doesn't know, the mode is what keeps the new group out.
        if !group_kept && !listed {
            let narrowed = mode - (Mode::RWXG - Mode::from_raw_mode((mode & Mode::RWXO).as_raw_mode() << 3));
            group_narrowed |= narrowed != mode;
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
        // After the list, whose write changes the mode. The two agree, so this leaves the list as it was set, unless its form
        // isn't known. Some file systems have no modes to set, and the copy is complete without one.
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

/// An access list whose group has no more rights than everybody else.
struct Narrowed {
    list: Vec<u8>,
    /// What the mode says about the group with this list.
    group_bits: Mode,
    /// The group may now do less.
    is_less: bool,
}

/// Only changes the group's own entry, and the most that anyone but the owner may do to what the others still need. Named users
/// and groups keep their rights. `None` for a list in a form this doesn't know.
fn narrowed(list: &[u8]) -> Option<Narrowed> {
    const OWNER: u16 = 0x01;
    const NAMED_USER: u16 = 0x02;
    const GROUP: u16 = 0x04;
    const NAMED_GROUP: u16 = 0x08;
    const MOST: u16 = 0x10;
    const OTHERS: u16 = 0x20;
    // After the version, for each entry: what it is for, its rights, and the user or group, in little endian.
    const VERSION: [u8; 4] = [2, 0, 0, 0];
    const ENTRY: usize = 8;
    let (entries, []) = list.strip_prefix(&VERSION)?.as_chunks::<ENTRY>() else { return None };
    let (mut group, mut most, mut others, mut named) = (None, None, None, 0);
    for (i, &[tag, tag_high, rights, rights_high, ..]) in entries.iter().enumerate() {
        let rights = u16::from_le_bytes([rights, rights_high]);
        match u16::from_le_bytes([tag, tag_high]) {
            OWNER => {}
            NAMED_USER | NAMED_GROUP => named |= rights,
            GROUP => group = Some((i, rights)),
            MOST => most = Some((i, rights)),
            OTHERS => others = Some(rights),
            _ => return None,
        }
    }
    let ((group, had), others) = group.zip(others)?;
    let left = had & others;
    let is_less = had & !others & most.map_or(7, |(_, rights)| rights) != 0;
    let mut list = list.to_vec();
    let mut set =
        |entry: usize, rights: u16| list[VERSION.len() + entry * ENTRY + 2..][..2].copy_from_slice(&rights.to_le_bytes());
    // Also what the group may not do for now, which someone may allow later.
    set(group, left);
    let mut shown = left;
    if let Some((most, rights)) = most {
        shown = if is_less { rights & (named | left) } else { rights };
        set(most, shown);
    }
    Some(Narrowed { list, group_bits: Mode::from_raw_mode(u32::from(shown & 7) << 3), is_less })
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
