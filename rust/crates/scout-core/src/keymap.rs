//! Vim-style multi-key bindings with a count prefix ("5j"). Qt source: keymap.cpp.

use std::collections::{BTreeMap, HashMap};
use std::ops::{Bound, RangeInclusive};

use crate::commands;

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

/// What a key press stands for. The toolkit knows which it is, and the characters alone can't tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key<'a> {
    /// The text typed, such as "a", "G" or "é". An input method may give several characters at once.
    Text(&'a str),
    /// "Down", "CR", "Esc", "Tab", "BS", "Del", "Insert", "Space", "PageUp", "F2". Names that no binding can
    /// use, such as "Super_L", are fine and do nothing.
    Named(&'a str),
}

/// A key press, free of any toolkit. With ctrl or alt, a letter is lowercase and `shift` tells the rest; without
/// them the text is what was typed and `shift` is ignored ("G", ":").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyPress<'a> {
    pub key: Key<'a>,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// What the first key of the default sequences is about, for the which-key popup and the key map.
pub const FAMILIES: &[(&str, &str)] =
    &[("g", "go"), ("y", "copy"), ("d", "cut/remove"), ("p", "paste"), ("s", "sort"), ("z", "view"), ("u", "undo/unmark")];

const MAX_COUNT: u32 = 99_999;

#[derive(Clone, Debug, Default)]
pub struct KeyMap {
    bindings: BTreeMap<Vec<String>, Binding>,
    pending: Vec<String>,
    count: u32,
}

impl KeyMap {
    pub fn bind(&mut self, sequence: &str, command: &str, description: &str, from_config: bool) {
        let keys = parse_sequence(sequence);
        if keys.is_empty() {
            return;
        }
        let binding =
            Binding { keys: keys.clone(), command: command.to_owned(), description: description.to_owned(), from_config };
        self.bindings.insert(keys, binding);
    }
    /// Changes the description of every binding that runs `command`.
    pub fn describe(&mut self, command: &str, description: &str) {
        for binding in self.bindings.values_mut().filter(|b| b.command == command) {
            binding.description = description.to_owned();
        }
    }
    pub fn unbind(&mut self, sequence: &str) {
        self.bindings.remove(&parse_sequence(sequence));
    }
    pub fn feed(&mut self, token: &str) -> KeyResult {
        let token = normalize_token(token);
        if token.is_empty() {
            return KeyResult::Pending;
        }
        if self.pending.is_empty()
            && let Some(digit) = single_char(&token).and_then(digit_value)
            && (self.count > 0 || token != "0")
            && !self.bindings.contains_key(std::slice::from_ref(&token))
            && !self.has_longer(std::slice::from_ref(&token))
        {
            self.count = (self.count * 10 + digit).min(MAX_COUNT);
            return KeyResult::Pending;
        }
        self.pending.push(token);
        if self.has_longer(&self.pending) {
            return KeyResult::Pending;
        }
        self.flush()
    }
    /// Runs an exact binding that was held back because longer ones share its prefix.
    pub fn flush(&mut self) -> KeyResult {
        let keys = std::mem::take(&mut self.pending);
        let count = std::mem::take(&mut self.count);
        match self.bindings.get(&keys) {
            Some(hit) => KeyResult::Command { command: hit.command.clone(), count: (count > 0).then_some(count), keys },
            None => KeyResult::None,
        }
    }
    pub fn reset(&mut self) {
        self.pending.clear();
        self.count = 0;
    }
    /// Keys or a count are waiting.
    pub fn is_pending(&self) -> bool {
        !self.pending.is_empty() || self.count > 0
    }
    /// What a key runs by itself: nothing was typed before it, and no longer sequence starts with it.
    pub fn alone(&self, token: &str) -> Option<&Binding> {
        let keys = [normalize_token(token)];
        if self.is_pending() || self.has_longer(&keys) {
            return None;
        }
        self.bindings.get(keys.as_slice())
    }
    pub fn pending_keys(&self) -> &[String] {
        &self.pending
    }
    pub fn has_ambiguous_exact(&self) -> bool {
        self.bindings.contains_key(&self.pending) && self.has_longer(&self.pending)
    }
    pub fn pending_display(&self) -> String {
        let count = if self.count > 0 { self.count.to_string() } else { String::new() };
        count + &display(&self.pending)
    }
    pub fn continuations(&self) -> Vec<Continuation> {
        let depth = self.pending.len();
        let mut exact = BTreeMap::new();
        let mut longer: BTreeMap<&str, usize> = BTreeMap::new();
        for b in self.bindings.values().filter(|b| b.keys.len() > depth && b.keys.starts_with(&self.pending)) {
            let key = b.keys[depth].as_str();
            if b.keys.len() == depth + 1 {
                exact.insert(key, if b.description.is_empty() { &b.command } else { &b.description });
            } else {
                *longer.entry(key).or_default() += 1;
            }
        }
        let prefixes = longer.iter().filter(|(key, _)| !exact.contains_key(*key));
        let mut out: Vec<Continuation> = prefixes
            .map(|(key, n)| Continuation { key: (*key).to_owned(), label: format!("+{n} more"), is_prefix: true })
            .collect();
        out.extend(exact.iter().map(|(key, label)| Continuation {
            key: (*key).to_owned(),
            label: (*label).clone(),
            is_prefix: false,
        }));
        out.sort_by_cached_key(|c| {
            let letter = is_letter(&c.key);
            (!letter, if letter { c.key.to_lowercase() } else { String::new() }, c.key.clone())
        });
        out
    }
    /// In the same order as golden/bindings.json.
    pub fn bindings(&self) -> impl Iterator<Item = &Binding> {
        self.bindings.values()
    }
    pub fn binding(&self, sequence: &str) -> Option<&Binding> {
        self.bindings.get(&parse_sequence(sequence))
    }
    /// The shortest binding of `command`, displayed; empty without one. golden/shortest_keys.json
    pub fn keys_for(&self, command: &str) -> String {
        let shown = self.bindings.values().filter(|b| b.command == command).map(|b| display(&b.keys));
        shown.min_by_key(|keys| keys.chars().count()).unwrap_or_default()
    }

    /// Sequences that extend `keys` sort right after it.
    fn has_longer(&self, keys: &[String]) -> bool {
        let mut after = self.bindings.range::<[String], _>((Bound::Excluded(keys), Bound::Unbounded));
        after.next().is_some_and(|(next, _)| next.starts_with(keys))
    }
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    chars.next().filter(|_| chars.next().is_none())
}

fn is_letter(key: &str) -> bool {
    single_char(key).is_some_and(char::is_alphabetic)
}

/// Counts work on keyboard layouts that type other digits, such as Arabic or Devanagari.
fn digit_value(c: char) -> Option<u32> {
    const ZEROS: [u32; 37] = [
        0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66, 0xde6, 0xe50, 0xed0, 0xf20,
        0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90, 0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900,
        0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10,
    ];
    ZEROS.iter().find_map(|zero| u32::from(c).checked_sub(*zero).filter(|digit| *digit < 10))
}

/// Bindings in the order the palette and key map list them: letters first ("h" before "-" before "<Left>"),
/// then arrows, then the rest; short before long.
pub fn sorted_for_display(keys: &KeyMap) -> Vec<&Binding> {
    let mut bindings: Vec<&Binding> = keys.bindings().collect();
    bindings.sort_by_cached_key(|b| {
        let rank = if b.keys.iter().all(|k| single_char(k).is_some()) {
            if is_letter(&b.keys[0]) { 0 } else { 1 }
        } else if matches!(b.keys.as_slice(), [k] if ["<Up>", "<Down>", "<Left>", "<Right>"].contains(&k.as_str())) {
            2
        } else {
            3
        };
        (rank, display(&b.keys).chars().count())
    });
    bindings
}

/// "Ctrl-Enter", "↓". Qt source: card::keyLabel in overlays.cpp.
pub fn key_label(keys: &[String]) -> String {
    let mut out = String::new();
    let mut last_named = false;
    for key in keys {
        let label = token_label(key);
        let named = label.chars().count() > 1;
        if !out.is_empty() && (named || last_named) {
            out.push(' ');
        }
        out.push_str(&label);
        last_named = named;
    }
    out
}

fn token_label(token: &str) -> String {
    let Some(inner) = token.strip_prefix('<').and_then(|t| t.strip_suffix('>')).filter(|t| !t.is_empty()) else {
        return token.to_owned();
    };
    let mut parts: Vec<&str> = inner.split('-').collect();
    // "<C-->" splits into an empty key; put the dash back.
    if parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
        parts.pop();
        parts.push("-");
    }
    let key = parts.pop().unwrap_or_default();
    let mut shown: Vec<&str> = parts
        .into_iter()
        .map(|modifier| match modifier {
            "C" => "Ctrl",
            "A" => "Alt",
            "S" => "Shift",
            other => other,
        })
        .collect();
    shown.push(match key {
        "CR" => "Enter",
        "BS" => "Backspace",
        "Up" => "↑",
        "Down" => "↓",
        "Left" => "←",
        "Right" => "→",
        "PageUp" => "PgUp",
        "PageDown" => "PgDn",
        other => other,
    });
    shown.join("-")
}

/// One group of the key map sheet, with runs such as Alt-1…Alt-9 joined. Qt source: showKeyMap in mainwindow.cpp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetGroup {
    pub title: String,
    pub rows: Vec<SheetRow>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetRow {
    pub key_labels: Vec<String>,
    pub description: String,
    /// At least one of the keys comes from scout.conf.
    pub from_config: bool,
}

const TABS: &str = "Tabs";
const SHEET: &[(&str, &[&str])] = &[
    (
        "Move",
        &[
            "down",
            "up",
            "leave",
            "enter",
            "top",
            "bottom",
            "half-page-down",
            "half-page-up",
            "page-down",
            "page-up",
            "preview-down",
            "preview-up",
        ],
    ),
    ("Go", &["back", "forward", "cd"]),
    ("Select", &["toggle-mark", "visual", "mark-all", "invert-marks", "unmark-all"]),
    ("Copy & move", &["copy", "cut", "paste", "paste-link", "copy-path", "copy-name", "copy-dir"]),
    ("Remove & undo", &["trash", "delete", "undo", "restore", "empty-trash"]),
    (
        "Open & change",
        &[
            "open",
            "open-with",
            "terminal",
            "new-window",
            "rename",
            "bulk-rename",
            "create",
            "create-folder",
            "mkdir",
            "touch",
            "run-action",
        ],
    ),
    ("Find", &["command", "help", "find", "search", "search-back", "search-next", "search-prev", "filter"]),
    (
        "View",
        &["toggle-hidden", "toggle-preview", "sort", "properties", "tasks", "keymap", "zoom-in", "zoom-out", "reload", "set"],
    ),
    (TABS, &["new-tab", "next-tab", "prev-tab", "tab", "close-tab", "reopen-tab", "quit"]),
    ("Other", &[]),
];

/// Bindings fall into groups by the command they run, so remapped keys land where they belong.
pub fn sheet(keys: &KeyMap) -> Vec<SheetGroup> {
    struct Line {
        words: Vec<String>,
        /// Group and place in it.
        place: (usize, usize),
        row: SheetRow,
    }
    let mut lines: Vec<Line> = Vec::new();
    let mut by_command: HashMap<&str, usize> = HashMap::new();
    for b in sorted_for_display(keys) {
        let index = *by_command.entry(&b.command).or_insert_with(|| {
            let words = commands::split(&b.command);
            let name = words.first().map_or("", String::as_str);
            let place = SHEET
                .iter()
                .enumerate()
                .find_map(|(group, (_, names))| Some((group, names.iter().position(|n| *n == name)?)))
                .unwrap_or((SHEET.len() - 1, 0));
            let description = match commands::find(name) {
                _ if !b.description.is_empty() => b.description.clone(),
                Some(command) => command.description.to_owned(),
                None => b.command.clone(),
            };
            lines.push(Line { words, place, row: SheetRow { key_labels: Vec::new(), description, from_config: false } });
            lines.len() - 1
        });
        lines[index].row.key_labels.push(key_label(&b.keys));
        lines[index].row.from_config |= b.from_config;
    }
    lines.sort_by_key(|line| line.place);

    let mut groups: Vec<SheetGroup> =
        SHEET.iter().map(|(title, _)| SheetGroup { title: (*title).to_owned(), rows: Vec::new() }).collect();
    let mut tabs: Vec<(u32, String, bool)> = Vec::new();
    for Line { words, place, mut row } in lines {
        match (words.as_slice(), row.key_labels.as_mut_slice()) {
            ([name, number], [label]) if name == "tab" && number.trim().parse::<i32>().is_ok_and(|n| n > 0) => {
                let number = number.trim().parse().unwrap_or_default();
                tabs.push((number, std::mem::take(label), row.from_config));
            }
            _ => groups[place.0].rows.push(row),
        }
    }
    tabs.sort();
    if let Some(group) = groups.iter_mut().find(|g| g.title == TABS) {
        group.rows.extend(tab_rows(&tabs));
    }
    groups.retain(|g| !g.rows.is_empty());
    groups
}

/// Only a run like Alt-1 … Alt-9, the same key with the number swapped, collapses into one row.
fn tab_rows(tabs: &[(u32, String, bool)]) -> Vec<SheetRow> {
    let pattern = |(number, label, _): &(u32, String, bool)| {
        let number = number.to_string();
        // Overlaps count, as in QString::count: "11" is in "111" twice.
        let count = label.char_indices().filter(|(i, _)| label[*i..].starts_with(&number)).count();
        (count == 1).then(|| label.replace(&number, "#"))
    };
    if let [first, .., last] = tabs
        && tabs.len() >= 3
        && pattern(first).is_some()
        && tabs.windows(2).all(|pair| pair[1].0 == pair[0].0 + 1 && pattern(&pair[1]) == pattern(first))
    {
        return vec![SheetRow {
            key_labels: vec![format!("{}…{}", first.1, last.1)],
            description: "Go to tab N".to_owned(),
            from_config: tabs.iter().any(|t| t.2),
        }];
    }
    let row = |(number, label, from_config): &(u32, String, bool)| SheetRow {
        key_labels: vec![label.clone()],
        description: format!("Go to tab {number}"),
        from_config: *from_config,
    };
    tabs.iter().map(row).collect()
}

pub fn parse_sequence(sequence: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut rest = sequence;
    while let Some(c) = rest.chars().next() {
        let named = if c == '<' { rest.find('>').filter(|close| *close > 1) } else { None };
        let (token, after) = rest.split_at(named.map_or(c.len_utf8(), |close| close + 1));
        tokens.push(normalize_token(token));
        rest = after;
    }
    tokens
}

/// One spelling for each key: `<c-enter>` is `<C-CR>`, `<S-x>` is `X`, `<C-D>` is `<C-S-d>`.
pub fn normalize_token(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    let ['<', inner @ .., '>'] = chars.as_slice() else { return token.to_owned() };
    if inner.is_empty() {
        return token.to_owned();
    }
    let mut inner = inner;
    let mut modifiers = Vec::new();
    while let [modifier, '-', rest @ ..] = inner
        && !rest.is_empty()
    {
        modifiers.push(match modifier.to_ascii_uppercase() {
            'M' => 'A',
            m @ ('C' | 'A' | 'S') => m,
            _ => break,
        });
        inner = rest;
    }
    let inner: String = inner.iter().collect();
    let mut key = match inner.to_lowercase().as_str() {
        "cr" | "enter" | "return" => "CR".to_owned(),
        "esc" | "escape" => "Esc".to_owned(),
        "space" => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "bs" | "backspace" => "BS".to_owned(),
        "del" | "delete" => "Del".to_owned(),
        "up" => "Up".to_owned(),
        "down" => "Down".to_owned(),
        "left" => "Left".to_owned(),
        "right" => "Right".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        "insert" => "Insert".to_owned(),
        "lt" => "<".to_owned(),
        _ => inner,
    };
    let single = single_char(&key);
    if modifiers == ['S'] && single.is_some() {
        return key.to_uppercase();
    }
    if modifiers.is_empty() {
        return if single.is_some() { key } else { format!("<{key}>") };
    }
    if single.is_some_and(char::is_uppercase) {
        key = key.to_lowercase();
        modifiers.push('S');
    }
    let has = |m| modifiers.contains(&m);
    with_modifiers(&key, has('C'), has('A'), has('S'))
}

fn with_modifiers(key: &str, ctrl: bool, alt: bool, shift: bool) -> String {
    let mut out = String::from("<");
    for (held, name) in [(ctrl, "C-"), (alt, "A-"), (shift, "S-")] {
        if held {
            out.push_str(name);
        }
    }
    out + key + ">"
}

const NAMED_KEYS: [&str; 15] =
    ["CR", "Esc", "Space", "Tab", "BS", "Del", "Up", "Down", "Left", "Right", "Home", "End", "PageUp", "PageDown", "Insert"];
const FUNCTION_KEYS: RangeInclusive<i32> = 1..=24;

/// False for names no key press produces, such as `<Foo>` or `<F99>`.
pub fn is_valid_token(token: &str) -> bool {
    if single_char(token).is_some() {
        return true;
    }
    let Some(mut key) = token.strip_prefix('<').and_then(|t| t.strip_suffix('>')) else { return false };
    while let Some(rest) = ["C-", "A-", "S-"].iter().find_map(|m| key.strip_prefix(m)).filter(|rest| !rest.is_empty()) {
        key = rest;
    }
    // As lenient about "<F+2>" and "<F 2>" as QString::toInt.
    let function_key = key.strip_prefix('F').and_then(|n| n.trim().parse().ok());
    single_char(key).is_some() || NAMED_KEYS.contains(&key) || function_key.is_some_and(|n| FUNCTION_KEYS.contains(&n))
}

/// `None` for keys that never start or continue a binding, such as Shift by itself.
pub fn token_for(press: &KeyPress<'_>) -> Option<String> {
    let KeyPress { key, shift, ctrl, alt } = *press;
    let text = match key {
        Key::Text(" ") => return Some(with_modifiers("Space", ctrl, alt, shift)),
        Key::Named(name) => {
            let real = NAMED_KEYS.contains(&name) || FUNCTION_KEYS.into_iter().any(|n| name == format!("F{n}"));
            return real.then(|| with_modifiers(name, ctrl, alt, shift));
        }
        Key::Text(text) => text,
    };
    text.chars().next().filter(|c| !c.is_control() && !c.is_whitespace())?;
    if !ctrl && !alt {
        return Some(text.to_owned());
    }
    let ascii = single_char(text).filter(char::is_ascii)?;
    Some(with_modifiers(&ascii.to_ascii_lowercase().to_string(), ctrl, alt, shift))
}

pub fn display(keys: &[String]) -> String {
    keys.iter().map(|k| if k == "<Space>" { "␣" } else { k }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn command(result: KeyResult) -> (String, Option<u32>) {
        match result {
            KeyResult::Command { command, count, .. } => (command, count),
            other => panic!("no command: {other:?}"),
        }
    }

    fn defaults() -> KeyMap {
        let mut keys = KeyMap::default();
        for (sequence, command, description) in commands::default_bindings(Path::new("/home/you/Downloads")) {
            keys.bind(&sequence, &command, &description, false);
        }
        keys
    }

    #[test]
    fn sequences_and_counts() {
        let mut km = KeyMap::default();
        km.bind("gg", "top", "", false);
        km.bind("gh", "cd ~", "Home", false);
        km.bind("j", "down", "", false);
        km.bind("<C-d>", "half-page-down", "", false);
        assert_eq!(km.feed("g"), KeyResult::Pending);
        let next = km.continuations();
        assert_eq!(next.len(), 2);
        assert_eq!((next[0].label.as_str(), next[1].label.as_str()), ("top", "Home"));
        assert_eq!(command(km.feed("g")).0, "top");
        km.feed("1");
        km.feed("2");
        assert_eq!(command(km.feed("j")), ("down".into(), Some(12)));
        assert_eq!(km.feed("x"), KeyResult::None);
        assert_eq!(command(km.feed("<c-d>")), ("half-page-down".into(), None));
        assert_eq!(normalize_token("<S-x>"), "X");
        assert_eq!(normalize_token("<a-enter>"), "<A-CR>");
        assert_eq!(normalize_token("<C-D>"), "<C-S-d>");
        assert_eq!(parse_sequence("d<Space>x"), ["d", "<Space>", "x"]);
    }

    #[test]
    fn counts_in_other_digits_and_a_ceiling() {
        let mut km = defaults();
        km.feed("١");
        km.feed("٢");
        assert_eq!(km.pending_display(), "12");
        assert_eq!(command(km.feed("j")).1, Some(12));
        for _ in 0..12 {
            km.feed("9");
        }
        assert_eq!(command(km.feed("j")).1, Some(99_999));
        km.feed("4");
        km.reset();
        assert!(!km.is_pending());
    }

    #[test]
    fn key_press_tokens() {
        use Key::{Named, Text};
        let token = |key, modifiers: &str| {
            let held = |m| modifiers.contains(m);
            token_for(&KeyPress { key, shift: held('S'), ctrl: held('C'), alt: held('A') })
        };
        for (key, modifiers, expected) in [
            (Text("d"), "C", "<C-d>"),
            (Text("G"), "S", "G"),
            (Named("CR"), "A", "<A-CR>"),
            (Named("Space"), "", "<Space>"),
            (Text(" "), "", "<Space>"),
            (Text(":"), "S", ":"),
            (Named("Tab"), "C", "<C-Tab>"),
            (Named("Tab"), "CS", "<C-S-Tab>"),
            (Named("Tab"), "S", "<S-Tab>"),
            (Text("3"), "A", "<A-3>"),
            (Text("d"), "CS", "<C-S-d>"),
            (Named("F2"), "S", "<S-F2>"),
            (Named("F24"), "", "<F24>"),
            (Text("é"), "", "é"),
            (Text("e\u{301}"), "", "e\u{301}"),
            (Text("<"), "", "<"),
            (Text("fi"), "", "fi"),
            (Text("Up"), "", "Up"),
        ] {
            assert_eq!(token(key, modifiers).as_deref(), Some(expected), "{modifiers} {key:?}");
        }
        for (key, modifiers) in [
            (Text(""), ""),
            (Text("\u{4}"), ""),
            (Text("é"), "C"),
            (Text("fi"), "C"),
            (Named(""), ""),
            (Named("Shift"), "S"),
            (Named("Super_L"), ""),
            (Named("Audio-Next"), ""),
            (Named("a"), ""),
            (Named("F 1"), ""),
            (Named("F+1"), ""),
            (Named("F01"), ""),
            (Named("F25"), ""),
        ] {
            assert_eq!(token(key, modifiers), None, "{modifiers} {key:?}");
        }
    }

    #[test]
    fn default_bindings_never_shadow_each_other() {
        let keys = defaults();
        let all: Vec<&Binding> = keys.bindings().collect();
        for a in &all {
            for b in &all {
                assert!(a.keys == b.keys || !b.keys.starts_with(&a.keys), "{:?} / {:?}", a.keys, b.keys);
            }
        }
        assert!(all.iter().all(|b| !b.from_config));
        assert!(crate::config::analyze("", &keys, Path::new("/home/you")).errors.is_empty());
    }

    #[test]
    fn tab_keys_collapse_only_when_the_number_shows_once() {
        let rows = |labels: [(u32, &str); 3]| tab_rows(&labels.map(|(n, label)| (n, label.to_owned(), false))).len();
        assert_eq!(rows([(12, "g12"), (13, "g13"), (14, "g14")]), 1);
        assert_eq!(rows([(11, "111"), (12, "121"), (13, "131")]), 3);
    }

    #[test]
    fn labels_are_readable() {
        for (sequence, label) in [
            ("<C-CR>", "Ctrl-Enter"),
            ("<C-->", "Ctrl--"),
            ("<Down>", "↓"),
            ("gg", "gg"),
            ("g<Down>x", "g↓x"),
            ("g<Space>x", "g Space x"),
            ("<A-Left>", "Alt-←"),
            ("<S-Del>", "Shift-Del"),
            ("<C-S-Tab>", "Ctrl-Shift-Tab"),
        ] {
            assert_eq!(key_label(&parse_sequence(sequence)), label);
        }
    }

    #[test]
    fn letters_then_symbols_then_arrows_come_first() {
        let keys = defaults();
        let leave: Vec<String> =
            sorted_for_display(&keys).iter().filter(|b| b.command == "leave").map(|b| display(&b.keys)).collect();
        assert_eq!(leave, ["h", "-", "<Left>", "<BS>"]);
    }

    fn tab_lines(keys: &KeyMap) -> Vec<String> {
        let rows = sheet(keys).into_iter().flat_map(|g| g.rows);
        rows.filter(|r| r.description.starts_with("Go to tab")).map(|r| r.key_labels.join(" ") + " " + &r.description).collect()
    }

    #[test]
    fn the_sheet_follows_the_bindings() {
        let mut keys = defaults();
        keys.bind("<C-y>", "copy", "copy", true);
        keys.unbind("yy");
        keys.bind("<A-q>", "leave", "leave", true);
        let groups = sheet(&keys);
        let titles: Vec<&str> = groups.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Move", "Go", "Select", "Copy & move", "Remove & undo", "Open & change", "Find", "View", "Tabs", "Other"]
        );
        let row = |description| groups.iter().flat_map(|g| &g.rows).find(|r| r.description == description).unwrap();
        assert_eq!(row("Copy to the clipboard").key_labels, ["Ctrl-c", "Ctrl-y"]);
        assert!(row("Copy to the clipboard").from_config && !row("Cut to the clipboard").from_config);
        assert_eq!(row("Go to the parent folder").key_labels, ["h", "-", "←", "Backspace", "Alt-q"]);
        assert_eq!(tab_lines(&keys), ["Alt-1…Alt-9 Go to tab N"]);

        keys.unbind("<A-5>");
        keys.bind("X", "tab 5", "tab 5", true);
        assert_eq!(tab_lines(&keys).len(), 9);
        assert!(tab_lines(&keys).contains(&"X Go to tab 5".to_owned()));
        assert!(!tab_lines(&keys).join(" ").contains("Alt-5"));

        keys.bind("bz", "action x X y", "", true);
        let other = sheet(&keys).pop().unwrap();
        let described: Vec<&str> = other.rows.iter().map(|r| r.description.as_str()).collect();
        assert_eq!(described, ["Add a program to the right-click menu", "Text back to the configured size"]);
    }
}
