//! The bar of a file dialog, under the columns. Owner: U6. Qt source: ChooserBar in chooser.cpp.

use rune::{
    Align, CaretStyle, Cursor, Cx, El, InputPress, KeyEvent, PointerPress, ScrollSpec, SelectionStyle, Shape, Side, Tx,
    WheelEvent, canvas, col, el, row, text_input,
};
use scout_core::chooser;
use scout_core::theme::{Palette, Rgb, mix};

use crate::dialog::{Dialog, Picks};
use crate::look::{Look, color};
use crate::ui::card;
use crate::window::Scout;

/// The name field's key.
pub const NAME: &str = "dialog-name";

const RADIUS: f32 = 4.0;
const SIDE: f32 = 10.0;
const GAP: f32 = 8.0;
const NAME_LABEL: &str = "Name";
/// Between the hint and the name, besides the gap.
const BEFORE_NAME: f32 = 16.0;
/// A shorter piece of the hint says nothing.
const SHORTEST_HINT: f32 = 60.0;
const BUTTON_SIDE: f32 = 14.0;
/// Between a checkbox and its label.
const TICK_GAP: f32 = 6.0;
/// Above and below everything in the bar.
const PADDING: f32 = 6.0;
/// What the name field and the buttons add to a line of text.
const FIELD: f32 = 10.0;
const BUTTON: f32 = 8.0;
/// The arrow of a drop-down, and what is around it and the label.
const ARROW: f32 = 8.0;
const LIST_PADDING: f32 = 4.0;
const LIST_GAP: f32 = 12.0;
/// The most options shown at once; more scroll.
const MAX_OPTIONS: usize = 10;
/// Narrow windows take the room from the hint before anything else gets smaller.
const FIRST: f32 = 1000.0;

pub fn list_key(picks: Picks) -> String {
    match picks {
        Picks::Filter => "dialog-filter".into(),
        Picks::Choice(i) => format!("dialog-choice-{i}"),
    }
}

pub fn option_key(row: usize) -> String {
    format!("dialog-option-{row}")
}

/// 0 in other windows.
pub fn bar_height(s: &Scout) -> f32 {
    let around = |dialog: &Dialog| 2.0 * PADDING + if dialog.name.is_some() { FIELD } else { BUTTON };
    s.dialog.as_ref().map_or(0.0, |dialog| s.look.line_height() + around(dialog) + 1.0)
}

/// What everything but the hint needs, without cutting a label.
fn around_hint(look: &Look, dialog: &Dialog, accept: &str) -> f32 {
    let mut widths = vec![2.0 * SIDE, card::width(look, "Cancel") + 2.0 * BUTTON_SIDE, accept_width(look, accept)];
    if dialog.name.is_some() {
        widths.push(BEFORE_NAME + card::width(look, NAME_LABEL) + GAP + shortest_name(dialog));
    }
    if dialog.filter.is_some() {
        widths.push(drop_down_width(look, dialog, Picks::Filter));
    }
    for (i, choice) in dialog.request.choices.iter().enumerate() {
        let label = card::width(look, &choice.label);
        widths.push(match () {
            () if choice.options.is_empty() => look.line_height() - 1.0 + TICK_GAP + label,
            () if choice.label.is_empty() => drop_down_width(look, dialog, Picks::Choice(i)),
            () => label + GAP + drop_down_width(look, dialog, Picks::Choice(i)),
        });
    }
    widths.iter().sum::<f32>() + GAP * (widths.len() - 1) as f32
}

fn accept_width(look: &Look, label: &str) -> f32 {
    (card::width(look, label) + 2.0 * BUTTON_SIDE).min(100.0)
}

/// The caller's choices leave less for it.
fn shortest_name(dialog: &Dialog) -> f32 {
    if dialog.request.choices.is_empty() { 140.0 } else { 80.0 }
}

pub fn bar(s: &Scout, width: f32) -> Option<El> {
    let dialog = s.dialog.as_ref()?;
    let (look, p) = (&s.look, s.look.palette());
    let (hint, accept) = chooser::labels(&dialog.request, &s.current.path, &s.places.home);
    let mut line = row().key("dialog-bar").w_full().px(SIDE).py(PADDING).gap(GAP).center_y().fill(color(p.mantle));
    let shows_hint = width - around_hint(look, dialog, &accept) >= SHORTEST_HINT;
    let hint = card::words(look, hint, p.subtext).key("dialog-hint").min_w(0.0).shrink_by(FIRST).truncate();
    line = match &dialog.name {
        Some(name) => {
            let label = card::words(look, NAME_LABEL, p.text).min_w(0.0).shrink();
            let label = if shows_hint { line.child(hint).child(label.pl(BEFORE_NAME)) } else { line.child(label) };
            label.child(name_field(look, dialog, name))
        }
        None => line.child(hint.grow(1.0)),
    };
    if dialog.filter.is_some() {
        line = line.child(drop_down(look, dialog, Picks::Filter));
    }
    for (i, choice) in dialog.request.choices.iter().enumerate() {
        if choice.options.is_empty() {
            line = line.child(checkbox(look, &choice.label, i, dialog.choices[i] == "true"));
        } else {
            if !choice.label.is_empty() {
                line = line.child(card::words(look, &choice.label, p.text).min_w(0.0).shrink().truncate());
            }
            line = line.child(drop_down(look, dialog, Picks::Choice(i)));
        }
    }
    let cancel = button(look, "Cancel", false).key("dialog-cancel").on_press(|s: &mut Scout, tx: &mut Tx| s.cancel_dialog(tx));
    let accept = button(look, &accept, true)
        .key("dialog-accept")
        .min_w(accept_width(look, &accept))
        .shrink()
        .on_press(|s: &mut Scout, tx: &mut Tx| s.accept(false, tx));
    let rule = card::rule(look).key("dialog-rule");
    Some(col().w_full().child(rule).child(line.child(cancel).child(accept)))
}

fn name_field(look: &Look, dialog: &Dialog, name: &rune::TextEdit) -> El {
    let p = look.palette();
    let placeholder = "file name";
    let field = text_input(name, look.font())
        .key(NAME)
        .label("Name")
        .single_line()
        .grow(1.0)
        .min_w(0.0)
        .pl(2.0)
        .color(color(p.text))
        .placeholder(placeholder, color(p.muted))
        .caret_color(color(p.text))
        .caret_style(CaretStyle { width: 1.0, ..CaretStyle::default() })
        .selection_style(SelectionStyle::new(color(p.accent)).ink(color(p.base)))
        .on_edit_opt(|s: &mut Scout| s.dialog.as_mut().and_then(|d| d.name.as_mut()))
        .on_input_key(|s: &mut Scout, event: &KeyEvent, tx: &mut Tx| s.name_key(event, tx))
        .on_input_press(|s: &mut Scout, _: &InputPress, _: &mut Tx| {
            s.name_pressed();
            false
        })
        .on_focus_change(|s: &mut Scout, focused, tx: &mut Tx| s.name_focus_changed(focused, tx));
    let edge = if dialog.has_keys() { p.accent } else { p.overlay };
    row()
        .key("dialog-name-box")
        .grow(1.0)
        .min_w(shortest_name(dialog))
        .h(look.line_height() + FIELD)
        .px(9.0)
        .center_y()
        .fill(color(p.base))
        .border(1.0, color(edge))
        .radius(RADIUS)
        .child(field)
}

fn button(look: &Look, label: &str, accepts: bool) -> El {
    let p = look.palette();
    let (bg, hover, ink) = if accepts { (p.accent, lighter(p.accent), p.crust) } else { (p.surface, p.overlay, p.text) };
    let words = card::words(look, label, ink).font(if accepts { look.bold() } else { look.font() });
    row()
        .h(look.line_height() + BUTTON)
        .px(BUTTON_SIDE)
        .center_y()
        .fill(color(bg))
        .hover_fill(color(hover))
        .radius(RADIUS)
        .cursor(Cursor::Pointer)
        .role("button")
        .label(label)
        .preserve_focus_on_press(true)
        .child(words.min_w(0.0).shrink().truncate_middle())
}

/// Under the pointer. Qt source: QColor::lighter(115), which looks nearly the same.
fn lighter(c: Rgb) -> Rgb {
    mix(c, Rgb::WHITE, 0.15)
}

fn drop_down_width(look: &Look, dialog: &Dialog, picks: Picks) -> f32 {
    let widest = dialog.options(picks).0.iter().map(|label| card::width(look, label)).fold(0.0, f32::max);
    widest + ARROW + LIST_GAP + 2.0 * LIST_PADDING
}

fn drop_down(look: &Look, dialog: &Dialog, picks: Picks) -> El {
    let p = look.palette();
    let (options, on) = dialog.options(picks);
    let label = options.get(on).copied().unwrap_or_default();
    row()
        .key(list_key(picks))
        .h(look.row_height())
        .w(drop_down_width(look, dialog, picks))
        .min_w(40.0)
        .shrink()
        .px(LIST_PADDING)
        .center_y()
        .fill(color(p.surface))
        .border(1.0, color(p.overlay))
        .radius(2.0)
        .role("combobox")
        .label(label)
        .preserve_focus_on_press(true)
        .press_on_down()
        .on_press(move |s: &mut Scout, tx: &mut Tx| s.open_list(picks, tx))
        .on_wheel(move |s: &mut Scout, event: WheelEvent, tx: &mut Tx| {
            // Touchpads scroll by accident; only a wheel's notch counts.
            if let Some(notches) = event.ticks.filter(|notches| *notches != 0.0) {
                s.step_option(picks, notches > 0.0, tx);
            }
            true
        })
        .child(card::words(look, label, p.text).grow(1.0).min_w(0.0).truncate())
        .child(arrow(p))
}

fn arrow(p: &Palette) -> El {
    let points = vec![[0.0, 2.0], [ARROW, 2.0], [ARROW / 2.0, 6.0]];
    canvas(Shape::new().fill(points, color(p.subtext))).size(ARROW, ARROW)
}

fn checkbox(look: &Look, label: &str, i: usize, on: bool) -> El {
    let p = look.palette();
    let size = look.line_height() - 1.0;
    let mut square = el().size(size, size).fill(color(p.base)).border(1.0, color(p.overlay)).radius(2.0);
    if on {
        let at = |x: f32, y: f32| [(size * x).round(), (size * y).round()];
        let tick = Shape::new().stroke(vec![at(0.25, 0.5), at(0.42, 0.72), at(0.75, 0.25)], 1.8, color(p.text));
        square = square.child(canvas(tick).size(size, size));
    }
    row()
        .key(format!("dialog-choice-{i}"))
        .h(look.row_height())
        .gap(TICK_GAP)
        .center_y()
        .min_w(size)
        .shrink()
        .role("checkbox")
        .label(label)
        .checked(on)
        .preserve_focus_on_press(true)
        .on_press(move |s: &mut Scout, tx: &mut Tx| s.toggle_choice(i, tx))
        .child(square)
        .child(card::words(look, label, p.text).min_w(0.0).shrink().truncate())
}

/// The open drop-down, over everything else.
pub fn list(s: &Scout, cx: &Cx<Scout>) -> Option<[El; 2]> {
    let dialog = s.dialog.as_ref()?;
    let open = dialog.list?;
    let (look, p) = (&s.look, s.look.palette());
    let (window_width, window_height) = cx.window_size();
    let (options, _) = dialog.options(open.picks);
    let height = card::row_height(look);
    let widest = options.iter().map(|label| card::width(look, label)).fold(0.0, f32::max);
    let room = window_height - 3.0 * look.bar_height() - card::SHADOW_TOP - card::SHADOW_BOTTOM;
    let shown = (options.len().min(MAX_OPTIONS) as f32 * height).min(room.max(height));
    let rows = options.iter().enumerate().map(|(i, label)| {
        let line = row()
            .key(option_key(i))
            .w_full()
            .h(height)
            .px(card::PADDING - 6.0)
            .center_y()
            .radius(6.0)
            .hover_fill(color(p.surface))
            .on_press(move |s: &mut Scout, tx: &mut Tx| s.pick_from_list(i, tx))
            .preserve_focus_on_press(true)
            .child(card::words(look, *label, p.text).min_w(0.0).truncate());
        if i == open.row { line.fill(color(p.surface)) } else { line }
    });
    let list = card::frame(look)
        .key("dialog-list")
        .w((widest + 2.0 * card::PADDING + 2.0).min(window_width - 2.0 * card::SHADOW_SIDE))
        .padding(6.0)
        .child(col().key("dialog-options").w_full().h(shown).scroll(ScrollSpec::default()).children(rows))
        .anchored(list_key(open.picks), Side::Top, Align::Start, 4.0);
    let behind = el()
        .key("dialog-behind")
        .w_full()
        .h_full()
        .absolute(0.0, 0.0)
        .on_background_press(|s: &mut Scout, tx: &mut Tx| s.close_list(tx))
        .press_on_down()
        .preserve_focus_on_press(true)
        .on_secondary_press(|s: &mut Scout, _: PointerPress, tx: &mut Tx| s.close_list(tx))
        .on_wheel(|_: &mut Scout, _: WheelEvent, _: &mut Tx| true);
    Some([behind, list])
}
