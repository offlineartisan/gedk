//! Native GEDK Workbench theme (light and dark, with high-contrast accessibility support).

use gedk::prelude::*;
use std::{cell::Cell, sync::OnceLock};

/// Semantic color palette for GEDK Workbench surfaces.
#[derive(Debug, Clone, Copy)]
pub struct DeskPalette {
    pub is_dark: bool,
    pub ground: Rgba,
    pub rail: Rgba,
    pub card: Rgba,
    pub surface: Rgba,
    pub surface_hover: Rgba,
    pub surface_selected: Rgba,
    pub border: Rgba,
    pub border_subtle: Rgba,
    pub border_strong: Rgba,
    pub on_accent: Rgba,
    pub ink: Rgba,
    pub ink_dim: Rgba,
    pub ink_muted: Rgba,
    pub accent: Rgba,
    pub ok: Rgba,
    pub warn: Rgba,
    pub error: Rgba,
    pub diff_add_bg: Rgba,
    pub diff_rem_bg: Rgba,
    pub diff_hunk_bg: Rgba,
}

impl DeskPalette {
    pub fn from_theme(theme: &Theme) -> Self {
        resolved(theme.is_dark, theme.high_contrast).desk
    }

    pub(super) fn for_scheme(dark: bool) -> Self {
        resolved(dark, current().kit.high_contrast).desk
    }

    pub fn dark(high_contrast: bool) -> Self {
        resolved(true, high_contrast).desk
    }

    pub fn light(high_contrast: bool) -> Self {
        resolved(false, high_contrast).desk
    }

    pub fn tone(&self, tone: &str) -> Rgba {
        match tone {
            "ok" | "good" | "tone-ok" => self.ok,
            "warn" | "warning" | "tone-warn" => self.warn,
            "error" | "fail" | "tone-error" => self.error,
            "accent" | "tone-accent" => self.accent,
            _ => self.ink_dim,
        }
    }

    pub fn clear_color(&self) -> [f32; 4] {
        self.ground.to_array()
    }
}

struct Spec {
    dark: bool,
    radii: [u8; 4],
    paper: [u32; 7],
    text: [u32; 7],
    controls: [u32; 5],
    scroll: [u32; 3],
    tooltip: u32,
}

const DEFAULT_DARK: Spec = Spec {
    dark: true,
    radii: [0, 0, 4, 0],
    paper: [0x101211, 0x161817, 0x060707, 0x232625, 0x70736c, 0x1c1f1e, 0x232625],
    text: [0xecebe4, 0xa9aaa2, 0x7a81cf, 0x7a81cf, 0x2f9c86, 0xd9c95c, 0xdd4840],
    controls: [0x161817, 0x3a3e3c, 0x101211, 0x3a3e3c, 0x7a81cf],
    scroll: [0x232625, 0x70736c, 0xa9aaa2],
    tooltip: 0x111114,
};

const DEFAULT_LIGHT: Spec = Spec {
    dark: false,
    paper: [0xf6f5f0, 0xeceae3, 0xeeede6, 0xd4d2c9, 0x70736c, 0xe3e1d9, 0xe1e2dc],
    text: [0x171918, 0x4c4e49, 0x4c54ad, 0x4c54ad, 0x1f7b68, 0x947a13, 0xbd2f28],
    controls: [0xeceae3, 0xa7a59b, 0xf6f5f0, 0xa7a59b, 0x4c54ad],
    scroll: [0xe1e2dc, 0x767a73, 0x565a54],
    ..DEFAULT_DARK
};

pub(super) struct Tokens {
    pub desk: DeskPalette,
    pub kit: Theme,
    pub button: Rgba,
    pub tooltip: [Rgba; 2],
    pub radius: f32,
}

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let channel = |x: f32, y: f32| ((x + (y - x) * t) * 255.).round() / 255.;
    Rgba::new(channel(a.r, b.r), channel(a.g, b.g), channel(a.b, b.b), 1.)
}

fn luminance(c: Rgba) -> f32 {
    let linear = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    linear(c.r) * 0.2126 + linear(c.g) * 0.7152 + linear(c.b) * 0.0722
}

fn ratio(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn opposite(bg: Rgba) -> Rgba {
    if luminance(bg) < 0.179 {
        white()
    } else {
        black()
    }
}

fn readable(color: Rgba, worst: Rgba, min: f32) -> Rgba {
    let bg = luminance(worst);
    let end = opposite(worst);
    for step in 0..=32 {
        let c = mix(color, end, step as f32 / 32.);
        if ratio(luminance(c), bg) >= min && (luminance(c) > bg) == (end == white()) {
            return c;
        }
    }
    end
}

impl Spec {
    fn resolve(&self, high_contrast: bool) -> Tokens {
        let [ground, surface, rail, rule, outline, hot, down] = self.paper.map(rgb);
        let [text, secondary, brand, link, success, warning, danger] = self.text.map(rgb);
        let [button, _edge, field, _field_edge, focus] = self.controls.map(rgb);
        let [radius, entry, check, menu] = self.radii.map(f32::from);
        let end = if self.dark { white() } else { black() };
        let state = |c, amount| {
            if c == ground || ratio(luminance(c), luminance(end)) < 6. {
                mix(ground, end, amount)
            } else {
                c
            }
        };
        let hover = state(hot, 0.055);
        let pressed = state(down, 0.11);
        let worst = [ground, surface, rail, hover, pressed, button, field]
            .into_iter()
            .min_by(|a, b| {
                ratio(luminance(*a), luminance(end)).total_cmp(&ratio(luminance(*b), luminance(end)))
            })
            .unwrap();
        let ink_on = |c| readable(c, worst, 4.5);
        let ink = if high_contrast { end } else { ink_on(text) };
        let dim = if high_contrast { ink } else { ink_on(secondary) };
        let accent = ink_on(if ratio(luminance(brand), luminance(ground)) < 3. && link != text {
            link
        } else {
            brand
        });
        let border = if high_contrast { ink } else { rule };
        let strong = if high_contrast { ink } else { outline };
        let card = if self.dark {
            rgb(0x141615)
        } else {
            rgb(0xfcfbf7)
        };
        let desk = DeskPalette {
            card,
            on_accent: opposite(accent),
            is_dark: self.dark,
            ground,
            rail,
            surface,
            surface_hover: hover,
            surface_selected: pressed,
            border,
            border_strong: strong,
            border_subtle: mix(border, ground, 0.5),
            ink,
            ink_dim: dim,
            ink_muted: if high_contrast {
                ink
            } else {
                ink_on(mix(dim, ground, 0.23))
            },
            accent,
            ok: ink_on(success),
            warn: ink_on(warning),
            error: ink_on(danger),
            diff_add_bg: success.opacity(0.12),
            diff_rem_bg: danger.opacity(0.12),
            diff_hunk_bg: accent.opacity(0.1),
        };
        let [track, thumb, over] = self.scroll.map(rgb);
        let on_accent = opposite(accent);
        let kit = Theme {
            is_dark: self.dark,
            high_contrast,
            background: ground,
            surface,
            surface_elevated: surface,
            surface_hover: hover,
            surface_active: pressed,
            input_background: field,
            border,
            border_strong: strong,
            focus_ring: readable(focus, worst, 3.),
            text: ink,
            text_muted: dim,
            text_disabled: desk.ink_muted,
            accent,
            text_on_accent: on_accent,
            accent_hover: mix(accent, end, 0.12),
            accent_active: mix(accent, end, 0.24),
            danger: desk.error,
            success: desk.ok,
            warning: desk.warn,
            control_track: pressed,
            control_thumb: ink,
            scrollbar_track: track,
            scrollbar_thumb: readable(thumb, track, 3.),
            scrollbar_thumb_hover: readable(over, track, 4.5),
            radius_sm: px(check),
            radius_md: px(entry),
            radius_lg: px(menu),
        };
        let tooltip = rgb(self.tooltip);
        Tokens {
            desk,
            kit,
            button,
            tooltip: [tooltip, opposite(tooltip)],
            radius,
        }
    }
}

fn resolved(dark: bool, high: bool) -> &'static Tokens {
    static CACHE: [[OnceLock<Tokens>; 2]; 2] =
        [const { [const { OnceLock::new() }; 2] }; 2];
    CACHE[dark as usize][high as usize].get_or_init(|| {
        if dark {
            DEFAULT_DARK.resolve(high)
        } else {
            DEFAULT_LIGHT.resolve(high)
        }
    })
}

thread_local! {
    static ACTIVE: Cell<&'static Tokens> = Cell::new(resolved(true, false));
}

pub(super) fn current() -> &'static Tokens {
    ACTIVE.get()
}

/// A flat dashed outline distinguishes unavailable controls even when high
/// contrast makes muted and normal text identical.
pub(super) fn disabled(el: Div) -> Div {
    let p = current().desk;
    el.a11y_disabled(true)
        .bg(p.surface)
        .border_1()
        .border_dashed()
        .border_color(p.border_strong)
        .text_color(p.ink_muted)
}

/// No-op bevel helper (classic beveled skins removed).
pub(super) fn bevel(el: Div, _sunken: bool) -> Div {
    el
}

pub fn btv_theme(dark: bool, high_contrast: bool) -> Theme {
    resolved(dark, high_contrast).kit.clone()
}

pub fn appearance(app: &mut App, dark: bool, high: bool) {
    let theme = resolved(dark, high);
    ACTIVE.set(theme);
    app.set_theme(theme.kit.clone());
}

pub fn startup(app: &mut App, dark: bool, high: bool) {
    super::css::install_desk_fonts(app);
    appearance(app, dark, high);
}

pub const TYPE_LEAD: f32 = 28.0;
pub const TYPE_FEATURE: f32 = 20.0;
pub const TYPE_STANDARD: f32 = 16.0;
pub const TYPE_BODY: f32 = 14.0;
pub const TYPE_BRIEF: f32 = 13.0;
pub const TYPE_META: f32 = 12.0;

/// Small bordered chip.
pub fn chip(label: impl Into<String>, color: Rgba, palette: &DeskPalette) -> Div {
    div()
        .flex()
        .items_center()
        .px(px(6.0))
        .py(px(2.0))
        .bg(palette.surface_selected)
        .border_1()
        .border_color(palette.border)
        .rounded(px(current().radius))
        .text_size(px(TYPE_META))
        .text_color(color)
        .child(label.into())
}

/// Hairline horizontal divider.
pub fn divider(palette: &DeskPalette) -> Div {
    div().w_full().h(px(1.0)).bg(palette.border).flex_shrink_0()
}
