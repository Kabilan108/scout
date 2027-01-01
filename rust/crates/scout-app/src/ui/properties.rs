//! The shelf under the preview. Qt source: PropertiesShelf in overlays.cpp.

use rune::{El, col, row, text};

use crate::look::{Look, color};
use crate::properties::Content;
use crate::ui::card;

const PAD: f32 = 12.0;

pub fn shelf(look: &Look, content: &Content) -> El {
    let p = look.palette();
    let mut header = row()
        .w_full()
        .h(card::header_height(look) - 4.0)
        .px(PAD)
        .center_y()
        .child(text(content.title.as_str()).font(look.bold()).color(color(p.text)).max_w_frac(2.0 / 3.0).truncate_middle());
    if !content.meta.is_empty() {
        header = header
            .child(card::words(look, " · ", p.muted))
            .child(card::words(look, content.meta.as_str(), p.subtext).grow(1.0).min_w(0.0).truncate());
    }
    let labels = content.rows.iter().map(|(label, _)| rune::text::advance(label, look.font())).fold(0.0, f32::max).ceil();
    let rows = content.rows.iter().map(|(label, value)| {
        row()
            .w_full()
            .h(look.row_height())
            .px(PAD)
            .gap(16.0)
            .center_y()
            .child(card::words(look, *label, p.subtext).w(labels))
            .child(card::words(look, value.as_str(), p.text).grow(1.0).min_w(0.0).truncate_middle())
    });
    let height = card::header_height(look) + content.rows.len() as f32 * look.row_height() + 10.0;
    col().key("shelf").w_full().h(height).child(card::rule(look)).child(header.mt(1.0)).children(rows)
}
