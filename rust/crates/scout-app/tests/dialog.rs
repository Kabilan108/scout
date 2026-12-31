//! File dialogs without a bus or a display: what the user presses, sees and gets back.

mod common;

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use common::{ALT, CTRL, SHIFT, Window, places, plain, root};
use rune::{Key, Mods, Shell};
use scout_app::dialog::dialog_app;
use scout_core::chooser::{Choice, ChooserMode, ChooserRequest, ChooserResult, FileFilter, FilterRule};
use scout_core::theme::{Palette, contrast};
use scout_service::{Answer, Reply};

const NONE: Mods = Mods::NONE;

/// A dialog on home, which holds alpha/one.md, beta/, file2.txt and notes.md.
struct Dialog {
    w: Window,
    answers: Receiver<Answer>,
}

fn tree() -> tempfile::TempDir {
    let root = root();
    let home = root.path().join("home");
    for folder in ["alpha", "beta"] {
        fs::create_dir(home.join(folder)).unwrap();
    }
    for file in ["notes.md", "file2.txt", "alpha/one.md"] {
        fs::write(home.join(file), "text").unwrap();
    }
    root
}

fn ask_in(root: tempfile::TempDir, mut request: ChooserRequest) -> Dialog {
    if request.current_folder.as_os_str().is_empty() {
        request.current_folder = root.path().join("home");
    }
    let (send, answers) = channel();
    let app = dialog_app(places(root.path()), request, Reply::new(move |answer| send.send(answer).unwrap()), None);
    Dialog { w: Window::of(root, app), answers }
}

#[test]
fn a_dialog_opened_on_a_file_shows_it_however_early_the_listing_comes() {
    let root = tree();
    for i in 0..500 {
        fs::write(root.path().join(format!("home/x{i:03}")), "").unwrap();
    }
    let file = root.path().join("home/x250");
    let request = ChooserRequest { mode: ChooserMode::Save, current_file: Some(file), ..ChooserRequest::default() };
    let app = dialog_app(places(root.path()), request, Reply::new(|_| ()), None);
    let mut w = Window::listed_first(root, app, scout_app::window::SIZE);
    w.frame();
    assert_eq!(w.under_cursor(), "x250");
    let [_, top, _, height] = w.rect("current").unwrap();
    assert!((top..top + height).contains(&w.row_at("x250").1));
}

fn ask(request: ChooserRequest) -> Dialog {
    ask_in(tree(), request)
}

fn save(name: &str) -> ChooserRequest {
    ChooserRequest { mode: ChooserMode::Save, current_name: name.into(), ..ChooserRequest::default() }
}

fn filters() -> Vec<FileFilter> {
    vec![
        FileFilter { name: "Markdown".into(), rules: vec![FilterRule::Glob("*.md".into())] },
        FileFilter { name: "Text".into(), rules: vec![FilterRule::Mime("text/plain".into())] },
    ]
}

impl Dialog {
    fn home(&self, below: &str) -> PathBuf {
        self.w.path("home").join(below)
    }
    fn enter(&mut self) {
        self.w.press(Key::Enter, NONE);
    }
    fn typed(&self) -> &str {
        &self.name().text
    }
    fn name(&self) -> &rune::TextEdit {
        self.w.rt.state.dialog.as_ref().unwrap().name.as_ref().unwrap()
    }
    /// Replaces what the name field holds, as Ctrl-a and typing do.
    fn retype(&mut self, name: &str) {
        self.w.ctrl('a');
        self.w.keys(name);
        assert_eq!(self.typed(), name);
    }
    #[track_caller]
    fn is_open(&mut self) {
        assert!(self.answers.try_recv().is_err(), "it was answered");
        assert_eq!(self.w.rt.take_shell_request(), None, "it is closing");
    }
    /// The answer. The window has to close, and nothing it does until it is gone may answer again.
    #[track_caller]
    fn answer(mut self) -> Answer {
        let answer = self.answers.try_recv().expect("no answer");
        assert_eq!(self.w.rt.take_shell_request(), Some(Shell::Close));
        self.w.burst(&[(Key::Enter, NONE), plain('y'), (Key::Enter, CTRL), (Key::Escape, NONE), plain('q')]);
        self.w.rt.request_close();
        drop(self.w);
        assert!(self.answers.try_recv().is_err(), "answered twice");
        answer
    }
    /// The answer once the display has closed the window as asked.
    #[track_caller]
    fn answer_from_closing(mut self) -> Answer {
        assert_eq!(self.w.rt.take_shell_request(), Some(Shell::Close));
        self.w.rt.request_close();
        self.answers.try_recv().expect("no answer")
    }
    #[track_caller]
    fn paths(self) -> Vec<PathBuf> {
        match self.answer() {
            Answer::Accepted(result) => result.paths,
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn opening_a_file_with_a_filter() {
    let mut d = ask(ChooserRequest { filters: filters(), current_filter: Some(0), ..ChooserRequest::default() });
    assert_eq!(d.w.names(), ["alpha", "beta", "notes.md"]);
    d.w.keys("G");
    assert_eq!(d.w.under_cursor(), "notes.md");
    let path = d.home("notes.md");
    d.enter();
    assert_eq!(d.answer(), Answer::Accepted(ChooserResult { paths: vec![path], filter: Some(0), choices: vec![] }));
}

#[test]
fn choosing_a_folder() {
    let mut d = ask(ChooserRequest { directory: true, ..ChooserRequest::default() });
    assert_eq!(d.w.names(), ["alpha", "beta"], "files are hidden");
    assert!(d.w.shows("dialog-accept", "Select “~”"));
    d.w.keys("l");
    assert_eq!(d.w.rt.state.current.path, d.home("alpha"));
    assert!(d.w.shows("dialog-accept", "Select “alpha”"));
    let alpha = d.home("alpha");
    d.w.press(Key::Enter, CTRL);
    assert_eq!(d.paths(), [alpha]);
}

#[test]
fn saving_asks_before_replacing() {
    let root = tree();
    let beta = root.path().join("home/beta");
    let mut d = ask_in(root, ChooserRequest { current_folder: beta.clone(), ..save("report.pdf") });
    assert_eq!(d.w.rt.state.current.path, beta);
    assert_eq!(d.name().selected(), "report", "ready to be typed over");
    d.retype("../notes.md");
    d.enter();
    assert!(d.w.shows("card", "Replace notes.md?"));
    assert!(d.w.shows("card", "A file with that name already exists in ~."));
    d.w.keys("n");
    d.is_open();
    d.w.keys("x");
    assert_eq!(d.typed(), "../notes.mdx", "the keys are back in the name field");
    d.retype("fresh.txt");
    d.enter();
    assert_eq!(d.paths(), [beta.join("fresh.txt")]);
}

#[test]
fn escape_cancels() {
    let mut d = ask(ChooserRequest::default());
    d.w.press(Key::Escape, NONE);
    assert_eq!(d.answer(), Answer::Cancelled);
}

#[test]
fn escape_clears_marks_and_filters_first() {
    let mut d = ask(ChooserRequest { multiple: true, ..ChooserRequest::default() });
    d.w.keys(" ");
    d.w.press(Key::Escape, NONE);
    d.is_open();
    assert!(d.w.rt.state.marks.is_empty());
    d.w.run("filter md");
    d.w.press(Key::Escape, NONE);
    d.is_open();
    d.w.keys("g");
    d.w.press(Key::Escape, NONE);
    d.is_open();
    d.w.press(Key::Escape, NONE);
    assert_eq!(d.answer(), Answer::Cancelled);
}

#[test]
fn every_way_to_close_answers_once() {
    type Way = (&'static str, fn(&mut Window));
    let ways: [Way; 5] = [
        ("the window manager", |w| {
            w.rt.request_close();
        }),
        ("q", |w| {
            w.keys("q");
            assert_eq!(w.rt.take_shell_request(), Some(Shell::Close));
            w.rt.request_close();
        }),
        ("the button", |w| w.click_on("dialog-cancel")),
        ("the caller", |w| w.rt.update(|s, tx| s.cancel_dialog(tx))),
        ("the caller, twice", |w| {
            w.rt.update(|s, tx| s.cancel_dialog(tx));
            w.rt.update(|s, tx| s.cancel_dialog(tx));
        }),
    ];
    for (name, close) in ways {
        for request in [ChooserRequest::default(), save("notes.md")] {
            let saves = request.mode == ChooserMode::Save;
            let mut d = ask(request);
            if saves {
                if name == "q" {
                    continue;
                }
                d.enter();
                assert!(d.w.rt.state.prompt.is_some(), "a question is open");
                if name == "the button" {
                    d.w.press(Key::Escape, NONE);
                }
            }
            close(&mut d.w);
            assert_eq!(d.answers.try_recv(), Ok(Answer::Cancelled), "{name}");
            d.w.rt.request_close();
            drop(d.w);
            assert!(d.answers.try_recv().is_err(), "{name} answered twice");
        }
    }
}

#[test]
fn a_dialog_that_never_opens_fails() {
    let (send, answers) = channel();
    let root = tree();
    drop(dialog_app(places(root.path()), ChooserRequest::default(), Reply::new(move |answer| send.send(answer).unwrap()), None));
    assert_eq!(answers.try_recv(), Ok(Answer::Failed));
}

#[test]
fn choosing_several() {
    let several = || ChooserRequest { multiple: true, ..ChooserRequest::default() };
    let mut d = ask(several());
    d.w.keys("G k ");
    let both = vec![d.home("file2.txt"), d.home("notes.md")];
    let mut marked = d.w.rt.state.marks.paths();
    marked.sort();
    assert_eq!(marked, both);
    d.w.keys("gg");
    d.enter();
    let mut chosen = d.paths();
    chosen.sort();
    assert_eq!(chosen, both, "Enter on a folder still takes the marked files");

    let mut d = ask(several());
    d.w.keys(" G");
    d.w.press(Key::Enter, CTRL);
    d.is_open();
    assert_eq!(d.w.message(), "pick a file", "only a folder is marked");
    d.w.keys("gg");
    d.w.keys("l");
    assert_eq!(d.w.rt.state.current.path, d.home("alpha"), "l still goes into folders");

    let mut d = ask(ChooserRequest { directory: true, ..several() });
    d.w.keys("  ");
    let folders = vec![d.home("alpha"), d.home("beta")];
    d.w.press(Key::Enter, CTRL);
    assert_eq!(d.paths(), folders);
}

#[test]
fn only_one_file_unless_several_are_asked_for() {
    let mut d = ask(ChooserRequest::default());
    d.w.press(Key::Enter, CTRL);
    d.is_open();
    assert_eq!(d.w.message(), "pick a file");
    d.w.keys("G k ");
    d.w.keys("G");
    let last = d.home("notes.md");
    d.w.press(Key::Enter, CTRL);
    assert_eq!(d.paths(), [last], "marks don't count");
}

#[test]
fn a_double_click_and_the_button_choose() {
    let row = |d: &Dialog, name: &str| {
        let [x, y, _, h] = d.w.texts_in("current").into_iter().find(|(text, _)| text == name).unwrap().1;
        (x + 3.0, y + h / 2.0)
    };
    let mut d = ask(ChooserRequest::default());
    let (x, y) = row(&d, "file2.txt");
    d.w.click(x, y);
    d.is_open();
    d.w.wait(1.0);
    let file = d.home("file2.txt");
    // Without settling in between, which can take longer than a double click may.
    d.w.rt.pointer_down(x, y);
    d.w.frame();
    d.w.rt.pointer_up(x, y);
    d.w.frame();
    d.w.click(x, y);
    assert_eq!(d.paths(), [file]);

    let mut d = ask(ChooserRequest::default());
    let (x, y) = row(&d, "notes.md");
    d.w.click(x, y);
    let file = d.home("notes.md");
    d.w.click_on("dialog-accept");
    assert_eq!(d.paths(), [file]);
}

#[test]
fn file_types_go_around() {
    let mut d = ask(ChooserRequest { filters: filters(), ..ChooserRequest::default() });
    let files = |d: &Dialog| d.w.names().split_off(2);
    assert_eq!(files(&d), ["notes.md"], "the first filter is on when none is asked for");
    d.w.keys("G");
    let alt_f = (Key::Text("f".into()), ALT);
    d.w.press(alt_f.0.clone(), alt_f.1);
    assert_eq!(files(&d), ["file2.txt", "notes.md"], "markdown is text too");
    assert_eq!(d.w.under_cursor(), "notes.md", "the cursor stays on its file");
    assert!(d.w.shows("dialog-filter", "Text"));
    d.w.keys("k");
    d.w.press(alt_f.0.clone(), alt_f.1);
    assert_eq!((files(&d), d.w.under_cursor()), (vec!["notes.md".to_owned()], "notes.md".to_owned()));
    d.w.burst(&[alt_f.clone(), alt_f.clone(), alt_f]);
    d.w.keys("G");
    d.enter();
    let Answer::Accepted(result) = d.answer() else { panic!() };
    assert_eq!(result.filter, Some(1));
}

fn choices() -> Vec<Choice> {
    let options =
        [("utf8", "Unicode"), ("l1", "Latin 1"), ("l2", "Latin 2")].map(|(id, label)| (id.into(), label.into())).to_vec();
    let list = |id: &str, selected: &str| Choice {
        id: id.into(),
        label: "Encoding".into(),
        options: options.clone(),
        selected: selected.into(),
    };
    let check = |id: &str, selected: &str| Choice {
        id: id.into(),
        label: "Read only".into(),
        options: vec![],
        selected: selected.into(),
    };
    vec![list("enc", "l1"), list("odd", "nope"), check("ro", "true"), check("rw", "")]
}

#[test]
fn choices_are_shown_changed_and_returned() {
    let chosen = |d: Dialog| match d.answer() {
        Answer::Accepted(result) => result.choices.into_iter().map(|(id, on)| format!("{id}={on}")).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    let request = || ChooserRequest { choices: choices(), filters: filters(), ..ChooserRequest::default() };
    let mut d = ask(request());
    d.w.keys("G");
    d.enter();
    assert_eq!(chosen(d), ["enc=l1", "odd=utf8", "ro=true", "rw=false"]);

    let mut d = ask(request());
    d.w.click_on("dialog-choice-2");
    d.w.click_on("dialog-choice-3");
    d.w.click_on("dialog-choice-0");
    let texts: Vec<String> = d.w.texts_in("dialog-list").into_iter().map(|(text, _)| text).collect();
    assert_eq!(texts, ["Unicode", "Latin 1", "Latin 2"]);
    d.w.click_on("dialog-option-2");
    assert!(d.w.shows("dialog-choice-0", "Latin 2"));
    d.w.click_on("dialog-choice-1");
    d.w.burst(&[(Key::Down, NONE), (Key::Enter, NONE), plain('G')]);
    assert_eq!(d.w.under_cursor(), "notes.md", "keys are back in the files");
    d.w.click_on("dialog-choice-1");
    d.w.press(Key::Down, NONE);
    d.w.press(Key::Escape, NONE);
    d.is_open();
    d.w.click_on("dialog-choice-1");
    d.w.click(5.0, 100.0);
    assert!(d.w.rect("dialog-list").is_none(), "a click elsewhere closes the list");
    assert_eq!(d.w.under_cursor(), "notes.md", "and does nothing else");
    d.w.click_on("dialog-filter");
    d.w.click_on("dialog-option-1");
    assert_eq!(d.w.names().len(), 4);
    d.enter();
    assert_eq!(chosen(d), ["enc=l2", "odd=l1", "ro=false", "rw=true"]);
}

#[test]
fn tab_goes_between_the_name_and_the_files() {
    let mut d = ask(save("report.txt"));
    d.w.press(Key::Down, NONE);
    d.w.press(Key::Down, SHIFT);
    assert_eq!((d.w.under_cursor(), d.typed()), ("file2.txt".into(), "report.txt"), "arrows move in the files");
    d.w.press(Key::Up, NONE);
    d.w.press(Key::Tab, NONE);
    d.w.keys("k");
    assert_eq!((d.w.under_cursor(), d.typed()), ("alpha".into(), "report.txt"));
    d.w.press(Key::Tab, SHIFT);
    assert_eq!(d.name().selected(), "report.txt");
    d.w.keys("a b");
    assert_eq!(d.typed(), "a b", "space is no mark here");
    d.w.press(Key::Tab, NONE);
    d.w.keys("G");
    d.enter();
    d.is_open();
    assert_eq!((d.typed(), d.name().selected()), ("notes.md", "notes"), "opening a file takes its name");
    d.w.keys("todo");
    assert_eq!(d.typed(), "todo.md");
    let saved = d.home("todo.md");
    d.enter();
    assert_eq!(d.paths(), [saved]);
}

#[test]
fn the_name_leaves_other_keys_to_the_window() {
    let mut d = ask(ChooserRequest { filters: filters(), ..save("report.txt") });
    d.w.ctrl('h');
    assert!(d.w.rt.state.options.show_hidden);
    d.w.press(Key::PageDown, NONE);
    assert_eq!(d.w.under_cursor(), "notes.md");
    assert_eq!(d.name().selected(), "report");
    // A bug in the Qt build, kept: Alt-f types its letter here.
    d.w.press(Key::Text("f".into()), ALT);
    assert_eq!(d.typed(), "f.txt");
    d.w.ctrl('e');
    d.w.ctrl('u');
    assert_eq!(d.typed(), "", "the field's own keys stay");
    d.w.press(Key::Backspace, NONE);
    d.is_open();
    d.w.press(Key::Command('f'), CTRL);
    assert!(d.w.rt.state.prompt.is_some());
    d.w.keys("one");
    assert_eq!((d.w.typed(), d.typed()), ("one", ""), "the finder gets the letters");
    d.w.press(Key::Escape, NONE);
    d.w.keys("k");
    assert_eq!((d.w.under_cursor(), d.typed()), ("beta".into(), ""), "then keys go to the files");
}

#[test]
fn clicks_leave_the_keys_in_the_name() {
    let mut d = ask(ChooserRequest { choices: choices(), ..save("report.txt") });
    let [x, y, ..] = d.w.texts_in("current").into_iter().find(|(text, _)| text == "file2.txt").unwrap().1;
    d.w.click(x + 3.0, y + 3.0);
    d.w.click_on("dialog-choice-2");
    d.w.keys("x");
    assert_eq!((d.typed(), d.w.under_cursor()), ("x.txt", "file2.txt".into()));
    d.w.click_on("dialog-choice-0");
    d.w.press(Key::Down, NONE);
    d.enter();
    d.w.keys("y");
    assert_eq!(d.typed(), "xy.txt");
    d.w.press(Key::Tab, NONE);
    d.w.keys("k");
    d.w.click_on("dialog-name");
    d.w.keys("z");
    assert!(d.typed().contains('z'), "a click in the field takes the keys there: {}", d.typed());
}

#[test]
fn keys_in_one_frame_land_where_the_user_meant_them() {
    let text = |words: &str| words.chars().map(plain).collect::<Vec<_>>();
    let mut d = ask(ChooserRequest::default());
    let one = d.home("alpha/one.md");
    d.w.burst(&[plain('l'), (Key::Enter, NONE)]);
    assert_eq!(d.paths(), [one], "the listing is waited for");

    let mut d = ask(save("notes.md"));
    let notes = d.home("notes.md");
    d.w.burst(&[(Key::Enter, NONE), plain('y')]);
    assert_eq!(d.paths(), [notes]);

    let mut d = ask(save("notes.md"));
    d.w.burst(&[(Key::Enter, NONE), plain('n'), plain('x'), (Key::Tab, NONE), plain('G'), (Key::Tab, NONE), plain('z')]);
    d.is_open();
    assert_eq!((d.typed(), d.w.under_cursor()), ("z", "notes.md".into()));

    let mut d = ask(save("notes.md"));
    d.w.burst(&[(Key::Enter, NONE), (Key::Escape, NONE), plain('j')]);
    d.is_open();
    assert_eq!((d.typed(), d.w.under_cursor()), ("notes.md", "beta".into()));

    let mut d = ask(save("x"));
    let new = d.home("alpha/new.md");
    let keys =
        [vec![(Key::Command('a'), CTRL)], text("alpha"), vec![(Key::Enter, NONE), (Key::Command('a'), CTRL)], text("new.md")];
    d.w.burst(&keys.concat());
    assert_eq!(d.typed(), "new.md");
    d.enter();
    assert_eq!(d.paths(), [new], "a folder's name goes there, and the next name counts from it");

    let mut d = ask(save("x"));
    d.w.burst(&[(Key::Tab, NONE), plain('l'), (Key::Tab, NONE), plain('a'), plain('b')]);
    assert_eq!((d.typed(), d.w.rt.state.current.path.clone()), ("ab", d.home("alpha")));
}

#[test]
fn keys_typed_before_the_first_frame_count() {
    let root = tree();
    let request = ChooserRequest { current_folder: root.path().join("home"), ..save("x.md") };
    let (send, answers) = channel();
    let app = dialog_app(places(root.path()), request, Reply::new(move |answer| send.send(answer).unwrap()), None);
    let mut rt = app.headless_runtime(scout_app::window::SIZE, rune::Env { system_dark: true, scale: 1.0 });
    rt.frame(0.0);
    for c in "todo".chars() {
        rt.key(rune::KeyEvent { key: Key::Text(c.into()), mods: NONE });
    }
    rt.key(rune::KeyEvent { key: Key::Enter, mods: NONE });
    rt.frame(0.016);
    let Ok(Answer::Accepted(result)) = answers.try_recv() else { panic!() };
    assert_eq!(result.paths, [root.path().join("home/todo.md")]);
}

#[test]
fn names_with_folders_in_them() {
    let mut d = ask(save("report.txt"));
    let steps = [
        ("  ", "type a file name"),
        ("nope/x", "no such folder: ~/nope"),
        ("../../../../../../../../../../nope/x", "no such folder: /nope"),
    ];
    for (name, problem) in steps {
        d.retype(name);
        d.enter();
        d.is_open();
        assert_eq!(d.w.message(), problem);
        assert_eq!(d.typed(), name, "still there to be corrected");
    }
    d.retype("..");
    d.enter();
    assert_eq!(d.w.rt.state.current.path, d.w.root.path());
    assert_eq!((d.typed(), d.name().selected()), ("report.txt", "report"), "the suggested name is back");
    d.retype("~/alpha/../beta/./new.txt");
    let new = d.home("beta/new.txt");
    d.enter();
    assert_eq!(d.paths(), [new]);

    let mut d = ask(save(""));
    d.w.press(Key::Tab, NONE);
    d.w.press(Key::Enter, CTRL);
    assert_eq!(d.w.message(), "type a file name");
    d.w.keys("a");
    assert_eq!(d.typed(), "a", "the field has the keys");
}

#[test]
fn names_that_are_not_utf8() {
    let odd = || OsString::from_vec(b"caf\xe9.txt".to_vec());
    let tree = || {
        let root = tree();
        fs::write(root.path().join("home").join(odd()), "x").unwrap();
        root
    };
    let mut d = ask_in(tree(), ChooserRequest::default());
    d.w.keys("ggjj");
    assert_eq!(d.w.under_cursor(), "caf\u{fffd}.txt");
    let path = d.home("").join(odd());
    d.enter();
    assert_eq!(d.paths(), [path]);

    let mut d = ask_in(tree(), save("x"));
    d.w.press(Key::Tab, NONE);
    d.w.keys("ggjj");
    d.enter();
    assert_eq!(d.typed(), "caf\u{fffd}.txt");
    d.w.press(Key::Down, NONE);
    d.enter();
    assert!(d.w.shows("card", "Replace caf\u{fffd}.txt?"), "it stands for the file it came from");
    let path = d.home("").join(odd());
    d.w.keys("y");
    assert_eq!(d.paths(), [path]);

    let files = vec![odd(), "new.txt".into()];
    let mut d = ask_in(tree(), ChooserRequest { mode: ChooserMode::SaveFiles, files, ..ChooserRequest::default() });
    let paths = [d.home("").join(OsString::from_vec(b"caf\xe9 (2).txt".to_vec())), d.home("new.txt")];
    d.w.press(Key::Enter, CTRL);
    assert_eq!(d.paths(), paths);
}

#[test]
fn saving_several_files_into_a_folder() {
    let files = vec!["notes.md".into(), "a.txt".into()];
    let mut d = ask(ChooserRequest { mode: ChooserMode::SaveFiles, files, ..ChooserRequest::default() });
    assert!(d.w.rect("dialog-name").is_none());
    assert!(d.w.shows("dialog-bar", "l open folder · Ctrl-Enter save 2 files here · Esc cancel"));
    assert!(d.w.shows("dialog-accept", "Save here"));
    let paths = [d.home("notes (2).md"), d.home("a.txt")];
    d.w.click_on("dialog-accept");
    assert_eq!(d.paths(), paths);
}

#[test]
fn titles_labels_and_where_it_starts() {
    let mut d = ask(ChooserRequest { title: "Pick a note".into(), accept_label: "_Upload".into(), ..ChooserRequest::default() });
    assert_eq!(d.w.rt.window_title(), Some("Pick a note"));
    assert!(d.w.shows("dialog-accept", "Upload") && d.w.shows("dialog-cancel", "Cancel"));
    d.w.keys("l");
    assert_eq!(d.w.rt.window_title(), Some("Pick a note"), "going places leaves the title");
    assert_eq!(ask(save("")).w.rt.window_title(), Some("Save File"));

    let root = tree();
    let file = root.path().join("home/alpha/one.md");
    let request = ChooserRequest { mode: ChooserMode::Save, current_file: Some(file), ..ChooserRequest::default() };
    let mut d = ask_in(root, request);
    assert_eq!((d.w.rt.state.current.path.clone(), d.w.under_cursor()), (d.home("alpha"), "one.md".into()));
    assert_eq!((d.typed(), d.name().selected()), ("one.md", "one"));
    d.w.press(Key::Tab, NONE);
    d.w.keys("H");
    assert_eq!(d.w.rt.state.current.path, d.home("alpha"), "the start is no step to go back from");

    let root = tree();
    let gone = root.path().join("gone");
    let d = ask_in(root, ChooserRequest { current_folder: gone, ..ChooserRequest::default() });
    assert_eq!(d.w.rt.state.current.path, d.home(""));
}

#[test]
fn the_config_counts_but_cannot_take_the_dialogs_keys() {
    let root = tree();
    fs::write(root.path().join("config/scout.conf"), "map <C-CR> quit\nunmap <A-f>\nmap X choose\nset hidden true\n").unwrap();
    let mut d = ask_in(root, ChooserRequest::default());
    assert!(d.w.rt.state.options.show_hidden);
    d.w.press(Key::Enter, CTRL);
    d.is_open();
    assert_eq!(d.w.message(), "pick a file");
    let file = d.home("notes.md");
    d.w.keys("GX");
    assert_eq!(d.paths(), [file]);
}

#[test]
fn a_dialog_leaves_no_session_behind() {
    let mut d = ask(ChooserRequest::default());
    d.w.rt.request_close();
    assert!(!d.w.path("state/state.json").exists());
    assert_eq!(d.answers.try_recv(), Ok(Answer::Cancelled));
}

#[test]
fn choosing_means_nothing_in_other_windows() {
    let mut w = Window::open(tree(), "home");
    w.run("choose");
    w.run("choose-filter");
    w.press(Key::Escape, NONE);
    w.press(Key::Tab, NONE);
    assert_eq!(w.rt.take_shell_request(), None);
    assert_eq!(w.message(), "");
    assert!(w.rect("dialog-bar").is_none());
}

#[test]
fn everything_fits_in_a_small_window() {
    let long = "a folder with quite a long name, longer than any button should ever be".to_owned();
    let root = tree();
    fs::create_dir(root.path().join("home").join(&long)).unwrap();
    let folder = root.path().join("home").join(&long);
    let mut folders = ask_in(root, ChooserRequest { directory: true, current_folder: folder, ..ChooserRequest::default() });
    let mut everything = ask(ChooserRequest { filters: filters(), choices: choices(), ..save("report.txt") });
    for d in [&mut folders, &mut everything] {
        for width in [480.0, 640.0, 1200.0] {
            d.w.resize(width, 400.0);
            let mut at = 0.0;
            for key in
                ["dialog-name-box", "dialog-filter", "dialog-choice-0", "dialog-choice-3", "dialog-cancel", "dialog-accept"]
            {
                let Some([x, _, w, _]) = d.w.rect(key) else { continue };
                assert!(x >= at && x + w <= width, "{key} at {x}, {w} wide, in a window of {width}");
                at = x + w;
                assert!(w >= 13.0, "{key} is {w} wide in a window of {width}");
            }
        }
    }
    everything.w.resize(480.0, 300.0);
    everything.w.click_on("dialog-choice-0");
    let [x, y, w, h] = everything.w.rect("dialog-list").unwrap();
    assert!(x >= 0.0 && y >= 0.0 && x + w <= 480.0 && y + h <= 300.0, "{x} {y} {w} {h}");
}

#[test]
fn a_list_too_long_for_the_window_scrolls() {
    let options = (0..60).map(|i| (i.to_string(), format!("Option {i}"))).collect();
    let choice = Choice { id: "n".into(), label: String::new(), options, selected: "40".into() };
    let mut d = ask(ChooserRequest { choices: vec![choice], ..ChooserRequest::default() });
    d.w.click_on("dialog-choice-0");
    let inside = |d: &Dialog, row: &str| {
        let [_, top, _, height] = d.w.rect("dialog-options").unwrap();
        d.w.rect(row).is_some_and(|[_, y, _, h]| y >= top - 0.5 && y + h <= top + height + 0.5)
    };
    d.w.wait(0.5);
    assert!(inside(&d, "dialog-option-40"), "it opens at the option that is on");
    d.w.press(Key::End, NONE);
    d.w.wait(0.5);
    assert!(inside(&d, "dialog-option-59"));
    d.enter();
    assert!(d.w.shows("dialog-choice-0", "Option 59"));
}

#[test]
fn the_buttons_are_readable() {
    for p in [Palette::mocha(), Palette::latte()] {
        assert!(contrast(p.crust, p.accent) >= 4.5, "{}", p.name);
        assert!(contrast(p.text, p.surface) >= 4.5, "{}", p.name);
    }
}

#[test]
fn escape_does_not_wait_for_a_listing() {
    let mut d = ask(ChooserRequest::default());
    d.w.rt.update(|s, tx| {
        s.current.loaded = false;
        tx.instant();
    });
    d.w.rt.key(rune::KeyEvent { key: Key::Escape, mods: NONE });
    d.w.frame();
    assert!(!d.w.rt.state.current.loaded);
    assert_eq!(d.answers.try_recv(), Ok(Answer::Cancelled));
}

#[test]
fn actions_do_not_run_in_dialogs() {
    let root = tree();
    fs::write(root.path().join("config/scout.conf"), "action shrink \"Shrink\" true\n").unwrap();
    let mut d = ask_in(root, ChooserRequest::default());
    d.w.run("run-action shrink");
    assert_eq!(d.w.message(), "actions don't run in file dialogs");
    d.is_open();
}

#[test]
fn a_menu_over_the_name_field_gets_the_keys() {
    let mut d = ask(save("report.txt"));
    let bar = d.w.rect("dialog-bar").unwrap();
    assert!((bar[3] + 1.0 - scout_app::ui::dialog::bar_height(&d.w.rt.state)).abs() < 0.5, "{bar:?}");
    let [x, y, _, h] = d.w.texts_in("current").into_iter().find(|(text, _)| text == "notes.md").unwrap().1;
    d.w.right_click(x + 3.0, y + h / 2.0);
    assert!(d.w.rt.state.menu.open.is_some());
    d.w.press(Key::Down, NONE);
    d.w.press(Key::Escape, NONE);
    d.is_open();
    assert!(d.w.rt.state.menu.open.is_none());
    assert_eq!((d.typed(), d.w.under_cursor()), ("report.txt", "notes.md".into()));
}

#[test]
fn a_slash_at_the_end_means_a_folder() {
    let mut d = ask(save("x"));
    for (name, problem) in [
        ("ghost/", "no such folder: ~/ghost"),
        ("notes.md/", "no such folder: ~/notes.md"),
        ("notes.md/.", "no such folder: ~/notes.md"),
        ("~/ghost//", "no such folder: ~/ghost"),
    ] {
        d.retype(name);
        d.enter();
        d.is_open();
        assert!(d.w.rt.state.prompt.is_none(), "{name} asks to replace a file");
        assert_eq!(d.w.message(), problem);
    }
    d.retype("alpha/");
    d.enter();
    assert_eq!(d.w.rt.state.current.path, d.home("alpha"));
}

#[test]
fn saving_onto_links() {
    let tree = || {
        let root = tree();
        let link = |to: &str, name: &str| std::os::unix::fs::symlink(to, root.path().join("home").join(name)).unwrap();
        link("alpha", "to-folder");
        link("notes.md", "to-file");
        link("nowhere", "dangling");
        root
    };
    for name in ["to-file", "dangling"] {
        let mut d = ask_in(tree(), save(name));
        let path = d.home(name);
        d.enter();
        assert!(d.w.shows("card", &format!("Replace {name}?")));
        d.w.keys("y");
        assert_eq!(d.paths(), [path], "the link's own path");
    }
    let mut d = ask_in(tree(), save("to-folder"));
    d.enter();
    d.is_open();
    assert_eq!(d.w.rt.state.current.path, d.home("to-folder"));
}

#[test]
fn a_folder_that_vanished_is_not_chosen() {
    let files = vec!["a.txt".into()];
    for request in [
        ChooserRequest { directory: true, ..ChooserRequest::default() },
        ChooserRequest { mode: ChooserMode::SaveFiles, files, ..ChooserRequest::default() },
        save("a.txt"),
    ] {
        let root = tree();
        let beta = root.path().join("home/beta");
        let mut d = ask_in(root, ChooserRequest { current_folder: beta.clone(), ..request });
        fs::remove_dir(&beta).unwrap();
        d.w.click_on("dialog-accept");
        d.is_open();
        assert_eq!(d.w.message(), "no such folder: ~/beta");
    }
}

#[test]
fn the_name_stands_for_the_file_picked_last() {
    let odd = || OsString::from_vec(b"caf\xe9.txt".to_vec());
    let shown = "caf\u{fffd}.txt";
    let root = tree();
    fs::write(root.path().join("home").join(odd()), "x").unwrap();
    fs::write(root.path().join("home/beta").join(shown), "x").unwrap();
    let mut d = ask_in(root, save("x"));
    d.w.press(Key::Tab, NONE);
    d.w.keys("ggjj");
    d.enter();
    assert_eq!(d.typed(), shown);
    d.w.press(Key::Tab, NONE);
    d.w.keys("ggjl");
    assert_eq!(d.w.under_cursor(), shown);
    d.enter();
    d.enter();
    assert!(d.w.shows("card", &format!("Replace {shown}?")), "the file in beta is there");
    let path = d.home("beta").join(shown);
    d.w.keys("y");
    assert_eq!(d.paths(), [path]);
}

/// The folder looks as if its listing was still on its way.
fn unlisted(d: &mut Dialog) {
    d.w.rt.update(|s, tx| {
        s.current.loaded = false;
        tx.instant();
    });
}

#[test]
fn escape_overtakes_keys_that_wait() {
    let key = |key: Key| rune::KeyEvent { key, mods: NONE };
    let mut d = ask(ChooserRequest::default());
    unlisted(&mut d);
    d.w.rt.key(key(Key::Text("j".into())));
    d.w.rt.key(key(Key::Escape));
    d.w.frame();
    assert_eq!(d.answers.try_recv(), Ok(Answer::Cancelled));

    let mut d = ask(save("x"));
    unlisted(&mut d);
    d.w.rt.key(key(Key::PageDown));
    d.w.rt.key(key(Key::Escape));
    d.w.frame();
    assert_eq!(d.answers.try_recv(), Ok(Answer::Cancelled), "with the keys in the name field too");
}

/// As in Qt: the first press forgets the search, whether or not anything was lit up.
#[test]
fn escape_forgets_a_search_before_it_cancels() {
    let mut d = ask(ChooserRequest::default());
    d.w.keys("/notes");
    d.enter();
    d.w.keys("ggl");
    d.w.press(Key::Escape, NONE);
    d.is_open();
    d.w.press(Key::Escape, NONE);
    assert_eq!(d.answer(), Answer::Cancelled);
}

#[test]
fn a_start_folder_that_is_gone_is_named() {
    let root = tree();
    let gone = root.path().join("gone");
    let d = ask_in(root, ChooserRequest { current_folder: gone.clone(), ..ChooserRequest::default() });
    assert_eq!((d.w.rt.state.current.path.clone(), d.w.message()), (d.home(""), &*format!("could not open {}", gone.display())));
}

#[test]
fn tabs_zoom_and_themes_work_in_dialogs() {
    let mut d = ask(ChooserRequest { filters: filters(), ..ChooserRequest::default() });
    let bar = d.w.rect("dialog-bar").unwrap()[3];
    d.w.press(Key::Command('+'), CTRL);
    d.w.press(Key::Command('+'), CTRL);
    assert!(d.w.rect("dialog-bar").unwrap()[3] > bar, "the bar grows with the text");
    d.w.press(Key::Command('0'), CTRL);
    assert_eq!(d.w.rect("dialog-bar").unwrap()[3], bar);
    d.w.run("set theme light");
    assert!(!d.w.rt.state.look.palette().dark);

    d.w.keys("gn");
    d.w.press(Key::Text("f".into()), ALT);
    d.w.keys("gt");
    assert_eq!(d.w.names(), ["alpha", "beta", "file2.txt", "notes.md"], "the file type counts in every tab");
    d.w.keys("l");
    assert!(d.w.rt.window_title() == Some("Open File"));
    d.w.keys("q");
    d.is_open();
    assert_eq!(d.w.rt.state.tabs.count(), 1, "q closes a tab");
    d.w.keys("q");
    assert_eq!(d.answer_from_closing(), Answer::Cancelled, "and the window with the last one");
}

#[test]
fn a_line_sets_the_bar_off_and_the_hint_goes_when_there_is_no_room() {
    let mut d = ask(ChooserRequest { filters: filters(), choices: choices(), ..save("report.txt") });
    let hint = |d: &Dialog| d.w.rect("dialog-hint").map(|[_, _, w, _]| w);
    d.w.resize(1400.0, 420.0);
    assert!(hint(&d).unwrap() > 300.0);
    let [x, y, w, h] = d.w.rect("dialog-rule").unwrap();
    assert_eq!((x, w, h), (0.0, 1400.0, 1.0));
    assert_eq!(d.w.rect("dialog-bar").unwrap()[1], y + 1.0);
    d.w.resize(640.0, 420.0);
    assert_eq!(hint(&d), None);
    let name = d.w.texts_in("dialog-bar").into_iter().find(|(text, _)| text == "Name").unwrap().1;
    assert!(name[0] <= 10.5, "the bar begins with the name, at {}", name[0]);
}
