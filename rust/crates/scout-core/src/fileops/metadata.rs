//! Extended attributes, access lists and modes of copies.

use std::os::fd::AsFd;

use rustix::fs::{Mode, XattrFlags, fchmod, fgetxattr, flistxattr, fsetxattr};
use rustix::io::{Errno, Result};

const ACCESS_LIST: &[u8] = b"system.posix_acl_access";
const ACCESS_LISTS: &[u8] = b"system.posix_acl_";

/// The user's own attributes and the access lists. The others belong to the system the file is on: labels, and
/// capabilities, which a copy doesn't get for the same reason that it isn't setuid.
#[derive(Default)]
pub(super) struct Attributes(Vec<(Vec<u8>, Vec<u8>)>);

impl Attributes {
    pub fn read(file: impl AsFd) -> Result<Self> {
        let names = match read_all(|buffer| flistxattr(&file, buffer)) {
            Err(Errno::OPNOTSUPP | Errno::NOSYS) => return Ok(Self::default()),
            other => other?,
        };
        let mut attributes = Vec::new();
        for name in names.split(|&b| b == 0) {
            if name.starts_with(b"user.") || name.starts_with(ACCESS_LISTS) {
                match read_all(|buffer| fgetxattr(&file, name, buffer)) {
                    Ok(value) => attributes.push((name.to_vec(), value)),
                    // Removed meanwhile.
                    Err(Errno::NODATA) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        // A list can take away the owner's right to write, which the others need.
        attributes.sort_by_key(|(name, _)| name.starts_with(ACCESS_LISTS));
        Ok(Self(attributes))
    }

    /// Gives a finished copy its attributes and exactly this mode. What its file system doesn't know is left out.
    pub fn apply(&self, copy: impl AsFd, mut mode: Mode) -> Result<()> {
        for (name, value) in &self.0 {
            match fsetxattr(&copy, name.as_slice(), value, XattrFlags::empty()) {
                Ok(()) => {}
                // Without its list, the mode alone could let in the group, and anyone the list was there to keep out.
                Err(Errno::OPNOTSUPP | Errno::NOSYS | Errno::INVAL) if name == ACCESS_LIST => mode -= Mode::RWXG | Mode::RWXO,
                Err(Errno::OPNOTSUPP | Errno::NOSYS) => {}
                // In a container, a list can name users that don't exist there.
                Err(Errno::INVAL) if name.starts_with(ACCESS_LISTS) => {}
                Err(error) => return Err(error),
            }
        }
        // Some file systems have no modes to set. The copy is complete without them.
        let _ = fchmod(&copy, mode);
        Ok(())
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
