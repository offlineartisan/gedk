//! Endless-drag rotary knob demonstrating pointer capture, relative motion, and custom cursors.
//!
//! Demonstrates:
//! - `MouseMode::Captured` on drag start and `MouseMoveEvent.delta` for unbounded drag gestures
//! - `warp_mouse` and `MouseMode::Visible` on release
//! - Custom RGBA8 cursor image (`set_custom_cursor_image`)
//! - Full keyboard (`Up`/`Down`/`PageUp`/`PageDown`) and AccessKit `Slider` support (WCAG 2.5.7)
//!
//! ```sh
//! cargo run -p gedk --example knob
//! ```

use gedk::prelude::*;
use gedk_platform::{AccessibilityRole, CursorShape, MouseMode, WindowId};

struct KnobDemo {
    value: f64, // 0.0 ..= 100.0
    dragging: bool,
    drag_origin: Point<Pixels>,
    focus: FocusHandle,
}

impl KnobDemo {
    fn adjust(&mut self, delta: f64) {
        self.value = (self.value + delta).clamp(0.0, 100.0);
    }
}

impl Render for KnobDemo {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let value = self.value;
        let on_down = cx.listener(|this: &mut Self, ev: &MouseDownEvent, window, cx| {
            if ev.button == MouseButton::Left {
                this.dragging = true;
                this.drag_origin = ev.position;
                window.capture_pointer_with_on_cancel(|_, app| {
                    app.set_mouse_mode(MouseMode::Visible);
                });
                cx.set_mouse_mode(MouseMode::Captured);
                cx.notify();
            }
        });
        let on_move = cx.listener(|this: &mut Self, ev: &MouseMoveEvent, _win, cx| {
            if this.dragging {
                // Upward relative drag increases the value.
                this.adjust(-f64::from(ev.delta.y.0) * 0.35);
                cx.notify();
            }
        });
        let on_up = cx.listener(|this: &mut Self, ev: &MouseUpEvent, window, cx| {
            if ev.button == MouseButton::Left && this.dragging {
                this.dragging = false;
                window.release_pointer_capture();
                cx.set_mouse_mode(MouseMode::Visible);
                cx.warp_mouse(
                    WindowId::PRIMARY,
                    this.drag_origin.x.0,
                    this.drag_origin.y.0,
                );
                cx.notify();
            }
        });
        let on_key = cx.listener(|this: &mut Self, ev: &KeyDownEvent, window, cx| {
            match ev.keystroke.key.as_str() {
                "up" | "right" => this.adjust(1.0),
                "down" | "left" => this.adjust(-1.0),
                "pageup" => this.adjust(10.0),
                "pagedown" => this.adjust(-10.0),
                "home" => this.value = 0.0,
                "end" => this.value = 100.0,
                _ => return,
            }
            window.stop_propagation();
            cx.notify();
        });
        let on_set_num = cx.value_listener(|this: &mut Self, v: f64, _win, cx| {
            this.value = v.clamp(0.0, 100.0);
            cx.notify();
        });
        let on_inc = cx.handler(|this: &mut Self, _win, cx| {
            this.adjust(5.0);
            cx.notify();
        });
        let on_dec = cx.handler(|this: &mut Self, _win, cx| {
            this.adjust(-5.0);
            cx.notify();
        });

        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(16.0))
            .bg(rgb(0x14171f))
            .text_color(white())
            .child(div().text_size(px(18.0)).child("Endless-Drag Gain Knob"))
            .child(
                div()
                    .id("gain-knob")
                    .track_focus(&self.focus)
                    .w(px(120.0))
                    .h(px(120.0))
                    .rounded(px(60.0))
                    .bg(rgb(0x232938))
                    .border_2()
                    .border_color(if self.dragging {
                        rgb(0x60a5fa)
                    } else {
                        rgb(0x475569)
                    })
                    .focus(|s| s.border_color(white()))
                    .cursor(CursorShape::VSize)
                    .on_mouse_down(MouseButton::Left, on_down)
                    .on_mouse_move(on_move)
                    .on_mouse_up(MouseButton::Left, on_up)
                    .on_key_down(on_key)
                    .a11y_role(AccessibilityRole::Slider)
                    .a11y_name("Gain")
                    .a11y_value(format!("{value:.1}%"))
                    .a11y_numeric(value, 0.0, 100.0, 1.0)
                    .on_a11y_set_numeric_value(on_set_num)
                    .on_a11y_increment(on_inc)
                    .on_a11y_decrement(on_dec)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(format!("{value:.1}%")),
            )
            .child(
                "Drag vertically (mouse captured) or focus and press Up / Down / PageUp / PageDown",
            )
    }
}

fn make_vdrag_cursor() -> (u32, u32, Vec<u8>) {
    let s = 16u32;
    let mut px_buf = vec![0u8; (s * s * 4) as usize];
    for y in 2..(s - 2) {
        let idx = ((y * s + 8) * 4) as usize;
        px_buf[idx..idx + 4].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    }
    (s, s, px_buf)
}

fn main() -> gedk::platform::Result<()> {
    let options = WindowOptions {
        app_id: Some("org.offlineartisan.gedk.knob".into()),
        title: "gedk — Endless-Drag Knob".into(),
        width: 480,
        height: 320,
        ..Default::default()
    };
    gedk::run(options, |cx| {
        let (cw, ch, cbytes) = make_vdrag_cursor();
        let _ =
            cx.platform
                .set_custom_cursor_image(CursorShape::VSize, cw, ch, &cbytes, (8.0, 8.0));
        cx.app.new_entity(|cx| KnobDemo {
            value: 50.0,
            dragging: false,
            drag_origin: Point::ZERO,
            focus: cx.focus_handle().tab_index(0),
        })
    })
}
