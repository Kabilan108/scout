mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use common::{SHIFT, Window, plain, root};
use rune::{Key, Mods};
use scout_app::menu::Does;
use scout_core::desktop::DesktopApps;

fn window() -> Window {
    let root = root();
    let home = root.path().join("home");
    for folder in ["alpha", "beta"] {
        fs::create_dir(home.join(folder)).unwrap();
    }
    for file in ["file1.txt", "file2.txt", "notes.md"] {
        fs::write(home.join(file), file).unwrap();
    }
    let mut w = Window::open(root, "home");
    w.rt.state.apps = apps(w.root.path());
    w
}

/// Two editors for text files.
fn apps(root: &Path) -> Arc<OnceLock<DesktopApps>> {
    let folder = root.join("share/applications");
    fs::create_dir_all(&folder).unwrap();
    for (id, name) in [("one", "Editor One"), ("two", "Editor Two")] {
        let text = format!("[Desktop Entry]\nType=Application\nName={name}\nExec=scout-test-{id} %F\nMimeType=text/plain;\n");
        fs::write(folder.join(format!("{id}.desktop")), text).unwrap();
    }
    Arc::new(OnceLock::from(DesktopApps::load_from(&[root.join("share")], &[], &[])))
}

fn labels(w: &Window) -> Vec<String> {
    let Some(open) = &w.rt.state.menu.open else { return Vec::new() };
    open.main.rows.iter().map(|r| if r.does.is_none() { "|".into() } else { r.label.clone() }).collect()
}

fn menu_on(w: &mut Window, name: &str) -> Vec<String> {
    let (x, y) = w.row_at(name);
    w.press(Key::Escape, Mods::NONE);
    w.right_click(x, y);
    labels(w)
}

fn selected(w: &Window) -> Option<&str> {
    let list = &w.rt.state.menu.open.as_ref()?.main;
    Some(list.rows[list.selected?].label.as_str())
}

fn selected_app(w: &Window) -> Option<&str> {
    let list = &w.rt.state.menu.open.as_ref()?.apps;
    Some(list.rows[list.selected?].label.as_str())
}

fn is_open(w: &Window) -> bool {
    w.rt.state.menu.open.is_some()
}

const BELOW: [&str; 6] = ["Paste", "|", "New Folder…", "New File…", "Open Terminal Here", "Show Hidden Files"];

#[test]
fn the_menu_follows_the_config() {
    let mut w = window();
    let words = "Open,Open With,|,Copy,Cut,Paste,|,Rename…,Move to Trash,Copy Path,|,New Folder…,New File…,Open Terminal Here,Show Hidden Files,|,Properties";
    assert_eq!(menu_on(&mut w, "file2.txt"), words.split(',').collect::<Vec<_>>());
    assert_eq!(w.under_cursor(), "file2.txt");
    w.press(Key::Escape, Mods::NONE);
    let [x, y, width, height] = w.rect("current-column").unwrap();
    w.right_click(x + width / 2.0, y + height - 20.0);
    assert_eq!(labels(&w), BELOW);
    assert_eq!(w.under_cursor(), "file2.txt", "a click below the rows leaves the cursor");
    w.press(Key::Escape, Mods::NONE);

    let svg = w.path("share.svg");
    let shape = "<path fill='currentColor' d='M2 2h20v20H2z'/>";
    fs::write(&svg, format!("<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24'>{shape}</svg>")).unwrap();
    w.run("map bs run-action share");
    w.run(&format!("action share 'Share & go' --files-only --icon {} share-it", svg.display()));
    w.run("action nas 'Send to NAS' send-it");
    assert_eq!(w.rt.state.keys.binding("bs").unwrap().description, "Share & go");
    w.run("map bn run-action nas");
    assert_eq!(w.rt.state.keys.binding("bn").unwrap().description, "Send to NAS");
    assert_eq!(menu_on(&mut w, "file2.txt")[..6], ["Open", "Open With", "|", "Share & go", "Send to NAS", "|"]);
    let rows = &w.rt.state.menu.open.as_ref().unwrap().main.rows;
    assert!(rows[3].enabled && rows[3].keys == "bs" && rows[4].icon.is_none());
    let key = w.rt.state.icon_key(&svg);
    w.until("the icon is read", |w| w.rt.state.menu.icons.contains_key(&key));
    let (width, _, pixels) = w.rt.state.menu.icons[&key].as_ref().unwrap().to_rgba().unwrap();
    let middle = (width as usize * 8 + 8) * 4;
    assert_eq!(pixels[middle..middle + 3], w.rt.state.look.palette().text.bytes());

    assert_eq!(menu_on(&mut w, "alpha")[2], "Share & go");
    let rows = &w.rt.state.menu.open.as_ref().unwrap().main.rows;
    assert!(!rows[2].enabled && rows[3].enabled);

    // Placed by name, the rest through `actions`, stray dividers dropped.
    w.press(Key::Escape, Mods::NONE);
    w.run("menu | nas | open-with | | copy actions |");
    assert_eq!(menu_on(&mut w, "alpha"), ["Send to NAS", "|", "Copy", "Share & go"]);
    w.press(Key::Escape, Mods::NONE);
    w.run("menu bogus");
    assert_eq!(w.message(), "menu: no item or action named bogus");
    assert_eq!(menu_on(&mut w, "alpha").len(), 4);
    // The palette finds actions by label.
    w.press(Key::Escape, Mods::NONE);
    w.ctrl('k');
    w.keys("send to nas");
    assert!(w.shows("card", "Send to NAS"));
    w.press(Key::Escape, Mods::NONE);
    w.rt.state.in_chooser = true;
    assert_eq!(menu_on(&mut w, "alpha"), ["Copy"]);
}

#[test]
fn a_config_may_name_actions_defined_further_down() {
    let root = root();
    fs::write(root.path().join("config/scout.conf"), "map bs run-action nas\nmenu open nas\naction nas 'Send to NAS' x\n")
        .unwrap();
    fs::write(root.path().join("home/a"), "").unwrap();
    let mut w = Window::open(root, "home");
    assert_eq!(w.message(), "");
    assert_eq!(menu_on(&mut w, "a"), ["Open", "Send to NAS"]);
    let binding = w.rt.state.keys.binding("bs").unwrap();
    assert!(binding.from_config && binding.description == "Send to NAS");
}

#[test]
fn keys_stay_in_the_menu() {
    let mut w = window();
    menu_on(&mut w, "file1.txt");
    assert_eq!(selected(&w), None);
    w.keys("j");
    assert_eq!(selected(&w), Some("Open"));
    w.press(Key::Down, Mods::NONE);
    w.keys("j");
    assert_eq!(selected(&w), Some("Copy"), "over the divider");
    w.press(Key::Up, Mods::NONE);
    w.keys("kk");
    assert_eq!(selected(&w), Some("Properties"), "round at the top");
    // Each of these does something in the list.
    w.keys("ddGyy q");
    assert_eq!(w.under_cursor(), "file1.txt");
    assert!(w.rt.state.marks.is_empty() || !is_open(&w));
    w.press(Key::Escape, Mods::NONE);
    assert!(!is_open(&w));
    w.keys("j");
    assert_eq!(w.under_cursor(), "file2.txt");
}

#[test]
fn enter_runs_the_row_and_the_next_keys_go_to_what_it_opened() {
    let mut w = window();
    menu_on(&mut w, "file1.txt");
    let choose = |w: &mut Window, label: &str| {
        for _ in 0..20 {
            if selected(w) == Some(label) {
                break;
            }
            w.keys("j");
        }
        w.press(Key::Enter, Mods::NONE);
    };
    choose(&mut w, "Show Hidden Files");
    assert!(!is_open(&w) && w.rt.state.options.show_hidden);
    assert!(menu_on(&mut w, "file1.txt").contains(&"Hide Hidden Files".into()));

    w.press(Key::Escape, Mods::NONE);
    w.run("properties");
    let (x, y) = w.row_at("file1.txt");
    w.right_click(x, y);
    assert!(labels(&w).contains(&"Hide Properties".into()));
    w.press(Key::Escape, Mods::NONE);
    assert!(w.rt.state.shelf.is_open(), "Esc closed only the menu");

    // An action that asks first, answered in the same frame.
    w.press(Key::Escape, Mods::NONE);
    w.run("action nas NAS --confirm scout-no-such-program");
    w.run("menu nas");
    let (x, y) = w.row_at("file1.txt");
    w.right_click(x, y);
    w.burst(&[plain('j'), (Key::Enter, Mods::NONE), plain('n')]);
    assert_eq!(w.message(), "NAS cancelled");
    assert!(w.rt.state.prompt.is_none() && !is_open(&w));
}

#[test]
fn the_menu_opens_from_the_keyboard() {
    let mut w = window();
    w.keys("jj");
    for (key, mods) in [(Key::ContextMenu, Mods::NONE), (Key::Function(10), SHIFT)] {
        // The letter typed right after it is the menu's.
        w.burst(&[(key, mods), plain('j')]);
        assert_eq!((selected(&w), w.under_cursor().as_str()), (Some("Open With"), "file1.txt"));
        let row = w.row_at("file1.txt").1;
        let [_, top, ..] = w.rect("menu").unwrap();
        assert!(top > row && top < row + 30.0, "under its row");
        w.press(Key::Escape, Mods::NONE);
    }
    w.run("map <S-F10> top");
    w.press(Key::Function(10), SHIFT);
    assert!(!is_open(&w) && w.under_cursor() == "alpha");
    let mut empty = Window::open(root(), "home");
    empty.press(Key::ContextMenu, Mods::NONE);
    assert_eq!(labels(&empty), BELOW);
}

#[test]
fn clicks_outside_close_or_move_the_menu() {
    let mut w = window();
    menu_on(&mut w, "file1.txt");
    let (x, y) = w.row_at("alpha");
    w.click(x - 60.0, y);
    assert!(!is_open(&w));
    assert_eq!(w.under_cursor(), "file1.txt", "the click only closed it");
    menu_on(&mut w, "notes.md");
    w.right_click(x - 60.0, y);
    assert_eq!((w.under_cursor().as_str(), labels(&w).contains(&"Open With".into())), ("alpha", false));
    let [_, top, _, height] = w.rect("current-column").unwrap();
    w.right_click(x - 60.0, top + height - 5.0);
    assert_eq!(labels(&w), BELOW);
    let [left, ..] = w.rect("inside-column").unwrap();
    w.right_click(left + 300.0, top + 5.0);
    assert!(!is_open(&w), "the preview has no menu");
}

#[test]
fn open_with_lists_the_apps() {
    let mut w = window();
    menu_on(&mut w, "file1.txt");
    w.until("the apps are there", |w| w.rt.state.menu.open.as_ref().unwrap().apps.rows.len() == 4);
    w.keys("jj");
    w.press(Key::Right, Mods::NONE);
    assert_eq!(selected_app(&w), Some("Editor One"));
    let (menu, sub) = (w.rect("menu").unwrap(), w.rect("menu-apps").unwrap());
    assert!(sub[0] > menu[0] + menu[2] - 1.0, "beside the menu");
    w.keys("k");
    assert_eq!(selected_app(&w), Some("Other Application…"));
    w.press(Key::Escape, Mods::NONE);
    assert_eq!((selected(&w), selected_app(&w)), (Some("Open With"), None), "Esc closes one menu at a time");
    w.press(Key::Right, Mods::NONE);
    w.press(Key::Left, Mods::NONE);
    assert!(!w.rt.state.menu.open.as_ref().unwrap().submenu);
    let does = w.rt.state.menu.open.as_ref().unwrap().apps.rows[1].does.clone();
    assert_eq!(does, Some(Does::App("two.desktop".into(), vec![w.path("home/file1.txt")])));
}

#[test]
fn the_pointer_can_cross_other_rows_on_its_way_to_the_submenu() {
    let mut w = window();
    menu_on(&mut w, "file1.txt");
    w.until("the apps are there", |w| w.rt.state.menu.open.as_ref().unwrap().apps.rows.len() == 4);
    let middle = |[x, y, width, height]: [f32; 4]| (x + width / 2.0, y + height / 2.0);
    let (x, y) = middle(w.rect("menu-1").unwrap());
    w.rt.pointer_move(x, y);
    w.settle();
    assert_eq!(selected(&w), Some("Open With"));
    assert!(w.rt.state.menu.open.as_ref().unwrap().submenu);
    let copy = middle(w.rect("menu-3").unwrap());
    w.rt.pointer_move(copy.0, copy.1);
    w.frame();
    let (x, y) = middle(w.rect("menu-apps-1").unwrap());
    w.rt.pointer_move(x, y);
    w.settle();
    assert_eq!(selected_app(&w), Some("Editor Two"));
    // Staying on another row closes it.
    w.rt.pointer_move(copy.0, copy.1);
    (0..30).for_each(|_| w.frame());
    assert!(!w.rt.state.menu.open.as_ref().unwrap().submenu);
    assert_eq!(selected(&w), Some("Copy"));
    w.rt.pointer_move(5.0, 5.0);
    w.settle();
    assert_eq!(selected(&w), None);
}

#[test]
fn the_menu_fits_any_window() {
    let mut w = window();
    for (width, height) in [(1200.0, 720.0), (480.0, 300.0), (480.0, 120.0)] {
        w.rt.set_viewport((width, height), 1.0);
        w.settle();
        let [x, y, columns, rows] = w.rect("current-column").unwrap();
        for (at_x, at_y) in [(x + 4.0, y + 2.0), (x + columns - 4.0, y + rows - 2.0)] {
            w.right_click(at_x, at_y);
            for _ in 0..20 {
                w.keys("j");
                let row = w.rt.state.menu.open.as_ref().unwrap().main.selected.unwrap();
                for [left, top, wide, high] in [w.rect("menu").unwrap(), w.rect(&format!("menu-{row}")).unwrap()] {
                    let inside = left >= 0.0 && top >= 0.0 && left + wide <= width && top + high <= height;
                    assert!(inside, "{left},{top} {wide}x{high} in {width}x{height}");
                }
            }
            w.press(Key::Escape, Mods::NONE);
        }
    }
}

#[test]
fn a_menu_over_the_filter_bar_gets_the_keys() {
    let mut w = window();
    w.keys("zffile");
    assert_eq!(w.typed(), "file");
    let (x, y) = w.row_at("file2.txt");
    w.right_click(x, y);
    w.keys("j");
    assert_eq!((selected(&w), w.typed()), (Some("Open"), "file"));
    w.press(Key::Escape, Mods::NONE);
    assert!(!is_open(&w));
    w.keys("2");
    assert_eq!(w.typed(), "file2", "then the bar hears them again");
}

#[test]
fn rows_with_odd_names() {
    use std::os::unix::ffi::OsStrExt;
    let root = root();
    let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    fs::write(root.path().join("home").join(&odd), "x").unwrap();
    let mut w = Window::open(root, "home");
    w.run("action a A x");
    let (x, y) = (w.rect("current-column").unwrap()[0] + 60.0, w.rect("current-column").unwrap()[1] + 5.0);
    w.right_click(x, y);
    let rows = &w.rt.state.menu.open.as_ref().unwrap().main.rows;
    assert!(rows.iter().any(|r| r.does == Some(Does::Action("a".into(), vec![w.path("home").join(&odd)]))));
}
