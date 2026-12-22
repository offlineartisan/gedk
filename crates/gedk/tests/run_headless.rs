//! `gedk::run` drives a root view on the headless backend.
//!
//! One `PlatformApp` per test binary, so this file holds a single scenario.

use std::cell::Cell;
use std::rc::Rc;

use gedk::platform::{AccessibilityMode, Backend};
use gedk::prelude::*;

struct Probe {
    renders: Rc<Cell<u32>>,
    animate: bool,
}

impl Render for Probe {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        if self.animate {
            window.request_animation_frame();
        }
        div()
            .size_full()
            .a11y_role(AccessibilityRole::Button)
            .a11y_name("probe")
            .child("probe")
    }
}

#[test]
fn run_builds_root_view_draws_and_honours_max_frames() {
    let renders = Rc::new(Cell::new(0));
    let built = Rc::new(Cell::new(false));
    let options = WindowOptions {
        title: "run_headless".into(),
        backend: Backend::Headless,
        accessibility: AccessibilityMode::Always,
        max_frames: Some(5),
        ..Default::default()
    };

    let renders_for_view = renders.clone();
    let built_flag = built.clone();
    gedk::run(options, |cx| {
        assert!(
            cx.renderer.is_none(),
            "headless backend has no GPU renderer"
        );
        assert!(
            cx.app.text_engine().is_some(),
            "run attaches the platform text engine"
        );
        // PlatformServices must already be live (not MemoryPlatformHost) during startup `build`.
        cx.app.set_clipboard("startup-live-check");
        assert_eq!(
            cx.platform.clipboard().ok().as_deref(),
            Some("startup-live-check"),
            "cx.app platform services must hit the live PlatformApp during build"
        );
        // Verify secondary window & popup open/close queue cleanly under `run`.
        let child_tok = cx.app.open_window(
            ChildWindowOptions {
                title: "Secondary".into(),
                width: 240,
                height: 160,
                ..Default::default()
            },
            |_win, app| {
                app.new_entity(|_| Probe {
                    renders: Rc::new(Cell::new(0)),
                    animate: false,
                })
            },
        );
        cx.app.close_window_token(child_tok);

        built_flag.set(true);
        cx.app.new_entity(|_| Probe {
            renders: renders_for_view,
            animate: true,
        })
    })
    .expect("run returns Ok after max_frames");

    assert!(built.get());
    assert_eq!(
        renders.get(),
        5,
        "a view that requests animation frames renders once per loop iteration"
    );
}
