//! `scout --report`: a debug report safe to post in public. Owner: C7. Qt source: report.cpp.

use std::path::PathBuf;

use crate::config::ConfigReport;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    pub platform: String,
    pub desktop: String,
    pub session_type: String,
    pub home: PathBuf,
    pub config_path: PathBuf,
    pub log_path: PathBuf,
}

impl Environment {
    pub fn current(_platform: &str) -> Self {
        todo!("C7")
    }
}

/// `analyze` checks the text of the config. The Qt line becomes "Rune <revision>".
pub fn build(_environment: &Environment, _analyze: impl FnOnce(&str) -> ConfigReport) -> String {
    todo!("C7")
}
/// Paths under `home` become `~/…`, except those in `keep`, which only get `home` shortened to `~`.
pub fn redact_home(_text: &str, _home: &str, _keep: &[&str]) -> String {
    todo!("C7")
}
