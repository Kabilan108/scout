mod common;

use std::fs;

use common::{CTRL, Window, plain, root};
use rune::{Key, KeyEvent, Mods};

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

/// 500 files, with nothing left to load or to fade in.
fn long_folder() -> Window {
    let root = root();
    fs::create_dir(root.path().join("home/long")).unwrap();
    for i in 0..500 {
        fs::write(root.path().join(format!("home/long/{i:03}")), "").unwrap();
    }
    let mut w = Window::open(root, "home/long");
    w.rt.check_live_only(false);
    w.wait(1.0);
    w
}

/// How often the view was built and how often the window was laid out while `keys` came one per frame.
fn work_for(w: &mut Window, keys: &[(Key, Mods)]) -> (u64, u64) {
    let before = w.rt.stats;
    for (key, mods) in keys {
        w.rt.key(KeyEvent { key: key.clone(), mods: *mods });
        w.frame();
    }
    (w.rt.stats.rebuilds - before.rebuilds, w.rt.stats.commits - before.commits)
}

fn held(key: &(Key, Mods)) -> Vec<(Key, Mods)> {
    vec![key.clone(); 10]
}

const UP: (Key, Mods) = (Key::Up, Mods::NONE);
const DOWN: (Key, Mods) = (Key::Down, Mods::NONE);

/// Whether the row the cursor is on is wholly on screen.
fn cursor_shows(w: &Window) -> bool {
    let (_, y) = w.row_at(&w.under_cursor());
    let [_, top, _, height] = w.rect("current-column").unwrap();
    let half = w.rt.state.look.row_height() / 2.0;
    y - half >= top - 0.5 && y + half <= top + height + 0.5
}

#[test]
fn keys_at_the_edges_build_and_lay_out_nothing() {
    let mut w = long_folder();
    let page = |key| (key, Mods::NONE);
    for key in [plain('k'), UP, (Key::Command('u'), CTRL), page(Key::PageUp)] {
        assert_eq!(work_for(&mut w, &held(&key)), (0, 0), "{key:?} on the first row");
        assert!(w.shows("status", "1/500"));
    }
    w.keys("G");
    w.wait(1.0);
    for key in [plain('j'), DOWN, (Key::Command('d'), CTRL), page(Key::PageDown), plain('G')] {
        assert_eq!(work_for(&mut w, &held(&key)), (0, 0), "{key:?} on the last row");
        assert!(w.shows("status", "500/500"));
    }
    assert_eq!(work_for(&mut w, &[plain('k')]).0, 1);
    assert!(w.shows("status", "499/500"));
    assert_eq!(work_for(&mut w, &[plain('j'), plain('j'), plain('j')]).0, 1, "only the first one moves");
}

#[test]
fn without_rows_to_go_to_keys_build_nothing() {
    let root = tree();
    fs::create_dir(root.path().join("home/empty")).unwrap();
    let mut w = Window::open(root, "home/empty");
    w.rt.check_live_only(false);
    w.wait(1.0);
    for key in ['j', 'k', 'G'].map(plain) {
        assert_eq!(work_for(&mut w, &held(&key)), (0, 0), "{key:?} in an empty folder");
    }
    w.run("cd ~");
    w.run("filter file");
    w.wait(1.0);
    assert_eq!(w.names(), ["file.txt"]);
    for key in ['j', 'k'].map(plain) {
        assert_eq!(work_for(&mut w, &held(&key)), (0, 0), "{key:?} with one match");
    }
}

#[test]
fn keys_at_the_edges_bring_the_cursor_back_on_screen() {
    let mut w = long_folder();
    let [x, y, width, height] = w.rect("current").unwrap();
    let edges = [
        ("gg", -3000.0, vec![plain('k'), UP, (Key::Command('u'), CTRL), (Key::PageUp, Mods::NONE)]),
        ("G", 3000.0, vec![plain('j'), DOWN, (Key::Command('d'), CTRL), (Key::PageDown, Mods::NONE), plain('G')]),
    ];
    for (to_the_edge, away, keys) in edges {
        for key in keys {
            w.keys(to_the_edge);
            let (name, home) = (w.under_cursor(), w.rt.state.current.viewport.offset.get());
            w.rt.wheel(x + width / 2.0, y + height / 2.0, away);
            w.wait(1.0);
            assert!(!cursor_shows(&w), "the wheel left {name}");
            w.rt.key(KeyEvent { key: key.0.clone(), mods: key.1 });
            w.frame();
            assert!(cursor_shows(&w), "{key:?} shows {name} again");
            assert_eq!((w.under_cursor(), w.rt.state.current.viewport.offset.get()), (name, home));
        }
    }
}

#[test]
fn keys_in_one_batch_act_in_their_order() {
    let mut w = long_folder();
    w.burst(&[plain('k'), plain('j')]);
    assert_eq!(w.under_cursor(), "001", "nothing is above the first row, and then there is a step down");
    w.burst(&[plain('j'), plain('k'), plain('k'), plain('k'), plain('j'), plain('j')]);
    assert_eq!(w.under_cursor(), "002");
    w.burst(&[plain('G'), plain('j'), plain('k')]);
    assert_eq!(w.under_cursor(), "498");
    w.burst(&[plain('9'), plain('j'), plain('k'), plain('9'), plain('k')]);
    assert_eq!(w.under_cursor(), "489");
    w.burst(&[plain('j'), (Key::Command('d'), CTRL), plain('G'), plain('k')]);
    assert_eq!(w.under_cursor(), "498");
    w.rt.key(KeyEvent { key: Key::Text("k".into()), mods: Mods::NONE });
    w.rt.key(KeyEvent { key: Key::Command('d'), mods: CTRL });
    w.rt.key(KeyEvent { key: Key::Text("G".into()), mods: Mods::NONE });
    w.frame();
    assert!(w.shows("status", "500/500"), "a last key that changes nothing doesn't hide the ones before it");
    let [x, y, width, height] = w.rect("current").unwrap();
    w.rt.wheel(x + width / 2.0, y + height / 2.0, 3000.0);
    w.wait(1.0);
    assert!(!cursor_shows(&w));
    w.burst(&[plain('k'), plain('j')]);
    assert_eq!((w.under_cursor().as_str(), cursor_shows(&w)), ("499", true), "there and back is a move too");
}

#[test]
fn a_count_or_a_card_goes_with_a_key_that_moves_nothing() {
    let root = tree();
    fs::write(root.path().join("config/scout.conf"), "map gk up\nmap gj bottom\n").unwrap();
    let mut w = Window::open(root, "home");
    w.rt.check_live_only(false);
    w.keys("12");
    assert!(w.shows("status", "12"));
    w.keys("k");
    assert!(!w.shows("status", "12") && w.shows("status", "1/3"));
    w.keys("G");
    w.keys("3");
    w.press(Key::PageDown, Mods::NONE);
    assert!(!w.shows("status", "3") && w.shows("status", "3/3"));
    for (to_the_edge, key) in [("gg", "k"), ("G", "j")] {
        w.keys(to_the_edge);
        w.keys("g");
        w.wait(1.0);
        assert!(w.rect("which-key").is_some() && w.shows("status", "g"));
        w.keys(key);
        assert!(w.rect("which-key").is_none() && !w.shows("status", "g"), "{key}");
    }
}

#[test]
fn visual_mode_stays_as_it_is_at_an_edge() {
    let mut w = long_folder();
    w.keys("Gkv");
    w.keys("j");
    w.wait(1.0);
    assert!(w.shows("status", "2 marked") && w.shows("status", "VISUAL"));
    for key in [plain('j'), (Key::Command('d'), CTRL)] {
        assert_eq!(work_for(&mut w, &held(&key)), (0, 0), "{key:?}");
    }
    assert!(w.rt.state.is_visual() && w.rt.state.marks.len() == 2);
    w.keys("kk");
    assert!(w.shows("status", "2 marked"), "the range grows on the other side of its anchor");
    assert_eq!(w.under_cursor(), "497");
}
