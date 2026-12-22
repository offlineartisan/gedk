//! The steps that the live window tests of each OS share.

#![allow(dead_code)]

use gedk_platform::{
    PlatformApp, Rect, Result, WindowConfig, WindowId, WindowMetrics,
};
use gedk_renderer::{Frame, Renderer2D};

/// Reads the metrics of a live window in one call and holds that each is real.
pub fn live_metrics(app: &PlatformApp, id: WindowId, what: &str) -> WindowMetrics {
    let metrics = app
        .window_metrics(id)
        .unwrap_or_else(|e| panic!("{what} window_metrics: {e}"));
    let (pw, ph) = metrics.physical_size;
    let (lw, lh) = metrics.logical_size;
    assert!(pw > 0 && ph > 0, "{what}: expected positive physical size");
    assert!(lw > 0 && lh > 0, "{what}: expected positive logical size");
    assert!(
        metrics.scale_factor > 0.0 && metrics.scale_factor.is_finite(),
        "{what}: expected a positive finite scale, got {}",
        metrics.scale_factor
    );
    metrics
}

/// Opens a window beside the primary one and holds its metrics.
pub fn open_window(app: &mut PlatformApp, what: &str, config: WindowConfig) -> WindowId {
    let id = app
        .create_window(config)
        .unwrap_or_else(|e| panic!("create {what}: {e}"));
    assert_ne!(id, WindowId::PRIMARY);
    live_metrics(app, id, what);
    id
}

/// Opens a window, holds its metrics, and destroys it.
pub fn open_and_close(app: &mut PlatformApp, what: &str, config: WindowConfig) {
    let id = open_window(app, what, config);
    app.destroy_window(id)
        .unwrap_or_else(|e| panic!("destroy {what}: {e}"));
}

/// Turns the IME on for the primary window, reports a caret rectangle, and turns it off.
pub fn exercise_ime(app: &mut PlatformApp) {
    app.set_ime_active(WindowId::PRIMARY, true)
        .expect("set_ime_active(true)");
    app.set_ime_rect(WindowId::PRIMARY, Rect::new(40.0, 60.0, 2.0, 20.0))
        .expect("set_ime_rect");
    app.set_ime_active(WindowId::PRIMARY, false)
        .expect("set_ime_active(false)");
}

/// Draws one frame into a window and reads it back. It holds the size of the readback and
/// that the drawing changed a pixel. The error is the error of beginning the frame.
pub fn draw_and_read_back(
    renderer: &mut Renderer2D,
    app: &mut PlatformApp,
    id: WindowId,
    clear: [f32; 4],
    what: &str,
    draw: impl FnOnce(&mut Frame<'_>),
) -> Result<()> {
    let mut frame = renderer.frame(app, id, clear)?;
    let (pw, ph) = frame.metrics().physical_size;
    draw(&mut frame);
    let rgba = frame
        .finish_and_readback()
        .unwrap_or_else(|e| panic!("finish_and_readback {what}: {e}"));
    assert_eq!(rgba.len(), pw as usize * ph as usize * 4);
    let first = &rgba[0..4];
    assert!(
        rgba.as_chunks::<4>().0.iter().any(|px| px != first),
        "{what}: framebuffer must be non-blank with drawn geometry"
    );
    Ok(())
}
