//! Going places: folders, the cursor and history. Qt source: cd to openTargets in mainwindow.cpp.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use rune::Tx;
use scout_core::chooser::clean_path;
use scout_core::commands::expand_home;
use scout_core::entry::FileEntry;
use scout_core::listing::list_directory;
use scout_core::os_message;

use crate::folder::Folder;
use crate::window::Scout;

/// Which of the window's folders a listing is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Parent,
    Current,
    Inside,
}

impl Scout {
    /// Goes to a folder, or to a file's folder with the file selected. False, with a message, if it isn't there.
    pub fn cd(&mut self, path: &Path, select: Option<&OsStr>, record: bool, tx: &mut Tx) -> bool {
        let base = if self.current.path.as_os_str().is_empty() { &self.places.here } else { &self.current.path };
        let target = clean_path(&base.join(path));
        let Ok(meta) = target.metadata() else {
            self.error(format!("no such directory: {}", self.tilde(&target)), tx);
            return false;
        };
        if !meta.is_dir() {
            let (Some(folder), Some(name)) = (target.parent(), target.file_name()) else { return false };
            return self.cd(folder, Some(name), record, tx);
        }
        self.settle(tx);
        if target == self.current.path {
            if let Some(name) = select {
                match self.current.row_of(name) {
                    Some(row) if self.current.loaded => {
                        self.wanted = None;
                        self.set_cursor(row as i64, tx);
                    }
                    _ => {
                        self.wanted = Some(name.into());
                        self.wanted_from = self.listings + 1;
                        self.list(Slot::Current);
                    }
                }
            }
            return true;
        }
        self.end_visual(tx);
        if record && !self.current.path.as_os_str().is_empty() {
            self.back.push(self.current.path.clone());
            self.forward.clear();
        }
        if !self.in_chooser {
            tx.set_title(format!("scout — {}", self.tilde(&target)));
        }
        tx.instant();
        self.wanted = select.map(OsStr::to_owned);
        self.wanted_from = self.listings + 1;
        self.last_row = 0;
        self.open_at_top(Slot::Current, &target, tx);
        self.listing_since = tx.clock();
        match target.parent() {
            Some(parent) => self.open_at_top(Slot::Parent, parent, tx),
            None => self.parent.close(),
        }
        // What was previewed and described stays until this folder is listed.
        self.preview.stop();
        if self.shelf.follows_cursor() {
            self.shelf.stop();
        }
        self.list(Slot::Current);
        if !self.parent.path.as_os_str().is_empty() {
            self.list(Slot::Parent);
        }
        self.watch();
        true
    }

    /// Another folder doesn't start where the last one was scrolled to.
    fn open_at_top(&mut self, slot: Slot, path: &Path, tx: &mut Tx) {
        let folder = self.folder(slot);
        if folder.path != path {
            folder.open(path);
            folder.viewport.offset.set(0.0);
            tx.scroll_to_instant(crate::ui::columns::key(slot), 0.0, 0.0);
        }
    }

    /// The path a user typed: `~`, `file://` and relative ones work.
    pub fn cd_typed(&mut self, typed: &str, tx: &mut Tx) -> bool {
        let path = self.typed_path(typed.trim());
        self.cd(&path, None, true, tx)
    }

    /// What "~/a" and "file:///a" stand for.
    pub(crate) fn typed_path(&self, typed: &str) -> PathBuf {
        scout_core::clipboard::path_from_url(typed).unwrap_or_else(|| expand_home(typed, &self.places.home))
    }

    pub(crate) fn folder(&mut self, slot: Slot) -> &mut Folder {
        match slot {
            Slot::Parent => &mut self.parent,
            Slot::Current => &mut self.current,
            Slot::Inside => &mut self.inside,
        }
    }

    /// Lists a folder off the UI thread. The answer counts only while the slot still shows that folder.
    pub(crate) fn list(&mut self, slot: Slot) {
        let path = self.folder(slot).path.clone();
        self.listings += 1;
        let (number, handle) = (self.listings, self.handle.clone());
        self.folder(slot).asked = number;
        let spawned = rune::task::spawn("list-folder", move || {
            let listed = list_directory(&path).map_err(|e| os_message(&e));
            handle.update_if(move |s, tx| s.take_listing(number, slot, &path, listed, tx));
        });
        if let Err(e) = spawned {
            scout_core::logging::error(&format!("can't start listing: {e}"));
        }
    }

    /// Lists the current folder again and puts the cursor on `path` there.
    pub(crate) fn select_when_listed(&mut self, path: &Path) {
        self.wanted = path.file_name().map(OsStr::to_owned);
        self.wanted_from = self.listings + 1;
        self.list(Slot::Current);
    }

    fn take_listing(
        &mut self,
        number: u64,
        slot: Slot,
        path: &Path,
        listed: Result<Vec<FileEntry>, String>,
        tx: &mut Tx,
    ) -> bool {
        if self.folder(slot).path != path || number < self.folder(slot).listed {
            return false;
        }
        let moved = self.settle(tx);
        self.folder(slot).listed = number;
        if self.folder(slot).loaded && self.waits_for_drag(path) {
            return moved;
        }
        let options = self.options;
        let changed = self.folder(slot).fill(listed, options);
        // A name may be waiting to be selected even in a folder that stayed the same.
        let selects = matches!(slot, Slot::Current) && self.wanted.is_some();
        if !changed && !selects {
            return moved;
        }
        self.place_cursor(slot, tx);
        if matches!(slot, Slot::Current) {
            self.preview_refreshed(tx);
            if let Some(line) = self.when_listed.take() {
                self.run_line(line, None, tx);
            }
            self.replay_keys(tx);
        }
        true
    }

    /// Puts the cursor back after the rows changed.
    pub(crate) fn place_cursor(&mut self, slot: Slot, tx: &mut Tx) {
        tx.instant();
        match slot {
            Slot::Current => {
                let expected = self.wanted.as_deref().and_then(|name| self.current.row_of(name));
                let wanted =
                    if expected.is_some() || self.current.listed >= self.wanted_from { self.wanted.take() } else { None };
                let want = wanted.or_else(|| self.last_selected.get(&self.current.path).cloned());
                let row = want.as_deref().and_then(|name| self.current.row_of(name));
                let last = self.current.len().saturating_sub(1);
                self.current.cursor = row.unwrap_or(self.last_row).min(last);
                self.cursor_moved(tx);
                // A filter that hides the remembered entry shouldn't make us forget it.
                if let (Some(want), None, false) = (want, row, self.current.filter().is_empty()) {
                    self.last_selected.insert(self.current.path.clone(), want);
                }
            }
            Slot::Parent => {
                let row = self.current.path.file_name().and_then(|name| self.parent.row_of(name));
                self.parent.cursor = row.unwrap_or(usize::MAX);
                self.scroll_to_cursor(slot, tx);
            }
            Slot::Inside => {
                let row = self.last_selected.get(&self.inside.path).and_then(|name| self.inside.row_of(name));
                self.inside.cursor = row.unwrap_or(usize::MAX);
                self.scroll_to_cursor(slot, tx);
            }
        }
    }

    pub(crate) fn scroll_to_cursor(&mut self, slot: Slot, tx: &mut Tx) {
        let row_height = self.look.row_height();
        let folder = self.folder(slot);
        folder.scroll_waits = folder.viewport.height.get() <= 0.0;
        if folder.cursor >= folder.len() {
            return;
        }
        if let Some(y) = folder.scroll_for_cursor(row_height) {
            folder.viewport.offset.set(y);
            tx.scroll_to_instant(crate::ui::columns::key(slot), 0.0, y);
        }
    }

    pub fn set_cursor(&mut self, row: i64, tx: &mut Tx) {
        let last = self.current.len().saturating_sub(1);
        let row = usize::try_from(row).unwrap_or(0).min(last);
        if row == self.current.cursor {
            // A file that waits to be selected, but is filtered out, is still the one to come back to.
            tx.instant();
            self.scroll_to_cursor(Slot::Current, tx);
            self.count_matches();
            return;
        }
        self.current.cursor = row;
        self.cursor_moved(tx);
    }

    /// Recorded now, applied by [`Scout::settle`]. Every move stops at the edges by itself, or one back from there would
    /// be lost when both come in one frame.
    pub(crate) fn move_cursor(&mut self, rows: i64, tx: &mut Tx) {
        let here = self.current.cursor as i64;
        let last = self.current.len().saturating_sub(1) as i64;
        let to = (here + self.pending_moves.unwrap_or(0) + rows).clamp(0, last);
        self.pending_moves = Some(to - here);
        tx.request_poll();
    }

    /// Applies recorded moves. Every handler that reads or changes the cursor calls this first. True if that changed
    /// the window: a move that stays on its row does so only when it scrolls back to it.
    pub fn settle(&mut self, tx: &mut Tx) -> bool {
        let Some(rows) = self.pending_moves.take() else { return false };
        let before = self.place();
        self.set_cursor(self.current.cursor as i64 + rows, tx);
        self.place() != before
    }

    /// Everything that [`Scout::set_cursor`] can change on screen.
    pub(crate) fn place(&self) -> impl PartialEq + use<> {
        let matches = self.prompt.as_ref().and_then(|prompt| prompt.info.clone());
        (self.current.cursor, self.current.viewport.offset.get(), matches)
    }

    fn cursor_moved(&mut self, tx: &mut Tx) {
        tx.instant();
        self.scroll_to_cursor(Slot::Current, tx);
        if let Some(name) = self.current.name_at_cursor() {
            self.last_selected.insert(self.current.path.clone(), name);
            self.last_row = self.current.cursor;
        }
        self.update_visual();
        self.preview_follows(tx);
        self.count_matches();
    }

    /// From the watcher: some folders on screen changed.
    pub(crate) fn folders_changed(&mut self, folders: &[PathBuf], tx: &mut Tx) -> bool {
        for slot in [Slot::Parent, Slot::Current, Slot::Inside] {
            if folders.contains(&self.folder(slot).path) && !(slot == Slot::Inside && self.watch_of_inside_began(tx)) {
                self.list(slot);
            }
        }
        false
    }

    /// Sorts and filters every column again after an option changed.
    pub fn rearrange(&mut self, tx: &mut Tx) {
        self.settle(tx);
        let options = self.options;
        for slot in [Slot::Parent, Slot::Current, Slot::Inside] {
            if self.folder(slot).loaded {
                self.folder(slot).arrange(options);
                self.place_cursor(slot, tx);
            }
        }
    }

    pub(crate) fn enter(&mut self, tx: &mut Tx) {
        match self.current.at_cursor() {
            Some(e) if e.is_dir => {
                let path = e.path.clone();
                self.cd(&path, None, true, tx);
            }
            Some(_) => self.open_targets(tx),
            None => {}
        }
    }

    pub(crate) fn leave(&mut self, tx: &mut Tx) {
        let here = self.current.path.clone();
        if let Some(parent) = here.parent() {
            self.cd(parent, here.file_name(), true, tx);
        }
    }

    pub(crate) fn go_back(&mut self, tx: &mut Tx) {
        if let Some(path) = self.back.pop() {
            let here = self.current.path.clone();
            if self.cd(&path, None, false, tx) {
                self.forward.push(here);
            }
        }
    }

    pub(crate) fn go_forward(&mut self, tx: &mut Tx) {
        if let Some(path) = self.forward.pop() {
            let here = self.current.path.clone();
            if self.cd(&path, None, false, tx) {
                self.back.push(here);
            }
        }
    }

    /// The marked items, or the one under the cursor.
    pub fn targets(&self) -> Vec<PathBuf> {
        if let Some(files) = &self.menu.acting {
            files.targets.clone()
        } else if self.marks.is_empty() {
            self.current.at_cursor().map(|e| e.path.clone()).into_iter().collect()
        } else {
            self.marks.paths()
        }
    }

    /// The entry a command for a single one is about: the one the menu was opened on, or the one under the cursor.
    pub(crate) fn target_entry(&self) -> Option<&FileEntry> {
        let clicked = self.menu.acting.as_ref().and_then(|files| files.clicked.as_ref());
        clicked.or_else(|| self.current.at_cursor())
    }

    /// Opens the targets with their default apps, or goes into a single folder.
    pub(crate) fn open_targets(&mut self, tx: &mut Tx) {
        let paths = self.targets();
        if let [only] = paths.as_slice()
            && only.is_dir()
            && !self.chooses_marks()
        {
            let only = only.clone();
            self.cd(&only, None, true, tx);
            return;
        }
        if self.in_chooser {
            return self.accept(true, tx);
        }
        self.open_with_defaults(paths);
    }

    /// `~/...` for paths below home.
    pub fn tilde(&self, path: &Path) -> String {
        match path.strip_prefix(&self.places.home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime};
    use scout_core::entry::FileEntry;

    use super::*;
    use crate::window::{Places, SIZE, app};

    fn window(root: &Path) -> Runtime<Scout> {
        let places = Places {
            home: root.into(),
            here: root.into(),
            downloads: root.into(),
            config: None,
            state: root.join("state/state.json"),
            trash: root.join("trash"),
            stylix: root.join("stylix/palette.json"),
            temp: root.into(),
            terminal: None,
        };
        let mut window = app(places, Some(root)).headless_runtime(SIZE, Env { system_dark: true, scale: 1.0 });
        window.frame(0.016);
        window
    }

    #[test]
    fn a_listing_started_earlier_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        std::fs::write(at("old"), "").unwrap();
        let old = FileEntry::stat(&at("old")).unwrap();
        std::fs::rename(at("old"), at("new")).unwrap();
        let new = FileEntry::stat(&at("new")).unwrap();
        let mut window = window(root.path());
        window.update(|s, tx| {
            let folder = s.current.path.clone();
            let late = s.listings + 1;
            s.listings += 2;
            assert!(s.take_listing(late + 1, Slot::Current, &folder, Ok(vec![new]), tx));
            assert!(!s.take_listing(late, Slot::Current, &folder, Ok(vec![old]), tx));
            assert_eq!(s.current.name_at_cursor().unwrap(), "new");
        });
    }

    /// The cursor on the first of three files, in a window with nothing on its way.
    fn three_files(root: &Path) -> (Runtime<Scout>, Vec<FileEntry>) {
        let names = ["a", "b", "c"].map(|name| root.join(name));
        names.iter().for_each(|path| std::fs::write(path, "").unwrap());
        let files: Vec<FileEntry> = names.iter().map(|path| FileEntry::stat(path).unwrap()).collect();
        let mut window = window(root);
        let listed = files.clone();
        window.update(move |s, tx| {
            let folder = s.current.path.clone();
            s.listings += 100;
            assert!(s.take_listing(s.listings, Slot::Current, &folder, Ok(listed), tx));
        });
        window.frame(0.016);
        (window, files)
    }

    #[test]
    fn a_listing_with_no_news_still_shows_the_move_it_applied() {
        let root = tempfile::tempdir().unwrap();
        let (mut window, files) = three_files(root.path());
        for (rows, moves) in [(1, true), (1, true), (1, false), (0, false)] {
            let files = files.clone();
            let changed = window.update_if(move |s, tx| {
                let folder = s.current.path.clone();
                if rows != 0 {
                    s.move_cursor(rows, tx);
                }
                s.listings += 1;
                s.take_listing(s.listings, Slot::Current, &folder, Ok(files), tx)
            });
            assert_eq!(changed, moves, "on row {}", window.state.current.cursor);
        }
        assert_eq!(window.state.current.name_at_cursor().unwrap(), "c");
    }

    #[test]
    fn a_move_that_stays_on_its_row_still_counts_live_matches() {
        let root = tempfile::tempdir().unwrap();
        let (mut window, _) = three_files(root.path());
        window.update(|s, tx| {
            s.run_line("search", None, tx);
            s.set_prompt_text("[ab]", tx);
            assert_eq!(s.prompt.as_ref().unwrap().info.as_ref().unwrap().text, "1 of 2");
            s.move_cursor(-1, tx);
            assert!(!s.settle(tx), "the count is the same");
            s.set_prompt_info(None);
            s.move_cursor(-1, tx);
            assert!(s.settle(tx), "the count shows again");
            assert_eq!(s.prompt.as_ref().unwrap().info.as_ref().unwrap().text, "1 of 2");
            s.move_cursor(1, tx);
            assert!(s.settle(tx));
            assert_eq!(s.prompt.as_ref().unwrap().info.as_ref().unwrap().text, "2 of 2");
        });
    }
}
