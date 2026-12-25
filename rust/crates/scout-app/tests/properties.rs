//! The properties shelf, as the user sees it.

mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;

use common::{Window, root};
use rune::{Key, Mods};

const ALT: Mods = Mods { alt: true, ..Mods::NONE };

fn tree() -> tempfile::TempDir {
    let root = root();
    let home = root.path().join("home");
    fs::create_dir_all(home.join("alpha/deep")).unwrap();
    fs::create_dir(home.join("beta")).unwrap();
    fs::write(home.join("alpha/one.txt"), "12345").unwrap();
    fs::write(home.join("alpha/deep/two.txt"), "1234567").unwrap();
    fs::write(home.join("notes.md"), "# Notes and nothing\n").unwrap();
    root
}

/// The value next to a label, read off the screen.
fn value(w: &Window, label: &str) -> String {
    let texts = w.texts_in("shelf");
    let Some((_, at)) = texts.iter().find(|(t, _)| t == label) else { return String::new() };
    texts.iter().find(|(t, v)| v[1] == at[1] && t != label).map(|(t, _)| t.clone()).unwrap_or_default()
}

fn title(w: &Window) -> String {
    w.texts_in("shelf").first().map(|(t, _)| t.clone()).unwrap_or_default()
}

#[test]
fn properties_shelf_follows_the_cursor() {
    let mut w = Window::open(tree(), "home");
    let height = |w: &Window| w.rect("preview").unwrap()[3];
    let full = height(&w);
    w.press(Key::Enter, ALT);
    w.wait_for("the total", |w| value(w, "Total size").contains("(12 bytes)"));
    let (preview, shelf) = (w.rect("preview").unwrap(), w.rect("shelf").unwrap());
    assert!(height(&w) < full, "the preview gives up the room");
    assert!((preview[1] + preview[3] - shelf[1]).abs() < 0.5, "rather than being covered");
    assert_eq!((title(&w), value(&w, "Contains")), ("alpha".into(), "2 items".into()));

    w.keys("G");
    w.wait_for("the file", |w| title(w) == "notes.md");
    assert!(value(&w, "Size").ends_with("(20 bytes)"), "{}", value(&w, "Size"));
    assert!(value(&w, "Access").starts_with("-rw"), "{}", value(&w, "Access"));
    assert_eq!(value(&w, "Where"), "~");
    fs::write(w.path("home/notes.md"), "# Notes, and now longer\n").unwrap();
    w.run("reload");
    w.wait_for("the new size", |w| value(w, "Size").ends_with("(24 bytes)"));

    // One mark elsewhere doesn't pull the shelf away from the cursor. Several marks get a summary.
    w.keys(" gg");
    w.wait_for("the cursor's", |w| title(w) == "alpha");
    w.keys(" ");
    w.wait_for("both", |w| title(w) == "2 items" && value(w, "Total size").ends_with("(36 bytes)"));
    assert_eq!(value(&w, "Where"), "~");
    w.keys("j");
    assert_eq!(title(&w), "2 items");
    w.press(Key::Escape, Mods::NONE);
    w.wait_for("the cursor's again", |w| title(w) == "notes.md");
    w.press(Key::Enter, ALT);
    assert_eq!((w.rect("shelf"), height(&w)), (None, full));

    // Esc closes it once nothing else is left to clear.
    w.press(Key::Enter, ALT);
    w.wait_for("it opens", |w| w.rect("shelf").is_some());
    w.press(Key::Escape, Mods::NONE);
    assert_eq!(w.rect("shelf"), None);
    w.go("home/beta");
    w.press(Key::Enter, ALT);
    assert_eq!(title(&w), "Nothing selected");
}

#[test]
fn the_shelf_stays_without_the_preview() {
    let mut w = Window::open(tree(), "home");
    w.press(Key::Enter, ALT);
    w.wait_for("it opens", |w| title(w) == "alpha");
    w.run("set preview false");
    assert_eq!(w.rect("preview"), None);
    w.keys("G");
    w.wait_for("it follows", |w| title(w) == "notes.md");
    let shelf = w.rect("shelf").unwrap();
    assert!(shelf[1] > 360.0, "at the bottom: {shelf:?}");
}

#[test]
fn links_and_odd_names_are_described() {
    let root = tree();
    let odd = OsStr::from_bytes(b"\xff.txt");
    fs::write(root.path().join("home/beta").join(odd), "abc").unwrap();
    std::os::unix::fs::symlink("../notes.md", root.path().join("home/beta/link")).unwrap();
    let mut w = Window::open(root, "home/beta");
    w.press(Key::Enter, ALT);
    w.wait_for("the link", |w| value(w, "Link target") == "../notes.md");
    let meta = w.texts_in("shelf").into_iter().find(|(t, _)| t.starts_with("link to ")).expect("what it links to");
    assert!(meta.0.len() > "link to ".len());
    w.keys("j");
    w.wait_for("the odd name", |w| title(w) == "\u{fffd}.txt" && value(w, "Size").ends_with("(3 bytes)"));
}
