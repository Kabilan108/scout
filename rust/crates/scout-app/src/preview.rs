//! The preview pane. Owner: U3. Qt source: updatePreview, preview-down and preview-up in mainwindow.cpp, and preview.cpp.

use rune::Tx;

use crate::window::Scout;

impl Scout {
    /// `J` is 1 and `K` is -1, times the count. Turns the pages of a PDF.
    pub(crate) fn scroll_preview(&mut self, _by: i64, tx: &mut Tx) {
        self.unported("preview-down", tx);
    }
}
