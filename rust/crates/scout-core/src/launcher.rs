//! Every program scout starts goes through here, so tests can watch without starting any.
//! Owner: C4. Qt source: launcher.cpp.

use std::ffi::OsString;
use std::io;
use std::path::Path;

/// Starts a program that outlives scout.
pub fn start_detached(_program: &OsString, _arguments: &[OsString], _folder: &Path) -> io::Result<()> {
    todo!("C4")
}

/// Hands a file to the desktop's default handler. The filter sees the program "open-url" with the URL.
pub fn open_url(_path: &Path) -> io::Result<()> {
    todo!("C4")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunResult {
    pub started: bool,
    pub crashed: bool,
    pub exit_code: i32,
    /// The last megabyte, as for `err`.
    pub out: Vec<u8>,
    pub out_truncated: bool,
    /// Or why it could not start.
    pub err: Vec<u8>,
}

/// Runs a program with no shell, in a session of its own and writing to files, so it carries on when
/// scout quits. `done` is called from another thread, and never if scout quits first.
pub fn run(_program: &OsString, _arguments: &[OsString], _folder: &Path, _done: impl FnOnce(RunResult) + Send + 'static) {
    todo!("C4")
}
pub fn running_count() -> usize {
    todo!("C4")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: OsString,
    pub arguments: Vec<OsString>,
    pub folder: std::path::PathBuf,
}

/// Sees every launch first. Returning false keeps the program from starting: detached launches then
/// report success, and `run` never calls `done`.
/// The integration and app tests install one, so none of them opens a real program.
pub fn set_filter(_filter: impl Fn(&Launch) -> bool + Send + Sync + 'static) {
    todo!("C4")
}
pub fn clear_filter() {
    todo!("C4")
}

/// The end of a failed program's output, fit for a card: no escape codes or control characters, the last
/// six lines that say something, long ones cut. Qt source: FailureCard in overlays.cpp.
pub fn readable_tail(_output: &[u8]) -> Vec<String> {
    todo!("C4")
}
