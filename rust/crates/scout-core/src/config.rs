//! scout.conf. Owner: C3. Qt source: config.cpp, and startup::checkConfig for `check`.

use std::path::{Path, PathBuf};

use crate::keymap::KeyMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigLine {
    pub number: usize,
    pub text: String,
    /// False when an error makes running the line pointless.
    pub run: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigReport {
    pub lines: Vec<ConfigLine>,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

impl ConfigReport {
    /// What `scout --check-config` prints.
    pub fn format(&self, _path: &Path) -> String {
        todo!("C3")
    }
}

/// $XDG_CONFIG_HOME/scout/scout.conf
pub fn default_path() -> PathBuf {
    todo!("C3")
}
pub fn option_names() -> &'static [&'static str] {
    todo!("C3")
}
/// The problem with `set name value`, if there is one.
pub fn check_option(_name: &str, _value: &str) -> Option<String> {
    todo!("C3")
}
/// The command line that `map <keys> ...` binds.
pub fn map_command(_arguments: &[String]) -> String {
    todo!("C3")
}
pub fn analyze(_text: &str, _defaults: &KeyMap) -> ConfigReport {
    todo!("C3")
}
/// `scout --check-config [FILE]`: the text to print and the exit status. `explicit` means the user named the file.
pub fn check(_path: &Path, _explicit: bool, _defaults: &KeyMap) -> (String, u8) {
    todo!("C3")
}
