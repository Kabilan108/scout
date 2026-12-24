//! `scout --service`: org.freedesktop.FileManager1 and the FileChooser portal backend. Owner: C6.
//! Qt source: service.cpp. Working model: /vault/userdata/cache/scout-rune/spikes/service.
//! Knows nothing of windows: the app implements [`Windows`].

use std::path::PathBuf;

use scout_core::chooser::{ChooserRequest, ChooserResult};

/// One dialog's answer. Dropping it unanswered replies "failed", so a lost window can't hang the caller.
pub struct Reply {}

impl Reply {
    pub fn accept(self, _result: ChooserResult) {
        todo!("C6")
    }
    pub fn cancel(self) {
        todo!("C6")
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
    /// The caller withdrew the request: `cancel` its reply and close the window.
    fn withdraw(&self, id: u64);
    fn show(&self, show: Show);
    /// Nothing is open or running, so the service may retire.
    fn is_idle(&self) -> bool;
    /// The names are released and every call is answered: quit with this status.
    fn quit(&self, status: u8);
}

/// Keeps the bus thread. `stop` answers what is pending, releases the names and joins it.
pub struct ServiceHandle {}

impl ServiceHandle {
    pub fn stop(self) {
        todo!("C6")
    }
}

/// Starts the bus thread. `address` is `None` for the session bus. Call once the UI loop runs. Fails when there is no bus or neither name can be had.
pub fn start(_windows: impl Windows, _address: Option<&str>, _idle: std::time::Duration) -> Result<ServiceHandle, String> {
    todo!("C6")
}
/// Groups a FileManager1 call into one window per folder.
pub fn windows_for(_uris: &[String], _folders: bool, _properties: bool, _token: &str) -> Vec<Show> {
    todo!("C6")
}
