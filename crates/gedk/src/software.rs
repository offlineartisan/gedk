//! CPU-only retained UI runner with zero Wayland, X11, D-Bus, EGL, or OpenGL dependencies.
//!
//! Intended for minimal embedded Linux targets (such as Nerves) where the UI runs as a
//! supervised OS process (for example, an Erlang Port) and presents frames to `/dev/fb0`
//! or over a framed stdio/IPC protocol.

use std::time::{Duration, Instant};

use crate::{App, Entity, Render, Size, Window, px};
use gedk_platform::{
    PlatformError, PlatformEvent, Result, SoftwareRenderStats, TextEngine, WindowId,
};
use gedk_renderer::SoftwareRasterizer;

/// CPU timings and primitive counters for the last [`SoftwareRunner::frame`] call.
#[derive(Clone, Copy, Debug, Default)]
pub struct SoftwareFrameStats {
    pub preparation: Duration,
    pub raster: Duration,
    pub redrawn: bool,
    pub render: SoftwareRenderStats,
}

/// Independent retained UI view rasterized purely on CPU into premultiplied BGRA8 (top-left).
pub struct SoftwareRunner<V: Render + 'static> {
    pub app: App,
    pub window: Window,
    pub root: Entity<V>,
    pub rasterizer: SoftwareRasterizer,
    pixels: Vec<u8>,
    size: (u32, u32),
    clear: Option<[f32; 4]>,
    rendered: bool,
}

impl<V: Render + 'static> SoftwareRunner<V> {
    /// Creates a software-rendered UI view with an independent CPU [`TextEngine`].
    pub fn new(
        size: (u32, u32),
        scale: f32,
        build: impl FnOnce(&mut App) -> Entity<V>,
    ) -> Result<Self> {
        validate(size, scale)?;
        let mut app = App::new();
        app.attach_text_engine(TextEngine::independent(), None);
        let root = build(&mut app);
        let window = Window::new(
            WindowId::PRIMARY,
            Size::new(px(size.0 as f32 / scale), px(size.1 as f32 / scale)),
            scale,
        );
        Ok(Self {
            app,
            window,
            root,
            rasterizer: SoftwareRasterizer::new(),
            pixels: Vec::new(),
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

    #[cfg(feature = "bundled-fonts")]
    pub fn load_bundled_fonts(&mut self) -> Result<crate::BundledFontIds> {
        let ids = self.app.load_bundled_fonts()?;
        self.window.mark_dirty();
        Ok(ids)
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

    pub fn event(&mut self, event: &PlatformEvent) {
        self.window.handle_platform_event(event, &mut self.app);
    }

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

    pub fn scale(&self) -> f32 {
        self.window.scale_factor()
    }

    /// Pumps tasks/animations and rasterizes only when the scene or clear color changed.
    pub fn frame(&mut self, clear: [f32; 4]) -> Result<SoftwareFrameStats> {
        let start = Instant::now();
        self.app.drain_foreground_tasks();
        self.window.tick_animation_clock();
        let changed = self.window.draw_if_needed(&self.root, &mut self.app);
        let mut stats = SoftwareFrameStats {
            preparation: start.elapsed(),
            ..Default::default()
        };
        if changed || !self.rendered || self.clear != Some(clear) {
            self.rendered = false;
            let start = Instant::now();
            self.window
                .upload_pending_images_software(&mut self.rasterizer)?;
            stats.render = self.rasterizer.render_scene_to_bgra(
                self.window.scene(),
                self.app.text_engine().expect("runner text engine"),
                self.size,
                self.window.scale_factor(),
                clear,
                &mut self.pixels,
            )?;
            stats.raster = start.elapsed();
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
            "invalid software size or scale".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::*;

    struct Card {
        toggled: bool,
    }

    impl Render for Card {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let color = if self.toggled { 0x22c55e } else { 0x3b82f6 };
            div().size_full().p(px(8.0)).bg(rgb(0x111827)).child(
                div()
                    .id("btn")
                    .size_full()
                    .rounded(px(6.0))
                    .bg(rgb(color))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(white())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggled = !this.toggled;
                        cx.notify();
                    }))
                    .child("OK"),
            )
        }
    }

    #[test]
    fn software_runner_handles_retained_frames_click_and_resize() {
        let mut runner = SoftwareRunner::new((120, 60), 1.0, |app| {
            app.new_entity(|_| Card { toggled: false })
        })
        .expect("runner");
        #[cfg(feature = "bundled-fonts")]
        runner.load_bundled_fonts().expect("bundled fonts");

        let s1 = runner.frame([0.0, 0.0, 0.0, 1.0]).expect("frame 1");
        assert!(s1.redrawn);
        assert!(s1.render.quads >= 2);
        #[cfg(feature = "bundled-fonts")]
        assert!(s1.render.glyphs >= 2);

        // Unchanged frame skips rasterization completely.
        let s2 = runner.frame([0.0, 0.0, 0.0, 1.0]).expect("frame 2");
        assert!(!s2.redrawn);

        // Click button center toggles color from blue to green.
        let before = runner.pixels()
            [((15 * 120 + 20) * 4) as usize..((15 * 120 + 20) * 4) as usize + 4]
            .to_vec();
        runner.event(&PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: gedk_platform::POINTER_BUTTON_LEFT,
            pressed: true,
            x: 60.0,
            y: 30.0,
            modifiers: gedk_platform::Modifiers::default(),
        });
        runner.event(&PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: gedk_platform::POINTER_BUTTON_LEFT,
            pressed: false,
            x: 60.0,
            y: 30.0,
            modifiers: gedk_platform::Modifiers::default(),
        });
        let s3 = runner.frame([0.0, 0.0, 0.0, 1.0]).expect("frame 3");
        assert!(s3.redrawn);
        let after = runner.pixels()
            [((15 * 120 + 20) * 4) as usize..((15 * 120 + 20) * 4) as usize + 4]
            .to_vec();
        assert_ne!(before, after);

        // Resize rejects bad dimensions.
        assert!(runner.resize((0, 60), 1.0).is_err());
        assert!(runner.resize((120, 60), f32::NAN).is_err());
        runner.resize((160, 80), 1.0).expect("resize");
        assert!(runner.frame([0.0, 0.0, 0.0, 1.0]).expect("frame 4").redrawn);
        assert_eq!(runner.pixels().len(), 160 * 80 * 4);
    }
}
