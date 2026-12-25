//! Alone in its process, because an atfork handler can't be taken back.

use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};

/// Stands for a library that takes its locks in one: it must run for the fork scout's threads
/// may be in the middle of, and never in the child that fork made.
#[allow(unsafe_code)]
mod handler {
    use super::{AtomicI32, Ordering};

    pub static LOG: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn before_fork() {
        // SAFETY: write is async-signal-safe, and the byte outlives the call.
        unsafe { libc::write(LOG.load(Ordering::SeqCst), b"x".as_ptr().cast(), 1) };
    }

    pub fn install() {
        // SAFETY: the handler is a function, so it is there for as long as the process.
        assert_eq!(unsafe { libc::pthread_atfork(Some(before_fork), None, None) }, 0);
    }
}

#[test]
fn detaching_forks_only_once_through_the_c_library() {
    use std::os::fd::AsRawFd;
    let folder = tempfile::tempdir().unwrap();
    let log = folder.path().join("log");
    let file = std::fs::File::create(&log).unwrap();
    handler::LOG.store(file.as_raw_fd(), Ordering::SeqCst);
    handler::install();
    // It fails to start, which is reported from past the second fork.
    let missing = folder.path().join("missing").into();
    scout_core::launcher::start_detached(&missing, &[], Path::new(""), None).unwrap_err();
    assert_eq!(std::fs::read(log).unwrap(), b"x");
}
