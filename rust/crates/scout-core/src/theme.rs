//! Colors. Owner: C3. Qt source: theme.cpp.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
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

impl Palette {
    pub fn mocha() -> Self {
        todo!("C3")
    }
    pub fn latte() -> Self {
        todo!("C3")
    }
    /// From the text of a Stylix palette.json, named by its "scheme" or else `name`. `None` if it isn't one.
    pub fn from_base16(_json: &str, _name: &str) -> Option<Self> {
        todo!("C3")
    }
    pub fn search_tint(&self, _bg: Rgb) -> Rgb {
        todo!("C3")
    }
    pub fn badge_tint(&self, _bg: Rgb, _color: Rgb) -> Rgb {
        todo!("C3")
    }
    pub fn text_roles(&self) -> Vec<TextRole> {
        todo!("C3")
    }
}

pub fn mix(_a: Rgb, _b: Rgb, _t: f64) -> Rgb {
    todo!("C3")
}
pub fn contrast(_a: Rgb, _b: Rgb) -> f64 {
    todo!("C3")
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
    todo!("C3")
}
/// `system_dark` is the desktop's preference; `None` when it has none.
pub fn choose(_mode: ThemeMode, _stylix: Option<&str>, _system_dark: Option<bool>) -> Palette {
    todo!("C3")
}
