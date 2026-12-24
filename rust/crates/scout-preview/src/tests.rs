use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;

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
    let slow = Helpers { pdfinfo: Some(stand_in(&dir, "pdfinfo", "sleep 1\necho 'Pages:          7'")), ..helpers };
    let mut early = Vec::new();
    let request = Request { entry: &entry(&path), target: Target::new(600, 400), options: &PANE, cancel: &Cancel::default() };
    let last = request.load(1, None, &slow, &mut |preview| early.push(preview));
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
    let asked = fs::read_to_string(arguments).expect("the stand-in ran");
    assert_eq!(asked, format!("-i\n{}\n-o\n-\n-c\npng\n-s\n600\n", path.display()));

    let broken = Helpers { ffmpegthumbnailer: Some(stand_in(&dir, "broken", "echo no")), ..Helpers::default() };
    let preview = show_with(&path, 1, None, &broken, &Cancel::default()).expect("not cancelled");
    assert_eq!(card(&preview).1, "no preview available");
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
    assert_eq!(pixel(&image, 28, 8)[3], 0);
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
fn heif_and_avif_decode() {
    if !rune::heif_available() {
        eprintln!("skipped: libheif is not in LD_LIBRARY_PATH");
        return;
    }
    let photo = picture(&fixture("photo.heic"));
    assert!(near(corners(&photo.frames[0])[0], RED) && near(corners(&photo.frames[0])[1], LIME));
    let turned = picture(&fixture("turned.avif"));
    let found = corners(&turned.frames[0]);
    assert!(near(found[0], LIME) && near(found[1], LIME) && near(found[2], RED), "{found:?}");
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
    let half = &fs::read(fixture("three.png")).expect("the fixture")[..40];
    assert_eq!(card(&show(&write(&dir, "half.png", half))).1, "Unable to read image data");
    assert_eq!(card(&show(&write(&dir, "layers.xcf", "gimp xcf file"))).1, "Unsupported image format");
}

#[test]
fn photos_cut_short_show_what_there_is() {
    let dir = folder();
    let whole = image::RgbImage::from_fn(640, 480, |x, y| image::Rgb([(x * y % 251) as u8, 200, 30]));
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode_image(&whole).expect("encode");
    let image = picture(&write(&dir, "partial.jpg", &jpeg[..jpeg.len() / 2]));
    assert_eq!((image.frames[0].width, image.frames[0].height), (600, 450));
    assert!(pixel(&image.frames[0], 1, 1)[1] > 150);
    assert!(image.caption.ends_with(" · 640×480"), "{}", image.caption);
}

#[test]
fn hostile_pictures_are_refused_quickly() {
    let dir = folder();
    let started = Instant::now();
    let mut tiff = b"II*\0\x08\0\0\0\x03\0".to_vec();
    for (tag, value) in [(0x100u16, 60_000u32), (0x101, 60_000), (0x102, 8)] {
        tiff.extend(tag.to_le_bytes());
        tiff.extend([4, 0, 1, 0, 0, 0]);
        tiff.extend(value.to_le_bytes());
    }
    tiff.extend([0; 4]);
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\xff\xff\0\0\xff\xff\x08\x06\0\0\0".to_vec();
    png.extend([0; 40]);
    let mut nested =
        String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><g id="a0"><path d="M0 0h1v1z"/></g>"#);
    for i in 1..40 {
        nested += &format!("<g id='a{i}'>{}</g>", format!("<use href='#a{}'/>", i - 1).repeat(10));
    }
    nested += "<use href='#a39'/></svg>";
    let deep = format!("<svg xmlns='http://www.w3.org/2000/svg'>{}</svg>", "<g>".repeat(100_000) + &"</g>".repeat(100_000));
    let files: [(&str, Vec<u8>); 6] = [
        ("huge.tiff", tiff),
        ("huge.png", png),
        ("huge.ppm", b"P6 60000 60000 255\n".to_vec()),
        ("huge.gif", b"GIF89a\xff\xff\xff\xff\0\0\0".to_vec()),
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
