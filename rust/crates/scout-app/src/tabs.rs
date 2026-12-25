//! Tabs and the saved session. Owner: U4. Qt source: saveTab to updateTabs and restoreSession in mainwindow.cpp.

use rune::Tx;

use crate::window::Scout;

impl Scout {
    /// The folder of each tab.
    pub fn tab_folders(&self) -> Vec<&std::path::Path> {
        vec![&self.current.path]
    }
    /// From 0.
    pub fn active_tab(&self) -> usize {
        0
    }
    /// At `path`, or here.
    pub(crate) fn new_tab(&mut self, _path: Option<&str>, tx: &mut Tx) {
        self.unported("new-tab", tx);
    }
    /// `gt` is 1 and `gp` is -1.
    pub(crate) fn step_tab(&mut self, _by: i64, tx: &mut Tx) {
        self.unported("next-tab", tx);
    }
    /// Counts from 1.
    pub(crate) fn go_to_tab(&mut self, _number: &str, tx: &mut Tx) {
        self.unported("tab", tx);
    }
    /// `uq`
    pub(crate) fn reopen_tab(&mut self, tx: &mut Tx) {
        self.unported("reopen-tab", tx);
    }
}
