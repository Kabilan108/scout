//! `action` and `menu` lines. Owner: C3. Qt source: actions.cpp, and fillContextMenu in mainwindow.cpp for `menu_rows`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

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
/// `~` stands for `home`.
pub fn parse(_words: &[String], _home: &Path) -> (Action, Option<String>) {
    todo!("C3")
}
pub fn builtin_items() -> &'static [&'static str] {
    todo!("C3")
}
pub fn default_menu() -> Vec<String> {
    todo!("C3")
}
pub fn check_menu(_items: &[String], _action_names: &BTreeSet<String>) -> Option<String> {
    todo!("C3")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuRow {
    Divider,
    /// One of [`builtin_items`].
    Builtin(String),
    /// An action's name, and whether it can run on the selection.
    Action {
        name: String,
        enabled: bool,
    },
}

/// The menu to show: `actions` expanded, no stray dividers, no actions in a file chooser.
pub fn menu_rows(_menu: &[String], _actions: &[Action], _folder_selected: bool, _in_chooser: bool) -> Vec<MenuRow> {
    todo!("C3")
}
