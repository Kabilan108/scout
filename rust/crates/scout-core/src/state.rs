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
