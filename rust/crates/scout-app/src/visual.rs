//! Visual mode. Owner: U4. Qt source: startVisual, endVisual and updateVisual in mainwindow.cpp.

use rune::Tx;

use crate::window::Scout;

impl Scout {
    pub fn is_visual(&self) -> bool {
        false
    }
    /// `v`
    pub(crate) fn toggle_visual(&mut self, tx: &mut Tx) {
        self.unported("visual", tx);
    }
}
