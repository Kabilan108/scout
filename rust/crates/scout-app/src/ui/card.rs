//! What every popup is drawn with, so they look alike. Qt source: namespace card in overlays.cpp.

use rune::text::measure;
use rune::{Color, El, PointerButton, PointerPress, Shadow, Tx, col, el, row, text};
use scout_core::theme::Rgb;

use crate::look::{Look, color};
use crate::window::Scout;

pub const RADIUS: f32 = 10.0;
pub const PADDING: f32 = 14.0;
/// Between a card and the window's sides.
pub const SIDE: f32 = 40.0;
/// The room a card's shadow takes. Cards stay this far from what they are placed against.
pub const SHADOW_SIDE: f32 = 14.0;
pub const SHADOW_TOP: f32 = 8.0;
pub const SHADOW_BOTTOM: f32 = 18.0;

pub fn row_height(look: &Look) -> f32 {
    look.row_height() + 2.0
}
pub fn header_height(look: &Look) -> f32 {
    look.row_height() + 12.0
}
pub fn footer_height(look: &Look) -> f32 {
    look.row_height() + 10.0
}

/// The part of the window cards may cover: between the header and the status bar.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    pub width: f32,
    pub top: f32,
    pub bottom: f32,
}

impl Room {
    pub fn new(look: &Look, (width, height): (f32, f32)) -> Self {
        Self { width, top: look.bar_height(), bottom: height - look.bar_height() }
    }
    /// The widest a card may be.
    pub fn card_width(&self) -> f32 {
        (self.width - 2.0 * (SIDE + SHADOW_SIDE)).max(1.0)
    }
    /// The tallest a card may be, its shadow `margin` away from the header and the status bar together.
    pub fn card_height(&self, margin: f32) -> f32 {
        (self.bottom - self.top - margin - SHADOW_TOP - SHADOW_BOTTOM).max(1.0)
    }
    /// The left edge of a centered card.
    pub fn centered(&self, card_width: f32) -> f32 {
        ((self.width - card_width) / 2.0).floor()
    }
}

/// The card itself: background, border and shadow. Add rows as children. Clicks don't go through it.
pub fn frame(look: &Look) -> El {
    let p = look.palette();
    let shade = Color::srgb(0).alpha(if p.dark { 0.05 } else { 0.012 });
    let card = col()
        .fill(color(p.mantle))
        .border(1.0, color(p.overlay))
        .radius(RADIUS)
        .clip_soft(0.0)
        .on_background_press(|_: &mut Scout, tx: &mut Tx| tx.live_only())
        .preserve_focus_on_press(true);
    // Stacked translucent outlines: darkest at the edge, fading outward.
    (1..=10)
        .fold(card, |card, spread| card.box_shadow(Shadow { y: 4.0, spread: spread as f32, color: shade, ..Shadow::default() }))
}

/// Runs `f` for a click with any mouse button.
pub fn on_any_button(area: El, f: fn(&mut Scout, &mut Tx)) -> El {
    area.on_background_press(f)
        .press_on_down()
        .pointer_buttons([PointerButton::Middle, PointerButton::Back, PointerButton::Forward])
        .on_secondary_press(move |s: &mut Scout, _: PointerPress, tx: &mut Tx| f(s, tx))
}

/// Dims the window behind a card.
pub fn scrim(look: &Look) -> El {
    el().w_full().h_full().fill(Color::srgb(0).alpha(if look.palette().dark { 0.32 } else { 0.12 }))
}

pub fn words(look: &Look, words: impl Into<String>, c: Rgb) -> El {
    text(words.into()).font(look.font()).color(color(c)).nowrap()
}

/// How wide `words` are, in whole points.
pub fn width(look: &Look, words: &str) -> f32 {
    measure(words, &[], look.font(), None).0.ceil()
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
    if meta.is_empty() { line } else { line.child(words(look, meta, p.subtext).pl(16.0).max_w_frac(0.5).truncate_head()) }
}

pub fn rule(look: &Look) -> El {
    el().w_full().h(1.0).fill(color(look.palette().overlay))
}

/// The bottom row: a rule, and a hint under it.
pub fn footer(look: &Look, words: &str) -> El {
    let line = el().h(1.0).fill(color(look.palette().overlay)).pin(Some(1.0), Some(0.0), Some(1.0), None);
    row().w_full().h(footer_height(look)).px(PADDING).center_y().clip_x().child(line).child(hint(look, words))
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
