//! state.json, readable by the Qt build and written the way it does. Owner: C3. Qt source: state.cpp.

use std::io;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub tabs: Vec<PathBuf>,
    pub active: usize,
}

/// $XDG_STATE_HOME/scout/state.json
pub fn default_path() -> PathBuf {
    todo!("C3")
}

pub struct StateFile {
    pub path: PathBuf,
}

impl StateFile {
    pub fn font_size(&self) -> Option<f64> {
        todo!("C3")
    }
    pub fn set_font_size(&self, _points: Option<f64>) -> io::Result<()> {
        todo!("C3")
    }
    pub fn session(&self) -> Option<Session> {
        todo!("C3")
    }
    pub fn set_session(&self, _session: &Session) -> io::Result<()> {
        todo!("C3")
    }
}

impl Session {
    /// Without folders that are gone, and with `active` still on the same tab. `None` when none is left.
    /// Qt source: restoreSession in mainwindow.cpp.
    pub fn resolve(self) -> Option<Self> {
        todo!("C3")
    }
}

/// The text size: configured, or what zoom left behind. Qt source: setFontSize, zoom, resetZoom in theme.cpp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    pub configured: f64,
    pub zoomed: Option<f64>,
}

impl Zoom {
    pub fn points(&self) -> f64 {
        self.zoomed.unwrap_or(self.configured)
    }
    /// Stays within 6 to 32.
    pub fn by(&mut self, _points: f64) {
        todo!("C3")
    }
}
