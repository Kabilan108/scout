//! Renaming many files as lines of text. Owner: C1. Qt source: bulkRenameLines to finishBulkRename and
//! editorCommand in mainwindow.cpp.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The text to edit. Names that can't be a line of UTF-8 are refused.
pub fn to_text(_paths: &[PathBuf], _folder: &Path) -> Result<String, String> {
    todo!("C1")
}
/// The renames the edited text asks for; unchanged lines are left out.
pub fn from_text(_paths: &[PathBuf], _edited: &[u8], _folder: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    todo!("C1")
}

/// How to open the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Editor {
    pub argv: Vec<OsString>,
    pub in_terminal: bool,
}
/// `configured` is `set editor`; `visual` and `editor` are $VISUAL and $EDITOR. Falls back to nvim, vim and vi in `path`.
pub fn editor(
    _configured: &str,
    _visual: Option<&str>,
    _editor: Option<&str>,
    _path: Option<&std::ffi::OsStr>,
    _file: &Path,
) -> Option<Editor> {
    todo!("C1")
}
