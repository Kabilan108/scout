//! scout.log, shared by every scout process. Owner: C7. Qt source: logging.cpp.

use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Debug,
    Info,
    Warning,
    Error,
    Fatal,
}

/// $XDG_STATE_HOME/scout/scout.log
pub fn default_path() -> PathBuf {
    todo!("C7")
}
/// Appends to `path` and to stderr. Past `max_bytes` the file moves to `path`.1. Before this, `write` does nothing.
pub fn open(_path: &Path, _max_bytes: u64) -> io::Result<()> {
    todo!("C7")
}
pub fn close() {
    todo!("C7")
}
pub fn path() -> Option<PathBuf> {
    todo!("C7")
}
pub fn write(_level: Level, _text: &str) {
    todo!("C7")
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
pub fn install_crash_handler() {
    todo!("C7")
}
/// Logs main's exit status. An exit from anywhere else is logged as such.
pub fn log_exit(_status: i32) {
    todo!("C7")
}
/// "0.5.0 (abc1234)"
pub fn version() -> String {
    todo!("C7")
}
