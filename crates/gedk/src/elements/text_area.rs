//! Multi-line accessible, wrapping, IME-capable, scrollable text area element (`text_area`).
//!
//! Built on [`TextInputState`] (sharing undo/redo, clipboard, grapheme/word stepping, `max_length`,
//! `read_only`, `disabled`, and `on_change`/`on_submit`). Lines wrap with the same text-server
//! UAX #14 breaks and grapheme clusters as static text, and paint slices of that one shaping.

use std::ops::Range;
use std::rc::Rc;

use gedk_platform::{
    AccessibilityRole, CaretInfo, Corners, CursorShape, Edges, FontId, Rect, SelectionSpan,
    ShapedGlyph,
};

use crate::a11y::AccessibilityNodeSpec;
use crate::app::App;
use crate::color::Rgba;
use crate::dispatch::{
    DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent, ScrollWheelEvent,
};
use crate::element::{Element, ElementId, GlobalElementId};
use crate::elements::caret_nav::{order_split_carets, split_caret_secondary};
use crate::elements::text_input::{TextInputState, length_px_or};
use crate::entity::Entity;
use crate::geometry::{Bounds, Length, Pixels, Point, Size, px, size};
use crate::hitbox::HitboxBehavior;
use crate::layout::LayoutId;
use crate::scroll::ScrollHandle;
use crate::style::{PaintQuad, Style, StyleRefinement, Styled, UnderlineStyle, fill};
use crate::window::Window;

/// A colored background highlight over a UTF-8 byte range of a [`TextArea`]'s committed text.
#[derive(Debug, Clone, PartialEq)]
pub struct TextHighlight {
    /// UTF-8 byte range in [`TextInputState::text`].
    pub range: Range<usize>,
    /// Fill color painted behind the glyphs (for example a semi-transparent search match highlight).
    pub color: Rgba,
    /// Corner radius in logical pixels (default `2.0` via [`TextHighlight::new`]).
    pub corner_radius: f32,
}

impl TextHighlight {
    pub fn new(range: Range<usize>, color: impl Into<Rgba>) -> Self {
        Self {
            range,
            color: color.into(),
            corner_radius: 2.0,
        }
    }

    pub fn corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = radius.max(0.0);
        self
    }
}

/// A foreground color override over a UTF-8 byte range of a [`TextArea`]'s committed text
/// (for example syntax-highlighting tokens).
#[derive(Debug, Clone, PartialEq)]
pub struct TextColorSpan {
    /// UTF-8 byte range in [`TextInputState::text`].
    pub range: Range<usize>,
    /// Glyph color painted for this range.
    pub color: Rgba,
}

impl TextColorSpan {
    pub fn new(range: Range<usize>, color: impl Into<Rgba>) -> Self {
        Self {
            range,
            color: color.into(),
        }
    }
}

/// Constructs an accessible, wrapping, scrollable multi-line [`TextArea`] bound to `state`.
pub fn text_area(state: &Entity<TextInputState>) -> TextArea {
    TextArea {
        state: state.clone(),
        style: StyleRefinement::default(),
        rows: 4,
        wrap: true,
        scroll_handle: None,
        hide_scrollbars: false,
        selection_color: None,
        caret_color: None,
        caret_width: CARET_WIDTH,
        placeholder_color: None,
        focus_border_color: None,
        highlights: Vec::new(),
        color_spans: Vec::new(),
    }
}

/// Multi-line text area element with word wrapping, visual-line keyboard navigation
/// (`Up`/`Down`/`Home`/`End`/`PageUp`/`PageDown`), cross-line selection, IME preedit,
/// [`ScrollHandle`] scrolling (vertical, plus horizontal when unwrapped), shared undo/redo, and
/// AccessKit `MultilineTextField`.
pub struct TextArea {
    state: Entity<TextInputState>,
    style: StyleRefinement,
    rows: usize,
    wrap: bool,
    scroll_handle: Option<ScrollHandle>,
    hide_scrollbars: bool,
    selection_color: Option<Rgba>,
    caret_color: Option<Rgba>,
    caret_width: f32,
    placeholder_color: Option<Rgba>,
    focus_border_color: Option<Rgba>,
    highlights: Vec<TextHighlight>,
    color_spans: Vec<TextColorSpan>,
}

impl TextArea {
    /// Sets the default visible row count used when no explicit height is styled (default `4`).
    pub fn rows(mut self, rows: usize) -> Self {
        self.rows = rows.max(1);
        self
    }

    /// Enables or disables soft word wrapping to the viewport width (default `true`). Unwrapped
    /// lines scroll horizontally to keep the caret in view.
    pub fn wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    /// Attaches an external [`ScrollHandle`] to read and control the scroll position (horizontal
    /// scrolling applies only to unwrapped text).
    pub fn track_scroll(mut self, handle: &ScrollHandle) -> Self {
        self.scroll_handle = Some(handle.clone());
        self
    }

    /// Hides the automatic vertical scrollbar overlay.
    pub fn hide_scrollbars(mut self) -> Self {
        self.hide_scrollbars = true;
        self
    }

    pub fn selection_color(mut self, color: impl Into<Rgba>) -> Self {
        self.selection_color = Some(color.into());
        self
    }

    pub fn caret_color(mut self, color: impl Into<Rgba>) -> Self {
        self.caret_color = Some(color.into());
        self
    }

    /// Sets the caret's width in pixels (default `2`).
    pub fn caret_width(mut self, width: f32) -> Self {
        self.caret_width = width.max(0.0);
        self
    }

    pub fn placeholder_color(mut self, color: impl Into<Rgba>) -> Self {
        self.placeholder_color = Some(color.into());
        self
    }

    pub fn focus_border_color(mut self, color: impl Into<Rgba>) -> Self {
        self.focus_border_color = Some(color.into());
        self
    }

    /// Sets background highlight spans (such as search matches or diagnostics) in committed-text
    /// UTF-8 byte coordinates.
    pub fn highlights(mut self, highlights: impl Into<Vec<TextHighlight>>) -> Self {
        self.highlights = highlights.into();
        self
    }

    /// Replaces background highlight spans in place (useful for wrapper elements populating
    /// highlights during `prepaint`).
    pub fn set_highlights(&mut self, highlights: Vec<TextHighlight>) {
        self.highlights = highlights;
    }

    /// Sets per-range foreground glyph color overrides (such as syntax highlighting) in
    /// committed-text UTF-8 byte coordinates. Uncovered ranges paint with the styled `text_color`.
    pub fn color_spans(mut self, spans: impl Into<Vec<TextColorSpan>>) -> Self {
        self.color_spans = spans.into();
        self
    }
}

impl Styled for TextArea {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

/// Width of the painted caret bar, also the room unwrapped content keeps after its last glyph.
const CARET_WIDTH: f32 = 2.0;

struct PaintedHighlight {
    start: f32,
    end: f32,
    color: Rgba,
    corner_radius: f32,
}

struct ColoredGlyphRun {
    glyphs: Range<usize>,
    x_offset: f32,
    color: Option<Rgba>,
}

struct PreparedLine {
    glyphs: Option<Rc<[ShapedGlyph]>>,
    selection_spans: Vec<SelectionSpan>,
    highlight_spans: Vec<PaintedHighlight>,
    color_runs: Vec<ColoredGlyphRun>,
    preedit_spans: Vec<SelectionSpan>,
    carets: Option<CaretInfo>,
    caret_x_logical: Option<f32>,
}

pub struct TextAreaLayoutState {
    style: Style,
    font_size: f32,
    line_height: f32,
    ascent: f32,
    font_id: Option<FontId>,
    raster_scale: f32,
    showing_placeholder: bool,
    display_text: String,
    selection_color: Rgba,
    caret_color: Rgba,
    placeholder_color: Rgba,
    focus_border_color: Rgba,
}

pub struct TextAreaPrepaintState {
    lines: Vec<PreparedLine>,
    content_height: f32,
    scroll_x: f32,
    scroll_y: f32,
    show_scrollbar: bool,
}

impl Element for TextArea {
    type RequestLayoutState = TextAreaLayoutState;
    type PrepaintState = TextAreaPrepaintState;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Integer(self.state.entity_id().raw() as usize))
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let theme = window.theme(cx);
        let mut style = Style::from_refinement(&self.style);
        if style.background.is_none() {
            style.background = Some(theme.input_background);
        }
        if style.border_color.is_none() {
            style.border_color = Some(if theme.high_contrast {
                theme.border_strong
            } else {
                theme.border
            });
        }
        if style.border_widths.top.0 == 0.0
            && style.border_widths.right.0 == 0.0
            && style.border_widths.bottom.0 == 0.0
            && style.border_widths.left.0 == 0.0
        {
            style.border_widths = crate::geometry::Edges::all(px(1.0));
        }
        if matches!(style.padding.left, Length::Auto | Length::Px(0.0))
            && matches!(style.padding.right, Length::Auto | Length::Px(0.0))
        {
            style.padding.left = Length::Px(10.0);
            style.padding.right = Length::Px(10.0);
        }
        if matches!(style.padding.top, Length::Auto | Length::Px(0.0))
            && matches!(style.padding.bottom, Length::Auto | Length::Px(0.0))
        {
            style.padding.top = Length::Px(8.0);
            style.padding.bottom = Length::Px(8.0);
        }
        if style.corner_radii.top_left.0 == 0.0
            && style.corner_radii.top_right.0 == 0.0
            && style.corner_radii.bottom_right.0 == 0.0
            && style.corner_radii.bottom_left.0 == 0.0
        {
            style.corner_radii = crate::geometry::Corners::all(theme.radius_md);
        }

        let font_size = style
            .font_size
            .unwrap_or_else(|| window.text_style_ref().font_size)
            .0
            .max(1.0);
        let font_family = style
            .font_family
            .as_deref()
            .or(window.text_style_ref().font_family.as_deref());
        let is_bold = style
            .font_weight
            .unwrap_or_else(|| window.font_weight())
            .is_bold();
        let font_id = cx.resolve_font_with_weight(font_family, is_bold);
        let raster_scale = window.text_raster_scale();
        let inv_scale = 1.0 / raster_scale;
        let phys_font_size = (font_size * raster_scale).round().max(1.0) as u32;

        let mut ascent = font_size * 0.85;
        let mut line_height = style
            .line_height
            .or(window.text_style_ref().line_height)
            .map(|lh| lh.0.max(font_size * 1.15))
            .unwrap_or(font_size * 1.35);

        if let Some(font) = font_id
            && let Some(run) = cx.shape_text_run_for_font("Ag", font, phys_font_size, None)
            && let Some((_, h, asc, _)) = run.metrics
        {
            ascent = (asc * inv_scale).max(font_size * 0.75);
            if style.line_height.is_none() && window.text_style_ref().line_height.is_none() {
                line_height = (h * inv_scale).max(font_size * 1.25);
            }
        }

        let pad_top = length_px_or(style.padding.top, 8.0);
        let pad_bottom = length_px_or(style.padding.bottom, 8.0);
        if matches!(style.size.height, Length::Auto) {
            let default_h = (line_height * self.rows as f32 + pad_top + pad_bottom).max(60.0);
            style.size.height = Length::Px(default_h);
        }
        if matches!(style.size.width, Length::Auto) {
            style.size.width = Length::Px(320.0);
        }

        // Ensure multiline mode and wrap setting are synced onto state.
        let (display_text, showing_placeholder) = {
            let st_ent = self.state.clone();
            st_ent.update(cx, |st, _| {
                st.multiline = true;
                st.wrap_lines = self.wrap;
                let display = st.display_string();
                let show_ph = display.is_empty() && !st.placeholder.is_empty();
                let text = if show_ph {
                    st.placeholder.clone()
                } else {
                    display
                };
                (text, show_ph)
            })
        };

        let lid = window.request_layout(&style, &[]);
        (
            lid,
            TextAreaLayoutState {
                style,
                font_size,
                line_height,
                ascent,
                font_id,
                raster_scale,
                showing_placeholder,
                display_text,
                selection_color: self
                    .selection_color
                    .unwrap_or_else(|| theme.accent.opacity(0.35)),
                caret_color: self.caret_color.unwrap_or(theme.text),
                placeholder_color: self.placeholder_color.unwrap_or(theme.text_muted),
                focus_border_color: self.focus_border_color.unwrap_or(theme.focus_ring),
            },
        )
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let caret_width = self.caret_width;
        let pad_l = length_px_or(req.style.padding.left, 10.0);
        let pad_r = length_px_or(req.style.padding.right, 10.0);
        let pad_t = length_px_or(req.style.padding.top, 8.0);
        let pad_b = length_px_or(req.style.padding.bottom, 8.0);
        let scrollbar_reserve = if self.hide_scrollbars { 0.0 } else { 10.0 };
        let content_x = bounds.origin.x.0 + pad_l;
        let content_y = bounds.origin.y.0 + pad_t;
        let content_w = (bounds.size.width.0 - pad_l - pad_r - scrollbar_reserve).max(16.0);
        let viewport_h = (bounds.size.height.0 - pad_t - pad_b).max(req.line_height);

        // Update cached layout geometry on state before computing visual lines.
        let focused_id = window.focused_id();
        let (
            focus_handle,
            disabled,
            read_only,
            label,
            value_for_a11y,
            sel_range,
            composition_start,
            preedit_len,
            caret_display_byte,
            affinity_end,
            needs_scroll_to_caret,
            pending_reveal,
            display_highlights,
            display_color_spans,
            state_scroll_handle,
        ) = {
            let state_ent = self.state.clone();
            let raw_highlights = &self.highlights;
            let raw_color_spans = &self.color_spans;
            state_ent.update(cx, |st, _| {
                st.last_text_origin = Point::new(px(content_x), px(content_y));
                st.last_text_width = content_w;
                st.last_viewport_height = viewport_h;
                st.last_line_height = req.line_height;
                st.last_font_size = req.font_size;
                st.last_font_id = req.font_id;
                st.last_raster_scale = req.raster_scale;
                if let Some(ext) = &self.scroll_handle {
                    st.scroll_handle = ext.clone();
                }
                // Reveal the caret when it moved or the text changed, and when focus arrives:
                // a caret placed while unfocused (initial text, `set_text`) was never revealed.
                let focused = !st.disabled && focused_id == Some(st.focus_handle.id);
                let scroll_caret = st.needs_scroll_to_caret || (focused && !st.focus_settled);
                st.needs_scroll_to_caret = false;
                st.focus_settled = focused;

                let label = st.a11y_label.clone().or_else(|| {
                    if !st.placeholder.is_empty() {
                        Some(st.placeholder.clone())
                    } else {
                        Some("Text Area".to_string())
                    }
                });
                let val = if st.masked {
                    String::new()
                } else {
                    st.text.clone()
                };
                let raw_reveal = st.pending_reveal_range.take();
                // Paint geometry indexes the displayed text, where a masked field shows a
                // three-byte bullet per character: map every committed or composed offset.
                let shown = |b: usize| st.shown_byte(&st.text, b);
                let selection = st.selected_range();
                let composition = st.composition_range();
                let composed = st.composed_string();
                let map_range = |r: &Range<usize>| {
                    let s = st.committed_to_display_byte(&composed, r.start, false);
                    let e = st.committed_to_display_byte(&composed, r.end, true);
                    s.min(e)..s.max(e)
                };
                let pending_reveal = raw_reveal.map(|r| map_range(&r));
                let display_highlights: Vec<TextHighlight> = if req.showing_placeholder {
                    Vec::new()
                } else {
                    let mut out: Vec<TextHighlight> = raw_highlights
                        .iter()
                        .filter_map(|h| {
                            let r = map_range(&h.range);
                            (!r.is_empty()).then_some(TextHighlight {
                                range: r,
                                color: h.color,
                                corner_radius: h.corner_radius,
                            })
                        })
                        .collect();
                    if !out.is_sorted_by_key(|h| h.range.start) {
                        out.sort_by_key(|h| h.range.start);
                    }
                    out
                };
                let display_color_spans: Vec<TextColorSpan> =
                    if req.showing_placeholder || st.disabled {
                        Vec::new()
                    } else {
                        let mut out: Vec<TextColorSpan> = raw_color_spans
                            .iter()
                            .filter_map(|s| {
                                let r = map_range(&s.range);
                                (!r.is_empty()).then_some(TextColorSpan {
                                    range: r,
                                    color: s.color,
                                })
                            })
                            .collect();
                        if !out.is_sorted_by_key(|s| s.range.start) {
                            out.sort_by_key(|s| s.range.start);
                        }
                        out
                    };
                (
                    st.focus_handle.clone(),
                    st.disabled,
                    st.read_only,
                    label,
                    val,
                    shown(selection.start)..shown(selection.end),
                    shown(composition.start),
                    st.shown_byte(&st.preedit, st.preedit.len()),
                    st.shown_byte(&composed, st.display_caret_byte()),
                    st.caret_affinity_end,
                    scroll_caret,
                    pending_reveal,
                    display_highlights,
                    display_color_spans,
                    st.scroll_handle.clone(),
                )
            })
        };

        // Wrap display_text with the same paragraph shaping that paints it below.
        let max_w = if self.wrap { Some(content_w) } else { None };
        let editable = self.state.read(cx).editable_text(&req.display_text, cx);
        let visual_lines = editable.visual_lines(max_w);

        let caret_line_idx = if req.showing_placeholder {
            0
        } else {
            TextInputState::visual_line_index_for_byte(
                &visual_lines,
                caret_display_byte,
                affinity_end,
            )
        };

        let preedit_range: Option<Range<usize>> = if !req.showing_placeholder && preedit_len > 0 {
            Some(composition_start..composition_start + preedit_len)
        } else {
            None
        };
        let active_sel: Option<Range<usize>> =
            if !req.showing_placeholder && !sel_range.is_empty() && preedit_len == 0 {
                Some(sel_range)
            } else {
                None
            };

        // The caret's content-space x on its visual line, before any horizontal scroll.
        let caret_upstream = affinity_end && preedit_len == 0;
        let caret_x_content = if req.showing_placeholder {
            None
        } else {
            visual_lines
                .get(caret_line_idx)
                .map(|vl| editable.caret_x(vl, caret_display_byte, caret_upstream))
        };

        // Wrapped lines fit the viewport; unwrapped lines scroll horizontally out to the widest
        // line plus room for the caret after its last glyph.
        let content_height = (visual_lines.len().max(1) as f32) * req.line_height;
        let content_width = if self.wrap {
            content_w
        } else {
            let widest = visual_lines.iter().map(|vl| vl.width).fold(0.0, f32::max);
            (widest + caret_width).max(content_w)
        };
        let max_x = (content_width - content_w).max(0.0);
        let max_y = (content_height - viewport_h).max(0.0);
        let vp_size = size(px(content_w), px(viewport_h));
        let content_sz = size(px(content_width), px(content_height));

        let active_handle = self.scroll_handle.as_ref().unwrap_or(&state_scroll_handle);
        let _ = active_handle.update_layout(vp_size, content_sz, Point::new(px(max_x), px(max_y)));

        // Auto-scroll to reveal an explicitly requested range, or keep the caret in view when
        // it moved or the text was edited.
        let is_focused = !disabled && window.focused_id() == Some(focus_handle.id);
        if let Some(reveal) = pending_reveal {
            let line_idx =
                TextInputState::visual_line_index_for_byte(&visual_lines, reveal.start, false);
            if let Some(vl) = visual_lines.get(line_idx) {
                let top = line_idx as f32 * req.line_height;
                let bottom = top + req.line_height;
                let (x0, x1) = if !reveal.is_empty() {
                    editable
                        .selection(vl, reveal.clone())
                        .into_iter()
                        .next()
                        .map(|(a, b)| (a.min(b), a.max(b)))
                        .unwrap_or_else(|| {
                            let x = editable.caret_x(vl, reveal.start, false);
                            (x, x + caret_width)
                        })
                } else {
                    let x = editable.caret_x(vl, reveal.start, false);
                    (x, x + caret_width)
                };
                let margin_y = 24.0_f32.min((viewport_h * 0.25).max(0.0));
                let margin_x = 24.0_f32.min((content_w * 0.25).max(0.0));
                let cur_x = active_handle.offset().x.0.clamp(0.0, max_x);
                let cur_y = active_handle.offset().y.0.clamp(0.0, max_y);
                let target_y = if top >= cur_y + margin_y && bottom <= cur_y + viewport_h - margin_y
                {
                    cur_y
                } else {
                    (top - viewport_h / 3.0).clamp(0.0, max_y)
                };
                let target_x = if max_x <= 0.0
                    || (x0 >= cur_x + margin_x && x1 <= cur_x + content_w - margin_x)
                {
                    cur_x
                } else if x0 < cur_x + margin_x {
                    (x0 - margin_x).clamp(0.0, max_x)
                } else {
                    (x1 - (content_w - margin_x))
                        .min(x0 - margin_x)
                        .clamp(0.0, max_x)
                };
                active_handle.set_offset(Point::new(px(target_x), px(target_y)));
            }
        } else if is_focused && needs_scroll_to_caret {
            let caret_top = caret_line_idx as f32 * req.line_height;
            active_handle.scroll_into_view(Bounds::new(
                Point::new(px(caret_x_content.unwrap_or(0.0)), px(caret_top)),
                Size::new(px(caret_width), px(req.line_height)),
            ));
        }

        let scroll_key = id.map(GlobalElementId::stable_hash);
        let scroll_x = active_handle.offset().x.0.clamp(0.0, max_x);
        let scroll_y = active_handle.offset().y.0.clamp(0.0, max_y);
        if let Some(k) = scroll_key {
            window.set_scroll_offset(k, Point::new(px(scroll_x), px(scroll_y)));
        }
        // Programmatic handle changes (`scroll_to_bottom`, `set_offset`, ...) request a redraw.
        window.track_scroll_handle(active_handle);

        // Per-line glyphs, selection, preedit, and caret geometry, all sliced from the one
        // paragraph shaping the lines were wrapped on.
        let mut prepared_lines = Vec::with_capacity(visual_lines.len());
        let mut caret_screen_x = content_x;
        let mut caret_screen_y = content_y + (caret_line_idx as f32) * req.line_height - scroll_y;
        let inv_scale = 1.0 / req.raster_scale;
        let mut hl_cursor = 0usize;
        let mut color_cursor = 0usize;

        for (line_idx, vl) in visual_lines.iter().enumerate() {
            let glyphs = editable.line_glyphs(vl);
            let to_spans = |spans: Vec<(f32, f32)>| -> Vec<SelectionSpan> {
                spans
                    .into_iter()
                    .map(|(start, end)| SelectionSpan { start, end })
                    .collect()
            };

            // Selection spans intersecting this visual line.
            let mut selection_spans = Vec::new();
            if let Some(ref sel) = active_sel {
                let includes_newline =
                    vl.hard_break && sel.start <= vl.byte_range.end && sel.end > vl.byte_range.end;
                selection_spans = to_spans(editable.selection(vl, sel.clone()));
                if selection_spans.is_empty() {
                    if includes_newline {
                        // Empty line selected across newline: paint a visible selection pill.
                        let start_x = vl.width;
                        selection_spans.push(SelectionSpan {
                            start: start_x,
                            end: start_x + req.font_size * 0.45,
                        });
                    }
                } else if includes_newline && let Some(last) = selection_spans.last_mut() {
                    last.end += req.font_size * 0.35;
                }
            }

            // Background highlight spans intersecting this visual line.
            let mut highlight_spans = Vec::new();
            if !display_highlights.is_empty() && !vl.byte_range.is_empty() {
                while hl_cursor < display_highlights.len()
                    && display_highlights[hl_cursor].range.end <= vl.byte_range.start
                {
                    hl_cursor += 1;
                }
                let mut hi = hl_cursor;
                while hi < display_highlights.len()
                    && display_highlights[hi].range.start < vl.byte_range.end
                {
                    let h = &display_highlights[hi];
                    if h.range.end > vl.byte_range.start {
                        for (start, end) in editable.selection(vl, h.range.clone()) {
                            highlight_spans.push(PaintedHighlight {
                                start,
                                end,
                                color: h.color,
                                corner_radius: h.corner_radius,
                            });
                        }
                    }
                    hi += 1;
                }
            }

            // Optional per-range foreground glyph color runs intersecting this visual line.
            let mut color_runs = Vec::new();
            if !display_color_spans.is_empty()
                && !vl.byte_range.is_empty()
                && let Some(gs) = glyphs.as_deref()
                && !gs.is_empty()
            {
                while color_cursor < display_color_spans.len()
                    && display_color_spans[color_cursor].range.end <= vl.byte_range.start
                {
                    color_cursor += 1;
                }
                let mut ci = color_cursor;
                while ci < display_color_spans.len()
                    && display_color_spans[ci].range.start < vl.byte_range.end
                {
                    ci += 1;
                }
                let line_spans = &display_color_spans[color_cursor..ci];
                if !line_spans.is_empty() {
                    let color_at = |byte: usize| -> Option<Rgba> {
                        // Scan active slice (last overlapping span wins; fast O(log n) probe
                        // when non-overlapping via partition_point).
                        let idx = line_spans.partition_point(|s| s.range.start <= byte);
                        for s in line_spans[..idx].iter().rev() {
                            if byte < s.range.end {
                                return Some(s.color);
                            }
                        }
                        None
                    };
                    let mut pen_x = 0.0f32;
                    let mut run_start = 0usize;
                    while run_start < gs.len() {
                        let c = color_at(editable.byte_of(gs[run_start].start.max(0) as u32));
                        let mut run_end = run_start + 1;
                        let mut run_adv = gs[run_start].advance
                            * inv_scale
                            * f32::from(gs[run_start].repeat.max(1));
                        while run_end < gs.len()
                            && color_at(editable.byte_of(gs[run_end].start.max(0) as u32)) == c
                        {
                            run_adv += gs[run_end].advance
                                * inv_scale
                                * f32::from(gs[run_end].repeat.max(1));
                            run_end += 1;
                        }
                        color_runs.push(ColoredGlyphRun {
                            glyphs: run_start..run_end,
                            x_offset: pen_x,
                            color: c,
                        });
                        pen_x += run_adv;
                        run_start = run_end;
                    }
                }
            }

            // Preedit underline spans intersecting this visual line.
            let preedit_spans = match preedit_range {
                Some(ref pre) => to_spans(editable.selection(vl, pre.clone())),
                None => Vec::new(),
            };

            // Caret geometry on the caret's visual line.
            let mut carets = None;
            let mut caret_x_logical = None;
            if line_idx == caret_line_idx
                && let Some(cx_log) = caret_x_content
            {
                carets = editable
                    .carets(vl, caret_display_byte)
                    .map(|ci| order_split_carets(ci, caret_upstream));
                caret_x_logical = Some(cx_log);
                caret_screen_x = content_x + cx_log - scroll_x;
                caret_screen_y = content_y + (line_idx as f32) * req.line_height - scroll_y;
            }

            prepared_lines.push(PreparedLine {
                glyphs,
                selection_spans,
                highlight_spans,
                color_runs,
                preedit_spans,
                carets,
                caret_x_logical,
            });
        }

        // The text as line and text-run children of the accessible node. The selection anchor
        // is whichever end of the selection the caret is not on.
        let a11y_origin = Point::new(px(content_x - scroll_x), px(content_y - scroll_y));
        let a11y_text = if window.is_inert() {
            None
        } else if req.showing_placeholder {
            // The placeholder is a hint, not text the field holds.
            self.state
                .read(cx)
                .a11y_empty_text(cx, req.line_height, a11y_origin)
        } else {
            let anchor = match &active_sel {
                Some(sel) if sel.start == caret_display_byte => sel.end,
                Some(sel) => sel.start,
                None => caret_display_byte,
            };
            self.state.read(cx).a11y_area_text(
                cx,
                &req.display_text,
                max_w,
                req.line_height,
                a11y_origin,
                anchor,
                caret_display_byte,
                caret_line_idx,
            )
        };

        if window.is_inert() {
            return TextAreaPrepaintState {
                lines: prepared_lines,
                content_height,
                scroll_x,
                scroll_y,
                show_scrollbar: !self.hide_scrollbars && max_y > 0.5,
            };
        }

        if is_focused && !read_only {
            window.set_ime_active(
                true,
                Bounds::new(
                    Point::new(px(caret_screen_x), px(caret_screen_y)),
                    Size::new(px(caret_width), px(req.line_height)),
                ),
            );
        }

        let focus_id = if disabled {
            None
        } else {
            window.register_focus(&focus_handle);
            Some(focus_handle.id)
        };
        let element_key = scroll_key;
        let dispatch_node = window.push_dispatch_node();
        let cursor = if disabled {
            CursorShape::Arrow
        } else {
            CursorShape::IBeam
        };
        let hitbox = window.insert_hitbox(
            bounds,
            HitboxBehavior::Normal,
            Some(cursor),
            Some(dispatch_node),
            element_key,
        );

        let node = window.dispatch_node_mut(dispatch_node);
        node.element_key = element_key;
        node.bounds = bounds;
        node.hitbox_id = Some(hitbox);
        node.focus_id = focus_id;

        // Capture-phase key handling so editing keys cannot be stolen by global keymaps.
        let st_key = self.state.clone();
        node.key_down.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let (on_change, on_submit, snapshot) = st_key.update(app, |st, cx| {
                let (changed, _, oc, os) = st.handle_key_down(ev, win, cx.app());
                let snap = if oc.is_some() || os.is_some() {
                    Some(st.text.clone())
                } else {
                    None
                };
                // Notify on every edit, with or without an on_change handler.
                if changed {
                    cx.notify();
                }
                (oc, os, snap)
            });
            if let Some(text) = snapshot {
                if let Some(cb) = on_change {
                    cb(&text, win, app);
                }
                if let Some(cb) = on_submit {
                    cb(&text, win, app);
                }
            }
        }));

        let st_text = self.state.clone();
        node.text_input.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let (on_change, snapshot) = st_text.update(app, |st, cx| {
                if st.handle_text_input(ev, win) {
                    cx.notify();
                    (st.on_change.clone(), Some(st.text.clone()))
                } else {
                    (None, None)
                }
            });
            if let (Some(cb), Some(text)) = (on_change, snapshot) {
                cb(&text, win, app);
            }
        }));

        let st_pre = self.state.clone();
        node.ime_preedit.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            st_pre.update(app, |st, cx| {
                st.handle_ime_preedit(ev, win);
                cx.notify();
            });
        }));

        // Mouse-wheel scrolling synced with ScrollHandle. Unwrapped text also scrolls horizontally,
        // from a horizontal wheel or Shift with a vertical one.
        let handle_wheel = active_handle.clone();
        let line_h = req.line_height;
        let scrolls_x = max_x > 0.0;
        node.scroll
            .push(Rc::new(move |ev: &ScrollWheelEvent, phase, win, _app| {
                if phase == DispatchPhase::Bubble && !win.is_event_consumed() {
                    let raw = ev.delta.pixel_delta(px(line_h.max(20.0)));
                    let (mut dx, mut dy) = (raw.x.0, raw.y.0);
                    if scrolls_x
                        && ev
                            .modifiers
                            .contains(gedk_platform::Modifiers::SHIFT)
                        && dx.abs() < 1e-4
                    {
                        (dx, dy) = (dy, 0.0);
                    }
                    if !scrolls_x {
                        dx = 0.0;
                    }
                    // ScrollWheel delta follows the content-translation convention: negative dy
                    // scrolls downward (increasing scroll offset).
                    if (dx.abs() > 0.0 || dy.abs() > 0.0)
                        && handle_wheel.scroll_by(Point::new(px(-dx), px(-dy)))
                    {
                        if let Some(k) = element_key {
                            win.set_scroll_offset(k, handle_wheel.offset());
                        }
                        win.mark_dirty();
                        win.mark_event_consumed();
                    }
                }
            }));

        // Optional vertical scrollbar click & drag (Capture phase so it takes priority over text
        // selection). The drag lives on the window, so it survives the redraws it triggers.
        let show_scrollbar = !self.hide_scrollbars && max_y > 0.5;
        if show_scrollbar && let Some(drag_key) = element_key {
            let handle_down = active_handle.clone();
            let st_sb = self.state.clone();
            let sb_bounds = Bounds::new(
                Point::new(px(bounds.origin.x.0), px(content_y)),
                Size::new(bounds.size.width, px(viewport_h)),
            );
            node.mouse_down
                .push(Rc::new(move |ev: &MouseDownEvent, phase, win, app| {
                    if phase != DispatchPhase::Capture || ev.button != MouseButton::Left {
                        return;
                    }
                    let cur_y = handle_down.offset().y.0;
                    if let Some((track, thumb)) = crate::scroll::vertical_scrollbar_rects(
                        sb_bounds,
                        content_height,
                        cur_y,
                        false,
                    ) && ev.position.x.0 >= track.x - 2.0
                        && ev.position.x.0 <= track.x + track.width + 2.0
                        && ev.position.y.0 >= track.y
                        && ev.position.y.0 <= track.y + track.height
                    {
                        let new_y = crate::scroll::pointer_to_scroll_offset(
                            ev.position.y.0,
                            track.y,
                            track.height,
                            thumb.height,
                            max_y,
                        );
                        handle_down.set_offset(Point::new(handle_down.offset().x, px(new_y)));
                        // The press sets the view itself: focus it brings must not snap the
                        // view back to the caret.
                        st_sb.update(app, |st, _| st.focus_settled = true);
                        win.set_scroll_offset(drag_key, handle_down.offset());
                        win.capture_pointer_with_on_cancel(|_, _| {});
                        win.begin_scrollbar_drag(drag_key, true);
                        win.mark_dirty();
                        win.stop_propagation();
                    }
                }));

            let handle_move = active_handle.clone();
            node.mouse_move
                .push(Rc::new(move |ev: &MouseMoveEvent, phase, win, _app| {
                    if phase != DispatchPhase::Bubble
                        || ev.pressed_button != Some(MouseButton::Left)
                        || win.scrollbar_drag_axis(drag_key).is_none()
                    {
                        return;
                    }
                    let cur_y = handle_move.offset().y.0;
                    if let Some((track, thumb)) = crate::scroll::vertical_scrollbar_rects(
                        sb_bounds,
                        content_height,
                        cur_y,
                        false,
                    ) {
                        let new_y = crate::scroll::pointer_to_scroll_offset(
                            ev.position.y.0,
                            track.y,
                            track.height,
                            thumb.height,
                            max_y,
                        );
                        handle_move.set_offset(Point::new(handle_move.offset().x, px(new_y)));
                        win.set_scroll_offset(drag_key, handle_move.offset());
                        win.mark_dirty();
                        win.stop_propagation();
                    }
                }));
        }

        let st_md = self.state.clone();
        node.mouse_down.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let notify = st_md.update(app, |st, cx| {
                let changed = st.handle_mouse_down_multiline(ev, win, cx.app());
                cx.notify();
                st.change_notification(changed)
            });
            if let Some((cb, text)) = notify {
                cb(&text, win, app);
            }
        }));

        let st_mm = self.state.clone();
        node.mouse_move.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let notify = st_mm.update(app, |st, cx| {
                let changed = st.handle_mouse_move_multiline(ev, win, cx.app());
                cx.notify();
                st.change_notification(changed)
            });
            if let Some((cb, text)) = notify {
                cb(&text, win, app);
            }
        }));

        let st_mu = self.state.clone();
        node.mouse_up.push(Rc::new(move |ev, phase, win, app| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            if element_key.is_some_and(|k| win.scrollbar_drag_axis(k).is_some()) {
                win.release_pointer_capture();
                return;
            }
            st_mu.update(app, |st, cx| {
                st.handle_mouse_up(ev, win);
                cx.notify();
            });
        }));

        let st_blur = self.state.clone();
        node.focus_change.push(Rc::new(move |focused, win, app| {
            if !focused {
                win.set_ime_active(false, Bounds::default());
                st_blur.update(app, |st, cx| {
                    st.dragging = false;
                    st.clear_preedit();
                    cx.notify();
                });
            }
        }));

        window.pop_dispatch_node();
        if focus_id.is_some() {
            window.pop_focus();
        }

        // Publish AccessKit MultilineTextField node with SetValue action support.
        let parent_key = window.current_accessibility_parent();
        let a11y_key = window.next_accessibility_key(
            element_key,
            focus_id,
            AccessibilityRole::MultilineTextField,
        );
        let st_a11y = self.state.clone();
        let on_set_value = if !disabled && !read_only {
            Some(Rc::new(move |val: &str, win: &mut Window, app: &mut App| {
                let (oc, text) = st_a11y.update(app, |st, cx| {
                    st.set_text(val);
                    cx.notify();
                    (st.on_change.clone(), st.text.clone())
                });
                win.mark_dirty();
                if let Some(cb) = oc {
                    cb(&text, win, app);
                }
            }) as crate::a11y::A11yValueHandler)
        } else {
            None
        };

        window.push_accessibility_node(AccessibilityNodeSpec {
            key: a11y_key,
            parent_key,
            role: AccessibilityRole::MultilineTextField,
            name: label,
            description: None,
            value: Some(value_for_a11y),
            tooltip: None,
            bounds,
            focus_id,
            disabled,
            hidden: false,
            modal: false,
            busy: false,
            live: false,
            read_only,
            checked: None,
            selected: None,
            expanded: None,
            numeric_value: None,
            labelled_by: Vec::new(),
            described_by: Vec::new(),
            active_descendant: None,
            text: a11y_text,
            on_click: None,
            on_set_value,
            on_set_numeric_value: None,
            on_increment: None,
            on_decrement: None,
        });

        TextAreaPrepaintState {
            lines: prepared_lines,
            content_height,
            scroll_x,
            scroll_y,
            show_scrollbar,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let caret_width = self.caret_width;
        let theme = window.theme(cx);
        let (focus_id, disabled) = {
            let st = self.state.read(cx);
            (st.focus_handle.id, st.disabled)
        };
        let is_focused = !disabled && window.focused_id() == Some(focus_id);

        let border_color = if is_focused {
            req.focus_border_color
        } else {
            req.style.border_color.unwrap_or(theme.border)
        };
        let border_widths = if is_focused {
            crate::geometry::Edges::all(px(2.0))
        } else {
            req.style.border_widths
        };
        if let Some(bg) = req.style.background {
            let opacity = if disabled { 0.55 } else { 1.0 };
            window.paint_quad(PaintQuad {
                bounds,
                corner_radii: req.style.corner_radii,
                background: bg.opacity(opacity),
                border_widths,
                border_color: border_color.opacity(opacity),
                border_style: req.style.border_style,
            });
        }

        let pad_l = length_px_or(req.style.padding.left, 10.0);
        let pad_r = length_px_or(req.style.padding.right, 10.0);
        let pad_t = length_px_or(req.style.padding.top, 8.0);
        let pad_b = length_px_or(req.style.padding.bottom, 8.0);
        let scrollbar_reserve = if prepaint.show_scrollbar { 10.0 } else { 0.0 };
        let clip_bounds = Bounds::new(
            Point::new(px(bounds.origin.x.0 + pad_l), px(bounds.origin.y.0 + pad_t)),
            Size::new(
                px((bounds.size.width.0 - pad_l - pad_r - scrollbar_reserve).max(0.0)),
                px((bounds.size.height.0 - pad_t - pad_b).max(0.0)),
            ),
        );

        let text_x = bounds.origin.x.0 + pad_l - prepaint.scroll_x;
        let text_y_start = bounds.origin.y.0 + pad_t - prepaint.scroll_y;
        let text_color = if disabled {
            theme.text_disabled
        } else if req.showing_placeholder {
            req.placeholder_color
        } else {
            req.style.text_color.unwrap_or(theme.text)
        };

        let sel_color = req.selection_color;
        let caret_color = req.caret_color;
        let line_h = req.line_height;
        let ascent = req.ascent;
        let raster_scale = req.raster_scale;
        let clip_top = clip_bounds.origin.y.0;
        let clip_bottom = clip_top + clip_bounds.size.height.0;

        window.with_content_mask(clip_bounds, |win| {
            for (i, line) in prepaint.lines.iter().enumerate() {
                let line_y = text_y_start + (i as f32) * line_h;
                if line_y + line_h < clip_top - 2.0 || line_y > clip_bottom + 2.0 {
                    continue;
                }
                let baseline_y = line_y + ascent;

                // 1. Selection spans on this line.
                for span in &line.selection_spans {
                    let x0 = text_x + span.start.min(span.end);
                    let w = (span.end - span.start).abs().max(1.0);
                    win.paint_quad(fill(
                        Bounds::new(Point::new(px(x0), px(line_y)), Size::new(px(w), px(line_h))),
                        sel_color,
                    ));
                }

                // 2. Background highlight spans (such as search matches) behind glyphs.
                for hl in &line.highlight_spans {
                    let x0 = (text_x + hl.start.min(hl.end)).round();
                    let x1 = (text_x + hl.start.max(hl.end)).round();
                    let w = (x1 - x0).max(1.0);
                    win.scene_mut().insert_quad(
                        Rect::new(x0, line_y.round(), w, line_h.round().max(1.0)),
                        hl.color.to_array(),
                        [0.0; 4],
                        Corners::all(hl.corner_radius),
                        Edges::ZERO,
                    );
                }

                // 3. Shaped glyphs (with optional per-range foreground colors).
                if let Some(gs) = line.glyphs.as_deref()
                    && !gs.is_empty()
                {
                    if line.color_runs.is_empty() {
                        win.scene_mut().insert_shaped_glyphs_scaled(
                            gs,
                            text_x,
                            baseline_y,
                            text_color.to_array(),
                            raster_scale,
                        );
                    } else {
                        for run in &line.color_runs {
                            let color = run.color.unwrap_or(text_color);
                            win.scene_mut().insert_shaped_glyphs_scaled(
                                &gs[run.glyphs.clone()],
                                text_x + run.x_offset,
                                baseline_y,
                                color.to_array(),
                                raster_scale,
                            );
                        }
                    }
                }

                // 3. IME preedit underline spans.
                for span in &line.preedit_spans {
                    let x0 = text_x + span.start.min(span.end);
                    let w = (span.end - span.start).abs().max(1.0);
                    let ul = UnderlineStyle {
                        thickness: px(1.5),
                        color: Some(caret_color),
                        wavy: false,
                    };
                    win.scene_mut().insert_underline(
                        Rect::new(x0, baseline_y + 2.0, w, ul.thickness.0),
                        caret_color.to_array(),
                        ul.thickness.0,
                        false,
                    );
                }

                // 4. Caret when focused on this line: the full line at the affinity's x, plus
                // a thin marker for the other half of a caret split by a run boundary.
                if is_focused && let Some(caret_x) = line.caret_x_logical {
                    win.paint_quad(fill(
                        Bounds::new(
                            Point::new(px(text_x + caret_x), px(line_y)),
                            Size::new(px(caret_width), px(line_h)),
                        ),
                        caret_color,
                    ));
                    if let Some(secondary) = line.carets.as_ref().and_then(split_caret_secondary) {
                        win.paint_quad(fill(
                            Bounds::new(
                                Point::new(px(text_x + secondary.x), px(baseline_y + secondary.y)),
                                Size::new(px(1.5), px(secondary.height)),
                            ),
                            caret_color.opacity(0.65),
                        ));
                    }
                }
            }
        });

        if prepaint.show_scrollbar {
            let sb_bounds = Bounds::new(
                Point::new(px(bounds.origin.x.0), px(bounds.origin.y.0 + pad_t)),
                Size::new(
                    bounds.size.width,
                    px((bounds.size.height.0 - pad_t - pad_b).max(0.0)),
                ),
            );
            crate::scroll::paint_scrollbars(
                window,
                &theme,
                sb_bounds,
                size(bounds.size.width, px(prepaint.content_height)),
                Point::new(px(0.0), px(prepaint.scroll_y)),
                false,
                true,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gedk_platform::{AccessibilityRole, Modifiers};

    use super::*;
    use crate::app::Context;
    use crate::element::{IntoElement, Render};
    use crate::elements::div;
    use crate::testing::TestApp;

    struct EditorView {
        area: Entity<TextInputState>,
        scroll: ScrollHandle,
        width: f32,
        height: f32,
    }

    impl Render for EditorView {
        fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().p(px(10.0)).child(
                text_area(&self.area)
                    .track_scroll(&self.scroll)
                    .w(px(self.width))
                    .h(px(self.height)),
            )
        }
    }

    #[test]
    fn text_area_enter_newline_ctrl_enter_submit_undo_redo_and_a11y() {
        let submitted: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let sub_c = Rc::clone(&submitted);

        let mut harness = TestApp::open_window(420.0, 260.0, |app| {
            let area = app.new_entity(|cx| {
                TextInputState::new_multiline(cx)
                    .a11y_label("Description")
                    .placeholder("Write notes")
                    .on_submit(move |txt, _, _| sub_c.borrow_mut().push(txt.to_string()))
            });
            app.new_entity(|_| EditorView {
                area,
                scroll: ScrollHandle::new(),
                width: 300.0,
                height: 120.0,
            })
        });

        let node = harness
            .find_by_name("Description")
            .expect("multiline a11y node");
        assert_eq!(node.role, AccessibilityRole::MultilineTextField);
        assert!(!node.disabled);
        assert!(!node.read_only);

        assert!(harness.click_by_name("Description"));
        harness.type_text("Hello");
        harness.press_key("enter", Modifiers::empty());
        harness.type_text("World");
        assert_eq!(
            harness.read_root().area.read(harness.app()).text(),
            "Hello\nWorld"
        );
        assert!(
            submitted.borrow().is_empty(),
            "plain Enter should insert newline, not submit"
        );

        // Ctrl+Enter submits without inserting newline.
        harness.press_key("enter", Modifiers::CTRL);
        assert_eq!(submitted.borrow().as_slice(), &["Hello\nWorld"]);
        assert_eq!(
            harness.read_root().area.read(harness.app()).text(),
            "Hello\nWorld"
        );

        // Undo / Redo shared with TextInputState.
        harness.press_key("z", Modifiers::CTRL);
        assert_eq!(
            harness.read_root().area.read(harness.app()).text(),
            "Hello\n"
        );
        harness.press_key("y", Modifiers::CTRL);
        assert_eq!(
            harness.read_root().area.read(harness.app()).text(),
            "Hello\nWorld"
        );

        // Verify AccessKit node value reflects current multi-line text.
        let node = harness.find_by_name("Description").unwrap();
        assert_eq!(node.value.as_deref(), Some("Hello\nWorld"));
    }

    #[test]
    fn text_area_edits_notify_observers_without_an_on_change_handler() {
        let mut harness = TestApp::open_window(420.0, 260.0, |app| {
            let area = app.new_entity(|cx| TextInputState::new_multiline(cx).a11y_label("Notes"));
            app.new_entity(|_| EditorView {
                area,
                scroll: ScrollHandle::new(),
                width: 300.0,
                height: 120.0,
            })
        });
        let area = harness.read_root().area.clone();
        let notified = Rc::new(std::cell::Cell::new(0));
        let counter = Rc::clone(&notified);
        let _sub = harness
            .app_mut()
            .observe(&area, move |_, _| counter.set(counter.get() + 1));
        assert!(harness.click_by_name("Notes"));
        let before = notified.get();
        harness.type_text("a");
        assert!(notified.get() > before, "typed text must notify");
        let before = notified.get();
        harness.press_key("enter", Modifiers::empty());
        assert!(notified.get() > before, "editing keys must notify");
    }

    #[test]
    fn text_area_visual_line_navigation_selection_and_ime() {
        let mut harness = TestApp::open_window(400.0, 260.0, |app| {
            // Narrow 110px width forces soft wrapping of the long first paragraph.
            let area = app.new_entity(|cx| {
                TextInputState::new_multiline(cx)
                    .a11y_label("Body")
                    .with_text("alpha beta gamma delta\nsecond line")
            });
            app.new_entity(|_| EditorView {
                area,
                scroll: ScrollHandle::new(),
                width: 110.0,
                height: 120.0,
            })
        });

        assert!(harness.click_by_name("Body"));
        // Ctrl+Home moves to start of document (byte 0).
        harness.press_key("home", Modifiers::CTRL);
        assert_eq!(
            harness
                .read_root()
                .area
                .read(harness.app())
                .cursor_byte_offset(),
            0
        );

        // End moves to end of visual line 0 (which is before "second line" due to soft wrap).
        harness.press_key("end", Modifiers::empty());
        let line0_end = harness
            .read_root()
            .area
            .read(harness.app())
            .cursor_byte_offset();
        let newline_pos = harness
            .read_root()
            .area
            .read(harness.app())
            .text()
            .find('\n')
            .unwrap();
        assert!(
            line0_end > 0 && line0_end < newline_pos,
            "End should stop at end of first wrapped visual line ({line0_end} vs newline {newline_pos})"
        );

        // Home returns to start of visual line 0 (byte 0).
        harness.press_key("home", Modifiers::empty());
        assert_eq!(
            harness
                .read_root()
                .area
                .read(harness.app())
                .cursor_byte_offset(),
            0
        );

        // Shift+Down selects across visual lines.
        harness.press_key("down", Modifiers::SHIFT);
        let sel = harness
            .read_root()
            .area
            .read(harness.app())
            .selected_text()
            .to_string();
        assert!(!sel.is_empty(), "Shift+Down should select across lines");

        // Down again reaches the next line; Up moves back.
        harness.press_key("down", Modifiers::empty());
        let after_down = harness
            .read_root()
            .area
            .read(harness.app())
            .cursor_byte_offset();
        harness.press_key("up", Modifiers::empty());
        let after_up = harness
            .read_root()
            .area
            .read(harness.app())
            .cursor_byte_offset();
        assert!(
            after_up < after_down,
            "Up should move to a previous visual line"
        );

        // IME preedit + commit inserts inline at caret.
        harness.press_key("end", Modifiers::CTRL);
        harness.send_ime_preedit("かな", 0, 2);
        assert_eq!(
            harness.read_root().area.read(harness.app()).preedit(),
            "かな"
        );
        assert!(harness.window().ime_state().active);
        harness.send_ime_commit("仮名");
        assert_eq!(harness.read_root().area.read(harness.app()).preedit(), "");
        assert!(
            harness
                .read_root()
                .area
                .read(harness.app())
                .text()
                .ends_with("仮名")
        );
    }

    #[test]
    fn text_area_ime_caret_follows_the_composition_cursor() {
        let mut harness = TestApp::open_window(400.0, 260.0, |app| {
            let area = app.new_entity(|cx| {
                TextInputState::new_multiline(cx)
                    .a11y_label("Body")
                    .with_text("first\nsecond")
            });
            app.new_entity(|_| EditorView {
                area,
                scroll: ScrollHandle::new(),
                width: 300.0,
                height: 120.0,
            })
        });
        assert!(harness.click_by_name("Body"));
        harness.press_key("end", Modifiers::CTRL);
        let mut caret = |cursor: i32| {
            harness.send_ime_preedit("abc", cursor, cursor);
            harness.window().ime_state().cursor_rect.origin
        };
        let (start, end) = (caret(0), caret(3));
        assert!(start.x < end.x, "IME caret at 0 and 3: {start:?}, {end:?}");
        assert_eq!(start.y, end.y, "the caret stays on the composition's line");
        let one_char = (end.x.0 - start.x.0) / 3.0;
        assert!((caret(1).x.0 - start.x.0 - one_char).abs() < 0.01);
        let area = harness.read_root().area.clone();
        assert_eq!(area.read(harness.app()).preedit(), "abc");
    }

    #[test]
    fn programmatic_scrolling_redraws_the_text_area() {
        let many_lines = (1..=30)
            .map(|i| format!("Line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut harness = TestApp::open_window(600.0, 400.0, |app| {
            let area = app.new_entity(|cx| {
                TextInputState::new_multiline(cx)
                    .a11y_label("Log")
                    .with_text(many_lines)
            });
            app.new_entity(|_| EditorView {
                area,
                scroll: ScrollHandle::new(),
                width: 200.0,
                height: 80.0,
            })
        });
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("home", Modifiers::CTRL);
        harness.draw();
        let scroll = harness.read_root().scroll.clone();
        assert_eq!(scroll.offset().y.0, 0.0);
        assert!(!harness.window().needs_redraw(harness.app()));
        let caret_y = harness.window().ime_state().cursor_rect.origin.y.0;

        scroll.scroll_to_bottom();
        let offset = scroll.offset().y.0;
        assert!(offset > 0.0);
        assert!(
            harness.window().needs_redraw(harness.app()),
            "scroll_to_bottom must invalidate the frame"
        );

        // The redraw paints the caret line (still the first) scrolled up by the new offset.
        harness.draw();
        assert_eq!(scroll.offset().y.0, offset);
        let scrolled_y = harness.window().ime_state().cursor_rect.origin.y.0;
        assert!(
            (scrolled_y - (caret_y - offset)).abs() < 0.01,
            "caret y {scrolled_y}, expected {caret_y} - {offset}"
        );
        // Syncing the element's window scroll offset settles within one more frame.
        harness.draw();
        assert!(!harness.window().needs_redraw(harness.app()));
        assert_eq!(
            harness.window().ime_state().cursor_rect.origin.y.0,
            scrolled_y
        );
    }

    #[test]
    fn text_area_scrollbar_thumb_drag_survives_redraws() {
        let many_lines = (1..=40)
            .map(|i| format!("Line {i:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut harness = TestApp::open_window(360.0, 200.0, |app| {
            let area = app.new_entity(|cx| {
                TextInputState::new_multiline(cx)
                    .a11y_label("Log")
                    .with_text(many_lines)
            });
            app.new_entity(|_| EditorView {
                area,
                scroll: ScrollHandle::new(),
                width: 240.0,
                height: 120.0,
            })
        });
        let scroll = harness.read_root().scroll.clone();
        let bounds = harness.find_by_name("Log").expect("text area node").bounds;
        // The track hugs the right border, inside the 8px top padding.
        let track_x = bounds.origin.x.0 + bounds.size.width.0 - 5.0;
        let top = bounds.origin.y.0 + 12.0;

        harness.press_mouse_at(track_x, top);
        let pressed = scroll.offset().y.0;
        harness.move_mouse(track_x, top + 40.0);
        let first = scroll.offset().y.0;
        assert!(
            first > pressed,
            "thumb drag must scroll ({pressed} -> {first})"
        );
        harness.move_mouse(track_x, top + 80.0);
        let second = scroll.offset().y.0;
        assert!(
            second > first,
            "drag must continue across redraws ({first} -> {second})"
        );
        harness.release_mouse_at(track_x, top + 80.0);
        harness.move_mouse(track_x, top);
        assert_eq!(scroll.offset().y.0, second, "release must end the drag");
    }

    #[test]
    fn text_area_scroll_handle_page_up_page_down_and_disabled() {
        let many_lines = (1..=30)
            .map(|i| format!("Line {i:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut harness = TestApp::open_window(360.0, 200.0, |app| {
            let area = app.new_entity(|cx| {
                TextInputState::new_multiline(cx)
                    .a11y_label("Log")
                    .with_text(many_lines)
            });
            app.new_entity(|_| EditorView {
                area,
                scroll: ScrollHandle::new(),
                width: 240.0,
                height: 80.0,
            })
        });

        let scroll = harness.read_root().scroll.clone();
        assert!(
            scroll.max_offset().y.0 > 100.0,
            "30 lines in 80px viewport should overflow vertically"
        );

        // Focus and move to top: caret auto-scrolls viewport back to y=0.
        assert!(harness.click_by_name("Log"));
        harness.press_key("home", Modifiers::CTRL);
        assert!(scroll.offset().y.0 < 1.0);

        // PageDown moves down multiple visual lines and scrolls viewport.
        harness.press_key("pagedown", Modifiers::empty());
        harness.press_key("pagedown", Modifiers::empty());
        let cursor_after_pgdn = harness
            .read_root()
            .area
            .read(harness.app())
            .cursor_byte_offset();
        assert!(cursor_after_pgdn > 15);
        assert!(
            scroll.offset().y.0 > 0.0,
            "caret should auto-scroll viewport"
        );

        // PageUp moves back up.
        harness.press_key("pageup", Modifiers::empty());
        let cursor_after_pgup = harness
            .read_root()
            .area
            .read(harness.app())
            .cursor_byte_offset();
        assert!(cursor_after_pgup < cursor_after_pgdn);

        // Mouse wheel scrolls ScrollHandle.
        let before_wheel = scroll.offset().y.0;
        harness.scroll_at(60.0, 40.0, 0.0, -3.0);
        assert!(scroll.offset().y.0 > before_wheel);

        // Disabled state blocks editing and exposes a11y disabled=true.
        harness.update_root(|v, cx| {
            v.area.update(cx, |st, _| st.disabled = true);
            cx.notify();
        });
        let node = harness.find_by_name("Log").unwrap();
        assert!(node.disabled);
        let before_text = harness
            .read_root()
            .area
            .read(harness.app())
            .text()
            .to_string();
        harness.type_text("should-not-insert");
        assert_eq!(
            harness.read_root().area.read(harness.app()).text(),
            before_text
        );
    }

    #[test]
    fn text_area_ime_composition_over_a_selection_shows_in_place_of_it() {
        let mut harness = TestApp::open_window(400.0, 260.0, |app| {
            let area = app.new_entity(|cx| {
                TextInputState::new_multiline(cx)
                    .a11y_label("Body")
                    .with_text("first\nWWWW")
            });
            app.new_entity(|_| EditorView {
                area,
                scroll: ScrollHandle::new(),
                width: 300.0,
                height: 120.0,
            })
        });
        let area = harness.read_root().area.clone();
        assert!(harness.click_by_name("Body"));
        harness.press_key("a", Modifiers::CTRL);

        harness.send_ime_preedit("x", 1, 1);
        assert_eq!(area.read(harness.app()).display_string(), "x");
        let composing = harness.window().ime_state().cursor_rect.origin;

        harness.send_ime_preedit("", 0, 0);
        assert_eq!(area.read(harness.app()).display_string(), "first\nWWWW");
        assert_eq!(area.read(harness.app()).selected_range(), 0..10);

        harness.send_ime_preedit("x", 1, 1);
        harness.send_ime_commit("x");
        assert_eq!(area.read(harness.app()).text(), "x");
        assert_eq!(
            harness.window().ime_state().cursor_rect.origin,
            composing,
            "the composition caret sits where the commit puts the caret"
        );
    }

    struct SmallAreaView {
        area: Entity<TextInputState>,
        wrap: bool,
    }

    impl Render for SmallAreaView {
        fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().p(px(10.0)).child(
                text_area(&self.area)
                    .wrap(self.wrap)
                    .w(px(200.0))
                    .h(px(80.0)),
            )
        }
    }

    /// The IME caret rect lies inside the text area's bounds.
    fn assert_caret_in_view(harness: &TestApp<SmallAreaView>, what: &str) {
        let area = harness.find_by_name("Body").unwrap().bounds;
        let caret = harness.window().ime_state().cursor_rect;
        assert!(
            caret.origin.x.0 >= area.origin.x.0
                && caret.origin.x.0 + caret.size.width.0 <= area.origin.x.0 + area.size.width.0
                && caret.origin.y.0 >= area.origin.y.0
                && caret.origin.y.0 + caret.size.height.0 <= area.origin.y.0 + area.size.height.0,
            "{what}: caret {caret:?} outside the area {area:?}"
        );
    }

    #[test]
    fn focusing_a_text_area_reveals_its_caret() {
        let long_line = "W".repeat(100);
        let many_lines: String = (0..30).map(|n| format!("line {n}\n")).collect();
        for (wrap, text) in [(false, long_line), (true, many_lines)] {
            // The caret lands at the end both from the initial text and from a `set_text` while
            // unfocused; neither is revealed until focus arrives.
            for via_set_text in [false, true] {
                let initial = if via_set_text { "" } else { text.as_str() }.to_string();
                let mut harness = TestApp::open_window(600.0, 400.0, move |app| {
                    let area = app.new_entity(|cx| {
                        TextInputState::new_multiline(cx)
                            .a11y_label("Body")
                            .with_text(initial)
                    });
                    app.new_entity(|_| SmallAreaView { area, wrap })
                });
                if via_set_text {
                    let area = harness.read_root().area.clone();
                    area.update(harness.app_mut(), |st, _| st.set_text(text.clone()));
                    harness.force_draw();
                }
                harness.press_key("tab", Modifiers::empty());
                assert_caret_in_view(&harness, &format!("wrap={wrap} set_text={via_set_text}"));
            }
        }
    }

    struct StyledAreaView {
        area: Entity<TextInputState>,
        scroll: ScrollHandle,
        wrap: bool,
        highlights: Vec<TextHighlight>,
        color_spans: Vec<TextColorSpan>,
    }

    impl Render for StyledAreaView {
        fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().p(px(10.0)).child(
                text_area(&self.area)
                    .wrap(self.wrap)
                    .track_scroll(&self.scroll)
                    .highlights(self.highlights.clone())
                    .color_spans(self.color_spans.clone())
                    .w(px(260.0))
                    .h(px(120.0)),
            )
        }
    }

    #[test]
    fn programmatic_cursor_selection_and_reveal_range_work_without_focus() {
        let mut text = String::from("cafe\u{0301} alpha\n");
        for i in 1..=35 {
            text.push_str(&format!("line {i:02}\n"));
        }
        let target_offset = text.len();
        let target_line = format!("{}farRightTarget\n", "x".repeat(120));
        let target_word_start = target_offset + 120;
        let target_word_end = target_word_start + "farRightTarget".len();
        text.push_str(&target_line);

        let mut harness = TestApp::open_window(600.0, 400.0, |app| {
            let area = app.new_entity(|cx| {
                TextInputState::new_multiline(cx)
                    .a11y_label("Editor")
                    .with_text(text.clone())
            });
            app.new_entity(|_| StyledAreaView {
                area,
                scroll: ScrollHandle::new(),
                wrap: false,
                highlights: Vec::new(),
                color_spans: Vec::new(),
            })
        });

        let area = harness.read_root().area.clone();
        let scroll = harness.read_root().scroll.clone();

        // `set_cursor` snaps inside a multi-codepoint grapheme ("e\u{0301}" = bytes 3..6) to 3.
        area.update(harness.app_mut(), |st, _| st.set_cursor(4));
        assert_eq!(area.read(harness.app()).cursor_byte_offset(), 3);
        assert!(area.read(harness.app()).selected_text().is_empty());

        // `set_selection` selects committed UTF-8 byte ranges cleanly and clamps past EOF.
        let alpha_start = text.find("alpha").unwrap();
        area.update(harness.app_mut(), |st, _| {
            st.set_selection(alpha_start..alpha_start + 5);
        });
        assert_eq!(area.read(harness.app()).selected_text(), "alpha");

        // `reveal_range` scrolls an unfocused TextArea both vertically and horizontally
        // without changing the caret or selection.
        assert_eq!(scroll.offset().y.0, 0.0);
        assert_eq!(scroll.offset().x.0, 0.0);
        area.update(harness.app_mut(), |st, _| {
            st.reveal_range(target_word_start..target_word_end);
        });
        harness.force_draw();
        assert!(
            scroll.offset().y.0 > 300.0,
            "expected vertical scroll to deep range, got y={}",
            scroll.offset().y.0
        );
        assert!(
            scroll.offset().x.0 > 200.0,
            "expected horizontal scroll to wide range, got x={}",
            scroll.offset().x.0
        );
        assert_eq!(
            area.read(harness.app()).selected_text(),
            "alpha",
            "reveal_range must not alter selection"
        );
    }

    #[test]
    fn text_area_paints_highlights_and_per_range_color_spans() {
        let kw_color = Rgba::new(0.85, 0.35, 0.15, 1.0);
        let str_color = Rgba::new(0.15, 0.75, 0.35, 1.0);
        let hl_color = Rgba::new(0.95, 0.75, 0.10, 0.55);
        let text = "const greeting = \"hello world\";\n";
        let kw_range = 0..5; // "const"
        let str_range = 17..30; // "\"hello world\""
        let hl_range = 18..23; // "hello"

        let mut harness = TestApp::open_window(600.0, 400.0, |app| {
            let engine = gedk_platform::TextEngine::independent();
            app.attach_text_engine(engine, None);
            #[cfg(feature = "bundled-fonts")]
            app.load_bundled_fonts().expect("load bundled fonts");

            let area = app.new_entity(|cx| {
                TextInputState::new_multiline(cx)
                    .a11y_label("Code")
                    .with_text(text)
            });
            app.new_entity(|_| StyledAreaView {
                area,
                scroll: ScrollHandle::new(),
                wrap: false,
                highlights: vec![TextHighlight::new(hl_range.clone(), hl_color)],
                color_spans: vec![
                    TextColorSpan::new(kw_range.clone(), kw_color),
                    TextColorSpan::new(str_range.clone(), str_color),
                ],
            })
        });
        harness.force_draw();

        let close = |a: [f32; 4], b: [f32; 4]| (0..4).all(|i| (a[i] - b[i]).abs() < 0.02);
        let quads = harness.window().scene().quads();
        assert!(
            quads
                .iter()
                .any(|q| close(q.background, hl_color.to_array())),
            "expected highlight quad with color {hl_color:?}"
        );
        let sprites = harness.window().scene().monochrome_sprites();
        assert!(
            sprites.iter().any(|s| close(s.color, kw_color.to_array())),
            "expected keyword glyphs in {kw_color:?}"
        );
        assert!(
            sprites.iter().any(|s| close(s.color, str_color.to_array())),
            "expected string glyphs in {str_color:?}"
        );
    }
}
