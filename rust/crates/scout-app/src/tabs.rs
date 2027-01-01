//! Tabs and the saved session. Qt source: saveTab to updateTabs and restoreSession in mainwindow.cpp.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rune::Tx;
use scout_core::state::{Session, StateFile};
use scout_core::{clipboard, commands, display_name, logging, os_message};

use crate::folder::{Listing, let_go};
use crate::navigation::Slot;
use crate::window::Scout;

/// The preview keeps showing what it has until there is something new, so it needs no help.
const SLOTS: [Slot; 2] = [Slot::Parent, Slot::Current];

/// What a tab goes back to. The tab on screen is in [`Scout`]'s own fields, and its entry here is out of date.
#[derive(Clone, Debug, Default)]
pub struct Tab {
    pub path: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    last_selected: HashMap<PathBuf, OsString>,
    last_row: usize,
}

impl Tab {
    fn at(path: PathBuf) -> Self {
        Self { path, ..Self::default() }
    }

    /// The folders its columns show.
    fn folders(&self) -> impl Iterator<Item = &Path> {
        [Some(self.path.as_path()), self.path.parent()].into_iter().flatten()
    }
}

pub struct Tabs {
    /// Never empty.
    all: Vec<Tab>,
    active: usize,
    closed: Vec<Tab>,
    /// What the other tabs' columns showed, so that going back to one draws it at once. It is listed again after that.
    listings: HashMap<PathBuf, Listing>,
}

impl Default for Tabs {
    fn default() -> Self {
        Self { all: vec![Tab::default()], active: 0, closed: Vec::new(), listings: HashMap::new() }
    }
}

impl Tabs {
    pub fn count(&self) -> usize {
        self.all.len()
    }
    /// Counts from 0.
    pub fn active(&self) -> usize {
        self.active
    }
}

impl Scout {
    /// The folder of each tab.
    pub fn tab_folders(&self) -> Vec<&Path> {
        let mut folders: Vec<&Path> = self.tabs.all.iter().map(|tab| tab.path.as_path()).collect();
        folders[self.tabs.active] = &self.current.path;
        folders
    }

    /// What the strip calls each tab.
    pub fn tab_labels(&self) -> Vec<String> {
        let label = |(i, tab): (usize, &Tab)| {
            let path = if i == self.tabs.active { &self.current.path } else { &tab.path };
            match path.file_name() {
                _ if *path == self.places.home => "~".into(),
                Some(name) => display_name(name),
                None => path.display().to_string(),
            }
        };
        self.tabs.all.iter().enumerate().map(label).collect()
    }

    /// At `path`, or here.
    pub(crate) fn new_tab(&mut self, path: Option<&str>, tx: &mut Tx) {
        self.save_tab(tx);
        let path = match path.map(str::trim) {
            Some(typed) => {
                let path = clipboard::path_from_url(typed).unwrap_or_else(|| commands::expand_home(typed, &self.places.home));
                self.current.path.join(path)
            }
            None => self.current.path.clone(),
        };
        self.tabs.active += 1;
        self.tabs.all.insert(self.tabs.active, Tab::default());
        self.back.clear();
        self.forward.clear();
        self.visit(&path, 0, tx);
    }

    /// The last tab closes the window instead; see `Id::CloseTab`.
    pub(crate) fn close_tab(&mut self, by: &str, tx: &mut Tx) {
        let (number, count) = (self.tabs.active + 1, self.tabs.count());
        logging::info(&format!("tab {number} of {count} closed by {by}: {}", self.current.path.display()));
        self.save_tab(tx);
        let closed = self.tabs.all.remove(self.tabs.active);
        self.tabs.closed.push(closed);
        self.show_tab(self.tabs.active.min(count - 2), tx);
    }

    /// `gt`, or `3gt` for the third.
    pub(crate) fn next_tab(&mut self, number: Option<u32>, tx: &mut Tx) {
        let next = (self.tabs.active + 1) % self.tabs.count();
        self.switch_tab(number.map_or(next, |n| (n as usize).saturating_sub(1)), tx);
    }

    /// `gp`, or `3gp` for three to the left.
    pub(crate) fn previous_tab(&mut self, steps: u32, tx: &mut Tx) {
        let count = self.tabs.count();
        self.switch_tab((self.tabs.active + count - steps as usize % count) % count, tx);
    }

    fn switch_tab(&mut self, index: usize, tx: &mut Tx) {
        if self.tabs.count() > 1 && index < self.tabs.count() {
            self.save_tab(tx);
            self.show_tab(index, tx);
        }
    }

    /// Counts from 1.
    pub(crate) fn go_to_tab(&mut self, number: &str, tx: &mut Tx) {
        match number.trim().parse::<usize>() {
            Ok(n) if (1..=self.tabs.count()).contains(&n) => {
                self.save_tab(tx);
                self.show_tab(n - 1, tx);
            }
            _ => self.error(format!("no tab {number}"), tx),
        }
    }

    /// A click on the strip.
    pub(crate) fn press_tab(&mut self, index: usize, tx: &mut Tx) {
        if index == self.tabs.active {
            return;
        }
        // Whatever was typed so far was meant for the folder on screen, also in a prompt.
        self.close_prompt(tx);
        self.cancel_pending_keys(tx);
        self.typed_ahead.clear();
        if index < self.tabs.count() {
            self.save_tab(tx);
            self.show_tab(index, tx);
        }
    }

    /// `uq`
    pub(crate) fn reopen_tab(&mut self, tx: &mut Tx) {
        let Some(tab) = self.tabs.closed.pop() else {
            self.info("no closed tabs", tx);
            return;
        };
        self.save_tab(tx);
        self.tabs.all.insert(self.tabs.active + 1, tab);
        self.show_tab(self.tabs.active + 1, tx);
    }

    /// Call before `show_tab`, and before the list of tabs changes.
    fn save_tab(&mut self, tx: &mut Tx) {
        self.settle(tx);
        self.tabs.all[self.tabs.active] = Tab {
            path: self.current.path.clone(),
            back: self.back.clone(),
            forward: self.forward.clone(),
            last_selected: self.last_selected.clone(),
            last_row: self.last_row,
        };
    }

    fn show_tab(&mut self, index: usize, tx: &mut Tx) {
        // Before the filter goes, or the range would stretch over the rows it hid.
        self.end_visual(tx);
        self.tabs.active = index;
        let tab = self.tabs.all[index].clone();
        self.back = tab.back;
        self.forward = tab.forward;
        self.last_selected = tab.last_selected;
        let home = self.places.home.clone();
        let path = if tab.path.as_os_str().is_empty() { &home } else { &tab.path };
        if !self.current.filter().is_empty() {
            self.current.set_filter("");
            self.current.arrange(self.options);
        }
        if !self.visit(path, tab.last_row, tx) {
            self.visit(&home, 0, tx);
        }
    }

    /// Like `cd`, for a tab: nothing goes into the history, and what the columns show is kept for the tab it belongs
    /// to. If the folder can't be opened, everything stays as it was.
    fn visit(&mut self, path: &Path, last_row: usize, tx: &mut Tx) -> bool {
        for slot in SLOTS {
            let folder = self.folder(slot);
            if let Some(listing) = folder.take_listing() {
                let path = folder.path.clone();
                self.tabs.listings.insert(path, listing);
            }
        }
        self.wanted = None;
        let stays = self.current.path == path;
        let went = self.cd(path, None, false, tx);
        if stays {
            // `cd` does it for another folder. Pictures still loading are of the tab left.
            self.preview.stop();
            self.list(Slot::Current);
        }
        self.last_row = last_row;
        self.show_kept_listings(tx);
        went
    }

    fn show_kept_listings(&mut self, tx: &mut Tx) {
        let options = self.options;
        let mut shown = Vec::new();
        for slot in SLOTS {
            let path = self.folder(slot).path.clone();
            if !self.folder(slot).loaded
                && let Some(listing) = self.tabs.listings.remove(&path)
            {
                self.folder(slot).fill(listing, options);
                shown.push(slot);
            }
        }
        for slot in shown {
            self.place_cursor(slot, tx);
            if matches!(slot, Slot::Current) {
                self.preview_refreshed(tx);
            }
        }
        let others = self.tabs.all.iter().enumerate().filter(|(i, _)| *i != self.tabs.active);
        let needed: HashSet<&Path> = others.flat_map(|(_, tab)| tab.folders()).collect();
        let unneeded = self.tabs.listings.extract_if(|path, _| !needed.contains(path.as_path()));
        unneeded.filter_map(|(_, listing)| listing.ok()).for_each(let_go);
    }

    /// The tabs of the window closed last. False if there were none.
    pub(crate) fn restore_session(&mut self, tx: &mut Tx) -> bool {
        let saved = StateFile { path: self.places.state.clone() }.session();
        let Some(saved) = saved.filter(|session| !session.tabs.is_empty()) else { return false };
        let home = || Session { tabs: vec![self.places.home.clone()], active: 0 };
        let Session { tabs, active } = saved.resolve().unwrap_or_else(home);
        logging::info(&format!("restored {} of {} saved tabs", tabs.len(), saved.tabs.len()));
        self.tabs.all = tabs.into_iter().map(Tab::at).collect();
        self.show_tab(active, tx);
        true
    }

    pub(crate) fn save_session(&mut self, tx: &mut Tx) {
        self.save_tab(tx);
        let tabs = self.tabs.all.iter().map(|tab| tab.path.clone()).collect();
        let session = Session { tabs, active: self.tabs.active };
        if let Err(e) = (StateFile { path: self.places.state.clone() }).set_session(&session) {
            logging::error(&format!("can't remember the tabs: {}", os_message(&e)));
        }
    }
}
