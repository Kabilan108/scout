//! `/`, `n`, `N` and `f`. Owner: U1. Qt source: promptFilter, promptSearch, searchNext and searchPosition in mainwindow.cpp.

use rune::Tx;

use crate::window::Scout;

impl Scout {
    /// `f`
    pub(crate) fn open_filter(&mut self, tx: &mut Tx) {
        self.unported("filter", tx);
    }
    /// `/`
    pub(crate) fn open_search(&mut self, _backwards: bool, tx: &mut Tx) {
        self.unported("search", tx);
    }
    /// `n` is 1 and `N` is -1.
    pub(crate) fn search_next(&mut self, _direction: i64, tx: &mut Tx) {
        self.unported("search-next", tx);
    }
}
