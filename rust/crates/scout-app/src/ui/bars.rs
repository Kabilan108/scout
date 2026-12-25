//! The header and the status bar. Qt source: HeaderBar and StatusBar in overlays.cpp.

use rune::{El, col, el, row, text};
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
    let path = row()
        .grow(1.0)
        .min_w(0.0)
        .child(text(folder).font(s.look.font()).color(color(p.accent)).min_w(0.0).shrink().truncate_head())
        .child(text(name).font(s.look.bold()).color(color(p.text)).min_w(0.0).truncate_middle());
    let bar = row().key("header").w_full().h(s.look.bar_height() - 1.0).px(12.0).center_y().child(path);
    col().w_full().child(bar).child(rule(s))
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
    bar = bar.children(drag::chip(s).map(|chip| chip.mr(14.0)));
    let right = s.status_right();
    bar = bar.child(row().gap(16.0).children(right.into_iter().map(|(t, c)| words(t, c))));
    col().w_full().child(rule(s)).child(bar)
}

fn rule(s: &Scout) -> El {
    el().w_full().h(1.0).fill(color(s.look.palette().overlay))
}
