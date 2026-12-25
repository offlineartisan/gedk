//! How the display of each design system looks.
//!
//! The view is display content, so it uses the screen its system already has: ink on a cream VU
//! card, a red LED matrix, a teal VFD. The ids are those of the Workbench's design list.

use crate::color::{Rgba, rgb};
use crate::theme::Theme;

/// How lines are laid down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavetableTrace {
    Line,
    /// A matrix of lamps.
    Dots,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavetableCase {
    AsIs,
    Upper,
    Lower,
}

/// Colours and drawing of a [`super::WavetableView`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavetableStyle {
    /// Behind everything, header included.
    pub well: Rgba,
    /// Text, icons and the frames of the table.
    pub ink: Rgba,
    /// Rules, the floor of the box, and lamps that are off.
    pub dim: Rgba,
    /// The frame that sounds, the selected table and the focus ring.
    pub hot: Rgba,
    pub trace: WavetableTrace,
    /// Light spilling from the sounding frame, 0 to 1. Only for lamps, tubes and phosphor.
    pub glow: f32,
    pub radius: f32,
    pub case: WavetableCase,
}

impl WavetableStyle {
    /// Every id that [`Self::for_design`] knows, instruments first.
    pub const DESIGNS: [&'static str; 30] = [
        "studio-heritage-v1",
        "japanese-industrial-v1",
        "studio-digital-v1",
        "scandinavian-portable-v1",
        "west-coast-modular-v1",
        "broadcast-desk-v1",
        "rational-hifi-v1",
        "split-flap-v1",
        "mastering-rack-v1",
        "deco-cabinet-v1",
        "arcade-phosphor-v1",
        "bench-instrument-v1",
        "playroom-v1",
        "darkroom-v1",
        "kiln-ceramic-v1",
        "nixie-lab-v1",
        "field-radio-v1",
        "cyanotype-v1",
        "factory-control-v1",
        "flight-deck-v1",
        "plex-mainframe-v1",
        "graphite-pro-v1",
        "metro-tile-v1",
        "tonal-garden-v1",
        "aubergine-shell-v1",
        "terminal-amber-v1",
        "flat-pack-v1",
        "ledger-indigo-v1",
        "night-shuffle-v1",
        "paper-block-v1",
    ];

    pub fn new(well: Rgba, ink: Rgba, dim: Rgba, hot: Rgba) -> Self {
        Self {
            well,
            ink,
            dim,
            hot,
            trace: WavetableTrace::Line,
            glow: 0.0,
            radius: 3.0,
            case: WavetableCase::AsIs,
        }
    }

    pub fn from_theme(theme: &Theme) -> Self {
        Self {
            radius: theme.radius_sm.0,
            ..Self::new(
                theme.input_background,
                theme.text,
                theme.text_muted,
                if theme.high_contrast {
                    theme.focus_ring
                } else {
                    theme.accent
                },
            )
        }
    }

    /// The display of a Workbench design system, such as `"studio-heritage-v1"`.
    pub fn for_design(id: &str) -> Option<Self> {
        use WavetableCase::{AsIs, Lower, Upper};
        use WavetableTrace::{Dots, Line};
        // well, ink, dim, hot, trace, glow, radius, case
        let (well, ink, dim, hot, trace, glow, radius, case) = match id {
            // Instruments, from `musicians/panels/gen/{systems,screens}.py`.
            "studio-heritage-v1" => (
                0xf3e8c9, 0x201b14, 0x7d6c52, 0xb8341f, Line, 0.0, 3.0, Upper,
            ),
            "japanese-industrial-v1" => (
                0x0b0202, 0xff4326, 0x5a160d, 0xff4326, Dots, 0.0, 2.0, Upper,
            ),
            "studio-digital-v1" => (
                0xa5b553, 0x1d2510, 0x6d7a37, 0x1d2510, Line, 0.0, 2.0, Upper,
            ),
            "scandinavian-portable-v1" => (
                0x030303, 0xf2f2ee, 0x6b6b68, 0xf05626, Line, 0.0, 3.5, Lower,
            ),
            "west-coast-modular-v1" => (
                0x071612, 0x74f3d6, 0x24594d, 0x74f3d6, Line, 0.8, 2.0, Upper,
            ),
            "broadcast-desk-v1" => (
                0x140a03, 0xffad33, 0x4a2c0c, 0xffad33, Dots, 0.6, 2.0, Upper,
            ),
            "rational-hifi-v1" => (
                0x030303, 0xeceae3, 0x6b6b68, 0x5fd4a7, Line, 0.0, 1.5, Lower,
            ),
            "split-flap-v1" => (
                0x0b0c0d, 0xf4f3ef, 0x7d7d7a, 0xf0be20, Line, 0.0, 2.0, Upper,
            ),
            "mastering-rack-v1" => (
                0x030303, 0xd2e2ff, 0x56657d, 0x4c96ff, Line, 0.0, 1.5, Upper,
            ),
            "deco-cabinet-v1" => (
                0x1d120b, 0xf2e4c4, 0x8a7148, 0xc59c56, Line, 0.0, 1.5, Upper,
            ),
            "arcade-phosphor-v1" => (
                0x030c07, 0x86ffab, 0x2f7a4c, 0x86ffab, Line, 0.0, 2.0, Upper,
            ),
            "bench-instrument-v1" => (
                0x030c07, 0x7dffa0, 0x2f7a4c, 0x7dffa0, Line, 0.0, 1.5, Upper,
            ),
            "playroom-v1" => (
                0x151d31, 0xf3eee2, 0x7f8aa6, 0xf0c23a, Line, 0.0, 4.0, Upper,
            ),
            "darkroom-v1" => (
                0x0b0202, 0xff3b2e, 0x5a160d, 0xff3b2e, Dots, 0.0, 2.0, Upper,
            ),
            "kiln-ceramic-v1" => (
                0xe6ddcb, 0x352d25, 0x8f8270, 0xb3542e, Line, 0.0, 5.0, Lower,
            ),
            "nixie-lab-v1" => (
                0x070605, 0xff8f3c, 0x4d2a16, 0xff8f3c, Line, 0.0, 2.0, Upper,
            ),
            "field-radio-v1" => (
                0x140a03, 0xffad2e, 0x4b2f0c, 0xffad2e, Dots, 0.0, 2.0, Upper,
            ),
            "cyanotype-v1" => (
                0x0f2f55, 0xf0f5fb, 0x8aa6c6, 0xf5c85c, Line, 0.0, 0.0, Upper,
            ),
            "factory-control-v1" => (
                0x020807, 0x74f3d6, 0x24594d, 0x74f3d6, Line, 0.0, 2.0, Upper,
            ),
            "flight-deck-v1" => (
                0x030303, 0xf0f1ec, 0x6b6b68, 0x4be08a, Line, 0.0, 1.5, Upper,
            ),
            // Desktop systems, from `musicians/panels/gen/desktop.py`.
            "plex-mainframe-v1" => (0xffffff, 0x191b1d, 0x9b9d9f, 0x1a5bee, Line, 0.0, 0.0, AsIs),
            "graphite-pro-v1" => (0x151617, 0xeaebed, 0x8c8d8f, 0x2d8afc, Line, 0.0, 8.0, AsIs),
            "metro-tile-v1" => (
                0x0b0b0b, 0xf2f2f2, 0x868686, 0x4d86ff, Line, 0.0, 0.0, Lower,
            ),
            "tonal-garden-v1" => (
                0xdbebde, 0x1b241d, 0x7f9484, 0x21763c, Line, 0.0, 16.0, AsIs,
            ),
            "aubergine-shell-v1" => (0x370b2a, 0xf8f6f5, 0x9c7f93, 0xe75623, Line, 0.0, 6.0, AsIs),
            "terminal-amber-v1" => (
                0x070707, 0xffb346, 0x8a632e, 0xffb346, Line, 0.0, 0.0, Upper,
            ),
            "flat-pack-v1" => (0xffffff, 0x141b24, 0x9da2a8, 0x015ba6, Line, 0.0, 4.0, AsIs),
            "ledger-indigo-v1" => (0xfbfcfe, 0x132946, 0x93a0b3, 0x6556ef, Line, 0.0, 8.0, AsIs),
            "night-shuffle-v1" => (0x121212, 0xf5f5f5, 0x8c8c8c, 0x31d96d, Line, 0.0, 8.0, AsIs),
            "paper-block-v1" => (0xfefdfc, 0x302d29, 0xa19f9b, 0x2784d5, Line, 0.0, 4.0, AsIs),
            _ => return None,
        };
        Some(Self {
            trace,
            glow,
            radius,
            case,
            ..Self::new(rgb(well), rgb(ink), rgb(dim), rgb(hot))
        })
    }

    pub(super) fn print(&self, text: &str) -> String {
        match self.case {
            WavetableCase::AsIs => text.into(),
            WavetableCase::Upper => text.to_uppercase(),
            WavetableCase::Lower => text.to_lowercase(),
        }
    }

    /// Text that explains rather than names: the counter and group headings.
    pub(super) fn caption(&self) -> Rgba {
        blend(self.ink, self.well, 0.12)
    }
}

pub(super) fn blend(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let mix = |a: f32, b: f32| a + (b - a) * t.clamp(0.0, 1.0);
    Rgba {
        r: mix(a.r, b.r),
        g: mix(a.g, b.g),
        b: mix(a.b, b.b),
        a: mix(a.a, b.a),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let light = |c: Rgba| {
            let [r, g, b] = [c.r, c.g, c.b].map(|x| {
                if x <= 0.04045 {
                    x / 12.92
                } else {
                    ((x + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn text_and_the_sounding_frame_are_readable_in_every_design() {
        let designs =
            WavetableStyle::DESIGNS.map(|id| (id, WavetableStyle::for_design(id).unwrap()));
        let themes = [("light", Theme::light()), ("dark", Theme::dark())];
        let themes = themes.map(|(id, theme)| (id, WavetableStyle::from_theme(&theme)));
        for (id, style) in designs.into_iter().chain(themes) {
            let of = |c| contrast(c, style.well);
            assert!(of(style.ink) >= 4.5, "{id} ink {}", of(style.ink));
            assert!(
                of(style.caption()) >= 4.5,
                "{id} caption {}",
                of(style.caption())
            );
            assert!(of(style.hot) >= 3.0, "{id} hot {}", of(style.hot));
        }
    }
}
