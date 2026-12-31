//! Still WebP pictures. libwebp decodes them, once Rune's parser, which is safe Rust, has found the file sound and the
//! size within the limits.

use image::metadata::Orientation;
use rune_webp::DecodeLimits;
use scout_core::Cancel;

use crate::images::{Loaded, MOST_DECODED, MOST_PIXELS, MOST_SIDE, upright, within_limits};
use crate::libwebp::{Decoder, Progress};
use crate::raster::recolored;
use crate::shrink::Shrinker;

/// Bytes for each pixel that decoding takes at most: RGB, or RGBA, the alpha channel by itself, and all pixels of a
/// lossless picture or channel once more.
pub fn bytes_per_pixel(file: &[u8]) -> u64 {
    // Only this chunk without any other says that the picture is neither.
    if file.get(12..16) == Some(b"VP8 ") { 4 } else { 9 }
}

/// `None` for a damaged file, one that was cut short, or once cancelled.
pub fn decode(file: &[u8], side: u32, cancel: &Cancel) -> Option<Loaded> {
    let most = usize::try_from(MOST_DECODED).ok()?;
    let info = rune_webp::decode_info(file, DecodeLimits::new(MOST_SIDE, MOST_SIDE, MOST_PIXELS, most)).ok()?;
    let (width, height) = info.dimensions();
    let needed = u64::from(width) * u64::from(height) * bytes_per_pixel(file);
    if info.is_animated || !within_limits(width, height) || needed > MOST_DECODED {
        return None;
    }
    let mut shrinker = Shrinker::new(width, height, side)?;
    let mut decoder = Decoder::new(file, width, height, info.has_alpha)?;
    // Handed over in parts, so that a cancel is noticed between them and rows are used while the cache has them.
    let part = (file.len() / 64).max(4096);
    let mut taken = 0;
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        let progress = decoder.advance(part)?;
        for y in taken..decoder.finished_rows() {
            let row = decoder.row(y)?;
            if info.has_alpha { shrinker.push(row) } else { shrinker.push_opaque(row) }
        }
        taken = decoder.finished_rows();
        match progress {
            Progress::Done => break,
            Progress::Suspended if decoder.is_fed() => return None,
            Progress::Suspended => {}
        }
    }
    drop(decoder);
    let small = recolored(shrinker.finish()?, info.icc_profile.as_deref(), None, cancel)?;
    let orientation = exif(file).and_then(Orientation::from_exif_chunk).unwrap_or(Orientation::NoTransforms);
    Some(Loaded::still(upright(small, orientation), Some((width, height))))
}

/// Some programs write the chunk without the flag that announces it.
fn exif(file: &[u8]) -> Option<&[u8]> {
    let mut rest = file.get(12..)?;
    loop {
        let (header, after) = rest.split_at_checked(8)?;
        let length = u32::from_le_bytes(header[4..].try_into().ok()?) as usize;
        let chunk = after.get(..length)?;
        if header.starts_with(b"EXIF") {
            return Some(chunk.strip_prefix(b"Exif\0\0").unwrap_or(chunk));
        }
        rest = after.get(length.checked_next_multiple_of(2)?..)?;
    }
}
