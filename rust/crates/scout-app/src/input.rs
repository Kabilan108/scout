//! Keys. Qt source: keyPressEvent, handleEscape and runFromKeys in mainwindow.cpp.

use rune::{Key as RuneKey, KeyEvent, Tx};
use scout_core::clipboard::ClipboardFiles;
use scout_core::keymap::{self, Key, KeyPress, KeyResult};

use crate::search::Search;
use crate::window::Scout;

/// Keys typed right after changing folders wait for the listing, so that they act on the right file.
/// After this many seconds they run anyway, to get away from a folder that never answers.
pub(crate) const PATIENCE: f64 = 1.0;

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

impl Scout {
    pub(crate) fn on_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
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
        if self.keys_wait(tx.clock()) {
            self.typed_ahead.push(event.clone());
            return true;
        }
        self.replay_keys(tx);
        self.handle_key(event, tx)
    }

    pub(crate) fn keys_wait(&self, now: f64) -> bool {
        self.files.is_reading(now) || !self.current.loaded && now - self.listing_since < PATIENCE
    }

    /// Runs the keys that waited for the listing. One that changes folders makes the rest wait again.
    pub(crate) fn replay_keys(&mut self, tx: &mut Tx) {
        let mut waiting = std::mem::take(&mut self.typed_ahead).into_iter();
        for event in waiting.by_ref() {
            if self.naming() {
                self.key_for_name(&event, tx);
            } else if !self.dialog_key(&event, tx) {
                self.handle_key(&event, tx);
            }
            if (!self.current.loaded || self.files.is_reading(tx.clock())) && self.prompt.is_none() && !self.naming() {
                break;
            }
        }
        self.typed_ahead.extend(waiting);
    }

    fn handle_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.prompt.is_some() {
            self.key_for_prompt(event, tx);
            return true;
        }
        let Some(token) = token(event) else { return false };
        if let Some(overlay) = self.overlays.open {
            self.handle_overlay_key(overlay, &token, tx);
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
        let result = self.keys.feed(&token);
        self.run_keys(result, tx);
        true
    }

    /// Runs a binding that waited for a longer one.
    pub(crate) fn flush_keys(&mut self, tx: &mut Tx) {
        let result = self.keys.flush();
        self.run_keys(result, tx);
    }

    fn run_keys(&mut self, result: KeyResult, tx: &mut Tx) {
        if result == KeyResult::Pending {
            return self.await_more_keys(tx);
        }
        self.overlays.ambiguity_timer.stop(tx);
        self.hide_which_key(tx);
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
                    // Keys that waited are still in the status bar.
                    if count.is_none() && keys.len() == 1 {
                        tx.live_only();
                    }
                } else {
                    self.settle(tx);
                    self.run_line(&command, count, tx);
                }
                self.trigger.clear();
            }
            KeyResult::Pending | KeyResult::None => {}
        }
    }

    /// Clears one thing at a time. False when nothing was left to clear.
    fn escape(&mut self, tx: &mut Tx) -> bool {
        if !self.current.filter().is_empty() {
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
        } else {
            return false;
        }
        true
    }
}
