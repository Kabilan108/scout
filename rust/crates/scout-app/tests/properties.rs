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

#[test]
fn sizes_never_come_from_other_targets_with_the_same_title() {
    let root = tree();
    let home = root.path().join("home");
    for (project, size) in [("a", 111), ("b", 222)] {
        fs::create_dir_all(home.join(project).join("src")).unwrap();
        fs::write(home.join(project).join("src/file"), vec![0; size]).unwrap();
    }
    for (name, size) in [("1", 10), ("2", 20), ("3", 300)] {
        fs::write(home.join(name), vec![0; size]).unwrap();
    }
    // Each folder has to be opened: enough to count that a size carried over stays on screen for some frames.
    for i in 0..8000 {
        fs::create_dir_all(home.join(format!("b/src/{i}/{i}/{i}"))).unwrap();
    }
    let mut w = Window::open(root, "home/a");
    w.press(Key::Enter, ALT);
    w.wait_for("the first", |w| value(w, "Total size").contains("(111 bytes)"));
    let place = w.path("home/b");
    w.rt.update(move |s, tx| {
        s.cd(&place, None, true, tx);
    });
    let watch = |w: &mut Window, wrong: &str, right: &str, moved: &dyn Fn(&Window) -> bool| {
        w.wait_for(right, |w| {
            assert!(!moved(w) || !value(w, "Total size").contains(wrong), "the size of what was described before");
            value(w, "Total size").contains(right)
        });
    };
    watch(&mut w, "(111 bytes)", "(222 bytes)", &|w| value(w, "Where") == "~/b");

    w.go("home/1");
    w.keys("  ");
    w.wait_for("two marks", |w| value(w, "Total size").contains("(30 bytes)"));
    let marks = ["home/3", "home/b/src"].map(|name| w.path(name));
    w.rt.update(move |s, _| s.marks.set(marks));
    watch(&mut w, "(30 bytes)", "(522 bytes)", &|w| value(w, "Where") == "2 folders");
}

#[test]
fn reload_counts_again_and_keeps_the_last_total_meanwhile() {
    let mut w = Window::open(tree(), "home");
    w.press(Key::Enter, ALT);
    w.wait_for("the total", |w| value(w, "Total size").contains("(12 bytes)"));
    // Nothing in the listing of home changes with this.
    fs::write(w.path("home/alpha/one.txt"), "1234567890").unwrap();
    w.run_now("reload");
    w.wait_for("the new total", |w| {
        let size = value(w, "Total size");
        assert!(size.contains("(12 bytes)") || size.contains("(17 bytes)"), "{size}");
        size.contains("(17 bytes)")
    });
}

#[test]
fn leaving_a_folder_stops_counting_it() {
    let mut w = Window::open(tree(), "home");
    w.run_now("properties");
    assert!(w.rt.state.shelf.is_working());
    let beta = w.path("home/beta");
    w.rt.update(move |s, tx| {
        s.cd(&beta, None, true, tx);
    });
    assert!(!w.rt.state.shelf.is_working());
    w.settle();
    w.wait_for("nothing there", |w| title(w) == "Nothing selected");
    // Back on the same folder it is counted after all.
    w.keys("hgg");
    w.wait_for("the total", |w| title(w) == "alpha" && value(w, "Total size").contains("(12 bytes)"));
}
