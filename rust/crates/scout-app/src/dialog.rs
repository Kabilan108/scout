//! File chooser windows. Owner: U6. Qt source: the chooser parts of mainwindow.cpp and chooser.cpp.

use rune::Tx;

use crate::window::Scout;

impl Scout {
    /// Accepts what is chosen.
    pub(crate) fn choose(&mut self, tx: &mut Tx) {
        self.unported("choose", tx);
    }
    /// `Alt-f`
    pub(crate) fn next_file_filter(&mut self, tx: &mut Tx) {
        self.unported("choose-filter", tx);
    }
}
