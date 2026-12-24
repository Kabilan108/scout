//! What `/` and `f` match against names. Owner: C2. Qt source: NameMatcher in dirmodel.cpp.

use std::ops::Range;

use icu_casemap::{CaseMapper, CaseMapperBorrowed};
use icu_properties::props::GeneralCategory;
use icu_properties::{CodePointMapData, CodePointMapDataBorrowed};
use regex::{Regex, RegexBuilder};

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
    Glob(Option<Regex>),
}

impl NameMatcher {
    pub fn new(pattern: &str) -> Self {
        let exact = has_uppercase(pattern);
        let rule = if pattern.is_empty() {
            Rule::Nothing
        } else if pattern.contains(['*', '?', '[']) {
            Rule::Glob(glob_regex(pattern, !exact))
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
            Rule::Glob(glob) => glob.as_ref()?.is_match(name).then_some(0..name.len()),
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

fn glob_regex(glob: &str, any_case: bool) -> Option<Regex> {
    let perl = perl_glob(glob);
    let mut chars = perl.as_slice();
    let mut out = String::from(r"\A(?:");
    while let Some((&c, rest)) = chars.split_first() {
        let from_here = chars;
        chars = rest;
        match c {
            '[' => chars = translate_class(from_here, &mut out)?,
            '*' => out.push('*'),
            '\\' => {
                let (&escaped, rest) = chars.split_first()?;
                push_literal(&mut out, escaped);
                chars = rest;
            }
            _ => push_literal(&mut out, c),
        }
    }
    out.push_str(r")\z");
    RegexBuilder::new(&out).case_insensitive(any_case).build().ok()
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

const CLASS_NAMES: [&str; 14] = [
    "alnum", "alpha", "ascii", "blank", "cntrl", "digit", "graph", "lower", "print", "punct", "space", "upper", "word", "xdigit",
];

/// Rewrites a Perl character class for the regex crate, which gives `[`, `&&`, `--` and `~~` in
/// a class other meanings. Returns what follows it. `[:alpha:]` outside a class is an error.
fn translate_class<'a>(class: &'a [char], out: &mut String) -> Option<&'a [char]> {
    if named_class(class).is_some() {
        return None;
    }
    let (_, mut chars) = class.split_first()?;
    out.push('[');
    if let ['^', rest @ ..] = chars {
        out.push('^');
        chars = rest;
    }
    let mut first = true;
    loop {
        if let [']', rest @ ..] = chars
            && !first
        {
            out.push(']');
            return Some(rest);
        }
        first = false;
        if let Some((name, rest)) = named_class(chars) {
            let bare = name.strip_prefix('^').unwrap_or(&name);
            if !CLASS_NAMES.contains(&bare) || matches!(rest, ['-', next, ..] if *next != ']') {
                return None;
            }
            out.push_str(&format!("[:{name}:]"));
            chars = rest;
            continue;
        }
        let (low, rest) = class_char(chars)?;
        push_literal(out, low);
        chars = rest;
        if let ['-', rest @ ..] = chars
            && rest.first().is_some_and(|c| *c != ']')
        {
            if named_class(rest).is_some() {
                return None;
            }
            let (high, rest) = class_char(rest)?;
            out.push('-');
            push_literal(out, high);
            chars = rest;
        }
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

fn push_literal(out: &mut String, c: char) {
    out.push_str(&format!(r"\x{{{:X}}}", u32::from(c)));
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
            ("[^a]", "b", true),
            ("[^a]", "a", false),
            ("[a/b]*", "a", false),
        ] {
            assert_eq!(matches(glob, name), expected, "{glob} {name}");
        }
    }
}
