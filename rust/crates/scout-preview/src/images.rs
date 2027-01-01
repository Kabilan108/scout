//! Pictures, drawn no larger than the pane needs.

use std::path::Path;
use std::sync::Arc;

use image::ImageFormat;
use image::metadata::Orientation;
use rune::image::native_svg::svg_rgba_with_size_and_limits;
use rune::{
    ImageLimits, RasterFormat, SvgRasterOptions, downsample_rgba, probe_raster_with_format, raster_rgba_contain,
    svg_rgba_with_options,
};
use scout_core::Cancel;

use crate::raster::contain;
use crate::{Frame, animation, jpeg, raster, read_file, webp, worker};

pub const UNSUPPORTED: &str = "Unsupported image format";
pub const UNREADABLE: &str = "Unable to read image data";
const NOT_OPENED: &str = "File not found";

/// The largest file read whole, to decode from memory.
const MOST_ENCODED: u64 = 256 * 1024 * 1024;
/// What decoding may take besides the file itself.
pub const MOST_DECODED: u64 = 512 * 1024 * 1024;
pub const MOST_PIXELS: u64 = 200_000_000;
pub const MOST_SIDE: u32 = 65_535;

/// The types drawn here.
const DRAWN: [&str; 19] = [
    "image/avif",
    "image/bmp",
    "image/gif",
    "image/heif",
    "image/jpeg",
    "image/jxl",
    "image/png",
    "image/qoi",
    "image/svg+xml",
    "image/svg+xml-compressed",
    "image/tiff",
    "image/vnd.microsoft.icon",
    "image/vnd.radiance",
    "image/webp",
    "image/x-hdr",
    "image/x-icns",
    "image/x-portable-bitmap",
    "image/x-portable-graymap",
    "image/x-portable-pixmap",
];
const TGA: &str = "image/x-tga";

/// Pictures nothing here can decode. They get the info card rather than a hex dump.
const NOT_DRAWN: [&str; 52] = [
    "application/x-iff",
    "application/x-krita",
    "application/x-navi-animation",
    "image/jp2",
    "image/openraster",
    "image/vnd.adobe.photoshop",
    "image/vnd.ms-dds",
    "image/vnd.wap.wbmp",
    "image/vnd.zbrush.pcx",
    "image/x-adobe-dng",
    "image/x-canon-cr2",
    "image/x-canon-cr3",
    "image/x-canon-crw",
    "image/x-dds",
    "image/x-eps",
    "image/x-epson-erf",
    "image/x-exr",
    "image/x-farbfeld",
    "image/x-fuji-raf",
    "image/x-hasselblad-3fr",
    "image/x-hasselblad-fff",
    "image/x-ilbm",
    "image/x-kodak-dcr",
    "image/x-kodak-k25",
    "image/x-kodak-kdc",
    "image/x-leaf-mos",
    "image/x-mamiya-mef",
    "image/x-minolta-mdc",
    "image/x-minolta-mrw",
    "image/x-nikon-nef",
    "image/x-nikon-nrw",
    "image/x-olympus-orf",
    "image/x-panasonic-raw",
    "image/x-panasonic-rw2",
    "image/x-pentax-pef",
    "image/x-pfm",
    "image/x-phaseone-iiq",
    "image/x-phm",
    "image/x-pic",
    "image/x-pxr",
    "image/x-rgb",
    "image/x-samsung-srw",
    "image/x-sct",
    "image/x-sigma-x3f",
    "image/x-sinar-sti",
    "image/x-sony-arw",
    "image/x-sony-sr2",
    "image/x-sony-srf",
    "image/x-sun-raster",
    "image/x-tim",
    "image/x-xcf",
    "video/x-mng",
];

/// The pane's size as images are fitted to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub width: u32,
    pub height: u32,
}

impl Target {
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = if width < 400 || height < 300 { (1600, 1200) } else { (width, height) };
        Self { width: width.min(2560), height: height.min(2560) }
    }

    /// Orientation may swap the axes, so photos are fitted to a square.
    pub fn longest(self) -> u32 {
        self.width.max(self.height)
    }
}

#[derive(Clone, Debug)]
pub struct Loaded {
    pub frames: Vec<Frame>,
    /// As the file states it, before any orientation. For the caption.
    pub original: Option<(u32, u32)>,
    /// In the file, which can be more than were kept.
    pub frame_count: u32,
    pub repeat: Option<u32>,
}

impl Loaded {
    pub fn still(frame: Frame, original: Option<(u32, u32)>) -> Self {
        Self { frames: vec![frame], original, frame_count: 1, repeat: Some(0) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Jpeg,
    Png,
    Gif,
    Webp,
    Bmp,
    Ico,
    Icns,
    Avif,
    Heif,
    Jxl,
    Svg,
    /// One the `image` crate decodes.
    Other(ImageFormat),
}

pub enum Kind {
    Drawn,
    NotDrawn,
    NotAnImage,
}

pub fn kind(path: &Path, mime: &str) -> Kind {
    if mime == TGA || DRAWN.contains(&mime) {
        return Kind::Drawn;
    }
    if NOT_DRAWN.contains(&mime) {
        return Kind::NotDrawn;
    }
    // Another name for a format that is drawn, such as image/heic.
    let known = mime.starts_with("image/")
        && crate::read_start(path, 4096).is_ok_and(|start| matches!(sniff(&start, mime), Some(f) if f != Format::Svg));
    if known { Kind::Drawn } else { Kind::NotAnImage }
}

pub fn sniff(bytes: &[u8], mime: &str) -> Option<Format> {
    if bytes.starts_with(b"icns") {
        return Some(Format::Icns);
    }
    if bytes.get(4..8) == Some(b"ftyp") {
        let brands = bytes.get(8..32).unwrap_or_default();
        let avif = brands.as_chunks::<4>().0.iter().any(|brand| matches!(brand, b"avif" | b"avis"));
        return Some(if avif { Format::Avif } else { Format::Heif });
    }
    if bytes.get(4..12) == Some(b"JXL \r\n\x87\n") || bytes.starts_with(&[0xFF, 0x0A]) {
        return Some(Format::Jxl);
    }
    match image::guess_format(bytes) {
        Ok(ImageFormat::Png) => Some(Format::Png),
        Ok(ImageFormat::Jpeg) => Some(Format::Jpeg),
        Ok(ImageFormat::Gif) => Some(Format::Gif),
        Ok(ImageFormat::WebP) => Some(Format::Webp),
        Ok(ImageFormat::Bmp) => Some(Format::Bmp),
        Ok(ImageFormat::Ico) => Some(Format::Ico),
        Ok(format @ (ImageFormat::Tiff | ImageFormat::Pnm | ImageFormat::Qoi | ImageFormat::Hdr)) => Some(Format::Other(format)),
        // Most start like a cursor file.
        _ if mime == TGA => Some(Format::Other(ImageFormat::Tga)),
        _ if bytes.starts_with(&[0, 0, 2, 0]) => Some(Format::Ico),
        _ if mime.starts_with("image/svg+xml") => Some(Format::Svg),
        // Action icons come without a type.
        _ if mime.is_empty() && (bytes.starts_with(&[0x1F, 0x8B]) || contains(bytes, b"<svg")) => Some(Format::Svg),
        _ => None,
    }
}

fn contains(bytes: &[u8], word: &[u8]) -> bool {
    bytes[..bytes.len().min(64 * 1024)].windows(word.len()).any(|window| window == word)
}

/// Reads and decodes a picture. `early` gets an animation's first frame while the rest load. `None` once cancelled.
pub fn load(
    path: &Path,
    mime: &str,
    target: Target,
    font: Option<Arc<[u8]>>,
    cancel: &Cancel,
    early: &mut dyn FnMut(Loaded),
) -> Option<Result<Loaded, String>> {
    let bytes = match read_file(path, MOST_ENCODED, cancel)? {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Some(Err(UNREADABLE.into())),
        Err(_) => return Some(Err(NOT_OPENED.into())),
    };
    let Some(format) = sniff(&bytes, mime) else { return Some(Err(UNSUPPORTED.into())) };
    let decoded = decode(bytes, format, Fit::Pane(target), font, cancel, early)?;
    Some(decoded.ok_or_else(|| UNREADABLE.into()))
}

/// Pixels a helper program printed as PNG, at the size it chose.
pub fn decode_png(bytes: Vec<u8>, cancel: &Cancel) -> Option<Option<Frame>> {
    // The longest side asked for, squared, with room to spare.
    const MOST: u64 = 4096 * 4096;
    let decoded = worker::run(cancel, worker::SMALL, &mut |_| {}, move |_| {
        let (width, height, rgba) = raster_rgba_contain(&bytes, 4096, 4096, ImageLimits::new().with_max_pixels(MOST)).ok()?;
        Some(frame(width, height, rgba))
    })?;
    Some(decoded)
}

/// The most bytes a page takes that fits a square of `side`: its pixels and a short header.
pub fn page_bytes(side: u32) -> usize {
    let side = side as usize + 1;
    side * side * 3 + 64
}

/// A page as pdftoppm prints it, a binary PPM that fits a square of `side`. `None` once cancelled, `Some(None)` for
/// anything else.
pub fn decode_page(ppm: &[u8], side: u32, cancel: &Cancel) -> Option<Option<Frame>> {
    // Rounding may add a pixel.
    let Some((width, height, rgb)) = read_ppm(ppm).filter(|&(width, height, _)| width.max(height) <= side + 1) else {
        return Some(None);
    };
    let mut rgba = blank(width, height);
    let rows = Arc::get_mut(&mut rgba)?.chunks_exact_mut(width as usize * 4);
    for (y, (row, rgb)) in rows.zip(rgb.chunks_exact(width as usize * 3)).enumerate() {
        if y % raster::ROWS == 0 && cancel.is_cancelled() {
            return None;
        }
        fill_opaque(row, rgb);
    }
    Some(Some(Frame { rgba, width, height, delay_ms: 0 }))
}

/// The size, and the samples of exactly that many pixels.
fn read_ppm(data: &[u8]) -> Option<(u32, u32, &[u8])> {
    let mut rest = data.strip_prefix(b"P6")?;
    let mut number = || {
        let (space, after) = rest.split_first()?;
        let end = after.iter().position(|byte| !byte.is_ascii_digit())?;
        rest = &after[end..];
        space.is_ascii_whitespace().then(|| str::from_utf8(&after[..end]).ok()?.parse::<u32>().ok())?
    };
    let (width, height, most) = (number()?, number()?, number()?);
    let pixels = rest.split_first().filter(|(space, _)| space.is_ascii_whitespace())?.1;
    let expected = u64::from(width).checked_mul(u64::from(height))?.checked_mul(3)?;
    (most == 255 && expected > 0 && pixels.len() as u64 == expected).then_some((width, height, pixels))
}

#[derive(Clone, Copy, Debug)]
pub enum Fit {
    Pane(Target),
    /// Within a square of this side, vectors filling it.
    Square(u32),
}

impl Fit {
    fn raster_side(self) -> u32 {
        match self {
            Self::Pane(target) => target.longest(),
            Self::Square(side) => side,
        }
    }
    fn vector_box(self) -> (u32, u32) {
        match self {
            Self::Pane(target) => (target.width, target.height),
            Self::Square(side) => (side, side),
        }
    }
}

pub fn limits() -> ImageLimits {
    ImageLimits::new().with_max_source_side(MOST_SIDE).with_max_source_pixels(MOST_PIXELS).with_max_source_alloc(MOST_DECODED)
}

/// Room for a picture's pixels, to be written in place.
pub fn blank(width: u32, height: u32) -> Arc<[u8]> {
    std::iter::repeat_n(0, width as usize * height as usize * 4).collect()
}

/// Writes RGB as RGBA.
pub fn fill_opaque(rgba: &mut [u8], rgb: &[u8]) {
    for (to, &[r, g, b]) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(rgb.as_chunks::<3>().0) {
        *to = [r, g, b, 255];
    }
}

pub fn frame(width: u32, height: u32, rgba: Vec<u8>) -> Frame {
    Frame { rgba: rgba.into(), width, height, delay_ms: 0 }
}

/// `None` once cancelled, `Some(None)` for a picture that can't be decoded within the limits.
pub fn decode(
    bytes: Arc<[u8]>,
    format: Format,
    fit: Fit,
    font: Option<Arc<[u8]>>,
    cancel: &Cancel,
    early: &mut dyn FnMut(Loaded),
) -> Option<Option<Loaded>> {
    let side = fit.raster_side();
    let size = stated_size(&bytes);
    let Some(need) = decoding_bytes(&bytes, format, size, side).filter(|&need| need <= MOST_DECODED) else {
        return Some(None);
    };
    let inner = cancel.clone();
    worker::run(cancel, need + bytes.len() as u64, early, move |early| {
        decode_here(&bytes, format, fit, font, size, &inner, early)
    })
}

/// Everything runs on this thread, so that a job's share is given back when its memory is.
pub fn decode_here(
    bytes: &Arc<[u8]>,
    format: Format,
    fit: Fit,
    font: Option<Arc<[u8]>>,
    size: Option<(u32, u32)>,
    cancel: &Cancel,
    early: &mut dyn FnMut(Loaded),
) -> Option<Loaded> {
    let side = fit.raster_side();
    match format {
        Format::Svg => decode_svg(bytes, fit, font),
        Format::Other(format) => raster::other(bytes, format, side, cancel),
        Format::Jxl => raster::jxl(bytes, side, size, cancel),
        Format::Jpeg => jpeg::decode_or(bytes, side, cancel, || contain(bytes, side, size, limits())),
        Format::Png => raster::png(bytes, side, size, cancel),
        Format::Icns => {
            // They stay small, and nothing else tells the size.
            let (width, height, rgba) = raster_rgba_contain(bytes, MOST_ICON_SIDE, MOST_ICON_SIDE, icon_limits()).ok()?;
            Some(Loaded::still(shrink(width, height, &rgba, side)?, Some((width, height))))
        }
        Format::Ico => {
            let first = first_icon(bytes);
            let bytes = first.as_deref().unwrap_or(bytes);
            contain(bytes, side, stated_size(bytes), icon_limits())
        }
        Format::Webp if !animation::is_animated_webp(bytes) => webp::decode(bytes, side, cancel),
        Format::Gif | Format::Webp => match animation::load(bytes, side, cancel, early) {
            Some(animated) => animated,
            None => {
                // No more than was stated, less what Rune holds without counting it.
                let most = decoding_bytes(bytes, format, size, side)? - worker::SMALL / 8;
                contain(bytes, side, size, limits().with_max_source_alloc(most.min(MOST_DECODED)))
            }
        },
        Format::Bmp | Format::Avif | Format::Heif => contain(bytes, side, size, limits()),
    }
}

const MOST_ICON_SIDE: u32 = 2048;

fn icon_limits() -> ImageLimits {
    let pixels = u64::from(MOST_ICON_SIDE) * u64::from(MOST_ICON_SIDE);
    ImageLimits::new().with_max_side(MOST_ICON_SIDE).with_max_pixels(pixels).with_max_alloc(pixels * 4)
}

/// A picture that has pixels, and not too many.
pub fn within_limits(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width.max(height) <= MOST_SIDE && u64::from(width) * u64::from(height) <= MOST_PIXELS
}

/// The size the file gives for itself, if that is within the limits.
pub fn stated_size(bytes: &[u8]) -> Option<(u32, u32)> {
    // Without `limits`' cap on memory: decoders that scale while they read need far less than a whole picture.
    let limits = ImageLimits::new().with_max_source_side(MOST_SIDE).with_max_source_pixels(MOST_PIXELS);
    let (info, format) = probe_raster_with_format(bytes, limits).ok()?;
    // An AVIF's rotation is part of its stated size. Other formats keep theirs in metadata.
    let upright = info.upright_size.filter(|_| format == RasterFormat::Avif);
    let [width, height] = upright.unwrap_or(info.encoded_size);
    within_limits(width, height).then_some((width, height))
}

/// What the finished picture takes while its colors are converted, it is turned and handed over.
pub fn result_bytes((width, height): (u32, u32), side: u32) -> u64 {
    let (width, height) = contained(width, height, side);
    u64::from(width) * u64::from(height) * 16 + worker::SMALL / 4
}

/// What decoding takes besides the file, measured for each format with room to spare. `None` when the size is
/// needed to tell, and the file doesn't give one within the limits.
pub fn decoding_bytes(bytes: &[u8], format: Format, size: Option<(u32, u32)>, side: u32) -> Option<u64> {
    // Decoded whole, at so many bytes a pixel. The result is made once the rest is down to its pixels.
    let whole = |each: u64| {
        let size = size?;
        let pixels = u64::from(size.0) * u64::from(size.1);
        Some((pixels * each + worker::SMALL / 4).max(pixels * 4 + result_bytes(size, side)))
    };
    match format {
        Format::Jpeg => jpeg::decoding_bytes(bytes, side),
        Format::Png if raster::is_interlaced(bytes) => whole(8),
        Format::Png => Some(result_bytes(size?, side)),
        Format::Webp if !animation::is_animated_webp(bytes) => Some(webp::decoding_bytes(bytes, size?, side)),
        Format::Gif | Format::Webp => Some(animation::decoding_bytes(size?).max(whole(9)?)),
        Format::Bmp | Format::Heif => whole(9),
        Format::Avif => whole(12),
        Format::Jxl => Some(raster::jxl_bytes(size?, side)),
        Format::Ico | Format::Icns => Some(worker::SMALL),
        Format::Svg => Some(MOST_DECODED / 2),
        Format::Other(_) => Some(MOST_DECODED),
    }
}

/// An icon file cut down to its first picture, the one shown, since Rune would pick the best.
fn first_icon(bytes: &[u8]) -> Option<Vec<u8>> {
    let icon = matches!(bytes.get(..4)?, [0, 0, 1 | 2, 0]);
    if !icon || u16::from_le_bytes([*bytes.get(4)?, *bytes.get(5)?]) < 2 {
        return None;
    }
    let entry = bytes.get(6..22)?;
    let number = |at: usize| Some(u32::from_le_bytes(entry.get(at..at + 4)?.try_into().ok()?) as usize);
    let (length, offset) = (number(8)?, number(12)?);
    let picture = bytes.get(offset..offset.checked_add(length)?)?;
    let mut single = bytes[..4].to_vec();
    single.extend([1, 0]);
    single.extend(&entry[..12]);
    single.extend(22u32.to_le_bytes());
    single.extend(picture);
    Some(single)
}

fn decode_svg(bytes: &[u8], fit: Fit, font: Option<Arc<[u8]>>) -> Option<Loaded> {
    // Drawn a pixel wide for its size alone.
    let (_, _, natural, _) = svg_rgba_with_size_and_limits(bytes, 1, limits()).ok()?;
    let [width, height] = natural.map(|side| side.round().max(1.0));
    let (box_width, box_height) = fit.vector_box();
    let scale = (box_width as f32 / width).min(box_height as f32 / height);
    let longest = (width.max(height) * scale).round().max(1.0) as u32;
    let mut options = SvgRasterOptions::new(longest).limits(limits());
    if let Some(font) = font {
        options = options.font_bytes(font);
    }
    let (w, h, rgba) = svg_rgba_with_options(bytes, &options).ok()?;
    Some(Loaded::still(frame(w, h, rgba), Some((width as u32, height as u32))))
}

/// Turned and mirrored as a photo's metadata asks for.
pub fn upright(picture: Frame, orientation: Orientation) -> Frame {
    // Pixels near each other in both pictures are moved together, for the processor's cache.
    const TILE: usize = 32;
    let (width, height) = (picture.width as usize, picture.height as usize);
    let (right, bottom) = (width.saturating_sub(1), height.saturating_sub(1));
    // Where the result's pixel at `x`, `y` comes from.
    let from: fn(usize, usize, usize, usize) -> (usize, usize) = match orientation {
        Orientation::NoTransforms => return picture,
        Orientation::FlipHorizontal => |x, y, right, _| (right - x, y),
        Orientation::Rotate180 => |x, y, right, bottom| (right - x, bottom - y),
        Orientation::FlipVertical => |x, y, _, bottom| (x, bottom - y),
        Orientation::Rotate90FlipH => |x, y, _, _| (y, x),
        Orientation::Rotate90 => |x, y, _, bottom| (y, bottom - x),
        Orientation::Rotate270FlipH => |x, y, right, bottom| (right - y, bottom - x),
        Orientation::Rotate270 => |x, y, right, _| (right - y, x),
    };
    let sideways = from(1, 0, 1, 1).0 == from(0, 0, 1, 1).0;
    let (across, down) = if sideways { (picture.height, picture.width) } else { (picture.width, picture.height) };
    let mut rgba = blank(across, down);
    let source = picture.rgba.as_chunks::<4>().0;
    let across_pixels = across as usize;
    if let Some(turned) = Arc::get_mut(&mut rgba) {
        for (band, rows) in turned.as_chunks_mut::<4>().0.chunks_mut(across_pixels * TILE).enumerate() {
            for left in (0..across_pixels).step_by(TILE) {
                for (row, to) in rows.chunks_exact_mut(across_pixels).enumerate() {
                    let tile = &mut to[left..across_pixels.min(left + TILE)];
                    for (i, to) in tile.iter_mut().enumerate() {
                        let (x, y) = from(left + i, band * TILE + row, right, bottom);
                        *to = source[y * width + x];
                    }
                }
            }
        }
    }
    Frame { rgba, width: across, height: down, delay_ms: picture.delay_ms }
}

/// The size `width × height` takes within a square, without growing.
pub fn contained(width: u32, height: u32, side: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= side {
        return (width, height);
    }
    let scaled = |length: u32| ((f64::from(length) * f64::from(side) / f64::from(longest)).round() as u32).max(1);
    (scaled(width), scaled(height))
}

pub fn shrink(width: u32, height: u32, rgba: &[u8], side: u32) -> Option<Frame> {
    let (w, h) = contained(width, height, side);
    if (w, h) == (width, height) {
        return Some(Frame { rgba: rgba.into(), width, height, delay_ms: 0 });
    }
    Some(frame(w, h, downsample_rgba(width, height, rgba, w, h).ok()?))
}

pub fn icon(path: &Path, size: u32, ink: [u8; 3]) -> Option<Frame> {
    let bytes = read_file(path, MOST_ENCODED, &Cancel::default())?.ok()??;
    let format = sniff(&bytes, "")?;
    let size = size.max(1);
    let decoded = decode(bytes, format, Fit::Square(size), None, &Cancel::default(), &mut |_| {})??;
    let small = decoded.frames.into_iter().next()?;
    let (width, height) = (small.width, small.height);
    let mut rgba = if width.max(height) < size {
        enlarge(&small, size)?
    } else {
        image::RgbaImage::from_raw(width, height, small.rgba.to_vec())?
    };
    if is_single_grey(rgba.as_raw()) {
        for pixel in rgba.pixels_mut().filter(|pixel| pixel.0[3] > 0) {
            pixel.0[..3].copy_from_slice(&ink);
        }
    }
    Some(frame(rgba.width(), rgba.height(), rgba.into_raw()))
}

fn enlarge(small: &Frame, size: u32) -> Option<image::RgbaImage> {
    let scale = f64::from(size) / f64::from(small.width.max(small.height));
    let side = |length: u32| ((f64::from(length) * scale).round() as u32).clamp(1, size);
    // Transparent pixels carry no color, so it must not bleed into their neighbours.
    let premultiplied = small.rgba.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| {
        let alpha = f32::from(a) / 255.0;
        [f32::from(r) * alpha, f32::from(g) * alpha, f32::from(b) * alpha, f32::from(a)].map(|c| c / 255.0)
    });
    let source = image::Rgba32FImage::from_raw(small.width, small.height, premultiplied.collect())?;
    let large = image::imageops::resize(&source, side(small.width), side(small.height), image::imageops::FilterType::Triangle);
    let straight = large.as_raw().as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| {
        let byte = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        let color = |c: f32| if a > 0.0 { byte(c / a) } else { 0 };
        [color(r), color(g), color(b), byte(a)]
    });
    image::RgbaImage::from_raw(large.width(), large.height(), straight.collect())
}

/// Faint edge pixels lose color precision, so only solid ones are judged.
fn is_single_grey(rgba: &[u8]) -> bool {
    const TOLERANCE: u8 = 8;
    let mut grey = None;
    for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
        if a < 128 {
            continue;
        }
        let grey = *grey.get_or_insert(r);
        if [r, g, b].iter().any(|c| c.abs_diff(grey) > TOLERANCE) {
            return false;
        }
    }
    grey.is_some()
}
