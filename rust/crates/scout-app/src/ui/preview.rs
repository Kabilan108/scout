//! The third column: a folder's rows, or a file's preview, and the properties under it.
//! Qt source: ImageView, CodeView and InfoView in preview.cpp.

use std::cell::RefCell;

use rune::{Align, El, GrowthSpec, ImageFilter, Pixels, ScrollPos, Span, Tx, WheelEvent, col, el, region_with, row, text};
use scout_core::display_name;
use scout_core::entry::{EntryKind, human_size, permission_string};
use scout_core::theme::{Palette, Rgb, mix};
use scout_preview::{Token, format_time};

use crate::drag;
use crate::look::{Look, color};
use crate::navigation::Slot;
use crate::preview::{Image, KEY, LONG, MARGIN, PIECE, STRIDE, Shown, Text};
use crate::ui::icon::icon;
use crate::ui::{columns, properties};
use crate::window::Scout;

/// Around images, and beside captions.
const SPACE: f32 = 10.0;
const CELL: f32 = 8.0;
/// How much of a text stays built above and below the pane, in panes, and how close to the end of that the next lines
/// are built. Held keys show many texts of which only the top is ever seen.
const OVERSCAN: f32 = 0.1;
const EDGE: f32 = 0.05;
/// For each notch of the wheel.
const WHEEL_LINES: f32 = 3.0;
const WHEEL_ACROSS: f32 = 60.0;

pub fn pane(s: &Scout) -> El {
    let base = color(s.look.palette().base);
    let mut pane = col().key("preview-pane").h_full().min_w(0.0).fill(base);
    if s.preview.waits_for_key() {
        pane = pane.on_key_up(|s: &mut Scout, _, tx| s.key_released(tx));
    }
    let shown = if s.show_preview { preview(s) } else { el() };
    pane = pane.child(shown.w_full().grow(1.0).min_h(0.0));
    match s.shelf.content() {
        Some(content) => pane.child(properties::shelf(&s.look, content)),
        None => pane,
    }
}

fn preview(s: &Scout) -> El {
    let shown = match &s.preview.shown {
        Shown::Nothing => el(),
        Shown::Folder => columns::column(s, Slot::Inside, s.look.palette().base).w_full(),
        Shown::Waiting { words, as_text: true } => {
            el().pl(MARGIN).pt(MARGIN).items_start().child(line(&s.look, words, s.look.palette().text))
        }
        Shown::Waiting { words, .. } => captioned(s, words, None),
        Shown::Text(text) => col().child(kept_code(s, text)),
        Shown::Image(image) => {
            let image = captioned(s, &image.caption, Some(image));
            drag::draggable(image, |s| vec![s.preview.entry.path.clone()])
        }
        Shown::Info { description, note } => info(s, description, note),
    };
    // The size is the box's, whatever is in it.
    let content = shown.w_full().h_full().min_h(0.0);
    col()
        .key("preview")
        .on_layout_tx(|s: &mut Scout, [_, _, width, height], tx| s.pane_resized([width, height], tx))
        .child(content)
}

fn line(look: &Look, words: &str, c: Rgb) -> El {
    text(words).font(look.font()).color(color(c)).nowrap()
}

fn captioned(s: &Scout, caption: &str, image: Option<&Image>) -> El {
    let [width, height] = s.preview.size;
    let line_height = s.look.line_height();
    let words = text(caption)
        .key("caption")
        .font(s.look.font())
        .color(color(s.look.palette().subtext))
        .truncate_middle()
        .align(Align::Center)
        .align_y(Align::Center)
        .w((width - 2.0 * SPACE).max(0.0))
        .h(line_height + 4.0)
        .absolute(SPACE, height - line_height - 12.0);
    let picture = image.and_then(|image| {
        let area = [width - 2.0 * SPACE, height - line_height - 20.0 - SPACE];
        picture(image, area, s.preview.scale(), s.look.palette())
    });
    el().children(picture).child(words)
}

/// Centered in `area`, scaled down to it but never up.
fn picture(image: &Image, area: [f32; 2], scale: f32, p: &Palette) -> Option<El> {
    let pixels = image.pixels.as_ref()?;
    let natural = [image.size.0 as f32 / scale, image.size.1 as f32 / scale];
    let shrink = (area[0] / natural[0]).min(area[1] / natural[1]).min(1.0);
    if shrink <= 0.0 {
        return None;
    }
    let snap = |points: f32| (points * scale).round() / scale;
    let [width, height] = natural.map(|side| snap(side * shrink).max(1.0 / scale));
    let at = [SPACE + snap((area[0] - width) / 2.0), SPACE + snap((area[1] - height) / 2.0)];
    let mut frame = el().size(width, height).absolute(at[0], at[1]);
    if image.has_alpha {
        let tile = [2.0 * CELL; 2];
        let board = el().key("checkerboard").size(width, height).absolute(0.0, 0.0);
        frame = frame.child(board.pixels_tile(&checkerboard(p), tile).image_filter(ImageFilter::Nearest));
    }
    Some(frame.child(el().key("preview-image").size(width, height).absolute(0.0, 0.0).pixels(pixels)))
}

/// Shows where a transparent image is see-through, and keeps dark art visible on a dark theme and light art on a light one.
pub fn checkerboard_colors(p: &Palette) -> [Rgb; 2] {
    [mix(p.surface, p.overlay, 0.5), p.surface]
}

/// Two by two cells, a pixel each.
fn checkerboard(p: &Palette) -> Pixels {
    thread_local! {
        static LAST: RefCell<Option<([Rgb; 2], Pixels)>> = const { RefCell::new(None) };
    }
    let colors = checkerboard_colors(p);
    LAST.with_borrow_mut(|last| match last {
        Some((same, pixels)) if *same == colors => pixels.clone(),
        _ => {
            let [light, dark] = colors.map(Rgb::bytes);
            let rgba = [light, dark, dark, light].iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect();
            let pixels = Pixels::from_rgba(2, 2, rgba);
            *last = Some((colors, pixels.clone()));
            pixels
        }
    })
}

fn info(s: &Scout, description: &str, note: &str) -> El {
    let (look, p, entry) = (&s.look, s.look.palette(), &s.preview.entry);
    let [width, height] = s.preview.size;
    let icon_size = 72.0_f32.min((width / 4.0).floor());
    let centered = |words: String, style, c: Rgb| {
        text(words).font(style).color(color(c)).truncate_middle().align(Align::Center).w_full().h(look.line_height() + 4.0)
    };
    let mut lines = Vec::new();
    if !description.is_empty() {
        lines.push(description.to_owned());
    }
    if !entry.is_dir {
        lines.push(human_size(entry.size));
    }
    lines.extend([format_time(entry.mtime), permission_string(entry.mode)]);
    if entry.is_symlink {
        let target = entry.link_target.as_deref().unwrap_or("".as_ref());
        lines.push(format!("→ {}", target.display()));
    }
    if !note.is_empty() {
        lines.extend([String::new(), note.to_owned()]);
    }
    col()
        .key("info")
        .px(SPACE)
        .pt(24.0_f32.max((height / 5.0).floor()))
        .items_center()
        .child(icon(EntryKind::of(entry), icon_size, p))
        .child(centered(display_name(&entry.name), look.bold(), p.text).mt(16.0).mb(6.0))
        .children(lines.into_iter().map(|words| centered(words, look.font(), p.subtext)))
}

/// Which of the palette's roles stands for a token: what the Qt window's highlighting looks like in Catppuccin.
pub fn token_color(token: Token, p: &Palette) -> Rgb {
    match token {
        Token::Plain | Token::Variable => p.text,
        Token::Comment => p.muted,
        Token::Keyword | Token::Type | Token::Emphasis => p.magenta,
        Token::String | Token::Added => p.green,
        Token::Number | Token::Constant => p.orange,
        Token::Attribute => p.yellow,
        Token::Function | Token::Tag | Token::Link => p.accent,
        Token::Operator | Token::Punctuation => p.cyan,
        Token::Heading | Token::Removed => p.red,
    }
}

/// How wide the font's characters are.
#[derive(Clone, Copy)]
struct Cells {
    width: f32,
    fixed: bool,
}

impl Cells {
    fn of(look: &Look) -> Self {
        let measure = |words| rune::text::advance(words, look.font());
        let width = measure("0000000000") / 10.0;
        Self { width, fixed: (measure("iiiiiiiiii") / 10.0 - width).abs() < 0.01 }
    }
}

/// Used again until something in it changes, since the cursor moves without it. The other previews are a few elements,
/// or rows that look after themselves. Whatever [`code`] and [`code_line`] read has to be in here.
fn kept_code(s: &Scout, shown: &Text) -> El {
    let look = columns::appearance(s, s.look.palette().base);
    let size = s.preview.size.map(f32::to_bits);
    let inputs = (shown.version, shown.stride, is_sideways(shown), s.line_numbers, size, look);
    region_with("preview-code", inputs, || col().w_full().h_full().child(code(s, shown).w_full().h_full().min_h(0.0)))
}

/// Scrolled away from the start of its lines.
fn is_sideways(shown: &Text) -> bool {
    shown.scrolled.offset()[0] > 0.0
}

fn code(s: &Scout, shown: &Text) -> El {
    let look = &s.look;
    let cells = Cells::of(look);
    let numbered = s.line_numbers && shown.is_file_text;
    let gutter = if numbered { cells.width * (shown.digits() + 2) as f32 } else { 0.0 };
    let height = look.line_height();
    let overflows = shown.lines.len() as f32 * height + 2.0 * MARGIN > s.preview.size[1];
    // The scroll bar has its own room beside the text.
    let bar_width = if overflows { columns::BAR } else { 0.0 };
    // A little more than the last character needs, since not every character is as wide as a digit.
    let width = gutter + 2.0 * MARGIN + cells.width * (shown.columns + 1) as f32;
    let room = s.preview.size[0] - bar_width;
    let (scrolled, sideways) = (shown.scrolled.clone(), is_sideways(shown));
    let lines = col()
        .key("lines")
        .py(MARGIN)
        .w(width.max(room))
        .growth(GrowthSpec::default())
        .virtual_rows(
            shown.lines.len(),
            height,
            |_: &Scout, i| i.to_string().into(),
            move |s: &Scout, i| match &s.preview.shown {
                Shown::Text(shown) => code_line(s, shown, i, gutter, sideways, cells),
                _ => el().h(height),
            },
        )
        .virtual_rows_version(shown.version)
        .virtual_overscan(OVERSCAN, EDGE)
        .virtual_row_heights(move |_: &Scout, _| height)
        .virtual_row_heights_version(height.to_bits());
    let viewport = col()
        .key(KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll_xy()
        .on_scroll_offset(move |at: ScrollPos| scrolled.set(&at))
        .on_wheel(wheel)
        .child(lines);
    let bar = columns::scroll_bar(look.palette()).gutter();
    let beside = |viewport| bar.fill_viewport(viewport).pr(bar_width);
    if width <= room {
        return beside(viewport);
    }
    let viewport = viewport.on_scroll_offset_state(move |s: &mut Scout, at: ScrollPos, tx: &mut Tx| {
        let Shown::Text(shown) = &mut s.preview.shown else { return tx.live_only() };
        let stride = if shown.has_long_lines { (at.offset[0] / STRIDE) as usize } else { 0 };
        if shown.stride == stride && is_sideways(shown) == sideways {
            return tx.live_only();
        }
        shown.stride = stride;
        tx.instant();
    });
    beside(viewport)
}

fn code_line(s: &Scout, shown: &Text, i: usize, gutter: f32, sideways: bool, cells: Cells) -> El {
    let (look, p) = (&s.look, s.look.palette());
    let height = look.line_height();
    let mut line = row().w_full().h(height);
    if gutter > 0.0 {
        let number = text((i + 1).to_string()).font(look.font()).color(color(p.muted)).nowrap();
        let mut numbers = row().w(gutter).h(height).pr(cells.width).justify_end();
        if sideways {
            // The text goes under them. Rune draws what sticks again with everything else that changes in the window.
            numbers = numbers.fill(color(p.base)).sticky_left(0.0);
        }
        line = line.child(numbers.child(number));
    }
    let Some(words) = shown.lines.get(i).filter(|words| !words.is_empty()) else { return line };
    let tokens = shown.tokens.get(i).map_or(&[][..], Vec::as_slice);
    if words.len() <= LONG {
        return line.child(piece(words, 0, tokens, look).ml(MARGIN));
    }
    let from = (shown.stride as f32 - 1.0) * STRIDE;
    let to = from + 3.0 * STRIDE + s.preview.size[0];
    let mut at = gutter + MARGIN;
    let mut start = 0;
    while at < to && start < words.len() {
        let rest = &words[start..];
        let end = start + rest.char_indices().nth(PIECE).map_or(rest.len(), |(end, _)| end);
        let part = &words[start..end];
        let width =
            if cells.fixed && part.is_ascii() { cells.width * part.len() as f32 } else { rune::text::advance(part, look.font()) };
        if at + width > from {
            line = line.child(piece(part, start, tokens, look).absolute(at, 0.0));
        }
        at += width;
        start = end;
    }
    line
}

/// Part of a line, from byte `start` on.
fn piece(words: &str, start: usize, tokens: &[(u32, Token)], look: &Look) -> El {
    let (p, end) = (look.palette(), start + words.len());
    let mut spans = Vec::new();
    let mut at = 0;
    for &(length, token) in tokens {
        let run = at.max(start)..(at + length as usize).min(end);
        at += length as usize;
        if token != Token::Plain && !run.is_empty() {
            let span = Span::new(run.start - start, run.end - start).color(color(token_color(token, p)));
            spans.push(if matches!(token, Token::Comment | Token::Emphasis) { span.italic() } else { span });
        }
        if at >= end {
            break;
        }
    }
    text(words).font(look.font()).color(color(p.text)).nowrap().spans(spans)
}

/// A notch scrolls three lines at once. Touchpads scroll as everywhere else, but for the first step sideways: Rune would
/// take it before the line numbers are built so that they stay.
fn wheel(s: &mut Scout, event: WheelEvent, tx: &mut Tx) -> bool {
    let Shown::Text(shown) = &s.preview.shown else { return false };
    let sideways = is_sideways(shown);
    let (across, down) = match event.ticks {
        Some(down) => {
            let across = event.ticks_x.unwrap_or(0.0);
            let turned = event.mods.shift || event.mods.alt;
            let (across, down) = if turned { (across + down, 0.0) } else { (across, down) };
            (-across * WHEEL_ACROSS, -down * WHEEL_LINES)
        }
        None if !sideways && event.dx.abs() > event.dy.abs() => (-event.dx, 0.0),
        None => return false,
    };
    let (x, y) = shown.scrolled(across, down, &s.look);
    tx.scroll_to_instant(KEY, x, y);
    if is_sideways(shown) == sideways {
        tx.live_only();
    } else {
        tx.instant();
    }
    true
}

impl Scout {
    /// Call when the pane shows another text. It takes over the elements of the last one, which may be scrolled to
    /// anywhere or still on the move.
    pub(crate) fn text_starts(&mut self, tx: &mut Tx) {
        if let Shown::Text(shown) = &self.preview.shown {
            let [x, y] = shown.scrolled.offset();
            tx.scroll_to_instant(KEY, x, y);
        }
    }
}

#[cfg(test)]
mod tests {
    use scout_core::theme::contrast;

    use super::*;

    #[test]
    fn every_token_is_readable_in_every_theme() {
        // As faint as schemes get.
        let faint = r##"{"base00": "#fdf6e3", "base01": "#eee8d5", "base02": "#93a1a1", "base03": "#839496", "base04": "#a0a8a8",
            "base05": "#586e75", "base08": "#f0a0a0", "base09": "#f0c090", "base0A": "#e0d090", "base0B": "#a0d0a0",
            "base0C": "#90d0d0", "base0D": "#90b0f0", "base0E": "#d0a0f0"}"##;
        let tokens = [
            Token::Plain,
            Token::Comment,
            Token::Keyword,
            Token::String,
            Token::Number,
            Token::Type,
            Token::Function,
            Token::Variable,
            Token::Constant,
            Token::Operator,
            Token::Punctuation,
            Token::Tag,
            Token::Attribute,
            Token::Heading,
            Token::Emphasis,
            Token::Link,
            Token::Added,
            Token::Removed,
        ];
        for p in [Palette::mocha(), Palette::latte(), Palette::from_base16(faint, "faint").unwrap()] {
            for token in tokens {
                let ratio = contrast(token_color(token, &p), p.base);
                assert!(ratio >= 4.5, "{}: {token:?} is {ratio:.2}:1", p.name);
            }
        }
    }

    #[test]
    fn the_checkerboard_differs_from_the_background() {
        for p in [Palette::mocha(), Palette::latte()] {
            let [light, dark] = checkerboard_colors(&p).map(Rgb::bytes);
            assert!(light != dark && light != p.base.bytes() && dark != p.base.bytes(), "{}", p.name);
        }
    }
}
