mod common;

use std::fs;

use common::{Window, root};
use rune::{Key, Mods};

fn tree() -> tempfile::TempDir {
    let root = root();
    let home = root.path().join("home");
    fs::create_dir_all(home.join("alpha/deep")).unwrap();
    fs::create_dir(home.join("beta")).unwrap();
    fs::write(home.join("alpha/one.txt"), "1").unwrap();
    fs::write(home.join("alpha/two.txt"), "22").unwrap();
    fs::write(home.join("file.txt"), "x").unwrap();
    fs::write(home.join(".hidden"), "x").unwrap();
    root
}

#[test]
fn moving_entering_and_leaving() {
    let mut w = Window::open(tree(), "home");
    assert_eq!(w.names(), ["alpha", "beta", "file.txt"]);
    assert_eq!(w.under_cursor(), "alpha");
    assert_eq!(w.rt.state.inside.len(), 3);
    w.keys("jj");
    assert_eq!(w.under_cursor(), "file.txt");
    w.keys("kkl");
    assert_eq!((w.rt.state.current.path.clone(), w.under_cursor()), (w.path("home/alpha"), "deep".into()));
    assert_eq!(w.rt.state.parent.at_cursor().unwrap().name, "alpha");
    w.keys("jj");
    w.keys("hjl");
    assert_eq!(w.rt.state.current.path, w.path("home/beta"));
    w.keys("hkl");
    assert_eq!(w.under_cursor(), "two.txt", "a folder remembers its cursor");
}

#[test]
fn history_and_jumps() {
    let mut w = Window::open(tree(), "home/alpha/deep");
    w.keys("gh");
    assert_eq!(w.rt.state.current.path, w.path("home"));
    w.keys("H");
    assert_eq!(w.rt.state.current.path, w.path("home/alpha/deep"));
    w.keys("L");
    assert_eq!(w.rt.state.current.path, w.path("home"));
    w.keys("G");
    assert_eq!(w.under_cursor(), "file.txt");
    w.keys("gg");
    assert_eq!(w.under_cursor(), "alpha");
    w.keys("2j");
    assert_eq!(w.under_cursor(), "file.txt");
}

#[test]
fn hidden_files_sorting_and_marks() {
    let mut w = Window::open(tree(), "home");
    w.press(Key::Command('h'), Mods { ctrl: true, cmd: true, ..Mods::NONE });
    assert_eq!(w.names(), ["alpha", "beta", ".hidden", "file.txt"]);
    w.keys("zhsr");
    assert_eq!(w.names(), ["beta", "alpha", "file.txt"]);
    w.keys("sr*");
    assert_eq!(w.rt.state.marks.len(), 3);
    w.press(Key::Escape, Mods::NONE);
    assert!(w.rt.state.marks.is_empty());
    w.keys("gg ");
    assert_eq!((w.rt.state.marks.len(), w.under_cursor()), (1, "beta".into()));
}

#[test]
fn a_file_as_the_start_is_selected_and_changes_are_noticed() {
    let mut w = Window::open(tree(), "home/alpha/two.txt");
    assert_eq!((w.rt.state.current.path.clone(), w.under_cursor()), (w.path("home/alpha"), "two.txt".into()));
    fs::write(w.path("home/alpha/aaa"), "").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while w.names().len() < 4 {
        assert!(std::time::Instant::now() < deadline, "the new file never showed");
        std::thread::sleep(std::time::Duration::from_millis(5));
        w.frame();
    }
    assert_eq!(w.under_cursor(), "two.txt", "the cursor stays on its file");
}

#[test]
fn a_held_key_scrolls_with_context() {
    let root = root();
    for i in 0..500 {
        fs::write(root.path().join(format!("home/{i:03}")), "").unwrap();
    }
    let mut w = Window::open(root, "home");
    w.keys(&"j".repeat(100));
    assert_eq!(w.under_cursor(), "100");
    let row = w.rt.state.look.row_height();
    let view = &w.rt.state.current.viewport;
    let below = view.offset.get() + view.height.get() - 101.0 * row;
    assert!((below - 3.0 * row).abs() < 1.0, "three rows of context below, got {below}");
}

#[test]
fn a_missing_folder_says_so() {
    let mut w = Window::open(tree(), "home/nope");
    assert_eq!(w.rt.state.current.path, w.path("home"));
    assert_eq!(w.message(), format!("could not open {}", w.path("home/nope").display()));
    w.frame();
}

#[test]
fn a_listing_that_says_nothing_new_changes_nothing() {
    let mut w = Window::open(tree(), "home");
    let before = w.rt.state.current.version;
    let until = std::time::Instant::now() + std::time::Duration::from_millis(400);
    while std::time::Instant::now() < until {
        w.frame();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(w.rt.state.current.version, before);
}

#[test]
fn bindings_from_the_config_are_the_users_own() {
    let root = tree();
    fs::write(root.path().join("config/scout.conf"), "map gw cd ~/alpha\n").unwrap();
    let mut w = Window::open(root, "home");
    let binding = w.rt.state.keys.binding("gw").unwrap();
    assert_eq!((binding.description.as_str(), binding.from_config), ("cd ~/alpha", true));
    w.keys("gw");
    assert_eq!(w.rt.state.current.path, w.path("home/alpha"));
}

/// As other programs give them.
#[test]
fn addresses_and_the_home_folder_work_as_the_start() {
    let root = tree();
    let url = scout_core::clipboard::file_url(&root.path().join("home/alpha/two.txt"));
    let mut w = Window::open_at(root, Some(url.as_ref()));
    assert_eq!((w.rt.state.current.path.clone(), w.under_cursor()), (w.path("home/alpha"), "two.txt".into()));
    w = Window::open_at(w.root, Some("~/beta".as_ref()));
    assert_eq!(w.rt.state.current.path, w.path("home/beta"));
}

#[test]
fn a_folder_comes_back_scrolled_to_its_cursor_and_no_further() {
    let root = root();
    fs::create_dir(root.path().join("home/empty")).unwrap();
    fs::create_dir(root.path().join("home/many")).unwrap();
    for i in 0..500 {
        fs::write(root.path().join(format!("home/many/{i:03}")), "").unwrap();
    }
    let mut w = Window::open(root, "home/many");
    w.keys("G200k");
    let from_below = w.rt.state.current.viewport.offset.get();
    w.keys("gg299j");
    let from_above = w.rt.state.current.viewport.offset.get();
    assert_eq!((w.under_cursor(), from_below > from_above), ("299".into(), true));
    w.keys("G200k");
    w.run("cd ~/empty");
    w.keys("H");
    assert_eq!((w.under_cursor(), w.rt.state.current.viewport.offset.get()), ("299".into(), from_above));
}

#[test]
fn the_header_shortens_home() {
    let mut w = Window::open(tree(), "home/alpha/deep");
    let folder = |w: &Window| w.texts_in("path")[0].0.clone();
    assert_eq!(folder(&w), "~/alpha/deep/");
    w.keys("gh");
    assert_eq!(folder(&w), "~/");
    w.keys("h");
    assert_eq!(folder(&w), format!("{}/", w.root.path().display()));
}
