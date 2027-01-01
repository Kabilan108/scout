//! scout.log, shared by every scout process. Qt source: logging.cpp.
//!
//! Every process appends whole lines with `O_APPEND`. Whichever notices that the file is full
//! moves it aside under a lock on the old inode, and the others follow once they see that their
//! descriptor no longer is the file at the path.

mod crash;
mod stamp;
mod symbols;

use std::ffi::{CString, OsString};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use rustix::fs::{FlockOperation, Mode, OFlags};

use crate::diagnostics::{self, End};
pub(crate) use crash::publish_diagnostics;

/// What scout opens its log with.
pub const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Debug,
    Info,
    Warning,
    Error,
    Fatal,
}

impl Level {
    fn letter(self) -> char {
        match self {
            Level::Debug => 'D',
            Level::Info => 'I',
            Level::Warning => 'W',
            Level::Error => 'E',
            Level::Fatal => 'F',
        }
    }
}

struct Log {
    path: PathBuf,
    c_path: CString,
    max_bytes: u64,
    /// `None` when the file could not be opened: lines then only go to stderr.
    file: Option<OwnedFd>,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);
static EXIT_LOGGED: AtomicBool = AtomicBool::new(false);

fn lock() -> MutexGuard<'static, Option<Log>> {
    LOG.lock().unwrap_or_else(PoisonError::into_inner)
}

/// $XDG_STATE_HOME/scout/scout.log
pub fn default_path() -> PathBuf {
    path_in(std::env::var_os("XDG_STATE_HOME"), std::env::home_dir())
}

fn path_in(state_home: Option<OsString>, home: Option<PathBuf>) -> PathBuf {
    state_home
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.unwrap_or_else(|| "/".into()).join(".local/state"))
        .join("scout/scout.log")
}

/// Appends to `path` and to stderr. Past `max_bytes` the file moves to `path`.1. Before this, `write` does nothing.
/// After an error lines still go to stderr.
pub fn open(path: &Path, max_bytes: u64) -> io::Result<()> {
    let mut log = lock();
    // The path is opened again after every rotation, by when the current folder may be another one.
    let path = std::path::absolute(path)?;
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let folder = path.parent().map_or(Ok(()), std::fs::create_dir_all);
    let file = open_file(&c_path);
    let result = folder.and(file.as_ref().map(|_| ()).map_err(|&e| e.into()));
    let mut next = Log { path, c_path, max_bytes, file: file.ok() };
    next.publish();
    next.rotate_if_needed();
    // A crash before the first line needs it too.
    stamp::now(crash::local_offset);
    *log = Some(next);
    crash::at_exit(|| {
        if !EXIT_LOGGED.load(Ordering::Relaxed) {
            warning("exit() called before main() returned");
            diagnostics::finish(End::Early);
        }
    });
    result
}

pub fn close() {
    let mut log = lock();
    crash::publish(None, None);
    *log = None;
}

/// `None` unless lines are going to a file.
pub fn path() -> Option<PathBuf> {
    lock().as_ref().filter(|l| l.file.is_some()).map(|l| l.path.clone())
}

/// Whether all of it is in the file now.
pub fn write(level: Level, text: &str) -> bool {
    let body = text.replace('\n', "\n    ");
    let mut log = lock();
    let Some(log) = log.as_mut() else { return false };
    let line = format!("{} [{}] {} {body}\n", stamp::now(crash::local_offset), std::process::id(), level.letter());
    write_all(rustix::stdio::stderr(), line.as_bytes());
    // Before writing: an idle process's descriptor may point at a rotated, even deleted, file.
    log.rotate_if_needed();
    if log.file.is_none() {
        // The folder may be back, or a descriptor free again.
        log.file = open_file(&log.c_path).ok();
        log.publish();
    }
    log.file.as_ref().is_some_and(|file| write_all(file.as_fd(), line.as_bytes()))
}
pub fn info(text: &str) {
    write(Level::Info, text);
}
pub fn warning(text: &str) {
    write(Level::Warning, text);
}
pub fn error(text: &str) {
    write(Level::Error, text);
}

/// Fatal signals and panics write a backtrace, then die by the default action so a core dump still happens.
/// SIGTERM, SIGHUP and SIGINT are noted without one. A panic is logged as "crash: panic …" and then
/// unwinds or aborts as usual. Call it from the main thread, after [`open`].
pub fn install_crash_handler() {
    crash::install();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        diagnostics::panicked();
        if path().is_none() {
            return previous(panic);
        }
        let thread = std::thread::current();
        let place = panic.location().map_or_else(|| "unknown place".to_owned(), ToString::to_string);
        write(
            Level::Fatal,
            &format!(
                "crash: panic in thread {} at {place}: {}, backtrace follows\n{}",
                thread.name().unwrap_or("(unnamed)"),
                panic.payload_as_str().unwrap_or("(no message)"),
                std::backtrace::Backtrace::force_capture().to_string().trim_end(),
            ),
        );
    }));
}

/// Logs main's exit status. An exit from anywhere else is logged as such.
pub fn log_exit(status: i32) {
    EXIT_LOGGED.store(true, Ordering::Relaxed);
    info(&format!("exit status {status}"));
    diagnostics::finish(End::Status(status));
}

/// "0.6.0 (abc1234)"
pub fn version() -> String {
    format!("{} ({})", env!("CARGO_PKG_VERSION"), env!("SCOUT_COMMIT"))
}

impl Log {
    fn publish(&self) {
        crash::publish(self.file.as_ref().map(OwnedFd::as_fd), Some(&self.c_path));
    }

    fn rotate_if_needed(&mut self) {
        let Some(file) = &self.file else { return };
        let Ok(ours) = rustix::fs::fstat(file) else { return };
        let full = u64::try_from(ours.st_size).is_ok_and(|size| size >= self.max_bytes);
        if !full && !is_stale(file.as_fd(), &self.c_path) {
            return;
        }
        // Everyone still writing to this file locks the same inode, so only the first to get here
        // renames it; the rest see it replaced and reopen. Closing the old descriptor unlocks.
        let locked = rustix::io::retry_on_intr(|| rustix::fs::flock(file, FlockOperation::LockExclusive));
        if locked.is_ok() && !is_stale(file.as_fd(), &self.c_path) {
            let mut rotated = self.path.clone().into_os_string();
            rotated.push(".1");
            // Failing leaves the full file in place, and the next line tries again.
            let _ = rustix::fs::rename(&self.path, &rotated);
        }
        let old = std::mem::replace(&mut self.file, open_file(&self.c_path).ok());
        self.publish();
        drop(old);
    }
}

fn open_file(path: &std::ffi::CStr) -> rustix::io::Result<OwnedFd> {
    rustix::fs::open(path, OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND | OFlags::CLOEXEC, Mode::from_raw_mode(0o644))
}

/// True if `file` no longer is the file at `path`: another process rotated it.
fn is_stale(file: BorrowedFd, path: &std::ffi::CStr) -> bool {
    match (rustix::fs::fstat(file), rustix::fs::stat(path)) {
        (Ok(ours), Ok(there)) => (ours.st_dev, ours.st_ino) != (there.st_dev, there.st_ino),
        _ => true,
    }
}

/// What can't be written is dropped. False if that is any of it.
fn write_all(to: BorrowedFd, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        match rustix::io::write(to, data) {
            Ok(n) if n > 0 => data = &data[n..],
            Err(rustix::io::Errno::INTR) => {}
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_path_follows_xdg_state_home() {
        let home = Some(PathBuf::from("/home/you"));
        assert_eq!(path_in(Some("/state".into()), home.clone()), Path::new("/state/scout/scout.log"));
        for unusable in [None, Some("".into()), Some("relative".into())] {
            assert_eq!(path_in(unusable, home.clone()), Path::new("/home/you/.local/state/scout/scout.log"));
        }
    }

    #[test]
    fn the_version_names_the_commit() {
        let version = version();
        let commit =
            version.strip_prefix(concat!(env!("CARGO_PKG_VERSION"), " (")).and_then(|v| v.strip_suffix(')')).expect(&version);
        assert!(!commit.is_empty() && !commit.contains(' '), "{version}");
    }
}
