//! Rows stay as they were built until something in them changes. One that stayed too long would open, mark or drag
//! another file than it shows, so these look at what rows show and at what they do.
mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use common::{CTRL, Window, plain, root};
use rune::memo::MemoVerifyMode;
use rune::{DragItem, DragOperations, DragOutcome, ElementInfo, Key, KeyEvent, Mods};
use scout_core::entry::human_size;

/// Rune builds every row it would reuse once more and panics if that one looks different.
fn checked(root: tempfile::TempDir, start: &str) -> Window {
    let mut w = Window::open(root, start);
    w.rt.verify_memos(MemoVerifyMode::STRICT);
    w.run("set preview off");
    w
}

/// Three folders and three files of different sizes.
fn window() -> Window {
    let root = root();
    let home = root.path().join("home");
    for folder in ["alpha", "beta", "gamma"] {
        fs::create_dir(home.join(folder)).unwrap();
    }
    for (name, size) in [("one.txt", 3000), ("three.txt", 20), ("two.txt", 100)] {
        fs::write(home.join(name), vec![b'x'; size]).unwrap();
    }
    checked(root, "home")
}

/// The row with this number in the list with this key.
fn row(w: &Window, list: &str, number: usize) -> ElementInfo {
    let end = format!("/rows/{number}");
    let mut rows = w.rt.elements().into_iter().filter(|e| e.path.contains(&format!("/{list}/")) && e.path.ends_with(&end));
    rows.next().unwrap_or_else(|| panic!("no row {number} in {list}"))
}

/// Everything drawn inside a row.
fn inside(w: &Window, list: &str, number: usize) -> Vec<ElementInfo> {
    let row = format!("{}/", row(w, list, number).path);
    w.rt.elements().into_iter().filter(|e| e.path.starts_with(&row)).collect()
}

/// The texts of a row, and whether it is filled as the one under the cursor or a drag is.
fn looks(w: &Window, list: &str, number: usize) -> (Vec<String>, bool) {
    let drawn = inside(w, list, number);
    let surface = scout_app::look::color(w.rt.state.look.palette().surface);
    let filled = drawn.iter().any(|e| e.fill == surface);
    (drawn.into_iter().filter_map(|e| e.text).collect(), filled)
}

fn middle(row: &ElementInfo) -> (f32, f32) {
    let [x, y, width, height] = row.rect;
    (x + width / 2.0, y + height / 2.0)
}

fn pull(w: &mut Window, (x, y): (f32, f32)) -> DragItem {
    w.rt.set_os_drag(true);
    w.rt.pointer_move(x, y);
    w.rt.pointer_down(x, y);
    w.frame();
    w.rt.pointer_move(x + 12.0, y);
    let start = w.rt.take_drag_out().expect("a drag");
    w.frame();
    w.rt.drag_end_sink().borrow_mut().push((start.path, DragOutcome::Cancelled));
    w.rt.pointer_up(x + 12.0, y);
    w.settle();
    start.item
}

fn twice(w: &mut Window, (x, y): (f32, f32)) {
    w.rt.pointer_move(x, y);
    for _ in 0..2 {
        w.rt.pointer_down(x, y);
        w.frame();
        w.rt.pointer_up(x, y);
        w.frame();
    }
    w.settle();
}

/// Every row shows its entry, and a click, a pull and a drop there are about that entry.
fn assert_rows_are_right(w: &mut Window, when: &str) {
    let entries: Vec<_> = w.rt.state.current.rows().cloned().collect();
    assert!(!entries.is_empty(), "{when}");
    for (number, entry) in entries.iter().enumerate() {
        let (texts, _) = looks(w, "current", number);
        let size = human_size(entry.size);
        assert_eq!(texts[0], entry.name.to_string_lossy(), "{when}: row {number}");
        assert_eq!(texts.get(1), (!entry.is_dir).then_some(&size), "{when}: row {number}");
        let at = middle(&row(w, "current", number));
        w.click(at.0, at.1);
        assert_eq!(w.rt.state.current.at_cursor().unwrap().path, entry.path, "{when}: a click on row {number}");
        assert!(looks(w, "current", number).1, "{when}: row {number} is under the cursor");
        // So that the next click isn't the second of two.
        w.rt.frame(1.0);
        assert_eq!(pull(w, at).paths(), std::slice::from_ref(&entry.path), "{when}: a pull on row {number}");
        w.rt.frame(1.0);
        let over = hovered(w, at);
        assert_eq!(over, entry.is_dir.then(|| entry.path.clone()), "{when}: a drag over row {number}");
    }
}

/// The folder a drag at this place would drop into, besides the one that is shown.
fn hovered(w: &mut Window, (x, y): (f32, f32)) -> Option<PathBuf> {
    let files = vec![w.path("elsewhere.txt")];
    w.rt.drag_files_with(files.clone(), Some((x - 5.0, y)), Mods::NONE, DragOperations::COPY);
    w.frame();
    w.rt.drag_files_to_with(Some((x, y)), Mods::NONE, DragOperations::COPY);
    w.frame();
    let over = w.rt.state.drag.over.as_ref().map(|(_, path)| path.clone());
    w.rt.drag_files_to_with(None, Mods::NONE, DragOperations::COPY);
    w.frame();
    w.rt.frame(0.5);
    w.settle();
    over
}

#[test]
fn a_move_builds_only_the_rows_it_changes() {
    let mut w = window();
    let versions = |w: &Window| -> Vec<u64> {
        let version =
            |number| inside(w, "current", number).iter().chain([&row(w, "current", number)]).find_map(|e| e.memo.clone());
        (0..6).map(|number| version(number).expect("rows can be used again").1).collect()
    };
    let before = versions(&w);
    w.keys("j");
    let after = versions(&w);
    let changed: Vec<usize> = (0..6).filter(|&row| before[row] != after[row]).collect();
    assert_eq!(changed, [0, 1]);
    w.keys("k");
    assert_eq!(versions(&w), before);
}

#[test]
fn rows_follow_renames_sorting_and_deletions() {
    let mut w = window();
    assert_rows_are_right(&mut w, "at first");
    w.keys("sr");
    assert_eq!(w.names(), ["gamma", "beta", "alpha", "two.txt", "three.txt", "one.txt"]);
    assert_rows_are_right(&mut w, "reversed");
    w.keys("srss");
    assert_rows_are_right(&mut w, "by size");
    w.keys("sn");
    fs::rename(w.path("home/beta"), w.path("home/bolt")).unwrap();
    fs::rename(w.path("home/three.txt"), w.path("home/tiny.txt")).unwrap();
    w.until("the new names show", |w| w.names() == ["alpha", "bolt", "gamma", "one.txt", "tiny.txt", "two.txt"]);
    w.settle();
    assert_rows_are_right(&mut w, "renamed");
    fs::remove_dir(w.path("home/alpha")).unwrap();
    fs::remove_file(w.path("home/one.txt")).unwrap();
    w.until("they are gone", |w| w.names() == ["bolt", "gamma", "tiny.txt", "two.txt"]);
    w.settle();
    assert_rows_are_right(&mut w, "with fewer");
    fs::write(w.path("home/tiny.txt"), vec![b'x'; 5000]).unwrap();
    // Nobody watches what is written into files.
    w.run("reload");
    assert!(w.texts_in("current").iter().any(|(text, _)| *text == human_size(5000)));
    assert_rows_are_right(&mut w, "grown");
    w.run("filter t");
    assert_eq!(w.names(), ["bolt", "tiny.txt", "two.txt"]);
    assert_rows_are_right(&mut w, "filtered");
}

/// Both folders are listed once, so only the names in them differ.
#[test]
fn rows_of_another_folder_or_tab_are_its_own() {
    let mut w = window();
    for (folder, names) in [("alpha", ["a1", "a2"]), ("beta", ["b1", "b2"])] {
        names.iter().for_each(|name| fs::write(w.path(&format!("home/{folder}/{name}")), "").unwrap());
    }
    for keys in ["l", "hjl", "hkl"] {
        w.keys(keys);
        assert_rows_are_right(&mut w, keys);
    }
    w.run("new-tab ~/beta");
    assert_rows_are_right(&mut w, "a new tab");
    for tab in ["gt", "gt", "gt"] {
        w.keys(tab);
        assert_rows_are_right(&mut w, "another tab");
    }
    // The left column too.
    let at = middle(&row(&w, "parent", 2));
    assert_eq!(looks(&w, "parent", 2).0, ["gamma"]);
    w.click(at.0, at.1);
    assert_eq!(w.rt.state.current.path, w.path("home/gamma"));
}

#[test]
fn names_that_look_the_same_stay_apart() {
    let root = root();
    let home = root.path().join("home");
    let odd = |bytes: &[u8]| home.join(OsStr::from_bytes(bytes));
    fs::create_dir(odd(b"d\xfd")).unwrap();
    fs::write(odd(b"a\xfd"), "x").unwrap();
    let mut w = checked(root, "home");
    assert_rows_are_right(&mut w, "at first");
    let shown = [looks(&w, "current", 0).0, looks(&w, "current", 1).0];
    // The same size and the same time as well.
    fs::rename(odd(b"d\xfd"), odd(b"d\xfe")).unwrap();
    fs::rename(odd(b"a\xfd"), odd(b"a\xfe")).unwrap();
    let path = odd(b"a\xfe");
    w.until("the new name is listed", |w| w.rt.state.current.entry(1).is_some_and(|e| e.path == path));
    w.settle();
    assert_eq!([looks(&w, "current", 0).0, looks(&w, "current", 1).0], shown);
    // Before the cursor moves, which would build the rows it touches once more.
    for (number, name) in [(1, b"a\xfe"), (0, b"d\xfe")] {
        let at = middle(&row(&w, "current", number));
        assert_eq!(pull(&mut w, at).paths(), [odd(name)]);
        // The next click isn't the second of two.
        w.rt.frame(1.0);
    }
    assert_rows_are_right(&mut w, "renamed");
    let at = middle(&row(&w, "current", 0));
    twice(&mut w, at);
    assert_eq!(w.rt.state.current.path, odd(b"d\xfe"));
}

#[test]
fn marks_come_and_go_on_their_rows() {
    let mut w = window();
    let yellow = |w: &Window| -> Vec<usize> {
        let yellow = scout_app::look::color(w.rt.state.look.palette().yellow);
        let name = |row| inside(w, "current", row).into_iter().find(|e| e.text.is_some()).unwrap();
        (0..6).filter(|&row| name(row).text_color == Some(yellow)).collect()
    };
    let ctrl_click = |w: &mut Window| {
        w.click_in("current", "1", CTRL);
        // Unlike a key, a click lets the color fade over.
        w.wait(1.0);
    };
    ctrl_click(&mut w);
    assert_eq!(yellow(&w), [1]);
    ctrl_click(&mut w);
    assert_eq!(yellow(&w), Vec::<usize>::new());
    w.keys(" ");
    assert_eq!(yellow(&w), [0]);
    w.keys("jj ");
    assert_eq!(yellow(&w), [0, 3]);
    let at = middle(&row(&w, "current", 3));
    let mut both = pull(&mut w, at).paths().to_vec();
    both.sort();
    assert_eq!(both, [w.path("home/alpha"), w.path("home/one.txt")]);
    w.keys("ggvjj");
    assert_eq!(yellow(&w), [0, 1, 2, 3]);
    w.keys("k");
    assert_eq!(yellow(&w), [0, 1, 3]);
    w.press(Key::Escape, Mods::NONE);
    w.press(Key::Escape, Mods::NONE);
    assert_eq!(yellow(&w), Vec::<usize>::new());
    ctrl_click(&mut w);
    assert_eq!(yellow(&w), [1]);
}

#[test]
fn the_folder_under_a_drag_is_filled_only_then() {
    let mut w = window();
    w.keys("G");
    let filled = |w: &Window| -> Vec<usize> { (0..6).filter(|&row| looks(w, "current", row).1).collect() };
    assert_eq!(filled(&w), [5]);
    let files = vec![w.path("elsewhere.txt")];
    let (first, second) = (middle(&row(&w, "current", 0)), middle(&row(&w, "current", 1)));
    w.rt.drag_files_with(files, Some(first), Mods::NONE, DragOperations::COPY);
    w.frame();
    w.frame();
    assert_eq!(filled(&w), [0, 5]);
    w.rt.drag_files_to_with(Some(second), Mods::NONE, DragOperations::COPY);
    w.frame();
    w.frame();
    assert_eq!(filled(&w), [1, 5]);
    w.rt.drag_files_to_with(None, Mods::NONE, DragOperations::COPY);
    w.wait(0.5);
    assert_eq!(filled(&w), [5]);
}

#[test]
fn rows_take_new_colors_and_sizes() {
    let mut w = window();
    let color = |w: &Window| inside(w, "current", 4).into_iter().find_map(|e| e.text_color).unwrap();
    let expected = |w: &Window| scout_app::look::color(w.rt.state.look.palette().text);
    w.run("set theme dark");
    let dark = color(&w);
    assert_eq!(dark, expected(&w));
    w.run("set theme light");
    assert_ne!(color(&w), dark);
    assert_eq!(color(&w), expected(&w));
    w.run("set theme dark");
    assert_eq!(color(&w), dark);
    let size = |w: &Window| {
        let row = row(w, "current", 4);
        let text = inside(w, "current", 4).into_iter().find_map(|e| e.text_style).unwrap();
        (row.rect[3], text.size)
    };
    for line in ["zoom-in", "zoom-in", "zoom-out", "zoom-reset"] {
        w.run(line);
        assert_eq!(size(&w), (w.rt.state.look.row_height(), w.rt.state.look.text_size()), "{line}");
    }
    assert_rows_are_right(&mut w, "zoomed");
}

/// Stylix can change any color and leave the others, also the background.
#[test]
fn rows_take_new_colors_on_the_same_background() {
    let mut w = window();
    w.run("set theme auto");
    let scheme = |text: &str, accent: &str| {
        let rest = (2..16).filter(|i| ![5, 13].contains(i)).map(|i| format!(r##""base{i:02X}": "8090a0""##));
        let given = [("00", "101418"), ("01", "181825"), ("05", text), ("0D", accent)];
        let given = given.iter().map(|(name, color)| format!(r#""base{name}": "{color}""#));
        format!("{{{}}}", rest.chain(given).collect::<Vec<_>>().join(", "))
    };
    let color = |w: &Window, number| inside(w, "current", number).into_iter().find_map(|e| e.text_color).unwrap();
    for (text, accent) in [("cdd6f4", "89b4fa"), ("ffffff", "89b4fa"), ("ffffff", "a6e3a1")] {
        let palette = scout_core::theme::Palette::from_base16(&scheme(text, accent), "").unwrap();
        let next = w.path("config/palette.json.new");
        fs::write(&next, scheme(text, accent)).unwrap();
        fs::rename(&next, w.path("config/palette.json")).unwrap();
        w.until("the new colors are read", |w| {
            let now = w.rt.state.look.palette();
            (now.base, now.text, now.accent) == (palette.base, palette.text, palette.accent)
        });
        w.wait(1.0);
        let [folder, file] = [palette.accent, palette.text].map(scout_app::look::color);
        assert_eq!((color(&w, 1), color(&w, 4)), (folder, file), "{text} {accent}");
    }
}

/// With the match when the name fits, and as a whole when it is cut, which depends on the width.
#[test]
fn matches_light_up_as_the_search_and_the_width_change() {
    let root = root();
    for name in ["a rather long name that is cut when the column is narrow.txt", "b.txt", "c.txt"] {
        fs::write(root.path().join("home").join(name), "").unwrap();
    }
    let mut w = checked(root, "home");
    for (key, mods) in "/txt".chars().map(plain) {
        w.rt.key(KeyEvent { key, mods });
        w.settle();
    }
    w.press(Key::Enter, Mods::NONE);
    for width in [500.0, 1200.0, 500.0, 1400.0] {
        w.resize(width, 720.0);
        w.wait(0.3);
        // The width is known only once the rows were laid out, and the next view counts on it.
        w.keys("n");
    }
    w.keys("/");
    w.keys("b");
    w.press(Key::Escape, Mods::NONE);
    assert_rows_are_right(&mut w, "searched");
}
