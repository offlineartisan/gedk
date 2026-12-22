use gedk_platform::{
    AccessibilityMode, AppLifecycleState, Backend, MobileAppHandler, MobileCallbackHost,
    MobileTouchTracker, PlatformApp, PlatformConfig, PlatformEvent, Rect,
    SoftKeyboardConfig, SoftKeyboardReturnKey, SoftKeyboardType, TouchPhase, WindowId,
    WindowInsets,
};
use gedk_renderer::{OKIT_METAL_SHADER_SOURCE, Renderer2D, verify_metal_abi_layout};

#[derive(Default)]
struct RecordingMobileHandler {
    lifecycle: Vec<AppLifecycleState>,
    events: Vec<PlatformEvent>,
    frames: Vec<u64>,
    surface_ready: bool,
}

impl MobileAppHandler for RecordingMobileHandler {
    fn on_lifecycle(&mut self, _app: &mut PlatformApp, state: AppLifecycleState) {
        self.lifecycle.push(state);
    }

    fn on_event(&mut self, _app: &mut PlatformApp, event: PlatformEvent) {
        self.events.push(event);
    }

    fn on_surface_created(&mut self, _app: &mut PlatformApp, _window_id: WindowId) {
        self.surface_ready = true;
    }

    fn on_surface_destroyed(&mut self, _app: &mut PlatformApp, _window_id: WindowId) {
        self.surface_ready = false;
    }

    fn on_frame(&mut self, app: &mut PlatformApp, window_id: WindowId, timestamp_ns: u64) {
        // Verify `&mut PlatformApp` allows calling mutable APIs (accessibility_tree / Renderer2D::frame)
        // directly inside `on_frame`.
        let _tree = app.accessibility_tree(window_id);
        self.frames.push(timestamp_ns);
    }
}

#[test]
fn mobile_callback_host_insets_keyboard_context_loss_and_metal_abi() {
    let app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Mobile Test".to_string(),
        width: 390,
        height: 844,
        resizable: false,
        ..Default::default()
    })
    .expect("headless bootstrap");

    // 1. Callback-driven lifecycle & surface frame gating.
    let mut host = MobileCallbackHost::new(app, RecordingMobileHandler::default());
    host.dispatch_lifecycle(AppLifecycleState::Created);
    host.dispatch_lifecycle(AppLifecycleState::Started);
    host.dispatch_lifecycle(AppLifecycleState::Resumed);
    // Before surface creation, on_frame must not run.
    assert!(!host.dispatch_frame(16_666_667).unwrap());
    assert!(host.handler().frames.is_empty());

    host.dispatch_surface_created(WindowId::PRIMARY);
    assert!(host.handler().surface_ready);
    assert!(host.is_surface_ready());
    assert!(host.dispatch_frame(33_333_333).unwrap());
    assert_eq!(host.handler().frames, vec![33_333_333]);

    // 2. Safe-area & soft-keyboard insets on WindowMetrics.
    let safe = WindowInsets::new(59.0, 0.0, 34.0, 0.0);
    let kb = WindowInsets::new(0.0, 0.0, 300.0, 0.0);
    host.dispatch_insets(WindowId::PRIMARY, safe, kb);
    let m = host.app().window_metrics(WindowId::PRIMARY).unwrap();
    assert_eq!(m.safe_area_insets, safe);
    assert_eq!(m.keyboard_insets, kb);
    assert_eq!(m.usable_rect(), Rect::new(0.0, 59.0, 390.0, 485.0));
    // Verify dispatch_insets + subsequent dispatch_frame delivers InsetsChanged and
    // SoftKeyboardChanged exactly once through the unified backend event queue.
    assert!(host.dispatch_frame(50_000_000).unwrap());
    let insets_events = host
        .handler()
        .events
        .iter()
        .filter(|e| matches!(e, PlatformEvent::InsetsChanged { .. }))
        .count();
    assert_eq!(
        insets_events, 1,
        "dispatch_insets must not duplicate InsetsChanged"
    );
    let kb_shown_events = host
        .handler()
        .events
        .iter()
        .filter(|e| {
            matches!(
                e,
                PlatformEvent::SoftKeyboardChanged {
                    visible: true,
                    height,
                    ..
                } if (*height - 300.0).abs() < 0.01
            )
        })
        .count();
    assert_eq!(
        kb_shown_events, 1,
        "dispatch_insets with keyboard bottom > 0 must deliver SoftKeyboardChanged(visible: true)"
    );
    let surface_created_events = host
        .handler()
        .events
        .iter()
        .filter(|e| matches!(e, PlatformEvent::SurfaceCreated { .. }))
        .count();
    assert_eq!(
        surface_created_events, 1,
        "SurfaceCreated must be delivered once"
    );

    // Soft keyboard show/hide APIs emit events and update metrics cleanly.
    host.app()
        .show_soft_keyboard(
            WindowId::PRIMARY,
            SoftKeyboardConfig {
                keyboard_type: SoftKeyboardType::Email,
                return_key: SoftKeyboardReturnKey::Send,
                multiline: false,
                autocorrect: false,
            },
        )
        .unwrap();
    assert!(host.app().soft_keyboard_visible(WindowId::PRIMARY).unwrap());
    host.app().hide_soft_keyboard(WindowId::PRIMARY).unwrap();
    assert!(!host.app().soft_keyboard_visible(WindowId::PRIMARY).unwrap());

    // 3. Multi-touch tracking (TouchStart/Move/End/Cancel + double-tap).
    let mut tracker = MobileTouchTracker::new();
    let mut touch_events = Vec::new();
    tracker.record(
        WindowId::PRIMARY,
        1,
        TouchPhase::Start,
        100.0,
        200.0,
        0.5,
        1000,
        &mut touch_events,
    );
    tracker.record(
        WindowId::PRIMARY,
        1,
        TouchPhase::Move,
        112.0,
        208.0,
        0.6,
        1016,
        &mut touch_events,
    );
    tracker.record(
        WindowId::PRIMARY,
        1,
        TouchPhase::End,
        112.0,
        208.0,
        0.0,
        1032,
        &mut touch_events,
    );
    tracker.record(
        WindowId::PRIMARY,
        2,
        TouchPhase::Start,
        50.0,
        60.0,
        0.4,
        1050,
        &mut touch_events,
    );
    tracker.cancel_all(WindowId::PRIMARY, &mut touch_events);
    assert!(
        touch_events
            .iter()
            .any(|e| matches!(e, PlatformEvent::TouchStart { touch_id: 1, .. }))
    );
    assert!(touch_events.iter().any(|e| matches!(
        e,
        PlatformEvent::TouchMove {
            touch_id: 1,
            delta_x,
            delta_y,
            ..
        } if (*delta_x - 12.0).abs() < 0.01 && (*delta_y - 8.0).abs() < 0.01
    )));
    assert!(
        touch_events
            .iter()
            .any(|e| matches!(e, PlatformEvent::TouchEnd { touch_id: 1, .. }))
    );
    assert!(
        touch_events
            .iter()
            .any(|e| matches!(e, PlatformEvent::TouchCancel { touch_id: 2, .. }))
    );

    // 4. Context-loss recovery across Renderer2D & RgbaImageRegistry.
    let mut renderer = Renderer2D::new(host.app()).unwrap();
    let img_id = renderer
        .register_rgba_image(2, 2, &[255u8; 16])
        .expect("register image");
    assert!(renderer.has_rgba_image(img_id));
    assert!(!renderer.is_context_lost());

    renderer.notify_context_lost();
    assert!(renderer.is_context_lost());
    // CPU-side image pixels survive context loss for automatic re-upload.
    assert!(renderer.has_rgba_image(img_id));

    renderer
        .recreate_graphics_resources(host.app(), WindowId::PRIMARY)
        .expect("recreate resources");
    assert!(!renderer.is_context_lost());

    // 5. Surface destruction & backgrounding gate frame callbacks.
    host.dispatch_lifecycle(AppLifecycleState::Paused);
    assert!(!host.dispatch_frame(66_666_667).unwrap());
    assert_eq!(host.handler().frames.len(), 2);

    host.dispatch_surface_destroyed(WindowId::PRIMARY);
    assert!(!host.handler().surface_ready);
    host.dispatch_lifecycle(AppLifecycleState::Stopped);
    host.dispatch_lifecycle(AppLifecycleState::LowMemory);
    host.dispatch_lifecycle(AppLifecycleState::Destroyed);

    assert_eq!(
        host.handler().lifecycle,
        vec![
            AppLifecycleState::Created,
            AppLifecycleState::Started,
            AppLifecycleState::Resumed,
            AppLifecycleState::Paused,
            AppLifecycleState::Stopped,
            AppLifecycleState::LowMemory,
            AppLifecycleState::Destroyed,
        ]
    );

    // 6. Metal pull-renderer ABI & MSL shader contract validation (cross-platform).
    assert!(verify_metal_abi_layout());
    assert!(OKIT_METAL_SHADER_SOURCE.contains("struct OkitPullPrim"));
    assert!(OKIT_METAL_SHADER_SOURCE.contains("vertex UberOut okit_uber_vert"));
    assert!(OKIT_METAL_SHADER_SOURCE.contains("fragment float4 okit_uber_frag"));
    assert!(OKIT_METAL_SHADER_SOURCE.contains("vertex PathTileOut okit_path_tile_vert"));
    assert!(OKIT_METAL_SHADER_SOURCE.contains("vertex PathOut okit_path_vert"));
}
