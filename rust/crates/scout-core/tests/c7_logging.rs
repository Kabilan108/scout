//! The log and the crash handler, which belong to a whole process. Every test here runs this
//! file's `child` in a process of its own, except the one that uses this process's log.

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use scout_core::logging;

const SEGV: i32 = 11;
const ABRT: i32 = 6;

fn is_stamped(line: &str, pid: u32) -> bool {
    let like = "0000-00-00 00:00:00.000";
    let shaped = line.len() > like.len()
        && line.bytes().zip(like.bytes()).all(|(c, l)| if l == b'0' { c.is_ascii_digit() } else { c == l });
    shaped && line[like.len()..].starts_with(&format!(" [{pid}] "))
}

#[test]
fn lines_are_written_and_the_file_rotates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log-rotate/scout.log");
    let rotated = dir.path().join("log-rotate/scout.log.1");
    let read = |p: &Path| fs::read_to_string(p).unwrap();
    logging::info("before open");
    assert_eq!(logging::path(), None);
    logging::open(&path, 4096).unwrap();
    assert_eq!(logging::path().as_ref(), Some(&path));
    logging::info("first line");
    logging::warning("two\nlines");
    let first = read(&path);
    assert!(is_stamped(&first, std::process::id()), "{first}");
    assert!(first[..60].contains("] I first line\n") && first.contains("] W two\n    lines\n"), "{first}");
    for i in 0..100 {
        logging::info(&format!("filler {i} {}", "x".repeat(60)));
    }
    logging::info("last line");
    logging::close();
    assert!(rotated.exists() && !dir.path().join("log-rotate/scout.log.2").exists());
    assert!(fs::metadata(&path).unwrap().len() <= 4096 + 200);
    assert!(fs::metadata(&rotated).unwrap().len() >= 4096);
    assert!(read(&path).contains("last line") && !read(&path).contains("first line"));
    // Nothing is written once closed.
    logging::info("after close");
    assert!(!read(&path).contains("after close"));
    assert_eq!(logging::path(), None);

    // A folder that can't be made is an error, and later lines are harmless.
    fs::write(dir.path().join("file"), "").unwrap();
    assert!(logging::open(&dir.path().join("file/scout.log"), 4096).is_err());
    assert_eq!(logging::path(), None);
    logging::info("to stderr only");
    logging::close();
}

struct Child {
    _dir: tempfile::TempDir,
    status: ExitStatus,
    log: String,
    stderr: String,
}

fn command(what: &str, log: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--ignored", "--exact", "child", "--nocapture"]);
    command.env("C7_CHILD", what).env("C7_LOG", log).env("RUST_BACKTRACE", "0").stdout(Stdio::null());
    command
}

fn run(what: &str) -> Child {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scout.log");
    let output = command(what, &path).output().unwrap();
    let log = fs::read_to_string(&path).unwrap_or_default();
    Child { _dir: dir, status: output.status, log, stderr: String::from_utf8_lossy(&output.stderr).into_owned() }
}

/// What a child process does. Only ever started by the tests above and below.
#[test]
#[ignore = "crashes on purpose; the other tests start it"]
fn child() {
    let Ok(what) = std::env::var("C7_CHILD") else { return };
    let path = PathBuf::from(std::env::var_os("C7_LOG").unwrap());
    let mut limit = rustix::process::getrlimit(rustix::process::Resource::Core);
    limit.current = Some(0);
    rustix::process::setrlimit(rustix::process::Resource::Core, limit).unwrap();
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable).unwrap();
    if let Some(writer) = what.strip_prefix("write ") {
        logging::open(&path, 60_000).unwrap();
        for i in 0..500 {
            logging::info(&format!("writer {writer} line {i} end"));
        }
        logging::log_exit(0);
        return;
    }
    logging::open(&path, logging::MAX_BYTES).unwrap();
    logging::install_crash_handler();
    logging::info("about to crash");
    // Sent to the process, so it arrives on the main thread, which is waiting for this one.
    let raise = |signal| {
        rustix::process::kill_process(rustix::process::getpid(), signal).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(20));
    };
    match what.as_str() {
        "abort" => std::process::abort(),
        "overflow" => println!("{}", overflow_the_stack(1)),
        "overflow in a thread" => println!("{}", std::thread::spawn(|| overflow_the_stack(1)).join().unwrap()),
        "segv" => raise(rustix::process::Signal::SEGV),
        "bus" => raise(rustix::process::Signal::BUS),
        "fpe" => raise(rustix::process::Signal::FPE),
        "ill" => raise(rustix::process::Signal::ILL),
        "term" => raise(rustix::process::Signal::TERM),
        "hup" => raise(rustix::process::Signal::HUP),
        "int" => raise(rustix::process::Signal::INT),
        "panic" => {
            let caught = std::thread::Builder::new().name("worker".into()).spawn(|| panic!("two\nlines")).unwrap().join();
            assert!(caught.is_err());
            logging::log_exit(0);
        }
        "exit" => std::process::exit(7),
        "segv after rotation" => {
            fs::rename(&path, path.with_extension("moved")).unwrap();
            raise(rustix::process::Signal::SEGV);
        }
        other => panic!("no such child: {other}"),
    }
}

#[expect(unconditional_recursion, reason = "it has to run out of stack")]
#[inline(never)]
fn overflow_the_stack(depth: u64) -> u64 {
    let block = std::hint::black_box([depth; 64]);
    overflow_the_stack(depth + 1) + block[(depth % 64) as usize]
}

fn assert_crash(child: &Child, signal: i32, name: &str) {
    assert_eq!(child.status.signal(), Some(signal), "{}\n{}", child.status, child.stderr);
    let header = format!("] F crash: signal {signal} ({name}), backtrace follows\n");
    let (before, trace) = child.log.split_once(&header).expect(&child.log);
    assert!(before.contains("] I about to crash\n"), "{}", child.log);
    assert!(child.stderr.contains(&header), "{}", child.stderr);
    assert!(
        trace.lines().count() > 3 && trace.lines().all(|l| l.contains('(') && l.contains("+0x") && l.contains(") [0x")),
        "{trace}"
    );
}

#[test]
fn crashes_log_the_signal_and_a_backtrace() {
    for (what, signal, name) in
        [("segv", SEGV, "SIGSEGV"), ("bus", 7, "SIGBUS"), ("fpe", 8, "SIGFPE"), ("ill", 4, "SIGILL"), ("abort", ABRT, "SIGABRT")]
    {
        let child = run(what);
        assert_crash(&child, signal, name);
        // The program's own functions have names, not just addresses.
        let function = if what == "abort" { "c7_logging::child" } else { "test::run_tests" };
        assert!(child.log.contains(function), "{what}: {}", child.log);
    }
}

#[test]
fn a_stack_overflow_is_logged_on_any_thread() {
    for what in ["overflow", "overflow in a thread"] {
        let child = run(what);
        assert_crash(&child, SEGV, "SIGSEGV");
        let trace = child.log.split_once("backtrace follows\n").unwrap().1;
        assert!(trace.lines().next().unwrap().contains("(c7_logging::overflow_the_stack+0x"), "{what}: {trace}");
    }
}

#[test]
fn a_crash_after_another_process_rotated_the_log_goes_to_the_new_file() {
    assert_eq!(run("segv after rotation").log.lines().next().map(|l| l.contains("] F crash: signal 11")), Some(true));
}

#[test]
fn ending_signals_are_noted_without_a_backtrace() {
    for (what, signal, name) in [("term", 15, "SIGTERM"), ("hup", 1, "SIGHUP"), ("int", 2, "SIGINT")] {
        let child = run(what);
        assert_eq!(child.status.signal(), Some(signal));
        assert!(child.log.ends_with(&format!("] W terminated by signal {signal} ({name})\n")), "{}", child.log);
    }
}

#[test]
fn a_panic_is_logged_with_message_place_and_backtrace() {
    let child = run("panic");
    assert!(child.status.success(), "{}", child.stderr);
    let (_, panic) = child.log.split_once("] F crash: panic in thread worker at ").expect(&child.log);
    assert!(panic.starts_with("crates/scout-core/tests/c7_logging.rs:"), "{panic}");
    assert!(panic.contains(": two\n    lines, backtrace follows\n") && panic.contains("c7_logging::child"), "{panic}");
    assert!(child.log.ends_with("] I exit status 0\n"), "{}", child.log);
}

#[test]
fn an_early_exit_is_noted() {
    let child = run("exit");
    assert_eq!(child.status.code(), Some(7));
    assert!(child.log.ends_with("] W exit() called before main() returned\n"), "{}", child.log);
}

#[test]
fn processes_share_the_file_without_losing_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scout.log");
    // Four times 500 lines of about 55 bytes: enough to rotate once, not twice.
    let mut children: Vec<_> =
        (0..4).map(|i| command(&format!("write {i}"), &path).stderr(Stdio::null()).spawn().unwrap()).collect();
    for child in &mut children {
        assert!(child.wait().unwrap().success());
    }
    let mut lines: Vec<String> = Vec::new();
    for file in ["scout.log.1", "scout.log"] {
        lines.extend(fs::read_to_string(dir.path().join(file)).unwrap().lines().map(str::to_owned));
    }
    assert_eq!(lines.len(), 4 * 501);
    for (writer, child) in children.iter().enumerate() {
        let mine: Vec<_> = lines.iter().filter(|l| is_stamped(l, child.id()) && l.contains("] I writer ")).collect();
        assert_eq!(mine.len(), 500);
        for (i, line) in mine.iter().enumerate() {
            assert!(line.ends_with(&format!("] I writer {writer} line {i} end")), "{line}");
        }
    }
}
