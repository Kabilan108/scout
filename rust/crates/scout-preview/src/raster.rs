//! Decoders for everything but JPEG, each within [`MOST_DECODED`] bytes.

use std::io::{self, BufRead, Read, Seek, SeekFrom};
use std::sync::Arc;

use image::metadata::Orientation;
use image::{ColorType, ImageDecoder, ImageFormat, ImageReader};
use jxl_oxide::{AllocTracker, CropInfo, EnumColourEncoding, InitializeResult, JxlImage, JxlThreadPool, RenderingIntent};
use rune::{ImageLimits, raster_rgba_contain};
use rune_codecs::AlphaMode;
use rune_codecs::png::{Cicp, EncodeOptions, FilterStrategy, PngStreamReader, encode_rgba8_with_options};
use scout_core::Cancel;
use tiff::decoder::{Decoder, DecodingResult};
use tiff::tags::Tag;

use crate::Frame;
use crate::images::{Loaded, MOST_DECODED, MOST_PIXELS, MOST_SIDE, blank, frame, limits, result_bytes, upright, within_limits};
use crate::shrink::Shrinker;

/// Rows between looks at `cancel`.
pub const ROWS: usize = 64;

/// PNGs, read row by row. One with a second set of frames shows the picture other programs see.
pub fn png(bytes: &[u8], side: u32, size: Option<(u32, u32)>, cancel: &Cancel) -> Option<Loaded> {
    const MOST_ROW: usize = 16 * 1024 * 1024;
    let (width, height) = size?;
    if is_interlaced(bytes) {
        return contain(bytes, side, size, limits());
    }
    let row_limits = rune_codecs::DecodeLimits::new(MOST_SIDE, MOST_SIDE, MOST_PIXELS, MOST_ROW);
    let mut reader = PngStreamReader::new(bytes, row_limits).ok()?;
    let mut shrinker = Shrinker::new(width, height, side)?;
    let opaque = reader.info().is_opaque();
    let mut row = vec![0; width as usize * if opaque { 3 } else { 4 }];
    for y in 0.. {
        if y % ROWS == 0 && cancel.is_cancelled() {
            return None;
        }
        if opaque && reader.next_row_rgb8(&mut row).ok()? {
            shrinker.push_opaque(&row);
        } else if !opaque && reader.next_row_rgba8(AlphaMode::Straight, &mut row).ok()? {
            shrinker.push(&row);
        } else {
            break;
        }
    }
    let info = reader.info();
    let small = recolored(shrinker.finish()?, info.icc_profile(), info.cicp, cancel)?;
    let orientation = info.exif.as_deref().and_then(Orientation::from_exif_chunk).unwrap_or(Orientation::NoTransforms);
    Some(Loaded::still(upright(small, orientation), size))
}

/// Interlaced PNGs can't be read in rows.
pub fn is_interlaced(png: &[u8]) -> bool {
    png.get(28) != Some(&0)
}

/// Decodes with Rune, in one call that can't be stopped.
pub fn contain(bytes: &[u8], side: u32, size: Option<(u32, u32)>, limits: ImageLimits) -> Option<Loaded> {
    let (width, height, rgba) = raster_rgba_contain(bytes, side, side, limits).ok()?;
    Some(Loaded::still(frame(width, height, rgba), size))
}

/// Converts a picture to sRGB with Rune's color engine, which only takes profiles inside an image file. One whose
/// profile it can't use stays as it is. `None` once cancelled.
pub fn recolored(picture: Frame, profile: Option<&[u8]>, cicp: Option<Cicp>, cancel: &Cancel) -> Option<Frame> {
    // The files are small enough for the processor's cache, and hold the pixels unpacked, or making and reading them would
    // take several times as long as converting. A large profile, read again with each, is worth more pixels.
    const STRIP: usize = 320 * 1024;
    if profile.is_none() && cicp.is_none() {
        return Some(picture);
    }
    let options = EncodeOptions {
        compression: 0,
        filter: FilterStrategy::None,
        iccp: profile.map(|profile| ("icc", profile)),
        cicp,
        ..EncodeOptions::default()
    };
    in_strips(picture, STRIP.max(profile.map_or(0, <[u8]>::len) * 16), cancel, |width, height, pixels| {
        let png = encode_rgba8_with_options(width, height, pixels, &options).ok()?;
        let (w, h, converted) = raster_rgba_contain(&png, width, height, limits()).ok()?;
        ((w, h) == (width, height)).then_some(converted)
    })
}

/// The picture with every strip of about `size` bytes converted, or as it was if one can't be. `None` once cancelled.
pub fn in_strips(
    picture: Frame,
    size: usize,
    cancel: &Cancel,
    mut convert: impl FnMut(u32, u32, &[u8]) -> Option<Vec<u8>>,
) -> Option<Frame> {
    let row = picture.width as usize * 4;
    let strip = (size / row).max(1) * row;
    let mut rgba = blank(picture.width, picture.height);
    for (to, from) in Arc::get_mut(&mut rgba)?.chunks_mut(strip).zip(picture.rgba.chunks(strip)) {
        if cancel.is_cancelled() {
            return None;
        }
        let converted = convert(picture.width, (from.len() / row) as u32, from);
        let Some(converted) = converted.filter(|converted| converted.len() == to.len()) else { return Some(picture) };
        to.copy_from_slice(&converted);
    }
    Some(Frame { rgba, ..picture })
}

/// A file in memory that stops being readable once cancelled, and with it whatever is decoding it.
struct Input {
    bytes: Arc<[u8]>,
    at: usize,
    cancel: Cancel,
    /// Two bytes read differently from what the file says.
    patch: Option<(usize, [u8; 2])>,
}

impl Input {
    fn new(bytes: &Arc<[u8]>, cancel: &Cancel) -> Self {
        Self { bytes: Arc::clone(bytes), at: 0, cancel: cancel.clone(), patch: None }
    }
}

impl BufRead for Input {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        /// So that `cancel` is looked at often enough.
        const MOST: usize = 256 * 1024;
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let mut end = self.bytes.len().min(self.at.saturating_add(MOST));
        if let Some((place, patched)) = &self.patch {
            if (*place..place + 2).contains(&self.at) {
                return Ok(&patched[self.at - place..]);
            }
            if self.at < *place {
                end = end.min(*place);
            }
        }
        Ok(self.bytes.get(self.at..end).unwrap_or_default())
    }
    fn consume(&mut self, amount: usize) {
        self.at += amount;
    }
}

impl Read for Input {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.fill_buf()?.read(buffer)?;
        self.consume(read);
        Ok(read)
    }
}

impl Seek for Input {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(at) => i64::try_from(at).ok(),
            SeekFrom::Current(by) => (self.at as i64).checked_add(by),
            SeekFrom::End(by) => (self.bytes.len() as i64).checked_add(by),
        };
        let at = target.and_then(|at| usize::try_from(at).ok());
        self.at = at.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.at as u64)
    }
}

/// Formats from the `image` crate.
pub fn other(bytes: &Arc<[u8]>, format: ImageFormat, side: u32, cancel: &Cancel) -> Option<Loaded> {
    if format == ImageFormat::Tiff
        && let Some(palette) = palette_tiff(bytes, side, cancel)
    {
        return Some(palette);
    }
    let mut allowed = image::Limits::default();
    allowed.max_image_width = Some(MOST_SIDE);
    allowed.max_image_height = Some(MOST_SIDE);
    allowed.max_alloc = Some(MOST_DECODED);
    let mut reader = ImageReader::with_format(Input::new(bytes, cancel), format);
    reader.limits(allowed.clone());
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    let color = decoder.color_type();
    let native = decoder.total_bytes();
    if !within_limits(width, height) || native + result_bytes((width, height), side) > MOST_DECODED {
        return None;
    }
    // `pixels` below takes its share first. The TIFF decoder fills buffers of its own besides.
    allowed.max_alloc = Some(MOST_DECODED - native);
    decoder.set_limits(allowed).ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut pixels = vec![0; usize::try_from(native).ok()?];
    decoder.read_image(&mut pixels).ok()?;

    let mut shrinker = Shrinker::new(width, height, side)?;
    let size = usize::from(color.bytes_per_pixel());
    let mut row = Vec::new();
    for (y, line) in pixels.chunks_exact(size * width as usize).enumerate() {
        if y % ROWS == 0 && cancel.is_cancelled() {
            return None;
        }
        row.clear();
        row.extend(line.chunks_exact(size).flat_map(|pixel| rgba_of(color, pixel)));
        shrinker.push(&row);
    }
    drop(pixels);
    Some(Loaded::still(upright(shrinker.finish()?, orientation), Some((width, height))))
}

/// Samples are in this machine's byte order.
fn rgba_of(color: ColorType, pixel: &[u8]) -> [u8; 4] {
    let short =
        |i: usize| (u32::from(u16::from_ne_bytes([pixel[i * 2], pixel[i * 2 + 1]])) * 255 + 32_767).div_euclid(65_535) as u8;
    let float = |i: usize| {
        let value = f32::from_ne_bytes([pixel[i * 4], pixel[i * 4 + 1], pixel[i * 4 + 2], pixel[i * 4 + 3]]);
        (value.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    match color {
        ColorType::L8 => [pixel[0], pixel[0], pixel[0], 255],
        ColorType::La8 => [pixel[0], pixel[0], pixel[0], pixel[1]],
        ColorType::Rgb8 => [pixel[0], pixel[1], pixel[2], 255],
        ColorType::Rgba8 => [pixel[0], pixel[1], pixel[2], pixel[3]],
        ColorType::L16 => [short(0), short(0), short(0), 255],
        ColorType::La16 => [short(0), short(0), short(0), short(1)],
        ColorType::Rgb16 => [short(0), short(1), short(2), 255],
        ColorType::Rgba16 => [short(0), short(1), short(2), short(3)],
        ColorType::Rgb32F => [float(0), float(1), float(2), 255],
        ColorType::Rgba32F => [float(0), float(1), float(2), float(3)],
        // `ColorType` may gain members.
        _ => [0; 4],
    }
}

/// The `tiff` crate, which `image` uses too, has no palettes. Called grey, the same file reads as its color numbers.
fn palette_tiff(bytes: &Arc<[u8]>, side: u32, cancel: &Cancel) -> Option<Loaded> {
    let mut allowed = tiff::decoder::Limits::default();
    allowed.decoding_buffer_size = MOST_DECODED as usize / 2;
    allowed.intermediate_buffer_size = MOST_DECODED as usize / 2;
    let input = Input { patch: Some(palette_called_grey(bytes)?), ..Input::new(bytes, cancel) };
    let mut decoder = Decoder::new(input).ok()?.with_limits(allowed);
    let tiff::ColorType::Gray(bits @ (1 | 2 | 4 | 8)) = decoder.colortype().ok()? else { return None };
    let (width, height) = decoder.dimensions().ok()?;
    if !within_limits(width, height) {
        return None;
    }
    let turned = decoder.find_tag(Tag::Orientation).ok()?.and_then(|value| value.into_u16().ok());
    let colors = decoder.get_tag_u16_vec(Tag::ColorMap).ok()?;
    let DecodingResult::U8(indices) = decoder.read_image().ok()? else { return None };

    let (reds, rest) = colors.split_at_checked(1 << bits)?;
    let (greens, blues) = rest.split_at_checked(1 << bits)?;
    let row_bytes = (width as usize * usize::from(bits)).div_ceil(8);
    let mut shrinker = Shrinker::new(width, height, side)?;
    let mut rgba = Vec::new();
    for (y, row) in indices.chunks_exact(row_bytes).take(height as usize).enumerate() {
        if y % ROWS == 0 && cancel.is_cancelled() {
            return None;
        }
        rgba.clear();
        for x in 0..width as usize {
            let bit = x * usize::from(bits);
            let shift = 8 - usize::from(bits) - bit % 8;
            let index = usize::from(row[bit / 8] >> shift) & ((1 << bits) - 1);
            rgba.extend([reds, greens, blues].map(|c| c.get(index).map_or(0, |value| (value >> 8) as u8)));
            rgba.push(255);
        }
        shrinker.push(&rgba);
    }
    let orientation = turned.and_then(|value| Orientation::from_exif(u8::try_from(value).ok()?));
    Some(Loaded::still(upright(shrinker.finish()?, orientation.unwrap_or(Orientation::NoTransforms)), Some((width, height))))
}

/// Where the first picture says how its samples are meant, and what to read there instead. `None` when it has no palette.
fn palette_called_grey(bytes: &[u8]) -> Option<(usize, [u8; 2])> {
    const PALETTE: u16 = 3;
    const BLACK_IS_ZERO: u16 = 1;
    let little = bytes.starts_with(b"II*\0");
    if !little && !bytes.starts_with(b"MM\0*") {
        return None;
    }
    let short = |at: usize| {
        let pair = bytes.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(pair) } else { u16::from_be_bytes(pair) })
    };
    let (low, high) = if little { (4, 6) } else { (6, 4) };
    let directory = usize::from(short(high)?) << 16 | usize::from(short(low)?);
    let entries = usize::from(short(directory)?);
    let entry =
        (0..entries).map(|i| directory + 2 + i * 12).find(|&at| short(at) == Some(Tag::PhotometricInterpretation.to_u16()))?;
    let grey = if little { BLACK_IS_ZERO.to_le_bytes() } else { BLACK_IS_ZERO.to_be_bytes() };
    (short(entry + 8)? == PALETTE).then_some((entry + 8, grey))
}

/// What Rune lets jxl-oxide hold for each pixel, and the pixels themselves.
const RUNE_JXL_BYTES_PER_PIXEL: u64 = 64 + 8;

/// What [`jxl`] takes. Rune's own path, for all but large files, also converts CMYK by its profile.
pub fn jxl_bytes((width, height): (u32, u32), side: u32) -> u64 {
    let pixels = u64::from(width) * u64::from(height);
    (pixels * RUNE_JXL_BYTES_PER_PIXEL + result_bytes((width, height), side)).min(MOST_DECODED)
}

/// JPEG XL. Large ones are drawn in bands, so that they never hold all their pixels.
pub fn jxl(bytes: &[u8], side: u32, size: Option<(u32, u32)>, cancel: &Cancel) -> Option<Loaded> {
    if jxl_bytes(size?, side) < MOST_DECODED {
        return contain(bytes, side, size, limits());
    }
    jxl_in_bands(bytes, side, 1024, cancel)
}

/// The next bytes for a decoder that takes as many as it can use.
struct Feed<'a> {
    bytes: &'a [u8],
    at: usize,
    window: usize,
}

impl Feed<'_> {
    /// `None` at the end of the file, once cancelled, or when `take` fails or can't use all that's left.
    fn next<E>(&mut self, cancel: &Cancel, take: impl FnOnce(&[u8]) -> Result<usize, E>) -> Option<()> {
        let end = self.bytes.len().min(self.at.saturating_add(self.window));
        if cancel.is_cancelled() || self.at >= end {
            return None;
        }
        let taken = take(&self.bytes[self.at..end]).ok()?;
        if taken == 0 {
            if end == self.bytes.len() {
                return None;
            }
            self.window = self.window.saturating_mul(2);
        }
        self.at += taken;
        Some(())
    }
}

pub fn jxl_in_bands(bytes: &[u8], side: u32, band: u32, cancel: &Cancel) -> Option<Loaded> {
    // jxl-oxide copies the file as well.
    let spare = 96 * 1024 * 1024 + bytes.len();
    let tracker = AllocTracker::with_limit((MOST_DECODED as usize).checked_sub(spare)?);
    let mut feed = Feed { bytes, at: 0, window: 1024 * 1024 };
    let mut header = JxlImage::builder().pool(JxlThreadPool::none()).alloc_tracker(tracker).build_uninit();
    let mut image = loop {
        feed.next(cancel, |chunk| header.feed_bytes(chunk))?;
        match header.try_init().ok()? {
            InitializeResult::NeedMoreData(more) => header = more,
            InitializeResult::Initialized(image) => break image,
        }
    };
    let (width, height) = (image.width(), image.height());
    if !within_limits(width, height) {
        return None;
    }
    let size = &image.image_header().size;
    let original = Some((size.width, size.height));
    let metadata = &image.image_header().metadata;
    let premultiplied = metadata.ec_info.iter().find_map(|channel| channel.alpha_associated()).unwrap_or(false);
    let inks = image.pixel_format().has_black();
    // A profile's colors are converted once the picture is small.
    let profile = if metadata.xyb_encoded { None } else { image.original_icc().map(<[u8]>::to_vec) };
    if profile.is_none() {
        image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    }
    while image.num_loaded_keyframes() == 0 && !image.is_loading_done() {
        feed.next(cancel, |chunk| image.feed_bytes(chunk))?;
    }
    if image.num_loaded_keyframes() == 0 {
        return None;
    }
    let mut shrinker = Shrinker::new(width, height, side)?;
    for top in (0..height).step_by(band as usize) {
        let band = CropInfo { width, height: band.min(height - top), left: 0, top };
        image.set_image_region(band);
        let drawn = image.render_frame_cropped(0).ok()?;
        let mut stream = drawn.stream();
        let channels = stream.channels() as usize;
        let expected = if inks { 4..=5 } else { 1..=4 };
        if !expected.contains(&channels) || (stream.width(), stream.height()) != (width, band.height) {
            return None;
        }
        let mut samples = vec![0f32; width as usize * channels];
        let mut rgba = Vec::with_capacity(width as usize * 4);
        for y in 0..band.height as usize {
            if y % ROWS == 0 && cancel.is_cancelled() {
                return None;
            }
            if stream.write_to_buffer(&mut samples) != samples.len() {
                return None;
            }
            rgba.clear();
            rgba.extend(samples.chunks_exact(channels).flat_map(|sample| rgba_of_jxl(sample, inks, premultiplied)));
            shrinker.push(&rgba);
        }
    }
    drop(image);
    // Inks were mixed without their profile, which says nothing about the result.
    let small = recolored(shrinker.finish()?, profile.as_deref().filter(|_| !inks), None, cancel)?;
    Some(Loaded::still(small, original))
}

/// One pixel's samples: grey or color, then black when there are `inks`, then alpha.
fn rgba_of_jxl(sample: &[f32], inks: bool, premultiplied: bool) -> [u8; 4] {
    let byte = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (color, alpha) = match *sample {
        // 1 is no ink.
        [c, m, y, k] if inks => ([c * k, m * k, y * k], 1.0),
        [c, m, y, k, a] => ([c * k, m * k, y * k], a),
        [r, g, b, a] => ([r, g, b], a),
        [r, g, b] => ([r, g, b], 1.0),
        [grey, a] => ([grey; 3], a),
        _ => ([sample.first().copied().unwrap_or(0.0); 3], 1.0),
    };
    let color = if premultiplied && alpha > 0.0 { color.map(|c| c / alpha) } else { color };
    [byte(color[0]), byte(color[1]), byte(color[2]), byte(alpha)]
}
