//! File dialogs without the dialog. Owner: C6. Qt source: chooser.cpp and the chooser parts of mainwindow.cpp.

use std::path::PathBuf;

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
