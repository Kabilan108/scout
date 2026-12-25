//! Copying, pasting, trashing, deleting, renaming, creating and undoing, on a clipboard of the test's own.

mod common;

use std::fs;
use std::path::Path;

use common::{CTRL, Window, plain, root};
use rune::clipboard::{ClipboardReadKind, MemoryClipboard, memory};
use rune::{ClipboardOffer, Key, Mods};
use scout_core::clipboard::{ClipboardFiles, GNOME_COPIED};
use scout_core::fileops::{TaskState, trash_info_path};

fn open(start: &str) -> (Window, MemoryClipboard) {
    let root = root();
    let home = root.path().join("home");
    for folder in ["alpha/deep", "beta"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    for (file, text) in [("alpha/one.txt", "1"), ("alpha/two.txt", "2"), ("notes.md", "notes"), ("zebra", "z")] {
        fs::write(home.join(file), text).unwrap();
    }
    let mut w = Window::open(root, start);
    let clipboard = memory();
    w.rt.use_clipboard(&clipboard);
    (w, clipboard)
}

fn enter(w: &mut Window) {
    w.press(Key::Enter, Mods::NONE);
}

fn text(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}

/// What the status bar has on its right.
fn status(w: &Window) -> Vec<String> {
    w.rt.state.status_right().into_iter().map(|(text, _)| text).collect()
}

/// As another program would.
fn copy_elsewhere(clipboard: &MemoryClipboard, files: &ClipboardFiles) {
    let offer = files.encode().into_iter().fold(ClipboardOffer::new(), |offer, (format, bytes)| offer.mime(format, bytes));
    clipboard.set_offer(offer);
}

#[test]
fn copy_paste_rename_create() {
    let (mut w, _clipboard) = open("home");
    w.keys("Gk");
    assert_eq!(w.under_cursor(), "notes.md");
    w.keys("yy");
    assert_eq!(w.message(), "copied 1 item");
    w.keys("ggjlpp");
    assert_eq!(w.rt.state.current.path, w.path("home/beta"));
    assert_eq!(text(w.path("home/beta/notes.md")), "notes");
    assert_eq!((w.under_cursor(), w.message()), ("notes.md".into(), "copied 1 item"));

    w.keys("r");
    let selected = w.rt.state.prompt.as_ref().unwrap().edit.selected().to_owned();
    assert_eq!(selected, "notes");
    w.keys("renamed");
    enter(&mut w);
    assert_eq!((w.names(), w.under_cursor()), (vec!["renamed.md".into()], "renamed.md".into()));
    assert_eq!(w.message(), "renamed to renamed.md");

    w.keys("asub/");
    enter(&mut w);
    assert!(w.path("home/beta/sub").is_dir());
    assert_eq!((w.under_cursor(), w.message()), ("sub".into(), "created ~/beta/sub"));

    w.keys("gg");
    w.press(Key::Text(" ".into()), Mods::NONE);
    w.press(Key::Text(" ".into()), Mods::NONE);
    assert_eq!(w.rt.state.marks.len(), 2);
    w.keys("dd");
    assert_eq!((w.rt.state.marks.len(), w.message()), (0, "cut 2 items"));
    assert!(status(&w).contains(&"2 cut".into()));
    w.keys("hpp");
    assert!(w.path("home/renamed.md").is_file() && w.path("home/sub").is_dir());
    assert!(!w.path("home/beta/renamed.md").exists() && !w.path("home/beta/sub").exists());

    w.keys("/renamed");
    enter(&mut w);
    w.keys("dD");
    assert!(!w.path("home/renamed.md").exists());
    assert_eq!(text(w.path("Trash/files/renamed.md")), "notes");
}

/// Pasting a cut twice would look for files that have moved.
#[test]
fn a_cut_is_pasted_once() {
    let (mut w, _clipboard) = open("home");
    w.keys("Gddkklpp");
    assert_eq!(text(w.path("home/beta/zebra")), "z");
    assert!(!status(&w).contains(&"1 cut".into()));
    w.keys("pp");
    assert_eq!(w.message(), "nothing to paste");
    assert_eq!(w.names(), ["zebra"]);
}

#[test]
fn files_come_from_and_go_to_other_programs() {
    let (mut w, clipboard) = open("home");
    w.keys("Gyy");
    let offered = clipboard.content().unwrap();
    let url = scout_core::clipboard::file_url(&w.path("home/zebra"));
    assert_eq!(offered.custom_type(GNOME_COPIED), Some(format!("copy\n{url}").as_bytes()));

    let files = ClipboardFiles { paths: vec![w.path("home/alpha/one.txt")], cut: true };
    copy_elsewhere(&clipboard, &files);
    w.until("the register is dropped", |w| w.rt.state.files.register.paths.is_empty());
    w.keys("ggjlpp");
    assert_eq!(text(w.path("home/beta/one.txt")), "1");
    assert!(!w.path("home/alpha/one.txt").exists(), "the other program cut it");
    assert!(!w.path("home/beta/zebra").exists());

    clipboard.set_text("just words");
    w.keys("pp");
    assert_eq!(w.message(), "nothing to paste");
}

/// The keys after a paste act once the clipboard is read, and can't change what is pasted or where.
#[test]
fn keys_right_after_a_paste() {
    let (mut w, _clipboard) = open("home");
    w.keys("Gyygg");
    w.burst(&["p", "p", "l", "d", "d"].map(|k| (Key::Text(k.into()), Mods::NONE)));
    assert_eq!(text(w.path("home/zebra (2)")), "z");
    assert_eq!(w.rt.state.files.register, ClipboardFiles { paths: vec![w.path("home/alpha/deep")], cut: true });
}

#[test]
fn links_and_escape() {
    let (mut w, _clipboard) = open("home");
    w.keys("Gyyggjlpl");
    assert_eq!(fs::read_link(w.path("home/beta/zebra")).unwrap(), w.path("home/zebra"));
    assert_eq!(w.message(), "linked 1 item");
    assert!(status(&w).contains(&"1 copied".into()));
    w.press(Key::Escape, Mods::NONE);
    assert_eq!(w.message(), "clipboard selection dropped");
    assert!(!status(&w).contains(&"1 copied".into()));
}

#[test]
fn deleting_asks_first() {
    let (mut w, _clipboard) = open("home");
    w.keys("GdX");
    assert_eq!(w.rt.state.prompt.as_ref().unwrap().picker.header, "Delete permanently?");
    w.keys("n");
    assert_eq!(w.message(), "delete cancelled");
    w.keys("dX");
    enter(&mut w);
    assert_eq!(w.message(), "delete cancelled");
    assert!(w.path("home/zebra").exists());
    w.keys("dXy");
    assert_eq!(w.message(), "deleted 1 item");
    assert!(!w.path("home/zebra").exists() && !w.path("Trash").exists());
}

#[test]
fn undo_trash_move_rename_and_copy() {
    let (mut w, _clipboard) = open("home");
    w.keys("GdD");
    assert!(!w.path("home/zebra").exists());
    w.keys("uu");
    assert_eq!(text(w.path("home/zebra")), "z");

    w.keys("Gddggjlpp");
    assert_eq!(text(w.path("home/beta/zebra")), "z");
    w.keys("uu");
    assert_eq!(text(w.path("home/zebra")), "z");
    assert!(!w.path("home/beta/zebra").exists());

    w.run("cd ~");
    w.keys("Gr");
    w.keys("lion");
    enter(&mut w);
    assert!(w.path("home/lion").exists());
    w.keys("uu");
    assert_eq!(w.message(), "undid rename zebra");
    assert_eq!((text(w.path("home/zebra")), w.under_cursor()), ("z".into(), "zebra".into()));

    w.keys("yyggjlpp");
    assert_eq!(text(w.path("home/beta/zebra")), "z");
    w.keys("uu");
    assert!(!w.path("home/beta/zebra").exists());
    assert_eq!(text(w.path("home/zebra")), "z");
    assert_eq!(text(w.path("Trash/files/zebra")), "z", "an undone copy goes to the trash");
    w.keys("uu");
    assert_eq!(w.message(), "nothing to undo", "undoing isn't undone");
}

#[test]
fn undo_leaves_replaced_files_alone() {
    let (mut w, _clipboard) = open("home");
    w.keys("Gyyggjlpp");
    let copy = w.path("home/beta/zebra");
    fs::remove_file(&copy).unwrap();
    fs::write(&copy, "somebody else's").unwrap();
    w.keys("uu");
    assert_eq!(w.message(), "can't undo copied zebra: zebra (replaced) changed since");
    assert_eq!(text(&copy), "somebody else's");
}

#[test]
fn restoring_and_emptying_the_trash() {
    let (mut w, _clipboard) = open("home");
    w.keys("GdD");
    w.keys("dD");
    assert_eq!(w.names(), ["alpha", "beta"]);
    w.keys("ur");
    assert_eq!(w.message(), "not in the trash: beta");
    let trash = w.path("Trash/files");
    assert!(trash_info_path(&trash.join("zebra")).is_some());
    w.run(&format!("cd {}", trash.display()));
    w.keys("Gur");
    assert_eq!(text(w.path("home/zebra")), "z");
    assert_eq!(w.names(), ["notes.md"]);

    w.run("empty-trash");
    w.keys("n");
    assert_eq!((w.message(), w.names()), ("trash left alone", vec!["notes.md".into()]));
    w.run("empty-trash");
    assert_eq!(w.rt.state.prompt.as_ref().unwrap().picker.meta, "1 item");
    w.keys("y");
    assert_eq!((w.names().len(), fs::read_dir(w.path("Trash/info")).unwrap().count()), (0, 0));
    w.run("empty-trash");
    assert_eq!(w.message(), "the trash is empty");
}

#[test]
fn creating_never_replaces() {
    let (mut w, _clipboard) = open("home");
    w.keys("azebra");
    enter(&mut w);
    assert_eq!((w.message(), text(w.path("home/zebra"))), ("~/zebra already exists", "z".into()));
    w.keys("A");
    enter(&mut w);
    w.keys("Anew/inner");
    enter(&mut w);
    assert!(w.path("home/new/inner").is_dir());
    assert_eq!(w.under_cursor(), "new", "the cursor goes to the part that is here");
    w.run("touch ~/beta/empty");
    assert_eq!(text(w.path("home/beta/empty")), "");
    w.run("mkdir plain");
    assert!(w.path("home/plain").is_dir());
    w.run("rename zebra");
    assert_eq!(w.message(), "zebra already exists");
    assert!(w.path("home/plain").is_dir());
}

#[test]
fn failures_are_said_and_kept_in_the_task_list() {
    let (mut w, clipboard) = open("home");
    copy_elsewhere(&clipboard, &ClipboardFiles { paths: vec![w.path("home/gone")], cut: false });
    w.keys("pp");
    let gone = w.path("home/gone");
    assert_eq!(w.message(), format!("copying failed: {}: No such file or directory", gone.display()));
    w.keys("w");
    let states = |w: &Window| w.rt.state.overlays.tasks.iter().map(|t| t.state).collect::<Vec<_>>();
    assert_eq!(states(&w), [TaskState::Failed]);
    w.keys("c");
    assert_eq!(states(&w), []);
}

#[test]
fn quitting_asks_while_something_runs() {
    let (mut w, _clipboard) = open("home");
    let pipe = w.path("home/alpha/big");
    fs::File::create(&pipe).unwrap().set_len(8 << 30).unwrap();
    w.keys("yyj");
    w.rt.key(rune::KeyEvent { key: Key::Text("l".into()), mods: Mods::NONE });
    w.until("beta shows", |w| w.rt.state.current.loaded && w.rt.state.current.path.ends_with("beta"));
    for _ in 0..2 {
        w.rt.key(rune::KeyEvent { key: Key::Text("p".into()), mods: Mods::NONE });
    }
    w.until("the copy runs", |w| w.rt.state.files.running().next().is_some());
    w.rt.key(rune::KeyEvent { key: Key::Text("q".into()), mods: Mods::NONE });
    w.frame();
    assert_eq!(w.message(), "1 task still running; quit again to cancel them");
    assert!(status(&w).iter().any(|s| s.starts_with("1 task ")), "{:?}", status(&w));
    w.rt.update(|s, tx| s.on_close(tx));
    assert!(!w.path("home/beta/alpha").exists());
    assert_eq!(fs::read_dir(w.path("home/beta")).unwrap().count(), 0, "a cancelled copy leaves nothing behind");
}

#[test]
fn a_count_marks_that_many() {
    let (mut w, _clipboard) = open("home");
    w.keys("3");
    w.press(Key::Text(" ".into()), Mods::NONE);
    assert_eq!((w.rt.state.marks.len(), w.under_cursor()), (3, "zebra".into()));
}

/// Answers what the window reads from the clipboard, until it stops asking. Returns the formats read.
fn answer(w: &mut Window, mut give: impl FnMut(&str) -> Option<Vec<u8>>, offered: &[&str]) -> Vec<String> {
    let mut read = Vec::new();
    for _ in 0..40 {
        for request in w.rt.take_clipboard_read_requests() {
            match request.kind {
                ClipboardReadKind::Formats => {
                    w.rt.complete_clipboard_formats(request.id, offered.iter().map(|&f| f.into()).collect());
                }
                ClipboardReadKind::Format { mime } => {
                    w.rt.complete_clipboard_format_read(request.id, give(&mime));
                    read.push(mime);
                }
                other => panic!("{other:?}"),
            }
        }
        w.frame();
    }
    read
}

/// A window whose clipboard answers only through [`answer`].
fn without_clipboard(start: &str) -> Window {
    open(start).0.reopened(start)
}

fn press(w: &mut Window, keys: &str) {
    for c in keys.chars() {
        w.rt.key(rune::KeyEvent { key: Key::Text(c.into()), mods: Mods::NONE });
    }
    w.frame();
}

/// One program's list of files and another's word that they were cut would move a file nobody cut.
#[test]
fn a_clipboard_that_changes_while_it_is_read_is_read_again() {
    let mut w = without_clipboard("home/beta");
    let list = |file: &str| Some(format!("{}\r\n", scout_core::clipboard::file_url(&w.path(file))).into_bytes());
    let (copied, cut) = (list("home/notes.md"), list("home/zebra"));
    let mut asked = 0;
    press(&mut w, "pp");
    let give = |format: &str| {
        asked += 1;
        match format {
            "text/uri-list" if asked == 1 => copied.clone(),
            "text/uri-list" => cut.clone(),
            "application/x-kde-cutselection" => Some(b"1".to_vec()),
            _ => None,
        }
    };
    let read = answer(&mut w, give, &["text/plain", "application/x-kde-cutselection", "text/uri-list"]);
    w.settle();
    assert!(w.path("home/notes.md").exists() && !w.path("home/beta/notes.md").exists());
    assert_eq!(text(w.path("home/beta/zebra")), "z");
    assert!(!read.contains(&"text/plain".into()), "nothing is read in vain: {read:?}");
}

/// The answer to a paste that took too long is not for the files cut since.
#[test]
fn a_late_or_useless_clipboard_never_pastes_something_else() {
    let mut w = without_clipboard("home/beta");
    press(&mut w, "pp");
    let late = w.rt.take_clipboard_read_requests().remove(0);
    w.wait(1.2);
    w.rt.update(|s, tx| {
        s.cd("../zebra".as_ref(), None, true, tx);
    });
    w.until("home shows", |w| w.rt.state.current.loaded && w.under_cursor() == "zebra");
    press(&mut w, "dd");
    w.rt.complete_clipboard_formats(late.id, Vec::new());
    for _ in 0..10 {
        w.frame();
    }
    assert_eq!(w.message(), "nothing to paste");
    press(&mut w, "pp");
    answer(&mut w, |_| Some(b"hello".to_vec()), &["text/plain"]);
    assert_eq!(w.message(), "nothing to paste");
    assert!(w.path("home/zebra").exists() && !w.path("home/beta/zebra").exists());
}

/// As when the program that copied hangs.
#[test]
fn keys_dont_wait_for_ever_for_the_clipboard() {
    let mut w = without_clipboard("home");
    press(&mut w, "ppj");
    assert_eq!(w.under_cursor(), "alpha");
    w.wait(1.2);
    assert_eq!(w.under_cursor(), "beta");
}

#[test]
fn a_rename_stays_in_the_file_s_own_folder() {
    let (mut w, _clipboard) = open("home/alpha/one.txt");
    w.keys("r");
    w.run("cd ~/beta");
    w.keys("moved");
    enter(&mut w);
    assert_eq!(text(w.path("home/alpha/moved.txt")), "1");
    w.run("cd ~/alpha/moved.txt");
    fs::write(w.path("home/alpha/other"), "").unwrap();
    w.until("the new file shows", |w| w.names().len() == 4);
    w.run("rename ../two.txt");
    assert_eq!(text(w.path("home/two.txt")), "1");
    assert_eq!(w.under_cursor(), "other", "two.txt here is another file");
}

#[test]
fn commands_that_need_more_ask_for_it() {
    let (mut w, _clipboard) = open("home");
    w.run("mkdir");
    assert_eq!(w.typed(), "mkdir ");
}

#[test]
fn copy_and_paste_keys_beside_a_prompt() {
    let (mut w, clipboard) = open("home");
    const ESCAPE: (Key, Mods) = (Key::Escape, Mods::NONE);
    let (copy, paste) = ((Key::Command('c'), CTRL), (Key::Command('v'), CTRL));
    w.keys("G/");
    w.burst(&[ESCAPE, copy.clone()]);
    assert_eq!(w.message(), "copied 1 item", "it copies the file, not the field's text");
    w.keys("ggjl/");
    w.burst(&[ESCAPE, paste.clone()]);
    assert_eq!(text(w.path("home/beta/zebra")), "z");
    clipboard.set_text("bra");
    w.burst(&[plain('/'), paste]);
    assert_eq!((w.typed(), w.under_cursor()), ("bra", "zebra".into()), "into the field, not the folder");
}

/// Not even for a question that a click opened while they waited.
#[test]
fn keys_that_wait_for_the_clipboard_stay_out_of_a_prompt() {
    let mut w = without_clipboard("home");
    press(&mut w, "ppy");
    w.rt.update(|s, tx| {
        s.run_line("delete", None, tx);
    });
    w.wait(1.2);
    assert!(w.rt.state.prompt.is_some(), "the y was typed before the question");
    assert!(w.path("home/alpha").exists());
}

#[test]
fn keys_that_waited_run_before_a_new_one() {
    let mut w = without_clipboard("home");
    press(&mut w, "pplj");
    // The wait ends in the frame that brings the next key.
    w.rt.key(rune::KeyEvent { key: Key::Text("j".into()), mods: Mods::NONE });
    w.rt.frame(1.2);
    w.until("alpha is listed", |w| w.names().contains(&"one.txt".to_owned()));
    w.wait(0.1);
    assert_eq!(w.under_cursor(), "two.txt");
}

/// `yp` copies a path, and a path on the clipboard is a file to paste. `yn` copies a word, which is not.
#[test]
fn copied_text_counts_before_what_was_cut() {
    let (mut w, _clipboard) = open("home");
    w.run("cd ~/zebra");
    w.keys("dd");
    w.run("cd ~/notes.md");
    w.keys("yn");
    w.keys("yp");
    w.run("cd ~/beta");
    w.keys("pp");
    assert_eq!((text(w.path("home/beta/notes.md")), w.path("home/zebra").exists()), ("notes".into(), true));
    w.run("cd ~/zebra");
    w.keys("yn");
    w.run("cd ~/beta");
    w.keys("pp");
    assert_eq!((text(w.path("home/beta/zebra")), w.path("home/zebra").exists()), ("z".into(), false));
}
