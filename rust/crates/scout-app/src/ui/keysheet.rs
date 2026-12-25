//! The cheat sheet: groups of bindings, each in its own box. Qt source: KeyMapSheet in overlays.cpp.

use rune::{El, ScrollSpec, col, el, row, text};
use scout_core::keymap::{SheetGroup, SheetRow};
use scout_core::theme::Rgb;

use super::card::{self, Room};
use crate::look::{Look, color};
use crate::overlays::Sheet;

pub const SCROLLER: &str = "key-map-groups";
/// Between boxes.
const GAP: f32 = 12.0;
/// Inside a box.
const INSET: f32 = 12.0;
/// Between a key and what it does.
const KEY_GAP: f32 = 14.0;
const WIDEST_KEYS: f32 = 150.0;
const WIDEST_DESCRIPTION: f32 = 260.0;

fn intro_height(look: &Look) -> f32 {
    3.0 * card::row_height(look) + 10.0
}

/// The sheet's height without the part that scrolls.
pub fn around_content(look: &Look) -> f32 {
    card::header_height(look) + intro_height(look) + 6.0 + card::footer_height(look)
}

/// Text widths the boxes are laid out by.
struct Widths {
    keys: f32,
    group: f32,
}

impl Widths {
    fn of(look: &Look, groups: &[SheetGroup]) -> Self {
        let widest = |label: &dyn Fn(&SheetRow) -> f32| groups.iter().flat_map(|g| &g.rows).map(label).fold(0.0, f32::max);
        let keys = widest(&|row| card::width(look, &row.key_labels.join(" "))).min(WIDEST_KEYS);
        let description = widest(&|row| card::width(look, &row.description)).min(WIDEST_DESCRIPTION);
        Self { keys, group: (keys + KEY_GAP + description + 24.0).clamp(200.0, 440.0) }
    }
}

/// A row's keys, packed onto as many lines as the key column needs.
fn key_lines(look: &Look, row: &SheetRow, width: f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for key in row.key_labels.iter().flat_map(|label| label.split(' ')).filter(|key| !key.is_empty()) {
        let longer = lines.last().map(|line| format!("{line} {key}")).filter(|line| card::width(look, line) <= width);
        match (longer, lines.last_mut()) {
            (Some(longer), Some(last)) => *last = longer,
            _ => lines.push(key.to_owned()),
        }
    }
    if lines.is_empty() { vec![String::new()] } else { lines }
}

struct Box<'a> {
    group: &'a SheetGroup,
    keys: Vec<Vec<String>>,
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

/// The boxes, and how tall they are together.
fn place<'a>(look: &Look, groups: &'a [SheetGroup], widths: &Widths, inner: f32) -> (Vec<Box<'a>>, f32) {
    let columns = ((inner + GAP) / (widths.group + GAP)).floor().max(1.0);
    let width = ((inner - (columns - 1.0) * GAP) / columns).floor();
    let mut heights = vec![0.0_f32; columns as usize];
    let mut boxes = Vec::new();
    for group in groups {
        // Shortest column first keeps the boxes evenly stacked.
        let mut column = 0;
        for (i, height) in heights.iter().enumerate() {
            if *height < heights[column] {
                column = i;
            }
        }
        let keys: Vec<Vec<String>> = group.rows.iter().map(|row| key_lines(look, row, widths.keys)).collect();
        let lines: usize = keys.iter().map(Vec::len).sum();
        let height = card::header_height(look) - 4.0 + lines as f32 * card::row_height(look) + 8.0;
        boxes.push(Box { group, keys, left: column as f32 * (width + GAP), top: heights[column], width, height });
        heights[column] += height + GAP;
    }
    (boxes, (heights.into_iter().fold(0.0, f32::max) - GAP).max(0.0))
}

pub fn card(look: &Look, sheet: &Sheet, room: Room) -> El {
    let widths = Widths::of(look, &sheet.groups);
    let wide = |columns: f32| columns * widths.group + (columns - 1.0) * GAP + 2.0 * card::PADDING;
    let columns = [4.0, 3.0, 2.0].into_iter().find(|n| wide(*n) <= room.card_width()).unwrap_or(1.0);
    let width = wide(columns).min(room.card_width());
    let inner = (width - 2.0 * card::PADDING).max(0.0);
    let (boxes, content) = place(look, &sheet.groups, &widths, inner);
    let height = (around_content(look) + content + 6.0).min(room.card_height(24.0));
    let shown = (height - around_content(look)).max(0.0);
    let count: usize = sheet.groups.iter().map(|g| g.rows.len()).sum();

    let boxes = boxes.into_iter().map(|b| group_box(look, b, widths.keys));
    let groups = el()
        .key(SCROLLER)
        .w(inner)
        .h(shown)
        .scroll(ScrollSpec::default())
        .on_scroll_offset(sheet.watch_scrolling())
        .child(el().w(inner).h(content).children(boxes));
    card::frame(look)
        .key("key-map")
        .absolute(room.centered(width), room.top + 16.0)
        .size(width, height)
        .child(card::header(look, "Key map", &format!("{count} bindings"), ""))
        .child(intro(look, sheet, inner))
        .child(row().px(card::PADDING).h(shown + 6.0).child(groups))
        .child(card::footer(look, if content > shown { "j/k scroll · Esc close" } else { "Esc close" }))
}

fn intro(look: &Look, sheet: &Sheet, inner: f32) -> El {
    let p = look.palette();
    let line = |runs: Vec<(String, Rgb)>| {
        let runs = runs.into_iter().map(|(words, c)| card::words(look, words, c));
        row().w(inner).h(card::row_height(look)).center_y().clip_x().children(runs)
    };
    let mut families = Vec::new();
    for (i, (key, family)) in sheet.families.iter().enumerate() {
        if i > 0 {
            families.push((" · ".to_owned(), p.muted));
        }
        families.push(((*key).to_owned(), p.yellow));
        families.push((format!(" {family}"), p.subtext));
    }
    col()
        .h(intro_height(look))
        .px(card::PADDING)
        .child(line(vec![
            ("How keys work: ".into(), p.text),
            ("a key acts on the cursor, or on the marked items if there are any.".into(), p.subtext),
        ]))
        .child(line(vec![("A number first repeats it (5j). Prefix keys open a family:".into(), p.subtext)]))
        .child(line(families))
}

fn group_box(look: &Look, b: Box, key_width: f32) -> El {
    let p = look.palette();
    let height = card::row_height(look);
    let key_width = key_width.min(b.width - 2.0 * INSET).max(0.0);
    let description_width = (b.width - 1.0 - 2.0 * INSET - key_width - KEY_GAP).max(0.0);
    let title = text(b.group.title.as_str()).font(look.bold()).color(color(p.text)).min_w(0.0).truncate();
    let rows = b.group.rows.iter().zip(b.keys).map(|(entry, keys)| {
        let keys = keys
            .into_iter()
            .map(|line| row().h(height).center_y().child(card::words(look, line, p.yellow).w(key_width).truncate()));
        let description = card::words(look, entry.description.as_str(), p.text).w(description_width).truncate();
        row().gap(KEY_GAP).child(col().w(key_width).children(keys)).child(row().h(height).center_y().child(description))
    });
    col()
        .absolute(b.left, b.top)
        .size(b.width, b.height)
        .px(INSET)
        .radius(8.0)
        .fill(color(p.base))
        .border(1.0, color(p.overlay))
        .child(row().h(card::header_height(look) - 4.0).pt(2.0).center_y().child(title))
        .children(rows)
}
