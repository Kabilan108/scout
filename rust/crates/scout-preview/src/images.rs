//! Still pictures, drawn no larger than the pane needs.

use std::path::Path;
use std::sync::Arc;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use rune::image::native_svg::svg_rgba_with_size_and_limits;
use rune::{
    ImageLimits, RasterFormat, SvgRasterOptions, downsample_rgba, probe_raster_with_format, raster_rgba_contain,
    svg_rgba_with_options,
};
use scout_core::Cancel;
use tiff::ColorType;
use tiff::decoder::{Decoder, DecodingResult};
use tiff::tags::Tag;

use crate::{Frame, animation, read_file, worker};

pub const UNSUPPORTED: &str = "Unsupported image format";
pub const UNREADABLE: &str = "Unable to read image data";
const NOT_OPENED: &str = "File not found";

/// The largest file read whole, to decode from memory.
const MOST_ENCODED: u64 = 256 * 1024 * 1024;
/// What a decoder may hold when it can't scale while it reads. A 100-megapixel RGBA image takes 400 MB.
const MOST_DECODED: u64 = 512 * 1024 * 1024;
const MOST_PIXELS: u64 = 200_000_000;
const MOST_SIDE: u32 = 65_535;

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
    Rune,
    Icns,
    Svg,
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
    let brand = bytes.get(4..12).is_some_and(|b| b.starts_with(b"ftyp") || b == b"JXL \r\n\x87\n");
    if brand || bytes.starts_with(&[0xFF, 0x0A]) {
        return Some(Format::Rune);
    }
    match image::guess_format(bytes) {
        Ok(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP | ImageFormat::Bmp | ImageFormat::Ico) => {
            Some(Format::Rune)
        }
        Ok(format @ (ImageFormat::Tiff | ImageFormat::Pnm | ImageFormat::Qoi | ImageFormat::Hdr)) => Some(Format::Other(format)),
        _ if bytes.starts_with(&[0, 0, 2, 0]) => Some(Format::Rune),
        _ if mime == TGA => Some(Format::Other(ImageFormat::Tga)),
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
        Ok(Some(bytes)) => Arc::<[u8]>::from(bytes),
        Ok(None) => return Some(Err(UNREADABLE.into())),
        Err(_) => return Some(Err(NOT_OPENED.into())),
    };
    let Some(format) = sniff(&bytes, mime) else { return Some(Err(UNSUPPORTED.into())) };
    if format == Format::Rune
        && let Some(result) = animation::load(&bytes, target, cancel, early)
    {
        return result.map(|loaded| loaded.map_err(|()| UNREADABLE.into()));
    }
    let decoded = worker::run(cancel, move || decode(&bytes, format, Fit::Pane(target), font))?;
    Some(decoded.flatten().ok_or_else(|| UNREADABLE.into()))
}

/// Pixels a helper program printed as PNG, at the size it chose.
pub fn decode_png(bytes: Vec<u8>, cancel: &Cancel) -> Option<Option<Frame>> {
    let decoded = worker::run(cancel, move || {
        let (width, height, rgba) = raster_rgba_contain(&bytes, MOST_SIDE, MOST_SIDE, limits()).ok()?;
        Some(frame(width, height, rgba))
    })?;
    Some(decoded.flatten())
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

fn decode(bytes: &[u8], format: Format, fit: Fit, font: Option<Arc<[u8]>>) -> Option<Loaded> {
    match format {
        Format::Svg => decode_svg(bytes, fit, font),
        Format::Other(format) => decode_other(bytes, format, fit),
        Format::Rune | Format::Icns => {
            let first_icon = first_icon(bytes);
            let bytes = first_icon.as_deref().unwrap_or(bytes);
            let side = fit.raster_side();
            let Ok((width, height, rgba)) = raster_rgba_contain(bytes, side, side, limits()) else {
                // Rune refuses a photo that was cut short. This decoder draws the part that's there.
                return bytes.starts_with(&[0xFF, 0xD8]).then(|| decode_other(bytes, ImageFormat::Jpeg, fit)).flatten();
            };
            let original = match probe_raster_with_format(bytes, limits()) {
                // An AVIF's rotation is part of its stated size. Other formats keep theirs in metadata.
                Ok((info, RasterFormat::Avif)) => Some(info.upright_size.unwrap_or(info.encoded_size)),
                Ok((info, _)) => Some(info.encoded_size),
                Err(_) => None,
            };
            Some(Loaded::still(frame(width, height, rgba), original.map(|[w, h]| (w, h))))
        }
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

fn decode_other(bytes: &[u8], format: ImageFormat, fit: Fit) -> Option<Loaded> {
    if format == ImageFormat::Tiff
        && let Some(palette) = decode_palette_tiff(bytes, fit)
    {
        return Some(palette);
    }
    let mut reader = ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut allowed = image::Limits::default();
    allowed.max_image_width = Some(MOST_SIDE);
    allowed.max_image_height = Some(MOST_SIDE);
    allowed.max_alloc = Some(MOST_DECODED);
    reader.limits(allowed);
    let mut decoder = reader.into_decoder().ok()?;
    let original = decoder.dimensions();
    if u64::from(original.0) * u64::from(original.1) > MOST_DECODED / 4 {
        return None;
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let rgba = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
    upright(rgba, orientation, original, fit)
}

/// The `tiff` crate, which `image` uses too, has no palettes. Called grey, the same file reads as its color numbers.
fn decode_palette_tiff(bytes: &[u8], fit: Fit) -> Option<Loaded> {
    let mut allowed = tiff::decoder::Limits::default();
    allowed.decoding_buffer_size = MOST_DECODED as usize / 4;
    allowed.intermediate_buffer_size = MOST_DECODED as usize / 4;
    let grey = palette_called_grey(bytes)?;
    let mut decoder = Decoder::new(std::io::Cursor::new(grey)).ok()?.with_limits(allowed);
    let ColorType::Gray(bits @ (1 | 2 | 4 | 8)) = decoder.colortype().ok()? else { return None };
    let (width, height) = decoder.dimensions().ok()?;
    if u64::from(width) * u64::from(height) > MOST_DECODED / 4 {
        return None;
    }
    let turned = decoder.find_tag(Tag::Orientation).ok()?.and_then(|value| value.into_u16().ok());
    let colors = decoder.get_tag_u16_vec(Tag::ColorMap).ok()?;
    let DecodingResult::U8(indices) = decoder.read_image().ok()? else { return None };

    let (reds, rest) = colors.split_at_checked(1 << bits)?;
    let (greens, blues) = rest.split_at_checked(1 << bits)?;
    let row_bytes = (width as usize * usize::from(bits)).div_ceil(8);
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for row in indices.chunks_exact(row_bytes).take(height as usize) {
        for x in 0..width as usize {
            let bit = x * usize::from(bits);
            let shift = 8 - usize::from(bits) - bit % 8;
            let index = usize::from(row[bit / 8] >> shift) & ((1 << bits) - 1);
            rgba.extend([reds, greens, blues].map(|c| c.get(index).map_or(0, |value| (value >> 8) as u8)));
            rgba.push(255);
        }
    }
    let orientation = turned.and_then(|value| Orientation::from_exif(u8::try_from(value).ok()?));
    let picture = image::RgbaImage::from_raw(width, height, rgba)?;
    upright(picture, orientation.unwrap_or(Orientation::NoTransforms), (width, height), fit)
}

/// The file with its first picture's photometric interpretation changed, or `None` when that isn't a palette.
fn palette_called_grey(bytes: &[u8]) -> Option<Vec<u8>> {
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
    if short(entry + 8)? != PALETTE {
        return None;
    }
    let mut grey = bytes.to_vec();
    let value = if little { BLACK_IS_ZERO.to_le_bytes() } else { BLACK_IS_ZERO.to_be_bytes() };
    grey[entry + 8..entry + 10].copy_from_slice(&value);
    Some(grey)
}

/// Shrinks first, so that only the small picture is turned.
fn upright(rgba: image::RgbaImage, orientation: Orientation, original: (u32, u32), fit: Fit) -> Option<Loaded> {
    let small = shrink(rgba.width(), rgba.height(), rgba.into_raw(), fit.raster_side())?;
    let mut upright = DynamicImage::ImageRgba8(image::RgbaImage::from_raw(small.width, small.height, small.rgba.to_vec())?);
    upright.apply_orientation(orientation);
    Some(Loaded::still(frame(upright.width(), upright.height(), upright.into_rgba8().into_raw()), Some(original)))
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

pub fn shrink(width: u32, height: u32, rgba: Vec<u8>, side: u32) -> Option<Frame> {
    let (w, h) = contained(width, height, side);
    let rgba = if (w, h) == (width, height) { rgba } else { downsample_rgba(width, height, &rgba, w, h).ok()? };
    Some(frame(w, h, rgba))
}

pub fn icon(path: &Path, size: u32, ink: [u8; 3]) -> Option<Frame> {
    let bytes = read_file(path, MOST_ENCODED, &Cancel::default())?.ok()??;
    let format = sniff(&bytes, "")?;
    let size = size.max(1);
    let decoded = worker::run(&Cancel::default(), move || decode(&bytes, format, Fit::Square(size), None))?.flatten()?;
    let small = decoded.frames.into_iter().next()?;
    let (width, height) = (small.width, small.height);
    let mut rgba = if width.max(height) < size {
        enlarge(&small, size)?
    } else {
        image::RgbaImage::from_raw(width, height, small.rgba.to_vec())?
    };
    if is_single_grey(rgba.as_raw()) {
        for pixel in rgba.pixels_mut() {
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
