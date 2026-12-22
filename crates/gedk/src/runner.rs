//! Unified, backend-agnostic retained UI offscreen runner.
//!
//! [`SceneRunner`] drives a `gedk` view against **any** [`SceneRenderer`] implementation—whether
//! [`gedk_renderer::OffscreenRenderer`] (auto GPU / CPU software), [`gedk_renderer::OffscreenGlRenderer`],
//! [`gedk_renderer::SoftwareRasterizer`], or a custom third-party renderer—without tying `gedk`
//! to any concrete rendering crate.

use std::time::{Duration, Instant};

use gedk_platform::render::{
    FrameRenderStats, PixelOrigin, RenderBackendKind, SceneRenderer, bgra_premul_to_rgba_straight,
};
use gedk_platform::{PlatformError, PlatformEvent, Result, TextEngine, WindowId};

use crate::{App, Entity, Render, Size, Window, px};

/// CPU/GPU timings and rendering counters for the last [`SceneRunner::frame`] call.
#[derive(Clone, Copy, Debug, Default)]
pub struct SceneFrameStats {
    pub preparation: Duration,
    /// Submission / rasterization and pixel readback duration.
    pub render_readback: Duration,
    pub redrawn: bool,
    pub render: FrameRenderStats,
}

/// Unified retained UI offscreen runner parameterized over any [`SceneRenderer`].
///
/// Produces premultiplied BGRA8 pixels in [`PixelOrigin::TopLeft`] order by default (configurable
/// via [`Self::set_pixel_origin`]), and retains the last rendered frame when nothing changed.
pub struct SceneRunner<V: Render + 'static, R: SceneRenderer> {
    pub app: App,
    pub window: Window,
    pub root: Entity<V>,
    pub renderer: R,
    pixels: Vec<u8>,
    origin: PixelOrigin,
    size: (u32, u32),
    clear: Option<[f32; 4]>,
    rendered: bool,
}

impl<V: Render + 'static, R: SceneRenderer> SceneRunner<V, R> {
    /// Creates a runner backed by caller-supplied `renderer` and an independent [`TextEngine`].
    pub fn new(
        size: (u32, u32),
        scale: f32,
        mut renderer: R,
        build: impl FnOnce(&mut App, &mut R) -> Entity<V>,
    ) -> Result<Self> {
        validate(size, scale)?;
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

    /// Reports which rendering backend is executing frames for this runner.
    pub fn backend_kind(&self) -> RenderBackendKind {
        self.renderer.backend_kind()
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

    pub fn set_pixel_origin(&mut self, origin: PixelOrigin) {
        if self.origin != origin {
            self.origin = origin;
            self.rendered = false;
        }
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

    /// Premultiplied BGRA8 pixels from the last [`Self::frame`] call.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Converts the last rendered premultiplied BGRA8 frame to straight RGBA8.
    pub fn rgba_pixels(&self) -> Vec<u8> {
        bgra_premul_to_rgba_straight(&self.pixels)
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn scale(&self) -> f32 {
        self.window.scale_factor()
    }

    /// Pumps cooperative tasks and animations; retains pixels without re-rendering when unchanged.
    pub fn frame(&mut self, clear: [f32; 4]) -> Result<SceneFrameStats> {
        if clear.iter().any(|v| !v.is_finite()) {
            return Err(PlatformError::InvalidArgument(
                "invalid clear color".into(),
            ));
        }
        let start = Instant::now();
        self.app.drain_foreground_tasks();
        self.window.tick_animation_clock();
        let changed = self.window.draw_if_needed(&self.root, &mut self.app);
        let mut stats = SceneFrameStats {
            preparation: start.elapsed(),
            ..Default::default()
        };
        if changed || !self.rendered || self.clear != Some(clear) {
            self.rendered = false;
            let start = Instant::now();
            self.window.upload_pending_images(&mut self.renderer)?;
            stats.render = self.renderer.render_scene_to_bgra(
                self.window.scene(),
                self.app.text_engine().expect("runner text engine"),
                self.size,
                self.window.scale_factor(),
                clear,
                self.origin,
                &mut self.pixels,
            )?;
            stats.render_readback = start.elapsed();
            stats.redrawn = true;
            self.rendered = true;
            self.clear = Some(clear);
        }
        Ok(stats)
    }
}

#[cfg(any(feature = "renderer-gpu", feature = "renderer-software"))]
impl<V: Render + 'static> SceneRunner<V, gedk_renderer::OffscreenRenderer> {
    /// Creates a unified offscreen runner using [`gedk_platform::render::RenderMode::Auto`]
    /// (hardware GPU pull renderer with automatic CPU software fallback).
    pub fn new_auto(
        size: (u32, u32),
        scale: f32,
        build: impl FnOnce(&mut App, &mut gedk_renderer::OffscreenRenderer) -> Entity<V>,
    ) -> Result<Self> {
        Self::new_unified(size, scale, gedk_platform::render::RenderMode::Auto, build)
    }

    /// Creates a unified offscreen runner using an explicit [`gedk_platform::render::RenderMode`]
    /// (`Auto`, `Gpu`, or `Software`).
    pub fn new_unified(
        size: (u32, u32),
        scale: f32,
        mode: gedk_platform::render::RenderMode,
        build: impl FnOnce(&mut App, &mut gedk_renderer::OffscreenRenderer) -> Entity<V>,
    ) -> Result<Self> {
        let renderer = gedk_renderer::OffscreenRenderer::with_mode(mode)?;
        Self::new(size, scale, renderer, build)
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
