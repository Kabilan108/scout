//! Bulk rename through an editor. Owner: U4. Qt source: bulkRename to finishBulkRename in mainwindow.cpp.

use rune::Tx;

use crate::window::Scout;

impl Scout {
    /// `R`
    pub(crate) fn bulk_rename(&mut self, tx: &mut Tx) {
        self.unported("bulk-rename", tx);
    }
}
