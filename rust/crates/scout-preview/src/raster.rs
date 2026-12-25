//! Decoders for everything but JPEG, each within [`MOST_DECODED`] bytes.

use std::io::{self, BufRead, Read, Seek, SeekFrom};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use image::metadata::Orientation;
use image::{ColorType, ImageDecoder, ImageFormat, ImageReader};
use jxl_oxide::{AllocTracker, CropInfo, EnumColourEncoding, InitializeResult, JxlImage, JxlThreadPool, RenderingIntent};
use rune::{ImageCache, SurfaceFit, raster_rgba_contain};
use scout_core::Cancel;
use tiff::decoder::{Decoder, DecodingResult};
use tiff::tags::Tag;

use crate::Frame;
use crate::images::{Loaded, MOST_DECODED, MOST_PIXELS, MOST_SIDE, frame, limits, shrink, upright};
use crate::jpeg::through_profile;

/// Rows between looks at `cancel`.
const ROWS: usize = 64;

/// Decodes with Rune through its image cache, whose PNG and JPEG decoders stop once nobody holds the image.
pub fn rune_cancellable(bytes: &Arc<[u8]>, side: u32, cancel: &Cancel) -> Option<Frame> {
    let cache = ImageCache::new(Arc::new(|| {}));
    let once = limits().with_first_frame_only(true).with_mips(false);
    let image = cache.load_resized_with_limits(Arc::clone(bytes), [side as f32; 2], 1.0, SurfaceFit::Fit, once);
    while !image.is_ready() {
        if cancel.is_cancelled() || image.error().is_some() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let (width, height, rgba) = image.to_rgba()?;
    Some(frame(width, height, rgba))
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
    if u64::from(width) * u64::from(height) > MOST_PIXELS {
        return None;
    }
    // `pixels` below takes its share first. The TIFF decoder fills buffers of its own besides.
    allowed.max_alloc = Some(MOST_DECODED.checked_sub(decoder.total_bytes())?);
    decoder.set_limits(allowed).ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut pixels = vec![0; usize::try_from(decoder.total_bytes()).ok()?];
    decoder.read_image(&mut pixels).ok()?;

    let mut shrinker = Shrinker::new(width, height, side);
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
    Some(Loaded::still(upright(shrinker.finish()?, orientation)?, Some((width, height))))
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
    if width.max(height) > MOST_SIDE || u64::from(width) * u64::from(height) > MOST_PIXELS {
        return None;
    }
    let turned = decoder.find_tag(Tag::Orientation).ok()?.and_then(|value| value.into_u16().ok());
    let colors = decoder.get_tag_u16_vec(Tag::ColorMap).ok()?;
    let DecodingResult::U8(indices) = decoder.read_image().ok()? else { return None };

    let (reds, rest) = colors.split_at_checked(1 << bits)?;
    let (greens, blues) = rest.split_at_checked(1 << bits)?;
    let row_bytes = (width as usize * usize::from(bits)).div_ceil(8);
    let mut shrinker = Shrinker::new(width, height, side);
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
    Some(Loaded::still(upright(shrinker.finish()?, orientation.unwrap_or(Orientation::NoTransforms))?, Some((width, height))))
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

/// What Rune lets jxl-oxide hold for each pixel. Rune's own path, used where that fits, also converts CMYK.
const RUNE_JXL_BYTES_PER_PIXEL: u64 = 64;

/// JPEG XL. Large ones are drawn in bands, so that they never hold all their pixels.
pub fn jxl(bytes: &Arc<[u8]>, side: u32, size: Option<(u32, u32)>, cancel: &Cancel) -> Option<Loaded> {
    let (width, height) = size?;
    if u64::from(width) * u64::from(height) * RUNE_JXL_BYTES_PER_PIXEL < MOST_DECODED {
        let (width, height, rgba) = raster_rgba_contain(bytes, side, side, limits()).ok()?;
        return Some(Loaded::still(frame(width, height, rgba), size));
    }
    jxl_in_bands(bytes, side, 1024, cancel)
}

pub fn jxl_in_bands(bytes: &Arc<[u8]>, side: u32, band: u32, cancel: &Cancel) -> Option<Loaded> {
    const CHUNK: usize = 1024 * 1024;
    let tracker = AllocTracker::with_limit(MOST_DECODED as usize - 64 * 1024 * 1024);
    let mut header = JxlImage::builder().pool(JxlThreadPool::none()).alloc_tracker(tracker).build_uninit();
    let mut at = 0;
    let mut image = loop {
        let chunk = bytes.get(at..bytes.len().min(at + CHUNK)).filter(|chunk| !chunk.is_empty())?;
        at += header.feed_bytes(chunk).ok()?;
        match header.try_init().ok()? {
            InitializeResult::NeedMoreData(more) => header = more,
            InitializeResult::Initialized(image) => break image,
        }
    };
    let (width, height) = (image.width(), image.height());
    let pixels = u64::from(width) * u64::from(height);
    if width.max(height) > MOST_SIDE || pixels > MOST_PIXELS {
        return None;
    }
    let size = &image.image_header().size;
    let original = Some((size.width, size.height));
    // A profile's colors are converted once the picture is small.
    let profile = if image.image_header().metadata.xyb_encoded { None } else { image.original_icc().map(<[u8]>::to_vec) };
    if profile.is_none() {
        image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    }
    while image.num_loaded_keyframes() == 0 && !image.is_loading_done() && at < bytes.len() {
        if cancel.is_cancelled() {
            return None;
        }
        let fed = image.feed_bytes(&bytes[at..bytes.len().min(at + CHUNK)]).ok()?;
        if fed == 0 {
            break;
        }
        at += fed;
    }
    let mut shrinker = Shrinker::new(width, height, side);
    for top in (0..height).step_by(band as usize) {
        if cancel.is_cancelled() {
            return None;
        }
        let band = CropInfo { width, height: band.min(height - top), left: 0, top };
        image.set_image_region(band);
        let drawn = image.render_frame_cropped(0).ok()?;
        let mut stream = drawn.stream();
        let channels = stream.channels() as usize;
        if !(1..=4).contains(&channels) || (stream.width(), stream.height()) != (width, band.height) {
            return None;
        }
        let mut samples = vec![0u8; width as usize * channels];
        let mut rgba = Vec::with_capacity(width as usize * 4);
        while stream.write_to_buffer(&mut samples) == samples.len() {
            rgba.clear();
            rgba.extend(samples.chunks_exact(channels).flat_map(|p| match *p {
                [r, g, b, a] => [r, g, b, a],
                [r, g, b] => [r, g, b, 255],
                [grey, a] => [grey, grey, grey, a],
                _ => [p[0], p[0], p[0], 255],
            }));
            shrinker.push(&rgba);
        }
    }
    let small = shrinker.finish()?;
    Some(Loaded::still(profile.and_then(|profile| recolored(&small, &profile)).unwrap_or(small), original))
}

/// `through_profile` for a picture that may be see-through.
fn recolored(small: &Frame, profile: &[u8]) -> Option<Frame> {
    let pixels = small.rgba.as_chunks::<4>().0;
    let rgb: Vec<u8> = pixels.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
    let (width, height, mut rgba) = through_profile(small.width, small.height, &rgb, profile, small.width.max(small.height))?;
    for (to, from) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(pixels) {
        to[3] = from[3];
    }
    Some(frame(width, height, rgba))
}

/// Shrinks a picture given row by row, holding little more than the result: whole blocks of pixels are averaged
/// in linear light down to at most four times the wanted side, and the rest is left to [`shrink`].
struct Shrinker {
    width: u32,
    height: u32,
    side: u32,
    block: u32,
    rows: u32,
    /// Red, green and blue times alpha, alpha, and the number of pixels, for each block of the current row.
    sums: Vec<[f32; 5]>,
    rgba: Vec<u8>,
}

static LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    })
});
static ENCODED: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let encode = |c: f32| if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (0..=65_535).map(|i| (encode(i as f32 / 65_535.0) * 255.0).round() as u8).collect()
});

impl Shrinker {
    fn new(width: u32, height: u32, side: u32) -> Self {
        let block = (width.max(height) / side.saturating_mul(2).max(1)).max(1);
        Self { width, height, side, block, rows: 0, sums: vec![[0.0; 5]; width.div_ceil(block) as usize], rgba: Vec::new() }
    }

    fn push(&mut self, row: &[u8]) {
        if self.rows == self.height {
            return;
        }
        self.rows += 1;
        if self.block == 1 {
            self.rgba.extend_from_slice(row);
            return;
        }
        let linear = &*LINEAR;
        for (sum, block) in self.sums.iter_mut().zip(row.chunks(self.block as usize * 4)) {
            for &[r, g, b, a] in block.as_chunks::<4>().0 {
                let alpha = f32::from(a);
                for (total, c) in sum.iter_mut().zip([r, g, b]) {
                    *total += linear[usize::from(c)] * alpha;
                }
                sum[3] += alpha;
                sum[4] += 1.0;
            }
        }
        if self.rows.is_multiple_of(self.block) || self.rows == self.height {
            let encoded = &*ENCODED;
            for sum in &mut self.sums {
                let [r, g, b, alpha, count] = std::mem::take(sum);
                let color = |c: f32| if alpha > 0.0 { encoded[(c / alpha * 65_535.0) as usize] } else { 0 };
                self.rgba.extend([color(r), color(g), color(b), (alpha / count).round() as u8]);
            }
        }
    }

    /// `None` when rows are missing.
    fn finish(self) -> Option<Frame> {
        if self.rows < self.height {
            return None;
        }
        let small = shrink(self.width.div_ceil(self.block), self.height.div_ceil(self.block), &self.rgba, self.side)?;
        Some(small)
    }
}
