//! A column of files. Qt source: EntryDelegate::paint in columnview.cpp.

use std::hash::{DefaultHasher, Hash, Hasher};

use rune::text::TextHighlight;
use rune::{El, GrowthSpec, ScrollSpec, Tx, col, el, memo, row, text};
use rune_kit::ScrollBarStyle;
use scout_core::display_name;
use scout_core::entry::{EntryKind, FileEntry, human_size};
use scout_core::theme::{Palette, Rgb, mix, readable};

use crate::drag;
use crate::folder::{Emptiness, Folder};
use crate::look::color;
use crate::navigation::Slot;
use crate::ui::card;
use crate::ui::icon::icon;
use crate::window::Scout;

/// The width of a scroll bar.
pub const BAR: f32 = 8.0;

/// How much of a list stays built above and below the screen, in screens. Every row of it is built and laid out again
/// with each move of the cursor.
const OVERSCAN: f32 = 0.25;
/// The list builds further rows when it is scrolled this close to the last one it has.
const EDGE: f32 = 0.1;

/// A thin thumb, there whenever the content overflows.
pub fn scroll_bar(p: &Palette) -> ScrollBarStyle {
    ScrollBarStyle::native(color(p.overlay), color(p.overlay))
        .inside()
        .always_visible()
        .webkit_parts(BAR, 1.0, 0.0)
        .min_thumb(24.0)
}

pub fn key(slot: Slot) -> &'static str {
    match slot {
        Slot::Parent => "parent",
        Slot::Current => "current",
        Slot::Inside => "inside",
    }
}

fn folder(s: &Scout, slot: Slot) -> &Folder {
    match slot {
        Slot::Parent => &s.parent,
        Slot::Current => &s.current,
        Slot::Inside => &s.inside,
    }
}

pub fn column(s: &Scout, slot: Slot, bg: Rgb) -> El {
    let shown = folder(s, slot);
    let p = s.look.palette();
    let mut base = col().key(format!("{}-column", key(slot))).h_full().min_w(0.0).clip_soft(0.0).fill(color(bg));
    if !shown.path.as_os_str().is_empty() {
        base = drag::takes_drops(base, &shown.path);
    }
    if matches!(slot, Slot::Current) {
        base = base.on_secondary_press(|s: &mut Scout, at, tx| s.open_menu(None, (at.x, at.y), tx));
    }
    let note =
        |words: String, c: Rgb| el().px(12.0).py(8.0).w_full().child(text(words).font(s.look.font()).color(color(c)).wrap());
    // Also without rows, or going back to a folder would count on the height the column had before.
    let (viewport, area) = (shown.viewport.clone(), shown.viewport.clone());
    let base = base.on_layout_tx(move |s: &mut Scout, [_, _, _, height], tx| {
        let same = area.height.replace(height) == height;
        if s.folder(slot).scroll_waits {
            s.scroll_to_cursor(slot, tx);
        } else if same {
            tx.live_only();
            return;
        }
        tx.instant();
    });
    match shown.emptiness() {
        Emptiness::Error(error) => base.child(note(error, p.red)),
        Emptiness::Message(words) => base.child(note(words.into(), p.subtext)),
        Emptiness::Loading => base,
        Emptiness::Rows => {
            let height = s.look.row_height();
            let (version, cursor) = (shown.version, shown.cursor);
            let painted = appearance(s, bg);
            // The bar takes its room from the rows, as in Qt.
            let overflows = viewport.height.get() > 0.0 && shown.len() as f32 * height > viewport.height.get();
            let list = col()
                .key(key(slot))
                .scroll(ScrollSpec::default())
                .on_scroll_offset(move |at| {
                    viewport.width.set(at.viewport[0]);
                    viewport.height.set(at.viewport[1]);
                    viewport.offset.set(at.offset[1]);
                })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .pr(if overflows { BAR } else { 0.0 })
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            shown.len(),
                            height,
                            |_: &Scout, i| i.to_string().into(),
                            move |s: &Scout, i| {
                                let shown = folder(s, slot);
                                let Some(entry) = shown.entry(i) else { return el().h(height) };
                                let state = RowState::of(s, slot, entry, i == cursor);
                                // The version stands for the entry and its place, which the row's handlers keep.
                                let inputs = (shown.version, state, searched(s, slot), painted);
                                memo(format!("{}-{i}", key(slot)), inputs, || entry_row(s, slot, entry, i, state, bg))
                            },
                        )
                        .virtual_rows_version(version)
                        .virtual_overscan(OVERSCAN, EDGE)
                        .virtual_row_heights(move |_: &Scout, _| height)
                        .virtual_row_heights_version(height.to_bits()),
                );
            base.child(scroll_bar(p).fill_viewport(list).grow(1.0).w_full().min_h(0.0))
        }
    }
}

pub fn name_color(entry: &FileEntry, kind: EntryKind, marked: bool, bg: Rgb, p: &Palette) -> Rgb {
    let c = match kind {
        _ if marked => return p.yellow,
        EntryKind::Directory => p.accent,
        EntryKind::Executable => p.green,
        EntryKind::Broken => p.red,
        _ if entry.is_symlink => p.cyan,
        _ => p.text,
    };
    // Dimmed, but never below readable contrast.
    if entry.is_hidden() { readable(mix(c, bg, 0.35), &[bg], c) } else { c }
}

/// The colors and the font of everything drawn on `bg`, as one number.
pub fn appearance(s: &Scout, bg: Rgb) -> u64 {
    let mut hasher = DefaultHasher::new();
    (s.look.palette(), bg, s.look.family, s.look.text_size().to_bits(), s.look.line_height().to_bits()).hash(&mut hasher);
    hasher.finish()
}

/// What can change in a row while its folder's rows stay the same.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct RowState {
    at_cursor: bool,
    marked: bool,
    under_drag: bool,
}

impl RowState {
    fn of(s: &Scout, slot: Slot, entry: &FileEntry, at_cursor: bool) -> Self {
        let under_drag = s.drag.over.as_ref().is_some_and(|(over, path)| *over == slot && *path == entry.path);
        Self { at_cursor, marked: s.marks.contains(&entry.path), under_drag }
    }
}

/// What lights up in the rows, and the width that says how much of a name does.
fn searched(s: &Scout, slot: Slot) -> Option<(&str, u32)> {
    let shown = &s.search.shown;
    (matches!(slot, Slot::Current) && !shown.is_empty()).then(|| (shown.pattern(), s.current.viewport.width.get().to_bits()))
}

/// Used again until something changes in what [`column`] hands to `memo`. Whatever a row shows, or its handlers keep,
/// has to be in there.
fn entry_row(s: &Scout, slot: Slot, entry: &FileEntry, i: usize, state: RowState, bg: Rgb) -> El {
    let p = s.look.palette();
    let kind = EntryKind::of(entry);
    let RowState { at_cursor, marked, under_drag } = state;
    let row_bg = if at_cursor || under_drag { p.surface } else { bg };
    let size = if entry.is_dir { String::new() } else { human_size(entry.size) };
    let right = match (entry.is_symlink, size.is_empty()) {
        (true, true) => "→".into(),
        (true, false) => format!("→ {size}"),
        (false, _) => size,
    };
    let icon_size = (s.look.line_height() * 0.8).round();
    let mut line = row().w_full().h(s.look.row_height() - 1.0).radius(4.0).center_y().pl(8.0).pr(4.0).gap(6.0);
    if under_drag {
        line = line.fill(color(p.surface)).border(1.5, color(p.accent)).border_dash(7.5, 1.5);
    } else if at_cursor {
        line = line.fill(color(p.surface));
        if matches!(slot, Slot::Current) {
            line = line.border(1.2, color(p.accent));
        }
    }
    let name = display_name(&entry.name);
    let hit = if matches!(slot, Slot::Current) { s.search.shown.find(&name) } else { None };
    // Just the match when the name is shown whole, else all of it.
    let hit = hit.map(|range| {
        let beside = if right.is_empty() { 0.0 } else { card::width(&s.look, &right) + 6.0 };
        let room = s.current.viewport.width.get() - icon_size - beside - 24.0;
        if card::width(&s.look, &name) > room { 0..name.len() } else { range }
    });
    let mut name = text(name)
        .font(s.look.font())
        .color(color(name_color(entry, kind, marked, row_bg, p)))
        .grow(1.0)
        .min_w(0.0)
        .truncate_middle();
    if let Some(range) = hit {
        let tint = TextHighlight::new(range, color(p.search_tint(row_bg))).color(color(p.yellow));
        name = name.text_highlight(tint.pad(2.0).vpad(0.0).radius(3.0));
    }
    line = line.child(icon(kind, icon_size, p)).child(name);
    if !right.is_empty() {
        line = line.child(text(right).font(s.look.font()).color(color(p.subtext)).nowrap());
    }
    if marked {
        let height = s.look.row_height() - 7.0;
        line = line.child(el().w(3.0).h(height).radius(1.5).fill(color(p.yellow)).absolute(1.0, 3.0));
    }
    let line = el()
        .w_full()
        .h(s.look.row_height())
        .px(3.0)
        .center_y()
        .child(line)
        .on_press(move |s: &mut Scout, tx: &mut Tx| s.pressed(slot, i, tx));
    let mut line = drag::draggable_row(line, slot, &entry.path);
    if matches!(slot, Slot::Current) {
        line = line.on_secondary_press(move |s: &mut Scout, at, tx| s.open_menu(Some(i), (at.x, at.y), tx));
    }
    if entry.is_dir { drag::takes_drops_in_row(line, slot, &entry.path) } else { line }
}

impl Scout {
    fn pressed(&mut self, slot: Slot, i: usize, tx: &mut Tx) {
        self.no_drag(tx);
        self.settle(tx);
        let Some(entry) = folder(self, slot).entry(i).cloned() else { return };
        let twice = tx.press_clicks() == 2;
        match slot {
            Slot::Parent if entry.is_dir => {
                self.cd(&entry.path, None, true, tx);
            }
            Slot::Current if tx.mods().ctrl => {
                self.end_visual(tx);
                self.marks.toggle(&entry.path);
            }
            Slot::Current if tx.mods().shift => {
                self.end_visual(tx);
                let from = self.current.cursor;
                let range = from.min(i)..=from.max(i);
                self.marks.add(range.filter_map(|r| self.current.entry(r)).map(|e| e.path.clone()));
                self.set_cursor(i as i64, tx);
            }
            Slot::Current => {
                self.set_cursor(i as i64, tx);
                if twice {
                    self.end_visual(tx);
                    self.enter(tx);
                }
            }
            Slot::Inside if twice && entry.is_dir => {
                self.cd(&entry.path, None, true, tx);
            }
            Slot::Parent | Slot::Inside => {
                if let Some(parent) = entry.path.parent() {
                    self.cd(parent, Some(&entry.name), true, tx);
                }
            }
        }
    }
}
