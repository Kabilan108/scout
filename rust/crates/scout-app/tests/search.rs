mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;

use common::{Window, plain, root};
use rune::{Key, Mods};

/// alpha, beta, file2.txt, file10.txt and notes.md, in this order.
fn window() -> Window {
    let root = root();
    let home = root.path().join("home");
    fs::create_dir(home.join("alpha")).unwrap();
    fs::create_dir(home.join("beta")).unwrap();
    for name in ["file2.txt", "file10.txt", "notes.md"] {
        fs::write(home.join(name), "").unwrap();
    }
    Window::open(root, "home")
}

fn info(w: &Window) -> Option<(String, bool)> {
    w.rt.state.prompt.as_ref().expect("no prompt is open").info.clone().map(|i| (i.text, i.failed))
}

fn says(text: &str) -> Option<(String, bool)> {
    Some((text.into(), text == "no matches"))
}

fn message(w: &Window) -> &str {
    w.rt.state.message.as_ref().map_or("", |m| &m.text)
}

const ENTER: (Key, Mods) = (Key::Enter, Mods::NONE);
const ESCAPE: (Key, Mods) = (Key::Escape, Mods::NONE);

#[test]
fn the_search_bar_counts_matches_and_takes_globs() {
    let mut w = window();
    w.keys("/");
    assert!(w.rect("prompt").unwrap()[1] < w.rect("status").unwrap()[1]);
    w.keys("file");
    assert_eq!((w.under_cursor(), info(&w)), ("file2.txt".into(), says("1 of 2")));
    assert!(w.shows("prompt", "1 of 2"));
    assert_eq!(w.rt.state.search.shown.pattern(), "file");
    // The count follows the cursor when a click moves it.
    let [x, y, width, _] = w.rect("current").unwrap();
    w.click(x + width / 2.0, y + 3.5 * w.rt.state.look.row_height());
    assert_eq!((w.under_cursor(), info(&w)), ("file10.txt".into(), says("2 of 2")));
    w.click(x + width / 2.0, y + 2.5 * w.rt.state.look.row_height());
    w.press(Key::Enter, Mods::NONE);
    w.keys("n");
    assert_eq!((w.under_cursor(), message(&w)), ("file10.txt".into(), "/file  2 of 2"));
    w.keys("n");
    assert_eq!(w.under_cursor(), "file2.txt", "n goes around");
    w.keys("nN");
    assert_eq!(w.under_cursor(), "file2.txt");

    w.keys("/*.md");
    assert_eq!((w.under_cursor(), info(&w)), ("notes.md".into(), says("1 of 1")));
    w.press(Key::Escape, Mods::NONE);
    assert_eq!((w.under_cursor(), w.rt.state.search.shown.pattern()), ("file2.txt".into(), "file"));
    w.keys("/*.MD");
    assert_eq!((w.under_cursor(), info(&w)), ("file2.txt".into(), says("no matches")));
    w.burst(&[ESCAPE, ESCAPE]);
    assert!(w.rt.state.search.shown.is_empty());
    w.keys("n");
    assert_eq!(message(&w), "no search; use / to search");
}

#[test]
fn a_whole_search_fits_in_one_frame() {
    let mut w = window();
    let mut keys: Vec<_> = "/file".chars().map(plain).collect();
    keys.extend([ENTER, plain('n'), plain('j')]);
    w.burst(&keys);
    assert_eq!((w.under_cursor(), w.rt.state.search.text.as_str()), ("notes.md".into(), "file"));
}

#[test]
fn searching_backwards_turns_n_around() {
    let mut w = window();
    w.rt.update(|s, tx| {
        s.run_line("search-back", None, tx);
    });
    w.keys("file");
    assert_eq!((w.under_cursor(), info(&w)), ("file10.txt".into(), says("2 of 2")));
    w.press(Key::Enter, Mods::NONE);
    w.keys("n");
    assert_eq!(w.under_cursor(), "file2.txt");
}

#[test]
fn an_empty_search_keeps_the_last_one() {
    let mut w = window();
    w.keys("/zzz");
    w.press(Key::Enter, Mods::NONE);
    w.keys("n");
    assert_eq!(message(&w), "no match for zzz");
    w.keys("/");
    assert!(w.rt.state.search.shown.is_empty());
    w.press(Key::Enter, Mods::NONE);
    assert_eq!((w.rt.state.search.text.as_str(), w.rt.state.search.shown.pattern()), ("zzz", "zzz"));
}

#[test]
fn keys_typed_while_a_folder_opens_reach_its_search() {
    let mut w = window();
    fs::write(w.path("home/alpha/one"), "").unwrap();
    fs::write(w.path("home/alpha/two"), "").unwrap();
    w.burst(&[plain('l'), plain('/'), plain('t'), plain('w'), ENTER]);
    assert_eq!((w.under_cursor(), w.rt.state.search.text.as_str()), ("two".into(), "tw"));
}

#[test]
fn the_filter_takes_globs() {
    let mut w = window();
    w.keys("f*.txt");
    assert_eq!((w.names().len(), info(&w)), (2, says("2 matches")));
    w.press(Key::Enter, Mods::NONE);
    assert_eq!(w.rt.state.current.filter(), "*.txt");
    // It opens with the filter that is set.
    w.keys("f");
    assert_eq!(w.typed(), "*.txt");
    w.press(Key::Enter, Mods::NONE);
    w.press(Key::Escape, Mods::NONE);
    assert_eq!((w.names().len(), message(&w)), (5, "filter cleared"));
    w.keys("ffile?.txt");
    assert_eq!((w.names(), w.under_cursor(), info(&w)), (vec!["file2.txt".into()], "file2.txt".into(), says("1 match")));
    w.keys("x");
    assert_eq!((w.names().len(), info(&w)), (0, says("no matches")));
    w.press(Key::Escape, Mods::NONE);
    assert_eq!((w.names().len(), w.rt.state.current.filter()), (5, ""));
}

#[test]
fn an_empty_folder_has_nothing_to_find() {
    let root = root();
    let mut w = Window::open(root, "home");
    for open in ["/", "f"] {
        w.keys(open);
        w.keys("x");
        assert_eq!(info(&w), says("no matches"));
        w.press(Key::Escape, Mods::NONE);
    }
    w.run("search-back");
    w.keys("x");
    assert_eq!(info(&w), says("no matches"));
    w.press(Key::Enter, Mods::NONE);
    for next in ["n", "N"] {
        w.keys(next);
        assert_eq!(message(&w), "no match for x");
    }
}

#[test]
fn names_that_are_not_utf8_are_found_and_filtered() {
    let root = root();
    let odd = OsStr::from_bytes(b"odd\xffname");
    fs::write(root.path().join("home/first"), "").unwrap();
    fs::write(root.path().join("home").join(odd), "").unwrap();
    let mut w = Window::open(root, "home");
    w.keys("/name");
    assert_eq!((w.rt.state.current.at_cursor().unwrap().name.as_os_str(), info(&w)), (odd, says("1 of 1")));
    w.press(Key::Enter, Mods::NONE);
    w.keys("ggn");
    assert_eq!(w.rt.state.current.at_cursor().unwrap().name, odd);
    w.keys("f*d?name");
    assert_eq!((w.names().len(), info(&w)), (1, says("1 match")));
    w.press(Key::Escape, Mods::NONE);
    assert_eq!(w.names().len(), 2);
}
