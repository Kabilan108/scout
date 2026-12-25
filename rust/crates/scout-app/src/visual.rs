//! Visual mode. Owner: U4. Qt source: startVisual, endVisual and updateVisual in mainwindow.cpp.

use std::ffi::OsString;

use rune::Tx;
use scout_core::commands::CommandId as Id;
use scout_core::marks::Marks;

use crate::window::Scout;

/// While this is there, everything between the anchor and the cursor is marked.
pub struct Visual {
    anchor: OsString,
    /// Stands in for the anchor when that is gone from the list.
    anchor_row: usize,
    /// The marks from before, which stay as the range grows and shrinks.
    base: Marks,
}

/// Only moving the cursor or the view keeps visual mode. Any other command ends it, then acts on the marks it left.
pub(crate) fn keeps_visual(id: Id) -> bool {
    matches!(
        id,
        Id::Visual
            | Id::Down
            | Id::Up
            | Id::Top
            | Id::Bottom
            | Id::HalfPageDown
            | Id::HalfPageUp
            | Id::PageDown
            | Id::PageUp
            | Id::Search
            | Id::SearchBack
            | Id::SearchNext
            | Id::SearchPrev
            | Id::PreviewDown
            | Id::PreviewUp
            | Id::ZoomIn
            | Id::ZoomOut
            | Id::ZoomReset
    )
}

impl Scout {
    pub fn is_visual(&self) -> bool {
        self.visual.is_some()
    }

    /// `v`
    pub(crate) fn toggle_visual(&mut self, tx: &mut Tx) {
        self.settle(tx);
        if self.is_visual() {
            self.end_visual(tx);
        } else if let Some(anchor) = self.current.name_at_cursor() {
            tx.instant();
            self.visual = Some(Visual { anchor, anchor_row: self.current.cursor, base: self.marks.clone() });
            self.update_visual();
        }
    }

    /// Keeps the marks. Call before anything changes them, the rows or the folder on the user's behalf.
    pub(crate) fn end_visual(&mut self, tx: &mut Tx) {
        self.settle(tx);
        if self.visual.take().is_some() {
            tx.instant();
        }
    }

    /// Call when the cursor or the rows changed.
    pub(crate) fn update_visual(&mut self) {
        let Some(visual) = self.visual.as_ref().filter(|_| self.current.loaded) else { return };
        let mut marks = visual.base.clone();
        if let Some(last) = self.current.len().checked_sub(1) {
            let anchor = self.current.row_of(&visual.anchor).unwrap_or(visual.anchor_row.min(last));
            let cursor = self.current.cursor.min(last);
            let range = anchor.min(cursor)..=anchor.max(cursor);
            marks.add(range.filter_map(|row| self.current.entry(row)).map(|e| e.path.clone()));
        }
        self.marks = marks;
    }
}
