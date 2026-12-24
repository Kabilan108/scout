//! The command palette, the finder and open-with. Owner: U1. Qt source: promptCommand, commandItems, updateCommandList, promptFind, updateFinderList and showOpenWith in mainwindow.cpp.

use rune::Tx;

use crate::window::Scout;

impl Scout {
    /// `_initial` is the text to start with, such as "cd ".
    pub(crate) fn open_palette(&mut self, _initial: &str, tx: &mut Tx) {
        self.unported("command", tx);
    }
    /// `Ctrl-f`
    pub(crate) fn open_finder(&mut self, tx: &mut Tx) {
        self.unported("find", tx);
    }
    /// `o`: choose an application for the targets.
    pub(crate) fn open_with(&mut self, tx: &mut Tx) {
        self.unported("open-with", tx);
    }
}
