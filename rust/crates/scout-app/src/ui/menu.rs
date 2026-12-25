//! Drawing the right-click menu. Owner: U5. Qt source: the QMenu rules in theme.cpp.

use rune::{El, PointerEvent, PointerPress, ScrollSpec, Shape, SurfaceFit, Tx, canvas, col, el, row, text};
use scout_core::theme::Rgb;

use crate::look::color;
use crate::menu::{Does, List, Open, Part, Row};
use crate::window::Scout;

/// An action's icon is this wide and high.
pub const ICON: f32 = 16.0;
/// From the middle column's left side to a menu opened with a key.
pub const KEY_INDENT: f32 = 24.0;

const BORDER: f32 = 1.0;
const PADDING: f32 = 4.0;
/// Inside a row, above and below, and at the sides.
const ROW_PADDING: (f32, f32) = (4.0, 18.0);
/// Between the names and the keys.
const GAP: f32 = 12.0;
const DIVIDER: f32 = 9.0;
const DIVIDER_SIDE: f32 = 6.0;
const FRAME: f32 = BORDER + PADDING;

pub fn key(part: Part) -> &'static str {
    match part {
        Part::Main => "menu",
        Part::Apps => "menu-apps",
    }
}

/// Where everything in a menu goes, counted from the top left of its first row.
pub struct Measured {
    pub tops: Vec<f32>,
    pub heights: Vec<f32>,
    /// With the frame.
    pub size: (f32, f32),
    labels: f32,
    icons: bool,
}

fn width(s: &Scout, words: &str) -> f32 {
    rune::text::measure(words, &[], s.look.font(), None).0.ceil()
}

/// The icon to draw or wait for; one that can't be read takes no space.
fn has_icon(s: &Scout, row: &Row) -> bool {
    row.icon.as_ref().is_some_and(|icon| !matches!(s.menu.icons.get(&s.icon_key(icon)), Some(None)))
}

pub fn measure(s: &Scout, list: &List) -> Measured {
    let widest = |words: fn(&Row) -> &str| list.rows.iter().map(|r| width(s, words(r))).fold(0.0, f32::max);
    let (labels, keys) = (widest(|r| &r.label), widest(|r| &r.keys));
    let mut top = 0.0;
    let (mut tops, mut heights) = (Vec::new(), Vec::new());
    for row in &list.rows {
        let height = match &row.does {
            None => DIVIDER,
            Some(_) if has_icon(s, row) => s.look.line_height().max(ICON) + 2.0 * ROW_PADDING.0,
            Some(_) => s.look.line_height() + 2.0 * ROW_PADDING.0,
        };
        tops.push(top);
        heights.push(height);
        top += height;
    }
    let icons = list.rows.iter().any(|r| has_icon(s, r));
    let inner = if icons { ICON + PADDING } else { 0.0 } + labels + if keys > 0.0 { GAP + keys } else { 0.0 };
    Measured { tops, heights, size: (inner + 2.0 * (ROW_PADDING.1 + FRAME), top + 2.0 * FRAME), labels, icons }
}

/// Where a menu of this size goes: from the point to the right and down, or the other way without the
/// space, or as far as the window goes.
fn place(at: (f32, f32), size: (f32, f32), window: (f32, f32)) -> (f32, f32) {
    let along = |at: f32, size: f32, window: f32| {
        if at + size <= window {
            at
        } else if at >= size {
            at - size
        } else {
            (window - size).max(0.0)
        }
    };
    (along(at.0, size.0, window.0), along(at.1, size.1, window.1))
}

/// Beside its row, on the right if it fits there.
fn place_submenu(row: [f32; 3], size: (f32, f32), window: (f32, f32)) -> (f32, f32) {
    let [left, right, top] = row;
    let x = if right + size.0 <= window.0 {
        right
    } else if left >= size.0 {
        left - size.0
    } else {
        (window.0 - size.0).max(0.0)
    };
    (x, top.min(window.1 - size.1).max(0.0))
}

pub fn menu(s: &Scout) -> Vec<El> {
    let Some(open) = &s.menu.open else { return Vec::new() };
    let window = s.menu.layout.get().window;
    let behind = el()
        .key("menu-behind")
        .absolute(0.0, 0.0)
        .size(window.0, window.1)
        .on_press(|s: &mut Scout, tx: &mut Tx| s.close_menu(tx))
        .press_on_down()
        .on_secondary_press(|s: &mut Scout, at: PointerPress, tx| s.menu_elsewhere((at.x, at.y), tx))
        .on_wheel(|_: &mut Scout, _, _| true);
    let main = measure(s, &open.main);
    let at = place(open.at, main.size, window);
    let mut layers = vec![behind, panel(s, open, Part::Main, &main, at, window)];
    if let Some(row) = open.main.selected.filter(|_| open.submenu) {
        let top = at.1 + FRAME + main.tops[row] - open.main.viewport.offset.get();
        let apps = measure(s, &open.apps);
        let at = place_submenu([at.0 + FRAME, at.0 + main.size.0 - FRAME, top], apps.size, window);
        layers.push(panel(s, open, Part::Apps, &apps, at, window));
    }
    layers
}

fn panel(s: &Scout, open: &Open, part: Part, measured: &Measured, at: (f32, f32), window: (f32, f32)) -> El {
    let p = s.look.palette();
    let list = open.list(part);
    let viewport = list.viewport.clone();
    let rows = list.rows.iter().enumerate().map(|(i, row)| line(s, list, part, i, row, measured));
    let shown = (measured.size.1.min(window.1) - 2.0 * FRAME).max(0.0);
    let body = col()
        .key(key(part))
        .w_full()
        .h(shown)
        .scroll(ScrollSpec::default())
        .on_scroll_offset(move |at| {
            viewport.height.set(at.viewport[1]);
            viewport.offset.set(at.offset[1]);
        })
        .child(col().w_full().children(rows));
    // Takes the presses between the rows.
    el().absolute(at.0, at.1)
        .size(measured.size.0, shown + 2.0 * FRAME)
        .fill(color(p.mantle))
        .border(BORDER, color(p.overlay))
        .px(FRAME)
        .py(FRAME)
        .on_press(|_: &mut Scout, tx: &mut Tx| tx.live_only())
        .on_secondary_press(|_: &mut Scout, _, tx| tx.live_only())
        .child(body)
}

fn line(s: &Scout, list: &List, part: Part, i: usize, item: &Row, measured: &Measured) -> El {
    let p = s.look.palette();
    let height = measured.heights[i];
    let Some(does) = &item.does else {
        let rule = el().w_full().h(1.0).fill(color(p.overlay));
        return el().w_full().h(height).px(DIVIDER_SIDE).center_y().child(rule);
    };
    let selected = list.selected == Some(i);
    let ink = if item.enabled { p.text } else { p.muted };
    let words = |words: &str, c: Rgb| text(words.to_owned()).font(s.look.font()).color(color(c)).nowrap();
    let mut line = row().key(format!("{}-{i}", key(part))).w_full().h(height).radius(4.0).center_y().px(ROW_PADDING.1);
    if selected {
        line = line.fill(color(p.surface));
    }
    if measured.icons {
        line = line.pl(ROW_PADDING.1 + ICON + PADDING);
        let pixels = item.icon.as_ref().and_then(|icon| s.menu.icons.get(&s.icon_key(icon))?.as_ref());
        if let Some(pixels) = pixels {
            let icon = el().size(ICON, ICON).pixels_fit(pixels, SurfaceFit::Fit).absolute(0.0, (height - ICON) / 2.0);
            line = line.child(if item.enabled { icon } else { icon.opacity(0.5) });
        }
    }
    line = line.child(words(&item.label, ink).w(measured.labels + GAP)).child(words(&item.keys, ink));
    if *does == Does::OpensSubmenu {
        let arrow = Shape::new().fill(vec![[0.0, 0.0], [4.0, 4.0], [0.0, 8.0]], color(p.subtext));
        let left = measured.size.0 - 2.0 * FRAME - 13.0;
        line = line.child(canvas(arrow).size(4.0, 8.0).absolute(left, (height - 8.0) / 2.0));
    }
    line.on_press(move |s: &mut Scout, tx: &mut Tx| s.choose_in_menu(part, i, tx))
        .on_secondary_press(move |s: &mut Scout, _, tx| s.choose_in_menu(part, i, tx))
        .on_pointer_move_local(move |s: &mut Scout, _: PointerEvent, tx| s.menu_pointed(part, i, tx))
        .on_hover_change(move |s: &mut Scout, inside, tx| {
            if !inside {
                s.menu_left(part, i, tx);
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_stay_inside_the_window() {
        let window = (1000.0, 700.0);
        assert_eq!(place((100.0, 50.0), (230.0, 330.0), window), (100.0, 50.0));
        assert_eq!(place((990.0, 690.0), (230.0, 330.0), window), (760.0, 360.0));
        assert_eq!(place((200.0, 100.0), (230.0, 330.0), (300.0, 200.0)), (70.0, 0.0));
        assert_eq!(place_submenu([105.0, 325.0, 80.0], (170.0, 60.0), window), (325.0, 80.0));
        assert_eq!(place_submenu([705.0, 925.0, 680.0], (170.0, 60.0), window), (535.0, 640.0));
        assert_eq!(place_submenu([5.0, 225.0, 80.0], (170.0, 60.0), (300.0, 100.0)), (130.0, 40.0));
    }
}
