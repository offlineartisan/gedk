//! The smallest complete gedk app: an accessible counter button.
//!
//! ```sh
//! cargo run -p gedk --example hello
//! ```

use gedk::prelude::*;

actions!(hello, [Increment]);

struct Counter {
    count: u32,
    button_focus: FocusHandle,
}

impl Render for Counter {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let increment = cx.listener(|this: &mut Self, _: &Increment, _window, cx| {
            this.count += 1;
            cx.notify();
        });
        let click = cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
            this.count += 1;
            cx.notify();
        });

        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(16.0))
            .bg(rgb(0x16181d))
            .text_color(white())
            // Text is published to screen readers by default; call `.decorative()` to opt out.
            .child(format!("Clicked {} times", self.count))
            .child(
                div()
                    .id("increment")
                    .key_context("increment")
                    .track_focus(&self.button_focus)
                    .on_action(increment)
                    .on_click(click)
                    .px(px(16.0))
                    .py(px(8.0))
                    .rounded_md()
                    .bg(rgb(0x2453a5))
                    .hover(|style| style.bg(rgb(0x2e64bc)))
                    .focus(|style| style.border_2().border_color(white()))
                    .cursor_pointer()
                    .a11y_role(AccessibilityRole::Button)
                    .a11y_name("Increment counter")
                    .child("Increment"),
            )
    }
}

fn main() -> gedk::platform::Result<()> {
    let options = WindowOptions {
        title: "Hello, gedk".into(),
        width: 480,
        height: 320,
        ..Default::default()
    };
    gedk::run(options, |cx| {
        cx.app.bind_keys([
            KeyBinding::new("enter", Increment, Some("increment")),
            KeyBinding::new("space", Increment, Some("increment")),
        ]);
        cx.app.new_entity(|cx| Counter {
            count: 0,
            // Tab index 0 puts the button in the tab order.
            button_focus: cx.focus_handle().tab_index(0),
        })
    })
}
