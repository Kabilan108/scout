use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use zune_core::bytestream::ZCursor;
use zune_jpeg::JpegDecoder;

use super::*;
use crate::animation::{Info, MOST_KEPT, Plan};

const PANE: PreviewOptions = PreviewOptions { width: 600, height: 400, font: None };
const RED: [u8; 4] = [255, 0, 0, 255];
const LIME: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

fn folder() -> TempDir {
    tempfile::tempdir().expect("a temporary folder")
}

fn entry(path: &Path) -> FileEntry {
    let meta = path.symlink_metadata().expect("the test's own file");
    let name = path.file_name().expect("a file name").to_owned();
    // 2026-07-04 09:30 UTC
    FileEntry {
        name,
        path: path.into(),
        is_regular: meta.is_file(),
        size: meta.len(),
        mtime: 1_783_157_400,
        ..FileEntry::default()
    }
}

fn write(folder: &TempDir, name: impl AsRef<OsStr>, data: impl AsRef<[u8]>) -> PathBuf {
    let path = folder.path().join(name.as_ref());
    fs::write(&path, data).expect("write a test file");
    path
}

fn show(path: &Path) -> Preview {
    load(&entry(path), 1, None, &PANE, &Cancel::default()).expect("not cancelled")
}

fn show_with(path: &Path, page: u32, pages: Option<u32>, helpers: &Helpers, cancel: &Cancel) -> Option<Preview> {
    let request = Request { entry: &entry(path), target: Target::new(600, 400), options: &PANE, cancel };
    request.load(page, pages, helpers, &mut |_| {})
}

fn picture(path: &Path) -> ImagePreview {
    match show(path) {
        Preview::Image(image) => image,
        other => panic!("{path:?} is not a picture: {other:?}"),
    }
}

fn show_missing(dir: &TempDir) -> Preview {
    let path = write(dir, "gone.png", "soon");
    let listed = entry(&path);
    fs::remove_file(path).expect("remove the test's own file");
    load(&listed, 1, None, &PANE, &Cancel::default()).expect("not cancelled")
}

fn text_of(path: &Path) -> TextPreview {
    match show(path) {
        Preview::Text(text) => text,
        other => panic!("{path:?} is not text: {other:?}"),
    }
}

fn card(preview: &Preview) -> (&str, &str) {
    match preview {
        Preview::Info { description, note } => (description, note),
        other => panic!("not a card: {other:?}"),
    }
}

fn pixel(frame: &Frame, x: u32, y: u32) -> [u8; 4] {
    let at = (y * frame.width + x) as usize * 4;
    frame.rgba[at..at + 4].try_into().expect("four bytes")
}

fn near(found: [u8; 4], wanted: [u8; 4]) -> bool {
    found.iter().zip(wanted).all(|(a, b)| a.abs_diff(b) < 12)
}

/// Top left, top right and bottom left, as three.png has red, lime and blue.
fn corners(frame: &Frame) -> [[u8; 4]; 3] {
    [pixel(frame, 1, 1), pixel(frame, frame.width - 2, 1), pixel(frame, 1, frame.height - 2)]
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(name)
}

fn stand_in(folder: &TempDir, name: &str, script: &str) -> PathBuf {
    let path = write(folder, name, format!("#!/bin/sh\n{script}\n"));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it a program");
    path
}

/// `pages` pages, each saying its number.
fn pdf(pages: usize) -> Vec<u8> {
    let mut objects = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
        format!("<</Type/Pages/Count {pages}/Kids[{}]>>", (0..pages).map(|i| format!("{} 0 R ", 4 + i * 2)).collect::<String>()),
        "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".to_owned(),
    ];
    for page in 0..pages {
        let drawing = format!("BT /F 40 Tf 20 60 Td (page {}) Tj ET", page + 1);
        objects.push(format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 200]/Resources<</Font<</F 3 0 R>>>>/Contents {} 0 R>>",
            5 + page * 2
        ));
        objects.push(format!("<</Length {}>>stream\n{drawing}\nendstream", drawing.len()));
    }
    let mut out = "%PDF-1.4\n".to_owned();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let start = out.len();
    out += &format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    out.extend(offsets.iter().map(|at| format!("{at:010} 00000 n \n")));
    out += &format!("trailer<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n", objects.len() + 1);
    out.into_bytes()
}

fn poppler() -> Option<Helpers> {
    let helpers = Helpers::installed();
    if helpers.pdftoppm.is_none() || helpers.pdfinfo.is_none() {
        eprintln!("skipped: pdftoppm and pdfinfo are not installed");
        return None;
    }
    Some(helpers)
}

#[test]
fn pdf_preview_renders_without_writing_files() {
    let Some(helpers) = poppler() else { return };
    let dir = folder();
    let path = write(&dir, "doc.pdf", pdf(3));
    let here = || {
        let mut names: Vec<_> =
            fs::read_dir(".").expect("the working folder").map(|e| e.expect("an entry").file_name()).collect();
        names.sort();
        names
    };
    let before = here();
    let Some(Preview::Pdf { image, page: 1, pages: Some(3) }) = show_with(&path, 1, None, &helpers, &Cancel::default()) else {
        panic!("no page")
    };
    assert_eq!((image.frames[0].width, image.frames[0].height), (600, 400));
    assert!(image.frames[0].rgba.as_chunks::<4>().0.iter().any(|p| p[0] < 50), "nothing drawn");
    assert!(image.caption.starts_with("doc.pdf · "), "{}", image.caption);
    assert!(image.caption.ends_with(" · page 1 of 3"), "{}", image.caption);

    let Some(Preview::Pdf { image: second, page: 2, pages: Some(3) }) =
        show_with(&path, 2, Some(3), &Helpers { pdfinfo: None, ..helpers }, &Cancel::default())
    else {
        panic!("no second page")
    };
    assert_ne!(second.frames[0].rgba, image.frames[0].rgba);
    // pdftoppm would write beside itself, in the working folder, or beside the PDF.
    assert_eq!(here(), before);
    assert_eq!(fs::read_dir(dir.path()).expect("the folder").count(), 1);
}

#[test]
fn pdf_pages_that_fail_say_so() {
    let dir = folder();
    let path = write(&dir, "doc.pdf", pdf(1));
    let failing = Helpers { pdftoppm: Some(stand_in(&dir, "pdftoppm", "exit 1")), ..Helpers::default() };
    let first = show_with(&path, 1, None, &failing, &Cancel::default()).expect("not cancelled");
    assert_eq!(card(&first).1, "no preview available");
    let Some(Preview::Pdf { image, page: 2, pages: Some(9) }) = show_with(&path, 2, Some(9), &failing, &Cancel::default()) else {
        panic!("not a page")
    };
    assert!(image.frames.is_empty());
    assert!(image.caption.ends_with(" · page 2 of 9 · can't render this page"), "{}", image.caption);
    // Without pdftoppm a PDF is a file like any other.
    let plain = show_with(&path, 1, None, &Helpers::default(), &Cancel::default()).expect("not cancelled");
    assert!(matches!(plain, Preview::Text(_)), "{plain:?}");
}

#[test]
fn pages_come_as_plain_pixels() {
    let dir = folder();
    let path = write(&dir, "doc.pdf", pdf(1));
    let page = write(&dir, "page.ppm", [&b"P6\n2 1\n255\n"[..], &RED[..3], &BLUE[..3]].concat());
    let arguments = dir.path().join("arguments");
    let script = format!("printf '%s\\n' \"$@\" > '{}'\ncat '{}'", arguments.display(), page.display());
    let helpers = Helpers { pdftoppm: Some(stand_in(&dir, "pdftoppm", &script)), ..Helpers::default() };
    let Some(Preview::Pdf { image, .. }) = show_with(&path, 1, None, &helpers, &Cancel::default()) else { panic!("no page") };
    let frame = &image.frames[0];
    assert_eq!((frame.width, frame.height, &frame.rgba[..]), (2, 1, &[RED, BLUE].concat()[..]));
    assert!(!image.has_alpha);
    let asked = fs::read_to_string(&arguments).expect("the stand-in ran");
    assert_eq!(asked, format!("-f\n1\n-l\n1\n-scale-to\n600\n-singlefile\n--\n{}\n", path.display()));
}

#[test]
fn pages_that_are_not_what_was_asked_for_are_refused() {
    let none = Cancel::default();
    let page = |header: &str, pixels: usize| [header.as_bytes(), &vec![9; pixels]].concat();
    let decoded = |data: &[u8]| images::decode_page(data, 600, &none).expect("not cancelled");
    assert_eq!(decoded(&page("P6\n600 400\n255\n", 600 * 400 * 3)).map(|f| (f.width, f.height)), Some((600, 400)));
    for (header, pixels) in [
        ("", 0),
        ("P6", 0),
        ("P6\n", 0),
        ("P6\n2 2\n255", 0),
        ("P5\n2 2\n255\n", 12),
        ("P62 2\n255\n", 12),
        ("P6\n2\n255\n", 12),
        ("P6\n-2 2\n255\n", 12),
        ("P6\n2 2\n65535\n", 24),
        ("P6\n0 2\n255\n", 0),
        ("P6\n2 0\n255\n", 0),
        ("P6\n2 2\n255\n", 11),
        ("P6\n2 2\n255\n", 13),
        ("P6\n700 1\n255\n", 2100),
        ("P6\n4294967295 4294967295\n255\n", 12),
        ("P6\n99999999999999999999 1\n255\n", 12),
    ] {
        assert!(decoded(&page(header, pixels)).is_none(), "{header:?} and {pixels} bytes");
    }
    let cancelled = Cancel::default();
    cancelled.cancel();
    assert!(images::decode_page(&page("P6\n2 2\n255\n", 12), 600, &cancelled).is_none());

    // More than a page can take isn't even read.
    let dir = folder();
    let path = write(&dir, "doc.pdf", pdf(1));
    let flood = stand_in(&dir, "flood", "printf 'P6\\n600 600\\n255\\n'\nexec cat /dev/zero");
    let endless = Helpers { pdftoppm: Some(flood), ..Helpers::default() };
    let shown = show_with(&path, 1, None, &endless, &none).expect("not cancelled");
    assert_eq!(card(&shown).1, "no preview available");
}

#[test]
fn cancelling_kills_the_helper() {
    let dir = folder();
    let path = write(&dir, "doc.pdf", pdf(1));
    let pid_file = dir.path().join("pid");
    let script = format!("echo $$ > '{}'\nexec sleep 60", pid_file.display());
    let slow = Helpers { pdftoppm: Some(stand_in(&dir, "pdftoppm", &script)), ..Helpers::default() };
    let cancel = Cancel::default();
    let pid = std::thread::scope(|scope| {
        let loading = scope.spawn(|| show_with(&path, 1, None, &slow, &cancel));
        let started = Instant::now();
        let pid = loop {
            assert!(started.elapsed() < Duration::from_secs(20), "the stand-in never ran");
            match fs::read_to_string(&pid_file).ok().and_then(|text| text.trim().parse::<i32>().ok()) {
                Some(pid) => break pid,
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        cancel.cancel();
        let cancelled = Instant::now();
        assert!(loading.join().expect("no panic").is_none());
        assert!(cancelled.elapsed() < Duration::from_secs(1), "{:?}", cancelled.elapsed());
        pid
    });
    assert!(!Path::new(&format!("/proc/{pid}")).exists(), "still running");
}

#[test]
fn a_page_shows_before_its_pages_are_counted() {
    let Some(helpers) = poppler() else { return };
    let dir = folder();
    let path = write(&dir, "doc.pdf", pdf(2));
    // Counts once the page has been shown, however long drawing it takes.
    let shown = dir.path().join("shown");
    let script = format!("until [ -e '{}' ]; do sleep 0.01; done\necho 'Pages:          7'", shown.display());
    let slow = Helpers { pdfinfo: Some(stand_in(&dir, "pdfinfo", &script)), ..helpers };
    let mut early = Vec::new();
    let request = Request { entry: &entry(&path), target: Target::new(600, 400), options: &PANE, cancel: &Cancel::default() };
    let last = request.load(1, None, &slow, &mut |preview| {
        early.push(preview);
        fs::write(&shown, "").expect("let the counting end");
    });
    assert!(matches!(&early[..], [Preview::Pdf { pages: None, .. }]), "{early:?}");
    assert!(matches!(last, Some(Preview::Pdf { pages: Some(7), .. })), "{last:?}");
}

#[test]
fn videos_show_a_still() {
    let dir = folder();
    let path = write(&dir, "clip.mp4", b"\0\0\0\x18ftypmp42");
    let arguments = dir.path().join("arguments");
    let script = format!("printf '%s\\n' \"$@\" > '{}'\ncat '{}'", arguments.display(), fixture("three.png").display());
    let helpers = Helpers { ffmpegthumbnailer: Some(stand_in(&dir, "ffmpegthumbnailer", &script)), ..Helpers::default() };
    let Some(Preview::Image(image)) = show_with(&path, 1, None, &helpers, &Cancel::default()) else { panic!("no still") };
    assert_eq!(corners(&image.frames[0]), [RED, LIME, BLUE]);
    assert_eq!(image.caption.matches(" · ").count(), 2, "{}", image.caption);
    let asked = fs::read_to_string(&arguments).expect("the stand-in ran");
    assert_eq!(asked, format!("-i\n{}\n-o\n-\n-c\npng\n-s\n600\n", path.display()));

    let broken = Helpers { ffmpegthumbnailer: Some(stand_in(&dir, "broken", "echo no")), ..Helpers::default() };
    let preview = show_with(&path, 1, None, &broken, &Cancel::default()).expect("not cancelled");
    assert_eq!(card(&preview).1, "no preview available");
}

#[test]
fn names_are_never_taken_for_options() {
    let dir = folder();
    let arguments = dir.path().join("arguments");
    let script = format!("printf '%s\\n' \"$@\" > '{}'\nexit 1", arguments.display());
    let helpers = Helpers {
        pdftoppm: Some(stand_in(&dir, "pdftoppm", &script)),
        ffmpegthumbnailer: Some(stand_in(&dir, "ffmpegthumbnailer", &script)),
        ..Helpers::default()
    };
    let last_words = |name: &str| {
        let file = FileEntry { name: name.into(), path: name.into(), is_regular: true, size: 1, ..FileEntry::default() };
        let request = Request { entry: &file, target: Target::new(600, 400), options: &PANE, cancel: &Cancel::default() };
        request.load(1, None, &helpers, &mut |_| {});
        fs::read_to_string(&arguments).expect("the stand-in ran").lines().map(str::to_owned).collect::<Vec<_>>()
    };
    assert!(last_words("-r.pdf").ends_with(&["--".into(), "./-r.pdf".into()]));
    assert_eq!(last_words("-o.mp4")[..2], ["-i", "./-o.mp4"]);
    assert_eq!(helper::file_argument(Path::new("-")), "./-");
    assert_eq!(helper::file_argument(Path::new("/a/-")), "/a/-");
}

#[test]
fn helpers_that_hang_or_flood_are_stopped() {
    let dir = folder();
    let path = write(&dir, "doc.pdf", pdf(1));
    let stuck = stand_in(&dir, "stuck", "exec sleep 60");
    let failing = stand_in(&dir, "failing", "exit 1");
    let note = |helpers: &Helpers| {
        let started = Instant::now();
        let shown = show_with(&path, 1, None, helpers, &Cancel::default()).expect("not cancelled");
        assert_eq!(card(&shown).1, "no preview available");
        started.elapsed()
    };
    let limited = Helpers { pdftoppm: Some(stuck.clone()), time_limit: Duration::from_millis(300), ..Helpers::default() };
    assert!(note(&limited) < Duration::from_secs(5));
    // Nobody needs the count of pages that can't be drawn.
    let uncounted = Helpers { pdftoppm: Some(failing), pdfinfo: Some(stuck), ..Helpers::default() };
    assert!(note(&uncounted) < Duration::from_secs(5));
    let flood = stand_in(&dir, "flood", &format!("exec head -c {} /dev/zero", helper::MOST_OUTPUT + 1));
    let args = [];
    let none = Cancel::default();
    assert_eq!(helper::run(&flood, &args, Duration::from_secs(20), helper::MOST_OUTPUT, &none, &none), Some(None));
}

#[test]
fn svg_previews_fill_the_pane() {
    let dir = folder();
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="12" viewBox="0 0 24 12"><rect width="24" height="12" fill="#00ff00"/></svg>"##;
    let image = picture(&write(&dir, "icon.svg", svg));
    let frame = &image.frames[0];
    assert!(frame.width >= 400, "{}", frame.width);
    assert_eq!(frame.width, frame.height * 2);
    assert!(image.caption.contains("24×12"), "{}", image.caption);
    assert_eq!(corners(frame), [LIME; 3]);
    let packed = picture(&fixture("icon.svgz"));
    assert_eq!((packed.frames[0].width, packed.frames[0].height), (600, 300));
    assert!(packed.caption.ends_with(" · 24×12"), "{}", packed.caption);
}

#[test]
fn svg_text_is_drawn_with_the_given_font() {
    // DejaVu Sans, cut down to these letters.
    let font = Arc::from(fs::read(fixture("dejavu-helo.ttf")).expect("the fixture"));
    let dir = folder();
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><text x="10" y="60" font-size="50">Hello</text></svg>"#;
    let path = write(&dir, "words.svg", svg);
    let ink = |font: Option<Arc<[u8]>>| {
        let options = PreviewOptions { font, ..PANE };
        let Some(Preview::Image(image)) = load(&entry(&path), 1, None, &options, &Cancel::default()) else { panic!("no image") };
        image.frames[0].rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 128).count()
    };
    assert_eq!(ink(None), 0);
    assert!(ink(Some(font)) > 1000);
}

#[test]
fn action_icons_keep_their_colors() {
    let dir = folder();
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 2 1'><path fill='#f00' d='M0 0h1v1H0z'/><path fill='#00f' d='M1 0h1v1H1z'/></svg>";
    let image = icon(&write(&dir, "colors.svg", svg), 32, [255; 3]).expect("an icon");
    assert_eq!(image.width, 32);
    assert_eq!(pixel(&image, 4, image.height / 2), RED);
    assert_eq!(pixel(&image, 28, image.height / 2), BLUE);
    assert!(icon(&dir.path().join("none.svg"), 16, [255; 3]).is_none());
}

#[test]
fn single_tone_icons_take_the_ink() {
    let dir = folder();
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 2 1'><path fill='#222' d='M0 0h1v1H0z'/></svg>";
    let image = icon(&write(&dir, "mono.svg", svg), 32, [9, 80, 200]).expect("an icon");
    assert_eq!(pixel(&image, 4, 8), [9, 80, 200, 255]);
    assert_eq!(pixel(&image, 28, 8), [0; 4]);
    // Pictures smaller than the icon grow to it.
    let grown = icon(&fixture("three.png"), 48, [255; 3]).expect("an icon");
    assert_eq!((grown.width, grown.height), (48, 32));
    assert_eq!(corners(&grown), [RED, LIME, BLUE]);
}

#[test]
fn every_format_decodes() {
    for name in ["three.png", "three.jpg", "three.webp", "three.bmp", "three.jxl", "three.ppm", "three.qoi"] {
        let image = picture(&fixture(name));
        let frame = &image.frames[0];
        assert_eq!((frame.width, frame.height, image.frames.len()), (12, 8, 1), "{name}");
        assert!(corners(frame).into_iter().zip([RED, LIME, BLUE]).all(|(a, b)| near(a, b)), "{name}: {:?}", corners(frame));
        assert!(!image.has_alpha, "{name}");
        assert!(image.caption.ends_with(" · 12×8"), "{}", image.caption);
    }
    let first = picture(&fixture("two.ico"));
    assert_eq!((first.frames[0].width, corners(&first.frames[0])), (16, [RED; 3]));
    let turned = picture(&fixture("turned.tiff"));
    assert_eq!((turned.frames[0].width, turned.frames[0].height), (8, 12));
    assert_eq!(corners(&turned.frames[0]), [BLUE, RED, LIME]);
    assert!(turned.caption.ends_with(" · 12×8"), "{}", turned.caption);
}

#[test]
fn rarer_formats_decode() {
    let dir = folder();
    let three = three::rgba();
    let check = |name: &str, data: Vec<u8>, size: &str| {
        let image = picture(&write(&dir, name, data));
        assert!(corners(&image.frames[0]).into_iter().zip([RED, LIME, BLUE]).all(|(a, b)| near(a, b)), "{name}");
        assert!(image.caption.ends_with(size), "{}", image.caption);
    };
    let icon = fs::read(fixture("three.png")).expect("the fixture");
    let length = |inside: usize| u32::try_from(inside + 8).expect("small").to_be_bytes();
    let icns = [b"icns", &length(icon.len() + 8)[..], b"ic07", &length(icon.len()), &icon].concat();
    check("three.icns", icns, " · 12×8");

    let mut tga = vec![0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 12, 0, 8, 0, 24, 0x20];
    tga.extend(three.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, _]| [b, g, r]));
    check("three.tga", tga, " · 12×8");

    let mut hdr = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 8 +X 12\n".to_vec();
    hdr.extend(three.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, _]| [r / 2, g / 2, b / 2, 129]));
    check("three.hdr", hdr, " · 12×8");
}

/// Red, lime and blue as in three.png, as RGBA.
mod three {
    pub fn rgba() -> Vec<u8> {
        let color = |x: u32, y: u32| {
            if x >= 6 {
                super::LIME
            } else if y >= 4 {
                super::BLUE
            } else {
                super::RED
            }
        };
        (0..8).flat_map(|y| (0..12).flat_map(move |x| color(x, y))).collect()
    }
}

/// The mean and the largest difference between two pictures' samples.
fn difference(a: &Frame, b: &Frame) -> (f64, u8) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let each = || a.rgba.iter().zip(b.rgba.iter()).map(|(a, b)| a.abs_diff(*b));
    (each().map(f64::from).sum::<f64>() / a.rgba.len() as f64, each().max().unwrap_or(0))
}

#[test]
fn scaled_jpegs_match_whole_ones() {
    let photo = ::image::RgbImage::from_fn(1024, 768, |x, y| {
        let wave = |f: f32| ((x as f32 / f).sin() * (y as f32 / f).cos() * 100.0 + 128.0) as u8;
        ::image::Rgb([wave(60.0), wave(90.0), wave(130.0)])
    });
    let mut large = Vec::new();
    ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut large, 95).encode_image(&photo).expect("encode");
    let read = |name: &str| fs::read(fixture(name)).expect("the fixture");
    let none = Cancel::default();
    for (name, data, sides) in [
        ("large", large, &[100, 200, 300, 500, 700, 800, 1000, 2000][..]),
        ("plain.jpg", read("plain.jpg"), &[12, 40, 96]),
        ("progressive.jpg", read("progressive.jpg"), &[12, 40, 96]),
        ("adobe-rgb.jpg", read("adobe-rgb.jpg"), &[40, 96]),
    ] {
        let data: Arc<[u8]> = data.into();
        for &side in sides {
            let scaled = jpeg::decode(&data, side, &none).unwrap_or_else(|| panic!("{name} at {side}"));
            let whole = raster_whole(&data, side);
            let (mean, most) = difference(&scaled.frames[0], &whole);
            assert!(mean < 2.0 && most < 40, "{name} at {side}: {mean:.2}, {most}");
        }
    }
    // Left to Rune.
    assert!(jpeg::decode(&read("cmyk.jpg"), 40, &none).is_none());
    let cmyk = picture(&fixture("cmyk.jpg"));
    assert!(near(corners(&cmyk.frames[0])[0], [0xf0, 0xf4, 0xec, 255]), "{:?}", corners(&cmyk.frames[0]));
}

#[test]
fn colors_convert_in_strips_as_in_one_picture() {
    use rune_codecs::png::{Cicp, EncodeOptions, encode_rgba8_with_options};
    let mut photo = JpegDecoder::new(ZCursor::new(fs::read(fixture("adobe-rgb.jpg")).expect("the fixture")));
    photo.decode_headers().expect("a JPEG");
    let adobe = photo.icc_profile().expect("a profile");
    let p3 = Cicp { color_primaries: 12, transfer_characteristics: 13, matrix_coefficients: 0, video_full_range: true };
    let none = Cancel::default();
    // One strip and part of another, many, and a few rows each.
    for (width, height) in [(301u32, 300u32), (640, 1000), (4_000, 60)] {
        let rgba: Vec<u8> = (0..width * height).flat_map(|i| [i, i / 7, i / width, i / 3 + 40].map(|c| c as u8)).collect();
        for (iccp, cicp) in [(Some(("adobe", &adobe[..])), None), (None, Some(p3))] {
            let png = encode_rgba8_with_options(width, height, &rgba, &EncodeOptions { iccp, cicp, ..EncodeOptions::default() });
            let whole = raster_whole(&png.expect("encode"), width.max(height)).rgba;
            let picture = images::frame(width, height, rgba.clone());
            let strips = raster::recolored(picture, iccp.map(|(_, profile)| profile), cicp, &none).expect("not cancelled");
            assert!(strips.rgba[..] == whole[..], "{width}×{height}, {cicp:?}");
            assert!(strips.rgba[..] != rgba[..], "nothing was converted");
        }
        let picture = images::frame(width, height, rgba.clone());
        let same = raster::recolored(picture, Some(b"no profile"), None, &none).expect("not cancelled");
        assert!(same.rgba[..] == rgba[..]);
    }
}

#[test]
fn colors_convert_in_every_strip_or_in_none() {
    let none = Cancel::default();
    // Three strips of two rows and one of a single row.
    let picture = || images::frame(5, 7, vec![9; 5 * 7 * 4]);
    let convert = |failing: usize, cancel: &Cancel, stop_at: usize| {
        let mut strips = 0;
        raster::in_strips(picture(), 5 * 4 * 2, cancel, |width, height, pixels| {
            assert_eq!((width as usize * height as usize * 4, height), (pixels.len(), if strips < 3 { 2 } else { 1 }));
            strips += 1;
            if strips == stop_at {
                cancel.cancel();
            }
            (strips != failing).then(|| vec![1; pixels.len()])
        })
    };
    assert_eq!(convert(0, &none, 0).expect("not cancelled").rgba[..], [1; 5 * 7 * 4]);
    for failing in 1..=4 {
        assert_eq!(convert(failing, &none, 0).expect("not cancelled").rgba[..], [9; 5 * 7 * 4], "strip {failing}");
    }
    let short = raster::in_strips(picture(), 40, &none, |_, _, _| Some(vec![1; 3])).expect("not cancelled");
    assert_eq!(short.rgba[..], [9; 5 * 7 * 4]);
    // Never half of a picture, nor one with the wrong colors.
    assert!(convert(0, &Cancel::default(), 2).is_none());
}

/// A WebP with these chunks after its header, put in the extended form when there are `flags`.
fn webp_of(flags: Option<u8>, (width, height): (u32, u32), chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    let mut add = |name: &[u8; 4], data: &[u8]| {
        body.extend([&name[..], &(data.len() as u32).to_le_bytes(), data, &[0][..data.len() % 2]].concat());
    };
    if let Some(flags) = flags {
        let size = [width - 1, height - 1].map(|side| side.to_le_bytes());
        add(b"VP8X", &[&[flags, 0, 0, 0][..], &size[0][..3], &size[1][..3]].concat());
    }
    chunks.iter().for_each(|(name, data)| add(name, data));
    [&b"RIFF"[..], &(body.len() as u32).to_le_bytes(), &body].concat()
}

/// The one chunk of a WebP in the simple form.
fn webp_picture(file: &[u8]) -> (&[u8; 4], &[u8]) {
    let length = u32::from_le_bytes(file[16..20].try_into().expect("four bytes")) as usize;
    (file[12..16].try_into().expect("four bytes"), &file[20..20 + length])
}

#[test]
fn still_webps_match_libwebps_own_program() {
    let none = Cancel::default();
    // The PNGs are what `dwebp` makes of them.
    for (name, reference, alpha) in [
        ("photo.webp", "photo-webp.png", false),
        ("clear.webp", "clear-webp.png", true),
        ("clear-lossless.webp", "clear-lossless.webp", true),
        ("three.webp", "three.png", false),
    ] {
        let data = fs::read(fixture(name)).expect("the fixture");
        let wanted = raster_whole(&fs::read(fixture(reference)).expect("the fixture"), 600);
        for side in [600, 97, 96, 40, 7] {
            let ours = webp::decode(&data, side, &none).unwrap_or_else(|| panic!("{name} at {side}"));
            let small = images::shrink(wanted.width, wanted.height, &wanted.rgba, side).expect("Rune shrinks it");
            let (mean, most) = difference(&ours.frames[0], &small);
            assert!(mean < 0.6 && most <= 3, "{name} at {side}: {mean:.3}, {most}");
            assert!(side < 97 || most == 0, "{name} at {side}: {mean:.3}, {most}");
            assert_eq!(ours.original, images::stated_size(&data));
        }
        assert_eq!(picture(&fixture(name)).has_alpha, alpha, "{name}");
        // Rune's own decoder repeats a color for four pixels where libwebp blends it with the next ones.
        let (mean, most) = difference(&webp::decode(&data, 600, &none).expect("decodes").frames[0], &raster_whole(&data, 600));
        assert!(mean < 2.0 && most < 40, "{name}: {mean:.3}, {most}");
    }
}

#[test]
fn webps_keep_their_colors_and_stand_upright() {
    use ::image::metadata::Orientation;
    use rune_codecs::png::{EncodeOptions, encode_rgba8_with_options};
    let none = Cancel::default();
    let photo = fs::read(fixture("photo.webp")).expect("the fixture");
    let (kind, data) = webp_picture(&photo);
    let mut jpeg = JpegDecoder::new(ZCursor::new(fs::read(fixture("adobe-rgb.jpg")).expect("the fixture")));
    jpeg.decode_headers().expect("a JPEG");
    let adobe = jpeg.icc_profile().expect("a profile");
    let turned = |prefix: &[u8], orientation: u8| {
        [prefix, b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0", &[orientation, 0, 0, 0, 0, 0, 0, 0]].concat()
    };
    let size = (97, 71);
    let decode = |file: &[u8]| {
        let loaded = webp::decode(file, 600, &none).expect("decodes");
        assert_eq!(loaded.original, Some(size));
        loaded.frames.into_iter().next().expect("a picture")
    };
    let plain = decode(&photo);
    let options = EncodeOptions { iccp: Some(("adobe", &adobe)), ..EncodeOptions::default() };
    let wanted = raster_whole(&encode_rgba8_with_options(97, 71, &plain.rgba, &options).expect("encode"), 600);
    let colored = decode(&webp_of(Some(1 << 5), size, &[(b"ICCP", &adobe), (kind, data)]));
    assert_eq!(difference(&colored, &wanted), (0.0, 0));
    assert_ne!(colored.rgba, plain.rgba);
    // An unknown chunk before the picture, and nonsense for a profile.
    let nonsense = decode(&webp_of(Some(1 << 5), size, &[(b"ICCP", b"nonsense"), (b"what", b"odd"), (kind, data)]));
    assert_eq!(difference(&nonsense, &plain), (0.0, 0));

    for orientation in 1..=8 {
        let wanted = images::upright(plain.clone(), Orientation::from_exif(orientation).expect("one of eight"));
        for (flags, prefix) in [(1 << 3, &b""[..]), (1 << 3, b"Exif\0\0"), (0, b"")] {
            let file = webp_of(Some(flags), size, &[(kind, data), (b"EXIF", &turned(prefix, orientation))]);
            assert_eq!(difference(&decode(&file), &wanted), (0.0, 0), "{orientation}");
            let (mean, most) = difference(&wanted, &raster_whole(&file, 600));
            assert!(mean < 2.0 && most < 40, "Rune turns it another way: {orientation}, {mean:.3}, {most}");
        }
    }
}

#[test]
fn damaged_webps_are_refused() {
    let none = Cancel::default();
    for name in ["photo.webp", "clear.webp", "clear-lossless.webp"] {
        let whole = fs::read(fixture(name)).expect("the fixture");
        let refused = |file: &[u8]| webp::decode(file, 600, &none).is_none();
        // All places in the small files, and some of the large one's.
        let step = whole.len().div_ceil(2000);
        for length in (0..whole.len()).step_by(step) {
            assert!(refused(&whole[..length]), "{name} cut to {length} bytes");
        }
        // Cut short, but with lengths in its headers that agree with what is left.
        let picture = webp_picture(&whole).1;
        if &whole[12..16] != b"VP8X" {
            for length in (0..picture.len()).step_by(7) {
                let file = webp_of(None, (0, 0), &[(webp_picture(&whole).0, &picture[..length])]);
                // The very last bytes may not be needed.
                let Some(loaded) = webp::decode(&file, 600, &none) else { continue };
                let complete = webp::decode(&whole, 600, &none).expect("decodes");
                assert_eq!(loaded.frames[0].rgba, complete.frames[0].rgba, "{name} with {length} bytes of picture");
                assert!(picture.len() - length < 4, "{name} with {length} bytes of picture");
            }
        }
        // Whatever is damaged, it ends, and what comes out has the size that was checked.
        for at in (0..200).chain((200..whole.len()).step_by(step)) {
            for change in [0xFF, 0x01, 0x80] {
                let mut file = whole.clone();
                file[at] ^= change;
                let size = images::stated_size(&file);
                if let Some(loaded) = webp::decode(&file, 600, &none) {
                    assert_eq!(loaded.original, size, "{name} with byte {at} changed");
                    assert_eq!(loaded.frames[0].rgba.len(), (loaded.frames[0].width * loaded.frames[0].height * 4) as usize);
                }
            }
        }
    }
}

#[test]
fn webps_that_claim_too_much_are_refused_before_decoding() {
    let none = Cancel::default();
    let photo = fs::read(fixture("photo.webp")).expect("the fixture");
    let (kind, data) = webp_picture(&photo);
    let started = Instant::now();
    // 16,383 is the most the format has room for: 268 megapixels.
    let mut large = data.to_vec();
    large[6..10].copy_from_slice(&[0xFF, 0x3F, 0xFF, 0x3F]);
    let mut extended = webp_of(Some(0), (16_777_216, 200), &[(kind, data)]);
    let files = [
        webp_of(None, (0, 0), &[(kind, &large)]),
        webp_of(Some(0), (16_383, 16_383), &[(kind, &large)]),
        // The two headers disagree.
        webp_of(Some(0), (98, 71), &[(kind, data)]),
        webp_of(Some(0), (70_000, 2), &[(kind, data)]),
        std::mem::take(&mut extended),
        webp_of(Some(0), (97, 71), &[]),
    ];
    for (i, file) in files.iter().enumerate() {
        assert!(webp::decode(file, 600, &none).is_none(), "{i}");
        let shown = show(&write(&folder(), "large.webp", file));
        assert_eq!(card(&shown).1, "Unable to read image data", "{i}");
    }
    // Within the pixels allowed, but not within the memory: 118 megapixels with an alpha channel.
    let lossless = fs::read(fixture("clear-lossless.webp")).expect("the fixture");
    let (kind, data) = webp_picture(&lossless);
    let mut tall = data.to_vec();
    let bits = u32::from_le_bytes(tall[1..5].try_into().expect("four bytes")) & !0x0FFF_FFFF;
    tall[1..5].copy_from_slice(&(bits | 11_999 | 9_999 << 14).to_le_bytes());
    let tall = webp_of(None, (0, 0), &[(kind, &tall)]);
    assert_eq!(images::stated_size(&tall), Some((12_000, 10_000)));
    assert!(webp::decode(&tall, 600, &none).is_none());
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}

/// Writes a lossless picture bit by bit, lowest first.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    used: u32,
}

impl Bits {
    fn put(&mut self, value: u32, count: u32) {
        for i in 0..count {
            if self.used.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().expect("pushed") |= ((value >> i & 1) as u8) << (self.used % 8);
            self.used += 1;
        }
    }

    /// A code whose only word is 0, which takes no bits to say.
    fn code_for_zero(&mut self) {
        self.put(0b0001, 4);
    }

    /// A code with the first 256 words, 8 bits each.
    fn code_for_bytes(&mut self) {
        // The lengths are given by a code of their own, whose only word is 8.
        self.put(0, 1);
        self.put(12 - 4, 4);
        (0..11).for_each(|_| self.put(0, 3));
        self.put(1, 3);
        // Up to the 256th length: 2 more than 254.
        self.put(1, 1);
        self.put(3, 3);
        self.put(254, 8);
    }

    /// A word of [`Self::code_for_bytes`]: codes start with their highest bit.
    fn byte(&mut self, value: u32) {
        self.put(u32::from((value as u8).reverse_bits()), 8);
    }
}

/// The stream of a lossless picture without its header. Of these, each 4×4 pixels have codes of their own or share them, in
/// as few bytes as can be, except for the first `large` of the four colors.
fn with_codes((width, height): (u32, u32), groups: u32, large: usize) -> Vec<u8> {
    let mut bits = Bits::default();
    // No transforms, no color cache, but a picture that says which codes are used where.
    bits.put(0, 1);
    bits.put(0, 1);
    bits.put(1, 1);
    bits.put(0, 3);
    bits.put(0, 1);
    bits.code_for_bytes();
    bits.code_for_bytes();
    (0..3).for_each(|_| bits.code_for_zero());
    for group in (0..width.div_ceil(4) * height.div_ceil(4)).map(|block| block % groups) {
        bits.byte(group & 0xFF);
        bits.byte(group >> 8);
    }
    for _ in 0..groups {
        for color in 0..4 {
            if color < large { bits.code_for_bytes() } else { bits.code_for_zero() }
        }
        bits.code_for_zero();
    }
    // The pixels take no bits, or are missing.
    bits.bytes.extend([0; 16]);
    bits.bytes
}

/// For 1024×1024 pixels, all of them different.
fn many_codes(large: bool) -> Vec<u8> {
    with_codes((1024, 1024), 65_536, if large { 4 } else { 0 })
}

fn lossless_webp((width, height): (u32, u32), alpha: bool, stream: &[u8]) -> Vec<u8> {
    let size = (width - 1) | (height - 1) << 14 | u32::from(alpha) << 28;
    webp_of(None, (0, 0), &[(b"VP8L", &[&[0x2F][..], &size.to_le_bytes(), stream].concat())])
}

/// Small files that ask for much memory: 65,536 sets of codes for a lossless picture, or for the alpha channel of a lossy one.
fn greedy_webps() -> Vec<(&'static str, Vec<u8>)> {
    let size = (1024, 1024);
    let flat = fs::read(fixture("flat.webp")).expect("the fixture");
    let (kind, data) = webp_picture(&flat);
    let mut found = Vec::new();
    for (large, names) in [(false, ["codes.webp", "alpha-codes.webp"]), (true, ["large-codes.webp", "alpha-large-codes.webp"])] {
        let stream = many_codes(large);
        found.push((names[0], lossless_webp(size, false, &stream)));
        found.push((names[1], webp_of(Some(1 << 4), size, &[(b"ALPH", &[&[1][..], &stream].concat()), (kind, data)])));
    }
    found
}

/// An alpha channel with many codes, and much after them that nobody reads.
fn long_alpha_webp() -> Vec<u8> {
    let flat = fs::read(fixture("flat.webp")).expect("the fixture");
    let (kind, data) = webp_picture(&flat);
    let mut alpha = [&[1][..], &many_codes(true)].concat();
    alpha.resize(alpha.len() + (100 << 20), 0);
    webp_of(Some(1 << 4), (1024, 1024), &[(b"ALPH", &alpha), (kind, data)])
}

/// One frame at the top left, whole, for 100 ms.
fn webp_frame((width, height): (u32, u32), chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let size = [width - 1, height - 1].map(u32::to_le_bytes);
    [&[0; 6][..], &size[0][..3], &size[1][..3], &[100, 0, 0, 0], &webp_of(None, (0, 0), chunks)[12..]].concat()
}

/// 1024×1024 frames, each of these chunks.
fn moving_webp(frames: usize, chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let frame = webp_frame((1024, 1024), chunks);
    let all: Vec<(&[u8; 4], &[u8])> =
        std::iter::once((b"ANIM", &[0; 6][..])).chain(std::iter::repeat_n((b"ANMF", &frame[..]), frames)).collect();
    webp_of(Some(1 << 1), (1024, 1024), &all)
}

/// Of 24 million pixels, for a large pane. Frames that are kept, and then a lossy one with many codes in its alpha channel,
/// too large for the room of those before it, which Rune gives back only afterwards.
fn growing_webp() -> Vec<u8> {
    let (size, smaller, tiny) = ((4000, 6000), (3998, 6000), (2, 2));
    let flat = fs::read(fixture("flat-large.webp")).expect("the fixture");
    let (kind, data) = webp_picture(&flat);
    let plain = |size| lossless_webp(size, false, &with_codes(size, 1, 0));
    let (first, next) = (plain(smaller), plain(tiny));
    // A byte for each pixel.
    let alpha = [&[1][..], &with_codes(size, 24_000, 1), &vec![0; 24_000_000]].concat();
    let mut frames = vec![webp_frame(smaller, &[webp_picture(&first)])];
    frames.extend(std::iter::repeat_n(webp_frame(tiny, &[webp_picture(&next)]), 21));
    frames.push(webp_frame(size, &[(b"ALPH", &alpha), (kind, data)]));
    let mut all: Vec<(&[u8; 4], &[u8])> = vec![(b"ANIM", &[0; 6])];
    all.extend(frames.iter().map(|frame| (b"ANMF", &frame[..])));
    webp_of(Some(1 << 1), size, &all)
}

fn greedy_animations() -> Vec<(&'static str, Vec<u8>)> {
    let flat = fs::read(fixture("flat.webp")).expect("the fixture");
    let (kind, data) = webp_picture(&flat);
    let codes = many_codes(true);
    let alpha = [&[1][..], &codes].concat();
    let lossless = lossless_webp((1024, 1024), false, &codes);
    let (both, one) = ([(b"ALPH", &alpha[..]), (kind, data)], [webp_picture(&lossless)]);
    vec![
        ("one-frame.webp", moving_webp(1, &one)),
        ("one-clear-frame.webp", moving_webp(1, &both)),
        ("frames.webp", moving_webp(3, &one)),
        ("clear-frames.webp", moving_webp(3, &both)),
    ]
}

#[test]
fn an_animation_of_one_frame_is_a_still() {
    let flat = fs::read(fixture("flat.webp")).expect("the fixture");
    let still = picture(&fixture("flat.webp"));
    let moving = picture(&write(&folder(), "one.webp", moving_webp(1, &[webp_picture(&flat)])));
    assert!(moving.frames.len() == 1 && moving.caption.ends_with(" · 1024×1024"), "{}", moving.caption);
    let (mean, most) = difference(&moving.frames[0], &still.frames[0]);
    assert!(mean < 2.0 && most < 24, "{mean:.2}, {most}");
}

/// As much of both kinds as Rune reads.
fn webp_with_much_metadata() -> Vec<u8> {
    let photo = fs::read(fixture("photo.webp")).expect("the fixture");
    let (kind, data) = webp_picture(&photo);
    let most = vec![0; 16 << 20];
    webp_of(Some(1 << 5 | 1 << 3), (97, 71), &[(b"ICCP", &most), (kind, data), (b"EXIF", &most)])
}

#[test]
fn nothing_after_the_end_of_a_webp_counts() {
    let none = Cancel::default();
    let read = |name: &str| fs::read(fixture(name)).expect("the fixture");
    let chunk =
        |name: &[u8; 4], data: &[u8]| [&name[..], &(data.len() as u32).to_le_bytes(), data, &[0][..data.len() % 2]].concat();
    let (photo, flat) = (read("photo.webp"), read("flat.webp"));
    let (small, large) = (webp_picture(&photo), webp_picture(&flat));
    let clear = chunk(b"ALPH", &vec![0; 1 + 97 * 71]);
    for (file, after) in [
        (read("clear-lossless.webp"), chunk(small.0, small.1)),
        (read("clear-lossless.webp"), chunk(large.0, large.1)),
        (photo.clone(), clear),
    ] {
        let longer = [&file[..], &after].concat();
        let [as_is, with_more] = [&file, &longer].map(|file| webp::decode(file, 600, &none).expect("decodes").frames.remove(0));
        assert!(as_is.rgba == with_more.rgba);
        let size = images::stated_size(&file).expect("a size");
        assert_eq!(webp::decoding_bytes(&file, size, 600), webp::decoding_bytes(&longer, size, 600));
    }
}

const LARGE_PANE: &str = "growing.webp";

const MEASURED: &str = "SCOUT_TEST_WEBP";

/// In a process of its own, which [`measure_webp`] runs in.
fn webp_stays_within_what_it_states(path: &Path) {
    let child = std::process::Command::new(std::env::current_exe().expect("this test"))
        .args(["--exact", "--nocapture", "tests::webps_take_no_more_memory_than_they_state"])
        .env(MEASURED, path)
        .output()
        .expect("run this test on one file");
    let said = String::from_utf8_lossy(&child.stdout);
    print!("{}", said.lines().filter(|line| line.contains(" MB of ")).map(|line| format!("{line}\n")).collect::<String>());
    assert!(child.status.success(), "{said}{}", String::from_utf8_lossy(&child.stderr));
}

fn measure_webp(file: &Path) {
    let data: Arc<[u8]> = fs::read(file).expect("the parent's file").into();
    let (format, size) = (images::Format::Webp, images::stated_size(&data));
    let side = if file.ends_with(LARGE_PANE) { 2560 } else { 600 };
    let (before, started) = (memory("VmRSS:"), Instant::now());
    let fit = images::Fit::Square(side);
    let shown = images::decode_here(&data, format, fit, None, size, &Cancel::default(), &mut |_| {});
    let (taken, frames) = (memory("VmHWM:") - before, shown.map_or(0, |shown| shown.frames.len()));
    let stated = images::decoding_bytes(&data, format, size, side).expect("within the limits");
    let (file, size, time) = (file.display(), data.len() >> 10, started.elapsed());
    println!("{file}, {size} kB, {frames} frames: {} MB of {} in {time:?}", taken >> 20, stated >> 20);
    assert!(taken <= stated && stated <= images::MOST_DECODED, "{taken} of {stated}");
    assert!(time < Duration::from_secs(10), "{time:?}");
}

#[test]
fn webps_take_no_more_memory_than_they_state() {
    if let Some(file) = std::env::var_os(MEASURED) {
        return measure_webp(Path::new(&file));
    }
    let dir = folder();
    let plain = ["photo.webp", "clear.webp", "clear-lossless.webp", "flat.webp"].map(fixture);
    let large = [("long-alpha.webp", long_alpha_webp()), ("metadata.webp", webp_with_much_metadata())];
    let hostile = greedy_webps().into_iter().chain(greedy_animations()).chain(large);
    hostile.map(|(name, data)| write(&dir, name, data)).chain(plain).for_each(|path| webp_stays_within_what_it_states(&path));
}

/// Needs a release build: a debug build takes longer than an animation may before it is at the last frame.
#[test]
#[ignore = "slow without optimization"]
fn a_large_animation_takes_no_more_memory_than_it_states() {
    webp_stays_within_what_it_states(&write(&folder(), LARGE_PANE, growing_webp()));
}

/// What this process has in memory (`VmRSS:`), or the most it ever had (`VmHWM:`).
fn memory(which: &str) -> u64 {
    let status = fs::read_to_string("/proc/self/status").expect("Linux");
    let kilobytes = status.lines().find_map(|line| line.strip_prefix(which)?.trim().strip_suffix(" kB")?.parse::<u64>().ok());
    kilobytes.expect("a number") * 1024
}

#[test]
fn alpha_channels_decode_with_every_filter() {
    let none = Cancel::default();
    let clear = fs::read(fixture("clear.webp")).expect("the fixture");
    let chunk = |name: &[u8; 4]| {
        let at = clear.windows(4).position(|w| w == name).expect("the chunk");
        let length = u32::from_le_bytes(clear[at + 4..at + 8].try_into().expect("four bytes")) as usize;
        clear[at + 8..at + 8 + length].to_vec()
    };
    let (packed, picture) = (chunk(b"ALPH"), chunk(b"VP8 "));
    let raw: Vec<u8> = (0..97 * 71u32).map(|i| (i * 7 + i / 97 * 31) as u8).collect();
    let mut planes = Vec::new();
    for filter in 0..4u8 {
        for alpha in [[&[1 | filter << 2], &packed[1..]].concat(), [&[filter << 2], &raw[..]].concat()] {
            let file = webp_of(Some(1 << 4), (97, 71), &[(b"ALPH", &alpha), (b"VP8 ", &picture)]);
            let ours = webp::decode(&file, 600, &none).expect("decodes").frames.remove(0);
            let runes = raster_whole(&file, 600);
            let plane = |frame: &Frame| frame.rgba.as_chunks::<4>().0.iter().map(|p| p[3]).collect::<Vec<_>>();
            assert!(plane(&ours) == plane(&runes), "filter {filter}, method {}", alpha[0] & 3);
            planes.push(plane(&ours));
        }
    }
    planes.sort();
    planes.dedup();
    assert_eq!(planes.len(), 8, "each filter gives something else");
    for alpha in [&[][..], &[1], &[0, 1, 2], &[2, 0], &[0xC0], &[1 | 3 << 4]] {
        let file = webp_of(Some(1 << 4), (97, 71), &[(b"ALPH", alpha), (b"VP8 ", &picture)]);
        assert!(webp::decode(&file, 600, &none).is_none(), "{alpha:?}");
    }
}

#[test]
fn a_lossless_webp_has_the_alpha_its_pixels_say() {
    // The header's bit is only a hint.
    let mut file = fs::read(fixture("clear-lossless.webp")).expect("the fixture");
    let at = file.windows(4).position(|w| w == b"VP8L").expect("a lossless picture") + 8 + 4;
    assert_eq!(file[at] & 1 << 4, 1 << 4);
    let honest = picture(&fixture("clear-lossless.webp"));
    file[at] &= !(1 << 4);
    if &file[12..16] == b"VP8X" {
        file[20] &= !(1 << 4);
    }
    let image = picture(&write(&folder(), "hint.webp", &file));
    assert!(image.has_alpha && image.frames[0].rgba == honest.frames[0].rgba);
}

#[test]
fn a_webp_can_be_stopped_partway() {
    let data = fs::read(fixture("photo.webp")).expect("the fixture");
    let picture = &data[12..];
    let whole = webp::decode(&data, 600, &Cancel::default()).expect("decodes").frames.remove(0);
    // Parts that end within a header, and ones that hold many rows.
    for part in [1, 7, 100, data.len() / 3] {
        let mut decoder = libwebp::Decoder::new(picture, 97, 71).expect("a lossy picture");
        assert!(decoder.row(0).is_none());
        let (mut rows, mut stops): (Vec<Vec<u8>>, Vec<usize>) = (Vec::new(), Vec::new());
        while decoder.advance(part).expect("undamaged") == libwebp::Progress::Suspended {
            assert!(!decoder.is_fed());
            // What was finished stays as it is.
            assert!(rows.iter().enumerate().all(|(y, row)| decoder.row(y) == Some(&row[..])));
            rows = (0..decoder.finished_rows()).map(|y| decoder.row(y).expect("finished").to_vec()).collect();
            assert!(decoder.row(decoder.finished_rows()).is_none());
            stops.push(rows.len());
        }
        assert_eq!(decoder.finished_rows(), 71);
        assert!(part > 100 || stops.iter().any(|&rows| rows > 0 && rows < 71), "by {part}: {stops:?}");
        let rgb: Vec<u8> = (0..71).flat_map(|y| decoder.row(y).expect("finished").to_vec()).collect();
        let mut rgba = vec![0; 97 * 71 * 4];
        images::fill_opaque(&mut rgba, &rgb);
        assert!(rgba[..] == whole.rgba[..], "by {part}");
    }
    // Dropped halfway, as after a cancel.
    let mut half = libwebp::Decoder::new(picture, 97, 71).expect("a lossy picture");
    half.advance(data.len() / 2).expect("undamaged");
    drop(half);
    assert!(libwebp::Decoder::new(picture, 98, 71).is_none(), "another size than the picture's");
    let cancel = Cancel::default();
    cancel.cancel();
    assert!(webp::decode(&data, 600, &cancel).is_none());
}

#[test]
fn libwebp_only_gets_lossy_pictures() {
    for name in ["clear-lossless.webp", "three.webp", "clear.webp", "photo.webp"] {
        let data = fs::read(fixture(name)).expect("the fixture");
        let (width, height) = images::stated_size(&data).expect("a size");
        // Whole files, and each of their chunks.
        assert!(libwebp::Decoder::new(&data, width, height).is_none(), "{name}");
        for at in (12..data.len() - 8).filter(|&at| matches!(&data[at..at + 4], b"VP8L" | b"VP8X" | b"ALPH")) {
            assert!(libwebp::Decoder::new(&data[at..], width, height).is_none(), "{name} at {at}");
        }
    }
    // A lossless picture under the other name is a damaged lossy one.
    let stream = many_codes(false);
    let disguised = webp_of(None, (0, 0), &[(b"VP8 ", &[&[0x2F, 0xFF, 0xC3, 0xFF, 0][..], &stream].concat())]);
    assert!(libwebp::Decoder::new(&disguised[12..], 1024, 1024).is_none());
    assert!(webp::decode(&disguised, 600, &Cancel::default()).is_none());
}

#[test]
fn jpeg_xl_drawn_in_bands_matches_the_whole() {
    let none = Cancel::default();
    for name in ["three.jxl", "turned.jxl", "adobe-rgb.jxl", "boxed.jxl", "premultiplied.jxl"] {
        let data: Arc<[u8]> = fs::read(fixture(name)).expect("the fixture").into();
        for side in [30, 200] {
            let banded = raster::jxl_in_bands(&data, side, 32, &none).expect("decodes in bands");
            let whole = raster_whole(&data, side);
            let (mean, most) = difference(&banded.frames[0], &whole);
            assert!(mean < 2.5 && most < 40, "{name} at {side}: {mean:.2}, {most}");
        }
    }
    assert!(picture(&fixture("turned.jxl")).caption.ends_with(" · 96×72"));
}

fn raster_whole(data: &[u8], side: u32) -> Frame {
    let (width, height, rgba) = rune::raster_rgba_contain(data, side, side, images::limits()).expect("Rune decodes it");
    images::frame(width, height, rgba)
}

#[test]
fn captions_give_sizes_up_to_the_limit() {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend([15_000u32.to_be_bytes(), 13_000u32.to_be_bytes()].concat());
    png.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(images::stated_size(&png), Some((15_000, 13_000)));
}

#[test]
fn a_webp_header_tells_whether_it_moves() {
    let read = |name: &str| fs::read(fixture(name)).expect("the fixture");
    let moving = read("three-times.webp");
    assert!(animation::is_animated_webp(&moving));
    assert!(!animation::is_animated_webp(&moving[..20]));
    assert!(!animation::is_animated_webp(&read("three.webp")));
    // As cameras and editors write stills, with room for a profile: the same header without the flag.
    let mut still = moving;
    still[20] &= !2;
    assert!(!animation::is_animated_webp(&still));
    assert!(!animation::is_animated_webp(&read("three.png")));
}

#[test]
fn long_animations_shrink_then_skip_frames() {
    let info = |frame_count| Info { width: 600, height: 400, frame_count, repeat: None, most_kept: MOST_KEPT };
    assert_eq!(Plan::new(&info(200), 600), Plan { side: 600, every: 1 });
    let shrunk = Plan::new(&info(400), 600);
    assert!(shrunk.side < 600 && shrunk.side >= 300 && shrunk.every == 1, "{shrunk:?}");
    let skipping = Plan::new(&info(4000), 600);
    assert_eq!((skipping.side, skipping.every), (300, 5));

    let none = Cancel::default();
    // 12 frames of a million: every 6th is kept, for as long as the six took.
    let small = Info { width: 40, height: 30, frame_count: 1_000_000, repeat: None, most_kept: MOST_KEPT };
    let canvas = vec![9; 40 * 30 * 4];
    let mut left = 12;
    let next = |show: &mut dyn FnMut(&[u8], u32)| {
        left -= 1;
        show(&canvas, 10);
        left > 0
    };
    let played = animation::play(&small, 600, &none, &mut |_| {}, next).flatten().expect("an animation");
    assert_eq!(played.frames.iter().map(|f| f.delay_ms).collect::<Vec<_>>(), [60, 60]);
    assert_eq!(played.frames[0].width, 20);

    // More frames than the file admits to stop at the limit.
    let lying = Info { width: 1000, height: 1000, frame_count: 2, repeat: None, most_kept: MOST_KEPT };
    let canvas = vec![9; 4_000_000];
    let endless = |show: &mut dyn FnMut(&[u8], u32)| {
        show(&canvas, 10);
        true
    };
    let played = animation::play(&lying, 1000, &none, &mut |_| {}, endless).flatten().expect("an animation");
    assert!(played.frames.iter().map(|f| f.rgba.len() as u64).sum::<u64>() <= MOST_KEPT);
}

/// Needs a release build, being about files of 48 megapixels and more:
/// `cargo test --release -p scout-preview -- --ignored`
#[test]
#[ignore = "slow without optimization"]
fn decoding_stays_under_the_memory_limit() {
    let Some(file) = std::env::var_os("SCOUT_TEST_DECODE") else {
        let dir = folder();
        for (path, side) in heavy_pictures(&dir).into_iter().flat_map(|path| [(path.clone(), "small"), (path, "large")]) {
            let child = std::process::Command::new(std::env::current_exe().expect("this test"))
                .args(["--ignored", "--exact", "--nocapture", "tests::decoding_stays_under_the_memory_limit"])
                .env("SCOUT_TEST_DECODE", &path)
                .env("SCOUT_TEST_PANE", side)
                .output()
                .expect("run this test on one file");
            let said = String::from_utf8_lossy(&child.stdout);
            assert!(child.status.success(), "{said}{}", String::from_utf8_lossy(&child.stderr));
            print!("{}", said.lines().filter(|line| line.contains("MB")).map(|line| format!("{line}\n")).collect::<String>());
        }
        return;
    };
    let path = PathBuf::from(file);
    let large = std::env::var_os("SCOUT_TEST_PANE").is_some_and(|pane| pane == "large");
    let pane = if large { PreviewOptions { width: 2560, height: 2560, font: None } } else { PANE };
    let shown = matches!(load(&entry(&path), 1, None, &pane, &Cancel::default()), Some(Preview::Image(_)));
    assert_ne!(shown, path.starts_with(fixture("")), "only the photos are within the limits");
    let status = fs::read_to_string("/proc/self/status").expect("Linux");
    let peak = status.lines().find_map(|line| line.strip_prefix("VmHWM:")?.trim().strip_suffix(" kB")?.parse::<u64>().ok());
    let peak = peak.expect("a peak") * 1024;
    let file = path.metadata().expect("the file").len();
    println!("{} {} shown={shown}: {} MB, file {} MB", path.display(), pane.width, peak >> 20, file >> 20);
    // The program itself takes under 32 MB.
    assert!(peak < images::MOST_DECODED + file + (32 << 20), "{peak}");
}

fn heavy_pictures(dir: &TempDir) -> Vec<PathBuf> {
    let (width, height) = (8000u32, 6000u32);
    let rgb: Vec<u8> = (0..width * height).flat_map(|i| [(i % 251) as u8, (i / 8000 % 249) as u8, 90]).collect();
    let mut found = vec![fixture("huge.png"), fixture("huge.tiff"), fixture("huge.jxl")];
    let mut jpeg = Vec::new();
    ::image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode(&rgb, width, height, ::image::ExtendedColorType::Rgb8)
        .expect("encode");
    found.push(write(dir, "photo.jpg", jpeg));
    found.push(write(dir, "photo.png", rune_codecs::png::encode_rgb8(width, height, &rgb).expect("encode")));
    found.push(write(dir, "photo.ppm", [format!("P6 {width} {height} 255\n").as_bytes(), &rgb].concat()));
    // Uncompressed, with the pixels first.
    let tiff = |colors: usize, photometric: u32| {
        let pixels = &rgb[..(width * height) as usize * colors];
        let map = if colors == 1 { vec![0x80u8; 3 * 256 * 2] } else { vec![8, 0, 8, 0, 8, 0] };
        let end = 8 + pixels.len() + map.len();
        let mut data = [&b"II*\0"[..], &(end as u32).to_le_bytes(), pixels, &map].concat();
        let map_at = (8 + pixels.len()) as u32;
        let mut tags = vec![(256u16, 4u16, 1u32, width), (257, 4, 1, height)];
        tags.push(if colors == 1 { (258, 3, 1, 8) } else { (258, 3, 3, map_at) });
        tags.extend([(259, 3, 1, 1), (262, 3, 1, photometric), (273, 4, 1, 8), (277, 3, 1, colors as u32), (278, 4, 1, height)]);
        tags.push((279, 4, 1, pixels.len() as u32));
        if colors == 1 {
            tags.push((320, 3, 768, map_at));
        }
        data.extend((tags.len() as u16).to_le_bytes());
        for (tag, kind, count, value) in tags {
            data.extend([&tag.to_le_bytes()[..], &kind.to_le_bytes(), &count.to_le_bytes(), &value.to_le_bytes()].concat());
        }
        data.extend([0; 4]);
        data
    };
    found.push(write(dir, "photo.tiff", tiff(3, 2)));
    found.push(write(dir, "palette.tiff", tiff(1, 3)));
    let mut moving = gif(&[(9, 1, 0, 1); 300], Some(0));
    moving[6..10].copy_from_slice(&[0x70, 0x17, 0xA0, 0x0F]);
    found.push(write(dir, "moving.gif", moving));
    found
}

/// The decoders without the worker, which would hide a panic.
fn decode_now(data: &[u8], format: images::Format, cancel: &Cancel) -> Option<images::Loaded> {
    let fit = images::Fit::Pane(Target::new(600, 400));
    images::decode_here(&data.into(), format, fit, None, images::stated_size(data), cancel, &mut |_| {})
}

#[test]
fn files_cut_anywhere_end_in_time() {
    const TIME: Duration = Duration::from_secs(20);
    let names = [
        "three.png",
        "three.jpg",
        "progressive.jpg",
        "cmyk.jpg",
        "lossless.jpg",
        "three.webp",
        "three-times.webp",
        "photo.webp",
        "clear.webp",
        "clear-lossless.webp",
        "three.bmp",
        "three.jxl",
        "turned.jxl",
        "boxed.jxl",
        "cmyk.jxl",
        "premultiplied.jxl",
        "adobe-rgb.jxl",
        "huge.jxl",
        "three.ppm",
        "three.qoi",
        "turned.tiff",
        "two.ico",
        "photo.heic",
        "turned.avif",
        "icon.svgz",
        "names.tar.zst",
        "names.7z",
        "names.rar",
        "piped.zip",
    ];
    let mut files: Vec<_> = names.map(|name| (name.to_owned(), fs::read(fixture(name)).expect("the fixture"))).into();
    files.push(("moving.gif".into(), gif(&[(0, 1, 0, 1), (1, 2, 2, 2), (25, 3, 0, 3)], Some(0))));
    let dir = folder();
    std::thread::scope(|scope| {
        for (name, whole) in &files {
            let dir = &dir;
            let cancel = Cancel::default();
            let (sender, finished) = std::sync::mpsc::channel();
            let inner = cancel.clone();
            let name = name.clone();
            scope.spawn({
                let (name, whole) = (name.clone(), whole.clone());
                move || {
                    let step = (whole.len() / 40).max(1);
                    for length in (0..whole.len()).step_by(step).chain(whole.len().saturating_sub(9)..whole.len()) {
                        let cut = &whole[..length];
                        // Dropped, so that the receiver sees how far this came.
                        let _ = sender.send(length);
                        let format = images::sniff(cut, "");
                        if name.contains(".tar") || name.ends_with(".7z") || name.ends_with(".rar") || name.ends_with(".zip") {
                            let path = write(dir, &name, cut);
                            archive::list(&path, archive::Limits::default(), &inner);
                        } else if let Some(format) = format {
                            decode_now(cut, format, &inner);
                            if format == images::Format::Jxl {
                                raster::jxl_in_bands(cut, 600, 16, &inner);
                            }
                        }
                    }
                }
            });
            let mut last = 0;
            loop {
                match finished.recv_timeout(TIME) {
                    Ok(length) => last = length,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        // Written past the test harness, which holds back what `eprintln` prints.
                        let _ = writeln!(io::stderr(), "{name} cut to {last} bytes never ends");
                        // The scope would wait for the stuck thread for ever.
                        std::process::exit(101);
                    }
                }
            }
        }
    });
}

#[test]
fn pictures_without_pixels_are_refused() {
    let none = Cancel::default();
    let mut empty_gif = gif(&[(9, 0, 0, 1), (9, 0, 0, 2)], Some(0));
    empty_gif[6..8].fill(0);
    let mut empty_png = fs::read(fixture("three.png")).expect("the fixture");
    empty_png[16..20].fill(0);
    let mut empty_bmp = fs::read(fixture("three.bmp")).expect("the fixture");
    empty_bmp[18..22].fill(0);
    let mut empty_tiff = fs::read(fixture("turned.tiff")).expect("the fixture");
    let width = empty_tiff.windows(4).position(|w| w == [0, 1, 3, 0] || w == [0, 1, 4, 0]).expect("the width's tag");
    empty_tiff[width + 8..width + 12].fill(0);
    let tga = [0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 24, 0x20, 1, 2, 3];
    for (name, data, mime) in [
        ("width.ppm", &b"P6 0 5 255\n"[..], ""),
        ("height.ppm", b"P6 5 0 255\n", ""),
        ("both.pgm", b"P5 0 0 255\n", ""),
        ("no.gif", &empty_gif, ""),
        ("no.png", &empty_png, ""),
        ("no.bmp", &empty_bmp, ""),
        ("no.tiff", &empty_tiff, ""),
        ("no.tga", &tga, "image/x-tga"),
        ("no.qoi", b"qoif\0\0\0\0\0\0\0\x08\x03\0\0\0\0\0\0\0\0\x01", ""),
        ("no.hdr", b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 0 +X 0\n", ""),
    ] {
        let format = images::sniff(data, mime).unwrap_or_else(|| panic!("{name} is recognized"));
        assert!(decode_now(data, format, &none).is_none(), "{name}");
    }
    assert!(shrink::Shrinker::new(0, 5, 600).is_none() && shrink::Shrinker::new(5, 0, 600).is_none());
}

/// A JPEG with another size written in its frame header.
fn resized_jpeg(name: &str, width: u16, height: u16) -> Vec<u8> {
    let mut data = fs::read(fixture(name)).expect("the fixture");
    let frame = data.windows(2).position(|w| matches!(w, [0xFF, 0xC0 | 0xC2 | 0xC3])).expect("a frame header");
    data[frame + 5..frame + 7].copy_from_slice(&height.to_be_bytes());
    data[frame + 7..frame + 9].copy_from_slice(&width.to_be_bytes());
    data
}

#[test]
fn large_jpegs_count_what_they_take() {
    let dir = folder();
    let need = |name, width, height| jpeg::decoding_bytes(&resized_jpeg(name, width, height), 600);
    let within = |need: Option<u64>| need.is_some_and(|need| need <= images::MOST_DECODED);
    // Scaled while it is read, a photo takes little, until it is over 200 megapixels.
    assert!(need("three.jpg", 16_000, 12_000).is_some_and(|need| need < 64 << 20));
    assert_eq!(need("three.jpg", 65_000, 3_200), None);
    let shown = show(&write(&dir, "wide.jpg", resized_jpeg("three.jpg", 65_000, 3_200)));
    assert_eq!(card(&shown).1, "Unable to read image data");
    assert!(jpeg::decode(&resized_jpeg("three.jpg", 65_000, 3_200), 600, &Cancel::default()).is_none());
    // Held whole, as coefficients or as pixels.
    for (name, fits, too_large) in
        [("progressive.jpg", (8_000, 6_000), (12_000, 8_000)), ("lossless.jpg", (12_000, 8_000), (16_000, 11_000))]
    {
        assert!(within(need(name, fits.0, fits.1)), "{name}");
        assert!(!within(need(name, too_large.0, too_large.1)), "{name}");
    }
    assert!(need("cmyk.jpg", 8_000, 6_000) > need("plain.jpg", 8_000, 6_000));
    let lossless = picture(&fixture("lossless.jpg"));
    assert_eq!(corners(&lossless.frames[0]), [RED, LIME, BLUE]);
}

#[test]
fn a_cancelled_jpeg_is_not_decoded_again() {
    let data = fs::read(fixture("plain.jpg")).expect("the fixture");
    let cancel = Cancel::default();
    let broken = &data[..30];
    let mut asked = 0;
    let mut decode = |cancel: &Cancel| {
        jpeg::decode_or(broken, 600, cancel, || {
            asked += 1;
            None
        })
        .is_none()
    };
    assert!(decode(&cancel));
    cancel.cancel();
    assert!(decode(&cancel));
    assert_eq!(asked, 1);
}

#[test]
fn rows_shrink_as_a_whole_picture_does() {
    let (width, height) = (301u32, 187u32);
    let rgba: Vec<u8> = (0..width * height)
        .flat_map(|i| {
            let (x, y) = (i % width, i / width);
            [(x * 255 / width) as u8, (y * 255 / height) as u8, ((x / 9 + y / 7) % 2 * 200) as u8, (55 + x * 200 / width) as u8]
        })
        .collect();
    for side in [1, 7, 150, 151, 300, 301, 900] {
        let mut shrinker = shrink::Shrinker::new(width, height, side).expect("it has pixels");
        rgba.chunks_exact(width as usize * 4).for_each(|row| shrinker.push(row));
        let small = shrinker.finish().expect("every row");
        let whole = images::shrink(width, height, &rgba, side).expect("Rune shrinks it");
        let (mean, most) = difference(&small, &whole);
        assert!(mean < 0.6 && most <= 3, "{side}: {mean:.2}, {most}");
    }
    let mut short = shrink::Shrinker::new(4, 4, 2).expect("it has pixels");
    short.push(&[9; 16]);
    assert!(short.finish().is_none());
}

#[test]
fn opaque_rows_shrink_as_rows_with_alpha_do() {
    let (width, height) = (301u32, 187u32);
    let rgb: Vec<u8> = (0..width * height).flat_map(|i| [i, i / 5, i / width * 3].map(|c| c as u8)).collect();
    for side in [1, 7, 150, 300, 301, 900] {
        let mut shrinkers = [(); 2].map(|()| shrink::Shrinker::new(width, height, side).expect("it has pixels"));
        for row in rgb.chunks_exact(width as usize * 3) {
            let mut rgba = vec![0; width as usize * 4];
            images::fill_opaque(&mut rgba, row);
            shrinkers[0].push(&rgba);
            shrinkers[1].push_opaque(row);
        }
        // One row too many.
        shrinkers[0].push(&vec![0; width as usize * 4]);
        shrinkers[1].push_opaque(&vec![0; width as usize * 3]);
        let [with_alpha, opaque] = shrinkers.map(|shrinker| shrinker.finish().expect("every row"));
        assert_eq!(difference(&with_alpha, &opaque), (0.0, 0), "{side}");
    }
}

#[test]
fn turning_a_picture_moves_every_pixel() {
    use ::image::metadata::Orientation;
    for (width, height) in [(1u32, 1u32), (5, 1), (1, 70), (100, 67), (64, 64)] {
        let rgba: Vec<u8> = (0..width * height).flat_map(u32::to_le_bytes).collect();
        for orientation in (1..=8).filter_map(Orientation::from_exif) {
            let mut wanted = ::image::DynamicImage::ImageRgba8(
                ::image::RgbaImage::from_raw(width, height, rgba.clone()).expect("enough pixels"),
            );
            wanted.apply_orientation(orientation);
            let turned = images::upright(images::frame(width, height, rgba.clone()), orientation);
            assert_eq!((turned.width, turned.height), (wanted.width(), wanted.height()), "{orientation:?}");
            assert!(turned.rgba[..] == wanted.as_bytes()[..], "{width}×{height}, {orientation:?}");
        }
    }
}

#[test]
fn jpeg_xl_bands_mix_inks_and_undo_premultiplied_alpha() {
    let none = Cancel::default();
    let bands = |name: &str| {
        let data = fs::read(fixture(name)).expect("the fixture");
        raster::jxl_in_bands(&data, 600, 7, &none).expect("decodes").frames.remove(0)
    };
    let inks = bands("cmyk.jxl");
    assert_eq!(corners(&inks), [RED, LIME, BLUE]);
    assert_eq!(pixel(&inks, 24, 16), [128, 128, 128, 255]);
    let clear = bands("premultiplied.jxl");
    let wanted = [[255, 0, 0, 0x80], LIME, [0, 0, 255, 0x40]];
    assert!(corners(&clear).into_iter().zip(wanted).all(|(a, b)| near(a, b)), "{:?}", corners(&clear));
}

#[test]
fn heif_and_avif_decode() {
    if !rune::heif_available() {
        eprintln!("skipped: libheif is not in LD_LIBRARY_PATH");
        return;
    }
    let photo = picture(&fixture("photo.heic"));
    assert!(near(corners(&photo.frames[0])[0], RED) && near(corners(&photo.frames[0])[1], LIME));
    // Qt's captions give an AVIF's size as shown, and a HEIC's before it is turned.
    let turned = picture(&fixture("turned.avif"));
    let found = corners(&turned.frames[0]);
    assert!(near(found[0], LIME) && near(found[1], LIME) && near(found[2], RED), "{found:?}");
    assert!(turned.caption.ends_with(" · 32×64"), "{}", turned.caption);
    let turned = picture(&fixture("turned.heic"));
    assert_eq!((turned.frames[0].width, turned.frames[0].height), (72, 96));
    assert!(turned.caption.ends_with(" · 96×72"), "{}", turned.caption);
}

#[test]
fn photos_are_turned_upright() {
    let dir = folder();
    let plain = fs::read(fixture("three.jpg")).expect("the fixture");
    // What Qt draws at the top left, top right and bottom left for each orientation.
    let wanted = [
        [RED, LIME, BLUE],
        [LIME, RED, LIME],
        [LIME, BLUE, LIME],
        [BLUE, LIME, RED],
        [RED, BLUE, LIME],
        [BLUE, RED, LIME],
        [LIME, LIME, BLUE],
        [LIME, LIME, RED],
    ];
    for (orientation, wanted) in (1u8..).zip(wanted) {
        let mut exif = b"\xFF\xE1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        exif.extend([orientation, 0, 0, 0, 0, 0, 0, 0]);
        let path = write(&dir, format!("{orientation}.jpg"), [&plain[..2], &exif, &plain[2..]].concat());
        let image = picture(&path);
        let frame = &image.frames[0];
        assert_eq!((frame.width, frame.height), if orientation < 5 { (12, 8) } else { (8, 12) }, "{orientation}");
        assert!(corners(frame).into_iter().zip(wanted).all(|(a, b)| near(a, b)), "{orientation}: {:?}", corners(frame));
        assert!(image.caption.ends_with(" · 12×8"), "{}", image.caption);
    }
}

#[test]
fn large_pictures_shrink_and_small_ones_keep_their_size() {
    let dir = folder();
    let ppm = |width: usize, height: usize| {
        let mut data = format!("P6 {width} {height} 255\n").into_bytes();
        data.resize(data.len() + width * height * 3, 200);
        data
    };
    let size = |name: &str, data: Vec<u8>| {
        let image = picture(&write(&dir, name, data));
        (image.frames[0].width, image.frames[0].height)
    };
    assert_eq!(size("wide.ppm", ppm(3000, 1000)), (600, 200));
    assert_eq!(size("small.ppm", ppm(30, 10)), (30, 10));
    assert_eq!(Target::new(100, 100), Target { width: 1600, height: 1200 });
    assert_eq!(Target::new(9000, 700), Target { width: 2560, height: 700 });
}

#[test]
fn pictures_that_cannot_be_read_get_a_card() {
    let dir = folder();
    assert_eq!(card(&show(&write(&dir, "fake.png", "words"))), ("PNG image", "Unsupported image format"));
    assert_eq!(card(&show_missing(&dir)).1, "File not found");
    let half = &fs::read(fixture("three.png")).expect("the fixture")[..40];
    assert_eq!(card(&show(&write(&dir, "half.png", half))).1, "Unable to read image data");
    assert_eq!(card(&show(&write(&dir, "layers.xcf", "gimp xcf file"))).1, "Unsupported image format");
}

#[test]
fn photos_cut_short_show_what_there_is() {
    let dir = folder();
    let whole = ::image::RgbImage::from_fn(640, 480, |x, y| ::image::Rgb([(x * y % 251) as u8, 200, 30]));
    let mut jpeg = Vec::new();
    ::image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode_image(&whole).expect("encode");
    let image = picture(&write(&dir, "partial.jpg", &jpeg[..jpeg.len() / 2]));
    assert_eq!((image.frames[0].width, image.frames[0].height), (600, 450));
    assert!(pixel(&image.frames[0], 1, 1)[1] > 150);
    assert!(image.caption.ends_with(" · 640×480"), "{}", image.caption);
}

#[test]
fn hostile_pictures_are_refused_quickly() {
    let dir = folder();
    let started = Instant::now();
    let mut nested =
        String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><g id="a0"><path d="M0 0h1v1z"/></g>"#);
    for i in 1..40 {
        nested += &format!("<g id='a{i}'>{}</g>", format!("<use href='#a{}'/>", i - 1).repeat(10));
    }
    nested += "<use href='#a39'/></svg>";
    let deep = format!("<svg xmlns='http://www.w3.org/2000/svg'>{}</svg>", "<g>".repeat(100_000) + &"</g>".repeat(100_000));
    let mut gif = gif(&[(9, 0, 0, 1), (9, 0, 0, 2)], Some(0));
    gif[6..10].fill(0xFF);
    let huge = |name: &str| fs::read(fixture(name)).expect("the fixture");
    // Whole files of 65000×3200 and 65535×65535 pixels, but for the PPM, whose pixels would be on disk.
    let files: [(&str, Vec<u8>); 7] = [
        ("huge.tiff", huge("huge.tiff")),
        ("huge.png", huge("huge.png")),
        ("huge.jxl", huge("huge.jxl")),
        ("huge.ppm", b"P6 60000 60000 255\n".to_vec()),
        ("huge.gif", gif),
        ("bomb.svg", nested.into_bytes()),
        ("deep.svg", deep.into_bytes()),
    ];
    for (name, data) in files {
        match show(&write(&dir, name, data)) {
            Preview::Info { note, .. } => assert_eq!(note, "Unable to read image data", "{name}"),
            Preview::Image(image) => assert!(name.ends_with("svg") && image.frames[0].rgba.len() < 2_000_000, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
    }
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
}

/// `(delay in hundredths, disposal, left, color index)`: two pixels wide in a 4×2 canvas.
fn gif(frames: &[(u8, u8, u8, u8)], looped: Option<u8>) -> Vec<u8> {
    let mut data = b"GIF89a\x04\0\x02\0\x91\0\0\0\0\0\xff\0\0\0\xff\0\0\0\xff".to_vec();
    if let Some(times) = looped {
        data.extend(b"\x21\xff\x0bNETSCAPE2.0\x03\x01");
        data.extend([times, 0, 0]);
    }
    for &(delay, disposal, left, color) in frames {
        data.extend([0x21, 0xF9, 4, disposal << 2 | 1, delay, 0, 0, 0, 0x2C, left, 0, 0, 0, 2, 0, 2, 0, 0, 2]);
        // Clear, then a clear before every pixel so codes stay three bits wide, then the end.
        let codes = [4, color, 4, color, 4, color, 4, color, 5]
            .iter()
            .enumerate()
            .fold(0u32, |bits, (i, &c)| bits | u32::from(c) << (i * 3));
        data.push(4);
        data.extend(codes.to_le_bytes());
        data.push(0);
    }
    data.push(0x3B);
    data
}

#[test]
fn animations_keep_every_frame() {
    let dir = folder();
    let path = write(&dir, "moving.gif", gif(&[(0, 1, 0, 1), (1, 2, 2, 2), (25, 3, 0, 3), (7, 0, 2, 3)], Some(0)));
    let image = picture(&path);
    assert_eq!(image.frames.iter().map(|f| f.delay_ms).collect::<Vec<_>>(), [100, 100, 250, 70]);
    let sides = |frame: &Frame| [pixel(frame, 0, 0), pixel(frame, 3, 1)];
    let shown: Vec<_> = image.frames.iter().map(sides).collect();
    // Each disposal in turn: kept, cleared, put back.
    assert_eq!(shown, [[RED, [0; 4]], [RED, LIME], [BLUE, [0; 4]], [RED, BLUE]]);
    assert!(image.has_alpha);
    assert_eq!(image.repeat, None);
    assert!(image.caption.ends_with(" · 4×2 · 4 frames"), "{}", image.caption);

    let mut early = Vec::new();
    let done = load_in_steps(&entry(&path), 1, None, &PANE, &Cancel::default(), &mut |preview| early.push(preview));
    assert!(matches!(&early[..], [Preview::Image(first)] if first.frames.len() == 1), "{early:?}");
    assert!(matches!(done, Some(Preview::Image(all)) if all.frames.len() == 4));

    assert_eq!(picture(&write(&dir, "twice.gif", gif(&[(9, 0, 0, 1), (9, 0, 0, 2)], Some(2)))).repeat, Some(2));
    assert_eq!(picture(&write(&dir, "once.gif", gif(&[(9, 0, 0, 1), (9, 0, 0, 2)], None))).repeat, Some(0));
    let still = picture(&write(&dir, "still.gif", gif(&[(9, 0, 0, 1)], None)));
    assert!(still.frames.len() == 1 && !still.caption.contains("frames"), "{}", still.caption);

    let webp = picture(&fixture("three-times.webp"));
    assert_eq!(webp.frames.iter().map(|f| f.delay_ms).collect::<Vec<_>>(), [70, 70, 70]);
    assert_eq!(webp.repeat, Some(2));
    assert!(near(pixel(&webp.frames[2], 4, 3), BLUE));
}

#[test]
fn archives_list_as_the_qt_build_did() {
    let folder_and_two = "3 entries · 8 B unpacked\n\n          dir/\n     6 B  dir/a.txt\n     2 B  é ü.txt";
    for (name, wanted) in [
        ("names.tar.zst", folder_and_two),
        ("names.7z", folder_and_two),
        ("names.rar", "2 entries · 22 B unpacked\n\n    11 B  inside.txt\n    11 B  latin\u{FFFD}.txt"),
    ] {
        let listing = text_of(&fixture(name));
        assert_eq!(listing.lines.join("\n"), wanted, "{name}");
        assert!(listing.tokens.is_empty() && !listing.is_file_text);
    }
}

fn tar(names: impl IntoIterator<Item = Vec<u8>>, size: usize) -> Vec<u8> {
    let mut data = Vec::new();
    for name in names {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(&name);
        header[100..108].copy_from_slice(b"0000644\0");
        header[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..265].copy_from_slice(b"ustar\x0000");
        let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        data.extend(header);
        data.resize(data.len() + size.next_multiple_of(512), b'x');
    }
    data.resize(data.len() + 1024, 0);
    data
}

#[test]
fn archive_names_may_be_any_bytes() {
    let dir = folder();
    let name = OsString::from_vec(b"caf\xe9.tar".to_vec());
    let path = write(&dir, name, tar([b"latin\xe9.txt".to_vec(), "ünï.txt".into()], 3));
    let listing = text_of(&path);
    assert_eq!(listing.lines.join("\n"), "2 entries · 6 B unpacked\n\n     3 B  latin\u{FFFD}.txt\n     3 B  ünï.txt");
}

#[test]
fn long_archives_stop_at_two_thousand_entries() {
    let dir = folder();
    let listing = text_of(&write(&dir, "many.tar", tar((0..2005).map(|i| format!("{i}").into_bytes()), 1)));
    assert_eq!(listing.lines.len(), 2002);
    assert_eq!(listing.lines[0], "first 2000 entries · 2.0 K unpacked");
    let broken = text_of(&write(&dir, "cut.tar.gz", b"\x1f\x8b\x08\0\0\0\0\0\0\x03\x01"));
    assert_eq!(broken.lines, ["could not read archive: truncated gzip input"]);
}

#[test]
fn listings_stop_at_a_limit_and_say_so() {
    let none = Cancel::default();
    let list = |name: &str, limits| archive::list(&fixture(name), limits, &none).expect("not cancelled");
    let small = archive::Limits { unpacked: 1 << 20, ..archive::Limits::default() };
    // A compressed tar, a solid 7z, and a zip whose sizes come after the contents.
    for name in ["gigabyte.tar.bz2", "solid.7z", "piped.zip"] {
        let listing = list(name, small);
        assert!(listing.starts_with("first "), "{name}: {listing}");
        assert!(listing.ends_with("\n\nlisting cut short: more than 1.0 M to unpack"), "{name}: {listing}");
    }
    let started = Instant::now();
    let hurried = list("gigabyte.tar.bz2", archive::Limits { time: Duration::from_secs(1), ..archive::Limits::default() });
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    let whole = "1 entries · 1.0 G unpacked\n\n   1.0 G  zeros";
    assert!(hurried == whole || hurried.ends_with("\n\nlisting cut short: reading it takes over 1 seconds"), "{hurried}");
    let piped = list("piped.zip", archive::Limits::default());
    assert_eq!(piped, "2 entries · 0 B unpacked\n\n     0 B  zeros\n     0 B  after.txt");
}

#[test]
fn archives_that_cannot_be_read_say_why() {
    // A regular file whose first page can't be read.
    let listing = archive::list(Path::new("/proc/self/mem"), archive::Limits::default(), &Cancel::default());
    assert_eq!(listing.as_deref(), Some("could not read archive: Input/output error"));
}

#[test]
fn unpacking_a_gigabyte_stops_when_cancelled() {
    let cancel = Cancel::default();
    let path = fixture("gigabyte.tar.bz2");
    let (listing, waited) = std::thread::scope(|scope| {
        let loading = scope.spawn(|| load(&entry(&path), 1, None, &PANE, &cancel));
        std::thread::sleep(Duration::from_millis(100));
        cancel.cancel();
        let cancelled = Instant::now();
        (loading.join().expect("no panic"), cancelled.elapsed())
    });
    assert!(listing.is_none());
    assert!(waited < Duration::from_secs(1), "{waited:?}");
}

#[test]
fn text_decodes_as_qt_decodes_it() {
    let hex = |text: &str| -> Vec<u8> {
        text.as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).expect("ASCII"), 16).expect("hex"))
            .collect()
    };
    let unknown = MimeType { name: "application/octet-stream".into(), comment: String::new() };
    let plain = MimeType { name: "text/plain".into(), comment: String::new() };
    let table = fs::read_to_string(fixture("utf8.tsv")).expect("the fixture");
    let mut rows = 0;
    for row in table.lines().filter(|line| !line.starts_with('#')) {
        let columns: Vec<_> = row.split('\t').collect();
        let (bytes, invalid, wanted) = (hex(columns[0]), columns[1] == "1", String::from_utf8(hex(columns[2])).expect("UTF-8"));
        assert_eq!(text::read(&bytes, &plain), Some(text::lines(&wanted)), "{row}");
        assert_eq!(text::read(&bytes, &unknown).is_none(), invalid, "{row}");
        rows += 1;
    }
    assert_eq!(rows, 400);
    assert_eq!(text::lines("a\r\nb\rc\n\nd\u{2029}e\u{2028}f\n"), ["a", "b", "c", "", "d", "e\u{2028}f", ""]);
}

#[test]
fn long_text_is_cut_and_binaries_are_dumped() {
    let dir = folder();
    let long = text_of(&write(&dir, "long.txt", "line\n".repeat(5000)));
    assert_eq!((long.lines.len(), long.is_file_text), (3000, true));
    let wide = text_of(&write(&dir, "wide.txt", "é".repeat(100_000)));
    assert_eq!(wide.lines[0].len(), text::TEXT_BYTES);

    let dump = text_of(&write(&dir, "data.bin", b"\x01PNG\r\n\x1a\n\0\0\0\rIHDR~\x7f\xff|"));
    assert!(!dump.is_file_text && dump.tokens.is_empty());
    assert_eq!(
        dump.lines,
        [
            "00000000  01 50 4e 47 0d 0a 1a 0a  00 00 00 0d 49 48 44 52  |.PNG........IHDR|",
            "00000010  7e 7f ff 7c                                       |~..||",
            ""
        ]
    );
    assert_eq!(text_of(&write(&dir, "zeros.bin", [0; 10_000])).lines.len(), 4096 / 16 + 1);
    // A zero byte past the first 8 KB doesn't make a file binary.
    let late = [&b"a".repeat(8192)[..], b"\0"].concat();
    assert!(text_of(&write(&dir, "late.txt", late)).is_file_text);
}

#[test]
fn files_without_a_preview_get_a_card() {
    let dir = folder();
    let path = write(&dir, "notes.txt", "");
    assert_eq!(card(&show(&path)).1, "empty file");
    let link = FileEntry { is_broken_link: true, is_symlink: true, ..entry(&path) };
    let shown = load(&link, 1, None, &PANE, &Cancel::default()).expect("not cancelled");
    assert_eq!(card(&shown), ("", "broken symbolic link"));
    let special = FileEntry { is_regular: false, ..entry(&path) };
    assert_eq!(card(&load(&special, 1, None, &PANE, &Cancel::default()).expect("not cancelled")).1, "special file");
    let song = show(&write(&dir, "song.mp3", "ID3"));
    let (description, note) = card(&song);
    assert!(!note.is_empty() && note == description);

    let secret = write(&dir, "secret.txt", "words");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).expect("change its mode");
    if fs::read(&secret).is_ok() {
        eprintln!("skipped the unreadable file: running as root");
    } else {
        assert_eq!(card(&show(&secret)).1, "Permission denied");
    }
    let cancel = Cancel::default();
    cancel.cancel();
    assert!(load(&entry(&path), 1, None, &PANE, &cancel).is_none());
}

#[test]
fn captions_name_the_file_its_size_and_time() {
    assert_eq!(format_time_in(1_783_157_400, TimeZone::UTC), "2026-07-04 09:30");
    assert_eq!(format_time_in(i64::MAX, TimeZone::UTC), "");
    let caption = picture(&fixture("three.png")).caption;
    let time = format_time(1_783_157_400);
    let size = human_size(fs::metadata(fixture("three.png")).expect("the fixture").len());
    assert_eq!(caption, format!("three.png · {size} · {time} · 12×8"));
}

fn token_at(preview: &TextPreview, line: usize, word: &str) -> Token {
    let at = preview.lines[line].find(word).expect("the word") as u32;
    let mut end = 0;
    let run = preview.tokens[line].iter().find(|(length, _)| {
        end += length;
        at < end
    });
    run.expect("runs cover the line").1
}

#[test]
fn code_is_colored_and_the_runs_cover_each_line() {
    let dir = folder();
    let source = "// é comment\nfn main() {\n    let x = \"two\"; /* open\n still */ let y = 42;\n}\n";
    let rust = text_of(&write(&dir, "main.rs", source));
    assert_eq!(token_at(&rust, 0, "comment"), Token::Comment);
    assert_eq!(token_at(&rust, 1, "fn"), Token::Keyword);
    assert_eq!(token_at(&rust, 2, "two"), Token::String);
    assert_eq!(token_at(&rust, 3, "still"), Token::Comment);
    assert_eq!(token_at(&rust, 3, "42"), Token::Number);
    for (line, runs) in rust.lines.iter().zip(&rust.tokens) {
        assert_eq!(runs.iter().map(|(length, _)| *length as usize).sum::<usize>(), line.len());
    }
    assert!(text_of(&write(&dir, "plain.txt", source)).tokens.is_empty());
}

#[test]
fn languages_come_from_the_name_then_the_type_then_the_interpreter() {
    let language = |name: &str, mime: &str, first: &str| {
        let mime = MimeType { name: mime.into(), comment: String::new() };
        highlight::language(Path::new(name), &mime, first)
    };
    let lang = |name: &str| rune_highlights::Lang::from_name(name).expect("Rune has it");
    let plain = "text/plain";
    for (name, wanted) in [
        ("a.py", "python"),
        ("CMakeLists.txt", "cmake"),
        ("Makefile", "make"),
        (".bashrc", "bash"),
        ("nginx.conf", "nginx"),
        ("app.conf", "ini"),
        ("Cargo.lock", "toml"),
        ("scout.service", "systemd"),
        ("x.desktop", "desktop"),
        (".env.local", "dotenv"),
        ("0001-fix.patch", "diff"),
        ("meson.build", "python"),
    ] {
        assert_eq!(language(name, plain, ""), Some(lang(wanted)), "{name}");
    }
    assert_eq!(language("a.py", "text/x-csrc", "#!/bin/sh"), Some(lang("python")));
    assert_eq!(language("tool", "text/x-csrc", "#!/bin/sh"), Some(lang("c")));
    assert_eq!(language("tool", "application/x-shellscript", ""), Some(lang("bash")));
    for (first, wanted) in [
        ("#!/usr/bin/env python3.12", Some("python")),
        ("#!/usr/bin/env -S deno run", Some("typescript")),
        ("#! /bin/dash -e", Some("bash")),
        ("#!/opt/unheard-of", None),
        ("#!", None),
        ("words", None),
    ] {
        assert_eq!(language("tool", plain, first), wanted.map(lang), "{first}");
    }
    assert_eq!(language("data.blorb", plain, ""), None);
}

#[test]
fn hostile_text_cannot_stall_highlighting() {
    let most = text::TEXT_BYTES;
    let repeated = |piece: &str| piece.repeat(most / piece.len());
    let inputs = [
        ("line.js", repeated("var a=\"b\";")),
        ("line.json", repeated("{\"a\":[1,")),
        ("nested.json", repeated("[")),
        ("nested.html", repeated("<div>")),
        ("nested.md", repeated("> ")),
        ("nested.md", repeated("[a](")),
        ("quotes.sh", repeated("\"$(")),
        ("open.py", repeated("f\"{")),
        ("nested.rs", repeated("/*")),
        ("open.cpp", repeated("template<")),
        ("rows.yaml", repeated("- - - a: &b *b\n")),
    ];
    for (name, text) in inputs {
        let lines = text::lines(&text);
        let mime = mime::for_name(name);
        let lang = highlight::language(Path::new(name), &mime, "").unwrap_or_else(|| panic!("{name} has a language"));
        let started = Instant::now();
        let tokens = highlight::tokens(lang, &lines, &Cancel::default()).expect("not cancelled");
        let took = started.elapsed();
        eprintln!("{name} {:?}…: {took:?}", &text[..8]);
        assert!(took < Duration::from_secs(3), "{name}: {took:?}");
        assert!(tokens.is_empty() || tokens.len() == lines.len(), "{name}");
    }
}

#[test]
fn every_listed_language_exists() {
    for name in highlight::MORE_NAMES.iter().map(|(lang, _)| lang).chain(highlight::MIME_LANGUAGES.iter().map(|(_, lang)| lang)) {
        assert!(rune_highlights::Lang::from_name(name).is_some(), "{name}");
    }
}

#[test]
fn previews_that_failed_are_told_from_plain_cards() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let broken: Vec<u8> = fs::read(fixture("three.png")).expect("three.png").into_iter().take(40).collect();
    for (name, contents, failed) in [
        ("a.txt", &b"text"[..], false),
        ("could not read archive: x", b"could not read archive: x", false),
        ("data.bin", b"\0\x01\x02", false),
        ("empty.png", b"", false),
        ("sound.mp3", b"ID3\x04", false),
        ("broken.png", &broken, true),
        ("other.png", b"not a picture", true),
        ("cut.tar.gz", b"\x1f\x8b\x08\0\0\0\0\0\0\x03\x01", true),
    ] {
        let path = write(&dir, name, contents);
        assert_eq!(show(&path).failed(), failed, "{name}: {:?}", show(&path));
    }
    assert!(!show(&fixture("three.png")).failed());
}
