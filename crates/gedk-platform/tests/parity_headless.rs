#[allow(dead_code)]
mod parity;
use gedk_platform::testing::default_seam_implementations;
use gedk_platform::*;
use parity::{Capture, Channel, Plan, Session, Tolerances};
use serde_json::json;
use std::time::Duration;
const SCENARIO: &str = "headless_cpp_rust_parity";
fn plan() -> Plan {
    Plan::new(default_seam_implementations(Backend::Headless, false)).unwrap()
}
fn events(events: Vec<PlatformEvent>, ids: &parity::StructuralIds<WindowId>) -> serde_json::Value {
    json!(
        events
            .into_iter()
            .map(|event| match event {
                PlatformEvent::WindowScaleChanged {
                    window_id,
                    physical_size,
                    logical_size,
                    scale_factor,
                } => json!([
                    "scale",
                    ids.identity(&window_id).unwrap(),
                    physical_size,
                    logical_size,
                    scale_factor
                ]),
                PlatformEvent::WindowResized {
                    window_id,
                    physical_size,
                    logical_size,
                    scale_factor,
                } => json!([
                    "resize",
                    ids.identity(&window_id).unwrap(),
                    physical_size,
                    logical_size,
                    scale_factor
                ]),
                PlatformEvent::AppearanceChanged { appearance } =>
                    json!(["appearance", format!("{appearance:?}")]),
                PlatformEvent::FileDialogResult {
                    window_id,
                    request_id,
                    confirmed,
                    paths,
                } => json!([
                    "dialog",
                    ids.identity(&window_id).unwrap(),
                    request_id,
                    confirmed,
                    paths
                ]),
                PlatformEvent::FilesDropped {
                    window_id,
                    paths,
                    position,
                } => json!(["drop", ids.identity(&window_id).unwrap(), paths, position]),
                PlatformEvent::WindowDestroyed { window_id } =>
                    json!(["destroy", ids.identity(&window_id).unwrap()]),
                other => panic!("unexpected event {other:?}"),
            })
            .collect::<Vec<_>>()
    )
}
fn capture() -> Capture {
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        app_id: Some("org.offline.parity".into()),
        width: 640,
        height: 480,
        ..Default::default()
    })
    .unwrap();
    let mut capture = Capture::new(
        SCENARIO,
        app.testing().seam_implementations().into(),
        "windows;metrics;input;desktop;destroy-v1",
    );
    let mut ids = parity::StructuralIds::new("window");
    ids.register(WindowId::PRIMARY).unwrap();
    let child = app
        .create_window(WindowConfig {
            title: "child".into(),
            width: 300,
            height: 200,
            flags: WindowFlags::BORDERLESS | WindowFlags::ALWAYS_ON_TOP,
            ..Default::default()
        })
        .unwrap();
    ids.register(child).unwrap();
    let popup = app
        .create_window(WindowConfig {
            title: "popup".into(),
            parent: Some(child),
            anchor: Some(Rect::new(1., 2., 30., 40.)),
            flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
            ..Default::default()
        })
        .unwrap();
    ids.register(popup).unwrap();
    for (name, id) in [
        ("primary", WindowId::PRIMARY),
        ("child", child),
        ("popup", popup),
    ] {
        let state = app.testing().headless_window_state(id).unwrap();
        capture.record(
            format!("{name}/identity"),
            Channel::Exact,
            json!(ids.identity(&id).unwrap()),
        );
        capture.record(
            format!("{name}/state"),
            Channel::Exact,
            json!([
                state.title,
                state.width,
                state.height,
                state.scale,
                state.ds_flags,
                state.parent.map(|p| ids.identity(&p).unwrap().to_owned()),
                format!("{:?}", state.anchor),
                state.focused,
                state.ime_active,
                state.ime_rect,
                state.vsync_enabled
            ]),
        );
    }
    app.set_window_position(child, -30, 40).unwrap();
    app.set_window_min_size(child, 20, 30).unwrap();
    app.set_window_max_size(child, 700, 800).unwrap();
    app.set_window_mode(child, WindowMode::Maximized).unwrap();
    app.set_window_flag(child, WindowFlags::RESIZABLE, true)
        .unwrap();
    app.set_ime_active(child, true).unwrap();
    app.set_ime_rect(child, Rect::new(5.6, 10.4, 0.2, 19.6))
        .unwrap();
    app.set_vsync(child, false).unwrap();
    app.activate_window(child).unwrap();
    capture.record(
        "window-controls",
        Channel::Exact,
        json!([
            app.window_position(child).unwrap(),
            app.window_min_size(child).unwrap(),
            app.window_max_size(child).unwrap(),
            format!("{:?}", app.window_mode(child).unwrap()),
            app.window_flag(child, WindowFlags::RESIZABLE).unwrap(),
            app.vsync(child).unwrap(),
            app.is_window_focused(popup).unwrap(),
            format!(
                "{:?}",
                app.testing().headless_window_state(child).unwrap().ime_rect
            )
        ]),
    );
    app.set_window_size(child, 320, 240).unwrap();
    app.testing().set_headless_scale_factor(child, 1.5).unwrap();
    capture.record(
        "metrics",
        Channel::Geometry,
        json!([
            app.physical_size(child).unwrap(),
            app.logical_size(child).unwrap(),
            app.scale_factor(child).unwrap()
        ]),
    );
    capture.record(
        "metric-events",
        Channel::Exact,
        events(app.poll_platform_events().unwrap(), &ids),
    );
    app.set_clipboard("clipboard 日本語").unwrap();
    app.set_primary_clipboard("primary").unwrap();
    app.set_cursor_shape(CursorShape::IBeam).unwrap();
    app.set_mouse_mode(MouseMode::Confined).unwrap();
    app.set_keep_screen_on(true).unwrap();
    app.open_url("https://example.test/rust").unwrap();
    capture.record(
        "desktop",
        Channel::Exact,
        json!([
            app.clipboard().unwrap(),
            app.primary_clipboard().unwrap(),
            app.has_clipboard().unwrap(),
            format!("{:?}", app.cursor_shape().unwrap()),
            format!("{:?}", app.mouse_mode().unwrap()),
            app.is_screen_kept_on().unwrap(),
            app.testing().headless_last_opened_url().unwrap(),
            app.testing().headless_project_app_id().unwrap()
        ]),
    );
    app.set_platform_events_enabled(true).unwrap();
    app.testing()
        .headless_set_appearance(Appearance::Dark)
        .unwrap();
    app.testing()
        .headless_set_file_dialog_response(true, &["/tmp/a", "/tmp/b"])
        .unwrap();
    let request = app
        .show_file_dialog(child, &FileDialogOptions::default())
        .unwrap();
    app.cancel_file_dialog(request).unwrap();
    app.show_file_dialog(child, &FileDialogOptions::default())
        .unwrap();
    app.testing()
        .headless_inject_drop_files_at(child, &["/tmp/drop"], Some((12., 24.)))
        .unwrap();
    capture.record(
        "extended-events",
        Channel::Exact,
        events(app.poll_platform_events().unwrap(), &ids),
    );
    app.testing()
        .simulate_foreign_parent_destroyed(child)
        .unwrap();
    capture.record(
        "external-destroy",
        Channel::Exact,
        events(app.poll_platform_events().unwrap(), &ids),
    );
    app.destroy_window(child).unwrap();
    capture.record(
        "stale-window",
        Channel::Exact,
        json!(matches!(app.window_metrics(child), Err(PlatformError::InvalidWindow(id)) if id == child.0)),
    );
    app.destroy_window(popup).unwrap();
    capture
}
#[test]
fn headless_cpp_rust_parity() {
    if parity::is_child(SCENARIO) {
        capture().write(&parity::child_dir()).unwrap();
        return;
    }
    let mut session = Session::new(SCENARIO);
    let first = session
        .run(SCENARIO, &plan(), Duration::from_secs(60))
        .unwrap();
    let second = session
        .run(SCENARIO, &plan(), Duration::from_secs(60))
        .unwrap();
    parity::verdict(
        &parity::compare(&first, &second, &Tolerances::default()).unwrap(),
        &[],
    )
    .unwrap();
    session.finish();
}
