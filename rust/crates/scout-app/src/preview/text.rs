//! A text preview: its lines, and where it is scrolled to.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::ScrollPos;
use scout_preview::{TextPreview, Token};

use crate::look::Look;

const TAB: usize = 4;
/// Around the text, as in a QTextDocument.
pub const MARGIN: f32 = 4.0;
/// Lines longer than [`LONG`] bytes are drawn in pieces of so many characters, and only those in view.
pub const PIECE: usize = 256;
/// Points to scroll sideways before other pieces are drawn. As many are drawn beyond each edge.
pub const STRIDE: f32 = 512.0;
pub const LONG: usize = 1024;
/// Of the scroll viewport. Every text has the same one, so that Rune changes the words of the last text's lines instead
/// of making new ones. What it was scrolled to would stay too: see [`Scout::text_starts`].
///
/// [`Scout::text_starts`]: crate::window::Scout::text_starts
pub const KEY: &str = "preview-text";

/// Written while drawing, read by the next key.
#[derive(Default)]
pub struct Scrolled {
    offset: Cell<[f32; 2]>,
    view: Cell<[f32; 2]>,
    /// How far it goes sideways.
    across: Cell<f32>,
}

impl Scrolled {
    pub fn set(&self, at: &ScrollPos) {
        self.offset.set(at.offset);
        self.view.set(at.viewport);
        self.across.set(at.max[0]);
    }
    pub fn offset(&self) -> [f32; 2] {
        self.offset.get()
    }
}

pub struct Text {
    /// No other text has it, not even the same file's after a change.
    pub version: u64,
    pub lines: Vec<String>,
    /// Per line, or empty: see [`TextPreview::tokens`].
    pub tokens: Vec<Vec<(u32, Token)>>,
    pub is_file_text: bool,
    /// Of the widest line, in characters.
    pub columns: usize,
    pub has_long_lines: bool,
    pub scrolled: Rc<Scrolled>,
    /// How many times [`STRIDE`] it is scrolled sideways, which decides the pieces of long lines to draw. Drawing sets it
    /// back when the text fits the pane, where nothing scrolls and so nothing would.
    pub stride: Cell<usize>,
}

impl Text {
    pub fn new(text: TextPreview) -> Self {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let TextPreview { lines, tokens, is_file_text } = text;
        Self {
            version: LAST.fetch_add(1, Ordering::Relaxed),
            columns: lines.iter().map(|line| columns(line)).max().unwrap_or(0),
            has_long_lines: lines.iter().any(|line| line.len() > LONG),
            lines,
            tokens,
            is_file_text,
            scrolled: Rc::default(),
            stride: Cell::new(0),
        }
    }

    /// The same file's text after a change.
    pub fn with(self, text: TextPreview) -> Self {
        Self { scrolled: self.scrolled, stride: self.stride, ..Self::new(text) }
    }

    /// The first line in sight, from 0.
    pub fn first_line(&self, look: &Look) -> usize {
        let [_, y] = self.scrolled.offset();
        ((y - MARGIN).max(0.0) / look.line_height() + 0.01) as usize
    }

    /// Digits in the gutter.
    pub fn digits(&self) -> usize {
        self.lines.len().max(1).ilog10().max(2) as usize + 1
    }

    /// Moves by so many points across and lines down, no further than the text goes, and gives the new offset.
    /// Whole lines leave a whole line at the top.
    pub fn scrolled(&self, across: f32, down: f32, look: &Look) -> (f32, f32) {
        let ([x, y], [_, height]) = (self.scrolled.offset.get(), self.scrolled.view.get());
        let line = look.line_height();
        let last = (self.lines.len() as f32 * line + 2.0 * MARGIN - height).max(0.0);
        let to = y + down * line;
        let to = if down != 0.0 && down.fract() == 0.0 { ((to - MARGIN) / line).round() * line + MARGIN } else { to };
        // The margin above the first line shows with it.
        let to = [(x + across).clamp(0.0, self.scrolled.across.get().max(0.0)), if to <= MARGIN { 0.0 } else { to.min(last) }];
        self.scrolled.offset.set(to);
        (to[0], to[1])
    }
}

fn is_wide(c: char) -> bool {
    matches!(u32::from(c), 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1FAFF | 0x20000..=0x3FFFD)
}

/// How many cells of a fixed-width font a line takes.
fn columns(line: &str) -> usize {
    if line.is_ascii() { line.len() } else { line.chars().map(|c| 1 + usize::from(is_wide(c))).sum() }
}

/// Turns tabs into spaces, whatever the font makes of them, and other control characters into something one line high.
pub fn tidy(text: &mut TextPreview) {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}');
    for (number, line) in text.lines.iter_mut().enumerate() {
        if !line.contains(breaks) {
            continue;
        }
        let mut tokens = text.tokens.get_mut(number);
        let mut run = 0;
        let mut run_end = tokens.as_ref().and_then(|t| t.first()).map_or(0, |t| t.0 as usize);
        let mut column = 0;
        let mut tidied = String::with_capacity(line.len() + 16);
        for (at, c) in line.char_indices() {
            if let Some(tokens) = &mut tokens {
                while at >= run_end && run + 1 < tokens.len() {
                    run += 1;
                    run_end += tokens[run].0 as usize;
                }
            }
            let before = tidied.len();
            match c {
                '\t' => tidied.extend(std::iter::repeat_n(' ', TAB - column % TAB)),
                c if breaks(c) => tidied.push(if c == '\u{1b}' { '␛' } else { ' ' }),
                c => tidied.push(c),
            }
            let added = tidied.len() - before;
            column += if c == '\t' { added } else { 1 + usize::from(is_wide(c)) };
            if let Some((length, _)) = tokens.as_mut().and_then(|t| t.get_mut(run)) {
                // `run_end` counts in the old line, so it isn't touched.
                *length = (*length + added as u32) - c.len_utf8() as u32;
            }
        }
        *line = tidied;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tidied(line: &str, tokens: &[(u32, Token)]) -> (String, Vec<(u32, Token)>) {
        let tokens = if tokens.is_empty() { Vec::new() } else { vec![tokens.to_vec()] };
        let mut text = TextPreview { lines: vec![line.into()], tokens, is_file_text: true };
        tidy(&mut text);
        (text.lines.remove(0), text.tokens.pop().unwrap_or_default())
    }

    #[test]
    fn tabs_reach_the_next_stop_and_colors_stay_on_their_words() {
        let (line, tokens) = tidied(
            "\tif\tx\u{b}é\t;",
            &[(1, Token::Plain), (2, Token::Keyword), (2, Token::Plain), (4, Token::String), (1, Token::Operator)],
        );
        assert_eq!(line, "    if  x é ;");
        let mut at = 0;
        let words: Vec<_> = tokens
            .iter()
            .map(|&(length, token)| {
                let word = &line[at..at + length as usize];
                at += length as usize;
                (word, token)
            })
            .collect();
        assert_eq!(at, line.len());
        assert_eq!(words[1], ("if", Token::Keyword));
        assert_eq!(words[4], (";", Token::Operator));
        assert_eq!(tidied("a\tb", &[]).0, "a   b");
        assert_eq!(tidied("日\tb", &[]).0, "日  b");
    }

    #[test]
    fn the_gutter_fits_the_last_number() {
        let digits = |lines: usize| {
            Text::new(TextPreview { lines: vec![String::new(); lines], tokens: Vec::new(), is_file_text: true }).digits()
        };
        assert_eq!([1, 9, 999, 1000, 3000].map(digits), [3, 3, 3, 4, 4]);
    }
}
