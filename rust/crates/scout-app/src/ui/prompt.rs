//! Drawing the open prompt: the bar above the status bar, or the card over the dimmed window. Owner: U1.
//! Qt source: PickerList and Prompt in prompt.cpp, positionOverlays in mainwindow.cpp.

use rune::text::Span;
use rune::{CaretStyle, Cx, El, KeyEvent, PointerPress, SelectionStyle, Tx, WheelEvent, col, el, rich, row, text_input};
use scout_core::entry::EntryKind;
use scout_core::theme::Rgb;

use crate::look::{Look, color};
use crate::prompt::{Item, Picker, Prompt, Style};
use crate::ui::card;
use crate::ui::icon::icon;
use crate::window::Scout;

/// The text field's key.
pub const FIELD: &str = "prompt-field";

const MAX_ROWS: usize = 12;
/// Between the header and a palette.
const DROP: f32 = 28.0;

fn field(look: &Look, prompt: &Prompt) -> El {
    let p = look.palette();
    let selection = SelectionStyle::new(color(p.accent)).ink(color(p.base));
    text_input(&prompt.edit, look.font())
        .key(FIELD)
        .label(if prompt.spec.placeholder.is_empty() { prompt.spec.label.clone() } else { prompt.spec.placeholder.clone() })
        .single_line()
        .grow(1.0)
        .min_w(0.0)
        .pl(3.0)
        .color(color(p.text))
        .placeholder(prompt.spec.placeholder.clone(), color(p.muted))
        .caret_color(color(p.text))
        .caret_style(CaretStyle { width: 1.0, ..CaretStyle::default() })
        .selection_style(selection)
        .on_edit_opt(|s: &mut Scout| s.prompt.as_mut().map(|p| &mut p.edit))
        .on_input_key(|s: &mut Scout, event: &KeyEvent, tx: &mut Tx| s.prompt_key(event, tx))
        .on_input_change(|s: &mut Scout, tx: &mut Tx| s.prompt_changed(tx))
        .on_focus_change(|s: &mut Scout, focused, tx: &mut Tx| {
            if !focused && s.prompt.as_ref().is_some_and(|p| p.style() != Style::Confirm) {
                tx.focus(FIELD, false);
            }
        })
}

fn label(look: &Look, prompt: &Prompt) -> Option<El> {
    let words = &prompt.spec.label;
    (!words.is_empty()).then(|| card::words(look, words, look.palette().accent).pr(8.0))
}

/// 0 without a bar.
pub fn bar_height(s: &Scout) -> f32 {
    let open = s.prompt.as_ref().is_some_and(|p| p.style() == Style::Bar);
    if open { s.look.bar_height() } else { 0.0 }
}

pub fn bar(s: &Scout) -> Option<El> {
    let prompt = s.prompt.as_ref().filter(|p| p.style() == Style::Bar)?;
    let (look, p) = (&s.look, s.look.palette());
    let mut line = row().key("prompt").w_full().h(look.bar_height() - 1.0).px(12.0).center_y();
    line = line.children(label(look, prompt)).child(field(look, prompt));
    if let Some(info) = &prompt.info {
        line = line.child(card::words(look, &info.text, if info.failed { p.red } else { p.subtext }).pl(16.0));
    }
    if !prompt.spec.hint.is_empty() {
        line = line.child(card::hint(look, &prompt.spec.hint).pl(16.0));
    }
    Some(col().key("prompt-bar").w_full().child(card::rule(look)).child(line))
}

/// The dimmed window and the card on it.
pub fn overlay(s: &Scout, cx: &Cx<Scout>) -> Option<[El; 2]> {
    let prompt = s.prompt.as_ref().filter(|p| p.style() != Style::Bar)?;
    let (look, picker) = (&s.look, &prompt.picker);
    let (width, height) = cx.window_size();
    let (top, bottom) = (look.bar_height(), height - look.bar_height());
    let asking = prompt.style() == Style::Confirm;

    let row_height = card::row_height(look);
    let input_height = if asking { 0.0 } else { look.row_height() + 16.0 };
    let titled = !picker.header.is_empty() || !picker.meta.is_empty();
    let header_height = if titled { card::header_height(look) } else { 6.0 };
    let footer_height = if picker.footer.is_empty() { 6.0 } else { card::footer_height(look) + 4.0 };
    let around = input_height + header_height + footer_height;
    let rows = match picker.items().len() {
        0 if picker.empty.is_empty() => 0,
        0 if picker.empty_hint.is_empty() => 1,
        0 => 2,
        n => n.min(MAX_ROWS),
    };
    let most = bottom - top - 24.0 - card::SHADOW_TOP - card::SHADOW_BOTTOM;
    let card_height = (around + rows as f32 * row_height + 4.0).min(most).max(around);
    let visible = (((card_height - around) / row_height) as usize).max(1);
    picker.visible.set(visible);

    let card_width = (if asking { 580.0_f32 } else { 760.0 }).min(width - 2.0 * card::SIDE);
    let left = ((width - card_width) / 2.0).floor();
    let y = if asking {
        let free = bottom - top - card_height - card::SHADOW_TOP - card::SHADOW_BOTTOM;
        top + (free / 2.0).floor().max(0.0) + card::SHADOW_TOP
    } else {
        top + DROP
    };

    let mut list = col().w_full().grow(1.0).min_h(0.0).px(6.0).clip_y();
    if picker.items().is_empty() {
        list = list.children(empty_rows(look, picker));
    }
    let shown = picker.items().iter().enumerate().skip(picker.scroll).take(visible);
    list = list.children(shown.map(|(i, item)| {
        let selected = !picker.inert && i == picker.selected_row();
        item_row(look, item, selected)
            .key(format!("item-{i}"))
            .on_background_press(move |s: &mut Scout, tx: &mut Tx| {
                s.picker_pressed(i, tx);
            })
            .press_on_down()
            .preserve_focus_on_press(true)
    }));

    let mut card = card::frame(look).key("card").w(card_width).h(card_height);
    if !asking {
        let input = row().w_full().h(input_height - 1.0).px(14.0).center_y();
        card = card.child(input.children(label(look, prompt)).child(field(look, prompt))).child(card::rule(look));
    }
    card = card.child(if titled {
        card::header(look, &picker.header, &picker.meta, "").h(header_height - 6.0).mt(2.0).mb(4.0)
    } else {
        el().h(6.0)
    });
    card = card.child(list);
    if !picker.footer.is_empty() {
        card = card.child(card::footer(look, &picker.footer).mb(1.0));
    }
    let card = card.absolute(left, y).on_wheel(|s: &mut Scout, event: WheelEvent, tx: &mut Tx| {
        s.picker_wheel(&event, tx);
        true
    });
    let scrim = card::scrim(look)
        .key("scrim")
        .h(bottom)
        .absolute(0.0, 0.0)
        .on_background_press(|s: &mut Scout, tx: &mut Tx| s.close_prompt(tx))
        .press_on_down()
        .on_secondary_press(|s: &mut Scout, _: PointerPress, tx: &mut Tx| s.close_prompt(tx))
        .on_wheel(|_: &mut Scout, _: WheelEvent, _: &mut Tx| true);
    Some([scrim, card])
}

fn empty_rows(look: &Look, picker: &Picker) -> Vec<El> {
    let p = look.palette();
    let line = |words: &str, c: Rgb| {
        let words = card::words(look, words, c).grow(1.0).truncate_middle();
        row().w_full().h(card::row_height(look)).px(card::PADDING - 6.0).center_y().child(words)
    };
    let mut lines = Vec::new();
    if !picker.empty.is_empty() {
        lines.push(line(&picker.empty, p.text));
        if !picker.empty_hint.is_empty() {
            lines.push(line(&picker.empty_hint, p.subtext));
        }
    }
    lines
}

fn item_row(look: &Look, item: &Item, selected: bool) -> El {
    let p = look.palette();
    let mut line = row().w_full().h(card::row_height(look)).px(card::PADDING - 6.0).center_y();
    if selected {
        line = line.fill(color(p.surface)).radius(6.0);
    }
    if let Some(kind) = item.icon {
        line = line.child(el().pr(8.0).child(icon(kind, (look.line_height() * 0.8).round(), p)));
    }
    let ink = if item.icon == Some(EntryKind::Directory) { p.accent } else { p.text };
    let text = matched(look, &item.text, &item.highlights, ink, selected);
    let mut words = row().grow(1.0).min_w(0.0).center_y();
    words = if item.description.is_empty() {
        // Paths keep their file name.
        words.child(text.grow(1.0).min_w(0.0).truncate_head())
    } else {
        let description = matched(look, &item.description, &item.description_highlights, p.subtext, false);
        words
            .child(el().w_frac(0.55).pr(16.0).child(text.grow(1.0).min_w(0.0).truncate()))
            .child(description.grow(1.0).min_w(0.0).truncate())
    };
    let (right, c) = if item.keys.is_empty() { (&item.hint, p.subtext) } else { (&item.keys, p.yellow) };
    if !right.is_empty() {
        words = words.child(card::words(look, right, c).truncate_middle().max_w_frac(0.35).ml(16.0));
    }
    line.child(words)
}

/// `words` with the characters at `hits` bold and in the match color.
fn matched(look: &Look, words: &str, hits: &[usize], c: Rgb, bold: bool) -> El {
    let yellow = color(look.palette().yellow);
    let mut spans: Vec<Span> = Vec::new();
    let mut hits = hits.iter().copied().peekable();
    for (i, (at, c)) in words.char_indices().enumerate() {
        if hits.next_if_eq(&i).is_none() {
            continue;
        }
        let end = at + c.len_utf8();
        match spans.last_mut() {
            Some(last) if last.end as usize == at => last.end = end as u32,
            _ => spans.push(Span::new(at, end).weight(700.0).color(yellow)),
        }
    }
    rich(words, spans).font(if bold { look.bold() } else { look.font() }).color(color(c)).nowrap()
}
