//! scout.conf, `set`, zoom and colors.

mod common;

use std::fs;

use common::{CTRL, Window, root};
use rune::{Key, Mods};
use scout_core::state::StateFile;
use scout_core::theme::Palette;

const STYLIX: &str = r#"{
    "base00": "101418", "base01": "181825", "base02": "313244", "base03": "45475a",
    "base04": "585b70", "base05": "cdd6f4", "base06": "f5e0dc", "base07": "b4befe",
    "base08": "f38ba8", "base09": "fab387", "base0A": "f9e2af", "base0B": "a6e3a1",
    "base0C": "94e2d5", "base0D": "89b4fa", "base0E": "cba6f7", "base0F": "f2cdcd"}"#;

fn configured(text: &str) -> tempfile::TempDir {
    let root = root();
    fs::write(root.path().join("config/scout.conf"), text).unwrap();
    root
}

#[test]
fn the_theme_follows_set_and_stylix() {
    let mut w = Window::open(root(), "home");
    let palette = |w: &Window| w.rt.state.look.palette().clone();
    w.run("set theme light");
    assert_eq!(palette(&w), Palette::latte());
    w.run("set theme dark");
    assert_eq!(palette(&w), Palette::mocha());

    w.run("set theme auto");
    let next = w.path("config/palette.json.new");
    fs::write(&next, STYLIX).unwrap();
    fs::rename(&next, w.path("config/palette.json")).unwrap();
    let stylix = Palette::from_base16(STYLIX, "").unwrap();
    w.until("the new colors show", |w| w.rt.state.look.palette().base == stylix.base);
    fs::remove_file(w.path("config/palette.json")).unwrap();
    w.until("the default is back", |w| *w.rt.state.look.palette() == Palette::mocha());
}

#[test]
fn a_filter_keeps_the_remembered_cursor() {
    let root = root();
    for name in ["file2.txt", "file10.txt", "notes.md"] {
        fs::write(root.path().join("home").join(name), "").unwrap();
    }
    let mut w = Window::open(root, "home");
    w.keys("G");
    assert_eq!(w.under_cursor(), "notes.md");
    w.keys("zffile");
    w.press(Key::Enter, Mods::NONE);
    assert_eq!(w.names(), ["file2.txt", "file10.txt"]);
    w.press(Key::Escape, Mods::NONE);
    assert_eq!((w.names().len(), w.under_cursor()), (3, "notes.md".into()));
}

#[test]
fn zoom_is_remembered_and_reset() {
    let mut w = Window::open(configured("set font-size 9\n"), "home");
    let points = |w: &Window| w.rt.state.look.zoom.points();
    let state = StateFile { path: w.path("state/state.json") };
    assert_eq!(points(&w), 9.0);
    w.run("zoom-in");
    w.run("zoom-in");
    assert_eq!((points(&w), state.font_size()), (11.0, Some(11.0)));

    let mut w = Window::open(w.root, "home");
    assert_eq!(points(&w), 11.0, "the remembered size beats the config's");
    w.press(Key::Command('0'), CTRL);
    assert_eq!((points(&w), state.font_size()), (9.0, None));
    w.run("zoom-out");
    assert_eq!(state.font_size(), Some(8.0));
    w.run("set font-size 14");
    assert_eq!((points(&w), state.font_size()), (14.0, None), "typed, it replaces a zoom");
    state.set_font_size(Some(15.0)).unwrap();
    w.run("set font-size 13");
    assert_eq!(state.font_size(), None, "even one another window saved");
}

#[test]
fn config_errors_reach_the_status_bar_and_the_log() {
    let root = configured("bogus\nmap gw cd /tmp\nset preview nah\n");
    let log = root.path().join("state/scout.log");
    scout_core::logging::open(&log, scout_core::logging::MAX_BYTES).unwrap();
    let mut w = Window::open(root, "home");
    let message = "scout.conf: line 1: unknown command bogus; line 3: preview takes true, false or toggle, not nah";
    assert_eq!(w.message(), message);
    assert!(fs::read_to_string(&log).unwrap().contains(&format!("] E {message}")));
    let from_config = |w: &Window, keys| w.rt.state.keys.binding(keys).unwrap().from_config;
    assert!(from_config(&w, "gw") && !from_config(&w, "j"));
    w.run("map gq cd /");
    assert!(!from_config(&w, "gq"));
    scout_core::logging::close();
}

#[test]
fn the_lines_between_the_columns_can_be_dragged() {
    let mut w = Window::open(root(), "home");
    w.resize(1280.0, 800.0);
    let line = |w: &Window, key| w.rect(key).unwrap()[0] + 2.0;
    assert_eq!((line(&w, "first-line"), line(&w, "second-line")), (179.0, 640.0));
    w.rt.pointer_move(641.0, 300.0);
    w.rt.pointer_down(641.0, 300.0);
    w.frame();
    w.rt.pointer_move(701.0, 310.0);
    w.frame();
    w.rt.pointer_up(701.0, 310.0);
    w.settle();
    assert_eq!((line(&w, "first-line"), line(&w, "second-line")), (179.0, 700.0));
    let [left, _, width, _] = w.rect("current-column").unwrap();
    assert_eq!((left, left + width), (180.0, 700.0));
    w.run("set preview false");
    assert_eq!(w.rect("second-line"), None);
}

#[test]
fn go_keys_and_removed_bindings() {
    let root = root();
    for folder in ["Downloads", "alpha", "beta"] {
        fs::create_dir(root.path().join("home").join(folder)).unwrap();
    }
    let mut w = Window::open(root, "home");
    w.keys("gd");
    assert_eq!(w.rt.state.current.path, w.path("home/Downloads"));
    for gone in ["!", "gT", "gD", "gv", "gM", "gm"] {
        assert!(w.rt.state.keys.binding(gone).is_none(), "{gone}");
    }
    w.run("shell true");
    assert_eq!(w.message(), "unknown command: shell");

    w.run("cd ~");
    w.run("new-tab ~/alpha");
    w.run("new-tab ~/beta");
    assert_eq!(w.rt.state.tabs.active(), 2);
    w.keys("gp");
    assert_eq!(w.rt.state.tabs.active(), 1);
    w.keys("gp");
    assert_eq!((w.rt.state.tabs.active(), w.rt.state.current.path.clone()), (0, w.path("home")));

    let points = |w: &Window| w.rt.state.look.zoom.points();
    let before = points(&w);
    w.ctrl('=');
    w.ctrl('=');
    assert_eq!(points(&w), before + 2.0);
    w.ctrl('0');
    assert_eq!(points(&w), before);
}
