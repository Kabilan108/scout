//! fzf-style matching. Owner: C2. Qt source: fuzzy.cpp.

use std::ops::Range;

use icu_properties::props::GeneralCategory;

use crate::matcher::{category, fold_unit, has_uppercase};

const MATCH: i32 = 16;
const PATH_SEPARATOR: i32 = 10;
const BOUNDARY: i32 = 8;
const CAMEL: i32 = 7;
const CONSECUTIVE: i32 = 6;
const GAP_START: i32 = 3;
const GAP_EXTENSION: i32 = 1;
const BASENAME: i32 = 24;

const SLASH: u16 = b'/' as u16;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Match {
    pub score: i32,
    /// Character (not byte) indices in the candidate.
    pub positions: Vec<usize>,
}

/// Every query character must appear in order. Word boundaries, runs and the last path component
/// score higher. An uppercase letter in the query makes the match case sensitive.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<Match> {
    let text: Vec<u16> = candidate.encode_utf16().collect();
    let case_sensitive = has_uppercase(query);
    let query: Vec<u16> = query.encode_utf16().map(|u| if case_sensitive { u } else { fold_unit(u) }).collect();
    let matcher = Matcher { query: &query, text: &text, case_sensitive };

    let mut window = matcher.window(0..text.len())?;
    let mut score = matcher.score(window.clone());
    let trimmed = text.iter().rposition(|u| *u != SLASH).map_or(0, |last| last + 1);
    if let Some(slash) = text[..trimmed].iter().rposition(|u| *u == SLASH)
        && !query.contains(&SLASH)
        && let Some(base) = matcher.window(slash + 1..trimmed)
    {
        let base_score = matcher.score(base.clone()) + BASENAME;
        if base_score >= score {
            (window, score) = (base, base_score);
        }
    }
    // Shorter candidates win ties.
    score -= i32::try_from(text.len() / 12).unwrap_or(i32::MAX);
    Some(Match { score, positions: char_indices(&text, matcher.hits(window)) })
}

/// Works in UTF-16 units, as the scores and tie-breaks were tuned that way.
struct Matcher<'a> {
    query: &'a [u16],
    text: &'a [u16],
    case_sensitive: bool,
}

impl Matcher<'_> {
    fn is(&self, at: usize, wanted: u16) -> bool {
        let unit = self.text[at];
        unit == wanted || (!self.case_sensitive && fold_unit(unit) == wanted)
    }

    /// fzf v1: the first stretch holding the query in order, shrunk from the left.
    fn window(&self, range: Range<usize>) -> Option<Range<usize>> {
        if self.query.is_empty() {
            return Some(range.start..range.start);
        }
        let mut wanted = self.query.iter();
        let mut next = *wanted.next()?;
        let mut end = None;
        for at in range.clone() {
            if self.is(at, next) {
                match wanted.next() {
                    Some(unit) => next = *unit,
                    None => {
                        end = Some(at + 1);
                        break;
                    }
                }
            }
        }
        let end = end?;
        let mut start = end;
        for unit in self.query.iter().rev() {
            start = (range.start..start).rev().find(|at| self.is(*at, *unit))?;
        }
        Some(start..end)
    }

    fn hits(&self, window: Range<usize>) -> impl Iterator<Item = usize> {
        let mut wanted = self.query.iter().copied().peekable();
        window.filter(move |at| wanted.next_if(|unit| self.is(*at, *unit)).is_some())
    }

    fn score(&self, window: Range<usize>) -> i32 {
        let mut score = 0;
        let mut run_bonus = 0;
        let mut previous = None;
        for at in self.hits(window) {
            let mut bonus = self.boundary_bonus(at);
            match previous {
                Some(last) if last + 1 == at => {
                    run_bonus = bonus.max(run_bonus).max(CONSECUTIVE);
                    bonus = run_bonus;
                }
                Some(last) => {
                    let skipped = i32::try_from(at - last - 2).unwrap_or(i32::MAX);
                    score -= GAP_START + GAP_EXTENSION * skipped;
                    run_bonus = bonus;
                }
                None => {
                    run_bonus = bonus;
                    bonus *= 2;
                }
            }
            score += MATCH + bonus;
            previous = Some(at);
        }
        score
    }

    fn boundary_bonus(&self, at: usize) -> i32 {
        use GeneralCategory::{DecimalNumber, LowercaseLetter, UppercaseLetter};
        let Some(before) = at.checked_sub(1).map(|i| self.text[i]) else { return PATH_SEPARATOR };
        if before == SLASH {
            return PATH_SEPARATOR;
        }
        if b"-_. ".iter().any(|d| u16::from(*d) == before) {
            return BOUNDARY;
        }
        let (before, here) = (category(before), category(self.text[at]));
        let camel = before == LowercaseLetter && here == UppercaseLetter;
        let number = before != DecimalNumber && here == DecimalNumber;
        if camel || number { CAMEL } else { 0 }
    }
}

/// Turns ascending unit indices into character indices, naming a character once if both halves of it matched.
fn char_indices(text: &[u16], units: impl Iterator<Item = usize>) -> Vec<usize> {
    let mut positions = Vec::new();
    let (mut unit, mut index) = (0, 0);
    for wanted in units {
        while unit < wanted {
            unit += 1;
            let second_half = text.get(unit).is_some_and(|u| (0xDC00..0xE000).contains(u));
            index += usize::from(!second_half);
        }
        if positions.last() != Some(&index) {
            positions.push(index);
        }
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(query: &str, candidate: &str) -> i32 {
        fuzzy_match(query, candidate).unwrap().score
    }

    #[test]
    fn ranks_basename_and_boundaries() {
        assert!(fuzzy_match("mw", "src/mainwindow.cpp").is_some());
        assert!(fuzzy_match("xyz", "src/mainwindow.cpp").is_none());
        let launch = fuzzy_match("launch", "Documents/notes/launch-plan.md").unwrap();
        assert!(launch.score > score("launch", "lib/a/u/n/c/h/readme"));
        assert_eq!(launch.positions.len(), 6);
        assert!(fuzzy_match("Notes", "docs/notes.md").is_none());
        assert!(fuzzy_match("notes", "docs/Notes.md").is_some());
        assert!(score("main", "src/main.zig") > score("main", "src/my_animation.zig"));
    }

    #[test]
    fn positions_count_characters() {
        assert_eq!(fuzzy_match("b", "😀日b").unwrap().positions, [2]);
        assert_eq!(fuzzy_match("😀b", "a😀b").unwrap().positions, [1, 2]);
        assert_eq!(fuzzy_match("", "a").unwrap(), Match::default());
    }
}
