//! What every popup is drawn with, so they look alike. Qt source: namespace card in overlays.cpp.

use rune::{Color, El, col, el, row, text};
use scout_core::theme::Rgb;

use crate::look::{Look, color};

pub const RADIUS: f32 = 10.0;
pub const PADDING: f32 = 14.0;
/// Between a card and the window's sides.
pub const SIDE: f32 = 40.0;

pub fn row_height(look: &Look) -> f32 {
    look.row_height() + 2.0
}
pub fn header_height(look: &Look) -> f32 {
    look.row_height() + 12.0
}
pub fn footer_height(look: &Look) -> f32 {
    look.row_height() + 10.0
}

/// The card itself: background, border and shadow. Add rows as children.
pub fn frame(look: &Look) -> El {
    let p = look.palette();
    let shade = Color::srgb(0).alpha(if p.dark { 0.45 } else { 0.12 });
    col().fill(color(p.mantle)).border(1.0, color(p.overlay)).radius(RADIUS).shadow(4.0, 28.0, shade)
}

/// Dims the window behind a card.
pub fn scrim(look: &Look) -> El {
    el().w_full().h_full().fill(Color::srgb(0).alpha(if look.palette().dark { 0.32 } else { 0.12 }))
}

pub fn words(look: &Look, words: impl Into<String>, c: Rgb) -> El {
    text(words.into()).font(look.font()).color(color(c)).nowrap()
}

/// `key` in the key color, then the title; `meta` on the right.
pub fn header(look: &Look, title: &str, meta: &str, key: &str) -> El {
    let p = look.palette();
    let mut line = row().w_full().h(header_height(look)).px(PADDING).center_y();
    if !key.is_empty() {
        line = line.child(words(look, key, p.yellow));
        if !title.is_empty() {
            line = line.child(words(look, " · ", p.muted));
        }
    }
    line = line.child(words(look, title, p.text).grow(1.0).min_w(0.0).truncate_middle());
    if meta.is_empty() { line } else { line.child(words(look, meta, p.subtext).truncate_head().max_w_frac(0.5).ml(16.0)) }
}

pub fn rule(look: &Look) -> El {
    el().w_full().h(1.0).fill(color(look.palette().overlay))
}

/// "↑↓ move · Enter open · Esc close": each part's first word stands out.
pub fn hint(look: &Look, hint: &str) -> El {
    let p = look.palette();
    let mut line = row().center_y();
    for (i, part) in hint.split(" · ").enumerate() {
        if i > 0 {
            line = line.child(words(look, " · ", p.muted));
        }
        let (key, rest) = part.split_at(part.find(' ').unwrap_or(part.len()));
        line = line.child(words(look, key, p.subtext)).child(words(look, rest, p.muted));
    }
    line
}
