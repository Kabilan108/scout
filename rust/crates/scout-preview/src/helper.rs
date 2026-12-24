//! The programs that draw PDF pages and video stills. They answer on standard output, never in a file.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use scout_core::Cancel;

use crate::worker::POLL;

/// More than the largest page or still we ask for.
const MOST_OUTPUT: usize = 128 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Helpers {
    pub pdftoppm: Option<PathBuf>,
    pub pdfinfo: Option<PathBuf>,
    pub ffmpegthumbnailer: Option<PathBuf>,
}

impl Helpers {
    pub fn installed() -> Self {
        Self::on(&std::env::var_os("PATH").unwrap_or_default())
    }

    pub fn on(path: &OsStr) -> Self {
        let find = |name: &str| std::env::split_paths(path).map(|dir| dir.join(name)).find(|program| is_program(program));
        Self { pdftoppm: find("pdftoppm"), pdfinfo: find("pdfinfo"), ffmpegthumbnailer: find("ffmpegthumbnailer") }
    }
}

fn is_program(path: &Path) -> bool {
    path.is_absolute() && path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // Both fail only for a child that is already gone.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What the program printed. `None` once cancelled, `Some(None)` when it failed.
pub fn run(program: &Path, args: &[OsString], cancel: &Cancel) -> Option<Option<Vec<u8>>> {
    if cancel.is_cancelled() {
        return None;
    }
    let child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let Ok(child) = child else { return Some(None) };
    let mut running = Running(child);
    let Some(mut stdout) = running.0.stdout.take() else { return Some(None) };

    let wait = Timespec { tv_sec: 0, tv_nsec: POLL.as_nanos() as i64 };
    let mut output = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        match poll(&mut [PollFd::new(&stdout, PollFlags::IN)], Some(&wait)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Ok(_) => {}
            Err(_) => return Some(None),
        }
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(_) if output.len() >= MOST_OUTPUT => return Some(None),
            Ok(n) => output.extend_from_slice(&chunk[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Some(None),
        }
    }
    loop {
        match running.0.try_wait() {
            Ok(Some(status)) => return Some(status.success().then_some(output)),
            Ok(None) if cancel.is_cancelled() => return None,
            Ok(None) => std::thread::sleep(POLL / 10),
            Err(_) => return Some(None),
        }
    }
}
