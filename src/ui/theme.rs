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
    pub text_secondary: u32,
    pub muted: u32,
    pub line: u32,
    pub border: u32,
    pub panel_border: u32,
    pub hover: u32,
    pub hover_strong: u32,
    pub chip: u32,
    pub chip_active: u32,
    pub chip_hover: u32,
    pub card_bg: u32,
    pub row_active: u32,
    pub select_bg: u32,
    pub preview_backdrop: u32,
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
    text_secondary: 0xFFFFFF9E,
    muted: 0x9B9BA3,
    line: 0x2B2B2D,
    border: 0x333335,
    panel_border: 0xFFFFFF14,
    hover: 0xFFFFFF12,
    hover_strong: 0xFFFFFF1E,
    chip: 0xFFFFFF08,
    chip_active: 0xFFFFFF14,
    chip_hover: 0xFFFFFF0D,
    card_bg: 0xFFFFFF04,
    row_active: 0xFFFFFF06,
    select_bg: 0x1D4ED826,
    preview_backdrop: 0x00000000,
    switch_off: 0x3A3A3D,
    check_border: 0x4E4E56,
    error: 0xE88787,
};

pub const LIGHT: Palette = Palette {
    bg: 0xF4F4F6,
    chrome: 0xFFFFFF,
    panel: 0xFFFFFF,
    panel_top: 0xF0F0F3,
    input_bg: 0xFFFFFF,
    text: 0x18181B,
    text_secondary: 0x4A4A55FF,
    muted: 0x63636D,
    line: 0xE2E2E7,
    border: 0xCFCFD6,
    panel_border: 0x0000001A,
    hover: 0x0000000C,
    hover_strong: 0x00000016,
    chip: 0x00000008,
    chip_active: 0x00000014,
    chip_hover: 0x0000000F,
    card_bg: 0x00000004,
    row_active: 0x1D4ED80F,
    select_bg: 0x1D4ED818,
    preview_backdrop: 0x2A313DFF,
    switch_off: 0xC6C6CE,
    check_border: 0x9C9CA6,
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
    theme.colors.foreground = gpui::rgb(if light { 0x18181B } else { 0xF2F2F3 }).into();
    theme.colors.muted_foreground = gpui::rgb(if light { 0x63636D } else { 0x9B9BA3 }).into();
    theme.colors.popover = gpui::rgb(if light { 0xFFFFFF } else { 0x222225 }).into();
    theme.colors.popover_foreground = gpui::rgb(if light { 0x18181B } else { 0xF2F2F3 }).into();
    theme.colors.input = gpui::rgb(if light { 0xCFCFD6 } else { 0x3A424D }).into();
    theme.colors.border = gpui::rgb(if light { 0xCFCFD6 } else { 0x3A424D }).into();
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
