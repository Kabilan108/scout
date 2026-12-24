//! The properties shelf. Owner: U3. Qt source: toggleProperties and updateProperties in mainwindow.cpp, PropertiesShelf in overlays.cpp.

use rune::Tx;

use crate::window::Scout;

impl Scout {
    /// `Alt-Enter`
    pub(crate) fn toggle_properties(&mut self, tx: &mut Tx) {
        self.unported("properties", tx);
    }
}
