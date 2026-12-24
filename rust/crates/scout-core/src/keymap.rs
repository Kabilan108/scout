//! Vim-style multi-key bindings with a count prefix ("5j"). Owner: C3. Qt source: keymap.cpp.

use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Binding {
    /// Normalized tokens: ["g", "g"] or ["<C-d>"].
    pub keys: Vec<String>,
    /// A command line such as "cd ~/Downloads".
    pub command: String,
    pub description: String,
    pub from_config: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Continuation {
    pub key: String,
    /// Description, command, or "+N more" for a prefix.
    pub label: String,
    pub is_prefix: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyResult {
    None,
    Pending,
    /// `count` is `None` when none was typed. `keys` is the sequence that ran it.
    Command {
        command: String,
        count: Option<u32>,
        keys: Vec<String>,
    },
}

/// A key press, free of any toolkit. `key` is the text typed ("a", "G", "é") or a name: "Down", "CR",
/// "Esc", "Tab", "BS", "Del", "Space", "PageUp", "F2".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyPress<'a> {
    pub key: &'a str,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

#[derive(Clone, Debug, Default)]
pub struct KeyMap {
    #[expect(dead_code, reason = "C3 implements the map")]
    bindings: BTreeMap<Vec<String>, Binding>,
}

impl KeyMap {
    pub fn bind(
        &mut self,
        _sequence: &str,
        _command: &str,
        _description: &str,
        _from_config: bool,
    ) {
        todo!("C3")
    }
    /// Changes the description of every binding that runs `command`.
    pub fn describe(&mut self, _command: &str, _description: &str) {
        todo!("C3")
    }
    pub fn unbind(&mut self, _sequence: &str) {
        todo!("C3")
    }
    pub fn feed(&mut self, _token: &str) -> KeyResult {
        todo!("C3")
    }
    /// Runs an exact binding that was held back because longer ones share its prefix.
    pub fn flush(&mut self) -> KeyResult {
        todo!("C3")
    }
    pub fn reset(&mut self) {
        todo!("C3")
    }
    /// Keys or a count are waiting.
    pub fn is_pending(&self) -> bool {
        todo!("C3")
    }
    pub fn pending_keys(&self) -> &[String] {
        todo!("C3")
    }
    pub fn has_ambiguous_exact(&self) -> bool {
        todo!("C3")
    }
    pub fn pending_display(&self) -> String {
        todo!("C3")
    }
    pub fn continuations(&self) -> Vec<Continuation> {
        todo!("C3")
    }
    /// In the same order as golden/bindings.json.
    pub fn bindings(&self) -> impl Iterator<Item = &Binding> {
        std::iter::empty()
    }
    pub fn binding(&self, _sequence: &str) -> Option<&Binding> {
        todo!("C3")
    }
    /// Every key bound to `command`, for the palette.
    pub fn keys_for(&self, _command: &str) -> String {
        todo!("C3")
    }
}

pub fn parse_sequence(_sequence: &str) -> Vec<String> {
    todo!("C3")
}
/// False for names no key press produces, such as `<Foo>` or `<F99>`.
pub fn is_valid_token(_token: &str) -> bool {
    todo!("C3")
}
pub fn token_for(_press: &KeyPress<'_>) -> Option<String> {
    todo!("C3")
}
pub fn display(_keys: &[String]) -> String {
    todo!("C3")
}
