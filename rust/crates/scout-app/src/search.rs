//! `/`, `n`, `N` and `f`. Owner: U1. Qt source: promptFilter, promptSearch, searchNext and searchPosition in mainwindow.cpp.

use std::rc::Rc;

use rune::Tx;
use scout_core::entry::FileEntry;
use scout_core::matcher::NameMatcher;

use crate::navigation::Slot;
use crate::prompt::{Info, Spec, Style};
use crate::window::Scout;

#[derive(Default)]
pub struct Search {
    /// What `n` and `N` look for.
    pub text: String,
    backwards: bool,
    /// The `/` bar is open.
    live: bool,
    /// What lights up in the current column.
    pub shown: NameMatcher,
}

fn matches(matcher: &NameMatcher, entry: &FileEntry) -> bool {
    matcher.find(&entry.name.to_string_lossy()).is_some()
}

fn no_matches() -> Info {
    Info { text: "no matches".into(), failed: true }
}

impl Scout {
    /// `f`
    pub(crate) fn open_filter(&mut self, tx: &mut Tx) {
        let spec = Spec {
            style: Style::Bar,
            label: "filter".into(),
            placeholder: "text, or a glob like *.png".into(),
            hint: "Enter keep · Esc clear".into(),
            text: self.current.filter().to_owned(),
            on_change: Some(Rc::new(|s, text, tx| {
                s.filter_current(text, tx);
                let info = match s.current.len() {
                    _ if text.is_empty() => None,
                    0 => Some(no_matches()),
                    1 => Some(Info { text: "1 match".into(), failed: false }),
                    n => Some(Info { text: format!("{n} matches"), failed: false }),
                };
                s.set_prompt_info(info);
            })),
            on_cancel: Some(Rc::new(|s, tx| s.filter_current("", tx))),
            ..Spec::default()
        };
        self.open_prompt(spec, tx);
    }

    fn filter_current(&mut self, filter: &str, tx: &mut Tx) {
        if filter == self.current.filter() {
            return;
        }
        self.settle(tx);
        self.current.set_filter(filter);
        if self.current.loaded {
            self.current.arrange(self.options);
            self.place_cursor(Slot::Current, tx);
        }
    }

    /// `/`
    pub(crate) fn open_search(&mut self, backwards: bool, tx: &mut Tx) {
        self.settle(tx);
        let origin = self.current.cursor;
        let spec = Spec {
            style: Style::Bar,
            label: if backwards { "?" } else { "/" }.into(),
            placeholder: "name, or a glob like *.png".into(),
            hint: "n/N next · Esc".into(),
            on_change: Some(Rc::new(move |s, text, tx| {
                s.search.live = true;
                s.search.shown = NameMatcher::new(text);
                let found = s.next_match(origin, 0, if backwards { -1 } else { 1 });
                // This also counts the matches.
                s.set_cursor(found.unwrap_or(origin) as i64, tx);
            })),
            on_cancel: Some(Rc::new(move |s, tx| {
                s.end_search();
                s.set_cursor(origin as i64, tx);
            })),
            on_accept: Some(Rc::new(move |s, answer, _| {
                if !answer.text.is_empty() {
                    s.search.text.clone_from(&answer.text);
                    s.search.backwards = backwards;
                }
                s.end_search();
            })),
            ..Spec::default()
        };
        self.open_prompt(spec, tx);
    }

    fn end_search(&mut self) {
        self.search.live = false;
        self.search.shown = NameMatcher::new(&self.search.text);
    }

    /// The first row that matches, `skip` steps from `start` or further, going around at the ends.
    fn next_match(&self, start: usize, skip: usize, step: i64) -> Option<usize> {
        let rows = self.current.len();
        let at = |i: usize| (start as i64 + step * i as i64).rem_euclid(rows as i64) as usize;
        (skip..rows + skip).map(at).find(|&row| self.current.entry(row).is_some_and(|e| matches(&self.search.shown, e)))
    }

    /// Which match the cursor is on, and how many there are.
    fn search_position(&self) -> Option<String> {
        let (mut total, mut current) = (0, 0);
        for (row, entry) in self.current.rows().enumerate() {
            if matches(&self.search.shown, entry) {
                total += 1;
                current += usize::from(row <= self.current.cursor);
            }
        }
        (total > 0).then(|| format!("{} of {total}", current.max(1)))
    }

    /// The cursor can move under an open search bar, by mouse or a reload.
    pub(crate) fn count_matches(&mut self) {
        if !self.search.live {
            return;
        }
        let info = if self.search.shown.is_empty() {
            None
        } else {
            Some(self.search_position().map_or_else(no_matches, |text| Info { text, failed: false }))
        };
        self.set_prompt_info(info);
    }

    /// `n` is 1 and `N` is -1.
    pub(crate) fn search_next(&mut self, direction: i64, tx: &mut Tx) {
        if self.search.text.is_empty() {
            self.info("no search; use / to search", tx);
            return;
        }
        self.settle(tx);
        self.end_search();
        let step = if self.search.backwards { -direction } else { direction };
        match self.next_match(self.current.cursor, 1, step) {
            Some(row) => {
                self.set_cursor(row as i64, tx);
                let position = self.search_position().unwrap_or_default();
                self.info(format!("/{}  {position}", self.search.text), tx);
            }
            None => self.error(format!("no match for {}", self.search.text), tx),
        }
    }
}
