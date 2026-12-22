#![cfg(target_os = "freebsd")]

use std::io::Write;
use std::time::{Duration, Instant};

use gedk_platform::{
    AccessibilityMode, Backend, Corners, Edges, POINTER_BUTTON_LEFT, PlatformApp, PlatformConfig,
    PlatformEvent, Rect, Scene, WindowConfig, WindowFlags, WindowId,
};
use gedk_renderer::Renderer2D;

#[test]
fn freebsd_live_framebuffer_and_evdev() {
    // Ensure bare-metal FreeBSD auto-selection works with no X11, Wayland, or D-Bus environment.
    unsafe {
        std::env::remove_var("DISPLAY");
        std::env::remove_var("WAYLAND_DISPLAY");
        std::env::remove_var("DBUS_SESSION_BUS_ADDRESS");
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Auto,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "gedk FreeBSD Bare-Metal Test".to_string(),
        width: 1280,
        height: 800,
        resizable: true,
        ..Default::default()
    })
    .expect("PlatformApp::new(Backend::Auto) on bare-metal FreeBSD");

    assert_eq!(app.active_backend(), Backend::FreeBsd);

    let displays = app.displays().expect("displays");
    assert!(
        !displays.is_empty(),
        "expected at least one FreeBSD display"
    );
    let primary_metrics = app
        .window_metrics(WindowId::PRIMARY)
        .expect("primary window metrics");
    let (w, h) = primary_metrics.physical_size;
    assert!(w >= 320 && h >= 200, "unexpected display size {w}x{h}");
    assert_eq!(primary_metrics.logical_size, (w, h));
    assert!((primary_metrics.scale_factor - 1.0).abs() < 1e-4);
    assert!(
        app.is_window_focused(WindowId::PRIMARY)
            .expect("primary focused"),
        "primary window should start focused"
    );

    let mut renderer = Renderer2D::new(&app).expect("Renderer2D::new");

    // Draw four deterministic color quadrants onto the primary window:
    //   TL: RGB(240,  96,  48)   TR: RGB( 48, 176,  96)
    //   BL: RGB( 40, 112, 224)   BR: RGB(232, 200,  48)
    let hw = (w as f32) * 0.5;
    let hh = (h as f32) * 0.5;
    let mut primary_scene = Scene::new();
    primary_scene.insert_quad(
        Rect::new(0.0, 0.0, hw, hh),
        [240.0 / 255.0, 96.0 / 255.0, 48.0 / 255.0, 1.0],
        [0.0; 4],
        Corners::ZERO,
        Edges::ZERO,
    );
    primary_scene.insert_quad(
        Rect::new(hw, 0.0, w as f32 - hw, hh),
        [48.0 / 255.0, 176.0 / 255.0, 96.0 / 255.0, 1.0],
        [0.0; 4],
        Corners::ZERO,
        Edges::ZERO,
    );
    primary_scene.insert_quad(
        Rect::new(0.0, hh, hw, h as f32 - hh),
        [40.0 / 255.0, 112.0 / 255.0, 224.0 / 255.0, 1.0],
        [0.0; 4],
        Corners::ZERO,
        Edges::ZERO,
    );
    primary_scene.insert_quad(
        Rect::new(hw, hh, w as f32 - hw, h as f32 - hh),
        [232.0 / 255.0, 200.0 / 255.0, 48.0 / 255.0, 1.0],
        [0.0; 4],
        Corners::ZERO,
        Edges::ZERO,
    );

    let mut frame = renderer
        .frame(&mut app, WindowId::PRIMARY, [0.0, 0.0, 0.0, 1.0])
        .expect("primary frame");
    frame
        .draw_scene(&primary_scene)
        .expect("primary draw_scene");
    frame.finish().expect("primary finish");

    let gl_version = app.gl_get_string(0x1F02).unwrap_or_default();
    let gl_renderer = app.gl_get_string(0x1F01).unwrap_or_default();
    assert!(
        !gl_version.is_empty() && !gl_renderer.is_empty(),
        "expected valid OpenGL strings, got version={gl_version:?} renderer={gl_renderer:?}"
    );

    // Create a popup window anchored near center-left and paint it magenta RGB(208, 48, 160).
    let popup_id = app
        .create_window(WindowConfig {
            title: "Popup".to_string(),
            width: 160,
            height: 100,
            flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
            parent: Some(WindowId::PRIMARY),
            foreign_parent: None,
            anchor: Some(Rect::new(100.0, 80.0, 40.0, 20.0)),
        })
        .expect("create popup window");

    let mut popup_scene = Scene::new();
    popup_scene.insert_quad(
        Rect::new(0.0, 0.0, 160.0, 100.0),
        [208.0 / 255.0, 48.0 / 255.0, 160.0 / 255.0, 1.0],
        [0.0; 4],
        Corners::ZERO,
        Edges::ZERO,
    );
    let mut popup_frame = renderer
        .frame(&mut app, popup_id, [0.0, 0.0, 0.0, 1.0])
        .expect("popup frame");
    popup_frame
        .draw_scene(&popup_scene)
        .expect("popup draw_scene");
    popup_frame.finish().expect("popup finish");

    // Signal host smoke runner that the composited frame is live on the scanout framebuffer.
    println!("FREEBSD_GL version={gl_version} renderer={gl_renderer}");
    println!("FREEBSD_FB_READY {w} {h}");
    let _ = std::io::stdout().flush();

    if std::env::var_os("GEDK_FREEBSD_WAIT_INPUT").is_some() {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut saw_key_down = false;
        let mut saw_key_up = false;
        let mut saw_text = false;
        let mut saw_pointer_btn: Option<(f32, f32)> = None;

        while Instant::now() < deadline
            && !(saw_key_down && saw_key_up && saw_text && saw_pointer_btn.is_some())
        {
            app.wait_events(Some(Duration::from_millis(50)))
                .expect("wait_events");
            for ev in app.poll_platform_events().expect("poll_platform_events") {
                match ev {
                    PlatformEvent::Key {
                        keycode,
                        physical_keycode,
                        unicode,
                        pressed,
                        ..
                    } => {
                        println!(
                            "FREEBSD_EVDEV_KEY keycode={keycode} physical={physical_keycode} unicode={unicode:?} pressed={pressed}"
                        );
                        let _ = std::io::stdout().flush();
                        if keycode == b'A' as u32 || physical_keycode == b'A' as u32 {
                            if pressed {
                                saw_key_down = true;
                            } else {
                                saw_key_up = true;
                            }
                        }
                    }
                    PlatformEvent::TextInput { text, .. } => {
                        println!("FREEBSD_EVDEV_TEXT {text:?}");
                        let _ = std::io::stdout().flush();
                        if text.eq_ignore_ascii_case("a") {
                            saw_text = true;
                        }
                    }
                    PlatformEvent::PointerMoved { x, y, .. } => {
                        println!("FREEBSD_EVDEV_MOTION x={x:.1} y={y:.1}");
                        let _ = std::io::stdout().flush();
                    }
                    PlatformEvent::PointerButton {
                        button,
                        pressed,
                        x,
                        y,
                        ..
                    } => {
                        println!(
                            "FREEBSD_EVDEV_BUTTON button={button} pressed={pressed} x={x:.1} y={y:.1}"
                        );
                        let _ = std::io::stdout().flush();
                        if button == POINTER_BUTTON_LEFT && pressed {
                            saw_pointer_btn = Some((x, y));
                        }
                    }
                    _ => {}
                }
            }
        }

        assert!(
            saw_key_down && saw_key_up,
            "timed out waiting for evdev key press+release (down={saw_key_down}, up={saw_key_up})"
        );
        assert!(
            saw_text,
            "timed out waiting for pure-Rust XKB TextInput(\"a\")"
        );
        let (btn_x, btn_y) =
            saw_pointer_btn.expect("timed out waiting for evdev left pointer button press");
        // The smoke harness sends abs (24576, 24576) (~75% of screen) + BTN_LEFT in a single
        // SYN_REPORT packet while the initial cursor starts at (50%, 50%). Verify PointerMotion
        // updated cursor coordinates before PointerButton was dispatched.
        assert!(
            btn_x > (w as f32) * 0.65 && btn_y > (h as f32) * 0.65,
            "expected single-packet PointerButton at updated coordinates (>65% of {w}x{h}), got ({btn_x:.1}, {btn_y:.1})"
        );
    }

    app.destroy_window(popup_id).expect("destroy popup");
    drop(renderer);
    drop(app);
}
