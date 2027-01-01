//! File chooser windows. Qt source: the chooser parts of mainwindow.cpp and chooser.cpp.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::rc::Rc;

use rune::{App, Key, KeyEvent, TextEdit, Tx};
use scout_core::chooser::{self, ChooserMode, ChooserRequest, ChooserResult, Decision, Situation, Start};
use scout_core::diagnostics::{self, Operation, Outcome};
use scout_core::display_name;
use scout_service::Reply;

use crate::prompt::{Prompt, Question};
use crate::service::Ticket;
use crate::ui::dialog::{NAME, option_key};
use crate::window::{Places, Scout, app_with};

/// Which drop-down of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picks {
    /// The file type.
    Filter,
    /// One of the caller's own choices.
    Choice(usize),
}

/// A drop-down that is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct List {
    pub picks: Picks,
    pub row: usize,
}

/// What makes a window a file dialog.
pub struct Dialog {
    pub request: ChooserRequest,
    /// Gone once answered.
    reply: Option<Reply>,
    /// Save: the file name.
    pub name: Option<TextEdit>,
    /// Keys go to the name instead of the files. The field's own flag turns false with every click beside it.
    pub naming: bool,
    /// Which of the request's filters is on.
    pub filter: Option<usize>,
    /// What the request's choices are set to: an option's id, or "true" or "false".
    pub choices: Vec<String>,
    pub list: Option<List>,
}

impl Dialog {
    fn new(request: ChooserRequest, reply: Reply) -> Self {
        let filter = request.filters.len().checked_sub(1).map(|last| request.current_filter.unwrap_or(0).min(last));
        let choices = request.choices.iter().map(|choice| match choice.options.first() {
            None => (choice.selected == "true").to_string(),
            Some((first, _)) => {
                choice.options.iter().map(|(id, _)| id).find(|id| **id == choice.selected).unwrap_or(first).clone()
            }
        });
        Self { filter, choices: choices.collect(), request, reply: Some(reply), name: None, naming: false, list: None }
    }

    /// The name field is the one being typed in.
    pub fn has_keys(&self) -> bool {
        self.naming
    }

    /// The labels of a drop-down, and which one is on.
    pub fn options(&self, picks: Picks) -> (Vec<&str>, usize) {
        match picks {
            Picks::Filter => (self.request.filters.iter().map(|f| f.name.as_str()).collect(), self.filter.unwrap_or(0)),
            Picks::Choice(i) => {
                let options = &self.request.choices[i].options;
                let on = options.iter().position(|(id, _)| *id == self.choices[i]).unwrap_or(0);
                (options.iter().map(|(_, label)| label.as_str()).collect(), on)
            }
        }
    }
}

/// The app for a file dialog. Dropping it before it ran answers "failed".
pub fn dialog_app(places: Places, request: ChooserRequest, reply: Reply, ticket: Option<Ticket>) -> App<Scout> {
    let start = chooser::start(&request);
    app_with(places, Some(Dialog::new(request, reply)), ticket, move |s, tx| s.start_dialog(start, tx))
}

impl Scout {
    fn start_dialog(&mut self, start: Start, tx: &mut Tx) {
        self.load_config(tx);
        self.keys.bind("<C-CR>", "choose", "File chooser: accept", false);
        self.keys.bind("<A-f>", "choose-filter", "File chooser: next file type", false);
        tx.set_title(start.window_title);
        self.apply_file_filter(tx);
        if !self.cd(&start.folder, start.select.as_deref(), false, tx) {
            let home = self.places.home.clone();
            self.cd(&home, None, false, tx);
            self.error(format!("could not open {}", start.folder.display()), tx);
        }
        if self.dialog.as_ref().is_some_and(|d| d.request.mode == ChooserMode::Save) {
            self.set_name(&start.name, start.name_selection, tx);
            self.focus_name(false, tx);
        }
    }

    /// Accepts what is chosen.
    pub(crate) fn choose(&mut self, tx: &mut Tx) {
        self.accept(false, tx);
    }

    /// `from_cursor`: a file was opened, rather than the button or its key pressed.
    pub(crate) fn accept(&mut self, from_cursor: bool, tx: &mut Tx) {
        self.settle(tx);
        let Some(dialog) = &self.dialog else { return };
        let name = dialog.name.as_ref().map_or("", |name| name.text.as_str());
        let nameless = dialog.request.mode == ChooserMode::Save && name.trim().is_empty();
        let marks = self.marks.paths();
        let now = Situation {
            folder: &self.current.path,
            marks: &marks,
            cursor: self.target_entry(),
            name,
            from_cursor,
            home: &self.places.home,
        };
        match chooser::accept(&dialog.request, now) {
            Decision::Accept(paths) => self.answer(paths, tx),
            Decision::ConfirmReplace(path) => self.ask_to_replace(path, tx),
            Decision::EnterFolder(folder) => {
                self.cd(&folder, None, true, tx);
                self.suggest_name(tx);
            }
            Decision::UseName(name) => self.use_name(&name, tx),
            Decision::Problem(problem) => {
                self.error(problem, tx);
                if nameless {
                    self.focus_name(false, tx);
                }
            }
        }
    }

    /// Enter and a double click take marked folders as the choice only where several can be chosen.
    pub(crate) fn chooses_marks(&self) -> bool {
        self.dialog.as_ref().is_some_and(|d| d.request.multiple) && !self.marks.is_empty()
    }

    fn ask_to_replace(&mut self, path: PathBuf, tx: &mut Tx) {
        let name = display_name(path.file_name().unwrap_or(path.as_os_str()));
        let folder = self.tilde(path.parent().unwrap_or(&path));
        let question = Question {
            title: format!("Replace {name}?"),
            meta: String::new(),
            items: Vec::new(),
            body: format!("A file with that name already exists in {folder}."),
            yes: "replace".into(),
            accept: Rc::new(move |s, tx| s.answer(vec![path.clone()], tx)),
            reject: Some(Rc::new(|s, tx| s.focus_name(false, tx))),
        };
        self.ask(question, tx);
    }

    fn answer(&mut self, paths: Vec<PathBuf>, tx: &mut Tx) {
        let Some(dialog) = &mut self.dialog else { return };
        let Some(reply) = dialog.reply.take() else { return };
        diagnostics::operation(Operation::Dialog, Outcome::Done);
        let ids = dialog.request.choices.iter().map(|choice| choice.id.clone());
        reply.accept(ChooserResult { paths, filter: dialog.filter, choices: ids.zip(dialog.choices.iter().cloned()).collect() });
        self.close("file chooser accepted".into(), tx);
    }

    /// Does nothing once the dialog is answered.
    pub fn cancel_dialog(&mut self, tx: &mut Tx) {
        if let Some(reply) = self.dialog.as_mut().and_then(|d| d.reply.take()) {
            reply.cancel();
            diagnostics::operation(Operation::Dialog, Outcome::Cancelled);
            self.close("file chooser cancelled".into(), tx);
        }
    }

    /// The window is gone, whatever closed it.
    pub(crate) fn dialog_closed(&mut self) {
        if let Some(reply) = self.dialog.as_mut().and_then(|d| d.reply.take()) {
            reply.cancel();
            diagnostics::operation(Operation::Dialog, Outcome::Cancelled);
        }
    }

    /// There never was a window.
    pub(crate) fn dialog_failed(&mut self) {
        if let Some(reply) = self.dialog.as_mut().and_then(|d| d.reply.take()) {
            drop(reply);
            diagnostics::operation(Operation::Dialog, Outcome::Failed);
        }
    }

    fn apply_file_filter(&mut self, tx: &mut Tx) {
        let Some(dialog) = &self.dialog else { return };
        let filter = dialog.filter.map(|i| dialog.request.filters[i].clone());
        if dialog.request.directory {
            self.current.set_file_filter(Some(Rc::new(|_| false)));
        } else if let Some(filter) = filter {
            self.current.set_file_filter(Some(Rc::new(move |entry| filter.accepts(entry))));
        }
        self.rearrange(tx);
    }

    /// `Alt-f`
    pub(crate) fn next_file_filter(&mut self, tx: &mut Tx) {
        let Some(dialog) = &self.dialog else { return };
        if let Some(on) = dialog.filter {
            self.pick(Picks::Filter, (on + 1) % dialog.request.filters.len(), tx);
        }
    }

    // The drop-downs and checkboxes

    fn pick(&mut self, picks: Picks, row: usize, tx: &mut Tx) {
        tx.instant();
        let Some(dialog) = &mut self.dialog else { return };
        match picks {
            Picks::Filter if dialog.filter != Some(row) => {
                dialog.filter = Some(row);
                self.apply_file_filter(tx);
            }
            Picks::Filter => {}
            Picks::Choice(i) => dialog.choices[i].clone_from(&dialog.request.choices[i].options[row].0),
        }
    }

    pub(crate) fn toggle_choice(&mut self, i: usize, tx: &mut Tx) {
        tx.instant();
        if let Some(dialog) = &mut self.dialog {
            dialog.choices[i] = (dialog.choices[i] != "true").to_string();
        }
    }

    pub(crate) fn open_list(&mut self, picks: Picks, tx: &mut Tx) {
        tx.instant();
        if let Some(dialog) = &mut self.dialog {
            let row = dialog.options(picks).1;
            dialog.list = Some(List { picks, row });
            tx.scroll_into_view(option_key(row));
        }
    }

    pub(crate) fn close_list(&mut self, tx: &mut Tx) {
        tx.instant();
        if let Some(dialog) = &mut self.dialog {
            dialog.list = None;
        }
    }

    pub(crate) fn pick_from_list(&mut self, row: usize, tx: &mut Tx) {
        if let Some(list) = self.dialog.as_mut().and_then(|d| d.list.take()) {
            self.pick(list.picks, row, tx);
        }
    }

    /// The wheel over a closed drop-down; `up` is towards the first option.
    pub(crate) fn step_option(&mut self, picks: Picks, up: bool, tx: &mut Tx) {
        let Some(dialog) = &self.dialog else { return };
        let (options, on) = dialog.options(picks);
        let row = if up { on.saturating_sub(1) } else { (on + 1).min(options.len() - 1) };
        self.pick(picks, row, tx);
    }

    fn list_key(&mut self, event: &KeyEvent, tx: &mut Tx) {
        tx.instant();
        let Some(dialog) = &mut self.dialog else { return };
        let Some(List { picks, row }) = dialog.list else { return };
        let last = dialog.options(picks).0.len() - 1;
        let row = match &event.key {
            Key::Escape | Key::Tab => return self.close_list(tx),
            Key::Enter => return self.pick_from_list(row, tx),
            Key::Text(text) if text == " " => return self.pick_from_list(row, tx),
            Key::Up => row.saturating_sub(1),
            Key::Down => (row + 1).min(last),
            Key::Home | Key::PageUp => 0,
            Key::End | Key::PageDown => last,
            _ => return,
        };
        dialog.list = Some(List { picks, row });
        tx.scroll_into_view(option_key(row));
    }

    // The name field

    fn name(&mut self) -> Option<&mut TextEdit> {
        self.dialog.as_mut()?.name.as_mut()
    }

    /// Keys go to the name.
    pub(crate) fn naming(&self) -> bool {
        self.prompt.is_none() && self.dialog.as_ref().is_some_and(|d| d.naming)
    }

    fn set_name(&mut self, text: &str, selection: std::ops::Range<usize>, tx: &mut Tx) {
        tx.instant();
        if let Some(dialog) = &mut self.dialog {
            let mut name = TextEdit::new(text.to_owned());
            name.focused = dialog.naming;
            name.set_selection(selection.start, selection.end);
            dialog.name = Some(name);
        }
    }

    fn suggest_name(&mut self, tx: &mut Tx) {
        let Some(dialog) = &mut self.dialog else { return };
        dialog.request.current_file = None;
        let name = dialog.request.current_name.clone();
        self.set_name(&name, stem(&name), tx);
    }

    /// Puts an existing file's name in the field.
    fn use_name(&mut self, name: &OsStr, tx: &mut Tx) {
        let shown = display_name(name);
        self.set_name(&shown, stem(&shown), tx);
        // The field can't show every name, so what it shows stands for this one, wherever the cursor goes.
        if let Some(dialog) = &mut self.dialog {
            dialog.request.current_file = Some(self.current.path.join(name));
        }
        self.focus_name(false, tx);
    }

    fn focus_name(&mut self, select: bool, tx: &mut Tx) {
        let Some(name) = self.name() else { return };
        tx.instant();
        name.focused = true;
        if select && name.range().0 == name.range().1 {
            name.set_selection(0, name.text.len());
        }
        tx.focus(NAME, false);
        if let Some(dialog) = &mut self.dialog {
            dialog.naming = true;
        }
    }

    /// Keys go to the files again, or to the prompt that opens.
    pub(crate) fn leave_name(&mut self, tx: &mut Tx) {
        let Some(dialog) = self.dialog.as_mut().filter(|d| d.naming) else { return };
        dialog.naming = false;
        if let Some(name) = &mut dialog.name {
            name.focused = false;
            name.set_caret(name.focus);
        }
        tx.instant();
        tx.blur();
    }

    pub(crate) fn name_pressed(&mut self) {
        if let Some(dialog) = &mut self.dialog {
            dialog.naming = true;
        }
    }

    pub(crate) fn name_focus_changed(&mut self, focused: bool, tx: &mut Tx) {
        if focused && !self.naming() {
            // Rune gives the focus back when a prompt closes; the keys belong to the files then.
            tx.blur();
        } else if !focused && self.naming() {
            // A click on a row or a button leaves the keys where they were, as in Qt.
            tx.focus(NAME, false);
        }
    }

    /// What a dialog does with a key before the window sees it. True if it took it.
    pub(crate) fn dialog_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(dialog) = &self.dialog else { return false };
        if dialog.reply.is_none() {
            // Answered: the window is about to go.
            return true;
        }
        if self.prompt.is_some() {
            return false;
        }
        if dialog.list.is_some() {
            self.list_key(event, tx);
            return true;
        }
        let plain_tab = event.key == Key::Tab && !event.mods.ctrl && !event.mods.alt;
        if plain_tab && !dialog.naming && dialog.name.is_some() && self.typed_ahead.is_empty() && !self.keys_wait(tx.clock()) {
            self.focus_name(true, tx);
            return true;
        }
        false
    }

    /// A key typed before the field had the focus, or held back until now.
    pub(crate) fn key_for_name(&mut self, event: &KeyEvent, tx: &mut Tx) {
        if self.name_key(event, tx) {
            return;
        }
        let Some(name) = self.name() else { return };
        let outcome = name.key(event, None);
        if let Some(text) = outcome.copy.filter(|text| !text.is_empty()) {
            tx.copy(text);
        }
        tx.instant();
    }

    /// What a key does before the name field sees it. False leaves it to the field.
    pub(crate) fn name_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.menu.open.is_some() {
            self.menu_key(event, tx);
            return true;
        }
        if self.prompt.is_some() {
            self.key_for_prompt(event, tx);
            return true;
        }
        if !self.naming() {
            return self.dialog_key(event, tx) || self.window_key(event, tx);
        }
        if self.dialog_key(event, tx) {
            return true;
        }
        if event.key == Key::Escape {
            self.typed_ahead.clear();
        }
        if !self.typed_ahead.is_empty() {
            if self.keys_wait(tx.clock()) {
                self.typed_ahead.push(event.clone());
                return true;
            }
            self.replay_keys(tx);
            return self.name_key(event, tx);
        }
        match &event.key {
            Key::Tab => self.leave_name(tx),
            Key::Escape => self.cancel_dialog(tx),
            Key::Enter => self.accept(false, tx),
            Key::Up => self.move_cursor(-1, tx),
            Key::Down => self.move_cursor(1, tx),
            _ if is_for_the_window(event) => {
                self.window_key(event, tx);
            }
            // Qt's line edit types the letter, Alt or not.
            Key::Text(text) if event.mods.alt && !event.mods.ctrl => {
                tx.instant();
                if let Some(name) = self.name() {
                    name.insert(text);
                }
            }
            _ => {
                tx.instant();
                return self.name().is_some_and(|name| Prompt::edit_key(name, event, tx));
            }
        }
        true
    }
}

/// The part of a name before its extension.
fn stem(name: &str) -> std::ops::Range<usize> {
    0..name.rfind('.').filter(|&dot| dot > 0).unwrap_or(name.len())
}

/// Keys that Qt's line edit has no use for, which then reach the window behind it.
pub(crate) fn is_for_the_window(event: &KeyEvent) -> bool {
    let (ctrl, alt, shift) = (event.mods.ctrl, event.mods.alt, event.mods.shift);
    let letter = match &event.key {
        Key::Command(c) => Some(*c),
        Key::Text(text) if ctrl => text.chars().next(),
        _ => None,
    };
    match (&event.key, letter.map(|c| c.to_ascii_lowercase())) {
        (_, Some('a' | 'c' | 'v' | 'x' | 'z')) => alt,
        (_, Some('e' | 'k' | 'u' | 'd')) => alt || shift,
        (_, Some(_)) | (Key::Function(_) | Key::PageUp | Key::PageDown, _) => true,
        (Key::Insert, _) => alt || ctrl == shift,
        (Key::Left | Key::Right | Key::Home | Key::End | Key::Backspace | Key::Delete, _) => alt,
        _ => false,
    }
}
