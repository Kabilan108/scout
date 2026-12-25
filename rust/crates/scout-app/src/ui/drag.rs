//! What dragging looks like. Owner: U5. Qt source: startFileDrag in columnview.cpp, the chip in StatusBar::paintEvent.

use rune::render::cpu_boot::CpuPainter;
use rune::tok::TextStyle;
use rune::{Cx, DragImage, El, Env, Runtime, el, text};
use scout_core::entry::EntryKind;
use scout_core::logging;
use scout_core::theme::Palette;

use crate::drag;
use crate::look::{Look, color};
use crate::ui::icon::icon;
use crate::window::Scout;

/// The longest name shown, in points.
const LONGEST: f32 = 320.0;
const PICTURE: &str = "drag-picture";
/// The card keeps this far from the pointer, down and to the right. It is part of the picture, since
/// compositors ignore where a drag's picture says it wants to start.
const APART: f32 = 12.0;

struct Picture {
    label: String,
    kind: EntryKind,
    palette: Palette,
    font: TextStyle,
    line: f32,
    words: f32,
}

impl Picture {
    fn size(&self) -> (f32, f32) {
        (self.words + self.line + 28.0, self.line + 14.0)
    }
}

fn view(s: &Picture, _: &mut Cx<Picture>) -> El {
    let (width, height) = s.size();
    let words = text(s.label.as_str()).font(s.font).color(color(s.palette.text)).w(s.words).truncate_middle();
    let card = el()
        .absolute(APART, APART)
        .size(width, height)
        .radius(6.0)
        .fill(color(s.palette.mantle))
        .border(1.0, color(s.palette.accent))
        .child(icon(s.kind, s.line, &s.palette).absolute(8.0, 7.0))
        .child(words.absolute(s.line + 16.0, 7.0));
    el().key(PICTURE).size(width + APART, height + APART).child(card)
}

/// The card that follows the pointer. Drawn here because Rune takes a picture of the dragged element only
/// where it draws with the graphics card.
pub fn picture(look: &Look, label: &str, kind: EntryKind, scale: f32) -> Option<DragImage> {
    let words = rune::text::measure(label, &[], look.font(), None).0;
    let picture = Picture {
        label: label.into(),
        kind,
        palette: look.palette().clone(),
        font: look.font(),
        line: look.line_height(),
        words: words.ceil().min(LONGEST),
    };
    let size = picture.size();
    let size = (size.0 + APART, size.1 + APART);
    let mut runtime = Runtime::new(picture, view, size, Env::new(look.palette().dark, scale.max(1.0)));
    runtime.frame(0.0);
    let pixels = CpuPainter::new(1).capture_subtree(&mut runtime, PICTURE);
    let png = pixels.and_then(|p| p.to_png().map_err(|e| e.to_string()));
    match png {
        Ok(png) => Some(DragImage::png(png).size(size.0, size.1).hotspot(0.0, 0.0)),
        Err(e) => {
            logging::warning(&format!("can't draw the drag picture: {e}"));
            None
        }
    }
}

/// In the status bar: drags every marked item.
pub fn chip(s: &Scout) -> Option<El> {
    if s.marks.is_empty() {
        return None;
    }
    let p = s.look.palette();
    let words = text(format!("⠿ drag {}", s.marks.len())).font(s.look.font()).color(color(p.yellow)).nowrap();
    let chip = el()
        .key("drag-chip")
        .h(s.look.bar_height() - 7.0)
        .px(8.0)
        .center_y()
        .radius(5.0)
        .fill(color(p.search_tint(p.base)))
        .border(1.0, color(p.yellow))
        .child(words);
    Some(drag::draggable(chip, |s| s.marks.paths()))
}
