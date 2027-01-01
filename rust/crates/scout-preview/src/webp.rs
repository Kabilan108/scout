//! Still WebP pictures, and animations as their first frame. Rune's parser and its lossless decoder are safe Rust, and count what they take. libwebp decodes
//! lossy pictures, which are most, in less than half the time.
//!
//! It never gets anything else. A lossless picture, or the alpha channel of a lossy one, can ask for 65,536 sets of
//! codes in 300 kB. libwebp makes room for them all, and reads them again whenever it gets more of the file.

use image::metadata::Orientation;
use rune_webp::{DecodeLimits, decode_first_frame_rgba8, decode_info, decode_rgba8_pixels};
use scout_core::Cancel;

use crate::Frame;
use crate::animation::{is_animated_webp, webp_bytes};
use crate::images::{Loaded, MOST_DECODED, MOST_PIXELS, MOST_SIDE, result_bytes, upright, within_limits};
use crate::libwebp::{Decoder, Progress};
use crate::raster::{ROWS, recolored};
use crate::shrink::Shrinker;
use crate::worker::SMALL;

/// What decoding for a square of `side` takes besides the file.
pub fn decoding_bytes(file: &[u8], size: (u32, u32), side: u32) -> u64 {
    // Each strip of the result has the profile in it while its colors are converted.
    let profile = chunk(file, b"ICCP").map_or(0, |chunk| chunk.len() as u64);
    let finished = u64::from(size.0) * u64::from(size.1) * 4 + result_bytes(size, side) + profile * 4;
    // Rune copies the metadata while it looks for the size.
    pixel_bytes(file, size).max(finished).max(metadata_bytes(file) + SMALL / 4)
}

pub fn metadata_bytes(file: &[u8]) -> u64 {
    [b"ICCP", b"EXIF"].into_iter().filter_map(|kind| chunk(file, kind)).map(|chunk| chunk.len() as u64).sum()
}

/// Until the pixels are there. For the codes of lossless pictures and channels, encoders need up to half of [`SMALL`].
fn pixel_bytes(file: &[u8], size: (u32, u32)) -> u64 {
    let pixels = u64::from(size.0) * u64::from(size.1);
    if is_animated_webp(file) {
        // Played, or only its first frame.
        return webp_bytes(file, size).max(pixels * 9 + SMALL / 4);
    }
    let is_lossy = chunk(file, b"VP8 ").is_some();
    match chunk(file, b"ALPH") {
        None if is_lossy => pixels * 4 + SMALL / 4,
        // Its codes and its pixels, and a copy of the chunk with a header.
        Some(alpha) => pixels * 6 + SMALL + alpha.len() as u64,
        None => pixels * 6 + SMALL,
    }
}

/// `None` for a damaged file, one that was cut short, or once cancelled.
pub fn decode(file: &[u8], side: u32, cancel: &Cancel) -> Option<Loaded> {
    let info = decode_info(file, budget(MOST_DECODED)?).ok()?;
    let (width, height) = info.dimensions();
    let (is_animated, has_profile) = (info.is_animated, info.icc_profile.is_some());
    // The copies it holds of the metadata can be as large as a picture.
    drop(info);
    let needed = pixel_bytes(file, (width, height));
    if !within_limits(width, height) || needed > MOST_DECODED {
        return None;
    }
    // Less than was stated, for what Rune holds without counting it.
    let most = needed - SMALL / 4;
    // Room for the result is only made once the codes are gone.
    let small = match chunk(file, b"VP8 ") {
        _ if is_animated => {
            // A lossy frame with an alpha channel is there twice, and counted once.
            let most = most - u64::from(width) * u64::from(height) * 4;
            let rgba = decode_first_frame_rgba8(file, [0; 4], budget(most)?).ok()?;
            shrunk(&rgba, width, Shrinker::new(width, height, side)?, cancel)?
        }
        Some(picture) => {
            let alpha = match chunk(file, b"ALPH") {
                Some(alpha) => Some(alpha_channel(&alpha[8..], (width, height), budget(most - alpha.len() as u64)?)?),
                None => None,
            };
            lossy(picture, alpha.as_deref(), (width, height), Shrinker::new(width, height, side)?, cancel)?
        }
        None => {
            let rgba = decode_rgba8_pixels(file, budget(most)?).ok()?;
            shrunk(&rgba, width, Shrinker::new(width, height, side)?, cancel)?
        }
    };
    let profile = chunk(file, b"ICCP").filter(|_| has_profile).map(|chunk| &chunk[8..]);
    let small = recolored(small, profile, None, cancel)?;
    let orientation = chunk(file, b"EXIF").and_then(|chunk| {
        let exif = &chunk[8..];
        Orientation::from_exif_chunk(exif.strip_prefix(b"Exif\0\0").unwrap_or(exif))
    });
    Some(Loaded::still(upright(small, orientation.unwrap_or(Orientation::NoTransforms)), Some((width, height))))
}

fn budget(bytes: u64) -> Option<DecodeLimits> {
    Some(DecodeLimits::new(MOST_SIDE, MOST_SIDE, MOST_PIXELS, usize::try_from(bytes).ok()?))
}

fn lossy(
    picture: &[u8],
    alpha: Option<&[u8]>,
    (width, height): (u32, u32),
    mut shrinker: Shrinker,
    cancel: &Cancel,
) -> Option<Frame> {
    let mut decoder = Decoder::new(picture, width, height)?;
    // Handed over in parts, so that a cancel is noticed between them and rows are used while the cache has them.
    let part = (picture.len() / 64).max(4096);
    let mut rgba = Vec::new();
    let mut taken = 0;
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        let progress = decoder.advance(part)?;
        for y in taken..decoder.finished_rows() {
            let row = decoder.row(y)?;
            let Some(alpha) = alpha else {
                shrinker.push_opaque(row);
                continue;
            };
            let clear = alpha.get(y * width as usize..)?;
            rgba.clear();
            rgba.extend(row.as_chunks::<3>().0.iter().zip(clear).flat_map(|(&[r, g, b], &a)| [r, g, b, a]));
            shrinker.push(&rgba);
        }
        taken = decoder.finished_rows();
        match progress {
            Progress::Done => return shrinker.finish(),
            Progress::Suspended if decoder.is_fed() => return None,
            Progress::Suspended => {}
        }
    }
}

/// Decoded in one call that can't be stopped. The header may say that there is no alpha, but only the pixels know.
fn shrunk(rgba: &[u8], width: u32, mut shrinker: Shrinker, cancel: &Cancel) -> Option<Frame> {
    for (y, row) in rgba.chunks_exact(width as usize * 4).enumerate() {
        if y % ROWS == 0 && cancel.is_cancelled() {
            return None;
        }
        shrinker.push(row);
    }
    shrinker.finish()
}

/// A byte for each pixel, from the contents of an `ALPH` chunk.
fn alpha_channel(chunk: &[u8], (width, height): (u32, u32), limits: DecodeLimits) -> Option<Vec<u8>> {
    let (&header, data) = chunk.split_first()?;
    let (method, filter, levels, reserved) = (header & 3, header >> 2 & 3, header >> 4 & 3, header >> 6);
    if levels > 1 || reserved != 0 {
        return None;
    }
    let across = width as usize;
    let mut alpha = match method {
        0 => data.get(..across * height as usize)?.to_vec(),
        1 => {
            // A lossless picture without its header, whose greens are the channel.
            let size = (width - 1) | (height - 1) << 14;
            let length = u32::try_from(data.len()).ok()?.checked_add(5)?;
            let padding = &[0][..length as usize % 2];
            let whole = length.checked_add(12 + padding.len() as u32)?;
            let header = [&b"RIFF"[..], &whole.to_le_bytes(), b"WEBPVP8L", &length.to_le_bytes(), &[0x2F], &size.to_le_bytes()];
            let file = [&header.concat(), data, padding].concat();
            let rgba = decode_rgba8_pixels(&file, limits).ok()?;
            rgba.as_chunks::<4>().0.iter().map(|pixel| pixel[1]).collect()
        }
        _ => return None,
    };
    if filter > 0 {
        unfilter(&mut alpha, across, filter);
    }
    Some(alpha)
}

/// Each byte is what the ones left of and above it don't tell: the left one (1), the one above (2) or both (3). The first
/// row only has a left one, and the first column only one above.
fn unfilter(alpha: &mut [u8], across: usize, filter: u8) {
    let mut left = 0u8;
    for byte in &mut alpha[..across] {
        left = left.wrapping_add(*byte);
        *byte = left;
    }
    for start in (across..alpha.len()).step_by(across) {
        let (above, row) = alpha[start - across..].split_at_mut(across);
        let mut left = above[0];
        let mut corner = above[0];
        for (byte, &above) in row[..across].iter_mut().zip(&*above) {
            let expected = match filter {
                1 => left,
                2 => above,
                _ => (i16::from(left) + i16::from(above) - i16::from(corner)).clamp(0, 255) as u8,
            };
            left = expected.wrapping_add(*byte);
            corner = above;
            *byte = left;
        }
    }
}

/// The first chunk of this kind with its header of 8 bytes. Encoders write some without the flag that announces them.
/// What follows the end that the file states isn't part of the picture.
fn chunk<'a>(file: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    let length = u32::from_le_bytes(file.get(4..8)?.try_into().ok()?) as usize;
    let mut rest = file.get(12..length.checked_add(8)?)?;
    loop {
        let length = u32::from_le_bytes(rest.get(4..8)?.try_into().ok()?) as usize;
        let end = length.checked_add(8)?;
        let chunk = rest.get(..end)?;
        if chunk.starts_with(kind) {
            return Some(chunk);
        }
        rest = rest.get(end.checked_next_multiple_of(2)?..)?;
    }
}
