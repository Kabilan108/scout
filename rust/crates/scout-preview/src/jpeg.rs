//! JPEGs, scaled down while they are read: a photo at an eighth of its size takes a fraction of the work.

use image::metadata::Orientation;
use rune::raster_rgba_contain;
use rune_codecs::png::{EncodeOptions, FilterStrategy, encode_rgb8_with_options};
use scout_core::Cancel;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::{DecoderOptions, JpegScale};
use zune_jpeg::{CancelCheck, JpegDecoder};

use crate::images::{Loaded, MOST_SIDE, contained, limits, shrink, upright};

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

/// Progressive files are kept whole, as coefficients, until their last scan.
pub fn is_progressive(bytes: &[u8]) -> bool {
    open(bytes, &Cancel::default()).is_none_or(|decoder| decoder.buffers_all_coefficients() != Some(false))
}

/// `None` for what this can't do as well as Rune: CMYK and lossless files.
pub fn decode(bytes: &[u8], side: u32, cancel: &Cancel) -> Option<Loaded> {
    let mut decoder = open(bytes, cancel)?;
    if !matches!(decoder.input_colorspace()?, ColorSpace::YCbCr | ColorSpace::RGB | ColorSpace::Luma) {
        return None;
    }
    let (width, height) = decoder.dimensions()?;
    let original = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    let wanted = contained(original.0, original.1, side);
    let covers = |scale: &JpegScale| {
        decoder.scaled_dimensions(*scale).is_some_and(|(w, h)| w >= wanted.0 as usize && h >= wanted.1 as usize)
    };
    let scale = SCALES.into_iter().find(covers).filter(|_| wanted != original);
    let (width, height) = match scale {
        Some(scale) => decoder.scaled_dimensions(scale)?,
        None => (width, height),
    };
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    let options = decoder.options().jpeg_set_scale(scale);
    decoder.set_options(options);
    let rgb = decoder.decode().ok()?;

    let orientation = decoder.exif().and_then(|exif| Orientation::from_exif_chunk(exif)).unwrap_or(Orientation::NoTransforms);
    let small = match decoder.icc_profile().and_then(|profile| through_profile(width, height, &rgb, &profile, side)) {
        Some((w, h, rgba)) => shrink(w, h, &rgba, side)?,
        None => {
            let rgba: Vec<u8> = rgb.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect();
            shrink(width, height, &rgba, side)?
        }
    };
    Some(Loaded::still(upright(small, orientation)?, Some(original)))
}

/// Converts to sRGB with Rune's color engine, which only takes a profile inside an image file.
pub fn through_profile(width: u32, height: u32, rgb: &[u8], profile: &[u8], side: u32) -> Option<(u32, u32, Vec<u8>)> {
    let options =
        EncodeOptions { compression: 1, filter: FilterStrategy::None, iccp: Some(("icc", profile)), ..EncodeOptions::default() };
    let png = encode_rgb8_with_options(width, height, rgb, &options).ok()?;
    raster_rgba_contain(&png, side, side, limits()).ok()
}
