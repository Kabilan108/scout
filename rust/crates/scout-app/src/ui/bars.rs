//! The header and the status bar. Qt source: HeaderBar and StatusBar in overlays.cpp.

use rune::text::{MiddleTruncate, fit_middle};
use rune::tok::TextStyle;
use rune::{El, Tx, col, el, row, text};
use scout_core::display_name;

use crate::look::color;
use crate::status::Level;
use crate::ui::drag;
use crate::window::Scout;

pub fn header(s: &Scout) -> El {
    let p = s.look.palette();
    let mut folder = s.current.path.display().to_string();
    if !folder.ends_with('/') {
        folder.push('/');
    }
    let name = s.current.at_cursor().map(|e| display_name(&e.name)).unwrap_or_default();
    // The folder gives way first, down to a few characters, and then the name.
    let least = if folder.chars().count() > 8 { 40.0 } else { 0.0 };
    let path = row()
        .key("path")
        .w(0.0)
        .grow(1.0)
        .min_w(60.0)
        .h(s.look.bar_height() - 1.0)
        .center_y()
        .child(text(folder).font(s.look.font()).color(color(p.accent)).shrink_by(10_000.0).min_w(least).truncate_head())
        .child(text(name).font(s.look.bold()).color(color(p.text)).shrink().truncate_middle());
    row()
        .key("header")
        .w_full()
        .h(s.look.bar_height())
        .pl(12.0)
        .child(rule(s).absolute(0.0, s.look.bar_height() - 1.0))
        .child(path)
        .child(tabs(s).ml(12.0))
}

const LONGEST_LABEL: f32 = 140.0;

/// Cut here and not by the layout, which would leave the tab as wide as the uncut label.
fn shortened(label: &str, font: TextStyle) -> String {
    let fit = fit_middle(label, font, LONGEST_LABEL, &MiddleTruncate::DEFAULT);
    if fit.truncated { format!("{}…{}", &label[..fit.head], &label[fit.tail..]) } else { label.to_owned() }
}

fn tabs(s: &Scout) -> El {
    let p = s.look.palette();
    let height = s.look.bar_height();
    let tab = |(i, label): (usize, String)| {
        let active = i == s.tabs.active();
        let (font, c) = if active { (s.look.bold(), p.text) } else { (s.look.font(), p.subtext) };
        let mut words = row()
            .h(height)
            .pb(1.0)
            .center_y()
            .child(text(format!("{} ", i + 1)).font(s.look.font()).color(color(p.muted)).nowrap())
            .child(text(shortened(&label, font)).font(font).color(color(c)).nowrap());
        if active {
            words = words.child(el().absolute(0.0, height - 2.0).w_full().h(2.0).fill(color(p.accent)));
        }
        let tab = row().key(format!("tab-{}", i + 1)).px(10.0).child(words);
        tab.press_on_down().on_press(move |s: &mut Scout, tx: &mut Tx| s.press_tab(i, tx))
    };
    // With more tabs than fit, the first ones are cut off.
    row()
        .key("tabs")
        .h(height)
        .pr(8.0)
        .gap(2.0)
        .shrink()
        .justify_end()
        .clip_x()
        .children(s.tab_labels().into_iter().enumerate().map(tab))
}

pub fn status(s: &Scout) -> El {
    let p = s.look.palette();
    let words = |t: String, c| text(t).font(s.look.font()).color(color(c)).nowrap();
    let mut bar = row().key("status").w_full().h(s.look.bar_height() - 1.0).px(12.0).center_y();
    let left = s.status_left();
    let has_left = !left.is_empty();
    for (i, part) in left.into_iter().enumerate() {
        if i > 0 {
            bar = bar.child(words(" · ".into(), p.muted));
        }
        bar = bar.child(words(part, p.subtext));
    }
    let message = match &s.message {
        Some(m) => {
            let c = match m.level {
                Level::Info => p.text,
                Level::Success => p.green,
                Level::Warning => p.yellow,
                Level::Error => p.red,
            };
            text(m.text.as_str()).key("message").font(s.look.font()).color(color(c)).truncate()
        }
        None => el(),
    };
    bar = bar.child(message.grow(1.0).min_w(0.0).pl(if has_left { 24.0 } else { 0.0 }).pr(12.0));
    let to_the_right = if s.is_visual() { 10.0 } else { 14.0 };
    bar = bar.children(drag::chip(s).map(|chip| chip.mr(to_the_right)));
    if s.is_visual() {
        let badge = row()
            .key("mode")
            .h(s.look.bar_height() - 7.0)
            .px(8.0)
            .mr(16.0)
            .radius(5.0)
            .center_y()
            .fill(color(p.badge_tint(p.base, p.magenta)))
            .child(text("VISUAL").font(s.look.bold()).color(color(p.magenta)).nowrap());
        bar = bar.child(badge);
    }
    let right = s.status_right();
    bar = bar.child(row().gap(16.0).children(right.into_iter().map(|(t, c)| words(t, c))));
    col().w_full().child(rule(s)).child(bar)
}

fn rule(s: &Scout) -> El {
    el().w_full().h(1.0).fill(color(s.look.palette().overlay))
}
