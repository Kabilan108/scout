//! Installed applications and terminals. Owner: C4. Qt source: desktopentry.cpp.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopApp {
    /// "org.gnome.Loupe.desktop"
    pub id: String,
    pub name: String,
    pub exec: String,
    pub icon: String,
    pub file: PathBuf,
    pub terminal: bool,
    pub mime_types: Vec<String>,
}

impl DesktopApp {
    /// One argv per program to start; %f apps start once per file.
    pub fn command_lines(&self, _paths: &[PathBuf]) -> Vec<Vec<std::ffi::OsString>> {
        todo!("C4")
    }
    pub fn launch(&self, _paths: &[PathBuf], _folder: &Path) -> Result<(), String> {
        todo!("C4")
    }
}

/// The .desktop files and mimeapps.list files, read once.
#[derive(Debug, Default)]
pub struct DesktopApps {}

impl DesktopApps {
    pub fn load() -> Self {
        todo!("C4")
    }
    /// Apps that open every one of these types, the user's default first.
    pub fn apps_for(&self, _mime_types: &[String]) -> Vec<&DesktopApp> {
        todo!("C4")
    }
    pub fn all(&self) -> Vec<&DesktopApp> {
        todo!("C4")
    }
    pub fn find(&self, _id: &str) -> Option<&DesktopApp> {
        todo!("C4")
    }
}

pub fn split_exec(_exec: &str) -> Vec<String> {
    todo!("C4")
}
pub fn terminal_program() -> Option<String> {
    todo!("C4")
}
pub fn terminal_folder_args(_terminal: &str, _folder: &Path) -> Vec<std::ffi::OsString> {
    todo!("C4")
}
/// Arguments that go before the command a terminal should run.
pub fn terminal_exec_args(_terminal: &str) -> Vec<String> {
    todo!("C4")
}
/// The folder `gd` opens: XDG_DOWNLOAD_DIR from user-dirs.dirs.
pub fn downloads_folder() -> PathBuf {
    todo!("C4")
}
