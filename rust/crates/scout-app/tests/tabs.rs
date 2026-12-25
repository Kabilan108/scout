mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use common::{Window, places, root};
use rune::{Key, Mods};
use scout_core::state::{Session, StateFile};

fn tree() -> tempfile::TempDir {
    let root = root();
    let base = root.path().join("tree");
    fs::create_dir_all(base.join("alpha/inner")).unwrap();
    fs::create_dir(base.join("beta")).unwrap();
    for file in ["alpha/one.md", "alpha/two.md", "file10.txt", "file2.txt", "notes.md"] {
        fs::write(base.join(file), "x").unwrap();
    }
    root
}

fn here(w: &Window) -> PathBuf {
    w.rt.state.current.path.strip_prefix(w.root.path()).unwrap().to_owned()
}

fn state(w: &tempfile::TempDir) -> StateFile {
    StateFile { path: places(w.path()).state }
}

/// Closes the window as the window manager would, and gives back its folders.
fn close(mut w: Window) -> tempfile::TempDir {
    w.rt.update(|s, tx| s.on_close(tx));
    w.root
}

#[test]
fn the_strip_shows_even_one_tab_and_takes_clicks() {
    let mut w = Window::open(tree(), "tree");
    assert!(w.rect("tab-1").is_some() && w.rect("tab-2").is_none());
    let alpha = w.path("tree/alpha");
    w.run(&format!("new-tab {}", alpha.display()));
    let (first, second) = (w.rect("tab-1").unwrap(), w.rect("tab-2").unwrap());
    assert!(first[0] + first[2] < second[0]);
    assert_eq!(second[0] + second[2], 1200.0 - 8.0);
    assert_eq!(w.rt.state.tab_labels(), ["tree", "alpha"]);
    // A key sequence begun before the click is over.
    w.keys("g");
    w.click_in("tabs", "tab-1", Mods::NONE);
    assert_eq!((w.rt.state.tabs.active(), here(&w)), (0, "tree".into()));
    assert!(!w.rt.state.keys.is_pending());
    w.keys(" ");
    assert_eq!((w.rt.state.marks.len(), w.rt.state.tabs.active()), (1, 0), "the strip doesn't take the keys");
}

#[test]
fn tabs_keep_their_own_place() {
    let mut w = Window::open(tree(), "tree");
    w.keys("G");
    assert_eq!(w.under_cursor(), "notes.md");
    let alpha = w.path("tree/alpha");
    w.run(&format!("new-tab {}", alpha.display()));
    assert_eq!((w.rt.state.tabs.count(), w.rt.state.tabs.active(), here(&w)), (2, 1, "tree/alpha".into()));
    w.keys("gt");
    assert_eq!((here(&w), w.under_cursor()), ("tree".into(), "notes.md".into()));

    // A second tab in the same folder still restores its own cursor.
    w.keys("gn");
    assert_eq!((w.rt.state.tabs.count(), w.rt.state.tabs.active(), w.under_cursor()), (3, 1, "notes.md".into()));
    w.keys("gg");
    w.press(Key::Command('1'), Mods { alt: true, ..Mods::NONE });
    assert_eq!((w.rt.state.tabs.active(), w.under_cursor()), (0, "notes.md".into()));

    w.keys("q");
    assert_eq!((w.rt.state.tabs.count(), here(&w), w.under_cursor()), (2, "tree".into(), "alpha".into()));
    w.keys("uq");
    assert_eq!((w.rt.state.tabs.count(), w.rt.state.tabs.active(), w.under_cursor()), (3, 1, "notes.md".into()));
    w.keys("uq");
    assert_eq!(w.message(), "no closed tabs");
}

#[test]
fn each_tab_has_its_own_history() {
    let mut w = Window::open(tree(), "tree");
    w.keys("l");
    w.keys("gn");
    w.keys("H");
    assert_eq!(here(&w), PathBuf::from("tree/alpha"), "a new tab has no history");
    w.keys("h");
    w.keys("gt");
    w.keys("H");
    assert_eq!(here(&w), PathBuf::from("tree"));
    w.keys("L");
    assert_eq!(here(&w), PathBuf::from("tree/alpha"));
}

#[test]
fn keys_go_around_the_tabs_and_to_one_by_number() {
    let mut w = Window::open(tree(), "tree");
    w.keys("gn");
    w.keys("gn");
    let go = |w: &mut Window, keys: &str| {
        w.keys(keys);
        w.rt.state.tabs.active()
    };
    assert_eq!(go(&mut w, "gt"), 0);
    assert_eq!(go(&mut w, "gp"), 2);
    assert_eq!(go(&mut w, "2gt"), 1);
    assert_eq!(go(&mut w, "2gp"), 2);
    assert_eq!(go(&mut w, "9gt"), 2, "there is no ninth");
    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::NONE };
    w.press(Key::Tab, ctrl);
    assert_eq!(w.rt.state.tabs.active(), 0);
    w.press(Key::Tab, Mods { shift: true, ..ctrl });
    assert_eq!(w.rt.state.tabs.active(), 2);
    w.press(Key::Command('7'), Mods { alt: true, ..Mods::NONE });
    assert_eq!((w.message(), w.rt.state.tabs.active()), ("no tab 7", 2));
}

#[test]
fn a_tab_seen_before_shows_its_files_at_once() {
    let mut w = Window::open(tree(), "tree");
    w.keys("j");
    let alpha = w.path("tree/alpha");
    w.run(&format!("new-tab {}", alpha.display()));
    w.keys("G");
    // Another tab in the same folder must not take the first one's listing away.
    w.keys("gn");
    fs::write(w.path("tree/new"), "").unwrap();
    for (tab, folder, cursor, rows) in [("1", "tree", "beta", 5), ("2", "tree/alpha", "two.md", 3), ("1", "tree", "beta", 6)] {
        // No frame in between, so these are the first rows drawn.
        w.run_now(&format!("tab {tab}"));
        assert_eq!((here(&w), w.under_cursor(), w.names().len()), (folder.into(), cursor.into(), rows));
        assert_eq!(w.rt.state.parent.at_cursor().map(|e| e.path.clone()), Some(w.path(folder)));
        let listed = if folder == "tree" { 6 } else { 3 };
        w.until("the folder to be listed again", |w| w.rt.state.current.len() == listed);
        w.settle();
    }
}

#[test]
fn a_folder_that_is_gone_sends_its_tab_home() {
    let mut w = Window::open(tree(), "tree/beta");
    w.keys("gn");
    w.keys("h");
    fs::remove_dir(w.path("tree/beta")).unwrap();
    w.keys("gt");
    assert_eq!(here(&w), PathBuf::from("home"));
    assert!(w.message().starts_with("no such directory: "), "{}", w.message());

    // A tab that can't open its folder stays where it was opened from.
    w.keys("gt");
    assert_eq!(here(&w), PathBuf::from("tree"));
    let names = w.names();
    w.run("new-tab /nowhere/at/all");
    assert_eq!((w.rt.state.tabs.count(), here(&w), w.message()), (3, "tree".into(), "no such directory: /nowhere/at/all"));
    assert_eq!(w.names(), names);
}

#[test]
fn switching_clears_the_filter_and_a_new_tab_here_keeps_it() {
    let mut w = Window::open(tree(), "tree");
    w.run("filter file");
    w.keys("gn");
    assert_eq!(w.names(), ["file2.txt", "file10.txt"]);
    w.keys("gt");
    assert_eq!((w.rt.state.current.filter(), w.names().len()), ("", 5));
}

#[test]
fn the_last_tab_closes_the_window() {
    let mut w = Window::open(tree(), "tree");
    w.keys("gn");
    w.keys("q");
    assert!(w.rt.state.closing.is_none());
    w.keys("q");
    assert_eq!(w.rt.state.closing.as_deref(), Some("close-tab on the last tab (key q)"));
}

#[test]
fn tabs_are_restored_only_without_a_path() {
    let root = tree();
    let at = |folder: &str| root.path().join(folder);
    let (base, alpha, beta) = (at("tree"), at("tree/alpha"), at("tree/beta"));
    state(&root).set_session(&Session { tabs: vec![alpha.clone(), at("tree/gone"), beta.clone()], active: 2 }).unwrap();
    let mut w = Window::open_at(root, None);
    assert_eq!((w.rt.state.tabs.count(), w.rt.state.tabs.active()), (2, 1));
    assert_eq!(w.rt.state.current.path, beta);
    w.run("tab 1");
    assert_eq!(w.rt.state.current.path, alpha);
    w.run(&format!("new-tab {}", base.display()));
    assert_eq!(w.rt.state.tabs.active(), 1);
    let root = close(w);
    let saved = Session { tabs: vec![alpha.clone(), base, beta.clone()], active: 1 };
    assert_eq!(state(&root).session().as_ref(), Some(&saved));

    let mut w = Window::open_at(root, Some(&beta));
    assert_eq!((w.rt.state.tabs.count(), &w.rt.state.current.path), (1, &beta));
    // A file dialog leaves the saved tabs alone.
    w.rt.state.in_chooser = true;
    let root = close(w);
    assert_eq!(state(&root).session(), Some(saved));

    state(&root).set_session(&Session { tabs: vec![root.path().join("gone")], active: 0 }).unwrap();
    let w = Window::open_at(root, None);
    assert_eq!((w.rt.state.tabs.count(), here(&w)), (1, "home".into()));
}

#[test]
fn without_a_session_it_opens_where_it_was_started() {
    let w = Window::open_at(tree(), None);
    assert_eq!((w.rt.state.tabs.count(), here(&w)), (1, "home".into()));
}

#[test]
fn a_tab_whose_name_is_not_utf8_comes_back() {
    let root = tree();
    let odd = root.path().join(OsStr::from_bytes(b"tree/odd\xff"));
    fs::create_dir(&odd).unwrap();
    let w = Window::open_at(root, Some(&odd));
    assert_eq!(w.rt.state.tab_labels(), ["odd\u{fffd}"]);
    let w = Window::open_at(close(w), None);
    assert_eq!(w.rt.state.current.path, odd);
}

#[test]
fn more_tabs_than_fit_leave_room_for_the_path() {
    let root = tree();
    let long = "a folder with a name that is much too long for the strip";
    fs::create_dir(root.path().join("tree").join(long)).unwrap();
    let mut w = Window::open(root, &format!("tree/{long}"));
    let [_, _, width, _] = w.rect("tab-1").unwrap();
    let words: f32 = w.texts_in("tab-1").iter().map(|(_, rect)| rect[2]).sum();
    assert!(words < 165.0 && (width - words - 20.0).abs() < 1.0, "{width} for {words}");
    for _ in 0..12 {
        w.keys("gn");
    }
    let (path, strip, last) = (w.rect("path").unwrap(), w.rect("tabs").unwrap(), w.rect("tab-13").unwrap());
    assert!(path[2] >= 60.0 && path[0] + path[2] <= strip[0], "{path:?} {strip:?}");
    assert_eq!(last[0] + last[2], 1200.0 - 8.0, "the last tab is in view");
}

/// The bars have nothing in front of the strip, so it can be clicked while one is open.
#[test]
fn a_click_on_the_strip_takes_no_prompt_along() {
    let mut w = Window::open(tree(), "tree");
    w.run("new-tab alpha");
    assert_eq!(here(&w), PathBuf::from("tree/alpha"), "from the folder on screen");
    w.keys("a");
    w.keys("leaked.txt");
    w.click_in("tabs", "tab-1", Mods::NONE);
    assert!(w.rt.state.prompt.is_none());
    w.press(Key::Enter, Mods::NONE);
    assert!(!w.path("tree/leaked.txt").exists() && !w.path("tree/alpha/leaked.txt").exists());
}

#[test]
fn a_click_on_the_tab_on_screen_changes_nothing() {
    let mut w = Window::open(tree(), "tree");
    w.keys("fmd");
    w.press(Key::Enter, Mods::NONE);
    w.keys("v");
    w.click_in("tabs", "tab-1", Mods::NONE);
    assert_eq!((w.names(), w.rt.state.is_visual()), (vec!["notes.md".into()], true));
}

#[test]
fn a_second_tab_on_the_same_folder_is_up_to_date() {
    let mut w = Window::open(tree(), "tree/alpha");
    w.run("new-tab");
    let asked = w.rt.state.current.asked;
    w.keys("gt");
    assert!(w.rt.state.current.asked > asked, "it lists the folder again");
}
