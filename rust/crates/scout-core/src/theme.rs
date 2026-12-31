//! Colors. Qt source: theme.cpp.

use std::fmt;
use std::path::PathBuf;

use serde_json::Value;

use crate::commands;

/// 16 bits per channel, as in `QColor`. Colors are mixed from other mixed colors, and rounding to 8 bits in
/// between would end up on different ones. Two that look the same can therefore differ: to compare with an 8-bit
/// color, compare [`Rgb::bytes`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgb([u16; 3]);

impl Rgb {
    pub const BLACK: Self = Self([0; 3]);
    pub const WHITE: Self = Self([u16::MAX; 3]);

    pub const fn new(red: u8, green: u8, blue: u8) -> Self {
        Self([red as u16 * 0x101, green as u16 * 0x101, blue as u16 * 0x101])
    }
    const fn hex(rgb: u32) -> Self {
        let [_, red, green, blue] = rgb.to_be_bytes();
        Self::new(red, green, blue)
    }
    /// Red, green and blue as the screen gets them.
    pub fn bytes(self) -> [u8; 3] {
        self.0.map(|c| ((u32::from(c) + 128) / 257) as u8)
    }
    /// From 0 to 1.
    fn channels(self) -> [f32; 3] {
        self.0.map(|c| f32::from(c) / 65535.0)
    }
    /// "#rgb" and its longer forms, with or without the "#".
    fn parse(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#').unwrap_or(text);
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let (digits, width) = match digits.len() {
            // Alpha comes first; interface colors are opaque.
            8 => (&digits[2..], 2),
            n @ (3 | 6 | 9 | 12) => (digits, n / 3),
            _ => return None,
        };
        let channel = |i: usize| {
            let value = u16::from_str_radix(digits.get(i * width..(i + 1) * width)?, 16).ok()?;
            Some(match width {
                1 => value * 0x1111,
                2 => value * 0x101,
                3 => value << 4 | value >> 8,
                _ => value,
            })
        };
        Some(Self([channel(0)?, channel(1)?, channel(2)?]))
    }
    /// Lightness in HSL.
    fn is_dark(self) -> bool {
        let [r, g, b] = self.0;
        let sum = f32::from(r.max(g).max(b)) + f32::from(r.min(g).min(b));
        ((0.5 * sum).round() / 65535.0) < 0.5
    }
    /// `QColor::darker`: the value in HSV divided by `percent`.
    fn darker(self, percent: u32) -> Self {
        let [r, g, b] = self.0;
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let value = (u32::from(max) * 100 / percent) as u16;
        if max == min {
            return Self([value; 3]);
        }
        let (rf, gf, bf) = (f32::from(r), f32::from(g), f32::from(b));
        let chroma = f32::from(max - min);
        let saturation = f32::from(to_u16(chroma / f32::from(max))) / 65535.0;
        let turn = if max == r {
            let hue = (gf - bf) / chroma;
            if hue < 0.0 { hue + 6.0 } else { hue }
        } else if max == g {
            2.0 + (bf - rf) / chroma
        } else {
            4.0 + (rf - gf) / chroma
        };
        // Hue is stored in hundredths of a degree.
        let hue = (turn * 6000.0 + 0.5) as u16;
        let hue = if hue == 36000 { 0.0 } else { f32::from(hue) / 6000.0 };
        let v = f32::from(value) / 65535.0;
        let part = hue.fract();
        let p = to_u16(v * (1.0 - saturation));
        let q = to_u16(v * (1.0 - saturation * part));
        let t = to_u16(v * (1.0 - saturation * (1.0 - part)));
        let v = to_u16(v);
        Self(match hue as u8 {
            0 => [v, t, p],
            1 => [q, v, p],
            2 => [p, v, t],
            3 => [p, q, v],
            4 => [t, p, v],
            _ => [v, p, q],
        })
    }
}

/// "#1e1e2e"
impl fmt::Display for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [red, green, blue] = self.bytes();
        write!(f, "#{red:02x}{green:02x}{blue:02x}")
    }
}

fn to_u16(channel: f32) -> u16 {
    (channel * 65535.0 + 0.5) as u16
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Palette {
    pub name: String,
    pub dark: bool,
    pub base: Rgb,
    pub mantle: Rgb,
    pub crust: Rgb,
    pub surface: Rgb,
    /// Borders and rules; never text.
    pub overlay: Rgb,
    pub text: Rgb,
    pub subtext: Rgb,
    /// Readable on base and mantle only.
    pub muted: Rgb,
    pub accent: Rgb,
    pub red: Rgb,
    pub green: Rgb,
    pub yellow: Rgb,
    pub orange: Rgb,
    pub magenta: Rgb,
    pub cyan: Rgb,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRole {
    pub name: &'static str,
    pub fg: Rgb,
    pub bg: Rgb,
}

/// How much of the color goes into the background behind a search match or a badge.
const TINT: f64 = 0.16;
/// A little over the 4.5 that text needs.
const READABLE: f64 = 4.6;

impl Palette {
    pub fn mocha() -> Self {
        Self {
            name: "catppuccin-mocha".to_owned(),
            dark: true,
            base: Rgb::hex(0x1e1e2e),
            mantle: Rgb::hex(0x181825),
            crust: Rgb::hex(0x11111b),
            surface: Rgb::hex(0x313244),
            overlay: Rgb::hex(0x45475a),
            text: Rgb::hex(0xcdd6f4),
            subtext: Rgb::hex(0xa6adc8),
            muted: Rgb::hex(0x6c7086),
            accent: Rgb::hex(0x89b4fa),
            red: Rgb::hex(0xf38ba8),
            green: Rgb::hex(0xa6e3a1),
            yellow: Rgb::hex(0xf9e2af),
            orange: Rgb::hex(0xfab387),
            magenta: Rgb::hex(0xcba6f7),
            cyan: Rgb::hex(0x94e2d5),
        }
        .with_contrast()
    }
    pub fn latte() -> Self {
        Self {
            name: "catppuccin-latte".to_owned(),
            dark: false,
            base: Rgb::hex(0xeff1f5),
            mantle: Rgb::hex(0xe6e9ef),
            crust: Rgb::hex(0xdce0e8),
            surface: Rgb::hex(0xccd0da),
            overlay: Rgb::hex(0xbcc0cc),
            text: Rgb::hex(0x4c4f69),
            subtext: Rgb::hex(0x6c6f85),
            muted: Rgb::hex(0x9ca0b0),
            accent: Rgb::hex(0x1e66f5),
            red: Rgb::hex(0xd20f39),
            green: Rgb::hex(0x40a02b),
            yellow: Rgb::hex(0xdf8e1d),
            orange: Rgb::hex(0xfe640b),
            magenta: Rgb::hex(0x8839ef),
            cyan: Rgb::hex(0x179299),
        }
        .with_contrast()
    }
    /// From the text of a Stylix palette.json, named by its "scheme" or else `name`. `None` if it isn't one.
    /// A color it lacks or misspells is black, which the contrast adjustment then makes readable.
    pub fn from_base16(json: &str, name: &str) -> Option<Self> {
        let scheme: Value = serde_json::from_str(json.strip_prefix('\u{feff}').unwrap_or(json)).ok()?;
        scheme.get("base00").and(scheme.get("base0D"))?;
        let color = |key| scheme.get(key).and_then(Value::as_str).and_then(Rgb::parse).unwrap_or(Rgb::BLACK);
        let (base, mantle, text) = (color("base00"), color("base01"), color("base05"));
        let dark = base.is_dark();
        let palette = Self {
            name: scheme.get("scheme").and_then(Value::as_str).unwrap_or(name).to_owned(),
            dark,
            base,
            mantle,
            crust: mantle.darker(if dark { 115 } else { 105 }),
            surface: color("base02"),
            overlay: color("base03"),
            text,
            subtext: mix(color("base04"), text, 0.5),
            muted: color("base04"),
            red: color("base08"),
            orange: color("base09"),
            yellow: color("base0A"),
            green: color("base0B"),
            cyan: color("base0C"),
            accent: color("base0D"),
            magenta: color("base0E"),
        };
        Some(palette.with_contrast())
    }

    /// base16 schemes often use base03/base04 for comments and line numbers, which is too faint for interface
    /// text, and light schemes have pale accents.
    fn with_contrast(mut self) -> Self {
        let ink = if self.dark { Rgb::WHITE } else { Rgb::BLACK };
        let all = [self.base, self.mantle, self.surface];
        self.text = readable(self.text, &all, ink);
        self.subtext = readable(self.subtext, &all, self.text);
        self.muted = readable(self.muted, &all[..2], self.text);
        for color in [&mut self.accent, &mut self.red, &mut self.green, &mut self.orange, &mut self.cyan] {
            *color = readable(*color, &all, ink);
        }
        // The tinted backgrounds depend on the color itself, so settle it in a few rounds.
        let [base, mantle, surface] = all;
        for _ in 0..3 {
            let tints = [self.search_tint(base), self.search_tint(surface)];
            self.yellow = readable(self.yellow, &[base, mantle, surface, tints[0], tints[1]], ink);
            let badge = self.badge_tint(base, self.magenta);
            self.magenta = readable(self.magenta, &[base, mantle, surface, badge], ink);
        }
        self
    }

    /// Behind a highlighted search match.
    pub fn search_tint(&self, bg: Rgb) -> Rgb {
        mix(bg, self.yellow, TINT)
    }
    /// Behind a mode badge.
    pub fn badge_tint(&self, bg: Rgb, color: Rgb) -> Rgb {
        mix(bg, color, TINT)
    }
    /// Every color that is drawn as text, paired with each background it is drawn on.
    pub fn text_roles(&self) -> Vec<TextRole> {
        let everywhere = [
            (self.text, ["text on base", "text on mantle", "text on surface"]),
            (self.subtext, ["subtext on base", "subtext on mantle", "subtext on surface"]),
            (self.accent, ["accent on base", "accent on mantle", "accent on surface"]),
            (self.yellow, ["yellow on base", "yellow on mantle", "yellow on surface"]),
            (self.red, ["red on base", "red on mantle", "red on surface"]),
            (self.green, ["green on base", "green on mantle", "green on surface"]),
            (self.orange, ["orange on base", "orange on mantle", "orange on surface"]),
            (self.magenta, ["magenta on base", "magenta on mantle", "magenta on surface"]),
            (self.cyan, ["cyan on base", "cyan on mantle", "cyan on surface"]),
        ];
        let backgrounds = [self.base, self.mantle, self.surface];
        let mut roles: Vec<TextRole> = everywhere
            .into_iter()
            .flat_map(|(fg, names)| names.into_iter().zip(backgrounds).map(move |(name, bg)| TextRole { name, fg, bg }))
            .collect();
        roles.extend([
            TextRole { name: "muted on base", fg: self.muted, bg: self.base },
            TextRole { name: "muted on mantle", fg: self.muted, bg: self.mantle },
            TextRole { name: "search match on base", fg: self.yellow, bg: self.search_tint(self.base) },
            TextRole { name: "search match on cursor row", fg: self.yellow, bg: self.search_tint(self.surface) },
            TextRole { name: "mode badge", fg: self.magenta, bg: self.badge_tint(self.base, self.magenta) },
        ]);
        roles
    }
}

/// `t` from 0 (all `a`) to 1 (all `b`).
pub fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let (from, to) = (a.channels(), b.channels());
    // The mix of f32 and f64 steps is QColor's, and decides the last bit.
    let channel = |i: usize| to_u16((f64::from(from[i]) + f64::from(to[i] - from[i]) * t) as f32);
    Rgb([channel(0), channel(1), channel(2)])
}

/// The WCAG contrast ratio, from 1 to 21.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let luminance = |color: Rgb| {
        let [r, g, b] = color.channels().map(|v| {
            let v = f64::from(v);
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// `fg` moved toward `toward` just far enough to be readable on every background.
pub fn readable(fg: Rgb, backgrounds: &[Rgb], toward: Rgb) -> Rgb {
    (0..=50)
        .map(|step| mix(fg, toward, f64::from(step) / 50.0))
        .find(|color| backgrounds.iter().all(|bg| contrast(*color, *bg) >= READABLE))
        .unwrap_or(toward)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    #[default]
    Auto,
    Dark,
    Light,
}

/// ~/.config/stylix/palette.json
pub fn stylix_path() -> PathBuf {
    commands::home_dir().join(".config/stylix/palette.json")
}

/// `system_dark` is the desktop's preference; `None` when it has none.
pub fn choose(mode: ThemeMode, stylix: Option<&str>, system_dark: Option<bool>) -> Palette {
    match mode {
        ThemeMode::Dark => Palette::mocha(),
        ThemeMode::Light => Palette::latte(),
        ThemeMode::Auto => stylix
            .and_then(|json| Palette::from_base16(json, ""))
            .unwrap_or_else(|| if system_dark == Some(false) { Palette::latte() } else { Palette::mocha() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STYLIX: &str = r#"{
        "base00": "1e1e2e", "base01": "181825", "base02": "313244", "base03": "45475a",
        "base04": "585b70", "base05": "cdd6f4", "base06": "f5e0dc", "base07": "b4befe",
        "base08": "f38ba8", "base09": "fab387", "base0A": "f9e2af", "base0B": "a6e3a1",
        "base0C": "94e2d5", "base0D": "89b4fa", "base0E": "cba6f7", "base0F": "f2cdcd"}"#;

    #[test]
    fn text_meets_contrast_in_every_theme() {
        let stylix = Palette::from_base16(STYLIX, "stylix").unwrap();
        // Decorations keep the scheme's own colors.
        assert_eq!(stylix.overlay.to_string(), "#45475a");
        for p in [stylix, Palette::mocha(), Palette::latte()] {
            for TextRole { name, fg, bg } in p.text_roles() {
                let ratio = contrast(fg, bg);
                assert!(ratio >= 4.5, "{}: {name} {fg} on {bg} is {ratio:.2}:1", p.name);
            }
        }
    }

    #[test]
    fn the_theme_comes_from_the_mode_then_stylix_then_the_desktop() {
        let name = |mode, stylix, dark| choose(mode, stylix, dark).name;
        let named = STYLIX.replacen('{', "{\"scheme\": \"Mine\",", 1);
        assert_eq!(name(ThemeMode::Auto, Some(&named), Some(false)), "Mine");
        assert_eq!(name(ThemeMode::Auto, Some(STYLIX), None), "");
        assert_eq!(name(ThemeMode::Light, Some(STYLIX), None), "catppuccin-latte");
        assert_eq!(name(ThemeMode::Dark, Some(STYLIX), Some(false)), "catppuccin-mocha");
        for broken in [None, Some(""), Some("[]"), Some("{\"base00\": \"000000\"}")] {
            assert_eq!(name(ThemeMode::Auto, broken, Some(false)), "catppuccin-latte");
            assert_eq!(name(ThemeMode::Auto, broken, None), "catppuccin-mocha");
        }
    }

    #[test]
    fn colors_are_read_in_every_length() {
        for (text, color) in [
            ("#fff", Some("#ffffff")),
            ("1e1e2e", Some("#1e1e2e")),
            ("#801e1e2e", Some("#1e1e2e")),
            ("fff000fff", Some("#ff00ff")),
            ("ffff0000ffff", Some("#ff00ff")),
            ("", None),
            ("#+f+f+f", None),
            ("12345", None),
            ("ééé", None),
        ] {
            assert_eq!(Rgb::parse(text).map(|c| c.to_string()).as_deref(), color, "{text}");
        }
    }
}
