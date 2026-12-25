mod common;

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use common::{CTRL, SHIFT, Window, plain, root};
use rune::{Ime, Key, Mods, Tx};
use scout_app::prompt::{Item, Question, Spec, Style};
use scout_app::window::Scout;

type Log = Rc<RefCell<Vec<String>>>;

fn window() -> Window {
    let root = root();
    for name in ["a", "b", "c", "d"] {
        fs::write(root.path().join("home").join(name), "").unwrap();
    }
    Window::open(root, "home")
}

/// A prompt that writes down what it is told.
fn spec(style: Style, text: &str, log: &Log) -> Spec {
    let (changed, accepted, cancelled) = (log.clone(), log.clone(), log.clone());
    Spec {
        style,
        label: "rename".into(),
        text: text.into(),
        placeholder: "new name".into(),
        hint: "Enter rename · Esc cancel".into(),
        on_change: Some(Rc::new(move |_, text, _| changed.borrow_mut().push(format!("change {text}")))),
        on_accept: Some(Rc::new(move |_, answer, _| {
            let row = answer.item.as_ref().map(|i| i.text.as_str());
            accepted.borrow_mut().push(format!("accept {} {row:?} {}", answer.text, answer.picked));
        })),
        on_cancel: Some(Rc::new(move |_, _| cancelled.borrow_mut().push("cancel".into()))),
        ..Spec::default()
    }
}

fn open(w: &mut Window, spec: Spec) {
    w.rt.update(|s, tx| s.open_prompt(spec, tx));
    w.settle();
}

fn items(names: &[&str]) -> Vec<Item> {
    names.iter().map(|n| Item { text: (*n).into(), ..Item::default() }).collect()
}

/// A palette of rows that stay whatever is typed.
fn open_list(w: &mut Window, log: &Log, rows: &[&str]) {
    let mut spec = spec(Style::Palette, "", log);
    let rows = items(rows);
    spec.on_change = Some(Rc::new(move |s: &mut Scout, _: &str, _: &mut Tx| {
        s.prompt.as_mut().unwrap().picker.set_items(rows.clone());
    }));
    open(w, spec);
}

fn selected(w: &Window) -> String {
    w.rt.state.prompt.as_ref().unwrap().picker.selected().unwrap().text.clone()
}

#[test]
fn a_bar_takes_typing_and_gives_the_keys_back() {
    let (mut w, log) = (window(), Log::default());
    open(&mut w, spec(Style::Bar, "", &log));
    assert!(w.shows_anywhere("rename"));
    w.keys("jx");
    assert_eq!((w.typed(), w.under_cursor()), ("jx", "a".into()));
    // Enter and the keys after it in the same frame.
    w.burst(&[plain('y'), (Key::Enter, Mods::NONE), plain('j'), plain('j')]);
    assert!(w.rt.state.prompt.is_none());
    assert_eq!(w.under_cursor(), "c");
    assert_eq!(*log.borrow(), ["change ", "change j", "change jx", "change jxy", "accept jxy None false"]);
    let [_, bar, ..] = {
        open(&mut w, spec(Style::Bar, "", &log));
        w.rect("prompt").unwrap()
    };
    assert!(bar < w.rect("status").unwrap()[1], "the status bar stays in view below it");
}

#[test]
fn escape_and_backspace_on_nothing_cancel() {
    let (mut w, log) = (window(), Log::default());
    open(&mut w, spec(Style::Bar, "x", &log));
    w.burst(&[(Key::Escape, Mods::NONE), plain('j')]);
    assert_eq!((w.rt.state.prompt.is_none(), w.under_cursor()), (true, "b".into()));
    open(&mut w, spec(Style::Bar, "x", &log));
    w.press(Key::Backspace, Mods::NONE);
    assert_eq!(w.typed(), "");
    w.press(Key::Backspace, Mods::NONE);
    assert!(w.rt.state.prompt.is_none());
    assert_eq!(*log.borrow(), ["change x", "cancel", "change x", "change ", "cancel"]);
}

#[test]
fn a_selection_is_typed_over() {
    let (mut w, log) = (window(), Log::default());
    open(&mut w, Spec { selection: Some(0..5), ..spec(Style::Bar, "notes.md", &log) });
    w.keys("to");
    assert_eq!(w.typed(), "to.md");
    w.ctrl('a');
    w.keys("é");
    assert_eq!(w.typed(), "é");
}

#[test]
fn edits_as_qt_does() {
    let (mut w, log) = (window(), Log::default());
    let text = "one-two.tar.gz";
    let mut after = |keys: &[(Key, Mods)]| {
        open(&mut w, spec(Style::Bar, text, &log));
        w.burst(keys);
        let copied = w.rt.take_copy_request().map(|c| c.content().text().to_owned());
        w.keys("|");
        let typed = w.typed().to_owned();
        w.press(Key::Escape, Mods::NONE);
        (typed, copied)
    };
    let home = (Key::Home, Mods::NONE);
    let ctrl = |key| (key, CTRL);
    assert_eq!(after(&[ctrl(Key::Left), ctrl(Key::Left)]).0, "one-two.tar|.gz");
    assert_eq!(after(&[home.clone(), ctrl(Key::Right), ctrl(Key::Right)]).0, "one-|two.tar.gz");
    assert_eq!(after(&[ctrl(Key::Backspace)]).0, "one-two.tar.|");
    assert_eq!(after(&[home.clone(), ctrl(Key::Delete)]).0, "|-two.tar.gz");
    assert_eq!(after(&[home.clone(), ctrl(Key::Command('e'))]).0, "one-two.tar.gz|");
    assert_eq!(after(&[home.clone(), ctrl(Key::Command('d'))]).0, "|ne-two.tar.gz");
    let shifted = Mods { shift: true, ..CTRL };
    assert_eq!(after(&[(Key::Left, shifted), (Key::Left, shifted)]).0, "one-two.tar|");
    let to_end = after(&[home.clone(), ctrl(Key::Right), ctrl(Key::Command('k'))]);
    assert_eq!(to_end, ("one|".into(), Some("-two.tar.gz".into())));
    assert_eq!(after(&[ctrl(Key::Command('u'))]), ("|".into(), Some(text.into())));
    let cut = after(&[home, (Key::Right, SHIFT), (Key::Delete, SHIFT)]);
    assert_eq!(cut, ("|ne-two.tar.gz".into(), Some("o".into())));
    assert_eq!(after(&[ctrl(Key::Command('n')), ctrl(Key::Command('y'))]).0, "one-two.tar.gz|");
}

#[test]
fn pasting_and_input_methods() {
    let (mut w, log) = (window(), Log::default());
    open(&mut w, spec(Style::Bar, "", &log));
    w.rt.paste("two\nlines");
    w.settle();
    assert!(!w.typed().contains('\n'), "{:?}", w.typed());
    w.ctrl('a');
    w.rt.ime(Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
    w.settle();
    let changes = log.borrow().len();
    // Enter belongs to the input method while it composes.
    w.press(Key::Enter, Mods::NONE);
    assert!(w.rt.state.prompt.is_some());
    w.rt.ime(Ime::Commit("你".into()));
    w.settle();
    assert_eq!(w.typed(), "你");
    assert_eq!(log.borrow()[changes..], ["change 你"]);
}

#[test]
fn rows_move_with_the_keys_and_the_mouse() {
    let (mut w, log) = (window(), Log::default());
    open_list(&mut w, &log, &["r0", "r1", "r2", "r3"]);
    let mut selects = |keys: &[(Key, Mods)], row: &str| {
        w.burst(keys);
        assert_eq!(selected(&w), row, "{keys:?}");
    };
    selects(&[(Key::Up, Mods::NONE)], "r3");
    selects(&[(Key::Down, Mods::NONE), (Key::Down, Mods::NONE)], "r1");
    selects(&[(Key::Command('n'), CTRL)], "r2");
    selects(&[(Key::Command('j'), CTRL)], "r3");
    selects(&[(Key::Command('p'), CTRL)], "r2");
    selects(&[(Key::Command('k'), CTRL)], "r1");
    selects(&[(Key::Tab, Mods::NONE)], "r2");
    selects(&[(Key::Tab, SHIFT)], "r1");
    selects(&[(Key::PageDown, Mods::NONE), (Key::PageUp, Mods::NONE)], "r1");
    assert_eq!(w.under_cursor(), "a");
    w.click_on("card", "item-3", Mods::NONE);
    assert_eq!(selected(&w), "r3");
    w.keys("typed");
    assert_eq!(w.typed(), "typed", "a click leaves the typing where it was");
    w.click_on("card", "item-2", Mods::NONE);
    w.click_on("card", "item-2", Mods::NONE);
    assert!(w.rt.state.prompt.is_none());
    assert_eq!(log.borrow().last().unwrap(), "accept typed Some(\"r2\") true");
}

#[test]
fn the_wheel_scrolls_rows_three_at_a_time() {
    let (mut w, log) = (window(), Log::default());
    let names: Vec<String> = (0..40).map(|i| format!("r{i}")).collect();
    open_list(&mut w, &log, &names.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(w.shows_anywhere("r11") && !w.shows_anywhere("r12"));
    let [x, y, _, row] = w.rect("item-2").unwrap();
    w.rt.wheel_xy(x + 5.0, y + 5.0, 0.0, -3.0 * row);
    w.settle();
    assert!(!w.shows_anywhere("r2") && w.shows_anywhere("r3") && w.shows_anywhere("r14"));
    assert_eq!(selected(&w), "r0");
    w.press(Key::Up, Mods::NONE);
    assert!(w.shows_anywhere("r39") && w.shows_anywhere("r28") && !w.shows_anywhere("r27"));
}

#[test]
fn a_click_beside_the_card_closes_it() {
    let (mut w, log) = (window(), Log::default());
    open_list(&mut w, &log, &["r0"]);
    let [x, y, width, _] = w.rect("card").unwrap();
    w.click(x + width / 2.0, y + 3.0);
    assert!(w.rt.state.prompt.is_some());
    w.click(x - 20.0, y + 60.0);
    assert!(w.rt.state.prompt.is_none());
    assert_eq!(*log.borrow(), ["cancel"]);
    assert_eq!(w.under_cursor(), "a", "the click doesn't reach the files behind");
    w.keys("j");
    assert_eq!(w.under_cursor(), "b");
}

#[test]
fn clicking_a_file_keeps_an_open_bar() {
    let (mut w, log) = (window(), Log::default());
    open(&mut w, spec(Style::Bar, "", &log));
    let [x, y, width, _] = w.rect("current").unwrap();
    let row = w.rt.state.look.row_height();
    w.click(x + width / 2.0, y + 2.5 * row);
    assert_eq!(w.under_cursor(), "c");
    w.keys("jj");
    assert_eq!((w.typed(), w.under_cursor()), ("jj", "c".into()));
}

fn question(log: &Log, count: usize) -> Question {
    let (yes, no) = (log.clone(), log.clone());
    let names: Vec<String> = (0..count).map(|i| format!("r{i}")).collect();
    Question {
        title: "Delete permanently?".into(),
        meta: format!("{count} items"),
        items: items(&names.iter().map(String::as_str).collect::<Vec<_>>()),
        body: "Everything goes.".into(),
        yes: "delete".into(),
        accept: Rc::new(move |_, _| yes.borrow_mut().push("yes".into())),
        reject: Some(Rc::new(move |_, _| no.borrow_mut().push("no".into()))),
    }
}

#[test]
fn a_question_takes_one_key() {
    let (mut w, log) = (window(), Log::default());
    let mut answer = |key: Key, mods: Mods| {
        let question = question(&log, 1);
        w.rt.update(|s, tx| s.ask(question, tx));
        w.burst(&[(key, mods), plain('j')]);
        assert!(w.rt.state.prompt.is_none());
        std::mem::take(&mut *log.borrow_mut())
    };
    let text = |s: &str| Key::Text(s.into());
    assert_eq!(answer(text("y"), Mods::NONE), ["yes"]);
    assert_eq!(answer(text("Y"), SHIFT), ["yes"]);
    assert_eq!(answer(text("n"), Mods::NONE), ["no"]);
    assert_eq!(answer(Key::Enter, Mods::NONE), ["no"]);
    assert!(answer(Key::Escape, Mods::NONE).is_empty(), "as the Qt window: Escape says nothing");
    // The j typed after each answer moved the cursor.
    assert_eq!(w.under_cursor(), "d");
}

#[test]
fn a_question_ignores_other_keys_and_shortens_long_lists() {
    let (mut w, log) = (window(), Log::default());
    let ask = |w: &mut Window, count| {
        let question = question(&log, count);
        w.rt.update(|s, tx| s.ask(question, tx));
        w.settle();
    };
    ask(&mut w, 9);
    assert!(
        w.shows_anywhere("Delete permanently?")
            && w.shows_anywhere("9 items")
            && w.shows_anywhere("r8")
            && !w.shows_anywhere("+1 more")
    );
    w.burst(&[(Key::Down, Mods::NONE), (Key::Command('y'), CTRL), (Key::Tab, Mods::NONE), (Key::Backspace, Mods::NONE)]);
    w.click_on("card", "item-2", Mods::NONE);
    assert!(w.rt.state.prompt.is_some());
    w.keys("n");
    ask(&mut w, 10);
    assert!(w.shows_anywhere("r7") && !w.shows_anywhere("r8") && w.shows_anywhere("+2 more"));
    w.keys("n");
    ask(&mut w, 0);
    assert!(w.shows_anywhere("Everything goes."));
    w.keys("y");
    assert_eq!(*log.borrow(), ["no", "no", "yes"]);
}

#[test]
fn cards_stay_inside_small_windows() {
    let (mut w, log) = (window(), Log::default());
    let names: Vec<String> = (0..40).map(|i| format!("row {i} with a long name {}", "x".repeat(200))).collect();
    open_list(&mut w, &log, &names.iter().map(String::as_str).collect::<Vec<_>>());
    for size in [(1200.0, 720.0), (700.0, 400.0), (480.0, 300.0)] {
        w.rt.set_viewport(size, 1.0);
        w.settle();
        let [x, y, width, height] = w.rect("card").unwrap();
        assert!(x >= 40.0 && x + width <= size.0 - 40.0, "{size:?}: {x} {width}");
        assert!(y >= w.rect("header").unwrap()[1] && y + height <= w.rect("status").unwrap()[1], "{size:?}: {y} {height}");
        w.press(Key::Up, Mods::NONE);
        let picker = &w.rt.state.prompt.as_ref().unwrap().picker;
        let [_, row, _, row_height] = w.rect(&format!("item-{}", picker.selected_row())).unwrap();
        assert!(row + row_height <= y + height, "{size:?}: the selected row is in the card");
    }
}

#[test]
fn a_prompt_opened_by_an_answer_stays() {
    let (mut w, log) = (window(), Log::default());
    let next = spec(Style::Bar, "second ", &log);
    let mut first = spec(Style::Palette, "", &log);
    first.on_accept = Some(Rc::new(move |s, _, tx| s.open_prompt(next.clone(), tx)));
    open(&mut w, first);
    w.burst(&[(Key::Enter, Mods::NONE), plain('x')]);
    assert_eq!(w.typed(), "second x");
}
