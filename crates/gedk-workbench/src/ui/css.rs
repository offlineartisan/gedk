//! Type rules, system font registration, icons, and lightweight text helpers for the Workbench.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use gedk::platform::testing::{find_noto_font, NotoFont};
use gedk::platform::FontId;
use gedk::prelude::*;

/// Registered family for `"JuliaMono", "JetBrains Mono", monospace`.
pub const MONO: &str = "gedk-mono";
/// Registered family for `"Inter", "Adwaita Sans", "Noto Sans", "Cantarell", sans-serif`.
pub const SANS: &str = "gedk-sans";
/// Toolkit-style sans family.
pub const SANS_UI: &str = "gedk-sans-ui";
/// Toolkit-style mono family.
pub const MONO_UI: &str = "gedk-mono-ui";
/// Fixed-pitch code family.
pub const CODE: &str = "gedk-code";

const MONO_STACK: &[&str] = &["JuliaMono", "JetBrains Mono"];
const SANS_STACK: &[&str] = &["Inter", "Adwaita Sans", "Noto Sans", "Cantarell"];

const FAMILIES: [(&str, &[u16]); 4] = [
    (MONO, &[400, 700]),
    (SANS, &[400, 700]),
    (MONO_UI, &[400, 600, 700]),
    (SANS_UI, &[400, 600, 700]),
];

/// Vertical metrics of one loaded face, in font units.
#[derive(Debug, Clone, Copy)]
struct FaceMetrics {
    ascender: f32,
    descender: f32,
    units_per_em: f32,
    avg_advance: f32,
}

thread_local! {
    static FACES: RefCell<HashMap<(&'static str, u16), FaceMetrics>> = RefCell::new(HashMap::new());
    static FONTS: RefCell<HashMap<(&'static str, u16, bool), FontId>> = RefCell::new(HashMap::new());
    static FOCUS: RefCell<HashMap<String, FocusHandle>> = RefCell::new(HashMap::new());
}

/// Text alignment for [`Para`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

/// Line-breaking mode for [`Para`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Flow {
    #[default]
    Wrap,
    Line,
    Clip,
    Ellipsis,
}

/// One styled run inside a [`Para`].
#[derive(Debug, Clone)]
pub struct Span {
    pub ty: Ty,
    pub text: String,
    pub color: Option<Rgba>,
}

impl Span {
    pub fn new(ty: Ty, text: impl Into<String>) -> Self {
        Self {
            ty,
            text: text.into(),
            color: None,
        }
    }

    pub fn color(mut self, color: Rgba) -> Self {
        self.color = Some(color);
        self
    }
}

/// Lightweight paragraph wrapper over `gedk::Div` and `gedk::TextElement`.
#[derive(Debug, Clone)]
pub struct Para {
    base: Ty,
    spans: Vec<Span>,
    flow: Flow,
    align: Align,
}

impl Para {
    pub fn new(base: Ty, spans: Vec<Span>) -> Self {
        Self {
            base,
            spans,
            flow: Flow::Wrap,
            align: Align::Start,
        }
    }

    pub fn flow(mut self, flow: Flow) -> Self {
        self.flow = flow;
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    fn build(self) -> Div {
        let mut container = div()
            .flex()
            .flex_row()
            .font_family(face_name(self.base.family, self.base.weight()))
            .text_size(px(self.base.px()))
            .line_height(px(self.base.line_px()));
        match self.align {
            Align::Start => {}
            Align::Center => container = container.justify_center(),
            Align::End => container = container.justify_end(),
        }
        if matches!(self.flow, Flow::Clip | Flow::Ellipsis) {
            container = container.w_full().min_w(px(0.0)).overflow_hidden();
        }
        if matches!(self.flow, Flow::Line | Flow::Clip | Flow::Ellipsis) {
            container = container.whitespace_nowrap();
        }
        if self.spans.len() == 1 {
            let span = self.spans.into_iter().next().unwrap();
            let text_str = span.ty.cased(&span.text);
            let mut el = TextElement::new(text_str).decorative();
            match self.flow {
                Flow::Wrap => el = el.wrap(),
                Flow::Line => el = el.nowrap(),
                Flow::Clip => el = el.nowrap(),
                Flow::Ellipsis => el = el.nowrap().truncate(),
            }
            if span.ty.family != self.base.family || span.ty.weight() != self.base.weight() {
                container = container.font_family(face_name(span.ty.family, span.ty.weight()));
            }
            if span.ty.px() != self.base.px() {
                container = container.text_size(px(span.ty.px()));
            }
            if span.ty.line_px() != self.base.line_px() {
                container = container.line_height(px(span.ty.line_px()));
            }
            if let Some(c) = span.color {
                container = container.text_color(c);
            }
            return container.child(el);
        }
        for span in self.spans {
            let text_str = span.ty.cased(&span.text);
            let mut el = TextElement::new(text_str).decorative();
            match self.flow {
                Flow::Wrap => el = el.wrap(),
                Flow::Line => el = el.nowrap(),
                Flow::Clip => el = el.nowrap(),
                Flow::Ellipsis => el = el.nowrap().truncate(),
            }
            let mut wrap = div()
                .font_family(face_name(span.ty.family, span.ty.weight()))
                .text_size(px(span.ty.px()))
                .line_height(px(span.ty.line_px()));
            if let Some(c) = span.color {
                wrap = wrap.text_color(c);
            }
            if matches!(self.flow, Flow::Clip | Flow::Ellipsis) {
                wrap = wrap.flex().flex_row().min_w(px(0.0)).overflow_hidden();
            }
            container = container.child(wrap.child(el));
        }
        container
    }
}

impl IntoElement for Para {
    type Element = Div;

    fn into_element(self) -> Self::Element {
        self.build()
    }
}

/// The focus handle kept for a control id, so a control built from a plain `div` keeps its
/// place in the tab order from one frame to the next.
pub fn focus_for(id: &str) -> FocusHandle {
    FOCUS.with(|f| f.borrow_mut().entry(id.to_string()).or_insert_with(FocusHandle::new).clone())
}

/// A `div` that behaves as a push button: focusable, activated by click, Enter or Space, and
/// announced under `name`. The caller styles it.
pub fn press(
    id: impl Into<String>,
    name: impl Into<String>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    press_enabled(id, name, true, on_click)
}

/// Disabled controls keep their accessible name and state, with no focus
/// handle, pointing cursor or activation handler.
pub(crate) fn press_enabled(
    id: impl Into<String>,
    name: impl Into<String>,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let id = id.into();
    let focus = enabled.then(|| focus_for(&id));
    let button = div().id(id).a11y_role(AccessibilityRole::Button).a11y_name(name);
    if let Some(focus) = focus {
        button.cursor_pointer().track_focus(&focus).on_click(on_click)
    } else {
        button.a11y_disabled(true)
    }
}

/// An Adwaita symbolic icon in a 16px box, painted in `color`.
pub fn icon16(source: &'static str, color: Rgba) -> Svg {
    svg().source(source).color(color).w(px(16.0)).h(px(16.0)).flex_shrink_0()
}

pub const ICON_PAN_DOWN: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="#222" fill-rule="evenodd" d="m3.292969 7.707031 4 4c.390625.390625 1.023437.390625 1.414062 0l4-4c.390625-.390625.390625-1.023437 0-1.414062s-1.023437-.390625-1.414062 0L8 9.585938 4.707031 6.292969c-.390625-.390625-1.023437-.390625-1.414062 0s-.390625 1.023437 0 1.414062m0 0"/></svg>"##;
pub const ICON_WINDOW_CLOSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="#2e3436" d="M4 4h1.03125c.253906.011719.511719.128906.6875.3125L8 6.59375l2.3125-2.28125c.265625-.230469.445312-.304688.6875-.3125h1v1c0 .285156-.035156.550781-.25.75L9.46875 8.03125l2.25 2.25c.1875.1875.28125.453125.28125.71875v1h-1c-.265625 0-.53125-.09375-.71875-.28125L8 9.4375l-2.28125 2.28125C5.53125 11.90625 5.265625 12 5 12H4v-1c0-.265625.09375-.53125.28125-.71875l2.28125-2.25L4.28125 5.75C4.070312 5.554688 3.976562 5.28125 4 5zm0 0"/></svg>"##;

fn read_face_metrics(bytes: &[u8]) -> Option<FaceMetrics> {
    let be16 = |o: usize| -> Option<u16> { Some(u16::from_be_bytes([*bytes.get(o)?, *bytes.get(o + 1)?])) };
    let be32 = |o: usize| -> Option<u32> {
        Some(u32::from_be_bytes([
            *bytes.get(o)?,
            *bytes.get(o + 1)?,
            *bytes.get(o + 2)?,
            *bytes.get(o + 3)?,
        ]))
    };
    let base = if bytes.get(0..4)? == b"ttcf" { be32(12)? as usize } else { 0 };
    let tables = be16(base + 4)? as usize;
    let mut hhea = None;
    let mut head = None;
    let mut os2 = None;
    for i in 0..tables {
        let rec = base + 12 + i * 16;
        let tag = bytes.get(rec..rec + 4)?;
        let offset = be32(rec + 8)? as usize;
        match tag {
            b"hhea" => hhea = Some(offset),
            b"head" => head = Some(offset),
            b"OS/2" => os2 = Some(offset),
            _ => {}
        }
    }
    let hhea = hhea?;
    let head = head?;
    Some(FaceMetrics {
        ascender: be16(hhea + 4)? as i16 as f32,
        descender: -(be16(hhea + 6)? as i16 as f32),
        units_per_em: (be16(head + 18)? as f32).max(1.0),
        avg_advance: os2.and_then(|o| be16(o + 2)).map(|v| v as i16 as f32).unwrap_or(0.0),
    })
}

fn face_name(family: &'static str, weight: u16) -> SharedString {
    match (family, weight) {
        (f, 400) => SharedString::new_static(f),
        (MONO, 700) => SharedString::new_static("gedk-mono Bold"),
        (SANS, 700) => SharedString::new_static("gedk-sans Bold"),
        (MONO_UI, 600) => SharedString::new_static("gedk-mono-ui 600"),
        (MONO_UI, 700) => SharedString::new_static("gedk-mono-ui Bold"),
        (SANS_UI, 600) => SharedString::new_static("gedk-sans-ui 600"),
        (SANS_UI, 700) => SharedString::new_static("gedk-sans-ui Bold"),
        (f, 700) => SharedString::from(format!("{f} Bold")),
        (f, w) => SharedString::from(format!("{f} {w}")),
    }
}

#[cfg(target_os = "macos")]
fn macos_system_font_pair(mono: bool) -> Option<(PathBuf, Option<PathBuf>)> {
    let (upright, italic) = if mono {
        ("/System/Library/Fonts/SFNSMono.ttf", "/System/Library/Fonts/SFNSMonoItalic.ttf")
    } else {
        ("/System/Library/Fonts/SFNS.ttf", "/System/Library/Fonts/SFNSItalic.ttf")
    };
    let upright = PathBuf::from(upright);
    if !upright.is_file() {
        return None;
    }
    let italic = PathBuf::from(italic);
    Some((upright, italic.is_file().then_some(italic)))
}

fn configure_system_face(
    engine: &mut gedk::platform::TextEngine,
    id: FontId,
    weight: u16,
    toolkit: bool,
    path: &std::path::Path,
) {
    if cfg!(target_os = "macos")
        && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("SFNS") && !n.contains("Mono"))
    {
        let _ = engine.set_font_variations(id, &[("wght", f32::from(weight)), ("opsz", 17.0)]);
    } else {
        let _ = engine.set_font_variations(id, &[("wght", f32::from(weight))]);
    }
    let _ = engine.set_font_linear_metrics(id, true);
    let _ = engine.set_font_subpixel_positioning(id, true);
    let _ = engine.set_font_ink_clip(id, cfg!(target_os = "linux") && toolkit);
}

/// Loads the system font families and registers them under [`MONO`], [`SANS`], [`MONO_UI`],
/// [`SANS_UI`], and [`CODE`].
pub fn install_desk_fonts(app: &mut App) {
    FONTS.with(|f| f.borrow_mut().clear());
    FACES.with(|f| f.borrow_mut().clear());

    let mut loaded = Vec::new();
    {
        let Some(engine) = app.text_engine_mut() else {
            return;
        };
        let installed: Vec<String> = engine
            .system_fonts()
            .unwrap_or_default()
            .into_iter()
            .map(|f| f.to_ascii_lowercase())
            .collect();
        let find_installed = |stack: &[&str]| -> Option<String> {
            stack
                .iter()
                .find(|name| installed.iter().any(|f| f == &name.to_ascii_lowercase()))
                .map(|name| (*name).to_string())
        };
        let mono_installed = find_installed(MONO_STACK);
        let sans_installed = find_installed(SANS_STACK);
        #[cfg(target_os = "macos")]
        let mono_mac = mono_installed.is_none().then(|| macos_system_font_pair(true)).flatten();
        #[cfg(target_os = "macos")]
        let sans_mac = sans_installed.is_none().then(|| macos_system_font_pair(false)).flatten();
        let mono = mono_installed.unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                find_installed(&["Courier New", "Monaco", "Andale Mono"])
                    .unwrap_or_else(|| "monospace".to_string())
            } else {
                "monospace".to_string()
            }
        });
        let sans_ui = sans_installed.unwrap_or_else(|| "sans-serif".to_string());
        let mut raw_files: HashMap<PathBuf, (Vec<u8>, Option<FaceMetrics>)> = HashMap::new();
        let mut shared_handles: HashMap<(PathBuf, u16, bool, bool), (FontId, Option<FaceMetrics>)> =
            HashMap::new();
        for (name, weights) in FAMILIES {
            let toolkit = matches!(name, MONO_UI | SANS_UI);
            let ink_clip = cfg!(target_os = "linux") && toolkit;
            let family = match name {
                MONO | MONO_UI => mono.as_str(),
                SANS if cfg!(target_os = "linux") => SANS_STACK[0],
                _ => sans_ui.as_str(),
            };
            #[cfg(target_os = "macos")]
            let direct_pair = if matches!(name, MONO | MONO_UI) { mono_mac.as_ref() } else { sans_mac.as_ref() };
            #[cfg(not(target_os = "macos"))]
            let direct_pair: Option<&(PathBuf, Option<PathBuf>)> = None;
            for &weight in weights {
                let code = name == MONO && weight == 400;
                let mut upright = if let Some((up, _)) = direct_pair {
                    Some(up.clone())
                } else {
                    engine.system_font_path(family, i32::from(weight), 100, false).ok().flatten()
                };
                if code && upright.is_none() {
                    upright = engine
                        .system_font_path("monospace", 400, 100, false)
                        .ok()
                        .flatten()
                        .or_else(|| find_noto_font(NotoFont::Latin).ok().flatten());
                }
                for italic in [false, true] {
                    let path = if italic {
                        if let Some((_, it)) = direct_pair {
                            it.clone()
                        } else {
                            engine.system_font_path(family, i32::from(weight), 100, true).ok().flatten()
                        }
                    } else {
                        upright.clone()
                    };
                    let Some(path) = path else { continue };
                    if italic && Some(&path) == upright.as_ref() {
                        continue;
                    }
                    let dedup_key = (path.clone(), weight, italic, ink_clip);
                    let (id, metrics) = if let Some(&existing) = shared_handles.get(&dedup_key) {
                        existing
                    } else {
                        if !raw_files.contains_key(&path) {
                            let Ok(bytes) = std::fs::read(&path) else { continue };
                            let metrics = read_face_metrics(&bytes);
                            raw_files.insert(path.clone(), (bytes, metrics));
                        }
                        let (bytes, metrics) = &raw_files[&path];
                        let Ok(id) = engine.load_font_bytes(bytes) else {
                            continue;
                        };
                        configure_system_face(engine, id, weight, toolkit, &path);
                        let pair = (id, *metrics);
                        shared_handles.insert(dedup_key, pair);
                        pair
                    };
                    loaded.push((name, weight, italic, id, metrics));
                }
            }
        }
    }

    for (name, weight, italic, id, metrics) in loaded {
        FONTS.with(|f| f.borrow_mut().insert((name, weight, italic), id));
        if italic {
            continue;
        }
        app.register_font_family(face_name(name, weight), id);
        if name == MONO && weight == 400 {
            app.set_default_font(id);
            app.register_font_family(CODE, id);
        }
        if let Some(m) = metrics {
            FACES.with(|f| f.borrow_mut().insert((name, weight), m));
        }
    }
}

/// A single CSS-style type rule: family, size, unitless line height, weight, tracking, and case.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ty {
    pub family: &'static str,
    pub size: f32,
    pub leading: f32,
    pub bold: bool,
    pub semibold: bool,
    pub italic: bool,
    pub tracking: f32,
    pub upper: bool,
}

impl Ty {
    pub fn px(&self) -> f32 {
        self.size
    }

    pub const fn mono(size: f32, leading: f32) -> Self {
        Self { family: MONO, size, leading, bold: false, semibold: false, italic: false, tracking: 0.0, upper: false }
    }

    pub const fn sans(size: f32, leading: f32) -> Self {
        Self { family: SANS, size, leading, bold: false, semibold: false, italic: false, tracking: 0.0, upper: false }
    }

    pub const fn mono_ui(size: f32, leading: f32) -> Self {
        Self { family: MONO_UI, size, leading, bold: false, semibold: false, italic: false, tracking: 0.0, upper: false }
    }

    pub const fn sans_ui(size: f32, leading: f32) -> Self {
        Self { family: SANS_UI, size, leading, bold: false, semibold: false, italic: false, tracking: 0.0, upper: false }
    }

    pub const fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    pub const fn semibold(mut self) -> Self {
        self.semibold = true;
        self
    }

    pub const fn italic(mut self) -> Self {
        self.italic = true;
        self
    }

    pub const fn tracking(mut self, em: f32) -> Self {
        self.tracking = em;
        self
    }

    pub const fn upper(mut self) -> Self {
        self.upper = true;
        self
    }

    pub fn toolkit(&self) -> bool {
        self.family == MONO_UI || self.family == SANS_UI
    }

    pub(super) fn weight(&self) -> u16 {
        match (self.bold, self.semibold) {
            (true, _) => 700,
            (false, true) if self.toolkit() => 600,
            (false, true) => 700,
            _ => 400,
        }
    }

    pub fn line_px(&self) -> f32 {
        if self.toolkit() {
            self.pango_line().ceil()
        } else {
            layout_unit(self.px() * self.leading)
        }
    }

    fn pango_line(&self) -> f32 {
        let m = self.face();
        let natural = (m.ascender + m.descender) * self.px() / m.units_per_em;
        if self.leading > 0.0 {
            natural * self.leading
        } else {
            natural
        }
    }

    fn face(&self) -> FaceMetrics {
        FACES
            .with(|f| {
                let f = f.borrow();
                f.get(&(self.family, self.weight())).or_else(|| f.get(&(self.family, 400))).copied()
            })
            .unwrap_or(FaceMetrics {
                ascender: 1000.0,
                descender: 250.0,
                units_per_em: 1000.0,
                avg_advance: 0.0,
            })
    }

    pub fn mono_advance(&self) -> f32 {
        let m = self.face();
        m.avg_advance / m.units_per_em * self.px()
    }

    pub(super) fn cased(&self, s: &str) -> String {
        if self.upper {
            s.to_uppercase()
        } else {
            s.to_string()
        }
    }
}

pub fn layout_unit(v: f32) -> f32 {
    (v * 64.0 + 1e-3).floor() / 64.0
}

/// A block of text that wraps at its container's width.
pub fn text(ty: Ty, color: Rgba, s: impl Into<String>) -> Div {
    set(ty, Some(color), s.into(), Flow::Wrap)
}

/// A single line that never wraps.
pub fn line(ty: Ty, color: Rgba, s: impl Into<String>) -> Div {
    set(ty, Some(color), s.into(), Flow::Line)
}

/// A single line inheriting its container's text color.
pub fn line_in(ty: Ty, s: impl Into<String>) -> Div {
    set(ty, None, s.into(), Flow::Line)
}

/// A single line clipped at its container's width.
pub fn clipped(ty: Ty, color: Rgba, s: impl Into<String>) -> Div {
    set(ty, Some(color), s.into(), Flow::Clip)
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
}

/// A single line that truncates where its container cuts it.
pub fn ellipsized(ty: Ty, color: Rgba, s: impl Into<String>) -> Div {
    set(ty, Some(color), s.into(), Flow::Ellipsis)
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
}

/// A paragraph of spans in the block rule `base`, announced as one piece of text.
pub fn rich(base: Ty, spans: Vec<Span>, flow: Flow) -> Div {
    let name: String = spans.iter().map(|s| s.ty.cased(&s.text)).collect();
    div()
        .a11y_role(AccessibilityRole::StaticText)
        .a11y_name(name)
        .child(Para::new(base, spans).flow(flow))
}

fn set(ty: Ty, color: Option<Rgba>, s: String, flow: Flow) -> Div {
    let mut span = Span::new(ty, s);
    span.color = color;
    rich(ty, vec![span], flow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gedk::platform::{TextDirection, TextEngine};

    #[test]
    fn default_desk_families_shape_ascii_and_digits_in_primary_faces() {
        let mut app = App::new();
        app.attach_text_engine(TextEngine::independent(), None);
        install_desk_fonts(&mut app);
        let engine = app.text_engine().expect("text engine");
        let sample = "37m ago 0123456789";

        for (ty, expect_mono) in [
            (Ty::mono(11., 1.4), true),
            (Ty::mono(26., 1.15).bold(), true),
            (Ty::mono_ui(12., 1.5), true),
            (Ty::mono_ui(12., 1.5).semibold(), true),
            (Ty::mono_ui(12., 1.5).bold(), true),
            (Ty::sans(15., 1.5), false),
            (Ty::sans(15., 1.5).bold(), false),
            (Ty::sans_ui(13., 1.4), false),
            (Ty::sans_ui(13., 1.4).semibold(), false),
            (Ty::sans_ui(13., 1.4).bold(), false),
        ] {
            let font = FONTS
                .with(|f| {
                    let f = f.borrow();
                    f.get(&(ty.family, ty.weight(), ty.italic))
                        .or_else(|| f.get(&(ty.family, ty.weight(), false)))
                        .or_else(|| f.get(&(ty.family, 400, false)))
                        .copied()
                })
                .expect("installed family face");
            for scale in [1.0f32, 2.0f32] {
                let sz = (ty.px().round() * scale).round().max(1.0) as u32;
                let shaped = engine
                    .shape_text(sample, font, sz, TextDirection::Ltr, None, None)
                    .expect("shape sample");
                let glyphs = shaped.glyphs().expect("glyphs");
                assert_eq!(glyphs.len(), sample.len(), "family={} weight={}", ty.family, ty.weight());
                let advs: Vec<f32> = glyphs.iter().map(|g| g.advance / scale).collect();
                if expect_mono {
                    let first = advs[0];
                    assert!(
                        advs.iter().all(|&a| (a - first).abs() < 0.05),
                        "non-uniform mono advances for family={} weight={} scale={scale}: {advs:?}",
                        ty.family,
                        ty.weight(),
                    );
                } else {
                    for &digit_adv in &advs[0..2] {
                        assert!(
                            digit_adv > 0.3 * ty.px() && digit_adv < 0.85 * ty.px(),
                            "digit advance {digit_adv} out of range for sans {}px: {advs:?}",
                            ty.px(),
                        );
                    }
                }
            }
        }
    }
}
