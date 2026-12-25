//! Actions, the right-click menu, terminals and new windows. Owner: U5. Qt source: runAction to copyActionOutput, showContextMenu to addOpenWithMenu in mainwindow.cpp.

use rune::Tx;

use crate::window::Scout;

#[derive(Clone, Copy, Debug)]
pub(crate) enum TextOf {
    Paths,
    Names,
    Folder,
    DebugReport,
}

impl Scout {
    /// An `action` line.
    pub(crate) fn define_action(&mut self, _words: &[String], tx: &mut Tx) {
        self.unported("action", tx);
    }
    /// A `menu` line.
    pub(crate) fn set_menu(&mut self, _items: &[String], tx: &mut Tx) {
        self.unported("menu", tx);
    }
    /// On the targets.
    pub(crate) fn run_action(&mut self, _name: &str, tx: &mut Tx) {
        self.unported("run-action", tx);
    }
    /// `T`
    pub(crate) fn open_terminal(&mut self, tx: &mut Tx) {
        self.unported("terminal", tx);
    }
    /// `Ctrl-n`
    pub(crate) fn new_window(&mut self, tx: &mut Tx) {
        self.unported("new-window", tx);
    }
    /// As text, on the clipboard.
    pub(crate) fn copy_text(&mut self, _what: TextOf, tx: &mut Tx) {
        self.unported("copy-path", tx);
    }
    /// What the key map calls a binding that runs an action. Lane U5 finds the action.
    pub(crate) fn action_label(&self, _line: &str) -> Option<String> {
        None
    }
}
