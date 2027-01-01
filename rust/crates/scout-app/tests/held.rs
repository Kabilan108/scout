//! What a key does while it is held, or when the system repeats it because the release came late.

mod common;

use std::fs;
use std::sync::mpsc::channel;

use common::{CTRL, Window, places, root};
use rune::clipboard::memory;
use rune::{Key, KeyEvent, Mods};
use scout_app::dialog::dialog_app;
use scout_core::chooser::{ChooserMode, ChooserRequest};
use scout_service::Reply;

const NONE: Mods = Mods::NONE;

fn tree() -> tempfile::TempDir {
    let root = root();
    let home = root.path().join("home");
    fs::create_dir_all(home.join("alpha/deep")).unwrap();
    for file in ["alpha/deep/one", "b", "c", "d", "e", "f"] {
        fs::write(home.join(file), "text").unwrap();
    }
    root
}

fn open() -> Window {
    let mut w = Window::open(tree(), "home");
    w.rt.use_clipboard(&memory());
    w
}

fn text(c: &str) -> Key {
    Key::Text(c.into())
}

fn trashed(w: &Window) -> usize {
    fs::read_dir(w.path("Trash/files")).map_or(0, Iterator::count)
}

#[test]
fn moves_go_on_while_a_key_is_held() {
    let mut w = open();
    w.hold(text("j"), NONE, 3);
    assert_eq!(w.under_cursor(), "e");
    w.hold(Key::Up, NONE, 1);
    assert_eq!(w.under_cursor(), "c");
    w.keys("2");
    w.hold(text("j"), NONE, 1);
    assert_eq!(w.under_cursor(), "f", "a count is for the press alone");
    w.keys("gg");
    w.hold(text(" "), NONE, 2);
    assert_eq!(w.rt.state.marks.len(), 3);
}

#[test]
fn one_press_trashes_once() {
    let mut w = open();
    w.keys("j");
    w.hold(Key::Delete, NONE, 3);
    assert_eq!((trashed(&w), w.names()), (1, ["alpha", "c", "d", "e", "f"].map(String::from).to_vec()));
    w.press(Key::Delete, NONE);
    assert_eq!(trashed(&w), 2, "each press counts");
}

#[test]
fn a_repeat_finishes_no_sequence() {
    let mut w = open();
    w.keys("jyy");
    w.press(Key::Delete, NONE);
    w.hold(text("u"), NONE, 2);
    assert_eq!(trashed(&w), 1, "u alone undoes nothing");
    w.keys("u");
    assert_eq!(trashed(&w), 0, "a second press does");
    w.keys("jyyh");
    w.go("home/alpha");
    w.hold(text("p"), NONE, 2);
    assert_eq!(w.names(), ["deep"], "p alone pastes nothing");
    w.keys("p");
    assert_eq!(w.names().len(), 2);
}

#[test]
fn undo_and_paste_happen_once_per_press() {
    let mut w = open();
    w.keys("j");
    w.press(Key::Delete, NONE);
    w.press(Key::Delete, NONE);
    w.hold(text("z"), CTRL, 3);
    assert_eq!(trashed(&w), 1);
    w.keys("yy");
    let before = w.names().len();
    w.hold(text("v"), CTRL, 3);
    assert_eq!(w.names().len(), before + 1);
}

#[test]
fn a_held_key_closes_one_tab_and_no_window() {
    let mut w = open();
    w.ctrl('t');
    w.ctrl('t');
    w.hold(text("q"), NONE, 5);
    assert_eq!(w.rt.state.tabs.count(), 2);
    assert_eq!(w.rt.take_shell_request(), None);
    w.keys("w");
    w.hold(text("q"), NONE, 2);
    assert_eq!(w.rt.state.tabs.count(), 2, "it closed the task list");
}

#[test]
fn a_question_takes_no_repeated_answer() {
    let mut w = open();
    w.keys("jd");
    w.hold(text("X"), NONE, 2);
    assert!(w.rt.state.prompt.is_some(), "it still asks");
    w.hold(Key::Escape, NONE, 2);
    assert!(w.rt.state.prompt.is_none());
    assert!(w.path("home/b").exists());
}

#[test]
fn text_prompts_keep_their_repeat() {
    let mut w = open();
    w.keys("a");
    w.hold(text("x"), NONE, 3);
    assert_eq!(w.rt.state.prompt.as_ref().unwrap().edit.text, "xxxx");
    w.press(Key::Escape, NONE);
    w.ctrl('k');
    let at = |w: &Window| w.rt.state.prompt.as_ref().unwrap().picker.selected_row();
    let before = at(&w);
    w.hold(Key::Down, NONE, 3);
    assert_eq!(at(&w), before + 4);
    w.press(Key::Escape, NONE);
    w.keys("gg");
    w.keys("f");
    w.hold(Key::Enter, NONE, 3);
    assert!(w.rt.state.prompt.is_none());
    assert_eq!(w.rt.state.current.path, w.path("home"), "the Enter that closes the filter enters nothing");
}

#[test]
fn a_held_backspace_empties_a_prompt_and_stays() {
    let mut w = open();
    w.keys("/ab");
    w.hold(Key::Backspace, NONE, 5);
    assert!(w.rt.state.prompt.as_ref().is_some_and(|prompt| prompt.edit.text.is_empty()));
    assert_eq!(w.rt.state.current.path, w.path("home"));
    w.press(Key::Backspace, NONE);
    assert!(w.rt.state.prompt.is_none(), "a press closes it");
}

#[test]
fn a_held_tab_leaves_the_name_once() {
    let root = tree();
    let folder = root.path().join("home");
    let request = ChooserRequest {
        mode: ChooserMode::Save,
        current_name: "new".into(),
        current_folder: folder,
        ..ChooserRequest::default()
    };
    let app = dialog_app(places(root.path()), request, Reply::new(|_| ()), None);
    let mut w = Window::of(root, app);
    let naming = |w: &Window| w.rt.state.dialog.as_ref().unwrap().naming;
    let before = naming(&w);
    w.hold(Key::Tab, NONE, 1);
    assert_ne!(naming(&w), before);
    w.hold(Key::Tab, NONE, 1);
    assert_eq!(naming(&w), before);
}

#[test]
fn a_held_key_never_answers_the_save_dialog() {
    let root = tree();
    let (send, answers) = channel();
    let folder = root.path().join("home");
    let request = ChooserRequest {
        mode: ChooserMode::Save,
        current_name: "report.pdf".into(),
        current_folder: folder,
        ..ChooserRequest::default()
    };
    let app = dialog_app(places(root.path()), request, Reply::new(move |answer| send.send(answer).unwrap()), None);
    let mut w = Window::of(root, app);
    let name = |w: &Window| w.rt.state.dialog.as_ref().unwrap().name.as_ref().unwrap().text.clone();
    let replace = |w: &mut Window, by: &str| {
        w.ctrl('a');
        w.keys(by);
        assert_eq!(name(w), by);
    };
    assert!(w.rt.state.dialog.as_ref().unwrap().naming);
    // Enter on a folder's name goes into it and puts the suggested name back, which a repeat would then save.
    replace(&mut w, "alpha");
    w.hold(Key::Enter, NONE, 2);
    assert_eq!((w.rt.state.current.path.clone(), name(&w)), (w.path("home/alpha"), "report.pdf".to_owned()));
    // Escape calls off the question about replacing a file, and not the dialog too.
    replace(&mut w, "../b");
    w.press(Key::Enter, NONE);
    assert!(w.rt.state.prompt.is_some());
    w.hold(Key::Escape, NONE, 2);
    assert!(w.rt.state.prompt.is_none());
    assert!(answers.try_recv().is_err());
    w.press(Key::Tab, NONE);
    replace(&mut w, "new.txt");
    w.press(Key::Enter, NONE);
    assert!(answers.try_recv().is_ok(), "a press saves");
}

/// Entering a folder must not go on to the first file in it.
#[test]
fn a_held_key_enters_folders_and_opens_no_file() {
    let request = || ChooserRequest { mode: ChooserMode::Open, ..ChooserRequest::default() };
    for (key, below) in [(text("l"), "home/alpha/deep"), (Key::Right, "home/alpha/deep"), (Key::Enter, "home/alpha")] {
        let root = tree();
        let (send, answers) = channel();
        let request = ChooserRequest { current_folder: root.path().join("home"), ..request() };
        let app = dialog_app(places(root.path()), request, Reply::new(move |answer| send.send(answer).unwrap()), None);
        let mut w = Window::of(root, app);
        w.hold(key.clone(), NONE, 5);
        assert_eq!(w.rt.state.current.path, w.path(below), "{key:?}");
        assert!(answers.try_recv().is_err(), "{key:?} chose a file");
        w.go("home/alpha/deep");
        w.press(key, NONE);
        assert!(answers.try_recv().is_ok(), "a press still chooses");
    }
}

/// The move is recorded but not applied yet, so the cursor still seems to be on the folder.
#[test]
fn a_held_key_opens_no_file_that_a_move_is_about_to_reach() {
    let request = ChooserRequest { mode: ChooserMode::Open, ..ChooserRequest::default() };
    for key in [text("l"), Key::Right, Key::Enter] {
        let root = tree();
        let (send, answers) = channel();
        let request = ChooserRequest { current_folder: root.path().join("home"), ..request.clone() };
        let app = dialog_app(places(root.path()), request, Reply::new(move |answer| send.send(answer).unwrap()), None);
        let mut w = Window::of(root, app);
        w.keys("gg");
        assert_eq!(w.under_cursor(), "alpha");
        w.rt.key(KeyEvent { key: text("j"), mods: NONE });
        w.rt.repeat_key(KeyEvent { key: key.clone(), mods: NONE });
        w.settle();
        assert_eq!(w.under_cursor(), "b", "{key:?}");
        assert!(answers.try_recv().is_err(), "{key:?} chose a file");
    }
}

/// Until a paste has read the clipboard, or for a second, other keys wait.
#[test]
fn a_held_key_opens_no_file_that_a_waiting_move_leads_to() {
    let request = ChooserRequest { mode: ChooserMode::Open, ..ChooserRequest::default() };
    for key in [text("l"), Key::Right, Key::Enter] {
        let root = tree();
        let (send, answers) = channel();
        let request = ChooserRequest { current_folder: root.path().join("home"), ..request.clone() };
        let app = dialog_app(places(root.path()), request, Reply::new(move |answer| send.send(answer).unwrap()), None);
        let mut w = Window::of(root, app);
        w.keys("gg");
        for c in ["p", "p", "j"] {
            w.rt.key(KeyEvent { key: text(c), mods: NONE });
        }
        assert_eq!(w.under_cursor(), "alpha", "the move waits for a clipboard that never answers");
        w.rt.repeat_key(KeyEvent { key: key.clone(), mods: NONE });
        w.wait(1.5);
        assert_eq!(w.under_cursor(), "b", "{key:?}");
        assert!(answers.try_recv().is_err(), "{key:?} chose a file");
    }
}
