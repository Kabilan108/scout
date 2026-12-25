//! The input line and the card with a list under it: bars, palettes and questions. Owner: U1.
//! Qt source: prompt.cpp, and openPrompt and confirm in mainwindow.cpp.

use std::cell::Cell;
use std::ffi::OsString;
use std::rc::Rc;

use rune::{Key, KeyEvent, TextEdit, Tx, WheelEvent};
use scout_core::entry::EntryKind;

use crate::palette::Work;
use crate::ui::card;
use crate::ui::prompt::FIELD;
use crate::window::Scout;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    /// A line above the status bar.
    #[default]
    Bar,
    /// The input row of the floating card.
    Palette,
    /// No visible input: the first key typed answers.
    Confirm,
}

/// A row of the card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
    pub text: String,
    /// Second column.
    pub description: String,
    /// On the right.
    pub hint: String,
    /// On the right, in the key color.
    pub keys: String,
    /// Characters of `text` that matched.
    pub highlights: Vec<usize>,
    pub description_highlights: Vec<usize>,
    pub icon: Option<EntryKind>,
    /// What the row stands for: a path, an app's id, a command line.
    pub data: OsString,
}

/// What Enter gives.
#[derive(Clone, Debug, Default)]
pub struct Answer {
    pub text: String,
    /// The selected row.
    pub item: Option<Item>,
    /// The user moved to that row, rather than it being the first.
    pub picked: bool,
}

pub type Change = Rc<dyn Fn(&mut Scout, &str, &mut Tx)>;
pub type Accept = Rc<dyn Fn(&mut Scout, &Answer, &mut Tx)>;
/// The new text, or `None` to keep the old one.
pub type Complete = Rc<dyn Fn(&Scout, &str, Option<&Item>) -> Option<String>>;
pub type Act = Rc<dyn Fn(&mut Scout, &mut Tx)>;

/// What to ask. The prompt closes before `on_accept` or `on_cancel` runs, so those may open another.
#[derive(Clone, Default)]
pub struct Spec {
    pub style: Style,
    /// "rename", "/"
    pub label: String,
    pub text: String,
    /// Bytes of `text` to select; everything after the text otherwise.
    pub selection: Option<std::ops::Range<usize>>,
    pub placeholder: String,
    /// "Enter rename · Esc cancel", on the right of a bar.
    pub hint: String,
    /// Also runs when the prompt opens, with `text`. A question gets the key that was typed.
    pub on_change: Option<Change>,
    pub on_accept: Option<Accept>,
    pub on_cancel: Option<Act>,
    /// Tab. Without it, Tab moves through the rows.
    pub on_complete: Option<Complete>,
}

/// A y/N question on a card.
#[derive(Clone)]
pub struct Question {
    pub title: String,
    /// "3 items"
    pub meta: String,
    /// What it is about; long lists are cut to "+N more".
    pub items: Vec<Item>,
    /// Shown when there are no items.
    pub body: String,
    /// The verb after "y": "delete".
    pub yes: String,
    pub accept: Act,
    /// Enter, or any letter but "y". Escape and a click beside the card only close it.
    pub reject: Option<Act>,
}

/// The open prompt.
pub struct Prompt {
    pub(crate) spec: Spec,
    pub edit: TextEdit,
    /// Status on the right of a bar, such as "3 of 41".
    pub info: Option<Info>,
    /// The card's contents. A bar has no card.
    pub picker: Picker,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub text: String,
    /// Shown in red.
    pub failed: bool,
}

/// The card's header, rows and footer.
#[derive(Default)]
pub struct Picker {
    pub header: String,
    pub meta: String,
    pub footer: String,
    /// Shown instead of rows when there are none.
    pub empty: String,
    pub empty_hint: String,
    /// Questions list what they are about; nothing there is selectable.
    pub inert: bool,
    items: Vec<Item>,
    selected: usize,
    touched: bool,
    pub(crate) scroll: usize,
    /// Wheel movement that isn't a whole step yet.
    wheel: f32,
    /// Written while drawing: how many rows fit.
    pub(crate) visible: Cell<usize>,
}

/// For one notch.
const WHEEL_ROWS: f32 = 3.0;

impl Picker {
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// Selects the first row.
    pub fn set_items(&mut self, items: Vec<Item>) {
        self.items = items;
        self.selected = 0;
        self.scroll = 0;
        self.touched = false;
    }

    pub fn selected(&self) -> Option<&Item> {
        self.items.get(self.selected)
    }

    pub fn selected_row(&self) -> usize {
        self.selected
    }

    /// As when the user moves there.
    pub fn select(&mut self, row: usize) {
        let Some(last) = self.items.len().checked_sub(1) else { return };
        self.selected = row.min(last);
        self.touched = true;
        let visible = self.visible.get().max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + visible {
            self.scroll = self.selected + 1 - visible;
        }
    }

    /// One row on, going around at the ends.
    fn step(&mut self, down: bool) {
        let rows = self.items.len();
        if rows > 0 {
            self.select((self.selected + if down { 1 } else { rows - 1 }) % rows);
        }
    }

    /// `rows` is positive towards the start.
    fn wheel(&mut self, rows: f32) {
        self.wheel += rows;
        let rows = self.wheel.trunc();
        self.wheel -= rows;
        let last = self.items.len().saturating_sub(self.visible.get().max(1));
        self.scroll = (self.scroll as f32 - rows).clamp(0.0, last as f32) as usize;
    }
}

impl Prompt {
    pub fn style(&self) -> Style {
        self.spec.style
    }
    pub fn label(&self) -> &str {
        &self.spec.label
    }
    pub fn placeholder(&self) -> &str {
        &self.spec.placeholder
    }
    pub fn text(&self) -> &str {
        &self.edit.text
    }
    fn has_rows(&self) -> bool {
        self.spec.style != Style::Bar
    }

    /// The keys Qt's line edit has and Rune's doesn't, or that go to other places in words. True if `event` was one.
    pub(crate) fn edit_key(edit: &mut TextEdit, event: &KeyEvent, tx: &mut Tx) -> bool {
        let (start, end) = edit.range();
        let (all, focus) = (edit.text.len(), edit.focus);
        let shift = event.mods.shift;
        let cut = |edit: &mut TextEdit, from: usize, to: usize, tx: &mut Tx| {
            if from < to {
                tx.copy(edit.text[from..to].to_owned());
                edit.set_selection(from, to);
                edit.insert("");
            }
        };
        let delete = |edit: &mut TextEdit, from: usize, to: usize| {
            if from < to {
                edit.set_selection(from, to);
                edit.insert("");
            }
        };
        match (&event.key, event.mods.ctrl) {
            (Key::Left, true) => {
                let to = word_before(&edit.text, focus);
                edit.set_selection(if shift { edit.anchor } else { to }, to);
            }
            (Key::Right, true) => {
                let to = word_after(&edit.text, focus);
                edit.set_selection(if shift { edit.anchor } else { to }, to);
            }
            (Key::Backspace, true) if start < end => delete(edit, start, end),
            (Key::Backspace, true) => delete(edit, word_before(&edit.text, focus), focus),
            (Key::Delete, true) if start < end => delete(edit, start, end),
            (Key::Delete, true) => delete(edit, focus, word_after(&edit.text, focus)),
            (Key::Delete, false) if shift => cut(edit, start, end, tx),
            (Key::Insert, true) if !shift && start < end => tx.copy(edit.selected().to_owned()),
            (Key::Insert, false) if shift => tx.request_paste(),
            (_, true) => match (letter(event), shift) {
                (Some('e'), false) => edit.set_caret(all),
                (Some('k'), false) => cut(edit, focus, all, tx),
                (Some('u'), false) => cut(edit, 0, all, tx),
                (Some('d'), false) => {
                    edit.key(&KeyEvent { key: Key::Delete, mods: rune::Mods::NONE }, None);
                }
                (Some('a' | 'c' | 'v' | 'x' | 'z'), _) => return false,
                (Some(_), _) => {}
                (None, _) => return false,
            },
            _ => return false,
        }
        true
    }
}

fn letter(event: &KeyEvent) -> Option<char> {
    match &event.key {
        Key::Command(c) => Some(c.to_ascii_lowercase()),
        Key::Text(text) => text.chars().next().map(|c| c.to_ascii_lowercase()),
        _ => None,
    }
}

/// What ends a word in Qt's line edit, besides spaces.
fn separates(c: char) -> bool {
    c.is_ascii_punctuation() && c != '_'
}

/// The start of the next word, as `QTextLayout::nextCursorPosition` finds it.
fn word_after(text: &str, from: usize) -> usize {
    let rest = &text[from..];
    let past = match rest.chars().next() {
        Some(c) if separates(c) => rest.trim_start_matches(separates),
        _ => rest.trim_start_matches(|c: char| !c.is_whitespace() && !separates(c)),
    };
    text.len() - past.trim_start().len()
}

/// As `QTextLayout::previousCursorPosition` finds it.
fn word_before(text: &str, from: usize) -> usize {
    let before = text[..from].trim_end();
    match before.chars().next_back() {
        Some(c) if separates(c) => before.trim_end_matches(separates).len(),
        _ => before.trim_end_matches(|c: char| !c.is_whitespace() && !separates(c)).len(),
    }
}

/// Rows a question shows before "+N more".
pub(crate) const SHOWN: usize = 8;

impl Scout {
    pub fn open_prompt(&mut self, spec: Spec, tx: &mut Tx) {
        self.settle(tx);
        self.cancel_pending_keys(tx);
        self.close_overlay(tx);
        self.close_prompt(tx);
        // They were typed for the files, before a click opened this.
        self.typed_ahead.clear();
        self.leave_name(tx);
        self.prompt_id += 1;
        let mut edit = TextEdit::new(spec.text.clone());
        match &spec.selection {
            Some(range) => edit.set_selection(range.start, range.end),
            None => edit.set_caret(spec.text.len()),
        }
        let types = spec.style != Style::Confirm;
        edit.focused = types;
        let on_change = spec.on_change.clone().filter(|_| types);
        let text = spec.text.clone();
        self.prompt = Some(Prompt { spec, edit, info: None, picker: Picker::default() });
        tx.instant();
        if types {
            tx.focus(FIELD, false);
        }
        if let Some(on_change) = on_change {
            on_change(self, &text, tx);
        }
    }

    /// As Escape does.
    pub(crate) fn close_prompt(&mut self, tx: &mut Tx) {
        if let Some(on_cancel) = self.take_prompt(tx).and_then(|p| p.spec.on_cancel) {
            on_cancel(self, tx);
        }
    }

    /// Closes the prompt without telling its owner.
    fn take_prompt(&mut self, tx: &mut Tx) -> Option<Prompt> {
        tx.instant();
        let prompt = self.prompt.take()?;
        self.work = Work::default();
        // Keys that waited were for this prompt.
        self.typed_ahead.clear();
        Some(prompt)
    }

    pub(crate) fn accept_prompt(&mut self, tx: &mut Tx) {
        let Some(prompt) = self.take_prompt(tx) else { return };
        if let Some(on_accept) = prompt.spec.on_accept {
            let item = prompt.picker.selected().cloned();
            on_accept(self, &Answer { text: prompt.edit.text.clone(), item, picked: prompt.picker.touched }, tx);
        }
    }

    /// Replaces what was typed.
    pub(crate) fn set_prompt_text(&mut self, text: &str, tx: &mut Tx) {
        if let Some(prompt) = &mut self.prompt {
            prompt.edit.set_selection(0, prompt.edit.text.len());
            prompt.edit.insert(text);
            self.prompt_changed(tx);
        }
    }

    pub(crate) fn prompt_changed(&mut self, tx: &mut Tx) {
        tx.instant();
        let Some(prompt) = &self.prompt else { return };
        if let Some(on_change) = prompt.spec.on_change.clone() {
            let text = prompt.edit.text.clone();
            on_change(self, &text, tx);
        }
    }

    /// Status on the right of a bar; `None` clears it.
    pub fn set_prompt_info(&mut self, info: Option<Info>) {
        if let Some(prompt) = &mut self.prompt {
            prompt.info = info;
        }
    }

    pub(crate) fn picker(&mut self) -> Option<&mut Picker> {
        self.prompt.as_mut().map(|p| &mut p.picker)
    }

    /// What a key does before the text field sees it. False leaves it to the field.
    pub(crate) fn prompt_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.menu.open.is_some() {
            self.menu_key(event, tx);
            return true;
        }
        if self.release_held_keys(tx.clock(), tx) && self.prompt.is_none() {
            return self.on_key(event, tx);
        }
        if self.holds(event, tx) {
            return true;
        }
        let Some(prompt) = &mut self.prompt else { return false };
        tx.instant();
        let ctrl = event.mods.ctrl;
        match &event.key {
            Key::Escape => {
                self.close_prompt(tx);
                return true;
            }
            Key::Enter => {
                self.accept_prompt(tx);
                return true;
            }
            _ if prompt.style() == Style::Confirm => {
                if let Key::Text(text) = &event.key
                    && !ctrl
                    && text.chars().next().is_some_and(|c| !c.is_control())
                    && let Some(on_change) = prompt.spec.on_change.clone()
                {
                    on_change(self, text, tx);
                }
                return true;
            }
            Key::Up | Key::Down => {
                prompt.picker.step(event.key == Key::Down);
                return true;
            }
            Key::Tab => {
                if let Some(on_complete) = prompt.spec.on_complete.clone() {
                    let next = self.prompt.as_ref().and_then(|p| on_complete(self, p.text(), p.picker.selected()));
                    if let Some(next) = next {
                        self.set_prompt_text(&next, tx);
                    }
                } else {
                    prompt.picker.step(!event.mods.shift);
                }
                return true;
            }
            // Qt's line edit has no pages, and the window behind must not move.
            Key::PageUp | Key::PageDown => return true,
            Key::Backspace if prompt.edit.text.is_empty() => {
                self.close_prompt(tx);
                return true;
            }
            _ => {}
        }
        if ctrl && prompt.has_rows() {
            match letter(event) {
                Some('p' | 'k') => {
                    prompt.picker.step(false);
                    return true;
                }
                Some('n' | 'j') => {
                    prompt.picker.step(true);
                    return true;
                }
                _ => {}
            }
        }
        let before = prompt.edit.text.clone();
        let took = Prompt::edit_key(&mut prompt.edit, event, tx);
        if prompt.edit.text != before {
            self.prompt_changed(tx);
        }
        took
    }

    /// Keeps a key that chooses a row until the rows are those for the text, and every key after it.
    fn holds(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if event.key == Key::Escape {
            return false;
        }
        let moves = event.mods.ctrl && matches!(letter(event), Some('p' | 'k' | 'n' | 'j'));
        let waits = !self.typed_ahead.is_empty()
            || match &event.key {
                Key::Enter => self.work.has_old_rows(),
                Key::Up | Key::Down | Key::Tab => self.work.is_behind(tx.clock()),
                _ => moves && self.work.is_behind(tx.clock()),
            };
        if waits {
            self.typed_ahead.push(event.clone());
            Work::hold(tx);
        }
        waits
    }

    /// Runs the keys that waited for rows that never came. True if there were any.
    pub(crate) fn release_held_keys(&mut self, now: f64, tx: &mut Tx) -> bool {
        let late = self.prompt.is_some() && !self.typed_ahead.is_empty() && !self.work.is_behind(now);
        if late {
            self.replay_keys(tx);
        }
        late
    }

    /// A key typed before the field had the focus, or held back until now.
    pub(crate) fn key_for_prompt(&mut self, event: &KeyEvent, tx: &mut Tx) {
        if self.prompt_key(event, tx) {
            return;
        }
        let Some(prompt) = &mut self.prompt else { return };
        let before = prompt.edit.text.clone();
        let outcome = prompt.edit.key(event, None);
        if let Some(text) = outcome.copy.filter(|text| !text.is_empty()) {
            tx.copy(text);
        }
        let changed = prompt.edit.text != before;
        tx.focus(FIELD, false);
        if changed {
            self.prompt_changed(tx);
        }
    }

    pub(crate) fn picker_pressed(&mut self, row: usize, tx: &mut Tx) {
        tx.instant();
        let Some(picker) = self.picker().filter(|p| !p.inert) else { return };
        picker.select(row);
        if tx.press_clicks() == 2 {
            self.accept_prompt(tx);
        }
    }

    pub(crate) fn picker_wheel(&mut self, event: &WheelEvent, tx: &mut Tx) {
        tx.instant();
        let row = card::row_height(&self.look);
        if let Some(picker) = self.picker() {
            picker.wheel(event.ticks.map_or(event.dy / row, |notches| notches * WHEEL_ROWS));
        }
    }

    pub fn ask(&mut self, question: Question, tx: &mut Tx) {
        let Question { title, meta, mut items, body, yes, accept, reject } = question;
        let refuse = reject.clone();
        let spec = Spec {
            style: Style::Confirm,
            on_change: Some(Rc::new(move |s, key, tx| {
                s.take_prompt(tx);
                if key.eq_ignore_ascii_case("y") {
                    accept(s, tx);
                } else if let Some(reject) = &refuse {
                    reject(s, tx);
                }
            })),
            on_accept: reject.map(|reject| -> Accept { Rc::new(move |s, _, tx| reject(s, tx)) }),
            ..Spec::default()
        };
        self.open_prompt(spec, tx);
        if items.len() > SHOWN + 1 {
            let more = items.len() - SHOWN;
            items.truncate(SHOWN);
            items.push(Item { text: format!("+{more} more"), ..Item::default() });
        }
        if let Some(picker) = self.picker() {
            picker.set_items(items);
            (picker.header, picker.meta, picker.empty) = (title, meta, body);
            picker.footer = format!("y {yes} · Esc cancel");
            picker.inert = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_end_where_qt_ends_them() {
        let text = "my-file_a.tar.gz  über alles";
        let stops = |step: fn(&str, usize) -> usize, mut at: usize| {
            let mut stops = Vec::new();
            loop {
                let next = step(text, at);
                if next == at {
                    return stops;
                }
                stops.push(next);
                at = next;
            }
        };
        assert_eq!(stops(word_after, 0), [2, 3, 9, 10, 13, 14, 18, 24, 29]);
        assert_eq!(stops(word_before, 29), [24, 18, 14, 13, 10, 9, 3, 2, 0]);
    }

    #[test]
    fn rows_wrap_and_stay_in_view() {
        let mut picker = Picker::default();
        picker.step(true);
        assert!(picker.selected().is_none());
        picker.visible.set(3);
        picker.set_items((0..10).map(|i| Item { text: i.to_string(), ..Item::default() }).collect());
        assert!(!picker.touched);
        picker.step(false);
        assert_eq!((picker.selected, picker.scroll, picker.touched), (9, 7, true));
        picker.step(true);
        assert_eq!((picker.selected, picker.scroll), (0, 0));
        picker.wheel(-3.0);
        assert_eq!((picker.selected, picker.scroll), (0, 3));
        picker.wheel(-0.6);
        picker.wheel(-0.6);
        assert_eq!(picker.scroll, 4);
        picker.wheel(-9.0);
        assert_eq!(picker.scroll, 7);
        picker.wheel(9.0);
        assert_eq!(picker.scroll, 0);
    }
}
