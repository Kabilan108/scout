//! Going places: folders, the cursor and history. Qt source: cd to openTargets in mainwindow.cpp.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use rune::Tx;
use scout_core::chooser::clean_path;
use scout_core::commands::expand_home;
use scout_core::listing::list_directory;
use scout_core::os_message;

use crate::folder::Folder;
use crate::window::Scout;

/// Which of the window's folders a listing is for.
#[derive(Clone, Copy, Debug)]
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
                    Some(row) if self.current.loaded => self.set_cursor(row as i64, tx),
                    _ => {
                        self.wanted = Some(name.into());
                        self.wanted_from = self.listings + 1;
                        self.list(Slot::Current);
                    }
                }
            }
            return true;
        }
        if record && !self.current.path.as_os_str().is_empty() {
            self.back.push(self.current.path.clone());
            self.forward.clear();
        }
        if !self.in_chooser {
            tx.set_title(format!("scout — {}", self.tilde(&target)));
        }
        tx.instant();
        self.wanted = select.map(OsStr::to_owned);
        self.wanted_from = 0;
        self.last_row = 0;
        self.current.open(&target);
        self.listing_since = tx.clock();
        match target.parent() {
            Some(parent) => self.parent.open(parent),
            None => self.parent.close(),
        }
        self.inside.close();
        self.list(Slot::Current);
        if !self.parent.path.as_os_str().is_empty() {
            self.list(Slot::Parent);
        }
        self.watch();
        true
    }

    /// The path a user typed: `~`, `file://` and relative ones work.
    pub fn cd_typed(&mut self, typed: &str, tx: &mut Tx) -> bool {
        let typed = typed.trim();
        let path = scout_core::clipboard::path_from_url(typed).unwrap_or_else(|| expand_home(typed, &self.places.home));
        self.cd(&path, None, true, tx)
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
        listed: Result<Vec<scout_core::entry::FileEntry>, String>,
        tx: &mut Tx,
    ) -> bool {
        if self.folder(slot).path != path {
            return false;
        }
        self.settle(tx);
        if matches!(slot, Slot::Current) {
            self.listed = self.listed.max(number);
        }
        let options = self.options;
        let changed = self.folder(slot).fill(listed, options);
        // A name may be waiting to be selected even in a folder that stayed the same.
        if !changed && self.wanted.is_none() {
            return false;
        }
        self.place_cursor(slot, tx);
        if matches!(slot, Slot::Current) {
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
                let wanted = if expected.is_some() || self.listed >= self.wanted_from { self.wanted.take() } else { None };
                let want = wanted.or_else(|| self.last_selected.get(&self.current.path).cloned());
                let row = want.as_deref().and_then(|name| self.current.row_of(name));
                self.set_cursor(row.unwrap_or(self.last_row) as i64, tx);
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

    fn scroll_to_cursor(&mut self, slot: Slot, tx: &mut Tx) {
        let row_height = self.look.row_height();
        let folder = self.folder(slot);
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
        self.current.cursor = usize::try_from(row).unwrap_or(0).min(last);
        self.cursor_moved(tx);
    }

    /// Recorded now, applied by [`Scout::settle`].
    pub(crate) fn move_cursor(&mut self, rows: i64, tx: &mut Tx) {
        self.pending_moves += rows;
        tx.request_poll();
    }

    /// Applies recorded moves. Every handler that reads or changes the cursor calls this first.
    pub fn settle(&mut self, tx: &mut Tx) -> bool {
        let rows = std::mem::take(&mut self.pending_moves);
        if rows != 0 {
            self.set_cursor(self.current.cursor as i64 + rows, tx);
        }
        rows != 0
    }

    fn cursor_moved(&mut self, tx: &mut Tx) {
        tx.instant();
        self.scroll_to_cursor(Slot::Current, tx);
        let under = self.current.at_cursor().filter(|e| e.is_dir).map(|e| e.path.clone());
        if let Some(name) = self.current.name_at_cursor() {
            self.last_selected.insert(self.current.path.clone(), name);
            self.last_row = self.current.cursor;
        }
        match under {
            Some(folder) if folder != self.inside.path => {
                self.inside.open(&folder);
                self.list(Slot::Inside);
                self.watch();
            }
            Some(_) => {}
            None => self.inside.close(),
        }
        self.count_matches();
    }

    /// From the watcher: some folders on screen changed.
    pub(crate) fn folders_changed(&mut self, folders: &[PathBuf]) -> bool {
        for slot in [Slot::Parent, Slot::Current, Slot::Inside] {
            if folders.contains(&self.folder(slot).path) {
                self.list(slot);
            }
        }
        false
    }

    /// Sorts and filters every column again after an option changed.
    pub(crate) fn rearrange(&mut self, tx: &mut Tx) {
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
        if self.marks.is_empty() {
            self.current.at_cursor().map(|e| e.path.clone()).into_iter().collect()
        } else {
            self.marks.paths()
        }
    }

    /// Opens the targets with their default apps, or goes into a single folder.
    pub(crate) fn open_targets(&mut self, tx: &mut Tx) {
        let mut paths = self.targets();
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
        paths.retain(|p| !p.is_dir());
        if !paths.is_empty() {
            self.open_with_defaults(paths);
        }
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
