//! Dragging files out, and taking drops. Owner: U5. Qt source: startFileDrag and ColumnView's drag and drop in columnview.cpp.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rune::{DragItem, DragOperation, DragOperations, DropFeedback, El, Mods, Tx};
use scout_core::clipboard::{ClipboardFiles, PLAIN, URI_LIST};
use scout_core::display_name;
use scout_core::entry::{EntryKind, FileEntry};
use scout_core::fileops::TaskKind;
use scout_core::logging;

use crate::navigation::Slot;
use crate::programs::PLAIN_UTF8;
use crate::status::count;
use crate::ui;
use crate::window::Scout;

/// How far the pointer moves before a press becomes a drag.
const THRESHOLD: f32 = 10.0;

/// A drag's source can hear of its end before the window under it hears of the drop.
const LATEST_DROP: Duration = Duration::from_secs(2);

/// The last drag of rows in any of this program's windows.
struct RowDrag {
    paths: Vec<PathBuf>,
    ended: Option<Instant>,
}

thread_local! {
    static ROW_DRAG: RefCell<Option<RowDrag>> = const { RefCell::new(None) };
}

/// Whether these files come from rows of scout. A drop inside the window it began in counts for Rune as a
/// drag of its own, so only the files tell.
fn from_rows(files: &[PathBuf]) -> bool {
    ROW_DRAG.with_borrow(|drag| {
        let recent = |drag: &&RowDrag| drag.ended.is_none_or(|ended| ended.elapsed() < LATEST_DROP);
        drag.as_ref().filter(recent).is_some_and(|drag| drag.paths == files)
    })
}

/// What a drop asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub kind: TaskKind,
    pub sources: Vec<PathBuf>,
    pub into: PathBuf,
}

#[derive(Default)]
pub struct Drag {
    /// The folder row that would take the drop.
    pub over: Option<(Slot, PathBuf)>,
    hovering: bool,
    /// Held in this window.
    pub(crate) mods: Mods,
    /// Folders that changed while a drag hovered. Listing them then would move the rows under it.
    changed: Vec<PathBuf>,
    /// Kept for tests.
    pub transfers: Vec<Transfer>,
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
    /// Starts copying, moving or linking what was dropped.
    pub fn start_transfer(&mut self, kind: TaskKind, sources: Vec<PathBuf>, into: &Path, tx: &mut Tx) {
        let what = count(sources.len(), "item");
        logging::info(&format!("dropped {what} into {}: {kind:?}", into.display()));
        self.drag.transfers.push(Transfer { kind, sources, into: into.into() });
        self.unported("dropping files", tx);
    }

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

    /// From the window: some drag came in, or it left or dropped.
    pub(crate) fn file_drag(&mut self, inside: bool, _: &mut Tx) {
        self.drag.hovering = inside;
        if !inside {
            self.drag_is_over();
        }
    }

    /// Lists what changed under the drag.
    pub(crate) fn drag_is_over(&mut self) {
        self.drag.hovering = false;
        self.drag.over = None;
        let changed = std::mem::take(&mut self.drag.changed);
        if !changed.is_empty() {
            self.folders_changed(&changed);
        }
    }

    /// True if these have to wait for the drag to end.
    pub(crate) fn hold_changes(&mut self, folders: &[PathBuf]) -> bool {
        if self.drag.hovering {
            let new = folders.iter().filter(|f| !self.drag.changed.contains(f)).cloned().collect::<Vec<_>>();
            self.drag.changed.extend(new);
        }
        self.drag.hovering
    }

    fn dropped(&mut self, files: &[PathBuf], into: &Path, tx: &mut Tx) {
        self.settle(tx);
        self.drag.over = None;
        // The keys held at the release decide. What the compositor settled on can lag behind them.
        let kind = allowed(wanted(tx.drag_mods(), from_rows(files)), tx.drag_operations());
        self.start_transfer(kind, files.to_vec(), into, tx);
    }
}

/// Lets `source` be dragged out as the files `paths` gives.
pub fn draggable(source: El, paths: impl Fn(&Scout) -> Vec<PathBuf> + 'static) -> El {
    source.drag_out(move |s: &Scout| s.drag_item(&paths(s))).drag_threshold(THRESHOLD)
}

/// A row, which takes the other marked files along if it is marked itself.
pub fn draggable_row(row: El, slot: Slot, path: &Path) -> El {
    let (path, started) = (path.to_owned(), path.to_owned());
    row.drag_out(move |s: &Scout| s.row_drag(slot, &path))
        .drag_threshold(THRESHOLD)
        .on_drag_start(move |s: &mut Scout, tx| {
            ROW_DRAG.set(Some(RowDrag { paths: s.row_paths(&started), ended: None }));
            let name = started.file_name().filter(|_| slot == Slot::Current);
            let row = name.and_then(|name| s.current.row_of(name));
            if let Some(row) = row {
                s.settle(tx);
                s.set_cursor(row as i64, tx);
            }
        })
        .on_drag_end(|s: &mut Scout, _, _| {
            ROW_DRAG.with_borrow_mut(|drag| {
                if let Some(drag) = drag {
                    drag.ended = Some(Instant::now());
                }
            });
            s.drag_is_over();
        })
}

/// Lets `target` take files into the folder `into`.
pub fn takes_drops(target: El, into: &Path) -> El {
    let (into, itself) = (into.to_owned(), into.to_owned());
    target
        .on_drop_files(move |s: &mut Scout, files, tx| s.dropped(files, &into, tx))
        .accepts_drag(move |_: &Scout, files| !files.contains(&itself))
        .drop_feedback(|_: &Scout, info| {
            let kind = allowed(wanted(info.mods(), from_rows(info.paths())), info.allowed());
            DropFeedback::from(announced(kind))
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
