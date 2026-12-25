//! Pictures, drawn no larger than the pane needs.

use std::path::Path;
use std::sync::Arc;

use image::metadata::Orientation;
use image::{DynamicImage, ImageFormat};
use rune::image::native_svg::svg_rgba_with_size_and_limits;
use rune::{
    ImageLimits, RasterFormat, SvgRasterOptions, downsample_rgba, probe_raster_with_format, raster_rgba_contain,
    svg_rgba_with_options,
};
use scout_core::Cancel;

use crate::{Frame, animation, jpeg, raster, read_file, worker};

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
enum Format {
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

fn sniff(bytes: &[u8], mime: &str) -> Option<Format> {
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

#[derive(Clone, Copy, Debug)]
enum Fit {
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

pub fn frame(width: u32, height: u32, rgba: Vec<u8>) -> Frame {
    Frame { rgba: rgba.into(), width, height, delay_ms: 0 }
}

/// `None` once cancelled, `Some(None)` for a picture that can't be decoded within the limits.
fn decode(
    bytes: Arc<[u8]>,
    format: Format,
    fit: Fit,
    font: Option<Arc<[u8]>>,
    cancel: &Cancel,
    early: &mut dyn FnMut(Loaded),
) -> Option<Option<Loaded>> {
    let size = stated_size(&bytes);
    let need = decoding_bytes(&bytes, format, size);
    if need > MOST_DECODED {
        return Some(None);
    }
    let inner = cancel.clone();
    worker::run(cancel, need + bytes.len() as u64, early, move |early| {
        let side = fit.raster_side();
        match format {
            Format::Svg => decode_svg(&bytes, fit, font),
            Format::Other(format) => raster::other(&bytes, format, side, &inner),
            Format::Jxl => raster::jxl(&bytes, side, size, &inner),
            Format::Jpeg => jpeg::decode(&bytes, side, &inner)
                .or_else(|| Some(Loaded::still(raster::rune_cancellable(&bytes, side, &inner)?, size))),
            Format::Png => Some(Loaded::still(raster::rune_cancellable(&bytes, side, &inner)?, size)),
            Format::Icns => {
                // They stay small, and nothing else tells the size.
                let (width, height, rgba) = raster_rgba_contain(&bytes, 4096, 4096, limits()).ok()?;
                Some(Loaded::still(shrink(width, height, &rgba, side)?, Some((width, height))))
            }
            Format::Ico => {
                let first = first_icon(&bytes);
                let bytes = first.as_deref().unwrap_or(&bytes);
                contain(bytes, side, stated_size(bytes))
            }
            Format::Gif | Format::Webp => match animation::load(&bytes, side, &inner, early) {
                Some(animated) => animated,
                None => contain(&bytes, side, size),
            },
            Format::Bmp | Format::Avif | Format::Heif => contain(&bytes, side, size),
        }
    })
}

fn contain(bytes: &[u8], side: u32, size: Option<(u32, u32)>) -> Option<Loaded> {
    let (width, height, rgba) = raster_rgba_contain(bytes, side, side, limits()).ok()?;
    Some(Loaded::still(frame(width, height, rgba), size))
}

/// The size the file gives for itself.
pub fn stated_size(bytes: &[u8]) -> Option<(u32, u32)> {
    // Without `limits`' cap on memory: decoders that scale while they read need far less than a whole picture.
    let limits = ImageLimits::new().with_max_source_side(MOST_SIDE).with_max_source_pixels(MOST_PIXELS);
    let (info, format) = probe_raster_with_format(bytes, limits).ok()?;
    // An AVIF's rotation is part of its stated size. Other formats keep theirs in metadata.
    let upright = info.upright_size.filter(|_| format == RasterFormat::Avif);
    let [width, height] = upright.unwrap_or(info.encoded_size);
    Some((width, height))
}

/// What decoding takes besides the file, measured for each format with room to spare.
fn decoding_bytes(bytes: &[u8], format: Format, size: Option<(u32, u32)>) -> u64 {
    let pixels = size.map_or(0, |(width, height)| u64::from(width) * u64::from(height));
    let each = match format {
        Format::Jpeg if jpeg::is_progressive(bytes) => 7,
        Format::Png if bytes.get(28) != Some(&0) => 8,
        // Scaled while they are read.
        Format::Jpeg | Format::Png => return worker::SMALL / 2,
        Format::Gif | Format::Webp => {
            return animation::decoding_bytes(size).max(pixels * 9);
        }
        Format::Bmp | Format::Heif => 9,
        Format::Avif => 12,
        // Up to 1024 pixels a side.
        Format::Ico | Format::Icns => return worker::SMALL / 2,
        Format::Svg => return MOST_DECODED / 2,
        Format::Jxl | Format::Other(_) => return MOST_DECODED,
    };
    pixels * each + worker::SMALL / 4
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

pub fn upright(small: Frame, orientation: Orientation) -> Option<Frame> {
    if orientation == Orientation::NoTransforms {
        return Some(small);
    }
    let mut image = DynamicImage::ImageRgba8(image::RgbaImage::from_raw(small.width, small.height, small.rgba.to_vec())?);
    image.apply_orientation(orientation);
    Some(frame(image.width(), image.height(), image.into_rgba8().into_raw()))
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
    let rgba = if (w, h) == (width, height) { rgba.to_vec() } else { downsample_rgba(width, height, rgba, w, h).ok()? };
    Some(frame(w, h, rgba))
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
