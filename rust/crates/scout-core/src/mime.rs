//! File types from the freedesktop shared-mime-info database. Owner: C4. Replaces QMimeDatabase;
//! golden/mime.json has its answers for names.

use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MimeType {
    /// "text/x-rust"
    pub name: String,
    /// "Rust source code"
    pub comment: String,
}

impl MimeType {
    /// This type or an ancestor is `name`.
    pub fn inherits(&self, _name: &str) -> bool {
        todo!("C4")
    }
}

/// By name, then by content when the name doesn't settle it. "inode/directory" for folders.
pub fn for_path(_path: &Path) -> MimeType {
    todo!("C4")
}
pub fn for_name(_name: &str) -> MimeType {
    todo!("C4")
}
