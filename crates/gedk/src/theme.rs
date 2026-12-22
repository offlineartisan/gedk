//! Semantic theme palettes (`light`, `dark`, `high_contrast_light`, `high_contrast_dark`)
//! that follow OS appearance and high-contrast accessibility preferences automatically.
//!
//! [`ThemeFamily`] picks which set of four palettes the automatic tracking draws from.

use gedk_platform::{AccessibilityPreferences, Appearance};

use crate::color::{Rgba, rgb, rgba};
use crate::entity::Global;
use crate::geometry::{Pixels, px};

/// Semantic color and corner-radius tokens used by built-in controls and user views.
///
/// Registering a `Theme` as an [`crate::App`] global (via [`crate::App::set_theme`]) overrides
/// system tracking. Otherwise [`crate::Window::theme`] and [`crate::App::theme`] derive the
/// palette automatically from the OS [`Appearance`] and [`AccessibilityPreferences::high_contrast`].
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub is_dark: bool,
    pub high_contrast: bool,
    /// Primary window canvas background.
    pub background: Rgba,
    /// Card / panel surface background.
    pub surface: Rgba,
    /// Elevated control / secondary button surface.
    pub surface_elevated: Rgba,
    /// Hover surface for interactive controls.
    pub surface_hover: Rgba,
    /// Pressed/active surface for interactive controls.
    pub surface_active: Rgba,
    /// Text input / editable field background.
    pub input_background: Rgba,
    /// Subtle structural border.
    pub border: Rgba,
    /// Strong interactive border.
    pub border_strong: Rgba,
    /// Keyboard focus outline color.
    pub focus_ring: Rgba,
    /// Primary foreground text color.
    pub text: Rgba,
    /// Secondary / muted text color.
    pub text_muted: Rgba,
    /// Foreground text drawn on top of [`Self::accent`].
    pub text_on_accent: Rgba,
    /// Disabled text/icon color.
    pub text_disabled: Rgba,
    /// Primary interactive accent color.
    pub accent: Rgba,
    /// Accent hover state.
    pub accent_hover: Rgba,
    /// Accent active/pressed state.
    pub accent_active: Rgba,
    /// Destructive action / error color.
    pub danger: Rgba,
    /// Success / confirmation color.
    pub success: Rgba,
    /// Warning color.
    pub warning: Rgba,
    /// Unchecked switch / slider track background.
    pub control_track: Rgba,
    /// Switch / slider thumb color.
    pub control_thumb: Rgba,
    /// Scrollbar track tint.
    pub scrollbar_track: Rgba,
    /// Scrollbar thumb tint.
    pub scrollbar_thumb: Rgba,
    /// Scrollbar thumb hover/active tint.
    pub scrollbar_thumb_hover: Rgba,
    pub radius_sm: Pixels,
    pub radius_md: Pixels,
    pub radius_lg: Pixels,
}

impl Global for Theme {}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

impl Theme {
    /// Standard dark palette with WCAG AA+ contrast.
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            high_contrast: false,
            background: rgb(0x131720),
            surface: rgb(0x1b2130),
            surface_elevated: rgb(0x263044),
            surface_hover: rgb(0x313e57),
            surface_active: rgb(0x1e2738),
            input_background: rgb(0x0f141e),
            border: rgb(0x334155),
            border_strong: rgb(0x4f627d),
            focus_ring: rgb(0x60a5fa),
            text: rgb(0xf8fafc),
            text_muted: rgb(0x94a3b8),
            text_on_accent: rgb(0xffffff),
            text_disabled: rgb(0x64748b),
            accent: rgb(0x2563eb),
            accent_hover: rgb(0x3b82f6),
            accent_active: rgb(0x1d4ed8),
            danger: rgb(0xdc2626),
            success: rgb(0x16a34a),
            warning: rgb(0xd97706),
            control_track: rgb(0x334155),
            control_thumb: rgb(0xf8fafc),
            scrollbar_track: rgba(0x0f141e66),
            scrollbar_thumb: rgba(0x94a3b888),
            scrollbar_thumb_hover: rgba(0xcbd5e1cc),
            radius_sm: px(4.0),
            radius_md: px(6.0),
            radius_lg: px(10.0),
        }
    }

    /// Standard light palette with WCAG AA+ contrast.
    pub fn light() -> Self {
        Self {
            is_dark: false,
            high_contrast: false,
            background: rgb(0xf8fafc),
            surface: rgb(0xffffff),
            surface_elevated: rgb(0xe2e8f0),
            surface_hover: rgb(0xcbd5e1),
            surface_active: rgb(0x94a3b8),
            input_background: rgb(0xffffff),
            border: rgb(0xcbd5e1),
            border_strong: rgb(0x64748b),
            focus_ring: rgb(0x1d4ed8),
            text: rgb(0x0f172a),
            text_muted: rgb(0x475569),
            text_on_accent: rgb(0xffffff),
            text_disabled: rgb(0x94a3b8),
            accent: rgb(0x2563eb),
            accent_hover: rgb(0x1d4ed8),
            accent_active: rgb(0x1e40af),
            danger: rgb(0xb91c1c),
            success: rgb(0x15803d),
            warning: rgb(0xb45309),
            control_track: rgb(0xcbd5e1),
            control_thumb: rgb(0xffffff),
            scrollbar_track: rgba(0xe2e8f088),
            scrollbar_thumb: rgba(0x64748b88),
            scrollbar_thumb_hover: rgba(0x334155cc),
            radius_sm: px(4.0),
            radius_md: px(6.0),
            radius_lg: px(10.0),
        }
    }

    /// High-contrast dark palette (WCAG AAA contrast and crisp 2px-friendly borders).
    pub fn high_contrast_dark() -> Self {
        Self {
            is_dark: true,
            high_contrast: true,
            background: rgb(0x000000),
            surface: rgb(0x0a0a0a),
            surface_elevated: rgb(0x1a1a1a),
            surface_hover: rgb(0x2b2b2b),
            surface_active: rgb(0x3d3d3d),
            input_background: rgb(0x000000),
            border: rgb(0xffffff),
            border_strong: rgb(0xffffff),
            focus_ring: rgb(0xfacc15),
            text: rgb(0xffffff),
            text_muted: rgb(0xe2e8f0),
            text_on_accent: rgb(0x000000),
            text_disabled: rgb(0x9ca3af),
            accent: rgb(0x38bdf8),
            accent_hover: rgb(0x7dd3fc),
            accent_active: rgb(0x0ea5e9),
            danger: rgb(0xf87171),
            success: rgb(0x4ade80),
            warning: rgb(0xfacc15),
            control_track: rgb(0x262626),
            control_thumb: rgb(0xffffff),
            scrollbar_track: rgba(0x1a1a1aff),
            scrollbar_thumb: rgba(0xffffffcc),
            scrollbar_thumb_hover: rgba(0xfacc15ff),
            radius_sm: px(4.0),
            radius_md: px(6.0),
            radius_lg: px(10.0),
        }
    }

    /// High-contrast light palette (WCAG AAA contrast and crisp borders).
    pub fn high_contrast_light() -> Self {
        Self {
            is_dark: false,
            high_contrast: true,
            background: rgb(0xffffff),
            surface: rgb(0xffffff),
            surface_elevated: rgb(0xf1f5f9),
            surface_hover: rgb(0xe2e8f0),
            surface_active: rgb(0xcbd5e1),
            input_background: rgb(0xffffff),
            border: rgb(0x000000),
            border_strong: rgb(0x000000),
            focus_ring: rgb(0x0000ff),
            text: rgb(0x000000),
            text_muted: rgb(0x1e293b),
            text_on_accent: rgb(0xffffff),
            text_disabled: rgb(0x4b5563),
            accent: rgb(0x0033cc),
            accent_hover: rgb(0x002299),
            accent_active: rgb(0x001166),
            danger: rgb(0x990000),
            success: rgb(0x006622),
            warning: rgb(0x8a4b00),
            control_track: rgb(0xd1d5db),
            control_thumb: rgb(0x000000),
            scrollbar_track: rgba(0xe5e7ebff),
            scrollbar_thumb: rgba(0x000000cc),
            scrollbar_thumb_hover: rgba(0x0033ccff),
            radius_sm: px(4.0),
            radius_md: px(6.0),
            radius_lg: px(10.0),
        }
    }

    fn workbench(light: bool) -> Self {
        let ink = |dark, day| rgb(if light { day } else { dark });
        let accent = ink(0x78d5ba, 0x126653);
        Self {
            is_dark: !light,
            high_contrast: false,
            background: ink(0x111617, 0xf3f5f1),
            surface: ink(0x191f20, 0xfdfefb),
            surface_elevated: ink(0x21292a, 0xe6ece7),
            surface_hover: ink(0x273132, 0xdce6df),
            surface_active: ink(0x2c3b3b, 0xccded6),
            input_background: ink(0x0d1213, 0xffffff),
            border: ink(0x303b3c, 0xcdd7d0),
            border_strong: ink(0x738482, 0x667972),
            focus_ring: accent,
            text: ink(0xedf1ea, 0x17221e),
            text_muted: ink(0xaabbb7, 0x465b54),
            text_on_accent: ink(0x0a231e, 0xffffff),
            text_disabled: ink(0x82928e, 0x657770),
            accent,
            accent_hover: ink(0x94e5ca, 0x0d5847),
            accent_active: ink(0x60bea4, 0x084738),
            danger: ink(0xff9990, 0x9e312d),
            success: ink(0x9cd588, 0x326724),
            warning: ink(0xe7c779, 0x73520b),
            control_track: ink(0x596967, 0x84938e),
            control_thumb: ink(0xf4faf5, 0xffffff),
            scrollbar_track: ink(0x191f20, 0xe6ece7),
            scrollbar_thumb: ink(0x596967, 0x84938e),
            scrollbar_thumb_hover: ink(0xaabbb7, 0x465b54),
            radius_sm: px(2.0),
            radius_md: px(4.0),
            radius_lg: px(6.0),
        }
    }

    /// Selects the appropriate built-in palette from OS appearance and accessibility preferences.
    pub fn from_system(appearance: Appearance, prefs: AccessibilityPreferences) -> Self {
        ThemeFamily::Default.resolve(appearance, prefs)
    }
}

/// A set of four palettes (light, dark and their high-contrast forms) that automatic theme
/// tracking chooses from.
///
/// Register one as an [`crate::App`] global (via [`crate::App::set_theme_family`]) to restyle
/// every window while still following OS appearance and high-contrast changes. An explicit
/// [`crate::App::set_theme`] override wins over the family.
///
/// ```ignore
/// cx.set_theme_family(ThemeFamily::Default);
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ThemeFamily {
    /// [`Theme::light`], [`Theme::dark`], [`Theme::high_contrast_light`] and
    /// [`Theme::high_contrast_dark`].
    #[default]
    Default,
    /// Workbench app surfaces. A cool graphite or paper ground and sea-glass accents
    /// distinguish the running app from the Workbench's indigo controls.
    Workbench,
}

impl Global for ThemeFamily {}

impl ThemeFamily {
    /// The family's palette for an OS appearance and high-contrast preference. An unknown
    /// appearance resolves to the dark palette.
    pub fn resolve(self, appearance: Appearance, prefs: AccessibilityPreferences) -> Theme {
        let light = appearance == Appearance::Light;
        let high_contrast = prefs.high_contrast == Some(true);
        match (self, light, high_contrast) {
            (_, true, true) => Theme::high_contrast_light(),
            (Self::Default, true, false) => Theme::light(),
            (_, false, true) => Theme::high_contrast_dark(),
            (Self::Default, false, false) => Theme::dark(),
            (Self::Workbench, _, false) => Theme::workbench(light),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workbench_palettes_follow_preferences_and_leave_explicit_overrides_intact() {
        let mut app = crate::App::new();
        app.set_theme(Theme::dark());
        app.set_theme_family(ThemeFamily::Workbench);
        assert_eq!(app.theme(), Theme::dark());
        app.use_system_theme();
        for mode in [Appearance::Dark, Appearance::Light] {
            let t = ThemeFamily::Workbench.resolve(mode, Default::default());
            assert_eq!(t.is_dark, mode == Appearance::Dark);
            assert_ne!(
                t.background,
                Theme::from_system(mode, Default::default()).background
            );
            let high = AccessibilityPreferences {
                high_contrast: Some(true),
                ..Default::default()
            };
            assert_eq!(
                ThemeFamily::Workbench.resolve(mode, high),
                Theme::from_system(mode, high)
            );
        }
    }

    #[test]
    fn families_follow_appearance_and_contrast() {
        let standard = AccessibilityPreferences::default();
        let high = AccessibilityPreferences {
            high_contrast: Some(true),
            ..Default::default()
        };
        for appearance in [Appearance::Light, Appearance::Dark, Appearance::Unknown] {
            for prefs in [standard, high] {
                assert_eq!(
                    Theme::from_system(appearance, prefs),
                    ThemeFamily::Default.resolve(appearance, prefs)
                );
            }
        }
    }
}
