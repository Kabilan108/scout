//! The right-click menu. Owner: U5. Qt source: showContextMenu to addOpenWithMenu in mainwindow.cpp.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use rune::{Key, KeyEvent, Pixels, Tx, WakeKey};
use scout_core::actions::{Clicked, MenuRow, menu_rows};
use scout_core::desktop::DesktopApps;
use scout_core::entry::FileEntry;
use scout_core::mime;

use crate::folder::Viewport;
use crate::input;
use crate::ui;
use crate::window::Scout;

/// How long the submenu stays while the pointer crosses other rows on its way there.
const PATIENCE: f64 = 0.25;
const LEAVING: WakeKey = WakeKey::new(50);
/// As many applications as Open With lists.
const APPS: usize = 12;

#[derive(Clone, Debug, PartialEq)]
pub enum Does {
    Command(&'static str),
    /// On the files the menu was opened for, though the row may hold another by now.
    Action(String, Vec<PathBuf>),
    App(String, Vec<PathBuf>),
    OpensSubmenu,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub label: String,
    /// The shortest key sequence that does the same.
    pub keys: String,
    pub icon: Option<PathBuf>,
    pub enabled: bool,
    /// `None` is a divider.
    pub does: Option<Does>,
}

impl Row {
    fn new(label: impl Into<String>, does: Does) -> Self {
        Self { label: label.into(), keys: String::new(), icon: None, enabled: true, does: Some(does) }
    }
    fn divider() -> Self {
        Self { label: String::new(), keys: String::new(), icon: None, enabled: false, does: None }
    }
}

#[derive(Default)]
pub struct List {
    pub rows: Vec<Row>,
    pub selected: Option<usize>,
    pub viewport: Rc<Viewport>,
}

impl List {
    /// The next row that can be chosen, going round at the ends.
    fn step(&mut self, down: bool) {
        let n = self.rows.len();
        let mut at = self.selected;
        for _ in 0..n {
            let next = match (at, down) {
                (None, true) => 0,
                (None, false) => n - 1,
                (Some(i), true) => (i + 1) % n,
                (Some(i), false) => (i + n - 1) % n,
            };
            at = Some(next);
            if self.rows[next].enabled {
                self.selected = at;
                return;
            }
        }
    }
}

/// What a menu was opened for. The rows under it can change while it is open.
#[derive(Clone, Debug, Default)]
pub struct Files {
    /// The marked files, or the one clicked.
    pub targets: Vec<PathBuf>,
    pub clicked: Option<FileEntry>,
}

pub struct Open {
    /// Tells this menu from a later one when an answer comes from another thread.
    id: u64,
    /// The corner next to the pointer.
    pub at: (f32, f32),
    files: Files,
    pub main: List,
    /// Open With's applications.
    pub apps: List,
    pub submenu: bool,
    /// The pointer went to this row, or out of the menu, while the submenu was open, and when that counts.
    leaving: Option<(Option<usize>, f64)>,
}

/// What an icon is drawn from: the file, its size in pixels and the color of single-tone ones.
pub type IconKey = (PathBuf, u32, [u8; 3]);

/// Written while drawing: where things are in the window.
#[derive(Clone, Copy, Debug, Default)]
pub struct Layout {
    pub window: (f32, f32),
    pub scale: f32,
    /// The middle column: left, top, width and height.
    pub current: [f32; 4],
}

#[derive(Default)]
pub struct Menu {
    pub open: Option<Open>,
    pub layout: Cell<Layout>,
    /// `None` for one that can't be read.
    pub icons: HashMap<IconKey, Option<Pixels>>,
    /// Set while a row's command runs.
    pub(crate) acting: Option<Files>,
    opened: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Main,
    Apps,
}

impl Open {
    pub fn list(&self, part: Part) -> &List {
        match part {
            Part::Main => &self.main,
            Part::Apps => &self.apps,
        }
    }
    fn list_mut(&mut self, part: Part) -> &mut List {
        match part {
            Part::Main => &mut self.main,
            Part::Apps => &mut self.apps,
        }
    }
    /// The part that hears the keys.
    fn active(&self) -> Part {
        if self.submenu { Part::Apps } else { Part::Main }
    }
    fn close_submenu(&mut self) {
        self.submenu = false;
        self.leaving = None;
        self.apps.selected = None;
    }
}

fn other_app() -> Row {
    Row::new("Other Application…", Does::Command("open-with"))
}

impl Scout {
    fn label_of(&self, item: &str) -> Option<(&'static str, &'static str)> {
        Some(match item {
            "open" => ("open", "Open"),
            "copy" => ("copy", "Copy"),
            "cut" => ("cut", "Cut"),
            "paste" => ("paste", "Paste"),
            "rename" => ("rename", "Rename…"),
            "trash" => ("trash", "Move to Trash"),
            "copy-path" => ("copy-path", "Copy Path"),
            "create-folder" => ("create-folder", "New Folder…"),
            "create" => ("create", "New File…"),
            "terminal" => ("terminal", "Open Terminal Here"),
            "toggle-hidden" if self.options.show_hidden => ("toggle-hidden", "Hide Hidden Files"),
            "toggle-hidden" => ("toggle-hidden", "Show Hidden Files"),
            "properties" if self.shelf.is_open() => ("properties", "Hide Properties"),
            "properties" => ("properties", "Properties"),
            _ => return None,
        })
    }

    fn menu_for(&self, entry: Option<&FileEntry>) -> Vec<Row> {
        // Fixed now, so a folder that changes under the open menu can't swap the file.
        let paths = self.targets();
        let picky = self.actions.iter().any(|a| a.files_only);
        let folder_selected = picky && paths.iter().any(|p| p.is_dir());
        let clicked = entry.map(|e| Clicked { is_folder: e.is_dir, folder_selected });
        let row = |row: MenuRow| match row {
            MenuRow::Divider => Some(Row::divider()),
            MenuRow::Builtin(name) if name == "open-with" => Some(Row::new("Open With", Does::OpensSubmenu)),
            MenuRow::Builtin(name) => {
                let (command, label) = self.label_of(&name)?;
                Some(Row { keys: self.keys.keys_for(command), ..Row::new(label, Does::Command(command)) })
            }
            MenuRow::Action { name, enabled } => {
                let action = self.action(&name)?;
                Some(Row {
                    keys: self.keys.keys_for(&format!("run-action {name}")),
                    icon: action.icon.clone(),
                    enabled,
                    ..Row::new(action.label.clone(), Does::Action(name, paths.clone()))
                })
            }
        };
        menu_rows(&self.programs.menu, &self.actions, clicked, self.in_chooser).into_iter().filter_map(row).collect()
    }

    /// On a row of the middle column, or below its last one.
    pub fn open_menu(&mut self, row: Option<usize>, at: (f32, f32), tx: &mut Tx) {
        // The menu acts on the range as it was, whichever row it opens on.
        self.end_visual(tx);
        // Half a key sequence, or keys that wait for a listing, would act behind the menu or after it.
        self.cancel_pending_keys(tx);
        self.typed_ahead.clear();
        tx.instant();
        if let Some(row) = row {
            self.set_cursor(row as i64, tx);
        }
        let entry = row.and_then(|row| self.current.entry(row)).cloned();
        let rows = self.menu_for(entry.as_ref());
        self.menu.open = None;
        if rows.is_empty() {
            return;
        }
        self.menu.opened += 1;
        let id = self.menu.opened;
        self.load_icons(&rows);
        if let Some(entry) = entry.clone().filter(|_| rows.iter().any(|r| r.does == Some(Does::OpensSubmenu))) {
            self.load_apps(id, entry);
        }
        let apps = List { rows: vec![other_app()], ..List::default() };
        let main = List { rows, ..List::default() };
        let files = Files { targets: self.targets(), clicked: entry };
        self.menu.open = Some(Open { id, at, files, main, apps, submenu: false, leaving: None });
    }

    /// Finding out a file's type may read it, and the applications are hundreds of files.
    fn load_apps(&self, menu: u64, entry: FileEntry) {
        let (apps, handle, targets) = (self.apps.clone(), self.handle.clone(), self.targets());
        self.on_thread("menu-apps", move || {
            let kind = mime::for_path(&entry.path).name;
            let found = apps.get_or_init(DesktopApps::load).apps_for(&[kind]).into_iter().take(APPS);
            let rows: Vec<Row> = found.map(|app| Row::new(&app.name, Does::App(app.id.clone(), targets.clone()))).collect();
            handle.update_if(move |s, tx| s.apps_loaded(menu, rows, tx));
        });
    }

    fn apps_loaded(&mut self, menu: u64, mut rows: Vec<Row>, tx: &mut Tx) -> bool {
        let Some(open) = self.menu.open.as_mut().filter(|open| open.id == menu) else { return false };
        if rows.is_empty() {
            return false;
        }
        tx.instant();
        rows.extend([Row::divider(), other_app()]);
        // The only row there was is the last one now.
        open.apps.selected = open.apps.selected.map(|_| rows.len() - 1);
        open.apps.rows = rows;
        true
    }

    pub fn icon_key(&self, icon: &std::path::Path) -> IconKey {
        let size = (ui::menu::ICON * self.menu.layout.get().scale.max(1.0)).round() as u32;
        (icon.to_owned(), size, self.look.palette().text.bytes())
    }

    fn load_icons(&self, rows: &[Row]) {
        for icon in rows.iter().filter_map(|r| r.icon.as_deref()) {
            let key = self.icon_key(icon);
            if self.menu.icons.contains_key(&key) {
                continue;
            }
            let handle = self.handle.clone();
            self.on_thread("menu-icon", move || {
                let frame = scout_preview::icon(&key.0, key.1, key.2);
                handle.update(move |s, tx| {
                    tx.instant();
                    s.menu.icons.insert(key, frame.map(|f| Pixels::from_rgba(f.width, f.height, f.rgba.to_vec())));
                });
            });
        }
    }

    /// The menu key and Shift-F10 open it under the cursor's row, unless scout.conf uses them.
    pub(crate) fn opens_menu(&self, event: &KeyEvent) -> bool {
        match event.key {
            Key::ContextMenu => true,
            Key::Function(10) if event.mods.shift => {
                !self.keys.is_pending() && input::token(event).is_some_and(|token| self.keys.binding(&token).is_none())
            }
            _ => false,
        }
    }

    pub(crate) fn open_menu_at_cursor(&mut self, tx: &mut Tx) {
        self.settle(tx);
        let row = (!self.current.is_empty()).then_some(self.current.cursor);
        if let Some(row) = row {
            // Scrolls it into view, if the wheel took it out.
            self.set_cursor(row as i64, tx);
        }
        let [left, top, _, height] = self.menu.layout.get().current;
        let below = match row {
            Some(row) => (row + 1) as f32 * self.look.row_height() - self.current.viewport.offset.get(),
            None => 0.0,
        };
        self.open_menu(row, (left + ui::menu::KEY_INDENT, top + below.clamp(0.0, height)), tx);
        if let Some(open) = &mut self.menu.open {
            open.main.step(true);
        }
    }

    /// A right click while the menu is open: over the middle column it opens there.
    pub(crate) fn menu_elsewhere(&mut self, at: (f32, f32), tx: &mut Tx) {
        self.close_menu(tx);
        let [left, top, width, height] = self.menu.layout.get().current;
        let (x, y) = (at.0 - left, at.1 - top);
        if x < 0.0 || y < 0.0 || x >= width || y >= height {
            return;
        }
        let row = ((y + self.current.viewport.offset.get()) / self.look.row_height()) as usize;
        self.open_menu((row < self.current.len()).then_some(row), at, tx);
    }

    pub(crate) fn close_menu(&mut self, tx: &mut Tx) {
        tx.instant();
        self.menu.open = None;
    }

    /// Every key while the menu is open.
    pub(crate) fn menu_key(&mut self, event: &KeyEvent, tx: &mut Tx) {
        tx.instant();
        let Some(open) = &mut self.menu.open else { return };
        open.leaving = None;
        let part = open.active();
        let token = input::token(event).unwrap_or_default();
        match token.as_str() {
            "j" | "<Down>" => open.list_mut(part).step(true),
            "k" | "<Up>" => open.list_mut(part).step(false),
            "l" | "<Right>" => self.open_submenu(true),
            "h" | "<Left>" | "<Esc>" if part == Part::Apps => open.close_submenu(),
            "<Esc>" => self.close_menu(tx),
            "<CR>" | "<Space>" => {
                if let Some(row) = open.list(part).selected {
                    self.choose_in_menu(part, row, tx);
                }
                return;
            }
            _ => {}
        }
        self.show_selected(tx);
    }

    /// Opens the selected row's submenu, if it has one.
    fn open_submenu(&mut self, select_first: bool) {
        let Some(open) = self.menu.open.as_mut().filter(|open| !open.submenu) else { return };
        let selected = open.main.selected.and_then(|i| open.main.rows.get(i));
        if selected.is_some_and(|row| row.does == Some(Does::OpensSubmenu)) {
            open.submenu = true;
            if select_first {
                open.apps.step(true);
            }
        }
    }

    /// Scrolls a menu that is taller than the window.
    fn show_selected(&self, tx: &mut Tx) {
        let Some(open) = &self.menu.open else { return };
        let part = open.active();
        let list = open.list(part);
        let Some(row) = list.selected else { return };
        let size = ui::menu::measure(self, list);
        let (top, bottom) = (size.tops[row], size.tops[row] + size.heights[row]);
        let (offset, height) = (list.viewport.offset.get(), list.viewport.height.get());
        let wanted = if top < offset {
            top
        } else if bottom > offset + height {
            bottom - height
        } else {
            return;
        };
        list.viewport.offset.set(wanted);
        tx.scroll_to_instant(ui::menu::key(part), 0.0, wanted);
    }

    pub(crate) fn choose_in_menu(&mut self, part: Part, row: usize, tx: &mut Tx) {
        let Some(open) = &mut self.menu.open else { return };
        let Some(chosen) = open.list(part).rows.get(row).filter(|r| r.enabled) else { return };
        let Some(does) = chosen.does.clone() else { return };
        open.list_mut(part).selected = Some(row);
        if does == Does::OpensSubmenu {
            self.open_submenu(false);
            return;
        }
        let files = std::mem::take(&mut open.files);
        self.close_menu(tx);
        match does {
            Does::Command(line) => {
                self.menu.acting = Some(files);
                self.run_line(line, None, tx);
                self.menu.acting = None;
            }
            Does::Action(name, paths) => self.run_action_on(&name, paths, tx),
            Does::App(id, paths) => {
                if let Some(app) = self.apps.get().and_then(|apps| apps.find(&id)).cloned() {
                    self.launch(app, paths);
                }
            }
            Does::OpensSubmenu => {}
        }
    }

    pub(crate) fn menu_pointed(&mut self, part: Part, row: usize, tx: &mut Tx) {
        let Some(open) = &mut self.menu.open else { return };
        let wanted = open.list(part).rows[row].enabled.then_some(row);
        if open.list(part).selected == wanted && open.leaving.is_none() {
            tx.live_only();
            return;
        }
        tx.instant();
        if part == Part::Main && open.submenu {
            if open.main.selected == Some(row) {
                open.leaving = None;
            } else if open.leaving.is_none_or(|(to, _)| to != Some(row)) {
                let since = open.leaving.map_or(tx.clock() + PATIENCE, |(_, due)| due);
                open.leaving = Some((Some(row), since));
                tx.wake_at_key(LEAVING, since);
            }
            return;
        }
        open.leaving = None;
        open.list_mut(part).selected = wanted;
        if part == Part::Main {
            self.open_submenu(false);
        }
    }

    /// The pointer left a row, for another or for good.
    pub(crate) fn menu_left(&mut self, part: Part, row: usize, tx: &mut Tx) {
        tx.instant();
        let Some(open) = &mut self.menu.open else { return };
        if part == Part::Main && open.submenu {
            // Entering another row, or the submenu, comes after this and says so.
            if let Some((to, _)) = open.leaving.as_mut().filter(|(to, _)| *to == Some(row)) {
                *to = None;
            }
        } else if open.list(part).selected == Some(row) {
            open.list_mut(part).selected = None;
        }
    }

    /// True when the submenu closed because the pointer stayed away.
    pub(crate) fn poll_menu(&mut self, now: f64, tx: &mut Tx) -> bool {
        let Some(open) = &mut self.menu.open else { return false };
        let Some((row, _)) = open.leaving.filter(|(_, due)| now >= *due) else { return false };
        tx.instant();
        open.close_submenu();
        open.main.selected = row.filter(|&row| open.main.rows[row].enabled);
        self.open_submenu(false);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stepping_skips_what_cannot_be_chosen_and_goes_round() {
        let off = Row { enabled: false, ..Row::new("b", Does::Command("cut")) };
        let rows = vec![Row::new("a", Does::Command("copy")), Row::divider(), off, Row::new("c", Does::Command("paste"))];
        let mut list = List { rows, ..List::default() };
        let mut seen = Vec::new();
        for down in [true, true, true, false, false] {
            list.step(down);
            seen.push(list.selected.unwrap());
        }
        assert_eq!(seen, [0, 3, 0, 3, 0]);
        list.selected = None;
        list.step(false);
        assert_eq!(list.selected, Some(3));
        let mut none = List { rows: vec![Row::divider()], ..List::default() };
        none.step(true);
        assert_eq!(none.selected, None);
    }
}
