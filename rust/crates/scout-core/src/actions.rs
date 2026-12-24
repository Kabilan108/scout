//! `action` and `menu` lines. Owner: C4. Qt source: actions.cpp. C3's config check calls these.

use std::collections::BTreeSet;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Action {
    pub name: String,
    pub label: String,
    pub icon: Option<PathBuf>,
    pub files_only: bool,
    pub confirm: bool,
    pub copy_output: bool,
    /// The selected paths are added when it runs.
    pub command: Vec<String>,
}

/// Reads the words after `action`. With a problem, `name` is still set if it was usable.
pub fn parse(_words: &[String]) -> (Action, Option<String>) {
    todo!("C4")
}
pub fn builtin_items() -> &'static [&'static str] {
    todo!("C4")
}
pub fn default_menu() -> Vec<String> {
    todo!("C4")
}
pub fn check_menu(_items: &[String], _action_names: &BTreeSet<String>) -> Option<String> {
    todo!("C4")
}
/// One black, white or grey tone, so the icon is redrawn in the theme's text color.
pub fn is_single_grey(_rgba: &[u8]) -> bool {
    todo!("C4")
}
