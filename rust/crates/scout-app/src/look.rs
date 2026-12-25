//! Colors, font and the sizes that follow from them.

use std::cell::Cell;

use rune::text::{LineHeightMode, RichLayoutOptions, measure_line_metrics_with};
use rune::{
    AppHandle, Color, DesktopSettingWatch, Tx,
    tok::{Family, TextStyle},
};
use scout_core::state::Zoom;
use scout_core::theme::{self, Palette, Rgb, ThemeMode};

use crate::window::Scout;

/// What Qt gives a desktop that asks for nothing else.
pub const DEFAULT_POINTS: f64 = 9.0;

pub struct Look {
    pub mode: ThemeMode,
    pub stylix: Option<String>,
    pub system_dark: Option<bool>,
    pub family: Family,
    pub zoom: Zoom,
    palette: Palette,
    /// The last measured line height, and the font and size it is for.
    line: Cell<Option<((Family, f32), f32)>>,
}

pub fn color(c: Rgb) -> Color {
    let [r, g, b] = c.bytes();
    Color::srgb(u32::from_be_bytes([0, r, g, b]))
}

/// Follows the desktop's light or dark setting while the returned watch lives. Asks on the session bus, so tests leave it out.
pub fn follow_desktop(window: AppHandle<Scout>) -> DesktopSettingWatch {
    watch_desktop(move |dark| window.update_if(move |s, tx| s.recolor(tx, |look| look.system_dark = Some(dark))))
}

/// Calls `on_change` on a thread of its own with whether the desktop is dark, now and with every change. Never
/// waits for D-Bus: xdg-desktop-portal may be waiting for this process.
pub fn watch_desktop(mut on_change: impl FnMut(bool) + Send + 'static) -> DesktopSettingWatch {
    rune::desktop_setting("org.freedesktop.appearance", "color-scheme", move |scheme| {
        const LIGHT: i64 = 2;
        on_change(scheme.as_i64() != Some(LIGHT));
    })
}

impl Scout {
    /// Reads stylix' colors again, after its folder changed.
    pub(crate) fn stylix_changed(&mut self, tx: &mut Tx) -> bool {
        let stylix = std::fs::read_to_string(&self.places.stylix).ok();
        self.recolor(tx, |look| look.stylix = stylix)
    }

    /// True when the colors are others now.
    pub(crate) fn recolor(&mut self, tx: &mut Tx, change: impl FnOnce(&mut Look)) -> bool {
        let before = self.look.palette.clone();
        change(&mut self.look);
        self.look.refresh();
        tx.instant();
        self.look.palette != before
    }
}

impl Look {
    pub fn new(remembered_zoom: Option<f64>) -> Self {
        let mut look = Self {
            mode: ThemeMode::Auto,
            stylix: None,
            system_dark: None,
            family: Family::SystemMono,
            zoom: Zoom::new(DEFAULT_POINTS, remembered_zoom),
            palette: Palette::mocha(),
            line: Cell::new(None),
        };
        look.refresh();
        look
    }

    /// Call after changing `mode`, `stylix` or `system_dark`.
    pub fn refresh(&mut self) {
        self.palette = theme::choose(self.mode, self.stylix.as_deref(), self.system_dark);
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    /// The text size in view points: 96 to the inch, where font sizes have 72.
    pub fn text_size(&self) -> f32 {
        (self.zoom.points() * 96.0 / 72.0).round() as f32
    }

    /// What the font itself asks for, in whole points.
    pub fn line_height(&self) -> f32 {
        let wanted = (self.family, self.text_size());
        if let Some((for_font, height)) = self.line.get()
            && for_font == wanted
        {
            return height;
        }
        let style = TextStyle { family: self.family, ..TextStyle::new(self.text_size(), 400.0) };
        let natural = RichLayoutOptions::default().line_height_mode(LineHeightMode::FontMetrics);
        let height =
            measure_line_metrics_with("x", style, None, natural).first().map_or(self.text_size() * 1.25, |l| l.line_height);
        self.line.set(Some((wanted, height.round())));
        height.round()
    }

    pub fn row_height(&self) -> f32 {
        self.line_height() + 6.0
    }

    /// The header, the status bar and the search bar.
    pub fn bar_height(&self) -> f32 {
        self.row_height() + 8.0
    }

    pub fn font(&self) -> TextStyle {
        TextStyle {
            size: self.text_size(),
            weight: 400.0,
            family: self.family,
            line_height: self.line_height(),
            ..TextStyle::new(self.text_size(), 400.0)
        }
    }

    pub fn bold(&self) -> TextStyle {
        TextStyle { weight: 700.0, ..self.font() }
    }
}
