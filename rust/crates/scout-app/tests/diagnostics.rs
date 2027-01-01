//! What using a window puts into the diagnostics. Alone here, as they belong to a whole process.

mod common;

use std::fs;

use common::{Window, root};
use rune::{Key, Mods};
use scout_core::diagnostics::{self, End, Mode};
use scout_core::fileops::TaskKind;
use serde_json::{Value, json};

#[test]
fn uses_are_counted_and_nothing_is_named() {
    let root = root();
    let home = root.path().join("home");
    for folder in ["secretfolder", "secretother"] {
        fs::create_dir(home.join(folder)).unwrap();
    }
    fs::write(home.join("secretfolder/secretpicture.png"), "not a picture").unwrap();
    fs::write(home.join("secretfolder/secrettext.txt"), "secretcontents").unwrap();
    let folder = root.path().join("state/diagnostics");
    diagnostics::start(&folder, Mode::Window);

    let mut w = Window::open(root, "home");
    w.go("home/secretfolder");
    w.keys("j");
    w.run("cd /no/such/secretplace");
    w.run("create secretnew");
    w.run("rename secretnewer");
    w.run("rename secrettext.txt");
    let (missing, other) = (w.path("home/secretmissing"), w.path("home/secretother"));
    w.rt.update(|s, tx| s.start_transfer(TaskKind::Copy, vec![missing], &other, tx));
    w.settle();
    let (text, other) = (w.path("home/secretfolder/secrettext.txt"), w.path("home/secretother"));
    w.rt.update(|s, tx| s.start_transfer(TaskKind::Copy, vec![text], &other, tx));
    w.settle();
    w.run("undo");
    w.press(Key::Text("/".into()), Mods::NONE);
    w.keys("secrettyped");
    w.press(Key::Escape, Mods::NONE);
    w.run("set diagnostics false");
    assert!(w.rt.state.message.as_ref().is_some_and(|m| m.text.contains("when scout starts")));
    w.rt.update(|s, tx| s.on_close(tx));
    diagnostics::finish(End::Status(0));

    let files: Vec<_> = fs::read_dir(&folder).unwrap().flatten().map(|file| fs::read_to_string(file.path()).unwrap()).collect();
    let text = files.concat();
    for private in ["secret", "/home", "no/such", w.root.path().to_str().unwrap()] {
        assert!(!text.contains(private), "{private} in {text}");
    }
    let records: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let minute = records.iter().find(|r| r["e"] == "minute").unwrap();
    assert_eq!(minute["ops"]["copy"], json!({ "done": 1, "failed": 1 }), "{minute}");
    assert_eq!(minute["ops"]["create"], json!({ "done": 1 }), "{minute}");
    assert_eq!(minute["ops"]["rename"], json!({ "done": 1, "failed": 1 }), "{minute}");
    assert_eq!(minute["ops"]["undo"], json!({ "done": 1 }), "{minute}");
    let waits = |what: &str| &minute["waits"][what];
    let done = |what: &str| waits(what)["groups"].as_array().unwrap().iter().map(|n| n.as_u64().unwrap()).sum::<u64>();
    assert_eq!((done("navigation"), &waits("navigation")["failed"]), (2, &json!(1)), "{minute}");
    assert_eq!(waits("preview-image")["failed"], 1, "{minute}");
    assert!(done("preview-document") >= 1 && done("preview-folder") >= 1, "{minute}");
}
