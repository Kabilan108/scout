//! JPEGs, scaled down while they are read: a photo at an eighth of its size takes a fraction of the work.

use image::metadata::Orientation;
use scout_core::Cancel;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::{DecoderOptions, JpegScale};
use zune_jpeg::{CancelCheck, JpegDecoder};

use crate::images::{Loaded, MOST_SIDE, contained, result_bytes, upright, within_limits};
use crate::raster::{ROWS, recolor};
use crate::shrink::Shrinker;

/// Smallest first.
const SCALES: [JpegScale; 7] = [
    JpegScale::Eighth,
    JpegScale::Quarter,
    JpegScale::ThreeEighths,
    JpegScale::Half,
    JpegScale::FiveEighths,
    JpegScale::ThreeQuarters,
    JpegScale::SevenEighths,
];

struct Stop(Cancel);

impl CancelCheck for Stop {
    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

fn open<'a>(bytes: &'a [u8], cancel: &Cancel) -> Option<JpegDecoder<ZCursor<&'a [u8]>>> {
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(MOST_SIDE as usize)
        .set_max_height(MOST_SIDE as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.set_cancel(Stop(cancel.clone()));
    decoder.decode_headers().ok()?;
    Some(decoder)
}

struct Plan {
    original: (u32, u32),
    /// The size it is decoded at.
    size: (u32, u32),
    scale: Option<JpegScale>,
}

fn plan(decoder: &JpegDecoder<ZCursor<&[u8]>>, side: u32) -> Option<Plan> {
    let number = |(width, height): (usize, usize)| Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?));
    let original = number(decoder.dimensions()?).filter(|&(width, height)| within_limits(width, height))?;
    let wanted = contained(original.0, original.1, side);
    if wanted == original {
        return Some(Plan { original, size: original, scale: None });
    }
    // None fits when little shrinking is wanted, nor for a lossless file, which has nothing to scale by.
    let fitting = SCALES.into_iter().find_map(|scale| {
        let size = number(decoder.scaled_dimensions(scale)?)?;
        (size.0 >= wanted.0 && size.1 >= wanted.1).then_some((scale, size))
    });
    Some(match fitting {
        Some((scale, size)) => Plan { original, size, scale: Some(scale) },
        None => Plan { original, size: original, scale: None },
    })
}

/// What [`decode`] takes, or Rune in its place, besides the file. `None` for a size that isn't stated or allowed.
pub fn decoding_bytes(bytes: &[u8], side: u32) -> Option<u64> {
    let mut decoder = open(bytes, &Cancel::default())?;
    let plan = plan(&decoder, side)?;
    let pixels = u64::from(plan.size.0) * u64::from(plan.size.1);
    let result = result_bytes(plan.original, side);
    if decoder.scaled_dimensions(JpegScale::Half).is_none() {
        // Lossless files are decoded straight to packed pixels.
        return Some(pixels * 4 + result);
    }
    // Progressive files are kept whole, as 16-bit coefficients, until their last scan.
    let progressive = decoder.buffers_all_coefficients() != Some(false);
    let planes: usize = decoder.raw_output().layout()?.iter().map(|plane| plane.byte_size).sum();
    let coefficients = if progressive { planes as u64 * 2 } else { 0 };
    // Planes, and the packed pixels made from them.
    let components = decoder.input_colorspace()?.num_components() as u64;
    Some(coefficients + pixels * (components + 3) + result)
}

/// Decodes here, or with `rune` what this can't do. Once cancelled, neither.
pub fn decode_or(bytes: &[u8], side: u32, cancel: &Cancel, rune: impl FnOnce() -> Option<Loaded>) -> Option<Loaded> {
    decode(bytes, side, cancel).or_else(|| if cancel.is_cancelled() { None } else { rune() })
}

/// `None` for CMYK files, whose inks this doesn't mix as Rune does.
pub fn decode(bytes: &[u8], side: u32, cancel: &Cancel) -> Option<Loaded> {
    let mut decoder = open(bytes, cancel)?;
    if !matches!(decoder.input_colorspace()?, ColorSpace::YCbCr | ColorSpace::RGB | ColorSpace::Luma) {
        return None;
    }
    let plan = plan(&decoder, side)?;
    let options = decoder.options().jpeg_set_scale(plan.scale);
    decoder.set_options(options);
    let rgb = decoder.decode().ok()?;

    let orientation = decoder.exif().and_then(|exif| Orientation::from_exif_chunk(exif)).unwrap_or(Orientation::NoTransforms);
    let profile = decoder.icc_profile();
    drop(decoder);
    let mut shrinker = Shrinker::new(plan.size.0, plan.size.1, side)?;
    let mut rgba = Vec::new();
    for (y, row) in rgb.chunks_exact(plan.size.0 as usize * 3).enumerate() {
        if y % ROWS == 0 && cancel.is_cancelled() {
            return None;
        }
        rgba.clear();
        rgba.extend(row.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]));
        shrinker.push(&rgba);
    }
    drop(rgb);
    let mut small = shrinker.finish()?;
    if profile.is_some() {
        recolor(small.0, &mut small.2, profile.as_deref(), None, cancel);
    }
    Some(Loaded::still(upright(small, orientation)?, Some(plan.original)))
}
