//! Semantic color palettes and runtime theme application (Dark / Light / System).

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, WindowAppearance};
use gpui_component::{Theme, ThemeMode};

use crate::config::ThemePreference;

static IS_LIGHT: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub bg: u32,
    pub chrome: u32,
    pub panel: u32,
    pub panel_top: u32,
    pub input_bg: u32,
    pub text: u32,
    pub muted: u32,
    pub line: u32,
    pub border: u32,
    pub panel_border: u32,
    pub hover: u32,
    pub chip: u32,
    pub chip_active: u32,
    pub chip_hover: u32,
    pub card_bg: u32,
    pub select_bg: u32,
    pub switch_off: u32,
    pub check_border: u32,
    pub error: u32,
}

pub const DARK: Palette = Palette {
    bg: 0x1E1E1F,
    chrome: 0x222225,
    panel: 0x1E1E21,
    panel_top: 0x1A1A1D,
    input_bg: 0x18181A,
    text: 0xF2F2F3,
    muted: 0x9B9BA3,
    line: 0x2B2B2D,
    border: 0x333335,
    panel_border: 0xFFFFFF14,
    hover: 0xFFFFFF14,
    chip: 0xFFFFFF08,
    chip_active: 0xFFFFFF14,
    chip_hover: 0xFFFFFF0D,
    card_bg: 0xFFFFFF04,
    select_bg: 0x1D4ED826,
    switch_off: 0x3A3A3D,
    check_border: 0x4E4E56,
    error: 0xE88787,
};

pub const LIGHT: Palette = Palette {
    bg: 0xF5F5F7,
    chrome: 0xFFFFFF,
    panel: 0xFFFFFF,
    panel_top: 0xF1F1F4,
    input_bg: 0xF7F7F9,
    text: 0x18181B,
    muted: 0x62626B,
    line: 0xE4E4E7,
    border: 0xD4D4D8,
    panel_border: 0x00000014,
    hover: 0x0000000D,
    chip: 0x00000008,
    chip_active: 0x00000012,
    chip_hover: 0x0000000A,
    card_bg: 0x00000004,
    select_bg: 0x1D4ED818,
    switch_off: 0xC8C8CE,
    check_border: 0xA1A1AA,
    error: 0xC53030,
};

pub fn resolve_mode(pref: ThemePreference, appearance: WindowAppearance) -> ThemeMode {
    match pref {
        ThemePreference::Dark => ThemeMode::Dark,
        ThemePreference::Light => ThemeMode::Light,
        ThemePreference::System => match appearance {
            WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeMode::Light,
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
        },
    }
}

pub fn apply(pref: ThemePreference, appearance: WindowAppearance, cx: &mut App) {
    let mode = resolve_mode(pref, appearance);
    Theme::change(mode, None, cx);
    let light = mode == ThemeMode::Light;
    IS_LIGHT.store(light, Ordering::Relaxed);
    let theme = Theme::global_mut(cx);
    // Root must not paint an opaque rectangle behind translucent popups.
    // Keep one accent (#1D4ED8) and neutral surfaces everywhere else.
    theme.colors.background = gpui::transparent_black();
    theme.colors.border = gpui::rgb(if light { 0xD4D4D8 } else { 0x3A424D }).into();
    theme.colors.primary = gpui::rgb(0x1D4ED8).into();
    theme.colors.primary_hover = gpui::rgb(0x2563EB).into();
    theme.colors.primary_active = gpui::rgb(0x1E40AF).into();
    theme.colors.primary_foreground = gpui::rgb(0xFFFFFF).into();
}

#[inline]
pub fn palette() -> Palette {
    if IS_LIGHT.load(Ordering::Relaxed) {
        LIGHT
    } else {
        DARK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_explicit_and_system_theme_modes() {
        assert_eq!(
            resolve_mode(ThemePreference::Dark, WindowAppearance::Light),
            ThemeMode::Dark
        );
        assert_eq!(
            resolve_mode(ThemePreference::Light, WindowAppearance::Dark),
            ThemeMode::Light
        );
        assert_eq!(
            resolve_mode(ThemePreference::System, WindowAppearance::Light),
            ThemeMode::Light
        );
        assert_eq!(
            resolve_mode(ThemePreference::System, WindowAppearance::VibrantLight),
            ThemeMode::Light
        );
        assert_eq!(
            resolve_mode(ThemePreference::System, WindowAppearance::Dark),
            ThemeMode::Dark
        );
    }
}
