//! Keys. Qt source: keyPressEvent, handleEscape and runFromKeys in mainwindow.cpp.

use rune::{Key as RuneKey, KeyEvent, Tx};
use scout_core::keymap::{self, Key, KeyPress, KeyResult};

use crate::window::Scout;

/// Keys typed right after changing folders wait for the listing, so that they act on the right file.
/// After this many seconds they run anyway, to get away from a folder that never answers.
const PATIENCE: f64 = 1.0;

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
        self.drag_is_over();
        if self.menu.open.is_some() {
            self.menu_key(event, tx);
            return true;
        }
        if self.prompt.is_some() {
            self.key_for_prompt(event, tx);
            return true;
        }
        if !self.current.loaded && tx.clock() - self.listing_since < PATIENCE {
            self.typed_ahead.push(event.clone());
            return true;
        }
        self.replay_keys(tx);
        self.handle_key(event, tx)
    }

    /// Runs the keys that waited for the listing. One that changes folders makes the rest wait again.
    pub(crate) fn replay_keys(&mut self, tx: &mut Tx) {
        let mut waiting = std::mem::take(&mut self.typed_ahead).into_iter();
        for event in waiting.by_ref() {
            self.handle_key(&event, tx);
            if !self.current.loaded && self.prompt.is_none() {
                break;
            }
        }
        self.typed_ahead.extend(waiting);
    }

    fn handle_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.menu.open.is_some() {
            self.menu_key(event, tx);
            return true;
        }
        if self.prompt.is_some() {
            self.key_for_prompt(event, tx);
            return true;
        }
        if self.opens_menu(event) {
            self.open_menu_at_cursor(tx);
            return true;
        }
        let Some(token) = token(event) else { return false };
        if token == "<Esc>" {
            self.settle(tx);
            if self.keys.is_pending() {
                self.keys.reset();
            } else {
                self.escape(tx);
            }
            return true;
        }
        match self.keys.feed(&token) {
            KeyResult::Command { command, count, keys } => {
                self.trigger = keymap::display(&keys);
                let moves = match command.as_str() {
                    "down" => 1,
                    "up" => -1,
                    _ => 0,
                };
                if moves != 0 {
                    self.move_cursor(moves * i64::from(count.unwrap_or(1)), tx);
                    if count.is_none() {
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
        true
    }

    /// Clears one thing at a time. False when nothing was left to clear.
    fn escape(&mut self, tx: &mut Tx) -> bool {
        if !self.current.filter().is_empty() {
            self.current.set_filter("");
            self.rearrange(tx);
            self.info("filter cleared", tx);
        } else if !self.marks.is_empty() {
            self.marks.clear();
        } else {
            return false;
        }
        true
    }
}
