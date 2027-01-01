//! Keys. Qt source: keyPressEvent, handleEscape and runFromKeys in mainwindow.cpp.

use rune::{Key as RuneKey, KeyEvent, Tx, WakeKey};
use scout_core::clipboard::ClipboardFiles;
use scout_core::commands::{self, CommandId as Id, find};
use scout_core::keymap::{self, Key, KeyPress, KeyResult};

use crate::dialog;
use crate::prompt::Style;
use crate::search::Search;
use crate::window::Scout;

/// Keys typed right after changing folders wait for the listing, so that they act on the right file.
/// After this many seconds they run anyway, to get away from a folder that never answers.
pub(crate) const PATIENCE: f64 = 1.0;
const WAITED: WakeKey = WakeKey::new(3);

/// The key binding token for a key event, such as "j", "<C-d>" or "<S-Tab>".
pub fn token(event: &KeyEvent) -> Option<String> {
    let command;
    let function;
    let key = match &event.key {
        RuneKey::Text(text) if text == " " => Key::Named("Space"),
        RuneKey::Text(text) => Key::Text(text),
        RuneKey::Command(c) => {
            command = c.to_string();
            if *c == ' ' { Key::Named("Space") } else { Key::Text(&command) }
        }
        RuneKey::Function(n) => {
            function = format!("F{n}");
            Key::Named(&function)
        }
        RuneKey::Enter => Key::Named("CR"),
        RuneKey::Backspace => Key::Named("BS"),
        RuneKey::Delete => Key::Named("Del"),
        RuneKey::Left => Key::Named("Left"),
        RuneKey::Right => Key::Named("Right"),
        RuneKey::Up => Key::Named("Up"),
        RuneKey::Down => Key::Named("Down"),
        RuneKey::Home => Key::Named("Home"),
        RuneKey::End => Key::Named("End"),
        RuneKey::PageUp => Key::Named("PageUp"),
        RuneKey::PageDown => Key::Named("PageDown"),
        RuneKey::Insert => Key::Named("Insert"),
        RuneKey::Escape => Key::Named("Esc"),
        RuneKey::Tab => Key::Named("Tab"),
        _ => return None,
    };
    let mods = event.mods;
    // Rune gives the character as typed even with Alt held; the token wants it lowercase then.
    let lowercase;
    let key = match key {
        Key::Text(text) if mods.ctrl || mods.alt => {
            lowercase = text.to_lowercase();
            Key::Text(&lowercase)
        }
        key => key,
    };
    keymap::token_for(&KeyPress { key, shift: mods.shift, ctrl: mods.ctrl, alt: mods.alt })
}

/// Whether this command line does nothing but set the cursor.
fn only_moves(line: &str) -> bool {
    let id = find(line).map(|command| command.id);
    matches!(id, Some(Id::Top | Id::Bottom | Id::HalfPageDown | Id::HalfPageUp | Id::PageDown | Id::PageUp))
}

impl Scout {
    /// Leaves a key alone that the system repeats, unless it moves, scrolls, marks or types. A release can reach the
    /// window late, and one tap then comes as several. True if it did.
    pub(crate) fn ignore_repeat(&self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let ignored = tx.key_repeat() && !self.runs_while_held(event);
        if ignored {
            tx.live_only();
        }
        ignored
    }

    fn runs_while_held(&self, event: &KeyEvent) -> bool {
        let space = matches!(&event.key, RuneKey::Text(text) if text == " ");
        if matches!(event.key, RuneKey::Enter | RuneKey::Escape) {
            return false;
        }
        if self.menu.open.is_some() || self.dialog.as_ref().is_some_and(|d| d.list.is_some()) {
            return !space;
        }
        if let Some(prompt) = &self.prompt {
            // Backspace closes an empty one, and would go on to leave the folder.
            return prompt.style() != Style::Confirm && !(event.key == RuneKey::Backspace && prompt.edit.text.is_empty());
        }
        if self.naming() && !dialog::is_for_the_window(event) {
            return event.key != RuneKey::Tab;
        }
        let Some(token) = token(event) else { return false };
        if self.overlays.open.is_some() {
            return !matches!(token.as_str(), "q" | "w" | "x" | "c");
        }
        self.keys.alone(&token).is_some_and(|binding| match binding.command.as_str() {
            // A move that isn't applied yet may lead to a file.
            "enter" => {
                let settled = self.pending_moves.is_none() && self.typed_ahead.is_empty();
                settled && self.current.at_cursor().is_some_and(|entry| entry.is_dir)
            }
            command => commands::runs_while_held(command),
        })
    }

    pub(crate) fn on_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.ignore_repeat(event, tx) {
            return true;
        }
        if self.menu.open.is_some() {
            self.menu_key(event, tx);
            return true;
        }
        // File dialogs
        if self.dialog_key(event, tx) {
            return true;
        }
        if self.naming() {
            // With the focus there, the field had no use for the key.
            if !tx.text_focused() {
                self.key_for_name(event, tx);
            }
            return true;
        }
        if self.prompt.is_some() {
            // With the focus there, the field had no use for the key.
            if !tx.text_focused() {
                self.key_for_prompt(event, tx);
            }
            return true;
        }
        self.window_key(event, tx)
    }

    /// A key that neither a prompt nor a dialog's name field took.
    pub(crate) fn window_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if event.key == RuneKey::Escape {
            // It calls off what still waits, and needs no listing itself.
            self.typed_ahead.clear();
        } else if self.keys_wait(tx.clock()) {
            self.typed_ahead.push(event.clone());
            tx.wake_at_key(WAITED, self.keys_wait_until());
            return true;
        }
        self.overlays.running_together = !self.typed_ahead.is_empty();
        self.replay_keys(tx);
        let taken = self.handle_key(event, tx);
        self.overlays.running_together = false;
        taken
    }

    pub(crate) fn keys_wait(&self, now: f64) -> bool {
        now < self.keys_wait_until()
    }

    fn keys_wait_until(&self) -> f64 {
        let listing = (!self.current.loaded).then_some(self.listing_since);
        listing.into_iter().chain(self.files.reading_since()).fold(f64::NEG_INFINITY, f64::max) + PATIENCE
    }

    /// Runs the keys that have waited long enough. True if there were any.
    pub(crate) fn poll_keys(&mut self, now: f64, tx: &mut Tx) -> bool {
        let late = self.prompt.is_none() && self.menu.open.is_none() && !self.typed_ahead.is_empty() && !self.keys_wait(now);
        if late {
            self.replay_keys(tx);
        }
        late
    }

    /// Runs the keys that waited for the listing. One that changes folders makes the rest wait again.
    pub(crate) fn replay_keys(&mut self, tx: &mut Tx) {
        let outer = std::mem::replace(&mut self.overlays.running_together, true);
        let mut waiting = std::mem::take(&mut self.typed_ahead).into_iter();
        for event in waiting.by_ref() {
            if self.naming() {
                self.key_for_name(&event, tx);
            } else if !self.dialog_key(&event, tx) {
                self.handle_key(&event, tx);
            }
            if self.keys_wait(tx.clock()) && self.prompt.is_none() && !self.naming() {
                break;
            }
        }
        self.typed_ahead.extend(waiting);
        self.overlays.running_together = outer;
    }

    /// Skips building the view after a key that changed nothing in it.
    fn keep_view(&self, tx: &mut Tx) {
        if !self.overlays.running_together {
            tx.live_only();
        }
    }

    pub(crate) fn handle_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.menu.open.is_some() {
            self.menu_key(event, tx);
            return true;
        }
        if self.prompt.is_some() {
            self.key_for_prompt(event, tx);
            return true;
        }
        if self.overlays.open.is_none() && self.opens_menu(event) {
            self.open_menu_at_cursor(tx);
            return true;
        }
        let Some(token) = token(event) else { return false };
        if let Some(overlay) = self.overlays.open {
            if !self.handle_overlay_key(overlay, &token, tx) {
                self.keep_view(tx);
            }
            return true;
        }
        if token == "<Esc>" {
            self.settle(tx);
            if self.keys.is_pending() {
                self.cancel_pending_keys(tx);
            } else if self.overlays.failure.take().is_some() {
                tx.instant();
            } else if !self.escape(tx) {
                self.cancel_dialog(tx);
            }
            return true;
        }
        let waited = self.keys.is_pending();
        let result = self.keys.feed(&token);
        self.run_keys(result, waited, tx);
        true
    }

    /// Runs a binding that waited for a longer one.
    pub(crate) fn flush_keys(&mut self, tx: &mut Tx) {
        let result = self.keys.flush();
        self.run_keys(result, true, tx);
    }

    /// `waited`: the status bar shows keys or a count typed before.
    fn run_keys(&mut self, result: KeyResult, waited: bool, tx: &mut Tx) {
        if result == KeyResult::Pending {
            return self.await_more_keys(tx);
        }
        self.overlays.ambiguity_timer.stop(tx);
        self.hide_which_key(tx);
        tx.instant();
        match result {
            KeyResult::Command { command, count, keys } => {
                self.trigger = keymap::display(&keys);
                let moves = match command.as_str() {
                    "down" => 1,
                    "up" => -1,
                    _ => 0,
                };
                if moves != 0 {
                    self.move_cursor(moves * i64::from(count.unwrap_or(1)), tx);
                    if !waited {
                        self.keep_view(tx);
                    }
                } else {
                    let before = self.place();
                    self.settle(tx);
                    self.run_line(&command, count, tx);
                    if !waited && only_moves(&command) && self.place() == before {
                        self.keep_view(tx);
                    }
                }
                self.trigger.clear();
            }
            KeyResult::None if !waited => self.keep_view(tx),
            KeyResult::Pending | KeyResult::None => {}
        }
    }

    /// Clears one thing at a time. False when nothing was left to clear.
    fn escape(&mut self, tx: &mut Tx) -> bool {
        if self.is_visual() {
            self.end_visual(tx);
        } else if !self.current.filter().is_empty() {
            self.current.set_filter("");
            self.rearrange(tx);
            self.info("filter cleared", tx);
        } else if !self.marks.is_empty() {
            self.marks.clear();
        } else if !self.search.text.is_empty() {
            self.search = Search::default();
        } else if !self.files.register.paths.is_empty() {
            self.files.register = ClipboardFiles::default();
            self.info("clipboard selection dropped", tx);
        } else if self.shelf.is_open() {
            self.toggle_properties(tx);
        } else {
            return false;
        }
        true
    }
}
