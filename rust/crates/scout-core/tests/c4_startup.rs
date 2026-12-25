//! Alone in its process, because it changes how the process treats SIGCHLD.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use scout_core::launcher::{self, RunResult};

#[allow(unsafe_code)]
mod child_signal {
    extern "C" fn handler(_: libc::c_int) {}

    /// The action and the flags.
    pub fn set(action: libc::sighandler_t, flags: libc::c_int) {
        // SAFETY: all zeros is a valid action, and the structure outlives the call.
        unsafe {
            let mut new: libc::sigaction = std::mem::zeroed();
            (new.sa_sigaction, new.sa_flags) = (action, flags);
            assert_eq!(libc::sigaction(libc::SIGCHLD, &new, std::ptr::null_mut()), 0);
        }
    }

    pub fn get() -> libc::sighandler_t {
        // SAFETY: as above.
        unsafe {
            let mut now: libc::sigaction = std::mem::zeroed();
            assert_eq!(libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut now), 0);
            now.sa_sigaction
        }
    }

    pub fn own_handler() -> libc::sighandler_t {
        handler as extern "C" fn(libc::c_int) as libc::sighandler_t
    }
}

fn run(program: &Path, folder: &Path) -> RunResult {
    let (send, receive) = mpsc::channel();
    launcher::run(&program.into(), &[], folder, move |result| send.send(result).unwrap());
    receive.recv_timeout(Duration::from_secs(20)).unwrap()
}

#[test]
fn exit_statuses_are_kept_from_startup_on() {
    let folder = tempfile::tempdir().unwrap();
    let program = folder.path().join("program");
    let mut file = std::fs::File::create(&program).unwrap();
    writeln!(file, "#!/bin/sh\n[ -z \"$1\" ] || touch \"$1\"\nexit 3").unwrap();
    file.set_permissions(std::fs::Permissions::from_mode(0o755)).unwrap();
    drop(file);

    // Without the startup function, a detached program still counts as started.
    child_signal::set(libc::SIG_IGN, 0);
    let ran = folder.path().join("ran");
    launcher::start_detached(&program.clone().into(), &[ran.clone().into()], folder.path(), None).unwrap();
    let start = Instant::now();
    while !ran.exists() {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(5));
    }
    // Launching leaves the signal to whoever set it.
    assert_eq!(child_signal::get(), libc::SIG_IGN);

    for (action, flags) in [(libc::SIG_IGN, 0), (libc::SIG_DFL, libc::SA_NOCLDWAIT)] {
        child_signal::set(action, flags);
        launcher::prepare_process().unwrap();
        let result = run(&program, folder.path());
        assert_eq!((result.started, result.exit_code), (true, 3), "{action} {flags}: {result:?}");
    }

    child_signal::set(child_signal::own_handler(), libc::SA_RESTART);
    assert_eq!(run(&program, folder.path()).exit_code, 3);
    assert_eq!(child_signal::get(), child_signal::own_handler());
}
