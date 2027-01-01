//! A window's state, and its place in Rune: starting, polling and closing.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use rune::{App, AppHandle, AppSpec, KeyEvent, Tx};
use scout_core::actions::Action;
use scout_core::commands::default_bindings;
use scout_core::desktop::DesktopApps;
use scout_core::diagnostics::{Renderer, Timer, WindowKind};
use scout_core::keymap::KeyMap;
use scout_core::listing::{FolderWatcher, ViewOptions};
use scout_core::marks::Marks;
use scout_core::state::StateFile;
use scout_core::undo::UndoStack;

use crate::diagnostics;
use crate::dialog::Dialog;
use crate::drag::Drag;
use crate::files::{Files, task_hooks};
use crate::folder::Folder;
use crate::look::Look;
use crate::menu::Menu;
use crate::overlays::Overlays;
use crate::palette::Work;
use crate::preview::Pane;
use crate::programs::Programs;
use crate::prompt::Prompt;
use crate::properties::Shelf;
use crate::rename::OpenEditor;
use crate::search::Search;
use crate::service::Ticket;
use crate::status::{Message, count};
use crate::tabs::Tabs;
use crate::ui::{self, splits::Splits};
use crate::visual::Visual;

/// Where the user's things are. Tests point every one at a temporary folder.
#[derive(Clone, Debug)]
pub struct Places {
    pub home: PathBuf,
    /// The folder a relative start path counts from.
    pub here: PathBuf,
    pub downloads: PathBuf,
    /// `None` starts with the defaults.
    pub config: Option<PathBuf>,
    pub state: PathBuf,
    pub trash: PathBuf,
    pub stylix: PathBuf,
    /// For the file that bulk rename edits.
    pub temp: PathBuf,
    /// $TERMINAL. Without it, or if it isn't there, the first known one is taken.
    pub terminal: Option<String>,
}

impl Places {
    pub fn of_user() -> Self {
        Self {
            home: scout_core::commands::home_dir(),
            here: std::env::current_dir().unwrap_or_else(|_| "/".into()),
            downloads: scout_core::desktop::downloads_folder(),
            config: Some(scout_core::config::default_path()),
            state: scout_core::state::default_path(),
            trash: scout_core::fileops::home_trash(),
            stylix: scout_core::theme::stylix_path(),
            temp: std::env::temp_dir(),
            terminal: std::env::var("TERMINAL").ok(),
        }
    }
}

pub struct Scout {
    pub places: Places,
    pub look: Look,
    pub options: ViewOptions,
    pub show_preview: bool,
    pub splits: Splits,
    pub line_numbers: bool,
    pub editor: String,

    pub parent: Folder,
    pub current: Folder,
    /// The folder under the cursor, listed in the preview pane.
    pub inside: Folder,
    pub back: Vec<PathBuf>,
    pub forward: Vec<PathBuf>,
    /// The name the cursor was last on, per folder.
    pub last_selected: HashMap<PathBuf, OsString>,
    /// Where the cursor goes once the current folder is listed.
    pub(crate) wanted: Option<OsString>,
    /// The listing that has to know it. Earlier ones may have started before the file was there.
    pub(crate) wanted_from: u64,
    /// The number of the last listing started.
    pub(crate) listings: u64,
    pub(crate) last_row: usize,
    /// Cursor moves not applied yet, so that a burst of held keys redraws once.
    pub(crate) pending_moves: Option<i64>,

    /// Keys typed before the current folder was listed, and when that began.
    pub(crate) typed_ahead: Vec<KeyEvent>,
    pub(crate) listing_since: f64,
    /// Since the user went to the current folder, until it is listed.
    pub(crate) arriving: Option<Timer>,

    pub marks: Marks,
    pub keys: KeyMap,
    pub default_keys: KeyMap,
    /// Bindings made while it is read count as the user's own in the key map.
    pub(crate) loading_config: bool,
    /// The keys that ran the current command, for the log.
    pub(crate) trigger: String,
    pub message: Option<Message>,

    // Tabs and the session.
    pub tabs: Tabs,
    /// No window ever showed, so there is no session to save.
    never_opened: bool,

    // Visual mode.
    pub(crate) visual: Option<Visual>,

    // Bulk rename.
    pub(crate) editor_open: Option<OpenEditor>,

    // The preview pane and the properties shelf.
    pub preview: Pane,
    pub shelf: Shelf,

    // Which-key, tasks, the key map and the failure card.
    pub overlays: Overlays,

    // Copying, moving, trashing and undoing.
    pub files: Files,
    pub undo_stack: UndoStack,

    // Prompts
    pub prompt: Option<Prompt>,
    /// Goes up with every prompt opened, so that late answers can tell theirs is gone.
    pub(crate) prompt_id: u64,
    pub(crate) work: Work,
    pub search: Search,
    /// Read when first needed, on another thread.
    pub apps: Arc<OnceLock<DesktopApps>>,
    /// From scout.conf's `action` lines.
    pub actions: Vec<Action>,
    /// This window is a file dialog.
    pub in_chooser: bool,

    // File dialogs and the service
    pub dialog: Option<Dialog>,
    /// A command to run once the current folder is listed.
    pub(crate) when_listed: Option<&'static str>,
    /// Tells the service that this window is still there. Other windows have none.
    ticket: Option<Ticket>,

    // The right-click menu, actions and dragging
    pub menu: Menu,
    pub programs: Programs,
    pub drag: Drag,

    /// Written while drawing, for the diagnostics.
    pub(crate) drawn_by: Cell<Renderer>,
    pub(crate) handle: AppHandle<Self>,
    watcher: Option<FolderWatcher>,
    _stylix_watcher: Option<FolderWatcher>,
    /// Why the window is about to close.
    pub closing: Option<String>,
}

pub const SIZE: (f32, f32) = (1200.0, 720.0);

/// The app for one window, ready to run or to test headless. Without a path to start at, it opens the tabs of the
/// window closed last.
pub fn app(places: Places, start: Option<&Path>) -> App<Scout> {
    let start = start.map(Path::to_owned);
    app_with(places, None, None, move |s, tx| s.start(start.as_deref(), tx))
}

/// `begin` runs before the first frame. A window that never opens may keep it waiting for good, so what
/// has to be let go of then belongs into the state: the dialog's reply and the ticket.
pub(crate) fn app_with(
    places: Places,
    dialog: Option<Dialog>,
    ticket: Option<Ticket>,
    begin: impl FnOnce(&mut Scout, &mut Tx) + Send + 'static,
) -> App<Scout> {
    let spec = AppSpec {
        on_key: Some(Scout::on_key),
        poll: Some(Scout::poll),
        min_size: Some((480.0, 300.0)),
        ..AppSpec::without_init("scout", SIZE, ui::view)
    };
    let app = App::new(spec).app_id("scout");
    let handle = app.handle();
    handle.update(begin);
    let kind = if dialog.is_some() { WindowKind::Dialog } else { WindowKind::Files };
    let state = Scout { in_chooser: dialog.is_some(), dialog, ticket, ..Scout::new(places, handle) };
    diagnostics::observe(app.with_state(state), kind)
        .on_open_failed(Scout::open_failed)
        .on_close(Scout::on_close)
        .on_focus(Scout::on_focus)
        .on_modifiers(|s, mods, tx| {
            s.drag.mods = mods;
            tx.live_only();
        })
        .on_file_drag(Scout::file_drag)
}

pub fn default_keymap(downloads: &Path) -> KeyMap {
    let mut keys = KeyMap::default();
    for (sequence, command, description) in default_bindings(downloads) {
        keys.bind(&sequence, &command, &description, false);
    }
    keys
}

impl Scout {
    fn new(places: Places, handle: AppHandle<Self>) -> Self {
        let keys = default_keymap(&places.downloads);
        let mut look = Look::new(StateFile { path: places.state.clone() }.font_size());
        look.stylix = std::fs::read_to_string(&places.stylix).ok();
        look.refresh();
        let undo_stack = UndoStack::with_trash(places.trash.clone());
        let changed = handle.clone();
        let watcher = FolderWatcher::new(move |folders| changed.update_if(move |s, _| s.folders_changed(&folders)));
        let recolored = handle.clone();
        let stylix_watcher = FolderWatcher::new(move |_| recolored.update_if(Self::stylix_changed)).ok();
        if let (Some(watcher), Some(folder)) = (&stylix_watcher, places.stylix.parent()) {
            watcher.watch(&[folder.to_owned()]);
        }
        Self {
            places,
            look,
            options: ViewOptions::default(),
            show_preview: true,
            splits: Splits::default(),
            line_numbers: true,
            editor: String::new(),
            parent: Folder::default(),
            current: Folder::default(),
            inside: Folder::default(),
            back: Vec::new(),
            forward: Vec::new(),
            last_selected: HashMap::new(),
            wanted: None,
            wanted_from: 0,
            listings: 0,
            last_row: 0,
            pending_moves: None,
            typed_ahead: Vec::new(),
            listing_since: 0.0,
            arriving: None,
            marks: Marks::default(),
            default_keys: keys.clone(),
            keys,
            loading_config: false,
            trigger: String::new(),
            message: None,
            tabs: Tabs::default(),
            never_opened: false,
            visual: None,
            editor_open: None,
            preview: Pane::new(handle.clone()),
            shelf: Shelf::new(handle.clone()),
            overlays: Overlays::with_tasks(task_hooks()),
            files: Files::default(),
            undo_stack,
            prompt: None,
            menu: Menu::default(),
            programs: Programs::default(),
            drag: Drag::default(),
            prompt_id: 0,
            work: Work::default(),
            search: Search::default(),
            apps: Arc::default(),
            actions: Vec::new(),
            in_chooser: false,
            dialog: None,
            when_listed: None,
            ticket: None,
            drawn_by: Cell::new(Renderer::Unknown),
            handle,
            watcher: watcher.inspect_err(|e| scout_core::logging::warning(&format!("can't watch folders: {e}"))).ok(),
            _stylix_watcher: stylix_watcher,
            closing: None,
        }
    }

    pub(crate) fn start(&mut self, path: Option<&Path>, tx: &mut Tx) {
        self.load_config(tx);
        if path.is_none() && self.restore_session(tx) {
            return;
        }
        let here = self.places.here.clone();
        let path = path.unwrap_or(&here);
        let typed = path.to_str().map(|typed| self.typed_path(typed));
        if !self.cd(typed.as_deref().unwrap_or(path), None, false, tx) {
            let home = self.places.home.clone();
            self.cd(&home, None, false, tx);
            self.error(format!("could not open {}", path.display()), tx);
        }
    }

    fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let overlays = self.poll_overlays(now, tx);
        let moved = self.settle(tx);
        let released = self.release_held_keys(now, tx) | self.poll_keys(now, tx);
        let previewed = self.poll_preview(now, tx) | self.poll_properties(now, tx);
        self.expire_message(now) | self.poll_menu(now, tx) | self.poll_drag(now) | moved | released | overlays | previewed
    }

    pub(crate) fn watch(&mut self) {
        self.preview.inside_is_watched(&self.inside.path);
        if let Some(watcher) = &self.watcher {
            let shown = [&self.parent, &self.current, &self.inside];
            watcher.watch(&shown.iter().filter(|f| !f.path.as_os_str().is_empty()).map(|f| f.path.clone()).collect::<Vec<_>>());
        }
    }

    pub(crate) fn close(&mut self, reason: String, tx: &mut Tx) {
        self.closing = Some(reason);
        tx.close_window();
    }

    /// There is no window, and won't be.
    fn open_failed(&mut self, why: &str, _: &mut Tx) {
        scout_core::logging::error(&format!("no window for {}: {why}", self.current.path.display()));
        self.never_opened = true;
        self.dialog_failed();
    }

    /// The window is gone from the screen.
    pub fn on_close(&mut self, tx: &mut Tx) {
        self.dialog_closed();
        self.gave_up_waiting();
        let reason = self.closing.take().unwrap_or_else(|| "the window manager".into());
        let tabs = count(self.tabs.count(), "tab");
        scout_core::logging::info(&format!("window closed by {reason}: {} ({tabs})", self.current.path.display()));
        self.editor_open = None;
        if !self.never_opened && !self.in_chooser {
            self.save_session(tx);
        }
        self.preview.stop();
        self.shelf.stop();
        self.files.cancel();
        // Windows of the service share this thread, and the service itself waits before it ends.
        if self.ticket.is_none() {
            self.files.wait();
        }
    }

    /// What will still change the window without another key. The which-key card isn't counted.
    pub fn busy_with(&self) -> Option<&'static str> {
        match () {
            () if !self.is_idle() => Some("a listing, a preview, a file task or the finder"),
            () if self.overlays.ambiguity_timer.is_running() => Some("keys that could go on"),
            () if !self.typed_ahead.is_empty() => Some("keys that wait"),
            () if self.programs.opening > 0 => Some("opening files"),
            () if !self.programs.running.is_empty() || scout_core::launcher::running_count() > 0 => Some("an action"),
            () => None,
        }
    }

    /// Every folder on screen is listed, the preview is of the file under the cursor, and nothing waits to be applied.
    pub fn is_idle(&self) -> bool {
        let ready = |f: &Folder| f.path.as_os_str().is_empty() || f.loaded && f.listed >= f.asked;
        ready(&self.parent)
            && ready(&self.current)
            && ready(&self.inside)
            && self.pending_moves.is_none()
            && self.preview.is_idle()
            && self.work.is_done()
            && self.files.is_idle()
    }
}
