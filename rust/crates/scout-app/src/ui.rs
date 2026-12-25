//! Drawing. Nothing here changes state except through handlers.

pub mod bars;
pub mod card;
pub mod columns;
pub mod dialog;
pub mod drag;
pub mod failure;
pub mod icon;
pub mod keysheet;
pub mod menu;
pub mod overlays;
pub mod preview;
pub mod prompt;
pub mod properties;
pub mod tasks;
pub mod whichkey;

use rune::{Cx, El, col, el, row};

use crate::look::color;
use crate::menu::Layout;
use crate::navigation::Slot;
use crate::window::Scout;

/// How the three columns share the window's width.
const SHARES: [f32; 3] = [2.0, 5.0, 7.0];

fn column_width(index: usize, window: f32) -> f32 {
    (window * SHARES[index] / SHARES.iter().sum::<f32>()).round()
}

pub fn view(s: &Scout, cx: &mut Cx<Scout>) -> El {
    let p = s.look.palette();
    let (width, height) = cx.window_size();
    let rule = || el().w(1.0).h_full().fill(color(p.overlay));
    let parent = columns::column(s, Slot::Parent, p.mantle).w(column_width(0, width) - 1.0);
    let current = columns::column(s, Slot::Current, p.base);
    let mut columns = row().w_full().grow(1.0).min_h(0.0).child(parent).child(rule());
    columns = if s.show_preview || s.shelf.is_open() {
        columns.child(current.w(column_width(1, width) - 1.0)).child(rule()).child(preview::pane(s).grow(1.0))
    } else {
        columns.child(current.grow(1.0))
    };
    let left = column_width(0, width);
    let right = if s.show_preview || s.shelf.is_open() { left + column_width(1, width) - 1.0 } else { width };
    let top = s.look.bar_height();
    let current = [left, top, right - left, height - top - s.look.bar_height() - dialog::bar_height(s)];
    s.menu.layout.set(Layout { window: (width, height), scale: cx.env().scale, current });
    col()
        .w_full()
        .h_full()
        .fill(color(p.base))
        .child(bars::header(s))
        .child(columns)
        .children(dialog::bar(s))
        .children(prompt::bar(s))
        .child(bars::status(s))
        .children(overlays::cards(s, cx))
        .children(prompt::overlay(s, cx).into_iter().flatten())
        .children(dialog::list(s, cx).into_iter().flatten())
        .children(menu::menu(s))
}
