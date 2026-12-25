//! What `/` and `f` match against names. Owner: C2. Qt source: NameMatcher in dirmodel.cpp.

use std::ops::Range;

use icu_casemap::{CaseMapper, CaseMapperBorrowed, ClosureSink};
use icu_properties::props::GeneralCategory;
use icu_properties::{CodePointMapData, CodePointMapDataBorrowed};

/// A smartcase substring or, when the text has `*`, `?` or `[`, a glob for the whole name.
#[derive(Clone, Debug, Default)]
pub struct NameMatcher {
    pattern: String,
    rule: Rule,
}

#[derive(Clone, Debug, Default)]
enum Rule {
    #[default]
    Nothing,
    Exact,
    /// The case folded pattern.
    AnyCase(Vec<char>),
    /// `None` for a glob that isn't valid, such as `[`, which matches nothing.
    Glob(Option<Glob>),
}

impl NameMatcher {
    pub fn new(pattern: &str) -> Self {
        let exact = has_uppercase(pattern);
        let rule = if pattern.is_empty() {
            Rule::Nothing
        } else if pattern.contains(['*', '?', '[']) {
            Rule::Glob(Glob::new(pattern, !exact))
        } else if exact {
            Rule::Exact
        } else {
            Rule::AnyCase(pattern.chars().map(fold).collect())
        };
        Self { pattern: pattern.into(), rule }
    }
    pub fn pattern(&self) -> &str {
        &self.pattern
    }
    pub fn is_empty(&self) -> bool {
        self.pattern.is_empty()
    }
    pub fn is_glob(&self) -> bool {
        matches!(self.rule, Rule::Glob(_))
    }
    /// Byte range of the match in `name`: all of it for a glob. `None` without a match or a pattern.
    pub fn find(&self, name: &str) -> Option<Range<usize>> {
        match &self.rule {
            Rule::Nothing => None,
            Rule::Exact => name.find(&self.pattern).map(|at| at..at + self.pattern.len()),
            Rule::AnyCase(pattern) => name.char_indices().find_map(|(at, _)| {
                let mut rest = name[at..].chars();
                let same = pattern.iter().all(|p| rest.next().is_some_and(|c| fold(c) == *p));
                same.then(|| at..name.len() - rest.as_str().len())
            }),
            Rule::Glob(glob) => glob.as_ref()?.matches(name).then_some(0..name.len()),
        }
    }
}

const FOLDING: CaseMapperBorrowed<'static> = CaseMapper::new();
const CATEGORIES: CodePointMapDataBorrowed<'static, GeneralCategory> = CodePointMapData::<GeneralCategory>::new();

/// Case folding that never changes the number of characters.
pub(crate) fn fold(c: char) -> char {
    if c.is_ascii() { c.to_ascii_lowercase() } else { FOLDING.simple_fold(c) }
}

/// As [`fold`], one UTF-16 unit at a time: halves of a surrogate pair stay as they are.
pub(crate) fn fold_unit(unit: u16) -> u16 {
    char::from_u32(unit.into()).and_then(|c| u16::try_from(u32::from(fold(c))).ok()).unwrap_or(unit)
}

pub(crate) fn category(unit: u16) -> GeneralCategory {
    CATEGORIES.get32(unit.into())
}

/// Whether smartcase makes `text` case sensitive. Capitals beyond the BMP don't count.
pub(crate) fn has_uppercase(text: &str) -> bool {
    text.encode_utf16().any(|u| category(u) == GeneralCategory::UppercaseLetter)
}

/// Matches in time proportional to pattern times name, whatever the pattern: it is pasted or
/// typed text, and every key compiles it anew.
#[derive(Clone, Debug)]
struct Glob {
    parts: Vec<Part>,
    any_case: bool,
}

#[derive(Clone, Debug)]
struct Part {
    takes: Set,
    /// Any number of characters, none included.
    repeats: bool,
}

#[derive(Clone, Debug)]
enum Set {
    /// Case folded if the glob ignores case.
    One(char),
    NoSlash,
    Class {
        negated: bool,
        items: Vec<Item>,
    },
}

#[derive(Clone, Copy, Debug)]
enum Item {
    Range(char, char),
    Named { has: fn(char) -> bool, negated: bool },
}

impl Glob {
    /// `None` for one that isn't valid, such as `[`, which matches nothing.
    fn new(glob: &str, any_case: bool) -> Option<Self> {
        let perl = perl_glob(glob);
        let mut chars = perl.as_slice();
        let mut parts = Vec::new();
        while let Some((&c, rest)) = chars.split_first() {
            let one = |c| Set::One(if any_case { fold(c) } else { c });
            let (takes, rest) = match c {
                '*' => {
                    parts.last_mut().map(|part: &mut Part| part.repeats = true)?;
                    chars = rest;
                    continue;
                }
                '[' => parse_class(chars, any_case)?,
                '\\' => rest.split_first().map(|(c, rest)| (one(*c), rest))?,
                _ => (one(c), rest),
            };
            parts.push(Part { takes, repeats: false });
            chars = rest;
        }
        Some(Self { parts, any_case })
    }

    fn matches(&self, name: &str) -> bool {
        let mut places = Vec::new();
        let mut next = Vec::new();
        self.reach(0, &mut places);
        for c in name.chars() {
            let folded = if self.any_case { fold(c) } else { c };
            let mut alike = None;
            for &place in &places {
                let Some(part) = self.parts.get(place) else { continue };
                let takes = match &part.takes {
                    Set::One(one) => *one == folded,
                    Set::NoSlash => c != '/',
                    Set::Class { negated, items } => {
                        let alike = alike.get_or_insert_with(|| if self.any_case { same_but_case(c) } else { vec![c] });
                        items.iter().any(|item| item.has(c, alike)) != *negated
                    }
                };
                if takes {
                    self.reach(if part.repeats { place } else { place + 1 }, &mut next);
                }
            }
            std::mem::swap(&mut places, &mut next);
            next.clear();
        }
        places.last() == Some(&self.parts.len())
    }

    /// Adds a place, and those behind it when the part there may take nothing. Places come in
    /// ascending order, so one that isn't beyond the last is known already.
    fn reach(&self, mut place: usize, places: &mut Vec<usize>) {
        while places.last().is_none_or(|last| *last < place) {
            places.push(place);
            if !self.parts.get(place).is_some_and(|part| part.repeats) {
                return;
            }
            place += 1;
        }
    }
}

impl Item {
    fn has(self, c: char, alike: &[char]) -> bool {
        match self {
            Self::Range(low, high) => alike.iter().any(|c| (low..=high).contains(c)),
            Self::Named { has, negated } => has(c) != negated,
        }
    }
}

/// The characters that differ from `c` in case only, and `c`.
fn same_but_case(c: char) -> Vec<char> {
    struct Alike(char, Vec<char>);
    impl ClosureSink for Alike {
        fn add_char(&mut self, c: char) {
            if fold(c) == self.0 {
                self.1.push(c);
            }
        }
        fn add_string(&mut self, _: &str) {}
    }
    let mut alike = Alike(fold(c), vec![c]);
    FOLDING.add_case_closure_to(c, &mut alike);
    alike.1
}

/// The Perl regular expression `QRegularExpression::fromWildcard` makes of a glob. Going through
/// it keeps the odd cases, such as `[^]*]`, meaning what they mean in Qt.
fn perl_glob(glob: &str) -> Vec<char> {
    let mut out = Vec::new();
    let mut chars = glob.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                while chars.next_if_eq(&'*').is_some() {}
                out.extend("[^/]*".chars());
            }
            '?' => out.extend("[^/]".chars()),
            '\\' | '$' | '(' | ')' | '+' | '.' | '^' | '{' | '|' | '}' => out.extend(['\\', c]),
            '[' => {
                out.push('[');
                if chars.next_if_eq(&'!').is_some() {
                    out.push('^');
                }
                out.extend(chars.next_if_eq(&']'));
                while let Some(c) = chars.next_if(|c| *c != ']') {
                    if c == '/' {
                        return out;
                    }
                    if c == '\\' {
                        out.push('\\');
                    }
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Perl's named classes, which hold ASCII characters only.
fn class_named(name: &str, any_case: bool) -> Option<fn(char) -> bool> {
    Some(match name {
        "lower" | "upper" if any_case => |c| c.is_ascii_alphabetic(),
        "alnum" => |c| c.is_ascii_alphanumeric(),
        "alpha" => |c| c.is_ascii_alphabetic(),
        "ascii" => |c| c.is_ascii(),
        "blank" => |c| matches!(c, ' ' | '\t'),
        "cntrl" => |c| c.is_ascii_control(),
        "digit" => |c| c.is_ascii_digit(),
        "graph" => |c| c.is_ascii_graphic(),
        "lower" => |c| c.is_ascii_lowercase(),
        "print" => |c| c == ' ' || c.is_ascii_graphic(),
        "punct" => |c| c.is_ascii_punctuation(),
        "space" => |c| matches!(c, ' ' | '\t'..='\r'),
        "upper" => |c| c.is_ascii_uppercase(),
        "word" => |c| c == '_' || c.is_ascii_alphanumeric(),
        "xdigit" => |c| c.is_ascii_hexdigit(),
        _ => return None,
    })
}

/// Reads a Perl character class. Returns it and what follows it, or `None` if Perl would refuse it,
/// as it does `[:alpha:]` outside a class.
fn parse_class(class: &[char], any_case: bool) -> Option<(Set, &[char])> {
    if named_class(class).is_some() {
        return None;
    }
    let (_, mut chars) = class.split_first()?;
    let negated = chars.first() == Some(&'^');
    if negated {
        chars = &chars[1..];
    }
    let mut items = Vec::new();
    loop {
        if let [']', rest @ ..] = chars
            && !items.is_empty()
        {
            let set = match items[..] {
                [Item::Range('/', '/')] if negated => Set::NoSlash,
                _ => Set::Class { negated, items },
            };
            return Some((set, rest));
        }
        if let Some((name, rest)) = named_class(chars) {
            let bare = name.strip_prefix('^').unwrap_or(&name);
            if matches!(rest, ['-', next, ..] if *next != ']') {
                return None;
            }
            items.push(Item::Named { has: class_named(bare, any_case)?, negated: bare != name });
            chars = rest;
            continue;
        }
        let (low, rest) = class_char(chars)?;
        let mut high = low;
        chars = rest;
        if let ['-', rest @ ..] = chars
            && rest.first().is_some_and(|c| *c != ']')
        {
            if named_class(rest).is_some() {
                return None;
            }
            (high, chars) = class_char(rest)?;
        }
        if low > high {
            return None;
        }
        items.push(Item::Range(low, high));
    }
}

fn class_char(chars: &[char]) -> Option<(char, &[char])> {
    match chars {
        ['\\', c, rest @ ..] | [c, rest @ ..] => Some((*c, rest)),
        [] => None,
    }
}

/// Splits off `[:name:]`. `[.x.]` and `[=x=]` come back too, with names no class has.
fn named_class(chars: &[char]) -> Option<(String, &[char])> {
    let ['[', mark @ (':' | '.' | '='), rest @ ..] = chars else { return None };
    let end = rest.windows(2).position(|w| w[0] == ']' || (w[0] == '[' && w[1] == *mark) || (w[0] == *mark && w[1] == ']'))?;
    if rest[end] != *mark {
        return None;
    }
    let name: String = rest[..end].iter().collect();
    Some((if *mark == ':' { name } else { format!("{mark}{name}") }, &rest[end + 2..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, name: &str) -> bool {
        NameMatcher::new(pattern).find(name).is_some()
    }

    #[test]
    fn takes_substrings_and_globs() {
        assert!(matches("not", "Notes.md"));
        assert!(!matches("Not", "notes.md"));
        assert_eq!(NameMatcher::new("te").find("notes.md"), Some(2..4));
        let png = NameMatcher::new("*.png");
        assert!(png.is_glob());
        assert_eq!(png.find("cat.png"), Some(0..7));
        assert_eq!(png.find("CAT.PNG"), Some(0..7));
        assert_eq!(png.find("cat.png.txt"), None);
        assert!(!matches("*.PNG", "cat.png"));
        assert!(matches("file?.txt", "file2.txt"));
        assert!(!matches("file?.txt", "file10.txt"));
        assert!(matches("[ab]*", "beta"));
        assert!(!matches("[ab", "[ab"));
    }

    #[test]
    fn nothing_matches_an_empty_pattern() {
        let empty = NameMatcher::new("");
        assert!(empty.is_empty() && !empty.is_glob());
        assert_eq!(empty.find("a"), None);
        assert_eq!(NameMatcher::default().find("a"), None);
    }

    #[test]
    fn ranges_are_bytes_of_the_name() {
        // The Kelvin sign folds to k but takes three bytes.
        assert_eq!(NameMatcher::new("ko").find("日\u{212a}o"), Some(3..7));
        assert_eq!(NameMatcher::new("ä").find("xÄ"), Some(1..3));
        assert_eq!(NameMatcher::new("\u{10428}").find("a\u{10400}"), Some(1..5));
    }

    #[test]
    fn classes_mean_what_they_mean_in_perl() {
        for (glob, name, expected) in [
            ("[a&&b]", "&", true),
            ("[a&&b]", "b", true),
            ("[[a]", "[", true),
            ("[a~~]", "~", true),
            ("[\\]", "\\", true),
            ("[a-c-e]", "-", true),
            ("[a-c-e]", "d", false),
            ("[c-a]", "b", false),
            ("[[:digit:]]*", "7up", true),
            ("[[:digit:]]*", "up", false),
            ("[[:nonsense:]]", "n", false),
            ("[:alpha:]", "a", false),
            ("[:alpha]", "a", true),
            ("[[:lower:]]", "A", true),
            ("[[:upper:]x]", "a", true),
            ("[[:upper:]X]", "a", false),
            ("[[:alpha:]]*", "\u{17f}", false),
            ("[[:alpha:]]*", "\u{212a}", false),
            ("[[:^alpha:]]*", "\u{212a}", true),
            ("[j-l]", "\u{212a}", true),
            ("[a[:digit:]-]", "-", true),
            ("[[:digit:]-z]", "-", false),
            ("[^]*]", "ab]", true),
            ("[^]*]", "a/]", false),
            ("[^a]", "b", true),
            ("[^a]", "a", false),
            ("[a/b]*", "a", false),
        ] {
            assert_eq!(matches(glob, name), expected, "{glob} {name}");
        }
    }

    #[test]
    fn long_globs_are_quick() {
        let name = "a".repeat(40);
        let started = crate::thread_time();
        for _key in 0..10 {
            for glob in ["[[:alpha:]]*", "[!ä]?", "a*", "?*", "[^]*"] {
                assert!(!matches(&(glob.repeat(8 * 1024 / glob.len()) + "b"), &name));
            }
        }
        let took = crate::thread_time() - started;
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
        assert!(matches(&("a*".repeat(39) + "a"), &name));
    }

    #[test]
    fn globs_and_slashes() {
        for (glob, name, expected) in
            [("*", "a/b", false), ("*[^a]*x", "b/cx", true), ("*?x", "b/cx", false), ("a[^b]c", "a/c", true)]
        {
            assert_eq!(matches(glob, name), expected, "{glob} {name}");
        }
    }
}
