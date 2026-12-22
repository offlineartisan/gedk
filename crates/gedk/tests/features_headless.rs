use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gedk::prelude::*;
use gedk_platform::testing::{NotoFont, find_noto_font};
use gedk_platform::{
    AccessibilityActionData, AccessibilityActionKind, AccessibilityMode, Appearance, Backend,
    FileDialogMode, FileDialogOptions, Modifiers, PlatformApp, PlatformConfig, PlatformEvent,
    TextDirection, WindowId, accesskit,
};

struct FeatureTestView {
    input: Entity<TextInputState>,
    png_bytes: Vec<u8>,
    png_path: PathBuf,
    status: String,
    last_delta: (f32, f32),
    touch_count: usize,
    magnify_factor: f32,
    dialog_paths: Vec<PathBuf>,
    focus_btn: FocusHandle,
}

impl Render for FeatureTestView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("root")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .bg(rgb(0x10141c))
            .text_color(white())
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _win, cx| {
                this.last_delta = (ev.delta.x.0, ev.delta.y.0);
                cx.notify();
            }))
            .on_touch(cx.listener(|this, _ev: &TouchEvent, _win, cx| {
                this.touch_count += 1;
                cx.notify();
            }))
            .on_magnify(cx.listener(|this, ev: &MagnifyGestureEvent, _win, cx| {
                this.magnify_factor = ev.factor;
                cx.notify();
            }))
            // #3: Default accessible text vs decorative opt-out.
            .child("Default Accessible Heading")
            .child(TextElement::new("Decorative Spacer").decorative())
            // #10: BiDi-aware accessible TextInput.
            .child(text_input(&self.input).w(px(280.0)))
            // #2: Button reaching PlatformServices (clipboard, open_url, file dialog) during click.
            .child(
                div()
                    .id("platform-btn")
                    .w(px(180.0))
                    .h(px(36.0))
                    .bg(rgb(0x2563eb))
                    .track_focus(&self.focus_btn)
                    .a11y_role(gedk_platform::AccessibilityRole::Button)
                    .a11y_name("Run Platform Actions")
                    .on_click(cx.listener(|this, _ev: &ClickEvent, window, cx| {
                        cx.set_clipboard("copied-from-view");
                        this.status = cx.clipboard();
                        cx.open_url("https://gedk.example/docs");
                        let ent = cx.entity();
                        let opts = FileDialogOptions {
                            title: "Open".to_string(),
                            mode: FileDialogMode::OpenFile,
                            ..Default::default()
                        };
                        let _ = window.show_file_dialog(
                            &opts,
                            move |res, _w, app| {
                                ent.update(app, |view, cx| {
                                    if res.confirmed {
                                        view.dialog_paths = res.paths;
                                        cx.notify();
                                    }
                                });
                            },
                            cx.app(),
                        );
                        cx.notify();
                    }))
                    .child("Run Platform Actions"),
            )
            // #11: Lazy images loaded after startup from encoded PNG bytes and a file path.
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(img(self.png_bytes.clone()))
                    .child(img(self.png_path.clone())),
            )
    }
}

fn encode_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let pixel_count = (width as usize) * (height as usize);
    let mut buf = Vec::with_capacity(pixel_count * 4);
    for _ in 0..pixel_count {
        buf.extend_from_slice(&rgba);
    }
    gedk::platform::encode_rgba_png(width, height, &buf).expect("encode png")
}

#[test]
fn end_to_end_new_features_headless() {
    let platform = Rc::new(RefCell::new(
        PlatformApp::new(PlatformConfig {
            backend: Backend::Headless,
            accessibility_mode: AccessibilityMode::Always,
            app_id: Some("org.offlineartisan.ui_features_test".to_string()),
            title: "UI Features Test".to_string(),
            width: 640,
            height: 480,
            ..Default::default()
        })
        .expect("create headless PlatformApp"),
    ));

    let (text_engine, default_font, waker) = {
        let p = platform.borrow();
        let mut te = p.text_engine();
        let font = find_noto_font(NotoFont::Latin)
            .ok()
            .flatten()
            .and_then(|path| te.load_font_file(path).ok());
        (te, font, p.waker().expect("create waker"))
    };

    let mut app = App::new();
    app.attach_text_engine(text_engine, default_font);
    app.attach_event_waker(waker);
    app.attach_platform_services(PlatformServices::from_platform(Rc::clone(&platform)));

    // Write a tiny real PNG file to a temp path for #11 path loading test.
    let tmp_dir = std::env::temp_dir();
    let png_path = tmp_dir.join(format!("gedk_test_{}.png", std::process::id()));
    let green_png = encode_solid_png(16, 16, [0, 220, 80, 255]);
    std::fs::write(&png_path, &green_png).expect("write temp png");
    let red_png = encode_solid_png(12, 12, [230, 40, 40, 255]);

    let input = app.new_entity(|cx| {
        TextInputState::new(cx)
            .with_text("Hello world")
            .a11y_label("Greeting Input")
            .direction(TextDirection::Auto)
    });
    let view = app.new_entity(|cx| FeatureTestView {
        input: input.clone(),
        png_bytes: red_png,
        png_path: png_path.clone(),
        status: String::new(),
        last_delta: (0.0, 0.0),
        touch_count: 0,
        magnify_factor: 0.0,
        dialog_paths: Vec::new(),
        focus_btn: cx.focus_handle(),
    });

    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(640.0), px(480.0)), 1.0);

    let seen_appearance = Rc::new(RefCell::new(Appearance::Unknown));
    let seen_app_clone = Rc::clone(&seen_appearance);
    window.on_appearance_changed(move |ap, _win, _app| {
        *seen_app_clone.borrow_mut() = ap;
    });

    // Draw frame & wait for background image decodes (woken via EventWaker) before syncing a11y.
    window.draw(&view, &mut app);
    let decode_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while window.has_pending_image_decodes() {
        let _ = platform
            .borrow()
            .wait_events(Some(std::time::Duration::from_millis(50)));
        window.drain_decoded_images();
        assert!(
            std::time::Instant::now() < decode_deadline,
            "background lazy image decode timed out"
        );
    }
    window.draw_if_needed(&view, &mut app);
    assert_eq!(
        window.pending_image_upload_count(),
        2,
        "both PNG bytes and PNG path images should decode lazily and queue GPU uploads"
    );
    window
        .sync_accessibility(&mut platform.borrow_mut())
        .expect("sync accessibility");

    // #3: Verify default text IS in the AccessKit tree and decorative text is NOT!
    // #10: Verify TextInput exposes TextField role, name, and value!
    let text_field_elem_id = platform
        .borrow_mut()
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let state = tree.state();
            let mut labels = Vec::new();
            let mut tf_id = None;
            let mut stack = vec![state.root()];
            while let Some(node) = stack.pop() {
                if let Some(l) = node.data().label() {
                    labels.push(l.to_string());
                }
                if node.role() == accesskit::Role::TextInput {
                    tf_id = Some((node.locate().0.0, node.data().value().map(str::to_string)));
                }
                for child in node.children() {
                    stack.push(child);
                }
            }
            assert!(
                labels.iter().any(|l| l == "Default Accessible Heading"),
                "default TextElement must appear in AccessKit tree; got {labels:?}"
            );
            assert!(
                !labels.iter().any(|l| l == "Decorative Spacer"),
                ".decorative() TextElement must be omitted from AccessKit tree; got {labels:?}"
            );
            let (id, val) = tf_id.expect("TextInput must expose TextInput role in AccessKit");
            assert_eq!(val.as_deref(), Some("Hello world"));
            id
        })
        .expect("inspect consumer tree");

    // #10: Screen-reader SetValue action updates TextInput!
    window.handle_platform_event(
        &PlatformEvent::AccessibilityAction {
            window_id: WindowId::PRIMARY,
            target: gedk_platform::AccessibilityElementId(text_field_elem_id),
            action: AccessibilityActionKind::SetValue,
            data: Some(AccessibilityActionData::Value("Updated by AT".to_string())),
        },
        &mut app,
    );
    assert_eq!(input.read(&app).text(), "Updated by AT");

    // #2: Configure mock file dialog response, then click the button to exercise live PlatformServices.
    platform
        .borrow_mut()
        .testing()
        .headless_set_file_dialog_response(true, &["/tmp/picked.txt"])
        .unwrap();
    // Click the button via its AccessKit click action or synthetic mouse click.
    window.draw(&view, &mut app);
    window
        .sync_accessibility(&mut platform.borrow_mut())
        .unwrap();
    let btn_id = platform
        .borrow_mut()
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let mut stack = vec![tree.state().root()];
            let mut found = None;
            while let Some(node) = stack.pop() {
                if node.role() == accesskit::Role::Button
                    && node.data().label() == Some("Run Platform Actions")
                {
                    found = Some(node.locate().0.0);
                    break;
                }
                for c in node.children() {
                    stack.push(c);
                }
            }
            found.expect("find platform button")
        })
        .unwrap();

    window.handle_platform_event(
        &PlatformEvent::AccessibilityAction {
            window_id: WindowId::PRIMARY,
            target: gedk_platform::AccessibilityElementId(btn_id),
            action: AccessibilityActionKind::Click,
            data: None,
        },
        &mut app,
    );
    assert_eq!(view.read(&app).status, "copied-from-view");
    assert_eq!(
        platform
            .borrow_mut()
            .testing()
            .headless_last_opened_url()
            .unwrap(),
        "https://gedk.example/docs"
    );

    // Poll platform events to deliver the mock FileDialogResult back into Window!
    let polled = platform.borrow_mut().poll_platform_events().unwrap();
    for ev in &polled {
        window.handle_platform_event(ev, &mut app);
    }
    assert_eq!(
        view.read(&app).dialog_paths,
        vec![PathBuf::from("/tmp/picked.txt")]
    );

    // #2: AppearanceChanged, Touch, MagnifyGesture, and #8 relative PointerMoved delta.
    platform
        .borrow_mut()
        .testing()
        .headless_set_appearance(Appearance::Dark)
        .unwrap();
    let polled = platform.borrow_mut().poll_platform_events().unwrap();
    for ev in polled {
        window.handle_platform_event(&ev, &mut app);
    }
    assert_eq!(*seen_appearance.borrow(), Appearance::Dark);
    assert_eq!(window.appearance(), Appearance::Dark);

    window.handle_platform_event(
        &PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 100.0,
            y: 100.0,
            delta_x: 7.5,
            delta_y: -3.25,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(view.read(&app).last_delta, (7.5, -3.25));

    window.handle_platform_event(
        &PlatformEvent::Touch {
            window_id: WindowId::PRIMARY,
            touch_id: 1,
            pressed: true,
            canceled: false,
            double_tap: false,
            x: 100.0,
            y: 100.0,
        },
        &mut app,
    );
    window.handle_platform_event(
        &PlatformEvent::MagnifyGesture {
            window_id: WindowId::PRIMARY,
            factor: 1.25,
            x: 100.0,
            y: 100.0,
            modifiers: Modifiers::empty(),
        },
        &mut app,
    );
    assert_eq!(view.read(&app).touch_count, 1);
    assert!((view.read(&app).magnify_factor - 1.25).abs() < 1e-4);

    // #11: Verify lazy images render real colored pixels via OffscreenGlRenderer!
    #[cfg(target_os = "linux")]
    if let Ok(mut offscreen) = gedk_renderer::OffscreenGlRenderer::new() {
        struct ImageOnlyView {
            png_bytes: Vec<u8>,
            png_path: PathBuf,
        }
        impl Render for ImageOnlyView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .p(px(8.0))
                    .child(img(self.png_bytes.clone()))
                    .child(img(self.png_path.clone()))
            }
        }
        let img_view = app.new_entity(|_| ImageOnlyView {
            png_bytes: encode_solid_png(16, 16, [230, 40, 40, 255]),
            png_path: png_path.clone(),
        });
        let mut img_win = Window::new(WindowId::PRIMARY, Size::new(px(128.0), px(64.0)), 1.0);
        img_win.set_sync_image_decode(true);
        img_win.draw(&img_view, &mut app);
        assert_eq!(img_win.pending_image_upload_count(), 2);
        img_win
            .upload_pending_images_offscreen(&mut offscreen)
            .expect("upload lazy images to offscreen GL");
        assert_eq!(img_win.pending_image_upload_count(), 0);
        let pixels = offscreen
            .render_scene_to_rgba(img_win.scene(), 128, 64, 1.0, [0.0, 0.0, 0.0, 1.0])
            .expect("render offscreen scene with lazy images");
        let has_red = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 200 && p[1] < 80 && p[2] < 80);
        let has_green = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[1] > 190 && p[0] < 60 && p[2] < 110);
        assert!(has_red, "lazy PNG bytes image must render red pixels");
        assert!(has_green, "lazy PNG path image must render green pixels");
    }

    let _ = std::fs::remove_file(&png_path);
}
