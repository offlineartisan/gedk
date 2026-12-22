//! Host-driven retained UI rendering without a native window or process-global PlatformApp.
//!
//! The host owns scheduling, event capture, focus, clipboard/IME and accessibility integration.
//! Keep each runner on its creating thread. Multiple runners may coexist and be recreated.
use std::time::{Duration, Instant};

use crate::{App, Entity, Render, Size, Window, px};
use gedk_platform::{
    FrameRenderStats, PixelOrigin, PlatformError, PlatformEvent, Result, TextEngine, WindowId,
};
use gedk_renderer::OffscreenGlRenderer;

/// CPU timings for the last host tick. GPU execution and upload into the host are separate costs.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    pub preparation: Duration,
    /// Submission and synchronous pixel readback, including requested origin/format conversion.
    pub render_readback: Duration,
    pub redrawn: bool,
    pub render: FrameRenderStats,
}

/// An independent UI view with selectable-origin premultiplied BGRA8 output (top-left by default).
/// The toolkit dispatches ordinary logical-coordinate PlatformEvents supplied by the host.
/// The host can read/update root state through `app` and `root`; updates must notify the app.
pub struct OffscreenRunner<V: Render + 'static> {
    pub app: App,
    pub window: Window,
    pub root: Entity<V>,
    pub renderer: OffscreenGlRenderer,
    pixels: Vec<u8>,
    origin: PixelOrigin,
    size: (u32, u32),
    clear: Option<[f32; 4]>,
    rendered: bool,
}
impl<V: Render + 'static> OffscreenRunner<V> {
    /// Creates a renderer and independent text engine. Load a licensed font before drawing text.
    /// `size` is physical pixels; input and UI layout use logical pixels (`size / scale`).
    pub fn new(
        size: (u32, u32),
        scale: f32,
        build: impl FnOnce(&mut App, &mut OffscreenGlRenderer) -> Entity<V>,
    ) -> Result<Self> {
        validate(size, scale)?;
        let mut renderer = OffscreenGlRenderer::new()?;
        let mut app = App::new();
        app.attach_text_engine(TextEngine::independent(), None);
        let root = build(&mut app, &mut renderer);
        let window = Window::new(
            WindowId::PRIMARY,
            Size::new(px(size.0 as f32 / scale), px(size.1 as f32 / scale)),
            scale,
        );
        Ok(Self {
            app,
            window,
            root,
            renderer,
            pixels: Vec::new(),
            origin: PixelOrigin::TopLeft,
            size,
            clear: None,
            rendered: false,
        })
    }
    pub fn load_font(&mut self, bytes: &[u8]) -> Result<()> {
        let font = self
            .app
            .text_engine_mut()
            .expect("runner text engine")
            .load_font_bytes(bytes)?;
        self.app.set_default_font(font);
        self.window.mark_dirty();
        Ok(())
    }
    pub fn resize(&mut self, size: (u32, u32), scale: f32) -> Result<()> {
        validate(size, scale)?;
        if self.size != size || self.window.scale_factor() != scale {
            self.window.set_viewport_size(
                Size::new(px(size.0 as f32 / scale), px(size.1 as f32 / scale)),
                scale,
            );
            self.size = size;
            self.rendered = false;
        }
        Ok(())
    }
    /// Dispatch in capture order, including both button/key edges and focus loss.
    pub fn event(&mut self, event: &PlatformEvent) {
        self.window.handle_platform_event(event, &mut self.app);
    }
    /// Selects the host's pixel row order. A change invalidates retained readback pixels.
    pub fn set_pixel_origin(&mut self, origin: PixelOrigin) {
        if self.origin != origin {
            self.origin = origin;
            self.rendered = false;
        }
    }
    /// Host scheduling hint. Pending timers/tasks continue polling until completion because
    /// this runner has no native event waker. A completely idle view can stop being cooked.
    pub fn wants_tick(&mut self) -> bool {
        !self.rendered
            || self.window.needs_redraw_for(&self.root, &self.app)
            || self.window.has_pending_animation_frame()
            || self.window.has_pending_image_decodes()
            || self.app.has_pending_foreground_work()
            || self.app.has_pending_async_tasks()
            || self.app.next_timer_deadline().is_some()
    }
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Pump cooperative tasks and animations; retain pixels without GPU work on unchanged frames.
    /// Schedule follow-up ticks while `wants_tick()` is true; host input/state changes must wake it.
    pub fn frame(&mut self, clear: [f32; 4]) -> Result<FrameStats> {
        let start = Instant::now();
        self.app.drain_foreground_tasks();
        self.window.tick_animation_clock();
        let changed = self.window.draw_if_needed(&self.root, &mut self.app);
        let mut stats = FrameStats {
            preparation: start.elapsed(),
            ..Default::default()
        };
        if changed || !self.rendered || self.clear != Some(clear) {
            self.rendered = false; // Retry the scene after any upload or rendering failure.
            let start = Instant::now();
            self.window
                .upload_pending_images_offscreen(&mut self.renderer)?;
            stats.render = self.renderer.render_scene_with_text_to_bgra(
                self.window.scene(),
                self.app.text_engine().expect("runner text engine"),
                self.size,
                self.window.scale_factor(),
                clear,
                &mut self.pixels,
                self.origin,
            )?;
            stats.render_readback = start.elapsed();
            stats.redrawn = true;
            self.rendered = true;
            self.clear = Some(clear);
        }
        Ok(stats)
    }
}
fn validate(size: (u32, u32), scale: f32) -> Result<()> {
    if size.0 == 0
        || size.1 == 0
        || size.0 > i32::MAX as u32
        || size.1 > i32::MAX as u32
        || !scale.is_finite()
        || scale < 0.25
    {
        return Err(PlatformError::InvalidArgument(
            "invalid offscreen size or scale".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::*;
    struct Color;
    impl Render for Color {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().bg(rgb(0xabcdef))
        }
    }
    #[test]
    fn retained_frames_origins_resize_and_recreation() {
        let mut a =
            OffscreenRunner::new((32, 24), 1.0, |app, _| app.new_entity(|_| Color)).unwrap();
        let b = OffscreenRunner::new((16, 16), 1.0, |app, _| app.new_entity(|_| Color)).unwrap();
        assert!(a.wants_tick());
        assert!(a.frame([0.0; 4]).unwrap().redrawn);
        let allocation = a.pixels().as_ptr();
        let pixels = a.pixels().to_vec();
        assert!(!a.wants_tick());
        assert!(!a.frame([0.0; 4]).unwrap().redrawn);
        assert_eq!(a.pixels().as_ptr(), allocation);
        assert_eq!(a.pixels(), pixels);
        a.set_pixel_origin(PixelOrigin::BottomLeft);
        assert!(a.frame([0.0; 4]).unwrap().redrawn);
        a.resize((64, 48), 2.0).unwrap();
        assert!(a.frame([0.0; 4]).unwrap().redrawn);
        assert_eq!(a.pixels().len(), 64 * 48 * 4);
        assert!(a.resize((0, 48), 1.0).is_err());
        assert!(a.resize((64, 48), f32::NAN).is_err());
        drop((a, b));
        assert!(OffscreenRunner::new((16, 16), 1.0, |app, _| app.new_entity(|_| Color)).is_ok());
    }
}
