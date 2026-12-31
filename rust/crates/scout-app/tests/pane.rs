//! A text in the preview pane stays as it was built until something in it changes, and the next text takes over its
//! elements. So these look for what could be left behind: words, colors, sizes, and where the last text was scrolled to.
mod common;

use std::fmt::Write as _;
use std::fs;

use common::{ALT, Window, places, plain, root};
use rune::memo::{MemoVerifyMode, region_warnings};
use rune::{ElementInfo, Env, Key, KeyEvent, WheelEvent};
use scout_app::preview::Shown;
use scout_app::window::{SIZE, app};

/// Rune builds everything it would reuse once more, and panics or warns if that looks different.
fn checked(root: tempfile::TempDir, start: &str) -> Window {
    let mut w = Window::open(root, start);
    w.rt.check_live_only(false);
    w.rt.verify_memos(MemoVerifyMode::STRICT);
    w
}

fn lines(name: &str, count: usize) -> String {
    (0..count).fold(String::new(), |mut text, i| {
        writeln!(text, "{name} {i}").unwrap();
        text
    })
}

/// Texts of other lengths and widths, and one of everything else. The folder comes first.
fn files() -> tempfile::TempDir {
    let root = root();
    let home = root.path().join("home");
    let wide = |i| format!("wide {i} {}\n", "and so on ".repeat(30));
    fs::write(home.join("a-long.txt"), lines("long", 300)).unwrap();
    fs::write(home.join("b-code.rs"), "// first\nfn main() {\n    let x = \"text\";\n}\n".repeat(40)).unwrap();
    fs::write(home.join("c-short.txt"), lines("short", 3)).unwrap();
    fs::write(home.join("d-wide.txt"), (0..200).map(wide).collect::<String>()).unwrap();
    fs::write(home.join("e-endless.txt"), format!("{}\n{}", "0123456789".repeat(900), lines("after", 100))).unwrap();
    let svg =
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect width="80" height="40" fill="#0f0"/></svg>"##;
    fs::write(home.join("f-picture.svg"), svg).unwrap();
    fs::write(home.join("g-nothing.xyz"), [0, 255, 1, 2]).unwrap();
    fs::create_dir(home.join("h-folder")).unwrap();
    for i in 0..60 {
        fs::write(home.join(format!("h-folder/{i:02}")), "").unwrap();
    }
    fs::write(home.join("i-long.txt"), lines("last", 250)).unwrap();
    root
}

/// Everything drawn in the pane, with its place and colors.
fn drawn(w: &Window) -> Vec<String> {
    let [left, top, width, height] = w.rect("preview").unwrap();
    let on_screen = |e: &ElementInfo| {
        let [x, y, w, h] = e.rect;
        e.path.contains("/preview/") && x < left + width && x + w > left && y < top + height && y + h > top
    };
    let show = |e: ElementInfo| {
        let size = e.text_style.map(|style| style.size);
        let [x, y, w, h] = e.rect.map(f32::round);
        (e.text.is_some() || e.fill.a > 0.0)
            .then(|| format!("{:?} at {x},{y} {w}x{h} {:?} {:?} {size:?}", e.text.unwrap_or_default(), e.text_color, e.fill))
    };
    let mut all: Vec<String> = w.rt.elements().into_iter().filter(on_screen).filter_map(show).collect();
    all.sort();
    all
}

/// The pane looks as in a window that has just been opened on the same file, in which nothing can be left over.
fn assert_as_new(w: &Window, lines: &[&str], size: (f32, f32), when: &str) {
    let shown = w.rt.state.current.at_cursor().unwrap();
    let file = shown.path.clone();
    // It would go into a folder. The only one is on the first row.
    let start = if shown.is_dir { w.path("home") } else { file.clone() };
    // In force before it shows anything. Given later, they would have to reach its text the same way.
    fs::write(w.path("config/scout.conf"), lines.join("\n")).unwrap();
    let app = app(places(w.root.path()), Some(&start));
    let rt = app.headless_runtime(size, Env { system_dark: true, scale: 1.0 });
    let mut new = Window { rt, root: tempfile::tempdir().unwrap() };
    new.settle();
    new.wait(0.5);
    let (old, new) = (drawn(w), drawn(&new));
    assert!(!new.is_empty(), "{when}: {}", file.display());
    let differs = old.iter().zip(&new).find(|(a, b)| a != b);
    assert!(old == new, "{when}, {}: {} and {} elements, first {differs:?}", file.display(), old.len(), new.len());
    assert_eq!(region_warnings(), Vec::<String>::new(), "{when}");
}

/// The first line of text that is wholly in sight, and how far its top is from the top of the pane.
fn first_line(w: &Window) -> (String, f32) {
    let [_, top, ..] = w.rect("preview").unwrap();
    let texts = w.texts_in("preview").into_iter();
    let words = texts.filter(|(text, at)| at[1] >= top - 0.5 && text.parse::<usize>().is_err());
    let (text, at) = words.min_by(|a, b| a.1[1].total_cmp(&b.1[1])).expect("some text");
    (text, at[1] - top)
}

fn send(w: &mut Window, keys: &str) {
    keys.chars().map(plain).for_each(|(key, mods)| w.rt.key(KeyEvent { key, mods }));
}

fn memo_versions(w: &Window) -> Vec<u64> {
    let inside = w.rt.elements().into_iter().filter(|e| e.path.contains("/preview-pane"));
    inside.filter_map(|e| Some(e.memo?.1)).collect()
}

#[test]
fn a_move_leaves_the_text_as_it_was_built() {
    let mut w = checked(files(), "home/a-long.txt");
    let before = memo_versions(&w);
    assert!(!before.is_empty(), "it can be used again");
    // The next preview isn't there before its time.
    send(&mut w, "j");
    w.rt.frame(0.001);
    assert_eq!(w.under_cursor(), "b-code.rs");
    assert_eq!(memo_versions(&w), before);
    w.settle();
    assert_ne!(memo_versions(&w), before);
}

#[test]
fn every_file_looks_as_in_a_new_window() {
    let mut w = checked(files(), "home/a-long.txt");
    assert_as_new(&w, &[], SIZE, "at first");
    for keys in ["j", "j", "j", "j", "j", "j", "j", "j", "k", "k", "k", "k", "k", "k", "k", "k", "G", "gg", "3j", "2j", "2k"] {
        w.keys(keys);
        w.wait(0.5);
        assert_as_new(&w, &[], SIZE, keys);
    }
}

#[test]
fn what_changes_the_look_of_a_text_reaches_it() {
    let mut w = checked(files(), "home/b-code.rs");
    let mut said: Vec<&str> = Vec::new();
    for line in ["set theme light", "set theme dark", "set line-numbers false", "set line-numbers true"] {
        w.run(line);
        w.wait(0.5);
        said.push(line);
        assert_as_new(&w, &said, SIZE, line);
    }
    // The size of the text is remembered, so the new window has it too.
    for line in ["zoom-in", "zoom-in", "zoom-out", "zoom-reset"] {
        w.run(line);
        w.wait(0.5);
        assert_as_new(&w, &said, SIZE, line);
    }
    for size in [(900.0, 500.0), (1500.0, 900.0), SIZE] {
        w.resize(size.0, size.1);
        w.wait(0.5);
        assert_as_new(&w, &said, size, &format!("{size:?}"));
    }
    // The shelf takes some of its height, and gives it back.
    let whole = w.rect("preview").unwrap();
    w.press(Key::Enter, ALT);
    w.wait(0.5);
    assert!(w.rect("shelf").is_some() && w.rect("preview").unwrap()[3] < whole[3]);
    w.keys("j");
    assert!(w.texts_in("shelf").iter().any(|(text, _)| text == "c-short.txt"), "{:?}", w.texts_in("shelf"));
    w.keys("k");
    assert!(w.texts_in("shelf").iter().any(|(text, _)| text == "b-code.rs"));
    w.press(Key::Enter, ALT);
    w.wait(0.5);
    assert_as_new(&w, &said, SIZE, "without the shelf");
}

/// Stylix can change any color and leave the background.
#[test]
fn a_text_takes_new_colors_on_the_same_background() {
    let mut w = checked(files(), "home/b-code.rs");
    w.run("set theme auto");
    let scheme = |text: &str| {
        let rest = (2..16).filter(|i| *i != 5).map(|i| format!(r##""base{i:02X}": "8090a0""##));
        let given = [("00", "101418"), ("01", "181825"), ("05", text)];
        let given = given.iter().map(|(name, color)| format!(r#""base{name}": "{color}""#));
        format!("{{{}}}", rest.chain(given).collect::<Vec<_>>().join(", "))
    };
    for text in ["cdd6f4", "ffffff"] {
        let next = w.path("config/palette.json.new");
        fs::write(&next, scheme(text)).unwrap();
        fs::rename(&next, w.path("config/palette.json")).unwrap();
        let palette = scout_core::theme::Palette::from_base16(&scheme(text), "").unwrap();
        w.until("the new colors are read", |w| w.rt.state.look.palette().text == palette.text);
        w.wait(0.5);
        let wanted = scout_app::look::color(palette.text);
        let found =
            w.rt.elements().into_iter().find(|e| e.path.contains("/preview/") && e.text.as_deref() == Some("fn main() {"));
        assert_eq!(found.and_then(|e| e.text_color), Some(wanted), "{text}");
    }
}

/// Scrolls the text in the window, with the pointer at this place.
type Scroll = fn(&mut Window, f32, f32);

/// Neither a flick, a wheel, keys nor a picture in between may leave the next text anywhere but at its start.
#[test]
fn the_next_text_starts_at_its_top_in_every_frame() {
    let mut w = checked(files(), "home/a-long.txt");
    let [x, y, width, height] = w.rect("preview").unwrap();
    let (x, y) = (x + width / 2.0, y + height / 2.0);
    let start = first_line(&w);
    assert_eq!(start.0, "long 0");
    let away: [(&str, Scroll); 4] = [
        ("J", |w, _, _| w.keys("5J")),
        ("a flick", |w, x, y| {
            // Still on its way when the key comes.
            for _ in 0..6 {
                w.rt.wheel(x, y, -90.0);
                w.frame();
            }
        }),
        ("the wheel", |w, x, y| {
            for _ in 0..5 {
                w.rt.wheel_event(WheelEvent::new(0.0, -120.0).at(x, y).ticks(Some(-1.0)).ticks_x(Some(0.0)));
                w.frame();
            }
        }),
        ("the end", |w, _, _| w.keys("999J")),
    ];
    for (how, scroll) in away {
        for (next, back, first) in
            [("j", "k", "// first"), ("7j", "7k", "last 0"), ("3j", "3k", "wide 0"), ("5j2j", "7k", "last 0")]
        {
            scroll(&mut w, x, y);
            assert_ne!(first_line(&w).0, "long 0", "{how} scrolls");
            send(&mut w, next);
            let mut frames = 0;
            while !w.rt.state.is_idle() || frames < 25 {
                w.frame();
                std::thread::sleep(std::time::Duration::from_millis(1));
                frames += 1;
                let line = first_line(&w);
                if !line.0.starts_with("long ") {
                    assert!(line.0.starts_with(first) && line.1 == start.1, "{how}, then {next}: {line:?} in frame {frames}");
                }
            }
            assert!(first_line(&w).0.starts_with(first), "{how}, then {next}");
            w.keys(back);
            w.wait(0.3);
            assert_eq!(first_line(&w), start, "{how}, then {next} and {back}");
        }
    }
    // Something else was shown in between.
    for between in ["5j", "6j", "k"] {
        w.keys("5J");
        w.keys(between);
        w.keys("ggj");
        w.wait(0.3);
        assert_eq!(first_line(&w), start, "after {between}");
    }
}

/// Keys count on where the text is scrolled to and how much of it shows, which the last text knew.
#[test]
fn keys_scroll_the_next_text_by_its_own_length() {
    let mut w = checked(files(), "home/a-long.txt");
    let last_shown = |w: &Window| {
        let [_, top, _, height] = w.rect("preview").unwrap();
        let words = w
            .texts_in("preview")
            .into_iter()
            .filter(|(text, at)| at[1] + at[3] <= top + height + 0.5 && text.parse::<usize>().is_err());
        words.max_by(|a, b| a.1[1].total_cmp(&b.1[1])).map(|(text, _)| text)
    };
    for (there, end) in [("", "long 299"), ("7j", "last 249"), ("7k", "long 299")] {
        w.keys(there);
        w.keys("999J");
        assert_eq!(last_shown(&w).as_deref(), Some(end), "{there}");
    }
    w.keys("7j");
    w.keys("J");
    assert_eq!(first_line(&w).0, "last 10");
    w.keys("K");
    assert_eq!(first_line(&w).0, "last 0");
    // A text that fits doesn't move.
    w.keys("5k");
    assert_eq!(w.under_cursor(), "c-short.txt");
    w.keys("J");
    assert_eq!(first_line(&w).0, "short 0");
}

#[test]
fn a_text_that_changed_shows_what_is_new_where_it_was() {
    let mut w = checked(files(), "home/a-long.txt");
    w.keys("2J");
    assert_eq!(first_line(&w).0, "long 20");
    // As long as before, and once more within the same second.
    for name in ["gone", "back"] {
        fs::write(w.path("home/a-long.txt"), lines(name, 300)).unwrap();
        w.until("the new text shows", |w| first_line(w).0 == format!("{name} 20"));
    }
    fs::write(w.path("home/a-long.txt"), lines("less", 4)).unwrap();
    w.until("the new text shows", |w| w.texts_in("preview").iter().any(|(text, _)| text == "less 3"));
    w.wait(0.5);
    assert_eq!(first_line(&w).0, "less 0");
    assert_as_new(&w, &[], SIZE, "shorter");
}

#[test]
fn line_numbers_stay_when_the_text_goes_sideways() {
    for (file, first) in [("d-wide.txt", "wide 0"), ("e-endless.txt", "0123456789")] {
        let mut w = checked(files(), &format!("home/{file}"));
        let [left, top, width, _] = w.rect("preview").unwrap();
        let number = |w: &Window| w.texts_in("preview").into_iter().find(|(text, _)| text == "1").unwrap().1;
        let words = |w: &Window| w.texts_in("preview").into_iter().find(|(text, _)| text.starts_with(first)).unwrap().1;
        let (at, text) = (number(&w), words(&w));
        let at_pane = |event: WheelEvent| event.at(left + width / 2.0, top + 20.0);
        let sideways = |w: &mut Window, notches: f32| {
            let event = at_pane(WheelEvent::new(120.0 * notches, 0.0));
            w.rt.wheel_event(event.ticks(Some(0.0)).ticks_x(Some(notches)));
        };
        for (notches, times) in [(-1.0, 6), (1.0, 3), (-1.0, 2), (1.0, 9)] {
            for _ in 0..times {
                sideways(&mut w, notches);
                w.frame();
                assert_eq!(number(&w), at, "{file}: the number stays in every frame");
            }
        }
        assert_eq!(words(&w), text, "{file}: back at the start");
        // Fingers on a touchpad, there and back.
        for (points, times) in [(-7.0, 12), (9.0, 30)] {
            for i in 0..times {
                w.rt.wheel_event(at_pane(WheelEvent::new(points, 0.0)));
                w.frame();
                assert_eq!(number(&w), at, "{file}: the number stays under fingers, step {i} of {points}");
            }
            assert_eq!(words(&w)[0] < text[0], points < 0.0, "{file}: {:?}", words(&w));
            for _ in 0..60 {
                w.frame();
                assert_eq!(number(&w), at, "{file}: the number stays while the text comes to rest");
            }
        }
        assert_eq!(words(&w), text, "{file}: back at the start");
        sideways(&mut w, -1.0);
        w.frame();
        let moved = words(&w);
        assert!(moved[0] < text[0], "{file}: the text goes under the numbers: {moved:?}");
        let covers = |e: &ElementInfo| {
            e.fill == scout_app::look::color(w.rt.state.look.palette().base) && e.rect[0] <= left && e.rect[1] == at[1].floor()
                || e.path.contains("/lines/0/") && e.fill.a == 1.0
        };
        assert!(w.rt.elements().iter().any(covers), "{file}: the numbers hide what is under them");
        // The next text is back at its start, also sideways.
        w.keys("j");
        w.keys("k");
        w.wait(0.3);
        assert_eq!((number(&w), words(&w)), (at, text), "{file} after another file");
        assert_as_new(&w, &[], SIZE, file);
    }
}

#[test]
fn animations_and_texts_replace_each_other() {
    /// Two 8×8 frames, red then blue, 50 ms each, looping.
    const GIF: &[u8] = b"\x47\x49\x46\x38\x39\x61\x08\x00\x08\x00\xf0\x00\x00\xff\x00\x00\x00\x00\x00\x21\xff\x0b\x4e\x45\x54\x53\x43\x41\x50\x45\x32\x2e\x30\x03\x01\x00\x00\x00\x21\xf9\x04\x00\x05\x00\x00\x00\x2c\x00\x00\x00\x00\x08\x00\x08\x00\x00\x02\x07\x84\x8f\xa9\xcb\xed\x5d\x00\x00\x21\xf9\x04\x00\x05\x00\x00\x00\x2c\x00\x00\x00\x00\x08\x00\x08\x00\x80\x00\x00\xff\x00\x00\x00\x02\x07\x84\x8f\xa9\xcb\xed\x5d\x00\x00\x3b";
    let root = root();
    fs::write(root.path().join("home/a.txt"), lines("text", 100)).unwrap();
    fs::write(root.path().join("home/b.gif"), GIF).unwrap();
    let mut w = checked(root, "home/a.txt");
    for _ in 0..2 {
        w.keys("j");
        let pixel = |w: &Window| match &w.rt.state.preview.shown {
            Shown::Image(image) => image.pixels.as_ref().and_then(|p| p.to_rgba()).map(|(_, _, rgba)| rgba[0]),
            _ => None,
        };
        for red in [255, 0, 255, 0] {
            w.wait_for("the next frame", |w| pixel(w) == Some(red));
        }
        assert!(w.rect("preview-image").is_some() && first_line_is_gone(&w));
        w.keys("k");
        assert_eq!(first_line(&w).0, "text 0");
        assert!(w.rect("preview-image").is_none());
    }
}

fn first_line_is_gone(w: &Window) -> bool {
    !w.texts_in("preview").iter().any(|(text, _)| text.starts_with("text "))
}

/// What fits can't go sideways, so nothing there needs to stick.
#[test]
fn a_text_that_fits_stays_as_it_was_built_when_scrolled_sideways() {
    let mut w = checked(files(), "home/a-long.txt");
    let [left, top, width, _] = w.rect("preview").unwrap();
    let (before, first) = (memo_versions(&w), first_line(&w));
    for (dx, ticks) in [(-120.0, Some(-1.0)), (-9.0, None)] {
        for _ in 0..4 {
            let event = WheelEvent::new(dx, 0.0).at(left + width / 2.0, top + 20.0);
            w.rt.wheel_event(event.ticks(ticks.map(|_| 0.0)).ticks_x(ticks));
            w.frame();
            assert_eq!((memo_versions(&w), first_line(&w)), (before.clone(), first.clone()));
        }
    }
}
