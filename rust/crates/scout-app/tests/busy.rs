//! Renaming, creating and undoing beside a task that isn't done. No window started it, as if another one had.
//! These have a process of their own, since every task in it shares one queue.

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use common::{Window, root};
use rune::{Key, Mods};
use scout_core::fileops::{IdleTask, Job};

/// Two tasks at most run at once, and these tests need both.
fn alone() -> MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
}

fn open() -> Window {
    let root = root();
    let home = root.path().join("home");
    for folder in ["alpha/inner", "beta"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    for file in ["file10.txt", "file2.txt", "notes.md"] {
        fs::write(home.join(file), file).unwrap();
    }
    Window::open(root, "home")
}

fn home(w: &Window, names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(|name| w.path("home").join(name)).collect()
}

fn copying(w: &Window, name: &str, into: &str) -> IdleTask {
    IdleTask::start(&Job::Copy { sources: home(w, &[name]), into: w.path("home").join(into) })
}

fn names(w: &Window) -> Vec<String> {
    let mut names: Vec<_> =
        fs::read_dir(w.path("home")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn renames_leave_files_of_unfinished_tasks_alone() {
    let _alone = alone();
    let mut w = open();
    w.run("cd alpha");
    w.keys("h");
    w.run("rename a");
    assert_eq!((w.under_cursor(), w.rt.state.undo_stack.len()), ("a".into(), 1));
    let before = names(&w);
    let task = copying(&w, "file2.txt", "a");
    let untouched = |w: &Window| assert_eq!(names(w), before);

    // The folder the copy goes into, from the command line and from the prompt.
    w.run("rename b");
    assert_eq!(w.message(), "can't rename a while a task is using it; try again when it finishes");
    w.keys("rb");
    w.press(Key::Enter, Mods::NONE);
    assert_eq!(w.message(), "can't rename a while a task is using it; try again when it finishes");
    untouched(&w);
    // The file being copied, and a name the copy is going to take.
    w.go("home/file2.txt");
    w.run("rename two.txt");
    assert_eq!(w.message(), "can't rename file2.txt while a task is using it; try again when it finishes");
    w.go("home/notes.md");
    w.run("rename a/file2.txt");
    assert_eq!(w.message(), "can't rename notes.md while a task is using it; try again when it finishes");
    untouched(&w);

    // Undo would rename the folder back. The step stays, to be taken later.
    w.keys("uu");
    assert_eq!(w.message(), "can't undo rename alpha while a task is using it; try again when it finishes");
    assert_eq!(w.rt.state.undo_stack.len(), 1);
    untouched(&w);

    // A bulk rename of which one item is busy renames nothing. Only the answer counts: the task may end meanwhile.
    let bulk = |w: &mut Window| {
        let paths = home(w, &["a", "beta", "file2.txt", "file10.txt", "notes.md"]);
        let folder = w.path("home");
        w.rt.update(|s, tx| s.finish_bulk_rename(&paths, b"b\nbeta\nfile2.txt\nten.txt\nnotes.md\n", &folder, tx));
        w.settle();
        assert!(w.rt.state.prompt.is_some());
        w.keys("y");
    };
    bulk(&mut w);
    assert_eq!(w.message(), "can't rename a while a task is using it; nothing renamed");
    untouched(&w);

    // Neighbors are free.
    w.go("home/notes.md");
    w.run("rename notes2.md");
    assert!(w.path("home/notes2.md").exists());
    w.keys("uu");
    assert_eq!((w.message(), names(&w)), ("undid rename notes.md", before.clone()));

    // Then everything goes through.
    drop(task);
    bulk(&mut w);
    assert_eq!(w.message(), "renamed 2 items");
    w.keys("uu");
    w.keys("uu");
    assert_eq!((w.message(), w.rt.state.undo_stack.len()), ("undid rename alpha", 0));
    assert_eq!(names(&w), ["alpha", "beta", "file10.txt", "file2.txt", "notes.md"]);
}

#[test]
fn creates_leave_places_of_unfinished_tasks_alone() {
    let _alone = alone();
    let mut w = open();
    let copy = copying(&w, "file2.txt", "alpha");
    let _delete = IdleTask::start(&Job::Delete { sources: home(&w, &["beta", "gone"]) });
    for (line, path) in [
        ("touch alpha/file2.txt", "alpha/file2.txt"),
        ("touch beta/new.txt", "beta/new.txt"),
        ("mkdir beta/sub/deeper", "beta/sub/deeper"),
        ("create gone/", "gone"),
    ] {
        w.run(line);
        assert_eq!(w.message(), format!("can't create ~/{path} while a task is using it; try again when it finishes"));
        assert!(!w.path("home").join(path).exists(), "{line}");
    }
    assert!(!w.path("home/beta/sub").exists());
    // What is there already says so.
    w.run("touch file2.txt");
    assert_eq!(w.message(), "~/file2.txt already exists");
    // Elsewhere is free, beside the copy too.
    for line in ["touch alpha/neighbor.txt", "touch fresh.txt", "mkdir gamma/sub"] {
        w.run(line);
        assert!(w.message().starts_with("created ~/"), "{line}: {}", w.message());
    }
    drop(copy);
    w.run("touch alpha/file2.txt");
    assert_eq!(w.message(), "created ~/alpha/file2.txt");
}

/// Its paths could lead anywhere, so nothing is renamed or made until it is known, or the task is gone.
#[test]
fn nothing_is_renamed_or_made_while_a_task_is_starting() {
    let _alone = alone();
    let mut w = open();
    w.go("home/notes.md");
    w.run("rename notes2.md");
    let before = names(&w);
    let stuck = IdleTask::stuck(&Job::Delete { sources: home(&w, &["gone/x"]) });
    w.run("cd ~/alpha");
    w.keys("h");
    let refused = |w: &Window, what: &str| {
        assert_eq!(w.message(), format!("can't {what} while a task is still starting; try again when it finishes"));
        assert_eq!(names(w), before);
    };
    w.run("rename moved");
    refused(&w, "rename alpha");
    w.run("touch beta/new.txt");
    refused(&w, "create ~/beta/new.txt");
    assert!(!w.path("home/beta/new.txt").exists());
    w.run("undo");
    refused(&w, "undo rename notes.md");
    assert_eq!(w.rt.state.undo_stack.len(), 1);
    let (paths, folder) = (home(&w, &["file2.txt", "file10.txt"]), w.path("home"));
    w.rt.update(|s, tx| s.finish_bulk_rename(&paths, b"two.txt\nten.txt\n", &folder, tx));
    w.settle();
    w.keys("y");
    assert_eq!(w.message(), "can't rename file2.txt while a task is still starting; nothing renamed");
    assert_eq!(names(&w), before);

    drop(stuck);
    w.run("undo");
    assert_eq!((w.message(), w.path("home/notes.md").exists()), ("undid rename notes.md", true));
}

/// The window hands on what it saw when undo was pressed. The task has to wait here, and by then a file is another one.
#[test]
fn undo_leaves_alone_what_is_replaced_before_its_turn() {
    let _alone = alone();
    let mut w = open();
    let beta = w.path("home/beta");
    let sources = home(&w, &["file2.txt", "notes.md"]);
    w.rt.update(|s, tx| s.start_transfer(scout_core::fileops::TaskKind::Move, sources, &beta, tx));
    w.settle();
    let other = IdleTask::start(&Job::Delete { sources: vec![beta.clone()] });
    w.run_now("undo");
    fs::write(w.path("theirs"), "theirs").unwrap();
    fs::rename(w.path("theirs"), beta.join("notes.md")).unwrap();
    drop(other);
    w.settle();
    let left = beta.join("notes.md");
    assert_eq!(w.message(), format!("restoring failed: {}: changed since, so it was left alone", left.display()));
    assert_eq!(fs::read_to_string(left).unwrap(), "theirs");
    assert!(w.path("home/file2.txt").exists() && !w.path("home/notes.md").exists());
}
