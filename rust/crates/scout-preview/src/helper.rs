//! The programs that draw PDF pages and video stills. They answer on standard output, never in a file.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use scout_core::Cancel;

use crate::worker::POLL;

/// More than the largest still we ask for.
pub const MOST_OUTPUT: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Helpers {
    pub pdftoppm: Option<PathBuf>,
    pub pdfinfo: Option<PathBuf>,
    pub ffmpegthumbnailer: Option<PathBuf>,
    /// How long each may run.
    pub time_limit: Duration,
}

impl Default for Helpers {
    fn default() -> Self {
        Self { pdftoppm: None, pdfinfo: None, ffmpegthumbnailer: None, time_limit: Duration::from_secs(20) }
    }
}

impl Helpers {
    pub fn installed() -> Self {
        Self::on(&std::env::var_os("PATH").unwrap_or_default())
    }

    pub fn on(path: &OsStr) -> Self {
        let find = |name: &str| std::env::split_paths(path).map(|dir| dir.join(name)).find(|program| is_program(program));
        Self {
            pdftoppm: find("pdftoppm"),
            pdfinfo: find("pdfinfo"),
            ffmpegthumbnailer: find("ffmpegthumbnailer"),
            ..Self::default()
        }
    }
}

fn is_program(path: &Path) -> bool {
    path.is_absolute() && path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// A path no program takes for an option, or for standard input as "-" would be.
pub fn file_argument(path: &Path) -> OsString {
    if path.is_absolute() { path.into() } else { Path::new(".").join(path).into() }
}

/// What a new process does between fork and exec, where only system calls are safe.
#[allow(unsafe_code)]
mod child {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use rustix::process::{Signal, getpid, getppid, set_parent_process_death_signal};

    /// The kernel ends the program with the thread that starts it, however that ends. Windows close with `_exit`,
    /// which leaves nobody to do it. So the thread has to stay until it is done with the program, as
    /// [`run`](super::run) does.
    pub fn end_with_this_thread(command: &mut Command) {
        let scout = getpid();
        let ask = move || {
            set_parent_process_death_signal(Some(Signal::KILL))?;
            // The thread may have ended before it was asked.
            if getppid() == Some(scout) { Ok(()) } else { Err(io::ErrorKind::NotFound.into()) }
        };
        // SAFETY: two system calls and a comparison. Neither they nor making this error allocate or take a lock.
        unsafe { command.pre_exec(ask) };
    }
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // Both fail only for a child that is already gone.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What the program printed. `None` once cancelled, `Some(None)` when it failed, took too long, printed over `most`
/// bytes or was `unwanted`.
pub fn run(
    program: &Path,
    args: &[OsString],
    limit: Duration,
    most: usize,
    cancel: &Cancel,
    unwanted: &Cancel,
) -> Option<Option<Vec<u8>>> {
    let started = Instant::now();
    if cancel.is_cancelled() {
        return None;
    }
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    child::end_with_this_thread(&mut command);
    let Ok(child) = command.spawn() else { return Some(None) };
    let mut running = Running(child);
    let Some(mut stdout) = running.0.stdout.take() else { return Some(None) };

    let given_up = || unwanted.is_cancelled() || started.elapsed() >= limit;
    let wait = Timespec { tv_sec: 0, tv_nsec: POLL.as_nanos() as i64 };
    let mut output = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        if given_up() {
            return Some(None);
        }
        match poll(&mut [PollFd::new(&stdout, PollFlags::IN)], Some(&wait)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Ok(_) => {}
            Err(_) => return Some(None),
        }
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) if output.len() + n > most => return Some(None),
            Ok(n) => output.extend_from_slice(&chunk[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Some(None),
        }
    }
    loop {
        match running.0.try_wait() {
            Ok(Some(status)) => return Some(status.success().then_some(output)),
            Ok(None) if cancel.is_cancelled() => return None,
            Ok(None) if given_up() => return Some(None),
            Ok(None) => std::thread::sleep(POLL / 10),
            Err(_) => return Some(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_end_with_the_thread_that_started_them() {
        use std::os::unix::process::ExitStatusExt;
        let start = || {
            let mut command = Command::new("sleep");
            command.arg("60").stdin(Stdio::null());
            child::end_with_this_thread(&mut command);
            command.spawn()
        };
        let started = Instant::now();
        let mut left_behind = std::thread::spawn(start).join().unwrap().unwrap();
        assert_eq!(left_behind.wait().unwrap().signal(), Some(9));
        assert!(started.elapsed() < Duration::from_secs(30));
    }
}
