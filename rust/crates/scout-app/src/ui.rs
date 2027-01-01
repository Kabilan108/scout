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
pub mod splits;
pub mod tasks;
pub mod whichkey;

use rune::{Cx, El, col, el, row};

use crate::look::color;
use crate::menu::Layout;
use crate::navigation::Slot;
use crate::window::Scout;

pub fn view(s: &Scout, cx: &mut Cx<Scout>) -> El {
    s.drawn_by.set(crate::diagnostics::renderer(cx));
    let p = s.look.palette();
    let (width, height) = cx.window_size();
    let rule = || el().w(1.0).h_full().fill(color(p.overlay));
    let with_preview = s.show_preview || s.shelf.is_open();
    let [first, second] = s.splits.lines(width, with_preview);
    let (left, right) = (first + 1.0, second);
    let parent = columns::column(s, Slot::Parent, p.mantle).w(first);
    let current = columns::column(s, Slot::Current, p.base);
    let mut columns = row().w_full().grow(1.0).min_h(0.0).child(parent).child(rule());
    columns = if with_preview {
        columns.child(current.w(right - left)).child(rule()).child(preview::pane(s).grow(1.0))
    } else {
        columns.child(current.grow(1.0))
    };
    let columns = columns.children(splits::handles(s, width, with_preview));
    let top = s.look.bar_height();
    let current = [left, top, right - left, height - top - s.look.bar_height() - dialog::bar_height(s) - prompt::bar_height(s)];
    s.menu.layout.set(Layout { window: (width, height), scale: cx.env().scale, current });
    col()
        .w_full()
        .h_full()
        .fill(color(p.base))
        .child(bars::header(s))
        .child(columns)
        .children(dialog::bar(s, width))
        .children(prompt::bar(s))
        .child(bars::status(s))
        .children(overlays::cards(s, cx))
        .children(prompt::overlay(s, cx).into_iter().flatten())
        .children(dialog::list(s, cx).into_iter().flatten())
        .children(menu::menu(s))
}
