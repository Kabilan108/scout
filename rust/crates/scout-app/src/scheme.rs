//! Whether the desktop prefers light or dark. Owner: U6. Qt source: Theme::init in theme.cpp.

use rune::{DesktopSetting, DesktopSettingWatch};

use crate::window::Scout;

/// Calls `on_change` with "is it dark", on a thread of its own, once the portal answers and with every
/// change after that. Never waits for D-Bus: xdg-desktop-portal may be waiting for this process.
pub fn follow(mut on_change: impl FnMut(bool) + Send + 'static) -> DesktopSettingWatch {
    rune::desktop_setting("org.freedesktop.appearance", "color-scheme", move |scheme| on_change(is_dark(&scheme)))
}

/// 1 asks for dark, 2 for light. 0, no preference, is dark as in the Qt build.
fn is_dark(scheme: &DesktopSetting) -> bool {
    scheme.as_f64() != Some(2.0)
}

impl Scout {
    /// True when it was the other one before.
    pub fn set_system_dark(&mut self, dark: bool) -> bool {
        let changed = self.look.system_dark != Some(dark);
        self.look.system_dark = Some(dark);
        self.look.refresh();
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_two_is_light() {
        let dark = [0, 1, 2, 3].map(|scheme| is_dark(&DesktopSetting::Uint(scheme)));
        assert_eq!(dark, [true, true, false, true]);
        assert!(is_dark(&DesktopSetting::Str("light".into())));
    }
}
