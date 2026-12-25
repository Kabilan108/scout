//! What the keys typed so far may continue with. Qt source: WhichKey in overlays.cpp.

use rune::{El, col, row};
use scout_core::keymap::{Continuation, FAMILIES, KeyMap, key_label};

use super::card::{self, Room};
use crate::look::Look;

/// Between a key and what it does.
const KEY_GAP: f32 = 14.0;
const COLUMN_GAP: f32 = 28.0;
const WIDEST_LABEL: f32 = 300.0;

struct Layout {
    columns: usize,
    rows: usize,
    key_width: f32,
    column_width: f32,
    /// Entries that don't fit.
    hidden: usize,
}

fn layout(look: &Look, items: &[Continuation], labels: &[String], room: Room) -> Layout {
    let widest = |widths: &mut dyn Iterator<Item = f32>| widths.fold(0.0, f32::max);
    let key_width = widest(&mut labels.iter().map(|key| card::width(look, key)));
    let label_width = widest(&mut items.iter().map(|item| card::width(look, &item.label)));
    let natural = key_width + KEY_GAP + label_width.min(WIDEST_LABEL);
    let inner = (room.card_width() - 2.0 * card::PADDING).max(0.0);
    let columns = if items.len() > 6 && inner >= 2.0 * natural + COLUMN_GAP { 2 } else { 1 };
    let widest_column = if columns == 2 { ((inner - COLUMN_GAP) / 2.0).floor() } else { inner };
    let fitting = (room.card_height(4.0) - card::header_height(look) - 8.0) / card::row_height(look);
    let rows = items.len().div_ceil(columns).min((fitting.max(1.0)) as usize);
    // The last slot turns into the "+N more" line.
    let slots = columns * rows;
    let hidden = if items.len() > slots { items.len() + 1 - slots } else { 0 };
    let column_width = natural.min(widest_column).max(1.0);
    Layout { columns, rows, key_width: key_width.min(column_width), column_width, hidden }
}

/// `None` when nothing can follow.
pub fn card(look: &Look, keys: &KeyMap, room: Room) -> Option<El> {
    let p = look.palette();
    let items = keys.continuations();
    if items.is_empty() {
        return None;
    }
    let labels: Vec<String> = items.iter().map(|item| key_label(std::slice::from_ref(&item.key))).collect();
    let prefix = keys.pending_display();
    let typed = keys.pending_keys().concat();
    let family = FAMILIES.iter().find(|(key, _)| *key == typed).map_or("", |(_, family)| family);
    let l = layout(look, &items, &labels, room);

    let height = card::row_height(look);
    let shown = items.len() - l.hidden;
    let label_width = (l.column_width - l.key_width - KEY_GAP).max(0.0);
    let mut slots: Vec<El> = items[..shown]
        .iter()
        .zip(&labels)
        .map(|(item, key)| {
            let c = if item.is_prefix { p.subtext } else { p.text };
            row()
                .h(height)
                .center_y()
                .gap(KEY_GAP)
                .child(card::words(look, key.as_str(), p.yellow).w(l.key_width).truncate())
                .child(card::words(look, item.label.as_str(), c).w(label_width).truncate())
        })
        .collect();
    if l.hidden > 0 {
        let more = card::words(look, format!("+{} more", l.hidden), p.subtext).w(l.column_width).truncate();
        slots.push(row().h(height).center_y().child(more));
    }
    let mut columns = row().px(card::PADDING).gap(COLUMN_GAP);
    let mut slots = slots.into_iter();
    for _ in 0..l.columns {
        columns = columns.child(col().w(l.column_width).children(slots.by_ref().take(l.rows)));
    }

    let list_width = l.columns as f32 * (l.column_width + COLUMN_GAP) - COLUMN_GAP;
    let header_width = card::width(look, &format!("{prefix} · {family}"));
    let width = (list_width.max(header_width) + 2.0 * card::PADDING).min(room.card_width());
    let body = (card::header_height(look) + l.rows as f32 * height + 8.0).min(room.card_height(4.0));
    let top = (room.bottom - card::SHADOW_BOTTOM - body).max(room.top + card::SHADOW_TOP);
    let card = card::frame(look)
        .key("which-key")
        .absolute(room.centered(width), top)
        .size(width, body)
        .child(card::header(look, family, "", &prefix))
        .child(columns);
    Some(card)
}
