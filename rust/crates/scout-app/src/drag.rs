//! Dragging files out, and taking drops. Owner: U5. Qt source: startFileDrag and ColumnView's drag and drop in columnview.cpp.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use rune::{DragItem, DragOperation, DragOperations, DragOutcome, DropFeedback, El, Mods, Tx, WakeKey};
use scout_core::clipboard::{ClipboardFiles, PLAIN, URI_LIST};
use scout_core::display_name;
use scout_core::entry::{EntryKind, FileEntry};
use scout_core::fileops::TaskKind;

use crate::files::PLAIN_UTF8;
use crate::navigation::Slot;
use crate::status::count;
use crate::ui;
use crate::window::Scout;

/// How far the pointer moves before a press becomes a drag.
const THRESHOLD: f32 = 10.0;

/// A drag leaves a window right before it drops there. Rows that moved in between would take the wrong drop.
const LATEST_DROP: f64 = 0.25;
const LEFT: WakeKey = WakeKey::new(51);

/// The last drag of rows in any of this program's windows, until it is dropped.
struct RowDrag {
    paths: Vec<PathBuf>,
    /// The source can hear of the end before the window under the drag hears of the drop.
    ended: bool,
}

thread_local! {
    static ROW_DRAG: RefCell<Option<RowDrag>> = const { RefCell::new(None) };
}

/// Whether these files come from rows of scout. A drop inside the window it began in counts for Rune as a
/// drag of its own, so only the files tell.
fn from_rows(files: &[PathBuf]) -> bool {
    ROW_DRAG.with_borrow(|drag| drag.as_ref().is_some_and(|drag| drag.paths == files))
}

#[derive(Default)]
pub struct Drag {
    /// The folder row that would take the drop.
    pub over: Option<(Slot, PathBuf)>,
    hovering: bool,
    /// The drag left or ended, and at this time it won't drop here any more.
    leaves: Option<f64>,
    /// Held in this window.
    pub(crate) mods: Mods,
    /// Folders listed again while a drag hovered. Showing that would move the rows under it.
    changed: Vec<PathBuf>,
}

/// Shift moves, Ctrl copies and both link. Otherwise rows move inside scout, and the rest copies.
fn wanted(mods: Mods, from_rows: bool) -> TaskKind {
    match (mods.ctrl, mods.shift) {
        (true, true) => TaskKind::Link,
        (false, true) => TaskKind::Move,
        (true, false) => TaskKind::Copy,
        (false, false) if from_rows => TaskKind::Move,
        (false, false) => TaskKind::Copy,
    }
}

/// A source that doesn't offer to give its files away keeps them.
fn allowed(kind: TaskKind, offered: DragOperations) -> TaskKind {
    if kind == TaskKind::Move && !offered.contains(DragOperation::Move) { TaskKind::Copy } else { kind }
}

/// Wayland has no word for a link, and leaves the source's files alone as a copy does.
fn announced(kind: TaskKind) -> DragOperation {
    if kind == TaskKind::Move { DragOperation::Move } else { DragOperation::Copy }
}

impl Scout {
    fn row_drag(&self, slot: Slot, path: &Path) -> Option<DragItem> {
        // There, a press with these held marks files.
        if matches!(slot, Slot::Current) && (self.drag.mods.ctrl || self.drag.mods.shift) {
            return None;
        }
        self.drag_item(&self.row_paths(path))
    }

    /// The other marked files come along with a marked one.
    fn row_paths(&self, path: &Path) -> Vec<PathBuf> {
        if self.marks.contains(path) { self.marks.paths() } else { vec![path.into()] }
    }

    fn drag_item(&self, paths: &[PathBuf]) -> Option<DragItem> {
        let (label, kind) = match paths {
            [] => return None,
            [only] => (
                display_name(only.file_name().unwrap_or(only.as_os_str())),
                FileEntry::stat(only).map_or(EntryKind::File, |e| EntryKind::of(&e)),
            ),
            several => (count(several.len(), "item"), EntryKind::File),
        };
        // Rune writes the URL list itself, or sandboxed apps would get no access to the files.
        let mut item = DragItem::new().allow(DragOperation::Move).allow(DragOperation::Link).within_app();
        item = paths.iter().fold(item, DragItem::file);
        for (format, bytes) in (ClipboardFiles { paths: paths.to_vec(), cut: false }).encode() {
            if format == PLAIN {
                item = item.data(PLAIN_UTF8, bytes.clone());
            }
            if format != URI_LIST {
                item = item.data(format, bytes);
            }
        }
        match ui::drag::picture(&self.look, &label, kind, self.menu.layout.get().scale) {
            Some(picture) => Some(item.image(picture)),
            None => Some(item),
        }
    }

    /// From the window: some drag came in, or it left, also to drop.
    pub(crate) fn file_drag(&mut self, inside: bool, tx: &mut Tx) {
        if inside {
            (self.drag.hovering, self.drag.leaves) = (true, None);
            // What comes in after a drag ended is another one, whatever it carries.
            ROW_DRAG.with_borrow_mut(|drag| drag.take_if(|drag| drag.ended));
        } else {
            self.drag_leaves(tx);
        }
    }

    fn drag_leaves(&mut self, tx: &mut Tx) {
        if self.drag.hovering {
            let until = tx.clock() + LATEST_DROP;
            self.drag.leaves = Some(until);
            tx.wake_at_key(LEFT, until);
        }
    }

    /// False: what it lists again redraws by itself.
    pub(crate) fn poll_drag(&mut self, now: f64, tx: &mut Tx) -> bool {
        if self.drag.leaves.is_some_and(|until| now >= until) {
            self.no_drag(tx);
        }
        false
    }

    /// Shows what changed under a drag that is over. A pointer press says so too, should the end of one get lost:
    /// Wayland has none while something is dragged.
    pub(crate) fn no_drag(&mut self, tx: &mut Tx) {
        (self.drag.hovering, self.drag.leaves, self.drag.over) = (false, None, None);
        let changed = std::mem::take(&mut self.drag.changed);
        if !changed.is_empty() {
            self.folders_changed(&changed, tx);
        }
    }

    /// True if this folder's new rows have to wait for the drag to end.
    pub(crate) fn waits_for_drag(&mut self, folder: &Path) -> bool {
        if self.drag.hovering && !self.drag.changed.iter().any(|f| f == folder) {
            self.drag.changed.push(folder.into());
        }
        self.drag.hovering
    }

    fn dropped(&mut self, files: &[PathBuf], into: &Path, tx: &mut Tx) {
        self.settle(tx);
        // The keys held at the release decide. What the compositor settled on can lag behind them.
        let kind = allowed(wanted(tx.drag_mods(), from_rows(files)), tx.drag_operations());
        ROW_DRAG.set(None);
        self.start_transfer(kind, files.to_vec(), into, tx);
        self.no_drag(tx);
    }
}

/// Lets `source` be dragged out as the files `paths` gives.
pub fn draggable(source: El, paths: impl Fn(&Scout) -> Vec<PathBuf> + 'static) -> El {
    source
        .drag_out(move |s: &Scout| s.drag_item(&paths(s)))
        .drag_threshold(THRESHOLD)
        .on_drag_start(|_: &mut Scout, _| ROW_DRAG.set(None))
        .on_drag_end(|s: &mut Scout, _, tx| s.drag_leaves(tx))
}

/// A row, which takes the other marked files along if it is marked itself.
pub fn draggable_row(row: El, slot: Slot, path: &Path) -> El {
    let (path, started) = (path.to_owned(), path.to_owned());
    row.drag_out(move |s: &Scout| s.row_drag(slot, &path))
        .drag_threshold(THRESHOLD)
        .on_drag_start(move |s: &mut Scout, tx| {
            // The range stays as it was, whichever row the drag starts on.
            s.end_visual(tx);
            ROW_DRAG.set(Some(RowDrag { paths: s.row_paths(&started), ended: false }));
            let name = started.file_name().filter(|_| slot == Slot::Current);
            let row = name.and_then(|name| s.current.row_of(name));
            if let Some(row) = row {
                s.settle(tx);
                s.set_cursor(row as i64, tx);
            }
        })
        .on_drag_end(|s: &mut Scout, outcome, tx| {
            let dropped = !matches!(outcome, DragOutcome::NotAccepted | DragOutcome::Escaped | DragOutcome::Cancelled);
            ROW_DRAG.with_borrow_mut(|drag| {
                *drag = drag.take().filter(|_| dropped).map(|drag| RowDrag { ended: true, ..drag });
            });
            s.drag_leaves(tx);
        })
}

/// Lets `target` take files into the folder `into`.
pub fn takes_drops(target: El, into: &Path) -> El {
    let (into, itself, refused) = (into.to_owned(), into.to_owned(), into.to_owned());
    target
        .on_drop_files(move |s: &mut Scout, files, tx| s.dropped(files, &into, tx))
        .accepts_drag(move |_: &Scout, files| !files.contains(&itself))
        .drop_feedback(move |_: &Scout, info| {
            // Rune asks also about what isn't accepted.
            if info.paths().contains(&refused) {
                return DropFeedback::none();
            }
            let kind = allowed(wanted(info.mods(), from_rows(info.paths())), info.allowed());
            // The keys can change what is wanted right before the drop. With only that accepted, the compositor's last
            // choice would no longer fit, and Rune would refuse the drop.
            DropFeedback::from(announced(kind)).accepts(info.allowed())
        })
}

/// A folder's row: highlighted under a drag, and refusing itself instead of passing the drop on.
pub fn takes_drops_in_row(row: El, slot: Slot, folder: &Path) -> El {
    let here = (slot, folder.to_owned());
    takes_drops(row, folder).on_drop_rejected_hover(|_: &mut Scout, _, _| {}).on_drop_hover(move |s: &mut Scout, over, tx| {
        tx.instant();
        if over {
            s.drag.over = Some(here.clone());
        } else if s.drag.over.as_ref() == Some(&here) {
            s.drag.over = None;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_choose_the_operation() {
        let mods = |ctrl, shift| Mods { ctrl, shift, ..Mods::NONE };
        let both = DragOperations::COPY | DragOperations::MOVE;
        let choose = |ctrl, shift, from_row, offered| allowed(wanted(mods(ctrl, shift), from_row), offered);
        assert_eq!(choose(false, false, true, both), TaskKind::Move);
        assert_eq!(choose(false, false, false, both), TaskKind::Copy);
        for from_row in [true, false] {
            assert_eq!(choose(false, true, from_row, both), TaskKind::Move);
            assert_eq!(choose(true, false, from_row, both), TaskKind::Copy);
            assert_eq!(choose(true, true, from_row, both), TaskKind::Link);
            assert_eq!(choose(false, true, from_row, DragOperations::COPY), TaskKind::Copy);
        }
        assert_eq!(announced(TaskKind::Link), DragOperation::Copy);
        assert_eq!(announced(TaskKind::Move), DragOperation::Move);
    }
}
