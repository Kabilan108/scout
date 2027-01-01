//! The preview pane, as the user sees it.

mod common;

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use common::{Window, root};
use rune::{KeyEvent, Mods, Pixels, WheelEvent};
use scout_app::preview::Shown;

/// Two 8×8 frames, red then blue, 50 ms each, looping.
const GIF: &[u8] = b"\x47\x49\x46\x38\x39\x61\x08\x00\x08\x00\xf0\x00\x00\xff\x00\x00\x00\x00\x00\x21\xff\x0b\x4e\x45\x54\x53\x43\x41\x50\x45\x32\x2e\x30\x03\x01\x00\x00\x00\x21\xf9\x04\x00\x05\x00\x00\x00\x2c\x00\x00\x00\x00\x08\x00\x08\x00\x00\x02\x07\x84\x8f\xa9\xcb\xed\x5d\x00\x00\x21\xf9\x04\x00\x05\x00\x00\x00\x2c\x00\x00\x00\x00\x08\x00\x08\x00\x80\x00\x00\xff\x00\x00\x00\x02\x07\x84\x8f\xa9\xcb\xed\x5d\x00\x00\x3b";

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];

fn tree() -> tempfile::TempDir {
    let root = root();
    let home = root.path().join("home");
    fs::create_dir_all(home.join("alpha/deep")).unwrap();
    fs::write(home.join("alpha/one.txt"), "1").unwrap();
    fs::write(home.join("notes.md"), "# Notes\n\ttabbed\n").unwrap();
    fs::write(home.join("blob.bin"), b"\x00\x01\x02\xff\xfe").unwrap();
    root
}

fn svg(width: u32, height: u32, inside: &str) -> String {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">{inside}</svg>"#)
}

/// One page of each color.
fn pdf(path: &Path, pages: &[[u8; 3]]) {
    let kids: String = (0..pages.len()).map(|i| format!("{} 0 R ", 3 + 2 * i)).collect();
    let mut file = format!(
        "%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [{kids}] /Count {} >> endobj\n",
        pages.len()
    );
    for (i, [r, g, b]) in pages.iter().enumerate() {
        let (page, content) = (3 + 2 * i, 4 + 2 * i);
        let drawing = format!("{} {} {} rg 0 0 300 200 re f", r / 255, g / 255, b / 255);
        write!(
            file,
            "{page} 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents {content} 0 R >> endobj\n\
             {content} 0 obj << /Length {} >> stream\n{drawing}\nendstream endobj\n",
            drawing.len()
        )
        .unwrap();
    }
    fs::write(path, file + "trailer << /Root 1 0 R >>\n%%EOF\n").unwrap();
}

fn has(program: &str) -> bool {
    let found = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|p| p.join(program).is_file());
    if !found {
        println!("skipped: {program} is not on PATH");
    }
    found
}

fn image(w: &Window) -> Option<&Pixels> {
    match &w.rt.state.preview.shown {
        Shown::Image(image) => image.pixels.as_ref(),
        _ => None,
    }
}

fn center_is(w: &Window, color: [u8; 3]) -> bool {
    let Some(pixels) = image(w) else { return false };
    let Some((width, height, rgba)) = pixels.to_rgba() else { return false };
    let at = ((height / 2 * width + width / 2) * 4) as usize;
    rgba.get(at..at + 3).is_some_and(|c| c.iter().zip(color).all(|(a, b)| a.abs_diff(b) < 12))
}

fn caption(w: &Window) -> String {
    let caption = w.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("caption"));
    caption.and_then(|e| e.text).unwrap_or_default()
}

fn words(w: &Window) -> Vec<String> {
    w.texts_in("preview").into_iter().map(|(text, _)| text).collect()
}

fn type_keys(w: &mut Window, keys: &str) {
    for c in keys.chars() {
        w.rt.key(KeyEvent { key: rune::Key::Text(c.into()), mods: Mods::NONE });
    }
}

#[test]
fn text_previews_show_line_numbers() {
    let mut w = Window::open(tree(), "home/notes.md");
    assert_eq!(words(&w), ["1", "# Notes", "2", "    tabbed", "3"]);
    w.go("home/blob.bin");
    let hex = words(&w);
    assert!(hex[0].starts_with("00000000  00 01 02 ff fe "), "{hex:?}");
    w.go("home/notes.md");
    assert_eq!(words(&w)[0], "1");
    w.run("set line-numbers false");
    assert_eq!(words(&w), ["# Notes", "    tabbed"]);
    w.run("set line-numbers toggle");
    assert_eq!(words(&w)[0], "1");
}

#[test]
fn switching_highlighted_previews_shows_the_last() {
    let root = tree();
    let lines = |line: &dyn Fn(usize) -> String| (0..200).map(line).collect::<String>();
    let home = root.path().join("home");
    fs::write(home.join("a.cpp"), lines(&|i| format!("/* comment {i}\nstill comment */ int x{i} = 1;\n"))).unwrap();
    fs::write(home.join("b.md"), lines(&|i| format!("# Heading {i}\n\n```\ncode\n```\n"))).unwrap();
    fs::write(home.join("c.py"), lines(&|i| format!("s = \"\"\"doc {i}\nmore\"\"\"\n"))).unwrap();
    let mut w = Window::open(root, "home/a.cpp");
    for round in 0..30 {
        let path = w.path(["home/a.cpp", "home/b.md", "home/c.py"][round % 3]);
        w.rt.update(move |s, tx| {
            s.cd(&path, None, false, tx);
        });
        if round % 2 == 1 {
            w.frame();
        }
    }
    w.settle();
    assert_eq!(w.under_cursor(), "c.py");
    assert_eq!(words(&w)[1], "s = \"\"\"doc 0");
}

#[test]
fn transparent_images_sit_on_a_checkerboard() {
    let root = tree();
    let home = root.path().join("home");
    fs::write(home.join("clear.svg"), svg(64, 64, "")).unwrap();
    fs::write(home.join("solid.svg"), svg(64, 64, r#"<rect width="64" height="64" fill="red"/>"#)).unwrap();
    let mut w = Window::open(root, "home/clear.svg");
    assert_eq!(w.rect("checkerboard"), w.rect("preview-image"));
    assert!(w.rect("checkerboard").is_some());
    w.go("home/solid.svg");
    assert!(w.rect("preview-image").is_some());
    assert_eq!(w.rect("checkerboard"), None);
}

#[test]
fn small_images_keep_their_size_and_drawings_fill_the_pane() {
    let root = tree();
    let home = root.path().join("home");
    let png = rune::image::encode_png_rgba8(40, 20, &[200; 40 * 20 * 4]).unwrap();
    fs::write(home.join("small.png"), png).unwrap();
    let png = rune::image::encode_png_rgba8(3000, 300, &[255; 3000 * 300 * 4]).unwrap();
    fs::write(home.join("wide.png"), png).unwrap();
    fs::write(home.join("tiny.svg"), svg(10, 10, "")).unwrap();
    let mut w = Window::open(root, "home/small.png");
    let [_, _, width, height] = w.rect("preview").unwrap();
    let [_, _, iw, ih] = w.rect("preview-image").unwrap();
    assert_eq!((iw, ih), (40.0, 20.0));
    assert!(caption(&w).ends_with(" · 40×20"), "{}", caption(&w));
    w.go("home/wide.png");
    let [_, _, iw, ih] = w.rect("preview-image").unwrap();
    assert!((iw - (width - 20.0)).abs() <= 1.0 && (ih - iw / 10.0).abs() <= 1.0, "{iw}×{ih}");
    w.go("home/tiny.svg");
    let [_, _, iw, ih] = w.rect("preview-image").unwrap();
    assert!(iw == ih && iw > width.min(height) * 0.8, "{iw}×{ih} in {width}×{height}");
}

#[test]
fn animated_gifs_play_while_previewed() {
    let root = tree();
    fs::write(root.path().join("home/two.gif"), GIF).unwrap();
    let mut w = Window::open(root, "home/two.gif");
    w.wait_for("it plays", |w| w.rt.state.preview.is_animating());
    assert!(caption(&w).ends_with(" · 2 frames"), "{}", caption(&w));
    for color in [RED, BLUE, RED, BLUE] {
        w.wait_for("the next frame", |w| center_is(w, color));
    }

    w.run("set preview false");
    assert!(!w.rt.state.preview.is_animating() && w.rect("preview").is_none());
    w.run("set preview true");
    w.wait_for("it plays again", |w| w.rt.state.preview.is_animating());

    w.rt.set_live_visible(false);
    w.frame();
    assert!(!w.rt.state.preview.is_animating(), "nobody sees a hidden window");
    w.rt.set_live_visible(true);
    w.frame();
    w.wait_for("it plays once the window is back", |w| w.rt.state.preview.is_animating());

    w.go("home/notes.md");
    assert!(!w.rt.state.preview.is_animating());
    assert_eq!(words(&w)[1], "# Notes");
}

#[test]
fn pdf_previews_turn_pages_with_j_and_k() {
    if !has("pdftoppm") || !has("pdfinfo") {
        return;
    }
    let root = tree();
    pdf(&root.path().join("home/doc.pdf"), &[RED, GREEN, BLUE]);
    let mut w = Window::open(root, "home/doc.pdf");
    let page = |w: &Window| w.rt.state.preview.pdf().map(|pdf| (pdf.page, pdf.pages));
    assert!(center_is(&w, RED));
    assert_eq!(page(&w), Some((1, Some(3))));
    assert!(caption(&w).ends_with(" · page 1 of 3"), "{}", caption(&w));

    type_keys(&mut w, "J");
    w.frame();
    assert!(caption(&w).ends_with(" · page 2 of 3"), "the caption doesn't wait for the page");
    assert!(center_is(&w, RED), "the old page stays until the new one is drawn");
    w.settle();
    assert!(center_is(&w, GREEN));
    w.keys("5J");
    assert_eq!(page(&w), Some((3, Some(3))));
    assert!(center_is(&w, BLUE));
    // Turned faster than pages are drawn: only the last one shows.
    w.keys("KKJK");
    assert_eq!(page(&w), Some((1, Some(3))));
    assert!(center_is(&w, RED));

    // Another file starts over, and coming back opens on page 1.
    w.keys("J");
    w.go("home/notes.md");
    assert_eq!(page(&w), None);
    w.keys("J");
    w.go("home/doc.pdf");
    assert_eq!(page(&w), Some((1, Some(3))));

    // Fewer pages than the one shown.
    w.keys("2J");
    assert!(center_is(&w, BLUE));
    pdf(&w.path("home/doc.pdf"), &[GREEN]);
    w.wait_for("the shorter file", |w| page(w) == Some((1, Some(1))) && center_is(w, GREEN));
}

#[test]
fn j_k_and_the_wheel_scroll_text() {
    let root = tree();
    let lines: String = (1..=500).map(|i| format!("line {i} {}\n", "x".repeat(200))).collect();
    fs::write(root.path().join("home/long.txt"), lines).unwrap();
    let mut w = Window::open(root, "home/long.txt");
    let [x, y, _, height] = w.rect("preview").unwrap();
    let line = w.rt.state.look.line_height();
    // The number of the first line that isn't scrolled out.
    let top = |w: &Window| {
        let numbers = w.texts_in("preview").into_iter().filter(|(_, at)| at[1] >= y - 0.5);
        numbers.filter_map(|(text, _)| text.parse::<u32>().ok()).min().unwrap()
    };
    assert_eq!(top(&w), 1);
    w.keys("J");
    assert_eq!(top(&w), 11);
    w.keys("3J");
    assert_eq!(top(&w), 41);
    w.keys("JK2K");
    assert_eq!(top(&w), 21);
    let whole = |w: &Window| w.texts_in("preview").iter().any(|(_, at)| (at[1] - y).abs() < 0.5);
    assert!(whole(&w), "a whole line is at the top");
    w.keys("9K");
    assert_eq!(top(&w), 1);
    let notch = |w: &mut Window, ticks: f32, mods: Mods| {
        let event = WheelEvent::new(0.0, ticks * 120.0).at(x + 200.0, y + 100.0).ticks(Some(ticks)).mods(mods);
        w.rt.wheel_event(event);
        w.frame();
        w.frame();
    };
    notch(&mut w, -2.0, Mods::NONE);
    assert_eq!(top(&w), 7);
    w.keys("J");
    assert_eq!(top(&w), 17, "keys go on from where the wheel stopped");

    // Sideways the text moves and the numbers stay.
    let place =
        |w: &Window, found: &dyn Fn(&str) -> bool| w.texts_in("preview").into_iter().find(|(t, _)| found(t)).unwrap().1[0];
    let (number, text) = (place(&w, &|t| t == "20"), place(&w, &|t| t.starts_with("line 20 ")));
    notch(&mut w, -1.0, Mods { alt: true, ..Mods::NONE });
    assert_eq!(place(&w, &|t| t == "20"), number);
    assert_eq!(place(&w, &|t| t.starts_with("line 20 ")), text - 60.0);

    w.keys("999J");
    let last = w.texts_in("preview").into_iter().find(|(t, _)| t == "500").expect("the last line").1;
    assert!(last[1] < y + height && last[1] + 3.0 * line > y + height, "{last:?}");
    let drawn = w.texts_in("preview").len();
    assert!(drawn < 400, "only lines near the view are laid out, not {drawn}");
}

#[test]
fn a_very_long_line_is_drawn_in_parts() {
    let root = tree();
    let line: String = (0..20_000).map(|i| format!("{i:05} ")).collect();
    fs::write(root.path().join("home/min.txt"), line).unwrap();
    let mut w = Window::open(root, "home/min.txt");
    let drawn = |w: &Window| words(w).iter().map(String::len).sum::<usize>();
    assert!(drawn(&w) < 3000, "{}", drawn(&w));
    let [x, y, width, _] = w.rect("preview").unwrap();
    for _ in 0..200 {
        // Five notches of 60 points.
        w.rt.wheel_event(WheelEvent::new(-120.0, 0.0).at(x + 200.0, y + 10.0).ticks(Some(0.0)).ticks_x(Some(-5.0)));
        w.frame();
        let mut parts: Vec<_> = w.texts_in("preview").into_iter().filter(|(t, _)| t.len() > 5).collect();
        parts.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
        // The parts follow each other in place and in words, and leave no hole in view.
        let (first, last) = (parts.first().unwrap().1, parts.last().unwrap().1);
        assert!(last[0] + last[2] >= x + width, "a hole on the right: {last:?}");
        assert!(first[0] <= x + 60.0, "a hole on the left: {first:?}");
        let together: String = parts.iter().map(|(t, _)| t.as_str()).collect();
        let numbers: Vec<u32> = together.split(' ').skip(1).filter(|n| n.len() == 5).map(|n| n.parse().unwrap()).collect();
        assert!(numbers.windows(2).all(|n| n[1] == n[0] + 1), "{numbers:?}");
    }
    assert!(!words(&w).iter().any(|t| t.starts_with("00000")), "it scrolled");
    assert!(drawn(&w) < 3000, "{}", drawn(&w));
}

#[test]
fn a_long_line_shows_from_its_start_once_it_fits() {
    let root = tree();
    // Drawn in parts for its 1,200 bytes, though it has only 300 characters.
    let line = |letter: &str, count: usize| letter.repeat(count) + "\n";
    fs::write(root.path().join("home/wide.txt"), line("𝒂", 300)).unwrap();
    let mut w = Window::open(root, "home/wide.txt");
    w.resize(3600.0, 720.0);
    // From the pane's edge to the first letter that is drawn.
    let start = |w: &Window| {
        let [x, ..] = w.rect("preview").unwrap();
        let parts = w.texts_in("preview").into_iter().filter(|(t, _)| t.chars().count() > 5);
        parts.map(|(_, at)| at[0] - x).fold(f32::INFINITY, f32::min)
    };
    let scroll_to_the_end = |w: &mut Window| {
        let [x, y, ..] = w.rect("preview").unwrap();
        for _ in 0..60 {
            w.rt.wheel_event(WheelEvent::new(-120.0, 0.0).at(x + 200.0, y + 10.0).ticks(Some(0.0)).ticks_x(Some(-5.0)));
            w.frame();
        }
    };
    for _ in 0..12 {
        w.run("zoom-in");
    }
    scroll_to_the_end(&mut w);
    assert!(start(&w) < -512.0, "it scrolled: {}", start(&w));
    for _ in 0..16 {
        w.run("zoom-out");
    }
    assert!((0.0..100.0).contains(&start(&w)), "zoomed out: {}", start(&w));

    // Of a wider pane, and of a file that changes into one that fits.
    w.go("home/notes.md");
    fs::write(w.path("home/wide.txt"), line("é", 1200)).unwrap();
    w.go("home/wide.txt");
    scroll_to_the_end(&mut w);
    assert!(start(&w) < -512.0, "it scrolled: {}", start(&w));
    w.resize(20_000.0, 720.0);
    assert!((0.0..100.0).contains(&start(&w)), "in a wide window: {}", start(&w));
    w.resize(3600.0, 720.0);
    scroll_to_the_end(&mut w);
    assert!(start(&w) < -512.0, "it scrolled: {}", start(&w));
    fs::write(w.path("home/wide.txt"), line("𝒂", 260)).unwrap();
    let is_new = |w: &Window| matches!(&w.rt.state.preview.shown, Shown::Text(text) if text.columns == 260);
    w.wait_for("the new text", is_new);
    w.settle();
    assert!((0.0..100.0).contains(&start(&w)), "after a change: {}", start(&w));
}

#[test]
fn a_page_turned_to_shows_after_coming_back() {
    if !has("pdftoppm") || !has("pdfinfo") {
        return;
    }
    let root = tree();
    pdf(&root.path().join("home/book.pdf"), &[RED, GREEN, BLUE]);
    let mut w = Window::open(root, "home/book.pdf");
    assert!(center_is(&w, RED));
    let (book, other) = (w.path("home/book.pdf"), w.path("home/alpha"));
    // Another folder, as in another tab, before the page is there.
    type_keys(&mut w, "J");
    w.rt.frame(0.0);
    assert!(caption(&w).ends_with(" · page 2 of 3"), "{}", caption(&w));
    w.rt.update(move |s, tx| {
        s.cd(&other, None, false, tx);
        s.cd(&book, None, false, tx);
    });
    w.settle();
    assert!(caption(&w).ends_with(" · page 2 of 3") && center_is(&w, GREEN), "{}", caption(&w));

    // Or the cursor alone went away and came back.
    type_keys(&mut w, "J");
    w.rt.frame(0.0);
    type_keys(&mut w, "kj");
    w.settle();
    assert!(caption(&w).ends_with(" · page 3 of 3") && center_is(&w, BLUE), "{}", caption(&w));
    w.run("reload");
    assert!(caption(&w).ends_with(" · page 3 of 3") && center_is(&w, BLUE), "{}", caption(&w));
}

#[test]
fn changes_in_a_previewed_folder_before_its_watch_show() {
    let mut w = Window::open(tree(), "home");
    let mode = |w: &Window| w.rt.state.inside.rows().find(|e| e.name == "one.txt").map(|e| e.mode & 0o777);
    // The folder itself stays as it was.
    fs::set_permissions(w.path("home/alpha/one.txt"), fs::Permissions::from_mode(0o600)).unwrap();
    w.wait_for("the new permissions", |w| mode(w) == Some(0o600));
}

#[test]
fn moving_on_drops_the_old_load_and_keeps_the_old_preview() {
    let root = root();
    for i in 0..60 {
        fs::write(root.path().join(format!("home/{i:02}.txt")), format!("number {i}")).unwrap();
    }
    let mut w = Window::open(root, "home");
    assert_eq!(words(&w)[1], "number 0");
    for i in 1..60 {
        type_keys(&mut w, "j");
        w.frame();
        let shown = words(&w);
        let of = shown.get(1).unwrap_or_else(|| panic!("nothing shown at {i}")).strip_prefix("number ").unwrap();
        assert!(of.parse::<usize>().unwrap() <= i);
    }
    w.settle();
    assert_eq!(words(&w)[1], "number 59");
}

/// A color for each number under 64, far from every other.
fn color_of(number: usize) -> [u8; 3] {
    [number % 4, number / 4 % 4, number / 16].map(|part| 40 + 60 * part as u8)
}

/// Pictures of one color each, large enough to take a while.
fn pictures(root: &tempfile::TempDir, count: usize) {
    const SIDE: u32 = 500;
    for number in 0..count {
        let [r, g, b] = color_of(number);
        let png = rune::image::encode_png_rgba8(SIDE, SIDE, &[r, g, b, 255].repeat((SIDE * SIDE) as usize)).unwrap();
        fs::write(root.path().join(format!("home/{number:02}.png")), png).unwrap();
    }
}

/// The number of the picture in the pane, once everything about it says the same.
fn picture_shown(w: &Window) -> Option<usize> {
    let pixels = image(w)?;
    let (width, height, rgba) = pixels.to_rgba().unwrap();
    let at = ((height / 2 * width + width / 2) * 4) as usize;
    let name = w.rt.state.preview.entry.name.to_str().unwrap().to_owned();
    let number: usize = name.strip_suffix(".png").unwrap().parse().unwrap();
    assert_eq!(rgba[at..at + 3], color_of(number), "the pixels of another picture than {name}");
    let Shown::Image(shown) = &w.rt.state.preview.shown else { panic!("an image") };
    assert!(shown.caption.starts_with(&name), "{name} is called {}", shown.caption);
    Some(number)
}

/// Holds a key for `moves` rows at 30 a second. A third of the time a picture takes to load passes for each, however fast
/// this machine is. Gives the pictures that showed on the way.
fn held(w: &mut Window, key: &str, moves: usize, takes: Duration) -> Vec<usize> {
    let mut seen: Vec<usize> = picture_shown(w).into_iter().collect();
    for _ in 0..moves {
        type_keys(w, key);
        for _ in 0..4 {
            w.rt.frame(1.0 / 120.0);
            std::thread::sleep(takes / 12);
            let shown = picture_shown(w);
            if shown != seen.last().copied() {
                seen.extend(shown);
            }
        }
    }
    seen
}

/// How long the picture under the cursor takes after a jump to it.
fn time_to_show(w: &mut Window, below: &str) -> Duration {
    let started = Instant::now();
    w.go(below);
    started.elapsed()
}

#[test]
fn pictures_show_while_a_key_is_held() {
    let root = root();
    pictures(&root, 31);
    let mut w = Window::open(root, "home");
    let takes = time_to_show(&mut w, "home/15.png");
    w.keys("gg");
    assert_eq!(picture_shown(&w), Some(0));

    let down = held(&mut w, "j", 30, takes);
    assert!(down.len() >= 5, "only {down:?} showed");
    assert!(down.is_sorted_by(|a, b| a < b), "an older one replaced a newer one: {down:?}");
    w.settle();
    assert_eq!((w.under_cursor().as_str(), picture_shown(&w)), ("30.png", Some(30)));

    let up = held(&mut w, "k", 30, takes);
    assert!(up.len() >= 5, "only {up:?} showed");
    assert!(up.is_sorted_by(|a, b| a > b), "an older one replaced a newer one: {up:?}");
    w.settle();
    assert_eq!((w.under_cursor().as_str(), picture_shown(&w)), ("00.png", Some(0)));
}

#[test]
fn a_file_passed_never_replaces_the_one_come_back_to() {
    let root = root();
    pictures(&root, 4);
    let mut w = Window::open(root, "home");
    let takes = time_to_show(&mut w, "home/01.png");
    // 02 has begun to load when the cursor goes back.
    type_keys(&mut w, "j");
    w.wait(0.03);
    type_keys(&mut w, "k");
    for _ in 0..30 {
        w.frame();
        std::thread::sleep(takes / 10);
        assert_eq!(picture_shown(&w), Some(1));
    }
    assert!(w.rt.state.is_idle());
}

/// Passes one picture and stops on the next, with both still loading.
fn pass_a_picture(w: &mut Window) {
    for _ in 0..2 {
        type_keys(w, "j");
        w.wait(0.03);
    }
}

/// The pictures shown from here on, until nothing loads any more.
fn shown_until_idle(w: &mut Window) -> Vec<usize> {
    let mut seen = Vec::new();
    while !w.rt.state.is_idle() {
        w.frame();
        seen.extend(picture_shown(w));
        std::thread::sleep(Duration::from_millis(1));
    }
    seen.dedup();
    seen
}

#[test]
fn pictures_of_a_tab_left_show_in_no_other() {
    for other in ["home", "elsewhere"] {
        let root = root();
        pictures(&root, 6);
        fs::create_dir(root.path().join("elsewhere")).unwrap();
        fs::copy(root.path().join("home/05.png"), root.path().join("elsewhere/05.png")).unwrap();
        let mut w = Window::open(root, &format!("{other}/05.png"));
        assert_eq!(picture_shown(&w), Some(5));
        let home = w.path("home");
        w.run(&format!("new-tab {}", home.display()));
        w.go("home/00.png");
        assert_eq!(picture_shown(&w), Some(0));
        pass_a_picture(&mut w);
        let before = picture_shown(&w);
        w.run_now("close-tab");
        let seen = shown_until_idle(&mut w);
        assert!(seen.iter().all(|&shown| shown == 5 || Some(shown) == before), "{seen:?} after {before:?} in {other}");
        assert_eq!((w.under_cursor().as_str(), picture_shown(&w)), ("05.png", Some(5)));
    }
}

#[test]
fn pictures_that_change_or_go_while_they_load_are_safe() {
    let root = root();
    pictures(&root, 5);
    let mut w = Window::open(root, "home");
    pass_a_picture(&mut w);
    // The one passed goes, and the one under the cursor becomes another picture.
    fs::remove_file(w.path("home/01.png")).unwrap();
    fs::copy(w.path("home/04.png"), w.path("home/.new")).unwrap();
    fs::rename(w.path("home/.new"), w.path("home/02.png")).unwrap();
    w.wait_for("the new picture", |w| center_is(w, color_of(4)));
    assert_eq!(w.under_cursor(), "02.png");
    w.wait_for("the shorter list", |w| w.names().len() == 4);

    // The one under the cursor goes while it loads, and the cursor is on the next.
    type_keys(&mut w, "j");
    w.wait(0.03);
    fs::remove_file(w.path("home/03.png")).unwrap();
    w.wait_for("the next one", |w| w.under_cursor() == "04.png");
    w.settle();
    assert_eq!(picture_shown(&w), Some(4));

    // The window closes with pictures on their way.
    w.keys("gg");
    pass_a_picture(&mut w);
    drop(w);
}

#[test]
fn a_tab_opened_on_a_loading_picture_shows_it() {
    let root = root();
    pictures(&root, 3);
    let mut w = Window::open(root, "home");
    pass_a_picture(&mut w);
    w.run("new-tab");
    assert_eq!((w.under_cursor().as_str(), picture_shown(&w)), ("02.png", Some(2)));
}

#[test]
fn keys_for_the_preview_wait_for_the_file_under_the_cursor() {
    if !has("pdftoppm") || !has("pdfinfo") {
        return;
    }
    let root = root();
    pictures(&root, 1);
    pdf(&root.path().join("home/book.pdf"), &[RED, GREEN, BLUE]);
    fs::rename(root.path().join("home/00.png"), root.path().join("home/later.png")).unwrap();
    let mut w = Window::open(root, "home/book.pdf");
    assert!(center_is(&w, RED));
    // The page still shows, but the cursor has left it.
    type_keys(&mut w, "jJJ");
    w.frame();
    assert_eq!(w.rt.state.preview.pdf().map(|pdf| pdf.page), Some(1));
    w.settle();
    assert_eq!(w.under_cursor(), "later.png");
    w.keys("k");
    assert!(center_is(&w, RED) && caption(&w).ends_with(" · page 1 of 3"), "{}", caption(&w));
}

#[test]
fn folders_and_files_replace_each_other_without_a_gap() {
    let mut w = Window::open(tree(), "home");
    let folder = |w: &Window| w.texts_in("inside").iter().any(|(t, _)| t == "one.txt");
    assert!(folder(&w));
    type_keys(&mut w, "G");
    let gapless = |w: &Window| {
        let text = words(w).iter().any(|t| t == "# Notes");
        assert!(folder(w) != text, "one or the other");
        text
    };
    // One frame takes the key and the next begins to load. Then the clock stands still, so a busy machine
    // doesn't make this a slow load, which would show a caption.
    for _ in 0..2 {
        w.frame();
        gapless(&w);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !gapless(&w) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(1));
        w.rt.frame(0.0);
    }
    assert!(!folder(&w));
    assert!(w.rt.state.inside.path.as_os_str().is_empty());
    w.keys("gg");
    assert!(folder(&w));
    // Into the folder: its listing stays until the new preview is there.
    w.keys("ljj");
    assert_eq!(words(&w)[1], "1");
}

#[test]
fn info_cards_and_errors() {
    let root = tree();
    let home = root.path().join("home");
    fs::write(home.join("empty.txt"), "").unwrap();
    std::os::unix::fs::symlink("nowhere", home.join("broken")).unwrap();
    fs::write(home.join("locked.txt"), "secret").unwrap();
    fs::set_permissions(home.join("locked.txt"), PermissionsExt::from_mode(0o000)).unwrap();
    let mut w = Window::open(root, "home/empty.txt");
    let card = words(&w);
    assert_eq!((card[0].as_str(), card.last().unwrap().as_str()), ("empty.txt", "empty file"));
    assert!(card.contains(&"-rw-r--r--".into()) || card.iter().any(|t| t.starts_with("-rw")), "{card:?}");
    w.go("home");
    w.keys("G");
    while w.under_cursor() != "broken" {
        w.keys("k");
    }
    let card = words(&w);
    assert!(card.contains(&"→ nowhere".into()) && card.contains(&"broken symbolic link".into()), "{card:?}");
    if fs::read(w.path("home/locked.txt")).is_ok() {
        println!("skipped: root can read any file");
        return;
    }
    w.go("home/locked.txt");
    assert_eq!(words(&w).last().unwrap(), "Permission denied");
}

#[test]
fn an_empty_folder_shows_nothing() {
    let root = tree();
    fs::create_dir(root.path().join("home/empty")).unwrap();
    let mut w = Window::open(root, "home/notes.md");
    w.go("home/empty");
    assert!(matches!(w.rt.state.preview.shown, Shown::Nothing));
}

#[test]
fn a_file_that_changes_is_shown_again() {
    let root = tree();
    let lines: String = (0..200).map(|i| format!("line {i}\n")).collect();
    fs::write(root.path().join("home/log.txt"), &lines).unwrap();
    let mut w = Window::open(root, "home/log.txt");
    w.keys("J");
    // Long enough for the file's own watch to start.
    let now = std::time::Instant::now();
    w.wait_for("the watch", |_| now.elapsed().as_millis() > 600);
    fs::write(w.path("home/log.txt"), lines.replace("line", "LINE")).unwrap();
    w.wait_for("a write in place", |w| words(w).iter().any(|t| t == "LINE 12"));
    let top = w.rect("preview").unwrap()[1];
    assert!(!w.texts_in("preview").iter().any(|(t, at)| t == "LINE 2" && at[1] >= top), "it stays where it was scrolled to");
    fs::write(w.path("home/new"), "replaced").unwrap();
    fs::rename(w.path("home/new"), w.path("home/log.txt")).unwrap();
    w.wait_for("a file put in its place", |w| words(w).iter().any(|t| t == "replaced"));
    fs::write(w.path("home/log.txt"), "").unwrap();
    w.wait_for("an emptied file", |w| words(w).iter().any(|t| t == "empty file"));
}

#[test]
fn images_are_drawn_again_for_a_larger_pane() {
    let root = tree();
    let png = rune::image::encode_png_rgba8(3000, 3000, &vec![255; 3000 * 3000 * 4]).unwrap();
    fs::write(root.path().join("home/big.png"), png).unwrap();
    let mut w = Window::open(root, "home/big.png");
    let before = image(&w).unwrap().size().0;
    w.rt.set_viewport((1200.0, 720.0), 2.0);
    w.wait_for("a sharper image", |w| image(w).unwrap().size().0 > before * 3 / 2);
    let sharp = image(&w).unwrap().id();
    w.rt.set_viewport((900.0, 600.0), 2.0);
    for _ in 0..30 {
        w.frame();
    }
    w.settle();
    assert_eq!(image(&w).unwrap().id(), sharp, "a smaller pane needs no new one");
}

#[test]
fn navigation_and_preview() {
    let root = common::root();
    let home = root.path().join("home");
    fs::create_dir_all(home.join("alpha/deep")).unwrap();
    fs::create_dir(home.join("beta")).unwrap();
    for (name, text) in [("file2.txt", "2"), ("file10.txt", "10"), ("notes.md", "some text"), (".hidden", "")] {
        fs::write(home.join(name), text).unwrap();
    }
    let mut w = Window::open(root, "home");
    let here = |w: &Window| (w.rt.state.current.path.clone(), w.under_cursor());
    assert_eq!((w.under_cursor(), w.names().len()), ("alpha".into(), 5));
    assert!(words(&w).contains(&"deep".into()), "{:?}", words(&w));
    w.keys("j");
    assert_eq!(w.under_cursor(), "beta");
    w.keys("G");
    assert_eq!(w.under_cursor(), "notes.md");
    assert!(words(&w).iter().any(|t| t.contains("some text")), "{:?}", words(&w));
    w.keys("gg3j");
    assert_eq!(w.under_cursor(), "file10.txt");
    w.keys("k");
    assert_eq!(w.under_cursor(), "file2.txt");
    w.keys("ggl");
    assert_eq!(w.rt.state.current.path, w.path("home/alpha"));
    w.keys("h");
    assert_eq!(here(&w), (w.path("home"), "alpha".into()));
    w.keys("zh");
    assert_eq!(w.names().len(), 6);
    w.keys("H");
    assert_eq!(w.rt.state.current.path, w.path("home/alpha"));
}

fn first_row_of_inside(w: &Window) -> String {
    let top = w.rect("preview").unwrap()[1];
    w.texts_in("inside").into_iter().find(|(_, at)| at[1] >= top).map(|(text, _)| text).unwrap_or_default()
}

#[test]
fn a_folder_that_became_a_file_is_shown_as_one_and_back() {
    let root = tree();
    let thing = root.path().join("home/thing");
    fs::create_dir(&thing).unwrap();
    fs::write(thing.join("within"), "").unwrap();
    let mut w = Window::open(root, "home");
    w.go("home/notes.md");
    w.keys("j");
    assert_eq!((w.under_cursor(), first_row_of_inside(&w)), ("notes.md".into(), String::new()));
    w.keys("gg");
    while w.under_cursor() != "thing" {
        w.keys("j");
    }
    assert_eq!(first_row_of_inside(&w), "within");
    fs::remove_dir_all(&thing).unwrap();
    fs::write(&thing, "now a file").unwrap();
    w.wait_for("the file", |w| words(w).iter().any(|t| t == "now a file"));
    assert!(w.rt.state.inside.path.as_os_str().is_empty());
    fs::remove_file(&thing).unwrap();
    fs::create_dir(&thing).unwrap();
    fs::write(thing.join("again"), "").unwrap();
    w.wait_for("the folder", |w| first_row_of_inside(w) == "again");
}

#[test]
fn a_hidden_preview_lets_go_of_everything() {
    let root = tree();
    let home = root.path().join("home");
    fs::write(home.join("two.gif"), GIF).unwrap();
    let png = rune::image::encode_png_rgba8(3000, 3000, &vec![255; 3000 * 3000 * 4]).unwrap();
    fs::write(home.join("big.png"), png).unwrap();
    let mut w = Window::open(root, "home/two.gif");
    let nothing = |w: &Window| matches!(w.rt.state.preview.shown, Shown::Nothing);
    w.run_now("set preview false");
    assert!(nothing(&w) && !w.rt.state.preview.is_animating());
    w.run("set preview true");
    assert!(image(&w).is_some());

    w.keys("gg");
    assert_eq!(w.rt.state.inside.path, w.path("home/alpha"));
    w.run("zp");
    w.run("toggle-preview");
    assert!(nothing(&w) && w.rt.state.inside.path.as_os_str().is_empty(), "the folder isn't watched any more");
    w.keys("j");
    assert!(nothing(&w));

    // One that is on its way doesn't come any more.
    w.run("set preview true");
    let big = w.path("home/big.png");
    w.rt.update(move |s, tx| {
        s.cd(&big, None, true, tx);
    });
    w.wait_for("it is listed", |w| w.under_cursor() == "big.png");
    w.frame();
    w.run_now("set preview false");
    assert!(nothing(&w));
    w.wait(0.5);
    std::thread::sleep(std::time::Duration::from_millis(300));
    w.wait(0.1);
    assert!(nothing(&w));
}

#[test]
fn no_late_preview_appears_where_nothing_is_selected() {
    let root = tree();
    fs::create_dir(root.path().join("home/empty")).unwrap();
    let png = rune::image::encode_png_rgba8(3000, 3000, &vec![255; 3000 * 3000 * 4]).unwrap();
    fs::write(root.path().join("home/empty/big.png"), png).unwrap();
    let mut w = Window::open(root, "home/notes.md");
    let nothing = |w: &Window| matches!(w.rt.state.preview.shown, Shown::Nothing);
    w.go("home/empty");
    w.run("filter nothing-like-it");
    assert!(nothing(&w));
    // The image begins to load, and is filtered out again.
    w.run_now("filter big");
    w.frame();
    assert!(!w.rt.state.is_idle(), "it loads");
    w.run_now("filter nothing-like-it");
    w.settle();
    std::thread::sleep(std::time::Duration::from_millis(500));
    w.wait(0.1);
    assert!(nothing(&w) && w.names().is_empty());
}

#[test]
fn reload_looks_into_the_previewed_folder() {
    let mut w = Window::open(tree(), "home");
    let sizes = |w: &Window| w.texts_in("inside").into_iter().map(|(t, _)| t).collect::<Vec<_>>();
    assert!(sizes(&w).contains(&"1 B".into()), "{:?}", sizes(&w));
    w.wait(1.0);
    // Written in place, which no folder's watch reports.
    fs::write(w.path("home/alpha/one.txt"), "12345").unwrap();
    w.run("reload");
    w.wait_for("the new size", |w| sizes(w).contains(&"5 B".into()));
}

#[test]
fn a_previewed_folder_is_listed_once_and_then_watched() {
    let mut w = Window::open(tree(), "home");
    let names = |w: &Window| w.rt.state.inside.rows().map(|e| e.name.to_string_lossy().into_owned()).collect::<Vec<_>>();
    // Made after the listing and before the watch begins.
    fs::write(w.path("home/alpha/early"), "").unwrap();
    w.wait_for("what came before the watch", |w| names(w).contains(&"early".into()));
    w.keys("G");
    w.keys("gg");
    let real = std::time::Instant::now();
    w.wait_for("the watch", |_| real.elapsed().as_millis() > 700);
    let listed = w.rt.state.inside.asked;
    assert!(listed == w.rt.state.inside.listed, "still looking");
    w.wait(1.0);
    assert_eq!(w.rt.state.inside.asked, listed, "one look at most, when the watch begins");
    fs::write(w.path("home/alpha/late"), "").unwrap();
    w.wait_for("what came after", |w| names(w).contains(&"late".into()));
}

#[test]
fn a_folder_come_back_to_is_watched_from_its_new_listing() {
    let root = tree();
    fs::create_dir(root.path().join("home/beta")).unwrap();
    let mut w = Window::open(root, "home");
    let (alpha, beta) = (w.path("home/alpha"), w.path("home/beta"));
    let is_in = |w: &Window, path: &Path| w.rt.state.inside.path == path && w.rt.state.inside.loaded;
    let real = std::time::Instant::now();
    w.wait_for("the watch", |_| real.elapsed().as_millis() > 700);
    type_keys(&mut w, "j");
    w.wait_for("the other folder", |w| is_in(w, &beta));
    type_keys(&mut w, "k");
    w.wait_for("the first folder", |w| is_in(w, &alpha));
    let listed = w.rt.state.inside.asked;
    w.wait_for("a look at what changed before the watch", |w| w.rt.state.inside.asked > listed);
}

#[test]
fn j_and_k_scroll_a_folder_and_leave_the_one_before_alone() {
    let root = tree();
    for i in 0..200 {
        fs::write(root.path().join(format!("home/alpha/{i:03}")), "").unwrap();
    }
    let lines: String = (1..=300).map(|i| format!("line {i}\n")).collect();
    fs::write(root.path().join("home/a.txt"), &lines).unwrap();
    fs::write(root.path().join("home/b.txt"), &lines).unwrap();
    let mut w = Window::open(root, "home");
    assert_eq!(first_row_of_inside(&w), "deep");
    w.keys("J");
    assert_eq!(first_row_of_inside(&w), "009");
    w.keys("2J");
    assert_eq!(first_row_of_inside(&w), "029");
    w.keys("99J");
    assert!(w.texts_in("inside").iter().any(|(t, _)| t == "one.txt"));
    w.keys("99K");
    assert_eq!(first_row_of_inside(&w), "deep");

    let Shown::Folder = w.rt.state.preview.shown else { panic!("a folder") };
    w.go("home/a.txt");
    // In one frame: the next file isn't there yet, so there is nothing to scroll.
    type_keys(&mut w, "jJ");
    w.settle();
    let Shown::Text(text) = &w.rt.state.preview.shown else { panic!("a text") };
    assert_eq!((w.under_cursor(), text.scrolled.offset()), ("b.txt".into(), [0.0, 0.0]));
}

#[test]
fn a_slow_preview_says_whose_it_is() {
    let root = tree();
    let home = root.path().join("home");
    let png = rune::image::encode_png_rgba8(3000, 3000, &vec![255; 3000 * 3000 * 4]).unwrap();
    fs::write(home.join("big.png"), png).unwrap();
    // To get past a file in a compressed archive, all of it has to be unpacked.
    fs::File::create(home.join("zeros")).unwrap().set_len(120_000_000).unwrap();
    let packed = std::process::Command::new("tar").current_dir(&home).args(["-czf", "slow.tar.gz", "zeros", "notes.md"]).status();
    let packed = packed.is_ok_and(|status| status.success());
    fs::remove_file(home.join("zeros")).unwrap();
    let mut w = Window::open(root, "home/notes.md");
    let waiting = |w: &mut Window, name: &str| {
        let path = w.path(name);
        w.rt.update(move |s, tx| {
            s.cd(&path, None, true, tx);
        });
        // Each frame is longer than the pane keeps the old preview, so few of them have to be faster than the loading.
        let deadline = Instant::now() + Duration::from_secs(20);
        while !matches!(w.rt.state.preview.shown, Shown::Waiting { .. }) {
            assert!(Instant::now() < deadline, "never happened: the words in place of {name}");
            w.rt.frame(0.2);
        }
        w.frame();
        let shown = words(w);
        w.settle();
        shown
    };
    let shown = waiting(&mut w, "home/big.png");
    assert!(shown.len() == 1 && shown[0].starts_with("big.png · "), "{shown:?}");
    assert!(image(&w).is_some() && caption(&w).ends_with(" · 3000×3000"));
    if !packed {
        println!("skipped the archive: no tar");
        return;
    }
    assert_eq!(waiting(&mut w, "home/slow.tar.gz"), ["reading archive…"]);
    let listing = words(&w);
    assert!(listing[0].starts_with("2 entries · ") && listing.iter().any(|t| t.ends_with("  notes.md")), "{listing:?}");
}

#[test]
fn the_scroll_bar_has_room_of_its_own() {
    let root = tree();
    let long = format!("{}\n", "x".repeat(400));
    fs::write(root.path().join("home/long.txt"), long.repeat(300)).unwrap();
    let mut w = Window::open(root, "home/long.txt");
    let text = |w: &Window| {
        let elements = w.rt.elements();
        let text = elements.into_iter().find(|e| e.key.as_deref() == Some("preview-text"));
        text.unwrap().rect
    };
    let [x, _, width, height] = w.rect("preview").unwrap();
    assert_eq!((text(&w)[0], text(&w)[2], text(&w)[3]), (x, width - 8.0, height));
    let elements = w.rt.elements();
    let bar = elements.iter().find(|e| e.key.as_deref() == Some("scroll-bar") && e.path.contains("/preview/")).unwrap().rect;
    assert_eq!((bar[0], bar[2]), (x + width - 8.0, 8.0), "beside the text");
    // Without a bar the text has all of the pane.
    w.go("home/notes.md");
    assert_eq!((text(&w)[2], text(&w)[3]), (width, height));
}

#[test]
fn a_window_without_width_rests() {
    let mut w = Window::open(tree(), "home");
    w.resize(0.0, 0.0);
    w.go("home/notes.md");
    assert!(w.rt.state.is_idle());
    // On a slow machine the folder's watch may report late, which starts a timer once more.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut rests = 0;
    while rests < 5 {
        assert!(Instant::now() < deadline, "something keeps waking the window");
        w.wait(1.0);
        rests = if w.rt.wake_deadline().is_none() { rests + 1 } else { 0 };
        std::thread::sleep(Duration::from_millis(1));
    }
    w.resize(1200.0, 720.0);
    w.wait_for("the preview", |w| words(w).iter().any(|t| t == "# Notes"));
}

#[test]
fn separators_of_lines_and_paragraphs_do_not_break_a_row() {
    let root = tree();
    fs::write(root.path().join("home/odd.txt"), "one\u{2028}two\u{2029}three\u{b}four\n").unwrap();
    let w = Window::open(root, "home/odd.txt");
    assert_eq!(words(&w), ["1", "one two", "2", "three four", "3"]);
}

#[test]
fn closing_the_window_stops_the_preview_and_the_shelf() {
    let root = tree();
    let png = rune::image::encode_png_rgba8(3000, 3000, &vec![255; 3000 * 3000 * 4]).unwrap();
    fs::write(root.path().join("home/big.png"), png).unwrap();
    let mut w = Window::open(root, "home");
    let big = w.path("home/big.png");
    w.rt.update(move |s, tx| {
        s.cd(&big, None, true, tx);
    });
    w.wait_for("it is listed", |w| w.under_cursor() == "big.png");
    w.frame();
    w.run_now("properties");
    assert!(!w.rt.state.is_idle() && w.rt.state.shelf.is_working());
    w.rt.update(|s, tx| s.on_close(tx));
    assert!(w.rt.state.is_idle() && !w.rt.state.shelf.is_working());
}

#[test]
fn a_listing_of_the_folder_before_is_not_waited_for() {
    let root = tree();
    fs::create_dir(root.path().join("home/beta")).unwrap();
    let mut w = Window::open(root, "home");
    // In one frame: the answer comes when the pane shows something else.
    w.run_now("reload");
    type_keys(&mut w, "j");
    w.settle();
    assert_eq!((w.under_cursor(), w.rt.state.inside.path.clone()), ("beta".into(), w.path("home/beta")));
}
