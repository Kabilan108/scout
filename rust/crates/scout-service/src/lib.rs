//! `scout --service`: org.freedesktop.FileManager1 and the FileChooser portal backend. Owner: C6.
//! Qt source: service.cpp. Working model: /vault/userdata/cache/scout-rune/spikes/service.
//! Knows nothing of windows: the app implements [`Windows`].

mod bus;
mod portal;

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use scout_core::chooser::{ChooserRequest, ChooserResult, clean_path};
use scout_core::clipboard::path_from_url;
use scout_core::logging::Level;

use bus::{Bus, Event};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Accepted(ChooserResult),
    Cancelled,
    Failed,
}

/// One dialog's answer. Dropping it unanswered replies "failed", so a lost window can't hang the caller.
pub struct Reply(Option<Box<dyn FnOnce(Answer) + Send>>);

impl Reply {
    /// `done` gets the one answer. The service makes its own; this is for testing windows without a bus.
    pub fn new(done: impl FnOnce(Answer) + Send + 'static) -> Self {
        Self(Some(Box::new(done)))
    }
    pub fn accept(self, result: ChooserResult) {
        self.send(Answer::Accepted(result));
    }
    pub fn cancel(self) {
        self.send(Answer::Cancelled);
    }
    fn send(mut self, answer: Answer) {
        if let Some(done) = self.0.take() {
            done(answer);
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            done(Answer::Failed);
        }
    }
}

/// One window to open for "Show in folder".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Show {
    pub folder: PathBuf,
    /// Revealed; marked too when there are several.
    pub items: Vec<PathBuf>,
    pub properties: bool,
    pub activation_token: String,
}

/// Called from the bus thread; implementations pass the work to the UI thread and return at once.
pub trait Windows: Send + Sync + 'static {
    fn choose(&self, id: u64, request: ChooserRequest, reply: Reply);
    /// The caller withdrew the request, or the bus is gone: `cancel` its reply and close the window.
    fn withdraw(&self, id: u64);
    fn show(&self, show: Show);
    /// Nothing is open or running, so the service may retire. False from the moment `show` returns,
    /// even if the UI thread has yet to open the window; otherwise the service could quit before it does.
    fn is_idle(&self) -> bool;
    /// The names are released and every call is answered: quit with this status. 1 when the bus went away.
    fn quit(&self, status: u8);
    fn log(&self, level: Level, text: &str);
}

/// Keeps the bus thread. `stop` answers what is pending, releases the names and joins it.
pub struct ServiceHandle {
    events: mpsc::Sender<Event>,
    thread: JoinHandle<()>,
}

impl ServiceHandle {
    /// Open dialogs are answered "failed". `quit` isn't called. Does nothing once the service has retired.
    /// Never call it from inside a [`Windows`] method, which would wait for itself.
    pub fn stop(self) {
        // Fails only when the thread has already finished.
        self.events.send(Event::Stop).ok();
        if let Err(panic) = self.thread.join() {
            std::panic::resume_unwind(panic);
        }
    }
}

const START_TIMEOUT: Duration = Duration::from_secs(25);

/// Starts the bus thread. `address` is `None` for the session bus. Call once the UI loop runs. Fails when there is no bus or neither name can be had.
pub fn start(windows: impl Windows, address: Option<&str>, idle: Duration) -> Result<ServiceHandle, String> {
    let (events, inbox) = mpsc::channel();
    let (ready, started) = mpsc::channel();
    let (address, own_events) = (address.map(str::to_owned), events.clone());
    let thread = std::thread::Builder::new()
        .name("dbus".into())
        .spawn(move || match Bus::connect(windows, address.as_deref(), idle, own_events) {
            // Nobody listens any more when connecting took too long; the bus closes with this thread.
            Ok(bus) if ready.send(Ok(())).is_err() => bus.abandon(),
            Ok(bus) => bus.run(&inbox),
            Err(e) => drop(ready.send(Err(e))),
        })
        .map_err(|e| scout_core::os_message(&e))?;
    match started.recv_timeout(START_TIMEOUT) {
        Ok(Ok(())) => Ok(ServiceHandle { events, thread }),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("the session bus does not answer".into()),
    }
}

/// Groups a FileManager1 call into one window per folder.
pub fn windows_for(uris: &[String], folders: bool, properties: bool, token: &str) -> Vec<Show> {
    let mut windows: Vec<Show> = Vec::new();
    for path in uris.iter().filter_map(|uri| local_path(uri)) {
        let folder = if folders { &path } else { path.parent().unwrap_or(Path::new("/")) };
        let at = windows.iter().position(|w| w.folder == folder).unwrap_or_else(|| {
            windows.push(Show { folder: folder.into(), items: Vec::new(), properties, activation_token: token.into() });
            windows.len() - 1
        });
        if !folders {
            windows[at].items.push(path);
        }
    }
    for window in &mut windows {
        // A window that starts at a folder opens it instead of revealing it.
        if let Some(first) = window.items.first().filter(|first| first.is_dir()) {
            window.folder = first.clone();
            if window.items.len() == 1 {
                window.items.clear();
            }
        }
    }
    windows
}

/// Callers may pass plain paths too.
fn local_path(uri: &str) -> Option<PathBuf> {
    let path = match uri.strip_prefix("file:") {
        // A URL naming another machine is taken for a path that starts with its name.
        Some(rest) => path_from_url(uri).or_else(|| match rest.trim_start_matches('/') {
            "" => None,
            rest => path_from_url(&format!("file:///{rest}")),
        })?,
        None => std::path::absolute(uri).ok()?,
    };
    Some(clean_path(&path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use scout_core::clipboard::file_url;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    fn show(folder: &Path, items: &[&Path]) -> Show {
        Show {
            folder: folder.into(),
            items: items.iter().map(|p| p.to_path_buf()).collect(),
            properties: false,
            activation_token: "token".into(),
        }
    }

    #[test]
    fn items_are_grouped_by_folder() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        std::fs::create_dir(base.join("alpha")).unwrap();
        for file in ["notes.md", "file2.txt", "alpha/one.md"] {
            std::fs::write(base.join(file), "").unwrap();
        }
        let (notes, file2, one) = (base.join("notes.md"), base.join("file2.txt"), base.join("alpha/one.md"));
        let uris = [file_url(&notes), file2.to_str().unwrap().into(), one.to_str().unwrap().into()];
        assert_eq!(
            windows_for(&uris, false, false, "token"),
            [show(base, &[&notes, &file2]), show(&base.join("alpha"), &[&one])]
        );
        assert!(windows_for(&uris[..1], false, true, "")[0].properties);

        let alpha = base.join("alpha");
        let folder = [file_url(&alpha) + "/"];
        assert_eq!(windows_for(&folder, true, false, "token"), [show(&alpha, &[])]);
        assert_eq!(windows_for(&folder, false, false, "token"), [show(&alpha, &[])], "a folder is opened, not revealed");
    }

    #[test]
    fn odd_uris() {
        let one = |uri: &str| windows_for(&[uri.into()], false, false, "token");
        let odd = PathBuf::from(OsString::from_vec(b"/x/caf\xe9".to_vec()));
        assert_eq!(one("file:///x/caf%E9"), [show(Path::new("/x"), &[&odd])]);
        assert_eq!(one("file:///x/./y/../a%20b"), [show(Path::new("/x"), &[Path::new("/x/a b")])]);
        assert_eq!(one("file://server/share/a"), [show(Path::new("/server/share"), &[Path::new("/server/share/a")])]);
        assert_eq!(one("file:///"), [show(Path::new("/"), &[])]);
        assert_eq!(one(""), []);
        assert_eq!(one("file://"), []);
    }
}
