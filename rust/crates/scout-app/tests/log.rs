//! What a window writes to scout.log. Alone here, as a process has one log.

mod common;

use std::fs;

use common::{CTRL, Window, root};
use rune::Key;
use scout_core::logging;

#[test]
fn errors_tasks_and_closes_are_logged() {
    let root = root();
    for folder in ["alpha", "beta"] {
        fs::create_dir(root.path().join("home").join(folder)).unwrap();
    }
    let log = root.path().join("state/scout.log");
    logging::open(&log, logging::MAX_BYTES).unwrap();
    let logged = |words: &str| {
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.contains(words), "no {words:?} in {text}");
    };
    let mut w = Window::open(root, "home");
    let home = w.path("home").display().to_string();
    w.run("cd /no/such/folder");
    logged("] E no such directory: /no/such/folder");
    let (missing, beta) = (w.path("home/missing"), w.path("home/beta"));
    w.rt.update(|s, tx| s.start_transfer(scout_core::fileops::TaskKind::Copy, vec![missing], &beta, tx));
    w.settle();
    logged("] E task failed: Copying missing to beta");

    w.run("new-tab ~/alpha");
    w.keys("q");
    logged(&format!("tab 2 of 2 closed by close-tab (key q): {home}/alpha"));
    let closed = |mut w: Window| {
        w.rt.update(|s, tx| s.on_close(tx));
        w.root
    };
    w.press(Key::Command('w'), CTRL);
    assert!(w.rt.state.closing.is_some());
    let root = closed(w);
    logged(&format!("window closed by close-tab on the last tab (key <C-w>): {home}"));
    let mut w = Window::open(root, "home");
    w.run("quit");
    let root = closed(w);
    logged("window closed by quit (command)");
    let _root = closed(Window::open(root, "home"));
    logged("window closed by the window manager");
    logging::close();
}
