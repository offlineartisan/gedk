#![cfg(target_os = "linux")]

use std::time::Instant;

use gedk_platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, PlatformError, Rect, WindowConfig,
    WindowFlags, WindowId,
};

#[test]
fn wayland_first_poll_and_authoritative_vsync_policy() {
    if std::env::var("WAYLAND_DISPLAY")
        .unwrap_or_default()
        .is_empty()
    {
        eprintln!("skipping Wayland first-poll & vsync test: WAYLAND_DISPLAY is unset");
        return;
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Wayland,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Wayland First Poll & VSync".to_string(),
        width: 400,
        height: 300,
        resizable: true,
        ..Default::default()
    })
    .expect("Wayland PlatformApp init");

    assert_eq!(app.active_backend(), Backend::Wayland);

    // 1. Immediately poll_events() twice in a row with NO manual swap_buffers().
    //    Both calls must complete promptly (< 250 ms; catches the old 1,000 ms stall cleanly).
    let t0 = Instant::now();
    let _ = app.poll_events().expect("first poll_events");
    let first_poll = t0.elapsed();

    let t1 = Instant::now();
    let _ = app.poll_events().expect("second poll_events");
    let second_poll = t1.elapsed();

    eprintln!(
        "[wayland_first_poll_and_vsync] first_poll={:?} second_poll={:?}",
        first_poll, second_poll
    );
    assert!(
        first_poll.as_millis() < 250,
        "first poll_events() stalled for {:?}",
        first_poll
    );
    assert!(
        second_poll.as_millis() < 250,
        "second poll_events() stalled for {:?}",
        second_poll
    );

    // 2. Disable vsync on PRIMARY, open an anchored popup, and verify popup inherits disabled vsync
    //    and emulate_vsync is inactive across all windows.
    //    Also verify headless-only test hooks return InvalidArgument on Wayland.
    assert!(matches!(
        app.testing().headless_window_state(WindowId::PRIMARY),
        Err(PlatformError::InvalidArgument(_))
    ));
    assert!(matches!(
        app.testing()
            .set_headless_scale_factor(WindowId::PRIMARY, 2.0),
        Err(PlatformError::InvalidArgument(_))
    ));
    // Wayland toplevel positioning is unsupported by the protocol and must report Unsupported.
    assert!(matches!(
        app.set_window_position(WindowId::PRIMARY, 120, 80),
        Err(PlatformError::Unsupported(_))
    ));

    assert!(app.vsync(WindowId::PRIMARY).unwrap());
    assert!(app.testing().wayland_emulate_vsync_active().unwrap());

    app.set_vsync(WindowId::PRIMARY, false)
        .expect("disable vsync on PRIMARY");
    assert!(!app.vsync(WindowId::PRIMARY).unwrap());
    assert!(!app.testing().wayland_emulate_vsync_active().unwrap());

    let popup_id = app
        .create_window(WindowConfig {
            title: "VSync Inherit Popup".to_string(),
            width: 200,
            height: 100,
            flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
            parent: Some(WindowId::PRIMARY),
            anchor: Some(Rect::new(20.0, 20.0, 80.0, 24.0)),
            ..Default::default()
        })
        .expect("create anchored popup");

    assert!(
        !app.vsync(WindowId::PRIMARY).unwrap(),
        "PRIMARY vsync must remain disabled after popup creation"
    );
    assert!(
        !app.vsync(popup_id).unwrap(),
        "new Wayland popup must inherit disabled vsync policy"
    );
    assert!(
        !app.window(popup_id).vsync().unwrap(),
        "Window::vsync() must match PlatformApp::vsync()"
    );
    assert!(
        !app.testing().wayland_emulate_vsync_active().unwrap(),
        "Wayland emulate_vsync must remain false after popup creation"
    );

    // Unthrottled swaps + poll_events() with vsync disabled must complete rapidly.
    app.make_current(WindowId::PRIMARY).unwrap();
    let t_unthrottled = Instant::now();
    for _ in 0..3 {
        app.swap_buffers(WindowId::PRIMARY).unwrap();
        let _ = app.poll_events().unwrap();
    }
    let unthrottled_dur = t_unthrottled.elapsed();
    eprintln!(
        "[wayland_first_poll_and_vsync] 3 unthrottled swaps+polls={:?}",
        unthrottled_dur
    );
    assert!(
        unthrottled_dur.as_millis() < 250,
        "unthrottled swaps+polls took {:?}",
        unthrottled_dur
    );

    // 3. Re-enable vsync via popup_id and verify BOTH PRIMARY and popup_id synchronize to true
    //    and emulate_vsync becomes active.
    app.set_vsync(popup_id, true)
        .expect("enable vsync via popup_id");
    assert!(app.vsync(WindowId::PRIMARY).unwrap());
    assert!(app.vsync(popup_id).unwrap());
    assert!(app.testing().wayland_emulate_vsync_active().unwrap());

    // Exercise enabled vsync pacing after an unsuspended swap.
    app.make_current(WindowId::PRIMARY).unwrap();
    app.swap_buffers(WindowId::PRIMARY).unwrap();
    let t_paced = Instant::now();
    let _ = app.poll_events().unwrap();
    let paced_dur = t_paced.elapsed();
    eprintln!(
        "[wayland_first_poll_and_vsync] enabled-vsync swap+poll={:?}",
        paced_dur
    );
    assert!(
        paced_dur.as_millis() < 250,
        "enabled-vsync swap+poll exceeded 250 ms fallback bound: {:?}",
        paced_dur
    );
    assert!(
        !app.testing()
            .wayland_is_frame_wait_pending(WindowId::PRIMARY)
            .unwrap(),
        "pending_frame_wait should be cleared after poll_events()"
    );

    // 4. Simulated suspended-secondary swap while unsuspended PRIMARY remains idle must NOT stall.
    app.testing()
        .wayland_set_window_suspended(popup_id, true)
        .expect("mark popup suspended");
    app.make_current(popup_id).unwrap();
    app.swap_buffers(popup_id).unwrap();
    let t_susp = Instant::now();
    let _ = app.poll_events().unwrap();
    let susp_dur = t_susp.elapsed();
    eprintln!(
        "[wayland_first_poll_and_vsync] suspended-secondary swap poll={:?}",
        susp_dur
    );
    assert!(
        susp_dur.as_millis() < 50,
        "suspended-secondary swap stalled poll_events() for {:?}",
        susp_dur
    );
    app.testing()
        .wayland_set_window_suspended(popup_id, false)
        .expect("unmark popup suspended");

    // 5. Per-surface generation isolation test:
    //    Delivering an earlier startup callback (gen = base + 1) AFTER arming a caller's
    //    wait (target_gen = base + 2), or delivering an unrelated surface's callback (popup_id),
    //    must leave PRIMARY's wait pending until PRIMARY's own target_gen completes.
    let base_gen = app
        .testing()
        .wayland_completed_frame_gen(WindowId::PRIMARY)
        .unwrap();
    let earlier_startup_gen = base_gen + 1;
    let caller_target_gen = base_gen + 2;

    app.testing()
        .wayland_arm_frame_wait(WindowId::PRIMARY, caller_target_gen)
        .unwrap();
    assert!(
        app.testing()
            .wayland_is_frame_wait_pending(WindowId::PRIMARY)
            .unwrap(),
        "PRIMARY wait must be pending immediately after arming target_gen"
    );

    // Earlier startup callback arrives after caller armed target_gen.
    app.testing()
        .wayland_deliver_frame_gen(WindowId::PRIMARY, earlier_startup_gen)
        .unwrap();
    assert!(
        app.testing()
            .wayland_is_frame_wait_pending(WindowId::PRIMARY)
            .unwrap(),
        "earlier generation callback ({earlier_startup_gen}) must NOT satisfy target_gen ({caller_target_gen})"
    );

    // Unrelated surface (popup_id) completes a higher generation callback.
    app.testing()
        .wayland_deliver_frame_gen(popup_id, caller_target_gen + 10)
        .unwrap();
    assert!(
        app.testing()
            .wayland_is_frame_wait_pending(WindowId::PRIMARY)
            .unwrap(),
        "unrelated surface callback must NOT satisfy PRIMARY's pending wait"
    );

    // Caller's own target_gen completes on PRIMARY.
    app.testing()
        .wayland_deliver_frame_gen(WindowId::PRIMARY, caller_target_gen)
        .unwrap();
    assert!(
        !app.testing()
            .wayland_is_frame_wait_pending(WindowId::PRIMARY)
            .unwrap(),
        "PRIMARY's own target_gen ({caller_target_gen}) must satisfy the wait"
    );

    // Cleanly drain & clear pending_frame_wait in poll_events().
    let t_done = Instant::now();
    let _ = app.poll_events().unwrap();
    assert!(t_done.elapsed().as_millis() < 50);

    app.destroy_window(popup_id).expect("destroy popup");
}
