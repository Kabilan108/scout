//! Copying, moving, trashing, creating and undoing. Owner: lead. Qt source: yank to confirmDelete, undo to applyRenames in mainwindow.cpp.

use rune::Tx;

use crate::window::Scout;

impl Scout {
    /// `yy` and `dd`
    pub(crate) fn yank(&mut self, _cut: bool, tx: &mut Tx) {
        self.unported("copy", tx);
    }
    /// `pp` and `pl`
    pub(crate) fn paste(&mut self, _link: bool, tx: &mut Tx) {
        self.unported("paste", tx);
    }
    /// `dD`
    pub(crate) fn trash_targets(&mut self, tx: &mut Tx) {
        self.unported("trash", tx);
    }
    /// `dX`, after asking.
    pub(crate) fn delete_targets(&mut self, tx: &mut Tx) {
        self.unported("delete", tx);
    }
    /// `uu`
    pub(crate) fn undo(&mut self, tx: &mut Tx) {
        self.unported("undo", tx);
    }
    /// `ur`
    pub(crate) fn restore_targets(&mut self, tx: &mut Tx) {
        self.unported("restore", tx);
    }
    /// After asking.
    pub(crate) fn empty_trash(&mut self, tx: &mut Tx) {
        self.unported("empty-trash", tx);
    }
    /// Asks when `name` is empty.
    pub(crate) fn rename(&mut self, _name: &str, tx: &mut Tx) {
        self.unported("rename", tx);
    }
    /// Asks when `name` is empty.
    pub(crate) fn create(&mut self, _name: &str, _folder: bool, tx: &mut Tx) {
        self.unported("create", tx);
    }
}
