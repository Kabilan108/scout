//! Notices writes to the file shown. The folder's own watch only sees files come, go and get renamed.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use rune::AppHandle;
use rune_fs_watch::{RecursiveMode, Watcher};
use scout_core::logging;

use crate::window::Scout;

/// Files the cursor only passes aren't worth a watch.
const RESTED: Duration = Duration::from_millis(250);

pub struct FileWatch {
    handle: AppHandle<Scout>,
    /// To the thread that watches, once there was something to watch.
    paths: Option<Sender<Option<PathBuf>>>,
}

impl FileWatch {
    pub fn new(handle: AppHandle<Scout>) -> Self {
        Self { handle, paths: None }
    }

    /// Watches this file instead of the last. Never waits: a dead network mount only holds up the thread.
    pub fn set(&mut self, path: Option<PathBuf>) {
        if self.paths.is_none() {
            if path.is_none() {
                return;
            }
            let (sender, paths) = channel();
            let handle = self.handle.clone();
            let started =
                std::thread::Builder::new().name("preview-watcher".into()).spawn(move || watch(&paths, &handle));
            if let Err(e) = started {
                logging::warning(&format!("can't watch the previewed file: {e}"));
                return;
            }
            self.paths = Some(sender);
        }
        if let Some(paths) = &self.paths {
            // Fails only if watching isn't possible here, which was logged.
            let _ = paths.send(path);
        }
    }
}

fn watch(paths: &Receiver<Option<PathBuf>>, handle: &AppHandle<Scout>) {
    let mut watched: Option<Watcher> = None;
    while let Ok(mut path) = paths.recv() {
        // Dropped first, so that no more than one is open.
        drop(watched.take());
        loop {
            match paths.recv_timeout(RESTED) {
                Ok(newer) => path = newer,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        let Some(path) = path else { continue };
        let tell = teller(handle.clone(), path.clone());
        let first = tell.clone();
        let mut watcher = match Watcher::new(move |_| tell()) {
            Ok(watcher) => watcher,
            Err(e) => return logging::warning(&format!("can't watch the previewed file: {e}")),
        };
        // It may be gone already. The folder's watch reports that.
        if watcher.watch(&path, RecursiveMode::NonRecursive).is_ok() {
            watched = Some(watcher);
            // It may have changed before the watch began.
            first();
        }
    }
}

/// Tells the window that the file may have changed. Until it has listened, more changes say nothing new.
fn teller(handle: AppHandle<Scout>, path: PathBuf) -> impl Fn() + Clone + Send + 'static {
    let told = Arc::new(AtomicBool::new(false));
    move || {
        if told.swap(true, Ordering::AcqRel) {
            return;
        }
        let (told, path) = (told.clone(), path.clone());
        handle.update_if(move |s, tx| {
            told.store(false, Ordering::Release);
            s.preview_file_changed(&path, tx);
            false
        });
    }
}
