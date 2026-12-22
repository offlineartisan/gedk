//! Built-in accessible, keyboard-operable, theme-aware basic controls:
//! [`button`], [`checkbox`], [`switch`], [`slider`], [`radio`], [`radio_group`], [`tabs`],
//! and [`progress_indicator`].
//!
//! Every enabled interactive control is a Tab stop. Without `track_focus`, a control keeps its
//! own focus handle across frames under its [`ElementId`].

use std::any::Any;
use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::RangeInclusive;
use std::rc::Rc;
use std::time::Duration;

use gedk_platform::{AccessibilityRole, CursorShape};

use crate::app::App;
use crate::dispatch::{ClickEvent, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent};
use crate::element::{AnyElement, Component, ElementId, IntoElement, RenderOnce};
use crate::elements::{TextElement, div};
use crate::focus::FocusHandle;
use crate::geometry::{Pixels, px};
use crate::style::Styled;
use crate::window::Window;

/// The control's focus handle: the caller's, or one kept across frames for this [`ElementId`].
pub(crate) fn control_focus(
    window: &mut Window,
    id: &ElementId,
    explicit: Option<&FocusHandle>,
) -> FocusHandle {
    match explicit {
        Some(handle) => handle.clone(),
        None => window.keyed_state(&[id], FocusHandle::new).clone(),
    }
}

/// Visual emphasis variant for [`Button`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum ButtonVariant {
    #[default]
    Primary,
    Secondary,
    Ghost,
    Danger,
}

/// Accessible, focusable push button styled from the window's active [`crate::Theme`].
///
/// Automatically activates on left click, Enter, Space, and screen-reader Click actions.
pub struct Button {
    id: ElementId,
    label: String,
    variant: ButtonVariant,
    focus: Option<FocusHandle>,
    disabled: bool,
    a11y_name: Option<String>,
    on_click: Option<Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
}

/// Creates a themed, keyboard-accessible [`Button`].
pub fn button(id: impl Into<ElementId>, label: impl Into<String>) -> Button {
    Button {
        id: id.into(),
        label: label.into(),
        variant: ButtonVariant::Primary,
        focus: None,
        disabled: false,
        a11y_name: None,
        on_click: None,
    }
}

impl Button {
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn primary(mut self) -> Self {
        self.variant = ButtonVariant::Primary;
        self
    }

    pub fn secondary(mut self) -> Self {
        self.variant = ButtonVariant::Secondary;
        self
    }

    pub fn ghost(mut self) -> Self {
        self.variant = ButtonVariant::Ghost;
        self
    }

    pub fn danger(mut self) -> Self {
        self.variant = ButtonVariant::Danger;
        self
    }

    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn a11y_name(mut self, name: impl Into<String>) -> Self {
        self.a11y_name = Some(name.into());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let (bg, hover_bg, active_bg, fg, border_color) = match self.variant {
            ButtonVariant::Primary => (
                theme.accent,
                theme.accent_hover,
                theme.accent_active,
                theme.text_on_accent,
                theme.accent,
            ),
            ButtonVariant::Secondary => (
                theme.surface_elevated,
                theme.surface_hover,
                theme.surface_active,
                theme.text,
                theme.border,
            ),
            ButtonVariant::Ghost => (
                crate::color::transparent_black(),
                theme.surface_hover,
                theme.surface_active,
                theme.text,
                crate::color::transparent_black(),
            ),
            ButtonVariant::Danger => (
                theme.danger,
                theme.danger.opacity(0.88),
                theme.danger.opacity(0.75),
                theme.text_on_accent,
                theme.danger,
            ),
        };

        let focus = (!self.disabled).then(|| control_focus(window, &self.id, self.focus.as_ref()));
        let a11y_label = self.a11y_name.unwrap_or_else(|| self.label.clone());
        let mut el = div()
            .id(self.id)
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .px(px(14.0))
            .py(px(8.0))
            .rounded(theme.radius_md)
            .border_1()
            .border_color(if theme.high_contrast {
                theme.border_strong
            } else {
                border_color
            })
            .bg(bg)
            .text_color(if self.disabled {
                theme.text_disabled
            } else {
                fg
            })
            .whitespace_nowrap()
            .a11y_role(AccessibilityRole::Button)
            .a11y_name(a11y_label)
            .a11y_disabled(self.disabled);

        if self.disabled {
            el = el.opacity(0.55);
        } else {
            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .focus(move |s| s.border_2().border_color(theme.focus_ring));
            if let Some(focus) = focus {
                el = el.track_focus(&focus);
            }
            if let Some(on_click) = self.on_click {
                el = el.on_click(move |ev, win, app| on_click(ev, win, app));
            }
        }

        el.child(TextElement::new(self.label).decorative())
    }
}

impl IntoElement for Button {
    type Element = Component<Self>;
    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

/// Accessible checkbox control toggling a boolean value on click, Enter, or Space.
pub struct Checkbox {
    id: ElementId,
    label: String,
    checked: bool,
    focus: Option<FocusHandle>,
    disabled: bool,
    on_change: Option<Rc<dyn Fn(bool, &mut Window, &mut App)>>,
}

/// Creates a themed, keyboard-accessible [`Checkbox`].
pub fn checkbox(id: impl Into<ElementId>, label: impl Into<String>, checked: bool) -> Checkbox {
    Checkbox {
        id: id.into(),
        label: label.into(),
        checked,
        focus: None,
        disabled: false,
        on_change: None,
    }
}

impl Checkbox {
    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_change(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Checkbox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let checked = self.checked;
        let next = !checked;
        let focus = (!self.disabled).then(|| control_focus(window, &self.id, self.focus.as_ref()));

        let mut indicator = div()
            .w(px(18.0))
            .h(px(18.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.radius_sm)
            .border_1()
            .border_color(if checked {
                theme.accent
            } else {
                theme.border_strong
            })
            .bg(if checked {
                theme.accent
            } else {
                theme.input_background
            })
            .text_color(theme.text_on_accent)
            .text_size(px(12.0));

        if checked {
            indicator = indicator.child(TextElement::new("✓").decorative());
        }

        let mut row = div()
            .id(self.id)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(6.0))
            .py(px(4.0))
            .rounded(theme.radius_sm)
            .text_color(if self.disabled {
                theme.text_disabled
            } else {
                theme.text
            })
            .a11y_role(AccessibilityRole::CheckBox)
            .a11y_name(self.label.clone())
            .a11y_checked(checked)
            .a11y_disabled(self.disabled);

        if self.disabled {
            row = row.opacity(0.55);
        } else {
            row = row
                .cursor_pointer()
                .hover(move |s| s.bg(theme.surface_hover.opacity(0.35)))
                .focus(move |s| s.border_2().border_color(theme.focus_ring));
            if let Some(focus) = focus {
                row = row.track_focus(&focus);
            }
            if let Some(on_change) = self.on_change {
                row = row.on_click(move |_, win, app| on_change(next, win, app));
            }
        }

        row.child(indicator)
            .child(TextElement::new(self.label).decorative())
    }
}

/// Accessible toggle switch control (`AccessibilityRole::CheckButton`).
pub struct Switch {
    id: ElementId,
    label: String,
    on: bool,
    focus: Option<FocusHandle>,
    disabled: bool,
    on_change: Option<Rc<dyn Fn(bool, &mut Window, &mut App)>>,
}

/// Creates a themed, keyboard-accessible [`Switch`].
pub fn switch(id: impl Into<ElementId>, label: impl Into<String>, on: bool) -> Switch {
    Switch {
        id: id.into(),
        label: label.into(),
        on,
        focus: None,
        disabled: false,
        on_change: None,
    }
}

impl Switch {
    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_change(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Switch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let on = self.on;
        let next = !on;
        let focus = (!self.disabled).then(|| control_focus(window, &self.id, self.focus.as_ref()));

        let thumb = div()
            .w(px(16.0))
            .h(px(16.0))
            .rounded_full()
            .bg(theme.control_thumb);

        let mut track = div()
            .w(px(38.0))
            .h(px(22.0))
            .p(px(3.0))
            .flex()
            .flex_row()
            .items_center()
            .rounded_full()
            .border_1()
            .border_color(if theme.high_contrast {
                theme.border_strong
            } else if on {
                theme.accent
            } else {
                theme.border
            })
            .bg(if on {
                theme.accent
            } else {
                theme.control_track
            });
        track = if on {
            track.justify_end()
        } else {
            track.justify_start()
        };
        track = track.child(thumb);

        let mut row = div()
            .id(self.id)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .px(px(6.0))
            .py(px(4.0))
            .rounded(theme.radius_sm)
            .text_color(if self.disabled {
                theme.text_disabled
            } else {
                theme.text
            })
            .a11y_role(AccessibilityRole::CheckButton)
            .a11y_name(self.label.clone())
            .a11y_checked(on)
            .a11y_disabled(self.disabled);

        if self.disabled {
            row = row.opacity(0.55);
        } else {
            row = row
                .cursor_pointer()
                .focus(move |s| s.border_2().border_color(theme.focus_ring));
            if let Some(focus) = focus {
                row = row.track_focus(&focus);
            }
            if let Some(on_change) = self.on_change {
                row = row.on_click(move |_, win, app| on_change(next, win, app));
            }
        }

        row.child(track)
            .child(TextElement::new(self.label).decorative())
    }
}

/// Accessible continuous or stepped horizontal slider with pointer drag, keyboard arrow/Home/End
/// stepping, and screen-reader numeric actions (`SetNumericValue`, `Increment`, `Decrement`).
pub struct Slider {
    id: ElementId,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    width: Pixels,
    label: Option<String>,
    focus: Option<FocusHandle>,
    disabled: bool,
    on_change: Option<Rc<dyn Fn(f64, &mut Window, &mut App)>>,
}

/// Creates a themed, keyboard- and screen-reader-accessible [`Slider`].
pub fn slider(id: impl Into<ElementId>, value: f64, range: RangeInclusive<f64>) -> Slider {
    let min = *range.start();
    let max = (*range.end()).max(min + f64::EPSILON);
    let step = ((max - min) / 100.0).max(0.01);
    Slider {
        id: id.into(),
        value: value.clamp(min, max),
        min,
        max,
        step,
        width: px(200.0),
        label: None,
        focus: None,
        disabled: false,
        on_change: None,
    }
}

impl Slider {
    pub fn step(mut self, step: f64) -> Self {
        self.step = step.max(f64::EPSILON);
        self
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_change(mut self, f: impl Fn(f64, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Slider {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let min = self.min;
        let max = self.max;
        let span = (max - min).max(f64::EPSILON);
        let step = self.step;
        let value = self.value.clamp(min, max);
        let frac = ((value - min) / span).clamp(0.0, 1.0) as f32;
        let track_w = self.width.0.max(40.0);
        let thumb_d = 16.0f32;
        let fill_w = (track_w * frac).clamp(0.0, track_w);
        let thumb_x = (fill_w - thumb_d * 0.5).clamp(0.0, (track_w - thumb_d).max(0.0));

        let focus = (!self.disabled).then(|| control_focus(window, &self.id, self.focus.as_ref()));
        // Keys and actions that arrive before the next redraw step from the last emitted value.
        let current = (!self.disabled && self.on_change.is_some()).then(|| {
            let current = Rc::clone(
                &window
                    .keyed_state(&[&self.id], || SliderValue(Rc::new(Cell::new(value))))
                    .0,
            );
            current.set(value);
            current
        });

        let snap = move |raw: f64| -> f64 {
            let clamped = raw.clamp(min, max);
            if step > 0.0 {
                let steps = ((clamped - min) / step).round();
                (min + steps * step).clamp(min, max)
            } else {
                clamped
            }
        };

        let mut root = div()
            .id(self.id)
            .w(px(track_w))
            .h(px(24.0))
            .relative()
            .flex()
            .items_center()
            .rounded(theme.radius_sm)
            .a11y_role(AccessibilityRole::Slider)
            .a11y_name(self.label.unwrap_or_else(|| "Slider".to_string()))
            .a11y_numeric(value, min, max, step)
            .a11y_disabled(self.disabled);

        if self.disabled {
            root = root.opacity(0.55);
        } else {
            root = root
                .cursor(CursorShape::PointingHand)
                .focus(move |s| s.border_2().border_color(theme.focus_ring));
            if let Some(focus) = &focus {
                root = root.track_focus(focus);
            }
            if let (Some(on_change), Some(current)) = (self.on_change, current) {
                let on_change: Rc<dyn Fn(f64, &mut Window, &mut App)> = {
                    let current = Rc::clone(&current);
                    Rc::new(move |v, win, app| {
                        current.set(v);
                        on_change(v, win, app);
                    })
                };
                let focus_for_down = focus.clone();
                let cb_down = Rc::clone(&on_change);
                root =
                    root.on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, win, app| {
                        if let Some(fh) = &focus_for_down {
                            win.focus(fh, app);
                        }
                        win.capture_pointer_with_on_cancel(|_, _| {});
                        if let Some(b) = win.current_dispatch_bounds() {
                            let w = b.size.width.0.max(1.0);
                            let t = ((ev.position.x.0 - b.origin.x.0) / w).clamp(0.0, 1.0) as f64;
                            cb_down(snap(min + t * span), win, app);
                        }
                        win.stop_propagation();
                    });

                // Only a drag this slider began (and still holds the capture for) moves it; a
                // gesture pressed elsewhere and dragged across the track leaves it alone.
                let cb_move = Rc::clone(&on_change);
                root = root.on_mouse_move(move |ev: &MouseMoveEvent, win, app| {
                    if ev.pressed_button == Some(MouseButton::Left)
                        && win.dispatching_element_has_pointer_capture()
                        && let Some(b) = win.current_dispatch_bounds()
                    {
                        let w = b.size.width.0.max(1.0);
                        let t = ((ev.position.x.0 - b.origin.x.0) / w).clamp(0.0, 1.0) as f64;
                        cb_move(snap(min + t * span), win, app);
                    }
                });

                let cb_key = Rc::clone(&on_change);
                let key_current = Rc::clone(&current);
                root = root.on_key_down(move |ev: &KeyDownEvent, win, app| {
                    let value = key_current.get();
                    let big = (step * 10.0).min(span * 0.2).max(step);
                    let next = match ev.keystroke.key.as_str() {
                        "right" | "up" => Some(snap(value + step)),
                        "left" | "down" => Some(snap(value - step)),
                        "pageup" => Some(snap(value + big)),
                        "pagedown" => Some(snap(value - big)),
                        "home" => Some(min),
                        "end" => Some(max),
                        _ => None,
                    };
                    if let Some(v) = next {
                        cb_key(v, win, app);
                        win.stop_propagation();
                    }
                });

                let cb_set = Rc::clone(&on_change);
                let cb_inc = Rc::clone(&on_change);
                let cb_dec = Rc::clone(&on_change);
                let inc_current = Rc::clone(&current);
                root = root
                    .on_a11y_set_numeric_value(move |v, win, app| cb_set(snap(v), win, app))
                    .on_a11y_increment(move |win, app| {
                        cb_inc(snap(inc_current.get() + step), win, app)
                    })
                    .on_a11y_decrement(move |win, app| {
                        cb_dec(snap(current.get() - step), win, app)
                    });
            }
        }

        // Track background + active fill + thumb
        let track = div()
            .w(px(track_w))
            .h(px(6.0))
            .rounded_full()
            .bg(theme.control_track)
            .overflow_hidden()
            .child(div().w(px(fill_w)).h_full().bg(theme.accent));

        let thumb = div()
            .absolute()
            .left(px(thumb_x))
            .top(px(4.0))
            .w(px(thumb_d))
            .h(px(thumb_d))
            .rounded_full()
            .bg(theme.control_thumb)
            .border_2()
            .border_color(theme.accent);

        root.child(track).child(thumb)
    }
}

/// The value a [`Slider`] last rendered or emitted.
struct SliderValue(Rc<Cell<f64>>);

/// Accessible radio button (`AccessibilityRole::RadioButton`).
pub struct Radio {
    id: ElementId,
    label: String,
    selected: bool,
    focus: Option<FocusHandle>,
    disabled: bool,
    on_select: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
}

/// Creates a themed, keyboard-accessible [`Radio`] option.
pub fn radio(id: impl Into<ElementId>, label: impl Into<String>, selected: bool) -> Radio {
    Radio {
        id: id.into(),
        label: label.into(),
        selected,
        focus: None,
        disabled: false,
        on_select: None,
    }
}

impl Radio {
    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_select(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Radio {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let selected = self.selected;
        let focus = (!self.disabled).then(|| control_focus(window, &self.id, self.focus.as_ref()));

        let mut circle = div()
            .w(px(18.0))
            .h(px(18.0))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .border_2()
            .border_color(if selected {
                theme.accent
            } else {
                theme.border_strong
            })
            .bg(theme.input_background);

        if selected {
            circle = circle.child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(theme.accent));
        }

        let mut row = div()
            .id(self.id)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(6.0))
            .py(px(4.0))
            .rounded(theme.radius_sm)
            .text_color(if self.disabled {
                theme.text_disabled
            } else {
                theme.text
            })
            .a11y_role(AccessibilityRole::RadioButton)
            .a11y_name(self.label.clone())
            .a11y_checked(selected)
            .a11y_disabled(self.disabled);

        if self.disabled {
            row = row.opacity(0.55);
        } else {
            row = row
                .cursor_pointer()
                .focus(move |s| s.border_2().border_color(theme.focus_ring));
            if let Some(focus) = focus {
                row = row.track_focus(&focus);
            }
            if let Some(on_select) = self.on_select {
                row = row.on_click(move |_, win, app| on_select(win, app));
            }
        }

        row.child(circle)
            .child(TextElement::new(self.label).decorative())
    }
}

/// Accessible radio group (`AccessibilityRole::RadioGroup`) holding [`Radio`] buttons.
///
/// The group is one Tab stop: the selected radio, or the first enabled one when none is
/// selected. Arrow keys move focus to the next or previous enabled radio, wrapping, and select it.
pub struct RadioGroup {
    id: ElementId,
    name: String,
    horizontal: bool,
    children: Vec<RadioGroupChild>,
}

enum RadioGroupChild {
    Radio(Radio),
    Element(AnyElement),
}

/// Creates an accessible [`RadioGroup`] container.
pub fn radio_group(id: impl Into<ElementId>, name: impl Into<String>) -> RadioGroup {
    RadioGroup {
        id: id.into(),
        name: name.into(),
        horizontal: false,
        children: Vec::new(),
    }
}

impl RadioGroup {
    pub fn horizontal(mut self) -> Self {
        self.horizontal = true;
        self
    }

    /// Adds a child. [`Radio`] children join the group's keyboard navigation.
    pub fn child<C: IntoElement + 'static>(mut self, child: C) -> Self {
        let child: Box<dyn Any> = Box::new(child);
        let child = match child.downcast::<Radio>() {
            Ok(radio) => RadioGroupChild::Radio(*radio),
            Err(other) => match other.downcast::<C>() {
                Ok(element) => RadioGroupChild::Element(element.into_any_element()),
                Err(_) => unreachable!("the child was boxed as C"),
            },
        };
        self.children.push(child);
        self
    }
}

impl RenderOnce for RadioGroup {
    fn render(mut self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let radios = || {
            self.children.iter().filter_map(|c| match c {
                RadioGroupChild::Radio(r) => Some(r),
                RadioGroupChild::Element(_) => None,
            })
        };
        // Roving Tab stop: the selected radio, else the first enabled one.
        let tab_stop = radios()
            .filter(|r| !r.disabled)
            .position(|r| r.selected)
            .unwrap_or(0);

        let mut stops: Vec<(FocusHandle, Option<Rc<dyn Fn(&mut Window, &mut App)>>)> = Vec::new();
        for child in &mut self.children {
            let RadioGroupChild::Radio(radio) = child else {
                continue;
            };
            if radio.disabled {
                continue;
            }
            let handle = match &radio.focus {
                Some(handle) => handle.clone(),
                None => window
                    .keyed_state(&[&self.id, &radio.id], FocusHandle::new)
                    .clone(),
            }
            .tab_stop(stops.len() == tab_stop);
            radio.focus = Some(handle.clone());
            stops.push((handle, radio.on_select.clone()));
        }

        let mut container = div()
            .id(self.id)
            .flex()
            .gap(px(8.0))
            .a11y_role(AccessibilityRole::RadioGroup)
            .a11y_name(self.name);
        container = if self.horizontal {
            container.flex_row()
        } else {
            container.flex_col()
        };
        if !stops.is_empty() {
            container = container.on_key_down(move |ev: &KeyDownEvent, win, app| {
                let forward = match ev.keystroke.key.as_str() {
                    "down" | "right" => true,
                    "up" | "left" => false,
                    _ => return,
                };
                let focused = win.focused_id();
                let Some(at) = stops.iter().position(|(h, _)| Some(h.id) == focused) else {
                    return;
                };
                let n = stops.len();
                let next = if forward {
                    (at + 1) % n
                } else {
                    (at + n - 1) % n
                };
                let (handle, on_select) = &stops[next];
                win.focus(handle, app);
                if let Some(on_select) = on_select {
                    on_select(win, app);
                }
                win.stop_propagation();
            });
        }
        for child in self.children {
            container = match child {
                RadioGroupChild::Radio(radio) => container.child(radio),
                RadioGroupChild::Element(element) => container.child(element),
            };
        }
        container
    }
}

/// Accessible tab bar (`AccessibilityRole::TabBar` with `AccessibilityRole::Tab` items)
/// supporting click selection and Left/Right/Home/End keyboard navigation.
///
/// Focus roves over the tabs: only the selected tab is a Tab stop, and it carries the bar's
/// focus handle (the [`Tabs::track_focus`] handle, or one kept under the bar's [`ElementId`]).
/// Arrow keys, Home, End, and clicks select a tab and move focus to it.
pub struct Tabs {
    id: ElementId,
    selected: usize,
    items: Vec<String>,
    focus: Option<FocusHandle>,
    on_change: Option<Rc<dyn Fn(usize, &mut Window, &mut App)>>,
}

/// Creates a themed, keyboard-accessible [`Tabs`] bar.
pub fn tabs(id: impl Into<ElementId>, selected: usize) -> Tabs {
    Tabs {
        id: id.into(),
        selected,
        items: Vec::new(),
        focus: None,
        on_change: None,
    }
}

impl Tabs {
    pub fn tab(mut self, label: impl Into<String>) -> Self {
        self.items.push(label.into());
        self
    }

    pub fn items(mut self, labels: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.items.extend(labels.into_iter().map(Into::into));
        self
    }

    /// Sets the focus handle of the selected tab, the bar's only Tab stop.
    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }

    pub fn on_change(mut self, f: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Tabs {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let count = self.items.len();
        let selected = self.selected.min(count.saturating_sub(1));
        // The selected tab carries the roving handle, so focus follows the selection as it
        // moves. The other tabs keep their own handles outside the Tab order, so assistive
        // technologies can still focus them.
        let focus = control_focus(window, &self.id, self.focus.as_ref());
        let tab_focus: Rc<[FocusHandle]> = (0..count)
            .map(|idx| {
                if idx == selected {
                    focus.clone()
                } else {
                    window
                        .keyed_state(&[&self.id, &ElementId::Integer(idx)], FocusHandle::new)
                        .clone()
                        .tab_stop(false)
                }
            })
            .collect();
        // Keys that arrive before the next redraw step from the last emitted selection.
        let current = Rc::clone(
            &window
                .keyed_state(&[&self.id], || TabsSelection(Rc::new(Cell::new(selected))))
                .0,
        );
        current.set(selected);
        let on_change = self.on_change.map(|on_change| {
            let current = Rc::clone(&current);
            let focus = focus.clone();
            Rc::new(move |idx: usize, win: &mut Window, app: &mut App| {
                current.set(idx);
                // The roving handle lands on tab `idx` once the selection is rendered.
                win.focus(&focus, app);
                on_change(idx, win, app);
            }) as Rc<dyn Fn(usize, &mut Window, &mut App)>
        });

        let mut bar = div()
            .id(self.id.clone())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .border_b_1()
            .border_color(theme.border)
            .a11y_role(AccessibilityRole::TabBar)
            .a11y_name("Tabs");

        if let Some(on_change) = on_change.clone()
            && count > 0
        {
            let tab_focus = Rc::clone(&tab_focus);
            let roving = focus.id;
            bar = bar.on_key_down(move |ev: &KeyDownEvent, win, app| {
                // Step from a focused unselected tab, else from the last emitted selection.
                let focused = win.focused_id().filter(|&id| id != roving);
                let selected = tab_focus
                    .iter()
                    .position(|h| Some(h.id) == focused)
                    .unwrap_or_else(|| current.get().min(count - 1));
                let next = match ev.keystroke.key.as_str() {
                    "right" => Some((selected + 1) % count),
                    "left" => Some((selected + count - 1) % count),
                    "home" => Some(0),
                    "end" => Some(count - 1),
                    _ => None,
                };
                if let Some(idx) = next {
                    on_change(idx, win, app);
                    win.stop_propagation();
                }
            });
        }

        for (idx, label) in self.items.into_iter().enumerate() {
            let is_active = idx == selected;
            let mut tab_el = div()
                .id(ElementId::Integer(idx))
                .px(px(12.0))
                .py(px(8.0))
                .cursor_pointer()
                .whitespace_nowrap()
                .border_b_1()
                .border_color(if is_active {
                    theme.accent
                } else {
                    crate::color::transparent_black()
                })
                .bg(if is_active {
                    theme.surface_elevated
                } else {
                    crate::color::transparent_black()
                })
                .text_color(if is_active {
                    theme.text
                } else {
                    theme.text_muted
                })
                .hover(move |s| s.bg(theme.surface_hover.opacity(0.6)))
                .a11y_role(AccessibilityRole::Tab)
                .a11y_name(label.clone())
                // Published as AccessKit `selected` for the Tab role.
                .a11y_checked(is_active)
                .track_focus(&tab_focus[idx])
                .focus(move |s| s.border_2().border_color(theme.focus_ring));

            if let Some(on_change) = on_change.clone() {
                tab_el = tab_el.on_click(move |_, win, app| on_change(idx, win, app));
            }

            bar = bar.child(tab_el.child(TextElement::new(label).decorative()));
        }

        bar
    }
}

/// The tab a [`Tabs`] bar last rendered or emitted as selected.
struct TabsSelection(Rc<Cell<usize>>);

impl IntoElement for Checkbox {
    type Element = Component<Self>;
    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

impl IntoElement for Switch {
    type Element = Component<Self>;
    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

impl IntoElement for Slider {
    type Element = Component<Self>;
    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

impl IntoElement for Radio {
    type Element = Component<Self>;
    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

impl IntoElement for RadioGroup {
    type Element = Component<Self>;
    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

impl IntoElement for Tabs {
    type Element = Component<Self>;
    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

/// Accessible determinate or indeterminate progress indicator
/// (`AccessibilityRole::ProgressIndicator`), honoring OS reduced-motion preferences.
pub struct ProgressIndicator {
    id: ElementId,
    value: Option<f64>,
    min: f64,
    max: f64,
    width: Pixels,
    height: Pixels,
    label: Option<String>,
    disabled: bool,
}

/// Creates a themed, accessible [`ProgressIndicator`].
///
/// Defaults to indeterminate mode; call [`ProgressIndicator::value`] (and optionally
/// [`ProgressIndicator::range`]) for determinate progress.
pub fn progress_indicator(id: impl Into<ElementId>) -> ProgressIndicator {
    ProgressIndicator {
        id: id.into(),
        value: None,
        min: 0.0,
        max: 1.0,
        width: px(220.0),
        height: px(8.0),
        label: None,
        disabled: false,
    }
}

impl ProgressIndicator {
    /// Sets a determinate progress value (clamped to `[min, max]`, default `0.0..=1.0`).
    pub fn value(mut self, value: f64) -> Self {
        self.value = Some(value);
        self
    }

    /// Sets the numeric range for determinate progress (default `0.0..=1.0`).
    pub fn range(mut self, range: RangeInclusive<f64>) -> Self {
        self.min = *range.start();
        self.max = (*range.end()).max(self.min + f64::EPSILON);
        self
    }

    /// Explicitly switches the indicator to indeterminate mode.
    pub fn indeterminate(mut self) -> Self {
        self.value = None;
        self
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    pub fn height(mut self, height: Pixels) -> Self {
        self.height = height;
        self
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for ProgressIndicator {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let track_w = self.width.0.max(24.0);
        let track_h = self.height.0.max(4.0);
        let span = (self.max - self.min).max(f64::EPSILON);
        let reduced_motion = window.prefers_reduced_motion();
        let fill_color = if self.disabled {
            theme.text_disabled
        } else {
            theme.accent
        };

        let mut track = div()
            .id(self.id.clone())
            .w(px(track_w))
            .h(px(track_h))
            .relative()
            .rounded_full()
            .bg(theme.control_track)
            .overflow_hidden()
            .a11y_role(AccessibilityRole::ProgressIndicator)
            .a11y_name(self.label.unwrap_or_else(|| "Progress".to_string()))
            .a11y_disabled(self.disabled);

        if theme.high_contrast {
            track = track.border_1().border_color(theme.border_strong);
        }
        if self.disabled {
            track = track.opacity(0.55);
        }

        if let Some(raw) = self.value {
            let clamped = raw.clamp(self.min, self.max);
            let frac = ((clamped - self.min) / span).clamp(0.0, 1.0) as f32;
            let pct = (frac * 100.0).round();
            let fill_w = (track_w * frac).clamp(0.0, track_w);
            let step = (span / 100.0).max(0.01);
            track = track
                .a11y_numeric(clamped, self.min, self.max, step)
                .a11y_value(format!("{pct:.0}%"))
                .child(div().w(px(fill_w)).h_full().rounded_full().bg(fill_color));
        } else {
            // Indeterminate progress: smoothly slide a pill across the track unless
            // reduced-motion or disabled is active.
            track = track.a11y_busy(!self.disabled).a11y_value("In progress");
            let seg_w = (track_w * 0.34).clamp(16.0, track_w);
            let left_x = if reduced_motion || self.disabled {
                (track_w - seg_w) * 0.5
            } else {
                let mut h = DefaultHasher::new();
                "progress-indeterminate".hash(&mut h);
                self.id.hash(&mut h);
                let anim_key = h.finish();
                let cycle = Duration::from_millis(1400).as_secs_f32();
                let elapsed = window.animation_elapsed(anim_key).as_secs_f32();
                let phase = (elapsed % cycle) / cycle;
                // Smooth symmetric sweep from -seg_w to track_w.
                let eased = 0.5 - 0.5 * (phase * std::f32::consts::TAU).cos();
                window.request_animation_frame();
                eased * (track_w - seg_w)
            };
            track = track.child(
                div()
                    .absolute()
                    .left(px(left_x))
                    .top(px(0.0))
                    .w(px(seg_w))
                    .h_full()
                    .rounded_full()
                    .bg(fill_color),
            );
        }

        track
    }
}

impl IntoElement for ProgressIndicator {
    type Element = Component<Self>;
    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Size;
    use gedk_platform::{KeyLocation, Modifiers, PlatformEvent, WindowId};
    use std::cell::Cell;

    const KEY_ENTER: u32 = 4194309;
    const KEY_SPACE: u32 = 32;
    const KEY_RIGHT: u32 = 4194321;

    #[test]
    fn enter_and_space_activate_focused_button_and_checkbox() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(400.0), px(200.0)), 1.0);
        let btn_focus = app.focus_handle().tab_index(0);
        let chk_focus = app.focus_handle().tab_index(1);
        let clicks = Rc::new(Cell::new(0u32));
        let checked = Rc::new(Cell::new(false));

        let build = |clicks: &Rc<Cell<u32>>,
                     checked: &Rc<Cell<bool>>,
                     bf: &FocusHandle,
                     cf: &FocusHandle| {
            let c1 = Rc::clone(clicks);
            let c2 = Rc::clone(checked);
            div()
                .flex_col()
                .gap(px(8.0))
                .child(
                    button("ok", "Confirm")
                        .track_focus(bf)
                        .on_click(move |_, _, _| c1.set(c1.get() + 1)),
                )
                .child(
                    checkbox("agree", "Agree", checked.get())
                        .track_focus(cf)
                        .on_change(move |v, _, _| c2.set(v)),
                )
                .into_any_element()
        };

        win.draw_element(build(&clicks, &checked, &btn_focus, &chk_focus), &mut app);
        win.focus(&btn_focus, &mut app);

        let press = |code: u32| PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode: code,
            physical_keycode: code,
            unicode: None,
            location: KeyLocation::Unspecified,
            pressed: true,
            echo: false,
            modifiers: Modifiers::empty(),
        };

        win.handle_platform_event(&press(KEY_ENTER), &mut app);
        win.handle_platform_event(&press(KEY_SPACE), &mut app);
        assert_eq!(
            clicks.get(),
            2,
            "Enter and Space should click focused button"
        );

        win.focus(&chk_focus, &mut app);
        win.handle_platform_event(&press(KEY_SPACE), &mut app);
        assert!(checked.get(), "Space should toggle focused checkbox");
    }

    #[test]
    fn slider_and_tabs_respond_to_keyboard_navigation() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(400.0), px(200.0)), 1.0);
        let slider_focus = app.focus_handle().tab_index(0);
        let tabs_focus = app.focus_handle().tab_index(1);
        let val = Rc::new(Cell::new(50.0f64));
        let tab_idx = Rc::new(Cell::new(0usize));

        let v1 = Rc::clone(&val);
        let t1 = Rc::clone(&tab_idx);
        let root = div()
            .flex_col()
            .gap(px(12.0))
            .child(
                slider("vol", val.get(), 0.0..=100.0)
                    .step(5.0)
                    .label("Volume")
                    .track_focus(&slider_focus)
                    .on_change(move |v, _, _| v1.set(v)),
            )
            .child(
                tabs("nav", tab_idx.get())
                    .items(["General", "Audio", "About"])
                    .track_focus(&tabs_focus)
                    .on_change(move |i, _, _| t1.set(i)),
            )
            .into_any_element();

        win.draw_element(root, &mut app);

        let press = |code: u32| PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode: code,
            physical_keycode: code,
            unicode: None,
            location: KeyLocation::Unspecified,
            pressed: true,
            echo: false,
            modifiers: Modifiers::empty(),
        };

        win.focus(&slider_focus, &mut app);
        win.handle_platform_event(&press(KEY_RIGHT), &mut app);
        assert!((val.get() - 55.0).abs() < 1e-6);

        win.focus(&tabs_focus, &mut app);
        win.handle_platform_event(&press(KEY_RIGHT), &mut app);
        assert_eq!(tab_idx.get(), 1);
    }

    use crate::app::Context;
    use crate::element::Render;
    use crate::focus::FocusId;
    use crate::testing::TestApp;

    fn focus_of<V: Render>(harness: &TestApp<V>, name: &str) -> FocusId {
        harness
            .find_by_name(name)
            .unwrap_or_else(|| panic!("no node named {name}"))
            .focus_id
            .unwrap_or_else(|| panic!("{name} has no focus handle"))
    }

    struct Stepped {
        level: f64,
        tab: usize,
    }

    impl Render for Stepped {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex_col()
                .child(
                    slider("level", self.level, 0.0..=100.0)
                        .step(1.0)
                        .label("Level")
                        .on_change(cx.value_listener(|this: &mut Self, v, _, cx| {
                            this.level = v;
                            cx.notify();
                        })),
                )
                .child(
                    tabs("pages", self.tab)
                        .items(["One", "Two", "Three"])
                        .on_change(cx.value_listener(|this: &mut Self, i, _, cx| {
                            this.tab = i;
                            cx.notify();
                        })),
                )
        }
    }

    #[test]
    fn keys_before_a_redraw_step_from_the_last_emitted_value() {
        let mut harness = TestApp::open_window(400.0, 200.0, |app| {
            app.new_entity(|_| Stepped {
                level: 10.0,
                tab: 0,
            })
        });

        harness.press_key("tab", Modifiers::empty());
        harness.press_keys(&["right", "right", "right"], Modifiers::empty());
        assert_eq!(harness.read_root().level, 13.0);
        harness.press_keys(&["left", "left"], Modifiers::empty());
        assert_eq!(harness.read_root().level, 11.0);

        harness.press_key("tab", Modifiers::empty());
        harness.press_keys(&["right", "right"], Modifiers::empty());
        assert_eq!(harness.read_root().tab, 2);
    }

    struct SliderDrag {
        value: f64,
        changes: u32,
    }

    impl Render for SliderDrag {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex_col()
                .gap(px(30.0))
                .child(button("other", "Other"))
                .child(
                    slider("volume", self.value, 0.0..=100.0)
                        .step(1.0)
                        .label("Volume")
                        .on_change(cx.value_listener(|this: &mut Self, v, _, cx| {
                            this.value = v;
                            this.changes += 1;
                            cx.notify();
                        })),
                )
        }
    }

    #[test]
    fn slider_ignores_drags_that_began_on_another_element() {
        let mut harness = TestApp::open_window(600.0, 400.0, |app| {
            app.new_entity(|_| SliderDrag {
                value: 0.0,
                changes: 0,
            })
        });
        let (ox, oy) = harness.find_by_name("Other").unwrap().center();
        let track = harness.find_by_name("Volume").unwrap().bounds;
        let at = |frac: f32| {
            (
                track.origin.x.0 + track.size.width.0 * frac,
                track.origin.y.0 + track.size.height.0 * 0.5,
            )
        };

        // A press on another control dragged across the track leaves the slider alone.
        harness.press_mouse_at(ox, oy);
        let (x, y) = at(0.75);
        harness.move_mouse(x, y);
        harness.release_mouse_at(x, y);
        assert_eq!(
            (harness.read_root().value, harness.read_root().changes),
            (0.0, 0)
        );

        // A drag the slider began follows the pointer until release.
        let (x, y) = at(0.25);
        harness.press_mouse_at(x, y);
        assert_eq!(harness.read_root().value, 25.0);
        let (x, y) = at(0.5);
        harness.move_mouse(x, y);
        assert_eq!(harness.read_root().value, 50.0);
        harness.release_mouse_at(x, y);

        // After release, a fresh gesture from elsewhere no longer drives it.
        let changes = harness.read_root().changes;
        harness.press_mouse_at(ox, oy);
        let (x, y) = at(0.9);
        harness.move_mouse(x, y);
        harness.release_mouse_at(x, y);
        assert_eq!(harness.read_root().value, 50.0);
        assert_eq!(harness.read_root().changes, changes);
    }

    struct Untracked {
        saves: u32,
    }

    impl Render for Untracked {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex_col()
                .child(button("save", "Save").on_click(cx.listener(
                    |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.saves += 1;
                        cx.notify();
                    },
                )))
                .child(checkbox("check", "Check", false))
                .child(switch("switch", "Switch", false))
                .child(slider("level", 5.0, 0.0..=10.0).label("Level"))
                .child(radio("radio", "Radio", false))
                .child(tabs("pages", 0).items(["One", "Two"]))
                .child(div().child(button("dup", "Dup A")))
                .child(div().child(button("dup", "Dup B")))
                .child(
                    crate::elements::select("pick", None)
                        .label("Pick")
                        .options(["A", "B"]),
                )
                .child(
                    crate::elements::menu_button("more", "More")
                        .item(crate::elements::MenuItem::action("Open", |_, _| {})),
                )
        }
    }

    #[test]
    fn controls_are_tab_stops_without_track_focus() {
        let mut harness = TestApp::open_window(400.0, 800.0, |app| {
            app.new_entity(|_| Untracked { saves: 0 })
        });
        let order = [
            "Save", "Check", "Switch", "Level", "Radio", "One", "Dup A", "Dup B", "Pick", "More",
        ];
        let ids: Vec<FocusId> = order.iter().map(|n| focus_of(&harness, n)).collect();
        for (i, id) in ids.iter().enumerate() {
            assert!(
                !ids[..i].contains(id),
                "{} shares a focus handle: {ids:?}",
                order[i]
            );
        }
        for (name, id) in order.iter().zip(&ids) {
            harness.press_key("tab", Modifiers::empty());
            assert_eq!(harness.window().focused_id(), Some(*id), "Tab to {name}");
        }

        // Handles survive redraws, so focus stays put and Enter reaches the button.
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(harness.window().focused_id(), Some(ids[0]));
        harness.force_draw();
        assert_eq!(focus_of(&harness, "Save"), ids[0]);
        assert_eq!(harness.window().focused_id(), Some(ids[0]));
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(harness.read_root().saves, 1);
    }

    struct Choices {
        selected: usize,
    }

    impl Render for Choices {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let pick = |i: usize| {
                cx.handler(move |this: &mut Self, _, cx| {
                    this.selected = i;
                    cx.notify();
                })
            };
            div()
                .flex_col()
                .child(button("before", "Before"))
                .child(
                    radio_group("size", "Size")
                        .child(radio("s", "Small", self.selected == 0).on_select(pick(0)))
                        .child(
                            radio("m", "Medium", self.selected == 1)
                                .disabled(true)
                                .on_select(pick(1)),
                        )
                        .child(radio("l", "Large", self.selected == 2).on_select(pick(2))),
                )
                .child(button("after", "After"))
        }
    }

    #[test]
    fn radio_group_is_one_tab_stop_and_arrows_move_the_selection() {
        let mut harness = TestApp::open_window(400.0, 300.0, |app| {
            app.new_entity(|_| Choices { selected: 0 })
        });
        let none = Modifiers::empty();
        let focused = |h: &TestApp<Choices>| h.window().focused_id();
        assert!(
            harness
                .find_by_role(AccessibilityRole::RadioGroup)
                .iter()
                .any(|n| n.name.as_deref() == Some("Size"))
        );

        harness.press_key("tab", none);
        assert_eq!(focused(&harness), Some(focus_of(&harness, "Before")));
        harness.press_key("tab", none);
        assert_eq!(focused(&harness), Some(focus_of(&harness, "Small")));
        harness.press_key("tab", none);
        assert_eq!(
            focused(&harness),
            Some(focus_of(&harness, "After")),
            "only the selected radio is a Tab stop"
        );
        harness.press_key("tab", Modifiers::SHIFT);
        assert_eq!(focused(&harness), Some(focus_of(&harness, "Small")));

        // Down skips the disabled radio, selects, and wraps; Up goes back.
        harness.press_key("down", none);
        assert_eq!(harness.read_root().selected, 2);
        assert_eq!(focused(&harness), Some(focus_of(&harness, "Large")));
        harness.press_key("right", none);
        assert_eq!(harness.read_root().selected, 0);
        assert_eq!(focused(&harness), Some(focus_of(&harness, "Small")));
        harness.press_key("up", none);
        assert_eq!(harness.read_root().selected, 2);

        // The Tab stop follows the selection.
        harness.press_key("tab", none);
        assert_eq!(focused(&harness), Some(focus_of(&harness, "After")));
        harness.press_key("tab", Modifiers::SHIFT);
        assert_eq!(focused(&harness), Some(focus_of(&harness, "Large")));
    }

    #[test]
    fn progress_indicator_determinate_indeterminate_and_reduce_motion() {
        use crate::element::Render;
        use crate::testing::TestApp;
        use gedk_platform::AccessibilityPreferences;

        struct ProgressView {
            det: f64,
            indeterminate: bool,
            disabled: bool,
        }

        impl Render for ProgressView {
            fn render(
                &mut self,
                _win: &mut Window,
                _cx: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                let mut p = progress_indicator("prog")
                    .label("Exporting")
                    .width(px(200.0));
                if self.indeterminate {
                    p = p.indeterminate();
                } else {
                    p = p.range(0.0..=100.0).value(self.det);
                }
                if self.disabled {
                    p = p.disabled(true);
                }
                div().size_full().p(px(12.0)).child(p)
            }
        }

        let mut harness = TestApp::open_window(320.0, 120.0, |app| {
            app.new_entity(|_| ProgressView {
                det: 45.0,
                indeterminate: false,
                disabled: false,
            })
        });

        let node = harness
            .find_by_name("Exporting")
            .expect("determinate progress node");
        assert_eq!(node.role, AccessibilityRole::ProgressIndicator);
        assert_eq!(node.value.as_deref(), Some("45%"));
        assert!(!node.busy);
        assert!(!node.disabled);
        let (val, min, max, _) = node.numeric_value.expect("numeric range");
        assert!((val - 45.0).abs() < 1e-6);
        assert!((min - 0.0).abs() < 1e-6);
        assert!((max - 100.0).abs() < 1e-6);
        assert!(
            !harness.window().has_pending_animation_frame(),
            "determinate progress should not request animation frames"
        );

        // Switch to indeterminate mode without reduce-motion: animates & exposes busy=true.
        harness.update_root(|v, cx| {
            v.indeterminate = true;
            cx.notify();
        });
        let node = harness
            .find_by_name("Exporting")
            .expect("indeterminate progress node");
        assert_eq!(node.role, AccessibilityRole::ProgressIndicator);
        assert!(node.busy);
        assert!(node.numeric_value.is_none());
        assert_eq!(node.value.as_deref(), Some("In progress"));
        assert!(
            harness.window().has_pending_animation_frame(),
            "indeterminate progress should animate when reduce_motion is off"
        );

        // Enable reduce-motion: renders static bar without requesting continuous frames.
        harness.set_accessibility_preferences(AccessibilityPreferences {
            high_contrast: None,
            reduce_motion: Some(true),
            reduce_transparency: None,
        });
        assert!(
            !harness.window().has_pending_animation_frame(),
            "indeterminate progress must honor prefers_reduced_motion"
        );

        // Disabled state reflects in AccessKit and halts animation.
        harness.set_accessibility_preferences(AccessibilityPreferences::default());
        harness.update_root(|v, cx| {
            v.disabled = true;
            cx.notify();
        });
        let node = harness.find_by_name("Exporting").expect("disabled node");
        assert!(node.disabled);
        assert!(!node.busy);
        assert!(!harness.window().has_pending_animation_frame());
    }
}
