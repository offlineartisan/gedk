//! Reusable procedural audio UI widgets built on `gedk` (`MIT OR Apache-2.0`).
//!
//! Includes:
//! - [`RotaryKnob`]: endless-drag pointer-captured knob with `PathBuilder` arc dial and AccessKit `Slider`.
//! - [`JackSocket`]: Eurorack jack socket with decimated tri-color LED ring (green +, red -, blue poly RMS).
//! - [`Fader`]: linear fader with track, groove, cap, and AccessKit `Slider`.
//! - [`AudioSwitch`]: 2-way toggle or N-way stepped selector with LED indicator.
//! - [`Oscilloscope`]: batched `PathBuilder` waveform scope with graticule and trigger alignment.
//! - [`LevelMeter`]: peak/RMS bar meter with peak hold and clip LED.

use std::f32::consts::PI;

use gedk::prelude::*;
use gedk_platform::{CursorShape, MouseMode, WindowId};

// ---------------------------------------------------------------------------
// Rotary Knob
// ---------------------------------------------------------------------------

/// Pointer-capture drag state for a [`RotaryKnob`].
#[derive(Debug, Clone, Default)]
pub struct KnobDragState {
    pub dragging: bool,
    pub origin: Point<Pixels>,
}

/// Reusable procedural rotary knob descriptor.
#[derive(Debug, Clone)]
pub struct RotaryKnob {
    pub id: String,
    pub label: String,
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub step: f64,
    pub unit: String,
    pub diameter: f32,
    pub accent: Rgba,
    pub dragging: bool,
    pub learn_badge: Option<String>,
}

impl RotaryKnob {
    pub fn new(id: impl Into<String>, label: impl Into<String>, value: f64, min: f64, max: f64) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            value,
            min,
            max,
            default: (min + max) * 0.5,
            step: ((max - min) * 0.01).max(1e-4),
            unit: String::new(),
            diameter: 36.0,
            accent: rgb(0x38bdf8),
            dragging: false,
            learn_badge: None,
        }
    }

    pub fn default_value(mut self, default: f64) -> Self {
        self.default = default;
        self
    }

    pub fn step(mut self, step: f64) -> Self {
        self.step = step.max(1e-6);
        self
    }

    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }

    pub fn diameter(mut self, px_size: f32) -> Self {
        self.diameter = px_size.max(16.0);
        self
    }

    pub fn accent(mut self, color: Rgba) -> Self {
        self.accent = color;
        self
    }

    pub fn dragging(mut self, dragging: bool) -> Self {
        self.dragging = dragging;
        self
    }

    pub fn learn_badge(mut self, badge: Option<String>) -> Self {
        self.learn_badge = badge;
        self
    }

    #[inline]
    pub fn normalized(&self) -> f32 {
        let span = (self.max - self.min).abs();
        if span <= 1e-12 {
            0.0
        } else {
            ((self.value - self.min) / (self.max - self.min)).clamp(0.0, 1.0) as f32
        }
    }

    /// Formats the accessible value string (e.g. `"440.0 Hz"` or `"50.0%"`).
    pub fn formatted_value(&self) -> String {
        if self.unit.is_empty() {
            format!("{:.2}", self.value)
        } else {
            format!("{:.2} {}", self.value, self.unit)
        }
    }

    /// Paints the rotary knob body, value arc, and pointer indicator directly into `window`.
    pub fn paint_dial(&self, bounds: Bounds<Pixels>, window: &mut Window) {
        let cx = bounds.origin.x.0 + bounds.size.width.0 * 0.5;
        let cy = bounds.origin.y.0 + bounds.size.height.0 * 0.5;
        let r = bounds.size.width.0.min(bounds.size.height.0) * 0.5 - 2.0;
        if r <= 2.0 {
            return;
        }
        let norm = self.normalized();
        // Sweep from 135 deg (bottom-left) clockwise 270 deg to 405 deg (bottom-right).
        let start_angle = 0.75 * PI;
        let sweep = 1.5 * PI;
        let val_angle = start_angle + norm * sweep;

        // Track arc background.
        let mut track = PathBuilder::stroke(px(2.5));
        let steps = 28;
        for i in 0..=steps {
            let a = start_angle + (i as f32 / steps as f32) * sweep;
            let pt = point(px(cx + r * a.cos()), px(cy + r * a.sin()));
            if i == 0 {
                track.move_to(pt);
            } else {
                track.line_to(pt);
            }
        }
        window.paint_path_builder(&mut track, rgb(0x334155));

        // Active value arc.
        if norm > 0.002 {
            let active_steps = ((steps as f32) * norm).ceil().max(2.0) as usize;
            let mut active = PathBuilder::stroke(px(2.8));
            for i in 0..=active_steps {
                let a = start_angle + (i as f32 / active_steps as f32) * (norm * sweep);
                let pt = point(px(cx + r * a.cos()), px(cy + r * a.sin()));
                if i == 0 {
                    active.move_to(pt);
                } else {
                    active.line_to(pt);
                }
            }
            window.paint_path_builder(&mut active, self.accent);
        }

        // Knob cap fill.
        let cap_r = r * 0.72;
        let mut cap = PathBuilder::fill();
        let cap_steps = 24;
        for i in 0..cap_steps {
            let a = (i as f32 / cap_steps as f32) * 2.0 * PI;
            let pt = point(px(cx + cap_r * a.cos()), px(cy + cap_r * a.sin()));
            if i == 0 {
                cap.move_to(pt);
            } else {
                cap.line_to(pt);
            }
        }
        cap.close();
        window.paint_path_builder(
            &mut cap,
            if self.dragging {
                rgb(0x2d3748)
            } else {
                rgb(0x1e2430)
            },
        );

        // Pointer tick from center to rim.
        let mut tick = PathBuilder::stroke(px(2.0));
        tick.move_to(point(
            px(cx + cap_r * 0.25 * val_angle.cos()),
            px(cy + cap_r * 0.25 * val_angle.sin()),
        ));
        tick.line_to(point(
            px(cx + cap_r * 0.88 * val_angle.cos()),
            px(cy + cap_r * 0.88 * val_angle.sin()),
        ));
        window.paint_path_builder(&mut tick, white());
    }

    /// Renders the knob as an accessible `gedk` `Div` ready to attach pointer/key handlers.
    pub fn build_element(self, focus: Option<&FocusHandle>) -> Div {
        let knob_for_paint = self.clone();
        let d = self.diameter;
        let mut el = div()
            .id(self.id.clone())
            .w(px(d))
            .h(px(d))
            .relative()
            .rounded(px(d * 0.5))
            .cursor(CursorShape::VSize)
            .a11y_role(AccessibilityRole::Slider)
            .a11y_name(self.label.clone())
            .a11y_value(self.formatted_value())
            .a11y_numeric(self.value, self.min, self.max, self.step)
            .child(
                canvas(move |bounds, window, _cx| {
                    knob_for_paint.paint_dial(bounds, window);
                })
                .size_full(),
            );
        if let Some(f) = focus {
            el = el.track_focus(f);
        }
        if let Some(badge) = self.learn_badge {
            el = el.child(
                div()
                    .absolute()
                    .top(px(-4.0))
                    .right(px(-4.0))
                    .px(px(3.0))
                    .py(px(1.0))
                    .rounded(px(3.0))
                    .bg(rgb(0xf59e0b))
                    .text_color(black())
                    .text_size(px(9.0))
                    .child(badge),
            );
        }
        el
    }
}

/// Helper to start endless-drag pointer capture on mouse down (matching `gedk/examples/knob.rs`).
pub fn begin_knob_capture(
    state: &mut KnobDragState,
    origin: Point<Pixels>,
    window: &mut Window,
    app: &mut App,
) {
    state.dragging = true;
    state.origin = origin;
    window.capture_pointer_with_on_cancel(|_, app| {
        app.set_mouse_mode(MouseMode::Visible);
    });
    app.set_mouse_mode(MouseMode::Captured);
}

/// Helper to end endless-drag pointer capture and restore cursor position on mouse up.
pub fn end_knob_capture(state: &mut KnobDragState, window: &mut Window, app: &mut App) {
    if state.dragging {
        state.dragging = false;
        window.release_pointer_capture();
        app.set_mouse_mode(MouseMode::Visible);
        app.warp_mouse(WindowId::PRIMARY, state.origin.x.0, state.origin.y.0);
    }
}

// ---------------------------------------------------------------------------
// Jack Socket + LED Ring
// ---------------------------------------------------------------------------

/// Input vs output direction for a modular jack socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortDirection {
    Input,
    Output,
}

/// Decimated tri-color LED ring state for a jack socket (positive green, negative red, poly blue).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct JackLedState {
    pub green: f32,
    pub red: f32,
    pub blue: f32,
    pub channels: u8,
}

impl JackLedState {
    pub fn led_color(&self) -> Rgba {
        let g = self.green.clamp(0.0, 1.0);
        let r = self.red.clamp(0.0, 1.0);
        let b = self.blue.clamp(0.0, 1.0);
        if self.channels > 1 && b > 0.02 {
            Rgba {
                r: 0.15 * b,
                g: 0.55 * b,
                b: 1.0 * b.max(0.25),
                a: 1.0,
            }
        } else if r > 0.02 || g > 0.02 {
            Rgba {
                r: r.max(0.08),
                g: g.max(0.08),
                b: 0.10,
                a: 1.0,
            }
        } else {
            rgb(0x283040)
        }
    }
}

/// Eurorack 3.5mm jack socket widget with tri-color LED ring and AccessKit button semantics.
#[derive(Debug, Clone)]
pub struct JackSocket {
    pub id: String,
    pub label: String,
    pub direction: PortDirection,
    pub kind_hint: String,
    pub led: JackLedState,
    pub diameter: f32,
    pub highlighted: bool,
}

impl JackSocket {
    pub fn new(id: impl Into<String>, label: impl Into<String>, direction: PortDirection) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            direction,
            kind_hint: "audio".to_string(),
            led: JackLedState::default(),
            diameter: 24.0,
            highlighted: false,
        }
    }

    pub fn kind_hint(mut self, hint: impl Into<String>) -> Self {
        self.kind_hint = hint.into();
        self
    }

    pub fn led(mut self, led: JackLedState) -> Self {
        self.led = led;
        self
    }

    pub fn diameter(mut self, diameter: f32) -> Self {
        self.diameter = diameter.max(14.0);
        self
    }

    pub fn highlighted(mut self, highlighted: bool) -> Self {
        self.highlighted = highlighted;
        self
    }

    pub fn paint_socket(&self, bounds: Bounds<Pixels>, window: &mut Window) {
        let cx = bounds.origin.x.0 + bounds.size.width.0 * 0.5;
        let cy = bounds.origin.y.0 + bounds.size.height.0 * 0.5;
        let outer_r = bounds.size.width.0.min(bounds.size.height.0) * 0.5 - 1.0;
        if outer_r <= 2.0 {
            return;
        }

        // LED ring
        let mut ring = PathBuilder::stroke(px(2.2));
        let steps = 24;
        for i in 0..=steps {
            let a = (i as f32 / steps as f32) * 2.0 * PI;
            let pt = point(px(cx + outer_r * a.cos()), px(cy + outer_r * a.sin()));
            if i == 0 {
                ring.move_to(pt);
            } else {
                ring.line_to(pt);
            }
        }
        let ring_color = if self.highlighted {
            rgb(0xfbbf24)
        } else {
            self.led.led_color()
        };
        window.paint_path_builder(&mut ring, ring_color);

        // Hex metallic nut
        let hex_r = outer_r * 0.78;
        let mut hex = PathBuilder::fill();
        for i in 0..6 {
            let a = (i as f32 / 6.0) * 2.0 * PI + PI / 6.0;
            let pt = point(px(cx + hex_r * a.cos()), px(cy + hex_r * a.sin()));
            if i == 0 {
                hex.move_to(pt);
            } else {
                hex.line_to(pt);
            }
        }
        hex.close();
        let nut_color = match self.direction {
            PortDirection::Input => rgb(0x94a3b8),
            PortDirection::Output => rgb(0xcbd5e1),
        };
        window.paint_path_builder(&mut hex, nut_color);

        // Inner dark bore hole
        let hole_r = outer_r * 0.44;
        let mut hole = PathBuilder::fill();
        for i in 0..16 {
            let a = (i as f32 / 16.0) * 2.0 * PI;
            let pt = point(px(cx + hole_r * a.cos()), px(cy + hole_r * a.sin()));
            if i == 0 {
                hole.move_to(pt);
            } else {
                hole.line_to(pt);
            }
        }
        hole.close();
        window.paint_path_builder(&mut hole, rgb(0x090b10));
    }

    pub fn build_element(self, focus: Option<&FocusHandle>) -> Div {
        let dir_str = match self.direction {
            PortDirection::Input => "input",
            PortDirection::Output => "output",
        };
        let a11y_label = format!("{} ({} {})", self.label, self.kind_hint, dir_str);
        let d = self.diameter;
        let sock_for_paint = self.clone();
        let mut el = div()
            .id(self.id)
            .w(px(d))
            .h(px(d))
            .cursor(CursorShape::PointingHand)
            .a11y_role(AccessibilityRole::Button)
            .a11y_name(a11y_label)
            .a11y_value(if self.led.channels > 1 {
                format!("{}ch poly", self.led.channels)
            } else if self.led.channels == 1 {
                "connected".to_string()
            } else {
                "unpatched".to_string()
            })
            .child(
                canvas(move |bounds, window, _cx| {
                    sock_for_paint.paint_socket(bounds, window);
                })
                .size_full(),
            );
        if let Some(f) = focus {
            el = el.track_focus(f);
        }
        el
    }
}

// ---------------------------------------------------------------------------
// Linear Fader
// ---------------------------------------------------------------------------

/// Vertical or horizontal linear audio fader with AccessKit `Slider` semantics.
#[derive(Debug, Clone)]
pub struct Fader {
    pub id: String,
    pub label: String,
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub width: f32,
    pub height: f32,
    pub accent: Rgba,
}

impl Fader {
    pub fn new(id: impl Into<String>, label: impl Into<String>, value: f64, min: f64, max: f64) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            value,
            min,
            max,
            step: ((max - min) * 0.01).max(1e-4),
            width: 24.0,
            height: 96.0,
            accent: rgb(0x38bdf8),
        }
    }

    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.width = width;
        self.height = height;
        self
    }

    pub fn normalized(&self) -> f32 {
        let span = (self.max - self.min).abs();
        if span <= 1e-12 {
            0.0
        } else {
            ((self.value - self.min) / (self.max - self.min)).clamp(0.0, 1.0) as f32
        }
    }

    pub fn build_element(self, focus: Option<&FocusHandle>) -> Div {
        let norm = self.normalized();
        let w = self.width;
        let h = self.height;
        let accent = self.accent;
        let mut el = div()
            .id(self.id)
            .w(px(w))
            .h(px(h))
            .cursor(CursorShape::VSize)
            .a11y_role(AccessibilityRole::Slider)
            .a11y_name(self.label)
            .a11y_value(format!("{:.2}", self.value))
            .a11y_numeric(self.value, self.min, self.max, self.step)
            .child(
                canvas(move |bounds, window, _cx| {
                    let cx = bounds.origin.x.0 + bounds.size.width.0 * 0.5;
                    let top = bounds.origin.y.0 + 8.0;
                    let bot = bounds.origin.y.0 + bounds.size.height.0 - 8.0;
                    let travel = (bot - top).max(1.0);
                    let thumb_y = bot - norm * travel;

                    // Groove
                    let mut groove = PathBuilder::stroke(px(4.0));
                    groove.move_to(point(px(cx), px(top)));
                    groove.line_to(point(px(cx), px(bot)));
                    window.paint_path_builder(&mut groove, rgb(0x0f172a));

                    // Active fill from bottom to thumb
                    let mut fill = PathBuilder::stroke(px(3.0));
                    fill.move_to(point(px(cx), px(bot)));
                    fill.line_to(point(px(cx), px(thumb_y)));
                    window.paint_path_builder(&mut fill, accent);

                    // Fader cap
                    let cap_w = (bounds.size.width.0 * 0.8).max(12.0);
                    let cap_h = 10.0;
                    let mut cap = PathBuilder::fill();
                    cap.move_to(point(px(cx - cap_w * 0.5), px(thumb_y - cap_h * 0.5)));
                    cap.line_to(point(px(cx + cap_w * 0.5), px(thumb_y - cap_h * 0.5)));
                    cap.line_to(point(px(cx + cap_w * 0.5), px(thumb_y + cap_h * 0.5)));
                    cap.line_to(point(px(cx - cap_w * 0.5), px(thumb_y + cap_h * 0.5)));
                    cap.close();
                    window.paint_path_builder(&mut cap, rgb(0xe2e8f0));
                })
                .size_full(),
            );
        if let Some(f) = focus {
            el = el.track_focus(f);
        }
        el
    }
}

// ---------------------------------------------------------------------------
// Toggle / Multi-Position Audio Switch
// ---------------------------------------------------------------------------

/// Hardware-style toggle or stepped mode switch with LED indicator.
#[derive(Debug, Clone)]
pub struct AudioSwitch {
    pub id: String,
    pub label: String,
    pub position: usize,
    pub labels: Vec<String>,
}

impl AudioSwitch {
    pub fn toggle(id: impl Into<String>, label: impl Into<String>, on: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            position: usize::from(on),
            labels: vec!["Off".to_string(), "On".to_string()],
        }
    }

    pub fn stepped(
        id: impl Into<String>,
        label: impl Into<String>,
        position: usize,
        labels: Vec<String>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            position,
            labels,
        }
    }

    pub fn current_label(&self) -> &str {
        self.labels
            .get(self.position)
            .map(String::as_str)
            .unwrap_or("")
    }

    pub fn build_element(self, focus: Option<&FocusHandle>) -> Div {
        let is_on = self.position > 0;
        let current = self.current_label().to_string();
        let mut el = div()
            .id(self.id)
            .px(px(6.0))
            .py(px(3.0))
            .rounded(px(4.0))
            .bg(if is_on { rgb(0x1e3a5f) } else { rgb(0x1e2430) })
            .border_1()
            .border_color(if is_on { rgb(0x38bdf8) } else { rgb(0x475569) })
            .cursor(CursorShape::PointingHand)
            .flex()
            .items_center()
            .gap(px(4.0))
            .a11y_role(AccessibilityRole::CheckButton)
            .a11y_name(self.label)
            .a11y_value(current.clone())
            .a11y_checked(is_on)
            .child(
                div()
                    .w(px(6.0))
                    .h(px(6.0))
                    .rounded(px(3.0))
                    .bg(if is_on { rgb(0x22c55e) } else { rgb(0x475569) }),
            )
            .child(div().text_size(px(10.0)).text_color(white()).child(current));
        if let Some(f) = focus {
            el = el.track_focus(f);
        }
        el
    }
}

// ---------------------------------------------------------------------------
// Oscilloscope & Level Meter
// ---------------------------------------------------------------------------

/// Procedural oscilloscope element using batched `PathBuilder` waveform traces + graticule.
#[derive(Debug, Clone)]
pub struct Oscilloscope {
    pub id: String,
    pub label: String,
    pub trace_a: Vec<f32>,
    pub trace_b: Vec<f32>,
    pub voltage_scale: f32,
    pub color_a: Rgba,
    pub color_b: Rgba,
}

impl Oscilloscope {
    pub fn new(id: impl Into<String>, trace_a: Vec<f32>) -> Self {
        Self {
            id: id.into(),
            label: "Oscilloscope".to_string(),
            trace_a,
            trace_b: Vec::new(),
            voltage_scale: 10.0,
            color_a: rgb(0x34d399),
            color_b: rgb(0x38bdf8),
        }
    }

    pub fn trace_b(mut self, trace_b: Vec<f32>) -> Self {
        self.trace_b = trace_b;
        self
    }

    pub fn voltage_scale(mut self, v: f32) -> Self {
        self.voltage_scale = v.max(0.1);
        self
    }

    /// Finds the first rising zero-crossing index to stabilize periodic waveforms.
    pub fn trigger_offset(samples: &[f32]) -> usize {
        if samples.len() < 4 {
            return 0;
        }
        let search_end = samples.len() / 2;
        for i in 1..search_end {
            if samples[i - 1] <= 0.0 && samples[i] > 0.0 {
                return i;
            }
        }
        0
    }

    /// Scales a sample by `inv_v` and clamps it to `[-1.0, 1.0]`, mapping `NaN` to `0.0`.
    pub(crate) fn normalize_sample(sample: f32, inv_v: f32) -> f32 {
        let scaled = sample * inv_v;
        if scaled.is_nan() {
            0.0
        } else {
            scaled.clamp(-1.0, 1.0)
        }
    }

    pub fn paint_scope(&self, bounds: Bounds<Pixels>, window: &mut Window) {
        let x0 = bounds.origin.x.0;
        let y0 = bounds.origin.y.0;
        let w = bounds.size.width.0;
        let h = bounds.size.height.0;
        if w <= 2.0 || h <= 2.0 {
            return;
        }

        // Graticule grid
        let mut grid = PathBuilder::stroke(px(1.0));
        for div_i in 1..4 {
            let gy = y0 + h * (div_i as f32 / 4.0);
            grid.move_to(point(px(x0), px(gy)));
            grid.line_to(point(px(x0 + w), px(gy)));
            let gx = x0 + w * (div_i as f32 / 4.0);
            grid.move_to(point(px(gx), px(y0)));
            grid.line_to(point(px(gx), px(y0 + h)));
        }
        window.paint_path_builder(&mut grid, rgba(0x334155aa));

        let mid_y = y0 + h * 0.5;
        let half_h = h * 0.46;
        let inv_v = 1.0 / self.voltage_scale.max(0.1);

        let draw_trace = |samples: &[f32], color: Rgba, win: &mut Window| {
            if samples.len() < 2 {
                return;
            }
            let trig = Self::trigger_offset(samples);
            let visible = (samples.len() - trig).min(256);
            if visible < 2 {
                return;
            }
            let mut pb = PathBuilder::stroke(px(1.6));
            for i in 0..visible {
                let s = Self::normalize_sample(samples[trig + i], inv_v);
                let px_x = x0 + (i as f32 / (visible - 1) as f32) * w;
                let px_y = mid_y - s * half_h;
                if i == 0 {
                    pb.move_to(point(px(px_x), px(px_y)));
                } else {
                    pb.line_to(point(px(px_x), px(px_y)));
                }
            }
            win.paint_path_builder(&mut pb, color);
        };

        draw_trace(&self.trace_a, self.color_a, window);
        draw_trace(&self.trace_b, self.color_b, window);
    }

    pub fn build_element(self) -> Div {
        let scope = self.clone();
        div()
            .id(self.id)
            .size_full()
            .bg(rgb(0x0b111b))
            .border_1()
            .border_color(rgb(0x1e293b))
            .rounded(px(4.0))
            .a11y_role(AccessibilityRole::Image)
            .a11y_name(self.label)
            .child(
                canvas(move |bounds, window, _cx| {
                    scope.paint_scope(bounds, window);
                })
                .size_full(),
            )
    }
}

/// Peak/RMS level meter with peak-hold indicator and clip LED.
#[derive(Debug, Clone)]
pub struct LevelMeter {
    pub id: String,
    pub label: String,
    pub level: f32,
    pub peak: f32,
    pub clipped: bool,
}

impl LevelMeter {
    pub fn new(id: impl Into<String>, label: impl Into<String>, level: f32, peak: f32) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            level: level.clamp(0.0, 1.2),
            peak: peak.clamp(0.0, 1.2),
            clipped: peak >= 1.0,
        }
    }

    pub fn build_element(self) -> Div {
        let lvl = self.level.clamp(0.0, 1.0);
        let pk = self.peak.clamp(0.0, 1.0);
        let clipped = self.clipped;
        div()
            .id(self.id)
            .w(px(12.0))
            .h(px(80.0))
            .bg(rgb(0x0f172a))
            .rounded(px(3.0))
            .a11y_role(AccessibilityRole::ProgressIndicator)
            .a11y_name(self.label)
            .a11y_numeric(f64::from(lvl), 0.0, 1.0, 0.01)
            .child(
                canvas(move |bounds, window, _cx| {
                    let x = bounds.origin.x.0 + 2.0;
                    let w = (bounds.size.width.0 - 4.0).max(2.0);
                    let y0 = bounds.origin.y.0 + 2.0;
                    let h = (bounds.size.height.0 - 4.0).max(2.0);
                    let bar_h = h * lvl;
                    let bar_y = y0 + (h - bar_h);

                    let color = if clipped {
                        rgb(0xef4444)
                    } else if lvl > 0.8 {
                        rgb(0xf59e0b)
                    } else {
                        rgb(0x22c55e)
                    };
                    if bar_h > 0.5 {
                        let mut bar = PathBuilder::fill();
                        bar.move_to(point(px(x), px(bar_y)));
                        bar.line_to(point(px(x + w), px(bar_y)));
                        bar.line_to(point(px(x + w), px(y0 + h)));
                        bar.line_to(point(px(x), px(y0 + h)));
                        bar.close();
                        window.paint_path_builder(&mut bar, color);
                    }
                    let pk_y = y0 + (h - h * pk);
                    let mut pk_line = PathBuilder::stroke(px(1.5));
                    pk_line.move_to(point(px(x), px(pk_y)));
                    pk_line.line_to(point(px(x + w), px(pk_y)));
                    window.paint_path_builder(&mut pk_line, white());
                })
                .size_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oscilloscope_normalize_sample_is_nan_safe() {
        assert_eq!(Oscilloscope::normalize_sample(f32::NAN, 1.0), 0.0);
        assert_eq!(Oscilloscope::normalize_sample(f32::INFINITY, 1.0), 1.0);
        assert_eq!(Oscilloscope::normalize_sample(f32::NEG_INFINITY, 1.0), -1.0);
        assert_eq!(Oscilloscope::normalize_sample(2.5, 1.0), 1.0);
        assert_eq!(Oscilloscope::normalize_sample(-2.5, 1.0), -1.0);
        assert_eq!(Oscilloscope::normalize_sample(0.25, 2.0), 0.5);
        assert_eq!(
            Oscilloscope::trigger_offset(&[f32::NAN, -1.0, 1.0, 0.0, 0.0, 0.0]),
            2
        );
    }
}
