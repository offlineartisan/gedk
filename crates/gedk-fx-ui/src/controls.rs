//! Controls bound to device parameters, meters and display buffers.
//!
//! Each control is an gedk [`RenderOnce`] component built by a function, like the
//! toolkit's own `button` and `slider`:
//!
//! ```ignore
//! div()
//!     .flex()
//!     .gap(px(12.0))
//!     .child(knob(&self.device, params::CUTOFF).label("Cutoff"))
//!     .child(toggle(&self.device, params::BYPASS))
//! ```
//!
//! A control reads its value from the [`Device`] every frame and writes edits back as
//! automation gestures: a drag is one gesture from mouse down to mouse up, and a key press,
//! a click or a screen-reader action is a gesture of its own.

use gedk::ScrollDelta;
use gedk::prelude::*;
use gedk_platform::CursorShape;

use crate::device::{Device, DisplayId, Drag, MeterId, ParamId, ParamKind};
use crate::widgets::{Oscilloscope, RotaryKnob};

/// Pixels of vertical drag for the full travel of a knob.
const KNOB_DRAG_PIXELS: f64 = 200.0;
/// Travel per pixel is this fraction of normal while Shift is held.
const FINE_FACTOR: f64 = 0.1;

fn param_element_id(prefix: &str, param: ParamId) -> String {
    format!("gedk-fx-{prefix}-{}", param.0)
}

/// The value one key press moves `param`: its step, or 1% of its range when it has none.
fn key_step(device: &Device, param: ParamId, big: bool) -> f64 {
    let info = device.info(param);
    let span = (info.max - info.min).abs();
    let step = if info.step > 0.0 { info.step } else { span / 100.0 };
    if big { (step * 10.0).min(span * 0.2).max(step) } else { step }
}

/// Handles the keys that move a parameter. Returns whether the key moved it.
fn handle_param_key(device: &Device, param: ParamId, key: &str) -> bool {
    let info = device.info(param);
    let value = device.value(param);
    let next = match key {
        "up" | "right" => value + key_step(device, param, false),
        "down" | "left" => value - key_step(device, param, false),
        "pageup" => value + key_step(device, param, true),
        "pagedown" => value - key_step(device, param, true),
        "home" => info.min,
        "end" => info.max,
        "delete" | "backspace" => info.default,
        _ => return false,
    };
    device.set(param, next);
    true
}

/// Adds the screen-reader slider actions for `param` to `el`.
fn with_param_a11y(el: Div, device: &Device, param: ParamId, label: &str) -> Div {
    let info = device.info(param);
    let value = device.value(param);
    let step = key_step(device, param, false);
    let (set, inc, dec) = (device.clone(), device.clone(), device.clone());
    el.a11y_role(AccessibilityRole::Slider)
        .a11y_name(label.to_string())
        .a11y_value(info.format(value))
        .a11y_numeric(value, info.min.min(info.max), info.max.max(info.min), step)
        .on_a11y_set_numeric_value(move |v, _, _| set.set(param, v))
        .on_a11y_increment(move |_, _| inc.set(param, inc.value(param) + step))
        .on_a11y_decrement(move |_, _| dec.set(param, dec.value(param) - step))
}

fn focus_handle(device: &Device, id: &str, explicit: Option<&FocusHandle>) -> FocusHandle {
    match explicit {
        Some(handle) => handle.clone(),
        None => device.controls().borrow_mut().focus_for(id),
    }
}

// ---------------------------------------------------------------------------
// Knob
// ---------------------------------------------------------------------------

/// A rotary knob bound to a parameter. Drag up or down to turn it (Shift for fine
/// steps), double-click to reset it, or focus it and use the arrow keys.
pub struct Knob {
    device: Device,
    param: ParamId,
    id: Option<String>,
    label: Option<String>,
    diameter: f32,
    accent: Option<Rgba>,
    show_label: bool,
    show_value: bool,
    focus: Option<FocusHandle>,
}

/// Creates a [`Knob`] for `param`.
pub fn knob(device: &Device, param: ParamId) -> Knob {
    Knob {
        device: device.clone(),
        param,
        id: None,
        label: None,
        diameter: 44.0,
        accent: None,
        show_label: true,
        show_value: true,
        focus: None,
    }
}

impl Knob {
    /// The element id. Defaults to one per parameter; set it when a panel shows the same
    /// parameter twice.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// The label above the knob. Defaults to the parameter's name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The diameter of the dial.
    pub fn diameter(mut self, diameter: Pixels) -> Self {
        self.diameter = diameter.0.max(16.0);
        self
    }

    /// The colour of the value arc. Defaults to the theme accent.
    pub fn accent(mut self, color: impl Into<Rgba>) -> Self {
        self.accent = Some(color.into());
        self
    }

    /// Hides the label above the dial.
    pub fn hide_label(mut self) -> Self {
        self.show_label = false;
        self
    }

    /// Hides the value below the dial.
    pub fn hide_value(mut self) -> Self {
        self.show_value = false;
        self
    }

    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }
}

impl RenderOnce for Knob {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let Self {
            device,
            param,
            id,
            label,
            diameter,
            accent,
            show_label,
            show_value,
            focus,
        } = self;
        let info = device.info(param);
        let id = id.unwrap_or_else(|| param_element_id("knob", param));
        let label = label.unwrap_or_else(|| info.name.to_string());
        let dragging = device.controls().borrow().drags.contains_key(&param);

        let mut dial = RotaryKnob::new(
            id.clone(),
            label.clone(),
            device.normalized(param),
            0.0,
            1.0,
        )
        .diameter(diameter)
        .accent(accent.unwrap_or(theme.accent))
        .dragging(dragging);
        dial.step = 0.01;
        let focus = focus_handle(&device, &id, focus.as_ref());

        let down = device.clone();
        let moved = device.clone();
        let up = device.clone();
        let keys = device.clone();
        let wheel = device.clone();
        let focus_for_down = focus.clone();
        let dial_el = div()
            .id(id.clone())
            .w(px(diameter))
            .h(px(diameter))
            .rounded(px(diameter * 0.5))
            .cursor(CursorShape::VSize)
            .track_focus(&focus)
            .focus(move |s| s.border_2().border_color(theme.focus_ring))
            .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, win, app| {
                win.focus(&focus_for_down, app);
                if ev.click_count >= 2 {
                    down.reset(param);
                    win.stop_propagation();
                    return;
                }
                down.begin_edit(param);
                down.controls().borrow_mut().drags.insert(
                    param,
                    Drag {
                        last_x: ev.position.x.0,
                        last_y: ev.position.y.0,
                        travel: down.normalized(param),
                    },
                );
                let cancel = down.clone();
                win.capture_pointer_with_on_cancel(move |_, _| {
                    if cancel.controls().borrow_mut().drags.remove(&param).is_some() {
                        cancel.end_edit(param);
                    }
                });
                win.stop_propagation();
            })
            .on_mouse_move(move |ev: &MouseMoveEvent, win, _| {
                if ev.pressed_button != Some(MouseButton::Left)
                    || !win.dispatching_element_has_pointer_capture()
                {
                    return;
                }
                let travel = {
                    let mut controls = moved.controls().borrow_mut();
                    let Some(drag) = controls.drags.get_mut(&param) else {
                        return;
                    };
                    let dy = f64::from(drag.last_y - ev.position.y.0);
                    drag.last_y = ev.position.y.0;
                    drag.last_x = ev.position.x.0;
                    let scale = if ev.modifiers.contains(gedk_platform::Modifiers::SHIFT) { FINE_FACTOR } else { 1.0 };
                    drag.travel = (drag.travel + dy * scale / KNOB_DRAG_PIXELS).clamp(0.0, 1.0);
                    drag.travel
                };
                moved.set_normalized(param, travel);
            })
            .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, win, _| {
                if up.controls().borrow_mut().drags.remove(&param).is_some() {
                    up.end_edit(param);
                    win.release_pointer_capture();
                }
            })
            .on_key_down(move |ev: &KeyDownEvent, win, _| {
                if handle_param_key(&keys, param, ev.keystroke.key.as_str()) {
                    win.stop_propagation();
                }
            })
            .on_scroll_wheel(move |ev: &ScrollWheelEvent, win, _| {
                let lines = match ev.delta {
                    ScrollDelta::Lines(p) => p.y,
                    ScrollDelta::Pixels(p) => p.y.0 / 20.0,
                };
                if lines.abs() < f32::EPSILON {
                    return;
                }
                let step = key_step(&wheel, param, false);
                wheel.set(param, wheel.value(param) + step * f64::from(lines.signum()));
                win.stop_propagation();
            })
            .child(
                canvas(move |bounds, window, _| {
                    dial.paint_dial(bounds, window);
                })
                .size_full(),
            );
        let dial_el = with_param_a11y(dial_el, &device, param, &label);

        let mut column = div().flex().flex_col().items_center().gap(px(4.0));
        if show_label {
            column = column.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(TextElement::new(label).decorative()),
            );
        }
        column = column.child(dial_el);
        if show_value {
            column = column.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text)
                    .child(TextElement::new(device.text(param)).decorative()),
            );
        }
        column
    }
}

impl IntoElement for Knob {
    type Element = Component<Self>;

    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

// ---------------------------------------------------------------------------
// Fader
// ---------------------------------------------------------------------------

/// A horizontal fader bound to a parameter. Click or drag along the track to set it.
pub struct Fader {
    device: Device,
    param: ParamId,
    id: Option<String>,
    label: Option<String>,
    width: f32,
    show_value: bool,
    focus: Option<FocusHandle>,
}

/// Creates a [`Fader`] for `param`.
pub fn fader(device: &Device, param: ParamId) -> Fader {
    Fader {
        device: device.clone(),
        param,
        id: None,
        label: None,
        width: 160.0,
        show_value: true,
        focus: None,
    }
}

impl Fader {
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// The label before the track. Defaults to the parameter's name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The width of the track.
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width.0.max(40.0);
        self
    }

    pub fn hide_value(mut self) -> Self {
        self.show_value = false;
        self
    }

    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }
}

fn travel_at(bounds: Bounds<Pixels>, x: f32) -> f64 {
    let w = bounds.size.width.0.max(1.0);
    f64::from(((x - bounds.origin.x.0) / w).clamp(0.0, 1.0))
}

impl RenderOnce for Fader {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let Self {
            device,
            param,
            id,
            label,
            width,
            show_value,
            focus,
        } = self;
        let info = device.info(param);
        let id = id.unwrap_or_else(|| param_element_id("fader", param));
        let label = label.unwrap_or_else(|| info.name.to_string());
        let frac = device.normalized(param) as f32;
        let thumb_d = 14.0f32;
        let fill_w = (width * frac).clamp(0.0, width);
        let thumb_x = (fill_w - thumb_d * 0.5).clamp(0.0, (width - thumb_d).max(0.0));
        let focus = focus_handle(&device, &id, focus.as_ref());

        let down = device.clone();
        let moved = device.clone();
        let up = device.clone();
        let keys = device.clone();
        let focus_for_down = focus.clone();
        let track = div()
            .id(id)
            .w(px(width))
            .h(px(20.0))
            .relative()
            .flex()
            .items_center()
            .cursor(CursorShape::PointingHand)
            .track_focus(&focus)
            .focus(move |s| s.border_2().border_color(theme.focus_ring))
            .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, win, app| {
                win.focus(&focus_for_down, app);
                if ev.click_count >= 2 {
                    down.reset(param);
                    win.stop_propagation();
                    return;
                }
                down.begin_edit(param);
                down.controls().borrow_mut().drags.insert(
                    param,
                    Drag {
                        last_x: ev.position.x.0,
                        last_y: ev.position.y.0,
                        travel: 0.0,
                    },
                );
                if let Some(b) = win.current_dispatch_bounds() {
                    down.set_normalized(param, travel_at(b, ev.position.x.0));
                }
                let cancel = down.clone();
                win.capture_pointer_with_on_cancel(move |_, _| {
                    if cancel.controls().borrow_mut().drags.remove(&param).is_some() {
                        cancel.end_edit(param);
                    }
                });
                win.stop_propagation();
            })
            .on_mouse_move(move |ev: &MouseMoveEvent, win, _| {
                if ev.pressed_button == Some(MouseButton::Left)
                    && win.dispatching_element_has_pointer_capture()
                    && moved.controls().borrow().drags.contains_key(&param)
                    && let Some(b) = win.current_dispatch_bounds()
                {
                    moved.set_normalized(param, travel_at(b, ev.position.x.0));
                }
            })
            .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, win, _| {
                if up.controls().borrow_mut().drags.remove(&param).is_some() {
                    up.end_edit(param);
                    win.release_pointer_capture();
                }
            })
            .on_key_down(move |ev: &KeyDownEvent, win, _| {
                if handle_param_key(&keys, param, ev.keystroke.key.as_str()) {
                    win.stop_propagation();
                }
            })
            .child(
                div()
                    .w(px(width))
                    .h(px(4.0))
                    .rounded_full()
                    .bg(theme.control_track)
                    .overflow_hidden()
                    .child(div().w(px(fill_w)).h_full().bg(theme.accent)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(thumb_x))
                    .top(px(3.0))
                    .w(px(thumb_d))
                    .h(px(thumb_d))
                    .rounded_full()
                    .bg(theme.control_thumb)
                    .border_2()
                    .border_color(theme.accent),
            );
        let track = with_param_a11y(track, &device, param, &label);

        let mut row = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(TextElement::new(label).decorative()),
            )
            .child(track);
        if show_value {
            row = row.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text)
                    .child(TextElement::new(device.text(param)).decorative()),
            );
        }
        row
    }
}

impl IntoElement for Fader {
    type Element = Component<Self>;

    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

// ---------------------------------------------------------------------------
// Toggle and choice
// ---------------------------------------------------------------------------

/// A switch bound to an on/off parameter: gedk's `switch`, labelled with the
/// parameter's name.
pub fn toggle(device: &Device, param: ParamId) -> Switch {
    let info = device.info(param);
    let device = device.clone();
    switch(
        param_element_id("toggle", param),
        info.name,
        device.is_on(param),
    )
    .on_change(move |on, _, _| {
        let info = device.info(param);
        device.set(param, if on { info.max } else { info.min });
    })
}

/// A row of buttons bound to a choice parameter, one per choice. The selected choice is
/// the primary button.
pub struct Choice {
    device: Device,
    param: ParamId,
    label: Option<String>,
}

/// Creates a [`Choice`] for `param`.
pub fn choice(device: &Device, param: ParamId) -> Choice {
    Choice {
        device: device.clone(),
        param,
        label: None,
    }
}

impl Choice {
    /// The accessible name of the group. Defaults to the parameter's name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }
}

impl RenderOnce for Choice {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let Self {
            device,
            param,
            label,
        } = self;
        let info = device.info(param);
        let current = (device.value(param) - info.min).round().max(0.0) as usize;
        let count = match info.kind {
            ParamKind::Choice if !info.choices.is_empty() => info.choices.len(),
            _ => ((info.max - info.min).abs().round() as usize) + 1,
        };
        let mut row = div()
            .flex()
            .gap(px(4.0))
            .a11y_role(AccessibilityRole::RadioGroup)
            .a11y_name(label.unwrap_or_else(|| info.name.to_string()));
        for i in 0..count {
            let text = info
                .choices
                .get(i)
                .map(|s| (*s).to_string())
                .unwrap_or_else(|| info.format(info.min + i as f64));
            let device = device.clone();
            let button = button(format!("gedk-fx-choice-{}-{i}", param.0), text)
                .on_click(move |_, _, _| device.set(param, info.min + i as f64));
            row = row.child(if i == current {
                button.primary()
            } else {
                button.secondary()
            });
        }
        row
    }
}

impl IntoElement for Choice {
    type Element = Component<Self>;

    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

/// The current text of `param`, such as `"-3.0 dB"`, as a text element.
pub fn value_text(device: &Device, param: ParamId) -> Div {
    div().child(device.text(param))
}

// ---------------------------------------------------------------------------
// Meter and scope
// ---------------------------------------------------------------------------

/// A level bar bound to a meter probe.
pub struct Meter {
    device: Device,
    meter: MeterId,
    label: String,
    min: f64,
    max: f64,
    vertical: bool,
    length: f32,
    thickness: f32,
}

/// Creates a vertical [`Meter`] for `meter`, reading 0 to 1.
pub fn meter(device: &Device, meter: MeterId) -> Meter {
    Meter {
        device: device.clone(),
        meter,
        label: "Level".to_string(),
        min: 0.0,
        max: 1.0,
        vertical: true,
        length: 80.0,
        thickness: 10.0,
    }
}

impl Meter {
    /// The values at the bottom and the top of the bar.
    pub fn range(mut self, min: f64, max: f64) -> Self {
        self.min = min;
        self.max = max;
        self
    }

    /// The accessible name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Lays the bar out from left to right.
    pub fn horizontal(mut self) -> Self {
        self.vertical = false;
        self
    }

    /// The length and thickness of the bar.
    pub fn size(mut self, length: Pixels, thickness: Pixels) -> Self {
        self.length = length.0.max(4.0);
        self.thickness = thickness.0.max(2.0);
        self
    }
}

impl RenderOnce for Meter {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let value = self.device.meter(self.meter);
        let span = self.max - self.min;
        let frac = if span.abs() <= f64::EPSILON {
            0.0
        } else {
            ((value - self.min) / span).clamp(0.0, 1.0) as f32
        };
        let color = if frac >= 0.999 {
            theme.danger
        } else if frac > 0.8 {
            theme.warning
        } else {
            theme.success
        };
        let vertical = self.vertical;
        let (w, h) = if vertical {
            (self.thickness, self.length)
        } else {
            (self.length, self.thickness)
        };
        let fill = if vertical {
            div()
                .absolute()
                .left(px(0.0))
                .bottom(px(0.0))
                .w(px(w))
                .h(px(h * frac))
                .bg(color)
        } else {
            div()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w(px(w * frac))
                .h(px(h))
                .bg(color)
        };
        div()
            .id(format!("gedk-fx-meter-{}", self.meter.0))
            .relative()
            .w(px(w))
            .h(px(h))
            .rounded(px(2.0))
            .overflow_hidden()
            .bg(theme.control_track)
            .a11y_role(AccessibilityRole::ProgressIndicator)
            .a11y_name(self.label)
            .a11y_numeric(value, self.min.min(self.max), self.max.max(self.min), 0.0)
            .child(fill)
    }
}

impl IntoElement for Meter {
    type Element = Component<Self>;

    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

/// A trace of a display buffer, such as a waveform the DSP writes.
pub struct Scope {
    device: Device,
    display: DisplayId,
    label: String,
    range: f32,
}

/// Creates a [`Scope`] for `display`, reading values from -1 to 1. It fills its parent;
/// size it with a wrapping `div`.
pub fn scope(device: &Device, display: DisplayId) -> Scope {
    Scope {
        device: device.clone(),
        display,
        label: "Scope".to_string(),
        range: 1.0,
    }
}

impl Scope {
    /// The value at the top of the trace; the bottom is its negative.
    pub fn range(mut self, range: f32) -> Self {
        self.range = range.max(1e-6);
        self
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }
}

impl RenderOnce for Scope {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let trace: Vec<f32> = self
            .device
            .display(self.display)
            .into_iter()
            .map(|v| v as f32)
            .collect();
        let mut scope = Oscilloscope::new(format!("gedk-fx-scope-{}", self.display.0), trace)
            .voltage_scale(self.range);
        scope.label = self.label;
        scope.build_element()
    }
}

impl IntoElement for Scope {
    type Element = Component<Self>;

    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}
