//! How sessions end, as their records have it. Diagnostics belong to a whole process, so every test runs this file's
//! `child` in processes of its own.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, raise};
use scout_core::diagnostics::{self, Mode};
use scout_core::logging;

fn start(what: &str, root: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "child", "--nocapture"])
        .env("SCOUT_CHILD", what)
        .env("SCOUT_ROOT", root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// What a child process does. Only ever started by the tests below.
#[test]
#[ignore = "crashes on purpose; the other tests start it"]
fn child() {
    let Ok(what) = std::env::var("SCOUT_CHILD") else { return };
    let root = PathBuf::from(std::env::var_os("SCOUT_ROOT").unwrap());
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable).unwrap();
    logging::open(&root.join("scout.log"), logging::MAX_BYTES).unwrap();
    logging::install_crash_handler();
    diagnostics::start(&root.join("diagnostics"), Mode::Window);
    let has_begun = || records(&root).contains(&format!("\"pid\":{}", std::process::id()));
    until("the first record", || has_begun() && records(&root).contains(r#""e":"begin""#));
    match what.as_str() {
        "segv" => raise(Signal::SIGSEGV).unwrap(),
        "term" => raise(Signal::SIGTERM).unwrap(),
        "kill" => raise(Signal::SIGKILL).unwrap(),
        "exit" => std::process::exit(3),
        "panic" => {
            assert!(std::thread::spawn(|| panic!("/home/you/secret")).join().is_err());
            logging::log_exit(0);
        }
        "wait" => {
            until("the signal to go on", || root.join("go").exists());
            logging::log_exit(0);
        }
        other => panic!("no such child: {other}"),
    }
}

fn records(root: &Path) -> String {
    let files = fs::read_dir(root.join("diagnostics")).into_iter().flatten().flatten();
    files.map(|file| fs::read_to_string(file.path()).unwrap_or_default()).collect()
}

fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn summary(root: &Path) -> String {
    diagnostics::report(&root.join("diagnostics"), "~", 7)
}

#[test]
fn every_end_is_told_apart_and_the_log_keeps_its_backtrace() {
    for (what, words) in [
        ("segv", "1: crashed; scout.log has the backtrace"),
        ("term", "1: asked to end"),
        ("kill", "1: broke off while the computer went on"),
        ("exit", "1: ended by a library before scout was done"),
        ("panic", "1: normally\n  1 internal errors (panics) caught"),
    ] {
        let root = tempfile::tempdir().unwrap();
        start(what, root.path()).wait().unwrap();
        let (summary, log) = (summary(root.path()), fs::read_to_string(root.path().join("scout.log")).unwrap());
        assert!(summary.contains(words), "{what}: {summary}");
        assert!(!summary.contains("Missing"), "{what}: {summary}");
        assert!(!records(root.path()).contains("secret"), "{what}");
        assert_eq!(log.contains("F crash: signal 11 (SIGSEGV), backtrace follows\n"), what == "segv", "{log}");
        assert_eq!(log.contains("logging::crash") || log.contains("(diagnostics::child"), what == "segv", "{log}");
    }
}

#[test]
fn sessions_that_overlap_each_have_a_file_of_their_own() {
    let root = tempfile::tempdir().unwrap();
    let mut children: Vec<Child> = (0..6).map(|_| start("wait", root.path())).collect();
    let all_begun = || records(root.path()).matches(r#""e":"begin""#).count() == 6;
    until("six sessions", all_begun);
    assert!(summary(root.path()).contains("  6: still running"), "{}", summary(root.path()));
    fs::write(root.path().join("go"), "").unwrap();
    for child in &mut children {
        assert!(child.wait().unwrap().success());
    }
    let summary = summary(root.path());
    assert!(summary.contains("from 6 files") && summary.contains("  6: normally"), "{summary}");
}
