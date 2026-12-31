//! Why an action or a bulk rename failed. Qt source: FailureCard in overlays.cpp.

use rune::text::{RichLayoutOptions, measure_lines_with};
use rune::{El, ScrollSpec, col, row};

use super::card::{self, Room};
use super::columns;
use crate::look::Look;
use crate::overlays::Failure;

const WIDEST: f32 = 520.0;

fn wrapped(look: &Look, lines: &[String], width: f32) -> Vec<String> {
    let options = RichLayoutOptions::default().wrap_anywhere();
    let wrap = |line: &String| {
        let parts = measure_lines_with(line, look.font(), Some(width.max(1.0)), options);
        parts.into_iter().map(|(range, _)| line[range].to_owned()).collect::<Vec<_>>()
    };
    lines.iter().flat_map(wrap).collect()
}

pub fn card(look: &Look, failure: &Failure, room: Room) -> El {
    let p = look.palette();
    let width = room.card_width().min(WIDEST);
    let line = card::row_height(look);
    let around = card::header_height(look) + card::footer_height(look);
    let mut lines = wrapped(look, &failure.lines, width - 2.0 * card::PADDING);
    let height = (around + lines.len() as f32 * line).min(room.card_height(4.0));
    // A little more, or rounding could cost the last line of a card that is just high enough.
    let fitting = ((height - around) / line + 0.01).max(0.0) as usize;
    let mut meta = &failure.meta;
    // A short card drops what matters least.
    if let Some(list) = &failure.list {
        if list.cut || lines.len() > fitting {
            meta = &list.meta_if_cut;
        }
        if !list.scrolls {
            lines.truncate(fitting);
        }
    } else {
        lines.drain(..lines.len().saturating_sub(fitting));
    }

    let title = card::words(look, failure.title.as_str(), p.red).grow(1.0).min_w(0.0).truncate();
    let mut header = row().w_full().h(card::header_height(look)).px(card::PADDING).center_y().child(title);
    if !meta.is_empty() {
        header = header.child(card::words(look, meta.as_str(), p.subtext).pl(16.0));
    }
    let output = lines.into_iter().map(|words| row().h(line).center_y().child(card::words(look, words, p.text)));
    let output = col().px(card::PADDING).children(output);
    let output = if failure.list.as_ref().is_some_and(|list| list.scrolls) {
        let list = col().key("failure-list").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(output.w_full());
        columns::scroll_bar(p).fill_viewport(list).w_full().grow(1.0).min_h(0.0)
    } else {
        output.grow(1.0).min_h(0.0)
    };
    let footer = row().h(card::footer_height(look)).px(card::PADDING).center_y().child(card::hint(look, "Esc close"));
    let card = card::frame(look)
        .key("failure")
        .absolute(room.width - card::SHADOW_SIDE - width, room.bottom - card::SHADOW_BOTTOM - height)
        .size(width, height)
        .child(header)
        .child(output)
        .child(footer);
    card::on_any_button(card, |s, tx| {
        tx.instant();
        s.overlays.failure = None;
    })
}
