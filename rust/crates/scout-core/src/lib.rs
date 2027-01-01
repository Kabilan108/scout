//! scout without its window: everything here runs and is tested with no display.
//!
//! Paths are `PathBuf` and never pass through `String` on their way to the file
//! system. Text for the screen comes from [`display_name`].

pub mod actions;
pub mod bulk_rename;
pub mod chooser;
pub mod clipboard;
pub mod commands;
pub mod config;
pub mod desktop;
pub mod diagnostics;
pub mod entry;
pub mod fileops;
pub mod finder;
pub mod fuzzy;
pub mod keymap;
pub mod launcher;
pub mod listing;
pub mod logging;
pub mod marks;
pub mod matcher;
pub mod mime;
pub mod report;
pub mod state;
pub mod theme;
pub mod undo;

use std::ffi::OsStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Stops background work. Clones share one flag.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// A file name for the screen: invalid UTF-8 shows as U+FFFD. Never turn the result back into a path.
pub fn display_name(name: &OsStr) -> String {
    name.to_string_lossy().into_owned()
}

/// An OS error in the words the C library uses, without Rust's " (os error N)".
pub fn os_message(error: &std::io::Error) -> String {
    let text = error.to_string();
    text.split(" (os error ").next().unwrap_or(&text).to_owned()
}

/// The processor time this thread has used. Tests measure with it, as a busy machine doesn't slow it down.
#[cfg(test)]
pub(crate) fn thread_time() -> std::time::Duration {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    std::time::Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}
