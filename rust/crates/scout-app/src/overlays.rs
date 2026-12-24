//! Which-key, tasks, the key map sheet and the failure card. Owner: U2. Qt source: showWhichKey, handleOverlayKey, showTasks and showKeyMap in mainwindow.cpp; the cards in overlays.cpp.

use rune::Tx;

use crate::window::Scout;

impl Scout {
    /// `w`
    pub(crate) fn show_tasks(&mut self, tx: &mut Tx) {
        self.unported("tasks", tx);
    }
    /// The key map sheet.
    pub(crate) fn show_keymap(&mut self, tx: &mut Tx) {
        self.unported("keymap", tx);
    }
}
