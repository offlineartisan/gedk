#![cfg(target_os = "linux")]

use std::time::Instant;

use gedk_platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, Rect, WindowId,
};
use gedk_renderer::Renderer2D;

#[test]
fn wayland_dmabuf_present_and_resize_zero_copy() {
    if std::env::var("WAYLAND_DISPLAY")
        .unwrap_or_default()
        .is_empty()
    {
        eprintln!("skipping Wayland DMA-BUF present test: WAYLAND_DISPLAY is unset");
        return;
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Wayland,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Wayland DMA-BUF Zero-Copy".to_string(),
        width: 820,
        height: 490,
        resizable: true,
        ..Default::default()
    })
    .expect("Wayland PlatformApp init");

    assert_eq!(app.active_backend(), Backend::Wayland);
    app.set_vsync(WindowId::PRIMARY, false)
        .expect("disable vsync");

    let mut renderer = Renderer2D::new(&app).expect("Renderer2D init");

    // Warm up triple-buffered slots.
    for i in 0..4 {
        let mut frame = renderer
            .frame(&mut app, WindowId::PRIMARY, [0.1, 0.2, 0.3, 1.0])
            .expect("begin warmup frame");
        frame.draw_rect(
            Rect::new(10.0 + (i as f32) * 8.0, 10.0, 120.0, 80.0),
            [0.9, 0.3, 0.2, 1.0],
        );
        frame.finish().expect("finish warmup frame");
        let _ = app.poll_events().expect("poll warmup");
    }

    let dmabuf_active = app
        .testing()
        .wayland_dmabuf_active()
        .expect("query dmabuf state");
    eprintln!("[wayland_dmabuf_present] dmabuf_active={dmabuf_active}");

    // Steady-state 60-frame timing.
    let t0 = Instant::now();
    for i in 0..60 {
        let mut frame = renderer
            .frame(&mut app, WindowId::PRIMARY, [0.05, 0.06, 0.08, 1.0])
            .expect("begin frame");
        frame.draw_rect(
            Rect::new(20.0 + ((i % 30) as f32) * 4.0, 20.0, 200.0, 120.0),
            [0.2, 0.8, 0.4, 1.0],
        );
        frame.finish().expect("finish frame");
        let _ = app.poll_events().expect("poll events");
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let per_frame_ms = elapsed_ms / 60.0;
    eprintln!(
        "[wayland_dmabuf_present] 60 frames total={elapsed_ms:.3} ms ({per_frame_ms:.3} ms/f)"
    );

    // Exercise resize teardown and re-creation of cached DMA-BUF buffers.
    let _ = app.set_window_size(WindowId::PRIMARY, 640, 360);
    for _ in 0..4 {
        let frame = renderer
            .frame(&mut app, WindowId::PRIMARY, [0.1, 0.1, 0.2, 1.0])
            .expect("begin resized frame");
        frame.finish().expect("finish resized frame");
        let _ = app.poll_events().expect("poll resized");
    }

    // If EGL DMA-BUF export is available on this host, Wayland must use it rather than SHM.
    if gedk_platform::gl_linux::Context::create()
        .and_then(|ctx| gedk_platform::gl_linux::Framebuffer::new(&ctx, 64, 64))
        .and_then(|fb| fb.export_dmabuf())
        .is_ok()
    {
        assert!(
            dmabuf_active,
            "expected Wayland zero-copy DMA-BUF presentation when EGL DMA-BUF export is available"
        );
    }
}
