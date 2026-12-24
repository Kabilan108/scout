//! The folder and file shapes in front of names. Qt source: paintEntryIcon in columnview.cpp.

use rune::{El, LineCap, Shape, canvas};
use scout_core::entry::EntryKind;
use scout_core::theme::{Palette, Rgb};

use crate::look::color;

pub fn kind_color(kind: EntryKind, p: &Palette) -> Rgb {
    match kind {
        EntryKind::Directory => p.accent,
        EntryKind::Executable => p.green,
        EntryKind::Image => p.magenta,
        EntryKind::Video => p.orange,
        EntryKind::Audio | EntryKind::Symlink => p.cyan,
        EntryKind::Archive | EntryKind::Broken => p.red,
        EntryKind::Document | EntryKind::Code | EntryKind::File => p.subtext,
    }
}

pub fn icon(kind: EntryKind, size: f32, p: &Palette) -> El {
    let c = color(kind_color(kind, p));
    let shape = if kind == EntryKind::Directory {
        let (y, body) = (size * 0.12, size * 0.76);
        let (left, right, bottom) = (1.0, size - 1.0, y + body);
        let shoulder = y + body * 0.2;
        let outline = vec![
            [left, y + 1.0],
            [size * 0.38, y + 1.0],
            [size * 0.48, shoulder],
            [right, shoulder],
            [right, bottom],
            [left, bottom],
        ];
        Shape::new().fill(outline, c.alpha(0.9))
    } else {
        let (w, h) = (size * 0.72, size * 0.9);
        let (x, y) = ((size - w) / 2.0, (size - h) / 2.0);
        let ear = w * 0.36;
        let outline = vec![[x, y], [x + w - ear, y], [x + w, y + ear], [x + w, y + h], [x, y + h]];
        let mut closed = outline.clone();
        closed.push([x, y]);
        let faint = matches!(kind, EntryKind::File | EntryKind::Document | EntryKind::Code);
        Shape::new().fill(outline, c.alpha(if faint { 0.12 } else { 0.3 })).stroke(closed, 1.2, c).stroke(
            vec![[x + w - ear, y], [x + w - ear, y + ear], [x + w, y + ear]],
            1.2,
            c,
        )
    };
    let _ = LineCap::Round;
    canvas(shape).size(size, size)
}
