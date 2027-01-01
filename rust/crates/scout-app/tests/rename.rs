mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{Window, root};
use rune::{Key, Mods};
use scout_core::bulk_rename::to_text;

/// alpha, beta, file2.txt, file10.txt, notes.md, and a stand-in terminal that runs what follows its `-e`.
fn tree() -> tempfile::TempDir {
    let root = root();
    let base = root.path().join("tree");
    fs::create_dir_all(base.join("alpha")).unwrap();
    fs::create_dir(base.join("beta")).unwrap();
    for file in ["alpha/one.md", "file10.txt", "file2.txt", "notes.md"] {
        fs::write(base.join(file), file).unwrap();
    }
    script(root.path(), "terminal", "[ \"$1\" = -e ] && shift\nexec \"$@\"");
    root
}

fn script(root: &Path, name: &str, body: &str) {
    let path = root.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Makes `body` the editor. The names are in the file `$1`.
fn edit_with(w: &mut Window, body: &str) {
    script(w.root.path(), "editor", body);
    let editor = w.path("editor");
    w.run(&format!("set editor {}", editor.display()));
}

/// A file, and what makes an editor wait until the test writes it.
fn gate(w: &Window) -> (PathBuf, String) {
    let gate = w.path("gate");
    let wait = format!("until [ -e {} ]; do sleep 0.02; done", gate.display());
    (gate, wait)
}

fn read(w: &Window, below: &str) -> String {
    fs::read_to_string(w.path(below)).unwrap_or_else(|_| "(missing)".into())
}

/// What the question lists.
fn asked(w: &Window) -> Vec<String> {
    let prompt = w.rt.state.prompt.as_ref();
    prompt.map(|p| p.picker.items().iter().map(|i| i.text.clone()).collect()).unwrap_or_default()
}

/// Folders of editors that are open.
fn open_editors(w: &Window) -> usize {
    fs::read_dir(w.path("temp")).unwrap().count()
}

fn wait_for_question(w: &mut Window) {
    w.until("the question", |w| w.rt.state.prompt.is_some());
    w.settle();
}

fn wait_for_message(w: &mut Window, words: &str) {
    w.until(words, |w| w.rt.state.message.as_ref().is_some_and(|m| m.text.contains(words)));
    w.settle();
}

/// As if the user edited the names and closed the editor.
fn rename_with(w: &mut Window, edit: impl Fn(&str) -> String) {
    let paths: Vec<PathBuf> = w.rt.state.current.rows().map(|e| e.path.clone()).collect();
    let folder = w.rt.state.current.path.clone();
    let edited: Vec<String> = to_text(&paths, &folder).unwrap().lines().map(edit).collect();
    w.rt.update(|s, tx| s.finish_bulk_rename(&paths, edited.join("\n").as_bytes(), &folder, tx));
    w.settle();
}

#[test]
fn bulk_rename_swaps_names_asks_first_and_can_be_undone() {
    let mut w = Window::open(tree(), "tree");
    w.keys("jj");
    rename_with(&mut w, |name| match name {
        "file2.txt" => "file10.txt".into(),
        "file10.txt" => "file2.txt".into(),
        "notes.md" => "NOTES.md".into(),
        other => other.into(),
    });
    assert_eq!(asked(&w), ["file2.txt  →  file10.txt", "file10.txt  →  file2.txt", "notes.md  →  NOTES.md"]);
    assert!(w.shows("card", "Rename 3 items?") && w.shows("card", "bulk rename"));
    assert_eq!(read(&w, "tree/NOTES.md"), "(missing)");
    w.keys("y");
    assert_eq!(w.message(), "renamed 3 items");
    assert_eq!((read(&w, "tree/file10.txt"), read(&w, "tree/file2.txt")), ("file2.txt".into(), "file10.txt".into()));
    w.until("the new names", |w| w.rt.state.current.row_of("NOTES.md".as_ref()).is_some());
    w.settle();
    assert_eq!(w.under_cursor(), "file10.txt", "the cursor stays on its file");

    assert_eq!(w.rt.state.undo_stack.len(), 1);
    w.keys("uu");
    assert_eq!(w.message(), "undid 3 renames");
    assert_eq!((read(&w, "tree/notes.md"), read(&w, "tree/file2.txt")), ("notes.md".into(), "file2.txt".into()));
    assert_eq!((w.rt.state.undo_stack.len(), read(&w, "tree/NOTES.md")), (0, "(missing)".into()));
}

#[test]
fn edited_names_that_make_no_sense_rename_nothing() {
    let mut w = Window::open(tree(), "tree");
    rename_with(&mut w, |name| if name == "notes.md" { "x/y".into() } else { name.into() });
    assert_eq!((w.message(), asked(&w).len()), ("line 5: names can't contain /; nothing renamed", 0));
    rename_with(&mut w, |name| if name == "alpha" { "one\ntwo".into() } else { name.into() });
    assert_eq!((w.message(), asked(&w).len()), ("expected 5 lines but got 6; nothing renamed", 0));
    rename_with(&mut w, str::to_owned);
    assert_eq!((w.message(), asked(&w).len()), ("no names changed", 0));

    rename_with(&mut w, |name| if name == "alpha" { "omega".into() } else { name.into() });
    w.keys("n");
    assert_eq!((w.message(), asked(&w).len()), ("bulk rename cancelled", 0));
    rename_with(&mut w, |name| if name == "alpha" { "beta2".into() } else { name.into() });
    fs::create_dir(w.path("tree/beta2")).unwrap();
    w.keys("y");
    assert_eq!(w.message(), "beta2 already exists");
    assert!(w.path("tree/alpha").is_dir() && w.rt.state.undo_stack.is_empty());
}

#[test]
fn bulk_rename_runs_the_editor_in_a_terminal() {
    let mut w = Window::open(tree(), "tree");
    edit_with(&mut w, "sed -i s/file/doc/ \"$1\"");
    w.keys("R");
    let editor = w.path("editor");
    assert_eq!(w.message(), format!("editing 5 names in {}; save and quit to rename", editor.display()));
    wait_for_question(&mut w);
    assert_eq!(asked(&w), ["file2.txt  →  doc2.txt", "file10.txt  →  doc10.txt"]);
    w.keys("y");
    assert_eq!((read(&w, "tree/doc2.txt"), read(&w, "tree/doc10.txt")), ("file2.txt".into(), "file10.txt".into()));
    assert_eq!((read(&w, "tree/file2.txt"), open_editors(&w)), ("(missing)".into(), 0));

    // A failing editor renames nothing.
    edit_with(&mut w, "sed -i s/doc/file/ \"$1\"; exit 3");
    w.keys("R");
    wait_for_message(&mut w, "status 3");
    assert_eq!(w.message(), "the editor exited with status 3; nothing renamed");
    assert_eq!((asked(&w).len(), open_editors(&w)), (0, 0));

    // One that deletes the file leaves no names.
    edit_with(&mut w, "rm \"$1\"");
    w.keys("R");
    wait_for_message(&mut w, "got 0");
    assert_eq!(w.message(), "expected 5 lines but got 0; nothing renamed");
}

#[test]
fn marks_are_renamed_wherever_they_are_and_stay_marked() {
    let mut w = Window::open(tree(), "tree/alpha");
    w.keys(" ");
    w.keys("h");
    w.keys("G kk ");
    // The names go to a copy too, to look at.
    let copy = w.path("copy");
    let (gate, wait) = gate(&w);
    edit_with(&mut w, &format!("{wait}; cp \"$1\" {}; sed -i -e s/one/uno/ -e s/notes/noten/ \"$1\"", copy.display()));
    w.keys("R");
    // Elsewhere by the time the editor closes.
    w.keys("gg");
    w.keys("l");
    fs::write(gate, "").unwrap();
    wait_for_question(&mut w);
    let one = w.path("tree/alpha/one.md");
    assert_eq!(read(&w, "copy"), format!("file2.txt\nnotes.md\n{}\n", one.display()));
    let items = w.rt.state.prompt.as_ref().unwrap().picker.items();
    let described: Vec<_> = items.iter().map(|i| (i.text.as_str(), i.description.clone())).collect();
    let tree = w.path("tree").display().to_string();
    assert_eq!(described, [("notes.md  →  noten.md", tree), ("one.md  →  uno.md", String::new())]);
    w.keys("y");
    let expected = ["tree/alpha/uno.md", "tree/file2.txt", "tree/noten.md"].map(|p| w.path(p));
    assert_eq!(w.rt.state.marks.paths(), expected);
    w.until("the new name", |w| w.rt.state.current.row_of("uno.md".as_ref()).is_some());
    w.settle();
    assert_eq!(w.under_cursor(), "uno.md");
}

#[test]
fn a_second_bulk_rename_replaces_the_first() {
    let mut w = Window::open(tree(), "tree");
    // Waits until the test lets it go on.
    let (gate, wait) = gate(&w);
    let started = w.path("started");
    edit_with(&mut w, &format!("touch {}; {wait}; sed -i s/file/first/ \"$1\"", started.display()));
    w.keys("R");
    assert_eq!(open_editors(&w), 1);
    // Otherwise the second script could run in the first one's place.
    w.until("the first editor", |_| started.exists());
    let first = w.path("editor");
    fs::rename(first, w.path("first-editor")).unwrap();
    edit_with(&mut w, "sed -i s/file/second/ \"$1\"");
    w.keys("R");
    // None if the second editor is done by now.
    assert!(open_editors(&w) <= 1, "the first one's file is gone");
    fs::write(gate, "").unwrap();
    wait_for_question(&mut w);
    assert_eq!(asked(&w), ["file2.txt  →  second2.txt", "file10.txt  →  second10.txt"]);
    w.press(Key::Escape, Mods::NONE);
    settle_for(&mut w, Duration::from_millis(700));
    assert!(w.rt.state.prompt.is_none(), "the first editor's end asks nothing");
}

fn settle_for(w: &mut Window, time: Duration) {
    let until = Instant::now() + time;
    while Instant::now() < until {
        w.frame();
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn closing_the_window_forgets_the_editor() {
    let mut w = Window::open(tree(), "tree");
    let (gate, wait) = gate(&w);
    edit_with(&mut w, &format!("{wait}; sed -i s/file/doc/ \"$1\""));
    w.keys("R");
    assert_eq!(open_editors(&w), 1);
    w.rt.update(|s, tx| s.on_close(tx));
    assert_eq!(open_editors(&w), 0);
    fs::write(gate, "").unwrap();
    settle_for(&mut w, Duration::from_millis(700));
    assert!(w.rt.state.prompt.is_none());
    assert_eq!(read(&w, "tree/file2.txt"), "file2.txt");
}

#[test]
fn what_cannot_be_edited_or_started_says_so() {
    let root = tree();
    let odd = root.path().join("tree").join(OsStr::from_bytes(b"odd\xff"));
    fs::write(&odd, "").unwrap();
    let mut w = Window::open(root, "tree");
    w.keys("R");
    assert_eq!(w.message(), "can't bulk rename names that aren't valid UTF-8: odd\u{fffd}");
    fs::remove_file(odd).unwrap();
    w.until("the file to go", |w| w.rt.state.current.len() == 5);
    w.settle();
    fs::remove_dir(w.path("temp")).unwrap();
    w.keys("R");
    assert_eq!(w.message(), "could not create a temporary folder");
    let mut w = Window::open(tree(), "tree/beta");
    w.keys("R");
    assert_eq!(w.message(), "", "nothing here to rename");
}

#[test]
fn bulk_rename_refuses_unsafe_edits() {
    let mut w = Window::open(tree(), "tree");
    // A folder, and a file inside it.
    w.keys(" ");
    w.run("cd alpha");
    w.keys(" ");
    w.keys("h");
    let paths = ["tree/alpha", "tree/alpha/one.md"].map(|path| w.path(path));
    let folder = w.path("tree");
    let edited = format!("moved\n{}\n", w.path("tree/alpha/new").display());
    w.rt.update(|s, tx| s.finish_bulk_rename(&paths, edited.as_bytes(), &folder, tx));
    w.settle();
    assert_eq!(w.message(), "one.md is inside alpha, which is being renamed too; nothing renamed");
    assert_eq!((asked(&w).len(), read(&w, "tree/alpha/one.md")), (0, "alpha/one.md".into()));

    // A file that another program replaces while the question is open is left alone.
    rename_with(&mut w, |name| if name == "notes.md" { "notes2.md".into() } else { name.into() });
    assert_eq!(asked(&w), ["notes.md  →  notes2.md"]);
    fs::write(w.path("theirs"), "theirs").unwrap();
    fs::rename(w.path("theirs"), w.path("tree/notes.md")).unwrap();
    w.keys("y");
    assert_eq!(w.message(), "notes.md has changed since");
    assert_eq!((read(&w, "tree/notes.md"), read(&w, "tree/notes2.md")), ("theirs".into(), "(missing)".into()));
    assert!(w.rt.state.undo_stack.is_empty());
}

#[test]
fn bulk_rename_keeps_names_starting_with_a_colon() {
    let root = tree();
    fs::write(root.path().join("tree/:foo"), "foo").unwrap();
    let mut w = Window::open(root, "tree");
    rename_with(&mut w, |name| if name == "notes.md" { ":bar".into() } else { name.into() });
    assert_eq!(asked(&w), ["notes.md  →  :bar"]);
    w.keys("y");
    assert_eq!((read(&w, "tree/:foo"), read(&w, "tree/:bar")), ("foo".into(), "notes.md".into()));
    assert_eq!(read(&w, "tree/notes.md"), "(missing)");
}

/// Core's own tests make renames fail halfway. This is what the window does about it.
#[test]
fn what_could_not_be_put_back_is_shown_and_followed() {
    let mut w = Window::open(tree(), "tree");
    let [from, hidden, lost] = ["notes.md", ".notes.md.scout-rename-0123abcd", "file2.txt"].map(|n| w.path("tree").join(n));
    w.rt.update(|s, _| s.marks.add([from.clone(), lost.clone()]));
    fs::rename(&from, &hidden).unwrap();
    let stranded = format!("recovery needed: {} is now at {}", from.display(), hidden.display());
    let changed = format!("recovery needed: {} was moved to {} and has changed there since", lost.display(), lost.display());
    let problems = ["a → b: Permission denied".to_owned(), stranded.clone(), changed.clone()];
    let done = [(from.clone(), hidden.clone())];
    w.rt.update(|s, tx| assert!(!s.renamed(&done, &problems, true, tx)));
    w.settle();
    assert_eq!(w.message(), "a → b: Permission denied (+2 more)");
    let card = w.rt.state.overlays.failure.as_ref().expect("the card shows");
    assert_eq!((card.title.as_str(), card.meta.as_str()), ("rename failed: a → b: Permission denied", "2 files"));
    // Long ones lose their beginning on the card, as in the Qt build.
    assert_eq!(card.lines.len(), 2);
    assert!(card.lines[0].ends_with(".notes.md.scout-rename-0123abcd") && card.lines[1].ends_with("has changed there since"));
    let marks = &w.rt.state.marks;
    assert!(marks.contains(&hidden) && marks.contains(&lost) && !marks.contains(&from));

    // Undo takes it back from there.
    assert_eq!(w.rt.state.undo_stack.len(), 1);
    w.press(Key::Escape, Mods::NONE);
    w.run("undo");
    assert_eq!((w.message(), read(&w, "tree/notes.md")), ("undid rename notes.md", "notes.md".into()));
    assert!(w.rt.state.marks.contains(&from) && !hidden.exists());
}

/// Trying again would fail the same way, or do half of something else.
#[test]
fn a_failed_undo_is_not_put_back() {
    let mut w = Window::open(tree(), "tree");
    w.go("tree/notes.md");
    w.run("rename noten.md");
    fs::write(w.path("tree/notes.md"), "theirs").unwrap();
    w.run("undo");
    assert_eq!(w.message(), "notes.md already exists");
    assert_eq!((read(&w, "tree/notes.md"), read(&w, "tree/noten.md")), ("theirs".into(), "notes.md".into()));
    assert!(w.rt.state.undo_stack.is_empty());
}
