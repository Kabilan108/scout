//! Drawing. Nothing here changes state except through handlers.

pub mod bars;
pub mod columns;
pub mod icon;

use rune::{Cx, El, col, el, row};

use crate::look::color;
use crate::navigation::Slot;
use crate::window::{SIZE, Scout};

/// The three columns' widths in a window as wide as [`SIZE`], and how they share any difference.
const WIDTHS: [f32; 3] = [160.0, 420.0, 620.0];
const SHARES: [f32; 3] = [2.0, 5.0, 7.0];

fn column_width(index: usize, window: f32) -> f32 {
    let extra = window - SIZE.0;
    if extra >= 0.0 {
        WIDTHS[index] + extra * SHARES[index] / SHARES.iter().sum::<f32>()
    } else {
        WIDTHS[index] * window / SIZE.0
    }
}

pub fn view(s: &Scout, cx: &mut Cx<Scout>) -> El {
    let p = s.look.palette();
    let (width, _) = cx.window_size();
    let rule = || el().w(1.0).h_full().fill(color(p.overlay));
    let parent = columns::column(s, Slot::Parent, p.mantle).w(column_width(0, width) - 1.0);
    let current = columns::column(s, Slot::Current, p.base);
    let mut columns = row().w_full().grow(1.0).min_h(0.0).child(parent).child(rule());
    columns = if s.show_preview {
        columns
            .child(current.w(column_width(1, width) - 1.0))
            .child(rule())
            .child(columns::column(s, Slot::Inside, p.base).grow(1.0))
    } else {
        columns.child(current.grow(1.0))
    };
    col().w_full().h_full().fill(color(p.base)).child(bars::header(s)).child(columns).child(bars::status(s))
}
