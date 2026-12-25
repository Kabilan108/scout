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

/// Goes to a row with keys and runs it.
fn choose(w: &mut Window, label: &str) {
    for _ in 0..20 {
        if selected(w) == Some(label) {
            return w.press(Key::Enter, Mods::NONE);
        }
        w.keys("j");
    }
    panic!("no {label} in {:?}", labels(w));
}

/// The menu on file1.txt, which is gone by the time the row is chosen, with the cursor on another file.
fn choose_for_a_gone_file(label: &str) -> Window {
    let mut w = window();
    menu_on(&mut w, "file1.txt");
    fs::rename(w.path("home/file1.txt"), w.path("elsewhere")).unwrap();
    w.until("the row is gone", |w| !w.names().contains(&"file1.txt".into()));
    assert_ne!(w.under_cursor(), "file1.txt");
    choose(&mut w, label);
    w
}

#[test]
fn a_row_acts_on_the_file_the_menu_was_opened_on() {
    let file = |w: &Window| w.path("home/file1.txt");
    for (label, cut) in [("Copy", false), ("Cut", true)] {
        let w = choose_for_a_gone_file(label);
        assert_eq!((&w.rt.state.files.register.paths, w.rt.state.files.register.cut), (&vec![file(&w)], cut), "{label}");
    }
    let w = choose_for_a_gone_file("Copy Path");
    assert_eq!(w.message(), "copied ~/file1.txt");

    let mut w = choose_for_a_gone_file("Move to Trash");
    w.settle();
    assert!(w.message().starts_with("trashing failed: "), "{}", w.message());
    assert_eq!(w.names(), ["alpha", "beta", "file2.txt", "notes.md"]);

    let mut w = choose_for_a_gone_file("Rename…");
    assert_eq!(w.typed(), "file1.txt");
    w.keys("new");
    w.press(Key::Enter, Mods::NONE);
    assert_eq!(w.message(), "rename failed: No such file or directory");
    assert_eq!(w.names(), ["alpha", "beta", "file2.txt", "notes.md"]);

    // The rest of scout goes by the cursor again.
    w.keys("yp");
    assert_eq!(w.message(), format!("copied ~/{}", w.under_cursor()));
}

#[test]
fn rename_takes_the_clicked_file_and_trash_the_marked_one() {
    let mut w = window();
    w.rt.state.marks.add([w.root.path().join("home/notes.md")]);
    menu_on_marked(&mut w, "file2.txt");
    choose(&mut w, "Rename…");
    assert_eq!(w.typed(), "file2.txt");
    w.press(Key::Escape, Mods::NONE);
    menu_on_marked(&mut w, "file2.txt");
    choose(&mut w, "Move to Trash");
    w.settle();
    assert_eq!(w.message(), "trashed 1 item");
    w.until("it is gone", |w| w.names() == ["alpha", "beta", "file1.txt", "file2.txt"]);
}

/// Without the Esc that would clear the marks.
fn menu_on_marked(w: &mut Window, name: &str) {
    let (x, y) = w.row_at(name);
    w.right_click(x, y);
}

#[test]
fn opening_the_menu_ends_a_half_typed_sequence() {
    let mut w = window();
    w.run("map m down");
    w.run("map mm bottom");
    w.keys("m");
    w.press(Key::ContextMenu, Mods::NONE);
    w.wait(0.8);
    assert_eq!((is_open(&w), w.under_cursor().as_str()), (true, "alpha"));
    w.press(Key::Escape, Mods::NONE);
    w.wait(0.8);
    assert_eq!(w.under_cursor(), "alpha");
    w.keys("g");
    let (x, y) = w.row_at("notes.md");
    w.right_click(x, y);
    w.wait(0.5);
    assert!(w.rect("which-key").is_none() && !w.rt.state.keys.is_pending());
    w.press(Key::Escape, Mods::NONE);
    w.keys("g");
    assert_eq!(w.under_cursor(), "notes.md", "one g is half of gg");
}

#[test]
fn keys_that_waited_for_a_listing_stay_out_of_the_menu() {
    let mut w = window();
    fs::write(w.path("home/alpha/a"), "").unwrap();
    fs::write(w.path("home/alpha/b"), "").unwrap();
    let [x, y, width, height] = w.rect("current-column").unwrap();
    for c in ['l', 'j'] {
        w.rt.key(rune::KeyEvent { key: Key::Text(c.into()), mods: Mods::NONE });
    }
    // All before the folder can be listed.
    w.right_click(x + width / 2.0, y + height - 20.0);
    assert_eq!(w.names(), ["a", "b"]);
    assert_eq!((labels(&w), selected(&w)), (BELOW.map(String::from).to_vec(), None));
    w.press(Key::Escape, Mods::NONE);
    w.wait(0.2);
    assert_eq!(w.under_cursor(), "a", "nor do they run afterwards");
}

#[test]
fn the_menu_closes_with_the_focus() {
    let mut w = window();
    w.rt.window_focus(true);
    w.rt.check_live_only(false);
    menu_on(&mut w, "file1.txt");
    assert!(w.rect("menu").is_some());
    w.rt.window_focus(false);
    w.settle();
    assert!(!is_open(&w) && w.rect("menu").is_none());
}

#[test]
fn leaving_the_menu_from_a_row_beside_the_submenu_selects_nothing() {
    let mut w = window();
    menu_on(&mut w, "file1.txt");
    let middle = |[x, y, width, height]: [f32; 4]| (x + width / 2.0, y + height / 2.0);
    for key in ["menu-1", "menu-3"] {
        let (x, y) = middle(w.rect(key).unwrap());
        w.rt.pointer_move(x, y);
        w.frame();
    }
    w.rt.pointer_move(5.0, 5.0);
    w.wait(0.4);
    assert_eq!((w.rt.state.menu.open.as_ref().unwrap().submenu, selected(&w)), (false, None));
}

#[test]
fn a_right_click_on_the_filter_bar_only_closes_the_menu() {
    let mut w = window();
    w.keys("zf");
    let (x, y) = w.row_at("file1.txt");
    w.right_click(x, y);
    assert!(is_open(&w));
    let [left, top, width, height] = w.rect("prompt-bar").unwrap();
    // Under the middle column.
    assert!(x > left && x < left + width);
    w.right_click(x, top + height / 2.0);
    assert!(!is_open(&w));
}

#[test]
fn what_cannot_be_chosen_does_nothing() {
    let mut w = window();
    w.run("action a A --files-only x");
    menu_on(&mut w, "alpha");
    let middle = |[x, y, width, height]: [f32; 4]| (x + width / 2.0, y + height / 2.0);
    let disabled = middle(w.rect("menu-2").unwrap());
    w.click(disabled.0, disabled.1);
    assert_eq!((is_open(&w), selected(&w)), (true, None));
    // The divider above it.
    w.click(disabled.0, w.rect("menu-2").unwrap()[1] - 4.0);
    assert!(is_open(&w));
    w.press(Key::Enter, Mods::NONE);
    w.keys(" ");
    assert!(is_open(&w) && w.rt.state.marks.is_empty(), "with no row selected");
}

#[test]
fn rows_are_chosen_with_the_mouse_and_the_letters() {
    let mut w = window();
    menu_on(&mut w, "file1.txt");
    w.click_on("menu-3");
    assert_eq!((is_open(&w), w.message()), (false, "copied 1 item"));
    menu_on(&mut w, "file1.txt");
    w.keys("jj");
    w.keys("l");
    assert!(w.rt.state.menu.open.as_ref().unwrap().submenu);
    w.keys("h");
    assert!(is_open(&w) && !w.rt.state.menu.open.as_ref().unwrap().submenu);
    w.keys("jj ");
    assert_eq!((is_open(&w), w.message()), (false, "cut 1 item"));
}

#[test]
fn apps_that_arrive_late_leave_the_selection() {
    let mut w = window();
    let (x, y) = w.row_at("file1.txt");
    w.rt.pointer_move(x, y);
    w.rt.secondary_down(x, y);
    w.rt.secondary_up(x, y);
    // In the frame that opens it, so the apps can't be there.
    for c in ['j', 'j', 'l'] {
        w.rt.key(rune::KeyEvent { key: Key::Text(c.into()), mods: Mods::NONE });
    }
    w.frame();
    assert_eq!(selected_app(&w), Some("Other Application…"));
    w.until("the apps are there", |w| w.rt.state.menu.open.as_ref().unwrap().apps.rows.len() == 4);
    assert_eq!(selected_app(&w), Some("Other Application…"));
}

#[test]
fn the_wheel_leaves_the_list_under_a_menu() {
    let root = root();
    for i in 0..200 {
        fs::write(root.path().join(format!("home/{i:03}")), "").unwrap();
    }
    let mut w = Window::open(root, "home");
    let (x, y) = w.row_at("001");
    w.rt.wheel(x, y, -200.0);
    w.wait(0.5);
    let scrolled = w.rt.state.current.viewport.offset.get();
    assert!(scrolled > 0.0);
    w.right_click(x, y);
    w.rt.wheel(x - 100.0, y + 300.0, -200.0);
    w.wait(0.5);
    // Opening it may have scrolled to the cursor.
    let now = w.rt.state.current.viewport.offset.get();
    w.rt.wheel(x - 100.0, y + 300.0, -200.0);
    w.wait(0.5);
    assert_eq!(w.rt.state.current.viewport.offset.get(), now);
}

#[test]
fn moving_over_a_disabled_row_draws_nothing_new() {
    let mut w = window();
    w.rt.check_live_only(false);
    w.run("action a A --files-only x");
    menu_on(&mut w, "alpha");
    let [x, y, ..] = w.rect("menu-2").unwrap();
    w.rt.pointer_move(x + 20.0, y + 5.0);
    w.settle();
    // Shows as soon as anything builds the view.
    w.rt.state.marks.add([w.root.path().join("home/file1.txt")]);
    for i in 0..5 {
        w.rt.pointer_move(x + 25.0 + i as f32, y + 6.0);
        w.frame();
    }
    assert!(!w.shows("status", "1 marked"));
    w.keys("j");
    assert!(w.shows("status", "1 marked"));
}
