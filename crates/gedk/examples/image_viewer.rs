//! Lazy post-startup image viewer supporting file dialogs, drag-and-drop, and pinch zoom.
//!
//! Demonstrates:
//! - `img(ImageSource::from_rgba(...))` and `img(path)` loaded after startup without pre-registering
//!   on `Renderer2D`
//! - Picking PNG/JPEG/WebP images via `window.show_file_dialog` or dropping files onto the window
//! - Pinch-to-zoom (`on_magnify`) and scroll zoom
//!
//! ```sh
//! cargo run -p gedk --example image_viewer
//! ```

use std::path::PathBuf;

use gedk::prelude::*;
use gedk_platform::{AccessibilityRole, FileDialogMode, FileDialogOptions};

struct ImageViewer {
    source: ImageSource,
    label: String,
    zoom: f32,
    open_focus: FocusHandle,
    reset_focus: FocusHandle,
}

impl Render for ImageViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open_click = cx.listener(|_this: &mut Self, _: &ClickEvent, window, cx| {
            let ent = cx.entity();
            let opts = FileDialogOptions {
                title: "Open Image".into(),
                mode: FileDialogMode::OpenFile,
                filters: vec!["*.png,*.jpg,*.jpeg,*.webp,*.gif,*.bmp;Image Files".into()],
                ..Default::default()
            };
            let _ = window.show_file_dialog(
                &opts,
                move |res, _w, app| {
                    if res.confirmed
                        && let Some(path) = res.paths.into_iter().next()
                    {
                        ent.update(app, |view, cx| {
                            view.load_path(path);
                            cx.notify();
                        });
                    }
                },
                cx.app(),
            );
        });

        let reset_click = cx.listener(|this: &mut Self, _: &ClickEvent, _win, cx| {
            this.zoom = 1.0;
            cx.notify();
        });

        let on_drop = cx.listener(|this: &mut Self, ev: &DropFilesEvent, _win, cx| {
            if let Some(path) = ev.paths.first().cloned() {
                this.load_path(path);
                cx.notify();
            }
        });

        let on_magnify = cx.listener(|this: &mut Self, ev: &MagnifyGestureEvent, _win, cx| {
            this.zoom = (this.zoom * ev.factor).clamp(0.25, 4.0);
            cx.notify();
        });

        let display_w = (256.0 * self.zoom).round();
        let display_h = (256.0 * self.zoom).round();

        div()
            .id("viewer-root")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(20.0))
            .bg(rgb(0x11151d))
            .text_color(white())
            .on_drop_files(on_drop)
            .on_magnify(on_magnify)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .id("open-image")
                            .track_focus(&self.open_focus)
                            .on_click(open_click)
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded_md()
                            .bg(rgb(0x2563eb))
                            .hover(|s| s.bg(rgb(0x3b82f6)))
                            .focus(|s| s.border_2().border_color(white()))
                            .cursor_pointer()
                            .a11y_role(AccessibilityRole::Button)
                            .a11y_name("Open image file")
                            .child("Open Image…"),
                    )
                    .child(
                        div()
                            .id("reset-zoom")
                            .track_focus(&self.reset_focus)
                            .on_click(reset_click)
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded_md()
                            .bg(rgb(0x334155))
                            .focus(|s| s.border_2().border_color(white()))
                            .cursor_pointer()
                            .a11y_role(AccessibilityRole::Button)
                            .a11y_name("Reset zoom")
                            .child(format!("Zoom: {:.0}%", self.zoom * 100.0)),
                    )
                    .child(self.label.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(0x191f2b))
                    .rounded_md()
                    .child(
                        img(self.source.clone())
                            .w(px(display_w))
                            .h(px(display_h))
                            .rounded(px(8.0)),
                    ),
            )
    }
}

impl ImageViewer {
    fn load_path(&mut self, path: PathBuf) {
        self.label = path.display().to_string();
        self.source = ImageSource::Path(path);
        self.zoom = 1.0;
    }
}

fn make_gradient_rgba() -> ImageSource {
    let w = 128u32;
    let h = 128u32;
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = (x * 2) as u8;
            let g = (y * 2) as u8;
            let b = 180u8;
            pixels.extend_from_slice(&[r, g, b, 255]);
        }
    }
    ImageSource::from_rgba(w, h, pixels)
}

fn main() -> gedk::platform::Result<()> {
    let options = WindowOptions {
        app_id: Some("org.offlineartisan.gedk.image_viewer".into()),
        title: "gedk — Lazy Image Viewer".into(),
        width: 640,
        height: 480,
        ..Default::default()
    };
    gedk::run(options, |cx| {
        cx.app.new_entity(|cx| ImageViewer {
            source: make_gradient_rgba(),
            label: "Procedural RGBA sample (drop a PNG/JPEG or click Open Image…)".into(),
            zoom: 1.0,
            open_focus: cx.focus_handle().tab_index(0),
            reset_focus: cx.focus_handle().tab_index(1),
        })
    })
}
