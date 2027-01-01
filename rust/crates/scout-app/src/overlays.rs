//! Which-key, tasks, the key map sheet and the failure card. Qt source: showWhichKey, handleOverlayKey, showTasks and showKeyMap in mainwindow.cpp; the cards in overlays.cpp.

use std::cell::Cell;
use std::rc::Rc;

use rune::{ScrollPos, Tx, WakeKey};
use scout_core::fileops::{Task, TaskId, TaskState};
use scout_core::keymap::{self, SheetGroup};
use scout_core::launcher::{readable_start, readable_tail, readable_whole};

use crate::prompt::Act;
use crate::ui::{card, keysheet};
use crate::window::Scout;

/// How long a half-typed sequence waits before the which-key card shows.
const WHICH_KEY_DELAY: f64 = 0.35;
/// How long a binding that is also the start of longer ones waits for the next key.
const AMBIGUITY_DELAY: f64 = 0.6;
/// The shortest time between two drawings of the tasks.
const TASKS_INTERVAL: f64 = 0.1;
/// Rows a page scrolls before the sheet was drawn for the first time.
const UNSEEN_PAGE: f32 = 10.0;

/// A one-shot timer. Starting it again starts it over.
pub(crate) struct Timer {
    key: WakeKey,
    due: Option<f64>,
}

impl Timer {
    const fn new(key: u64) -> Self {
        Self { key: WakeKey::new(key), due: None }
    }
    pub(crate) fn start(&mut self, seconds: f64, tx: &mut Tx) {
        let due = tx.clock() + seconds;
        self.due = Some(due);
        tx.wake_at_key(self.key, due);
    }
    pub(crate) fn stop(&mut self, tx: &mut Tx) {
        if self.due.take().is_some() {
            tx.cancel_wake(self.key);
        }
    }
    pub(crate) fn is_running(&self) -> bool {
        self.due.is_some()
    }
    fn fired(&mut self, now: f64) -> bool {
        self.due.take_if(|due| now >= *due).is_some()
    }
}

/// The card that takes the keys and dims the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overlay {
    Tasks,
    KeyMap,
}

/// What the tasks card shows of one task.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskRow {
    pub id: TaskId,
    pub title: String,
    pub state: TaskState,
    /// 0 to 1.
    pub fraction: f64,
    pub done_bytes: u64,
    /// 0 when unknown.
    pub total_bytes: u64,
    /// The item being worked on.
    pub current: String,
    pub errors: Vec<String>,
}

impl TaskRow {
    pub fn of(task: &Task) -> Self {
        let progress = task.progress();
        Self {
            id: task.id(),
            title: task.title(),
            state: progress.state,
            fraction: task.fraction(),
            done_bytes: progress.done_bytes,
            total_bytes: progress.total_bytes,
            current: progress.current,
            errors: progress.errors,
        }
    }
}

pub type ListTasks = Rc<dyn Fn(&Scout) -> Vec<TaskRow>>;
pub type CancelTask = Rc<dyn Fn(&mut Scout, TaskId, &mut Tx)>;

/// Where the tasks card gets its rows, and what its keys do. After a change, call [`Scout::tasks_changed`].
#[derive(Clone)]
pub struct TaskHooks {
    pub list: ListTasks,
    pub cancel: CancelTask,
    pub clear_finished: Act,
}

impl Default for TaskHooks {
    fn default() -> Self {
        Self { list: Rc::new(|_| Vec::new()), cancel: Rc::new(|_, _, _| {}), clear_finished: Rc::new(|_, _| {}) }
    }
}

pub struct Failure {
    pub title: String,
    pub meta: String,
    pub lines: Vec<String>,
    /// For a list, which is read from its start. The end of a program's output says what went wrong.
    pub list: Option<List>,
}

pub struct List {
    /// Shown instead of the card's `meta` while some of the list doesn't show.
    pub meta_if_cut: String,
    pub scrolls: bool,
    /// Some of it is left out or shortened, however large the card is.
    pub cut: bool,
}

/// The key map sheet's contents, as the bindings were when it opened.
#[derive(Default)]
pub struct Sheet {
    pub families: Vec<(&'static str, &'static str)>,
    pub groups: Vec<SheetGroup>,
    /// Where it is scrolled to. Goes ahead of `seen` when several keys arrive in one frame.
    offset: Rc<Cell<f32>>,
    seen: Rc<Cell<Option<ScrollPos>>>,
}

impl Sheet {
    pub(crate) fn watch_scrolling(&self) -> impl Fn(ScrollPos) + 'static {
        let (offset, seen) = (self.offset.clone(), self.seen.clone());
        move |at| {
            offset.set(at.offset[1]);
            seen.set(Some(at));
        }
    }
}

pub struct Overlays {
    pub open: Option<Overlay>,
    /// The which-key card is on screen.
    pub which_key: bool,
    pub failure: Option<Failure>,
    pub sheet: Sheet,
    pub tasks: Vec<TaskRow>,
    pub task_hooks: TaskHooks,
    selected_task: usize,
    /// Keys that waited for a listing run together and share one redraw.
    pub(crate) running_together: bool,
    tasks_read: f64,
    which_key_timer: Timer,
    pub(crate) ambiguity_timer: Timer,
    tasks_timer: Timer,
}

impl Default for Overlays {
    fn default() -> Self {
        Self {
            open: None,
            which_key: false,
            failure: None,
            sheet: Sheet::default(),
            tasks: Vec::new(),
            task_hooks: TaskHooks::default(),
            selected_task: 0,
            running_together: false,
            tasks_read: 0.0,
            which_key_timer: Timer::new(20),
            ambiguity_timer: Timer::new(21),
            tasks_timer: Timer::new(22),
        }
    }
}

impl Overlays {
    pub fn with_tasks(task_hooks: TaskHooks) -> Self {
        Self { task_hooks, ..Self::default() }
    }
    pub fn selected_task(&self) -> usize {
        self.selected_task.min(self.tasks.len().saturating_sub(1))
    }
}

impl Scout {
    /// `w`
    pub(crate) fn show_tasks(&mut self, tx: &mut Tx) {
        self.open_overlay(Overlay::Tasks, tx);
        self.read_tasks(tx.clock());
    }

    /// The key map sheet.
    pub(crate) fn show_keymap(&mut self, tx: &mut Tx) {
        let starts = |first: &str| self.keys.bindings().any(|b| b.keys.len() > 1 && b.keys[0] == first);
        self.overlays.sheet = Sheet {
            families: keymap::FAMILIES.iter().copied().filter(|(key, _)| starts(key)).collect(),
            groups: keymap::sheet(&self.keys),
            ..Sheet::default()
        };
        self.open_overlay(Overlay::KeyMap, tx);
        tx.scroll_to_instant(keysheet::SCROLLER, 0.0, 0.0);
    }

    fn open_overlay(&mut self, overlay: Overlay, tx: &mut Tx) {
        // A binding that still waits must not run behind the card.
        self.cancel_pending_keys(tx);
        self.close_overlay(tx);
        self.overlays.open = Some(overlay);
    }

    /// A prompt that opens closes the tasks and the key map first.
    pub(crate) fn close_overlay(&mut self, tx: &mut Tx) {
        tx.instant();
        self.overlays.open = None;
        self.overlays.tasks_timer.stop(tx);
    }

    /// Why something failed, in the bottom right corner until dismissed. `output` is whatever the
    /// program printed; its last lines are shown.
    pub fn show_failure(&mut self, title: &str, meta: &str, output: &[u8], tx: &mut Tx) {
        tx.instant();
        self.overlays.failure =
            Some(Failure { title: title.into(), meta: meta.into(), lines: readable_tail(output), list: None });
    }

    /// The same for a list. If all of it is somewhere else too, `elsewhere` says so in place of `meta` while the card shows
    /// only its start. Otherwise the card has all of it, and scrolls.
    pub fn show_failed(&mut self, title: &str, meta: &str, elsewhere: Option<String>, list: &[&str], tx: &mut Tx) {
        tx.instant();
        let (lines, list) = match elsewhere {
            Some(meta_if_cut) => {
                let (lines, cut) = readable_start(list);
                (lines, List { meta_if_cut, scrolls: false, cut })
            }
            None => (readable_whole(list), List { meta_if_cut: format!("{meta}, scroll to see all"), scrolls: true, cut: false }),
        };
        let list = Some(list);
        self.overlays.failure = Some(Failure { title: title.into(), meta: meta.into(), lines, list });
    }

    /// Call when a task started, got further or ended, as often as you like. False: this redraws by itself.
    pub fn tasks_changed(&mut self, tx: &mut Tx) -> bool {
        let overlays = &mut self.overlays;
        if overlays.open == Some(Overlay::Tasks) && overlays.tasks_timer.due.is_none() {
            let wait = overlays.tasks_read + TASKS_INTERVAL - tx.clock();
            overlays.tasks_timer.start(wait.max(0.0), tx);
        }
        false
    }

    /// True when they look different now.
    fn read_tasks(&mut self, now: f64) -> bool {
        let tasks = (self.overlays.task_hooks.list.clone())(self);
        self.overlays.tasks_read = now;
        let changed = tasks != self.overlays.tasks;
        self.overlays.tasks = tasks;
        changed
    }

    pub(crate) fn poll_overlays(&mut self, now: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        if self.overlays.which_key_timer.fired(now) {
            changed |= self.show_which_key(tx);
        }
        if self.overlays.ambiguity_timer.fired(now) {
            self.flush_keys(tx);
            changed = true;
        }
        if self.overlays.tasks_timer.fired(now) {
            changed |= self.read_tasks(now);
        }
        if changed {
            tx.instant();
        }
        changed
    }

    /// After a key that waits for more keys.
    pub(crate) fn await_more_keys(&mut self, tx: &mut Tx) {
        tx.instant();
        if self.keys.has_ambiguous_exact() {
            self.overlays.ambiguity_timer.start(AMBIGUITY_DELAY, tx);
        }
        // A bare count ("12") would list every binding; the status bar shows it instead.
        if self.overlays.which_key {
            self.show_which_key(tx);
        } else if self.has_continuations() {
            self.overlays.which_key_timer.start(WHICH_KEY_DELAY, tx);
        }
    }

    fn has_continuations(&self) -> bool {
        !self.keys.pending_keys().is_empty() && !self.keys.continuations().is_empty()
    }

    /// Hides it when nothing can follow. True when it came or went.
    fn show_which_key(&mut self, tx: &mut Tx) -> bool {
        tx.instant();
        let show = self.has_continuations();
        std::mem::replace(&mut self.overlays.which_key, show) != show
    }

    pub(crate) fn hide_which_key(&mut self, tx: &mut Tx) {
        self.overlays.which_key_timer.stop(tx);
        self.overlays.which_key = false;
    }

    /// Drops a half-typed sequence.
    pub(crate) fn cancel_pending_keys(&mut self, tx: &mut Tx) {
        tx.instant();
        self.keys.reset();
        self.overlays.ambiguity_timer.stop(tx);
        self.hide_which_key(tx);
    }

    pub(crate) fn on_focus(&mut self, focused: bool, tx: &mut Tx) {
        let mut changed = self.window_activated(focused, tx);
        if !focused && self.keys.is_pending() {
            self.cancel_pending_keys(tx);
            changed = true;
        }
        if !changed {
            tx.live_only();
        }
    }

    /// False when the view stays as it is.
    pub(crate) fn handle_overlay_key(&mut self, overlay: Overlay, token: &str, tx: &mut Tx) -> bool {
        tx.instant();
        match (overlay, token) {
            (_, "<Esc>" | "q") | (Overlay::Tasks, "w") => self.close_overlay(tx),
            (Overlay::Tasks, "j" | "<Down>") => return self.select_task(self.overlays.selected_task() + 1),
            (Overlay::Tasks, "k" | "<Up>") => return self.select_task(self.overlays.selected_task().saturating_sub(1)),
            (Overlay::Tasks, "x") => {
                if let Some(id) = self.overlays.tasks.get(self.overlays.selected_task()).map(|t| t.id) {
                    (self.overlays.task_hooks.cancel.clone())(self, id, tx);
                    self.read_tasks(tx.clock());
                }
            }
            (Overlay::Tasks, "c") => {
                (self.overlays.task_hooks.clear_finished.clone())(self, tx);
                self.read_tasks(tx.clock());
            }
            (Overlay::KeyMap, "j" | "<Down>") => return self.scroll_sheet(1.0, tx),
            (Overlay::KeyMap, "k" | "<Up>") => return self.scroll_sheet(-1.0, tx),
            (Overlay::KeyMap, "<C-d>" | "<PageDown>" | "<Space>") => return self.scroll_sheet(self.sheet_page(), tx),
            (Overlay::KeyMap, "<C-u>" | "<PageUp>") => return self.scroll_sheet(-self.sheet_page(), tx),
            _ => return false,
        }
        true
    }

    fn select_task(&mut self, row: usize) -> bool {
        let before = self.overlays.selected_task();
        self.overlays.selected_task = row;
        self.overlays.selected_task = self.overlays.selected_task();
        self.overlays.selected_task != before
    }

    /// A little less than the sheet's height, in rows.
    fn sheet_page(&self) -> f32 {
        self.overlays.sheet.seen.get().map_or(UNSEEN_PAGE, |at| {
            let sheet = at.viewport[1] + keysheet::around_content(&self.look) + card::SHADOW_TOP + card::SHADOW_BOTTOM;
            ((sheet / self.look.row_height()).floor() - 4.0).max(1.0)
        })
    }

    /// True until the sheet was drawn: only then can it scroll without a new view.
    fn scroll_sheet(&mut self, rows: f32, tx: &mut Tx) -> bool {
        let sheet = &self.overlays.sheet;
        let end = sheet.seen.get().map_or(f32::INFINITY, |at| at.max[1]);
        let to = (sheet.offset.get() + rows * card::row_height(&self.look)).clamp(0.0, end.max(0.0));
        sheet.offset.set(to);
        tx.scroll_to_y(keysheet::SCROLLER, to);
        sheet.seen.get().is_none()
    }
}
