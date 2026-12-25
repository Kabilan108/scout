//! Programs really started, all of them scripts these tests write.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, getsid, kill_process, kill_process_group};
use scout_core::launcher::{self, RunResult};
use tempfile::TempDir;

/// One test at a time: they count running programs, and a fork while another test writes its
/// script would keep the script open for writing, which stops it from starting.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn script(folder: &TempDir, name: &str, body: &str) -> OsString {
    let path = folder.path().join(name);
    let mut file = std::fs::File::create(&path).unwrap();
    write!(file, "#!/bin/sh\n{body}").unwrap();
    file.set_permissions(std::fs::Permissions::from_mode(0o755)).unwrap();
    path.into()
}

fn until(what: &str, mut happens: impl FnMut() -> bool) {
    let start = Instant::now();
    while !happens() {
        assert!(start.elapsed() < Duration::from_secs(20), "waited too long: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn read_when_there(path: &Path) -> Vec<u8> {
    until(&format!("{} appears", path.display()), || path.exists());
    std::fs::read(path).unwrap()
}

fn run(program: &OsString, arguments: &[OsString], folder: &Path) -> RunResult {
    let (send, receive) = mpsc::channel();
    let caller = std::thread::current().id();
    launcher::run(program, arguments, folder, move |result| {
        assert_ne!(std::thread::current().id(), caller);
        send.send(result).unwrap();
    });
    receive.recv_timeout(Duration::from_secs(20)).unwrap()
}

fn run_script(body: &str) -> RunResult {
    let folder = tempfile::tempdir().unwrap();
    run(&script(&folder, "program", body), &[], folder.path())
}

/// Runs a script both ways. It writes to "$1.new", which is then moved to $1.
fn both_ways(body: &str, check: impl Fn(&str, Vec<u8>)) {
    both_ways_as(&format!("{{\n{body}}} > \"$1.new\"\n"), check);
}

/// The same for a script that opens "$1.new" itself.
fn both_ways_as(body: &str, check: impl Fn(&str, Vec<u8>)) {
    let folder = tempfile::tempdir().unwrap();
    let program = script(&folder, "program", &format!("{body}mv \"$1.new\" \"$1\"\n"));
    let answer = |name: &str| folder.path().join(name);
    launcher::start_detached(&program, &[answer("detached").into()], folder.path(), None).unwrap();
    check("detached", read_when_there(&answer("detached")));
    assert!(run(&program, &[answer("run").into()], folder.path()).started);
    check("run", read_when_there(&answer("run")));
}

#[test]
fn programs_get_scouts_environment_unchanged() {
    let _alone = alone();
    let sorted = |mut all: Vec<Vec<u8>>| {
        all.sort();
        all
    };
    let ours = sorted(std::env::vars_os().map(|(k, v)| [k.as_bytes(), b"=", v.as_bytes()].concat()).collect());
    both_ways("cat /proc/$$/environ\n", |how, environment| {
        let theirs = environment.split(|&b| b == 0).filter(|v| !v.is_empty()).map(<[u8]>::to_vec).collect();
        assert_eq!(sorted(theirs), ours, "{how}");
    });
}

#[test]
fn programs_get_none_of_scouts_open_files() {
    let _alone = alone();
    let folder = tempfile::tempdir().unwrap();
    let secret = std::fs::File::create(folder.path().join("secret")).unwrap();
    // As a C library might leave one.
    rustix::io::fcntl_setfd(&secret, rustix::io::FdFlags::empty()).unwrap();
    // Only `ls` writes to the file, so the shell has nothing of its own open but its script.
    let ours = |fd: u32| std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap().to_str().unwrap().to_owned();
    both_ways_as("ls -l /proc/$$/fd > \"$1.new\"\n", |how, listing| {
        let listing = String::from_utf8(listing).unwrap();
        let open: Vec<(u32, &str)> = listing
            .lines()
            .filter_map(|line| line.split_once(" -> "))
            .map(|(before, target)| (before.rsplit(' ').next().unwrap().parse().unwrap(), target))
            .collect();
        let target = |fd: u32| open.iter().find(|(own, _)| *own == fd).unwrap_or_else(|| panic!("{how}: {listing}")).1;
        assert_eq!(target(0), "/dev/null", "{how}");
        if how == "run" {
            assert!(target(1).ends_with(" (deleted)") && target(2).ends_with(" (deleted)"), "{listing}");
            assert_ne!(target(1), target(2));
        } else {
            assert_eq!([target(1), target(2)], [ours(1), ours(2)]);
        }
        let others: Vec<_> = open.iter().filter(|(fd, _)| *fd > 2).collect();
        assert!(matches!(others[..], [(_, script)] if script.ends_with("/program")), "{how}: {listing}");
    });
}

#[test]
fn programs_leave_scouts_session_and_terminal() {
    let _alone = alone();
    let ours = getsid(None).unwrap().as_raw_nonzero().get().to_string();
    both_ways("cat /proc/$$/stat\n", |how, stat| {
        let stat = String::from_utf8(stat).unwrap();
        let fields: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
        let (parent, session, terminal) = (fields[1], fields[3], fields[4]);
        assert_ne!(session, ours, "{how}");
        assert_eq!(terminal, "0", "{how}");
        assert_eq!(parent == std::process::id().to_string(), how == "run", "{how}");
    });
}

#[test]
fn finished_programs_leave_no_zombies() {
    let _alone = alone();
    both_ways("echo $$\n", |how, pid| {
        let process = PathBuf::from(format!("/proc/{}", String::from_utf8(pid).unwrap().trim()));
        until(&format!("the {how} program is gone"), || !process.exists());
    });
}

#[allow(unsafe_code)]
fn block_a_signal() {
    // SAFETY: all zeros is an empty set, which outlives the calls.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigaddset(&mut set, libc::SIGUSR2);
        assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()), 0);
    }
}

/// Not a test: stands in for scout in those that start it, because they kill it, give it other
/// signals or look at its output.
#[test]
#[ignore = "started by other tests"]
fn scout_stand_in() {
    let Some(folder) = std::env::var_os("SCOUT_STAND_IN").map(PathBuf::from) else { return };
    launcher::prepare_process().unwrap();
    block_a_signal();
    let program = folder.join("program").into();
    let answer = |name: &str| folder.join(name).into();
    launcher::start_detached(&program, &[answer("detached")], &folder, None).unwrap();
    let (send, receive) = mpsc::channel();
    launcher::run(&program, &[answer("run")], &folder, move |result| send.send(result).unwrap());
    let result = receive.recv_timeout(Duration::from_secs(60)).unwrap();
    assert!(result.started && result.exit_code == 0, "{result:?}");
    until("the test is done with it", || folder.join("quit").exists());
}

/// A command that runs it, with an optional shell line first.
fn stand_in(folder: &TempDir, first: &str) -> Command {
    let mut command = Command::new(script(folder, "scout", &format!("{first}\nexec \"$0.real\" \"$@\"\n")));
    std::os::unix::fs::symlink(std::env::current_exe().unwrap(), folder.path().join("scout.real")).unwrap();
    command.args(["--exact", "scout_stand_in", "--ignored", "--nocapture"]);
    command.env("SCOUT_STAND_IN", folder.path()).stdout(Stdio::null()).stderr(Stdio::null());
    command
}

#[test]
fn programs_get_default_signals() {
    let _alone = alone();
    let folder = tempfile::tempdir().unwrap();
    // The shell changes some of its own, but passes on to grep what it was started with.
    script(&folder, "program", "grep '^Sig[BI]' /proc/self/status > \"$1.new\"\nmv \"$1.new\" \"$1\"\n");
    // Ignored signals stay ignored across exec, so this scout ignores them from the start.
    let mut scout = stand_in(&folder, "trap '' HUP INT USR1 PIPE CHLD").spawn().unwrap();
    for name in ["detached", "run"] {
        let signals = String::from_utf8(read_when_there(&folder.path().join(name))).unwrap();
        let sets: Vec<&str> = signals.split_whitespace().collect();
        assert_eq!(sets, ["SigBlk:", "0000000000000000", "SigIgn:", "0000000000000000"], "{name}");
    }
    std::fs::write(folder.path().join("quit"), "").unwrap();
    assert!(scout.wait().unwrap().success());
}

#[test]
fn detached_programs_keep_scouts_output() {
    let _alone = alone();
    let folder = tempfile::tempdir().unwrap();
    script(&folder, "program", "echo \"${1##*/} says out\"\necho \"${1##*/} says err\" >&2\ntouch \"$1\"\n");
    let log = |name: &str| folder.path().join(name);
    let mut scout = stand_in(&folder, "")
        .stdout(std::fs::File::create(log("out")).unwrap())
        .stderr(std::fs::File::create(log("err")).unwrap())
        .spawn()
        .unwrap();
    for name in ["detached", "run"] {
        read_when_there(&log(name));
    }
    std::fs::write(log("quit"), "").unwrap();
    assert!(scout.wait().unwrap().success());
    for name in ["out", "err"] {
        let text = std::fs::read_to_string(log(name)).unwrap();
        assert!(text.contains(&format!("detached says {name}\n")), "{text}");
        assert!(!text.contains("run says"), "{text}");
    }
}

#[test]
fn programs_get_the_file_limit_scout_started_with() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let _alone = alone();
    let started_with = getrlimit(Resource::Nofile);
    launcher::prepare_process().unwrap();
    let raised = started_with.current.map(|soft| if Some(soft) == started_with.maximum { soft - 1 } else { soft + 1 });
    setrlimit(Resource::Nofile, Rlimit { current: raised, ..started_with }).unwrap();
    // A later call changes nothing.
    launcher::prepare_process().unwrap();
    let expected = started_with.current.map_or("unlimited".into(), |soft| soft.to_string());
    both_ways("ulimit -S -n\n", |how, limit| assert_eq!(String::from_utf8(limit).unwrap().trim(), expected, "{how}"));
    setrlimit(Resource::Nofile, started_with).unwrap();
}

#[test]
fn an_activation_token_is_for_one_program_only() {
    let _alone = alone();
    let folder = tempfile::tempdir().unwrap();
    let program = script(&folder, "program", "cat /proc/$$/environ > \"$1.new\"\nmv \"$1.new\" \"$1\"\n");
    let ours: Vec<Vec<u8>> = std::env::vars_os()
        .filter(|(key, _)| key != "XDG_ACTIVATION_TOKEN")
        .map(|(key, value)| [key.as_bytes(), b"=", value.as_bytes()].concat())
        .collect();
    let mut with_token = [ours, vec![b"XDG_ACTIVATION_TOKEN=for you".to_vec()]].concat();
    with_token.sort();
    let answer = folder.path().join("answer");
    launcher::start_detached(&program, &[answer.clone().into()], folder.path(), Some("for you")).unwrap();
    let environment = read_when_there(&answer);
    let mut theirs: Vec<_> = environment.split(|&b| b == 0).filter(|v| !v.is_empty()).map(<[u8]>::to_vec).collect();
    theirs.sort();
    assert_eq!(theirs, with_token);
    assert_ne!(std::env::var_os("XDG_ACTIVATION_TOKEN"), Some("for you".into()));
}

#[test]
fn scout_keeps_one_descriptor_per_output_file() {
    let _alone = alone();
    let folder = tempfile::tempdir().unwrap();
    let program = script(
        &folder,
        "program",
        "touch \"$1.started\"\ni=0; while [ ! -e \"$1\" ] && [ $i -lt 1000 ]; do sleep 0.02; i=$((i+1)); done\n",
    );
    let deleted_files = || {
        let open = std::fs::read_dir("/proc/self/fd").unwrap().flatten();
        open.filter(|fd| std::fs::read_link(fd.path()).is_ok_and(|to| to.to_string_lossy().ends_with(" (deleted)"))).count()
    };
    let before = deleted_files();
    let go = folder.path().join("go");
    let (send, receive) = mpsc::channel();
    launcher::run(&program, &[go.clone().into()], folder.path(), move |result| send.send(result).unwrap());
    read_when_there(&folder.path().join("go.started"));
    // The script may be faster than the thread that started it.
    until("the copies for the program are closed", || deleted_files() == before + 2);
    std::fs::write(go, "").unwrap();
    assert!(receive.recv_timeout(Duration::from_secs(20)).unwrap().started);
}

#[test]
fn programs_outlive_scout_and_its_terminal() {
    let _alone = alone();
    let folder = tempfile::tempdir().unwrap();
    script(
        &folder,
        "program",
        "trap 'echo hangup >> \"$1.log\"' HUP INT TERM\ntouch \"$1.started\"\n\
         i=0; while [ ! -e go ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done\n\
         echo out; echo err >&2\necho finished >> \"$1.log\"\nmv \"$1.log\" \"$1\"\n",
    );
    let mut scout = stand_in(&folder, "").process_group(0).spawn().unwrap();
    for name in ["detached.started", "run.started"] {
        read_when_there(&folder.path().join(name));
    }
    // What the kernel does to the foreground group when its terminal goes away.
    let group = Pid::from_child(&scout);
    kill_process_group(group, Signal::HUP).unwrap();
    kill_process(group, Signal::KILL).ok();
    scout.wait().unwrap();
    std::fs::write(folder.path().join("go"), "").unwrap();
    for name in ["detached", "run"] {
        assert_eq!(read_when_there(&folder.path().join(name)), b"finished\n", "{name}");
    }
}

#[test]
fn actions_outlive_their_window() {
    let _alone = alone();
    let folder = tempfile::tempdir().unwrap();
    let (go, done) = (folder.path().join("go"), folder.path().join("done"));
    let slow = script(&folder, "slow", "while [ ! -e \"$1\" ]; do sleep 0.05; done\necho out\necho err >&2\ntouch \"$2\"\n");
    let window = Arc::new(Mutex::new(None));
    let weak = Arc::downgrade(&window);
    launcher::run(&slow, &[go.clone().into(), done.clone().into()], folder.path(), move |result| {
        if let Some(window) = weak.upgrade() {
            *window.lock().unwrap() = Some(result);
        }
    });
    assert_eq!(launcher::running_count(), 1);
    drop(window);
    assert!(!done.exists());
    std::fs::write(go, "").unwrap();
    until("the action finishes", || done.exists());
    until("nothing runs", || launcher::running_count() == 0);
}

#[test]
fn results_say_how_the_program_ended() {
    let _alone = alone();
    let result = run_script("if read line; then echo input; else echo none; fi\necho problem >&2\nexit 3\n");
    let expected =
        RunResult { started: true, exit_code: 3, out: b"none\n".into(), err: b"problem\n".into(), ..RunResult::default() };
    assert_eq!(result, expected);
    let result = run_script("echo before\nkill -KILL $$\n");
    assert_eq!((result.started, result.crashed, result.exit_code, &result.out[..]), (true, true, 9, &b"before\n"[..]));
    assert_eq!(launcher::running_count(), 0);
}

#[test]
fn only_the_last_megabyte_is_kept() {
    let _alone = alone();
    let result = run_script("head -c 1100000 /dev/zero | tr '\\0' ' '\necho end\nhead -c 1048576 /dev/zero >&2\n");
    assert_eq!((result.out.len(), result.out_truncated), (1024 * 1024, true));
    assert!(result.out.ends_with(b" end\n"));
    assert_eq!(result.err.len(), 1024 * 1024);
    assert!(!run_script("head -c 1048576 /dev/zero\n").out_truncated);
}

#[test]
fn failing_to_start_is_explained() {
    let _alone = alone();
    let folder = tempfile::tempdir().unwrap();
    let fails = |program: &OsString, folder: &Path| {
        let result = run(program, &[], folder);
        assert!(!result.started);
        String::from_utf8(result.err).unwrap()
    };
    assert_eq!(fails(&"scout-no-such-program".into(), folder.path()), "scout-no-such-program isn't on scout's PATH");
    let missing = folder.path().join("missing");
    let execve = "Child process set up failed: execve: No such file or directory";
    assert_eq!(fails(&missing.clone().into(), folder.path()), execve);
    let program = script(&folder, "program", "exit 0\n");
    assert_eq!(fails(&program, &missing), "Child process set up failed: chdir: No such file or directory");
    for (program, folder) in
        [(&"scout-no-such-program".into(), folder.path()), (&missing.clone().into(), folder.path()), (&program, &missing)]
    {
        let error = launcher::start_detached(program, &[], folder, None).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(launcher::start_detached(&program, &[], folder.path(), None).is_err());
    assert_eq!(launcher::running_count(), 0);
}

#[test]
fn scripts_need_an_interpreter_line() {
    let _alone = alone();
    let folder = tempfile::tempdir().unwrap();
    let program = script(&folder, "program", "");
    let trace = folder.path().join("ran");
    std::fs::write(&program, "touch ran\n").unwrap();
    let result = run(&program, &[], folder.path());
    assert!(!result.started);
    assert_eq!(result.err, b"Child process set up failed: execve: Exec format error");
    let error = launcher::start_detached(&program, &[], folder.path(), Some("token")).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::ENOEXEC));
    assert!(!trace.exists());
}

#[test]
fn arguments_and_folder_keep_their_bytes() {
    let _alone = alone();
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join(OsStr::from_bytes(b"caf\xe9 dir"));
    std::fs::create_dir(&folder).unwrap();
    let program = script(&root, "program", "printf '%s|' \"$@\"\npwd -P\n");
    let arguments = [OsString::from_vec(b"\xff $(x) 'y'".into()), OsString::new(), "two words".into()];
    let result = run(&program, &arguments, &folder);
    let shown = [b"\xff $(x) 'y'||two words|", folder.canonicalize().unwrap().as_os_str().as_bytes(), b"\n"].concat();
    assert_eq!(result.out, shown);
}

#[test]
fn many_threads_can_start_programs_at_once() {
    let _alone = alone();
    let folder = tempfile::tempdir().unwrap();
    let program = script(&folder, "program", "echo \"$1\"\n[ -z \"$2\" ] || touch \"$2\"\n");
    std::thread::scope(|scope| {
        for thread in 0..8 {
            let (program, folder) = (&program, folder.path());
            scope.spawn(move || {
                for i in 0..5 {
                    let word = format!("{thread}-{i}");
                    assert_eq!(run(program, &[word.clone().into()], folder).out, format!("{word}\n").as_bytes());
                    let file = folder.join(&word);
                    launcher::start_detached(program, &[word.into(), file.clone().into()], folder, None).unwrap();
                    until("the detached program ran", || file.exists());
                }
            });
        }
    });
    assert_eq!(launcher::running_count(), 0);
}
