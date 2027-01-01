//! Function names for the crash handler, read straight from the ELF file.
//!
//! `dladdr` only knows exported symbols, and a Rust program exports almost none. This reads the
//! full table with `pread` into a buffer the caller owns: no allocation, no locks, and a truncated
//! or replaced file is an error instead of a SIGBUS.

use std::os::fd::BorrowedFd;

const SYMBOL: usize = 24;
/// Symbols read at a time.
pub const TABLE_BYTES: usize = SYMBOL * 2048;
pub const NAME_BYTES: usize = 1024;

pub struct Scratch {
    table: [u8; TABLE_BYTES],
    name: [u8; NAME_BYTES],
}

impl Scratch {
    pub const fn new() -> Self {
        Scratch { table: [0; TABLE_BYTES], name: [0; NAME_BYTES] }
    }
}

struct Section {
    kind: u32,
    link: u32,
    offset: u64,
    size: u64,
}

/// The function covering `address`, an address as the file numbers them, and how far into it that is.
pub fn find<'a>(file: BorrowedFd, address: u64, scratch: &'a mut Scratch) -> Option<(&'a [u8], u64)> {
    const SYMTAB: u32 = 2;
    const DYNSYM: u32 = 11;
    let mut header = [0; 64];
    read_exact(file, &mut header, 0)?;
    // 64-bit little-endian only, which every machine scout is built for is.
    if &header[..6] != b"\x7fELF\x02\x01" {
        return None;
    }
    let sections = u64_at(&header, 40);
    let count = u16_at(&header, 60);
    let section = |index: u32| -> Option<Section> {
        let mut raw = [0; 64];
        read_exact(file, &mut raw, sections.checked_add(u64::from(index) * 64)?)?;
        Some(Section { kind: u32_at(&raw, 4), link: u32_at(&raw, 40), offset: u64_at(&raw, 24), size: u64_at(&raw, 32) })
    };
    // A stripped file only has the exported ones.
    for wanted in [SYMTAB, DYNSYM] {
        let Some(table) = (0..u32::from(count)).filter_map(section).find(|s| s.kind == wanted) else { continue };
        let Some((name, start)) = find_in(file, &table, address, &mut scratch.table) else { continue };
        let names = section(table.link)?;
        let read = rustix::io::retry_on_intr(|| {
            rustix::io::pread(file, &mut scratch.name[..], names.offset.saturating_add(u64::from(name)))
        })
        .ok()?;
        let end = scratch.name[..read].iter().position(|&b| b == 0).unwrap_or(read);
        return Some((&scratch.name[..end], address.wrapping_sub(start)));
    }
    None
}

fn find_in(file: BorrowedFd, table: &Section, address: u64, buffer: &mut [u8; TABLE_BYTES]) -> Option<(u32, u64)> {
    const FUNCTION: u8 = 2;
    let mut at = 0;
    while at < table.size {
        let want = usize::try_from(table.size - at).map_or(TABLE_BYTES, |left| left.min(TABLE_BYTES));
        let chunk = &mut buffer[..want / SYMBOL * SYMBOL];
        if chunk.is_empty() {
            return None;
        }
        read_exact(file, chunk, table.offset.checked_add(at)?)?;
        for symbol in chunk.as_chunks::<SYMBOL>().0 {
            let (start, size) = (u64_at(symbol, 8), u64_at(symbol, 16));
            if symbol[4] & 15 == FUNCTION && start <= address && address - start < size {
                return Some((u32_at(symbol, 0), start));
            }
        }
        at += chunk.len() as u64;
    }
    None
}

fn read_exact(file: BorrowedFd, buffer: &mut [u8], offset: u64) -> Option<()> {
    let mut done = 0;
    while done < buffer.len() {
        match rustix::io::pread(file, &mut buffer[done..], offset.checked_add(done as u64)?) {
            Ok(0) => return None,
            Ok(n) => done += n,
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return None,
        }
    }
    Some(())
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}
fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from(u16_at(bytes, at)) | u32::from(u16_at(bytes, at + 2)) << 16
}
fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from(u32_at(bytes, at)) | u64::from(u32_at(bytes, at + 4)) << 32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn files_that_are_not_elf_have_no_symbols() {
        let dir = tempfile::tempdir().unwrap();
        let mut scratch = Scratch::new();
        // Short, the wrong kind, and a header whose section table lies past the end.
        let mut lying = b"\x7fELF\x02\x01".to_vec();
        lying.resize(64, 0xff);
        for content in [b"".to_vec(), vec![b'x'; 200], lying] {
            let path = dir.path().join("file");
            std::fs::write(&path, content).unwrap();
            let file = std::fs::File::open(&path).unwrap();
            assert!(find(file.as_fd(), 0x1000, &mut scratch).is_none());
        }
    }
}
