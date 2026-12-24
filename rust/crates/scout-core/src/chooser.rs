//! File dialogs without the dialog. Owner: C6. Qt source: chooser.cpp and the chooser parts of mainwindow.cpp.

use std::path::{Path, PathBuf};

use crate::entry::FileEntry;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterRule {
    /// "*.png"
    Glob(String),
    /// "image/*"
    Mime(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFilter {
    pub name: String,
    pub rules: Vec<FilterRule>,
}

impl FileFilter {
    pub fn accepts(&self, _entry: &FileEntry) -> bool {
        todo!("C6")
    }
}

/// A checkbox when it has no options, otherwise a list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    /// `(id, label)`
    pub options: Vec<(String, String)>,
    pub selected: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChooserMode {
    #[default]
    Open,
    Save,
    SaveFiles,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChooserRequest {
    pub mode: ChooserMode,
    pub title: String,
    pub accept_label: String,
    pub multiple: bool,
    pub directory: bool,
    pub filters: Vec<FileFilter>,
    pub current_filter: Option<usize>,
    pub choices: Vec<Choice>,
    /// Save: the suggested name.
    pub current_name: String,
    pub current_folder: PathBuf,
    /// Save: an existing file to start from.
    pub current_file: Option<PathBuf>,
    /// SaveFiles: the names being saved.
    pub files: Vec<std::ffi::OsString>,
    /// The portal's window handle, "wayland:..." or "x11:...".
    pub parent_window: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChooserResult {
    pub paths: Vec<PathBuf>,
    pub filter: Option<usize>,
    /// `(id, selected)`
    pub choices: Vec<(String, String)>,
}

/// What a dialog starts with. Qt source: setChooser in mainwindow.cpp.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Start {
    pub window_title: String,
    pub folder: PathBuf,
    pub select: Option<std::ffi::OsString>,
    pub name: String,
    /// Bytes of `name` to preselect: the part before the extension.
    pub name_selection: std::ops::Range<usize>,
}
pub fn start(_request: &ChooserRequest) -> Start {
    todo!("C6")
}

/// `(hint, accept button)`. Qt source: updateChooserHint, and ChooserBar for the button's mnemonics.
pub fn labels(_request: &ChooserRequest, _folder: &Path, _home: &Path) -> (String, String) {
    todo!("C6")
}

/// What accepting does. Qt source: chooserAccept and chooserSave in mainwindow.cpp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Accept(Vec<PathBuf>),
    /// Ask first; accept this path on yes.
    ConfirmReplace(PathBuf),
    /// The name is a folder: go there and put the suggested name back.
    EnterFolder(PathBuf),
    /// Put this name in the field and focus it.
    UseName(std::ffi::OsString),
    Problem(String),
}

/// The window when the user accepts.
#[derive(Clone, Copy, Debug)]
pub struct Situation<'a> {
    pub folder: &'a Path,
    /// In the order the user sees.
    pub marks: &'a [PathBuf],
    pub cursor: Option<&'a FileEntry>,
    /// The text of the name field.
    pub name: &'a str,
    /// A file was opened, rather than the accept button pressed.
    pub from_cursor: bool,
    pub home: &'a Path,
}
pub fn accept(_request: &ChooserRequest, _now: Situation<'_>) -> Decision {
    todo!("C6")
}
