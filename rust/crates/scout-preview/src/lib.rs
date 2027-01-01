//! What the preview pane shows, loaded off the UI thread. Qt source: preview.cpp.
//! No views here: the app draws a [`Preview`].

mod animation;
mod archive;
mod helper;
mod highlight;
mod images;
mod jpeg;
mod libwebp;
mod raster;
mod shrink;
mod text;
mod webp;
mod worker;

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rustix::fs::{Mode, OFlags};
use scout_core::entry::{FileEntry, human_size};
use scout_core::mime::{self, MimeType};
use scout_core::{Cancel, os_message};

use helper::Helpers;
use images::{Loaded, Target};

/// The pane in device pixels, before Qt's clamps (imageTargetSize in preview.cpp), and the font for SVG text.
#[derive(Clone, Debug)]
pub struct PreviewOptions {
    pub width: u32,
    pub height: u32,
    pub font: Option<Arc<[u8]>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Plain,
    Comment,
    Keyword,
    String,
    Number,
    Type,
    Function,
    Variable,
    Constant,
    Operator,
    Punctuation,
    Tag,
    Attribute,
    Heading,
    Emphasis,
    Link,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextPreview {
    /// Without line endings.
    pub lines: Vec<String>,
    /// Empty when nothing is highlighted. Otherwise one entry per line: `(byte length, token)` runs covering it.
    pub tokens: Vec<Vec<(u32, Token)>>,
    /// Line numbers make sense: a file's text, not a hex dump or a listing.
    pub is_file_text: bool,
}

#[derive(Clone, Debug)]
pub struct Frame {
    /// Straight-alpha RGBA, `width * height * 4` bytes.
    pub rgba: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
    pub delay_ms: u32,
}

#[derive(Clone, Debug)]
pub struct ImagePreview {
    /// One, or an animation's. None when a PDF page after the first can't be drawn; the caption says so.
    pub frames: Vec<Frame>,
    /// How often an animation plays again after the first time. `None` for ever.
    pub repeat: Option<u32>,
    pub has_alpha: bool,
    pub caption: String,
}

#[derive(Clone, Debug)]
pub enum Preview {
    Text(TextPreview),
    Image(ImagePreview),
    /// `page` counts from 1. `pages` is `None` when pdfinfo can't tell.
    Pdf {
        image: ImagePreview,
        page: u32,
        pages: Option<u32>,
    },
    /// The file card, with the type's description and an extra line such as "empty file".
    Info {
        description: String,
        note: String,
    },
}

impl Preview {
    /// Whether the file should have had a better preview, as a picture that is broken or of a format scout can't draw.
    /// A card is all there is for an empty file, a device or a sound.
    pub fn failed(&self) -> bool {
        match self {
            Self::Text(text) => !text.is_file_text && text.lines.first().is_some_and(|line| line.starts_with(NO_ARCHIVE)),
            Self::Image(image) => image.frames.is_empty(),
            Self::Pdf { image, .. } => image.frames.is_empty(),
            Self::Info { description, note } => ![BROKEN_LINK, SPECIAL, EMPTY].contains(&note.as_str()) && note != description,
        }
    }
}

const BROKEN_LINK: &str = "broken symbolic link";
const SPECIAL: &str = "special file";
const EMPTY: &str = "empty file";
/// What the listing of an archive begins with if there is none.
const NO_ARCHIVE: &str = "could not read archive: ";

/// Loads a file's preview (never a folder's) on the calling thread. `page` is for PDFs; `pages` is
/// their count from an earlier load, so turning a page doesn't run pdfinfo again.
/// Returns `None` once cancelled, and kills any helper program.
pub fn load(entry: &FileEntry, page: u32, pages: Option<u32>, options: &PreviewOptions, cancel: &Cancel) -> Option<Preview> {
    load_in_steps(entry, page, pages, options, cancel, &mut |_| {})
}

/// As [`load`], and calls `early` with what can be shown while the rest loads: an animation's first frame, or
/// a PDF's page before its pages are counted.
pub fn load_in_steps(
    entry: &FileEntry,
    page: u32,
    pages: Option<u32>,
    options: &PreviewOptions,
    cancel: &Cancel,
    early: &mut dyn FnMut(Preview),
) -> Option<Preview> {
    Request { entry, target: Target::new(options.width, options.height), options, cancel }.load(
        page,
        pages,
        &Helpers::installed(),
        early,
    )
}

/// An action's icon, `size` device pixels: ones in a single black, white or grey tone are redrawn in `ink`. `None` if it can't be read.
pub fn icon(path: &Path, size: u32, ink: [u8; 3]) -> Option<Frame> {
    images::icon(path, size, ink)
}

/// "2026-07-04 09:30", in the local time zone. Empty for a time no calendar has.
pub fn format_time(seconds: i64) -> String {
    format_time_in(seconds, TimeZone::system())
}

fn format_time_in(seconds: i64, zone: TimeZone) -> String {
    let Ok(time) = Timestamp::from_second(seconds) else { return String::new() };
    time.to_zoned(zone).strftime("%Y-%m-%d %H:%M").to_string()
}

struct Request<'a> {
    entry: &'a FileEntry,
    target: Target,
    options: &'a PreviewOptions,
    cancel: &'a Cancel,
}

impl Request<'_> {
    fn load(&self, page: u32, pages: Option<u32>, helpers: &Helpers, early: &mut dyn FnMut(Preview)) -> Option<Preview> {
        let (entry, cancel) = (self.entry, self.cancel);
        if cancel.is_cancelled() {
            return None;
        }
        if entry.is_broken_link {
            return Some(Preview::Info { description: String::new(), note: BROKEN_LINK.into() });
        }
        let mime = mime::for_path(&entry.path);
        if cancel.is_cancelled() {
            return None;
        }
        let info = |note: &str| Some(Preview::Info { description: mime.comment.clone(), note: note.into() });
        // Reading a FIFO or device would block.
        if !entry.is_regular {
            return info(SPECIAL);
        }
        if entry.size == 0 {
            return info(EMPTY);
        }
        match images::kind(&entry.path, &mime.name) {
            images::Kind::Drawn => return self.image(&mime, early),
            images::Kind::NotDrawn => return info(images::UNSUPPORTED),
            images::Kind::NotAnImage => {}
        }
        if let Some(pdftoppm) = &helpers.pdftoppm
            && mime.inherits("application/pdf")
        {
            return self.pdf(&mime, pdftoppm, helpers, page.max(1), pages, early);
        }
        if let Some(program) = &helpers.ffmpegthumbnailer
            && mime.name.starts_with("video/")
        {
            let width = self.target.width.to_string();
            let mut args = vec![OsString::from("-i"), helper::file_argument(&entry.path)];
            args.extend(["-o", "-", "-c", "png", "-s", &width].map(OsString::from));
            let png = helper::run(program, &args, helpers.time_limit, helper::MOST_OUTPUT, cancel, &Cancel::default())?;
            let frame = match png {
                Some(png) => images::decode_png(png, cancel)?,
                None => None,
            };
            return match frame {
                Some(frame) => Some(Preview::Image(still(frame, self.caption()))),
                None => info("no preview available"),
            };
        }
        if ARCHIVE_TYPES.iter().any(|name| mime.inherits(name)) {
            let (path, inner) = (entry.path.clone(), cancel.clone());
            // On a thread of its own, where libarchive can't hold up a cancel.
            let listing = worker::run(cancel, worker::SMALL, &mut |_| {}, move |_| {
                archive::list(&path, archive::Limits::default(), &inner)
            })?;
            let listing = listing.unwrap_or_else(|| NO_ARCHIVE.into());
            return Some(Preview::Text(TextPreview { lines: text::lines(&listing), tokens: Vec::new(), is_file_text: false }));
        }
        if mime.name.starts_with("audio/") || mime.name.starts_with("font/") {
            return info(&mime.comment);
        }
        match read_start(&entry.path, text::TEXT_BYTES) {
            Ok(data) => self.text(&data, &mime),
            Err(error) => info(&os_message(&error)),
        }
    }

    fn caption(&self) -> String {
        let name = scout_core::display_name(&self.entry.name);
        format!("{name} · {} · {}", human_size(self.entry.size), format_time(self.entry.mtime))
    }

    fn image(&self, mime: &MimeType, early: &mut dyn FnMut(Preview)) -> Option<Preview> {
        let preview = |loaded: Loaded| {
            let mut caption = self.caption();
            if let Some((width, height)) = loaded.original {
                caption += &format!(" · {width}×{height}");
            }
            if loaded.frame_count > 1 {
                caption += &format!(" · {} frames", loaded.frame_count);
            }
            Preview::Image(image(loaded.frames, loaded.repeat, caption))
        };
        let mut early = |loaded: Loaded| early(preview(loaded));
        let font = self.options.font.clone();
        Some(match images::load(&self.entry.path, &mime.name, self.target, font, self.cancel, &mut early)? {
            Ok(loaded) => preview(loaded),
            Err(note) => Preview::Info { description: mime.comment.clone(), note },
        })
    }

    fn pdf(
        &self,
        mime: &MimeType,
        pdftoppm: &Path,
        helpers: &Helpers,
        page: u32,
        pages: Option<u32>,
        early: &mut dyn FnMut(Preview),
    ) -> Option<Preview> {
        let number = page.to_string();
        // The shape of the page isn't known. Asking pdfinfo first would take longer than drawing the page to fit saves.
        let side = self.target.longest();
        let scale = side.to_string();
        // No output root: given one, even "-", pdftoppm writes a file instead of stdout. Nor `-png`: packing takes
        // several times as long as drawing.
        let mut args: Vec<_> =
            ["-f", &number, "-l", &number, "-scale-to", &scale, "-singlefile", "--"].map(OsString::from).into();
        args.push(helper::file_argument(&self.entry.path));

        let preview = |frame: Option<Frame>, pages: Option<u32>| {
            let place = pages.map_or(format!("page {page}"), |pages| format!("page {page} of {pages}"));
            let mut caption = format!("{} · {place}", self.caption());
            if frame.is_none() {
                caption += " · can't render this page";
            }
            Preview::Pdf { image: image(frame.into_iter().collect(), Some(0), caption), page, pages }
        };
        let uncounted = Cancel::default();
        std::thread::scope(|scope| {
            let counting = helpers.pdfinfo.as_deref().filter(|_| pages.is_none()).map(|program| {
                let uncounted = &uncounted;
                scope.spawn(move || {
                    let args = ["--".into(), helper::file_argument(&self.entry.path)];
                    let output =
                        helper::run(program, &args, helpers.time_limit, helper::MOST_OUTPUT, self.cancel, uncounted).flatten();
                    output.and_then(|output| page_count(&output))
                })
            });
            let most = images::page_bytes(side);
            let frame = match helper::run(pdftoppm, &args, helpers.time_limit, most, self.cancel, &Cancel::default())? {
                Some(page) => images::decode_page(&page, side, self.cancel)?,
                None => None,
            };
            if frame.is_none() && page == 1 {
                uncounted.cancel();
                return Some(Preview::Info { description: mime.comment.clone(), note: "no preview available".into() });
            }
            let Some(counting) = counting else { return Some(preview(frame, pages)) };
            if !counting.is_finished() && !self.cancel.is_cancelled() {
                early(preview(frame.clone(), None));
            }
            let pages = counting.join().ok().flatten();
            (!self.cancel.is_cancelled()).then(|| preview(frame, pages))
        })
    }

    fn text(&self, data: &[u8], mime: &MimeType) -> Option<Preview> {
        let Some(lines) = text::read(data, mime) else {
            return Some(Preview::Text(TextPreview { lines: text::hex_dump(data), tokens: Vec::new(), is_file_text: false }));
        };
        let first = lines.first().map_or("", String::as_str);
        let tokens = match highlight::language(&self.entry.path, mime, first) {
            Some(lang) => highlight::tokens(lang, &lines, self.cancel)?,
            None => Vec::new(),
        };
        Some(Preview::Text(TextPreview { lines, tokens, is_file_text: true }))
    }
}

const ARCHIVE_TYPES: [&str; 16] = [
    "application/zip",
    "application/x-tar",
    "application/x-compressed-tar",
    "application/x-bzip-compressed-tar",
    "application/x-xz-compressed-tar",
    "application/x-zstd-compressed-tar",
    "application/x-7z-compressed",
    "application/vnd.rar",
    "application/x-rar",
    "application/x-cpio",
    "application/vnd.debian.binary-package",
    "application/x-rpm",
    "application/x-iso9660-image",
    "application/x-archive",
    "application/x-lzma-compressed-tar",
    "application/x-tarz",
];

fn image(frames: Vec<Frame>, repeat: Option<u32>, caption: String) -> ImagePreview {
    // A run of pixels at once, which the compiler can do many at a time.
    let clear = |pixels: &[u8]| pixels.as_chunks::<4>().0.iter().fold(255, |all, pixel| all & pixel[3]) != 255;
    let has_alpha = frames.iter().any(|frame| frame.rgba.chunks(4096).any(clear));
    ImagePreview { frames, repeat, has_alpha, caption }
}

fn still(frame: Frame, caption: String) -> ImagePreview {
    image(vec![frame], Some(0), caption)
}

fn page_count(pdfinfo: &[u8]) -> Option<u32> {
    let output = String::from_utf8_lossy(pdfinfo);
    let count = output.lines().find_map(|line| line.strip_prefix("Pages:")?.trim().parse().ok())?;
    (count > 0).then_some(count)
}

/// Opens a file without waiting on one that has become a FIFO since it was listed.
fn open_regular(path: &Path) -> io::Result<File> {
    let file = File::from(rustix::fs::open(path, OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?);
    if file.metadata()?.is_file() { Ok(file) } else { Err(io::Error::other("not a regular file")) }
}

fn read_start(path: &Path, most: usize) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    open_regular(path)?.take(most as u64).read_to_end(&mut data)?;
    Ok(data)
}

/// A whole file, or `Ok(None)` for one over `most` bytes. `None` once cancelled.
fn read_file(path: &Path, most: u64, cancel: &Cancel) -> Option<io::Result<Option<Arc<[u8]>>>> {
    const CHUNK: usize = 4 * 1024 * 1024;
    let read = || -> io::Result<Option<Arc<[u8]>>> {
        let mut file = open_regular(path)?;
        let length = file.metadata()?.len();
        let Some(length) = usize::try_from(length).ok().filter(|_| length <= most) else { return Ok(None) };
        // Read in place: a second copy of a large file would count twice.
        let mut data: Arc<[u8]> = std::iter::repeat_n(0, length).collect();
        let mut filled = 0;
        if let Some(buffer) = Arc::get_mut(&mut data) {
            while filled < length && !cancel.is_cancelled() {
                match file.read(&mut buffer[filled..length.min(filled + CHUNK)]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
        }
        // Cut short since its length was read.
        Ok(Some(if filled == length { data } else { data[..filled].into() }))
    };
    let result = read();
    (!cancel.is_cancelled()).then_some(result)
}

#[cfg(test)]
mod tests;
