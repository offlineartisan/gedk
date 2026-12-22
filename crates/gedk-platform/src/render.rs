//! Unified renderer traits and shared value types for [`crate::scene::Scene`] backends.
//!
//! This module is part of the MIT-licensed `gedk-platform` crate and defines the stable seam
//! between `gedk` / `gedk-platform` and any rendering engine—whether the official unified
//! `gedk-renderer` (OpenGL/GLES pull, Metal pull, and CPU software rasterizer) or a custom
//! third-party renderer implementing [`ImageStore`], [`SceneRenderer`], and/or [`WindowRenderer`].

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::app::{AppHandleState, PlatformApp};
use crate::error::Result;
use crate::scene::{ImageId, Scene, SpriteId};
use crate::text::TextEngine;
use crate::types::{Backend, WindowId};

/// Identifies which concrete rendering backend produced a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RenderBackendKind {
    /// Hardware-accelerated OpenGL 3.3 Core / OpenGL ES 3.0 backend.
    OpenGl,
    /// Hardware-accelerated Apple Metal backend (macOS / iOS).
    Metal,
    /// Pure-Rust CPU software rasterizer.
    Software,
    /// External / third-party renderer implementation.
    Custom(&'static str),
}

/// Strategy for selecting a rendering backend when multiple backends are available.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RenderMode {
    /// Prefer hardware GPU rendering and fall back to CPU software rasterization when no
    /// compatible GPU context is available.
    #[default]
    Auto,
    /// Require hardware GPU rendering (OpenGL/GLES or Metal); return an error if unavailable.
    Gpu,
    /// Use pure-Rust CPU software rasterization without creating a GPU context.
    Software,
}

/// Row order requested by a CPU pixel consumer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PixelOrigin {
    #[default]
    TopLeft,
    BottomLeft,
}

/// Owned pixel payload for zero-copy dirty sub-rectangle uploads into a GPU RGBA8 image.
#[derive(Debug, Clone)]
pub enum PendingRegionPixels {
    /// Tightly packed `width * height * 4` RGBA8 bytes uploaded directly without copying.
    Rgba8(Vec<u8>),
    /// Tightly packed `width * height` A8 alpha bytes expanded on upload as `[255, 255, 255, alpha]`.
    Alpha8(Vec<u8>),
}

/// Unified per-frame rendering telemetry returned by GPU and CPU scene renderers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameRenderStats {
    /// GPU draw calls issued (0 for pure CPU software rendering).
    pub draw_calls: usize,
    /// GPU primitive/vertex bytes streamed this frame (0 for pure CPU software rendering).
    pub instance_bytes: usize,
    /// Texture/atlas/curve bytes uploaded to the GPU this frame.
    pub texture_upload_bytes: usize,
    /// Software rasterizer counters (populated when rendered on CPU; zeroed on GPU).
    pub software: Option<SoftwareRenderStats>,
}

/// Per-frame CPU rasterization counters for debugging and performance visibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SoftwareRenderStats {
    pub quads: u32,
    pub shadows: u32,
    pub underlines: u32,
    pub glyphs: u32,
    pub glyph_cache_hits: u32,
    pub glyph_cache_misses: u32,
    pub images: u32,
    pub paths: u32,
    pub path_tiles: u32,
    pub skipped_primitives: u32,
    pub pixels_written: u64,
}

/// Completed per-frame GPU execution and submission metrics drained from offscreen GPU renderers.
#[derive(Debug, Copy, Clone, Default)]
pub struct CompletedGpuFrameStats {
    /// Hardware GPU elapsed execution time from `GL_TIME_ELAPSED_EXT`, spanning target clear,
    /// atlas allocation/dirty-region uploads, curve texture uploads, and all draw calls.
    /// `None` when hardware timer queries are unavailable or `GL_GPU_DISJOINT_EXT` occurred.
    pub gpu_time: Option<Duration>,
    /// CPU wall-clock completion latency measured across the pass + `glFinish()` when synchronous
    /// `finish_gpu` mode is active, reported separately from hardware `gpu_time`.
    pub cpu_completion_time: Option<Duration>,
    /// Draw call count, instance bytes, and texture upload bytes.
    pub render: FrameRenderStats,
}

/// Supported Linux `fbdev` pixel layouts for direct CPU scanout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FbPixelFormat {
    Bgra32,
    Rgba32,
    Rgb565,
}

/// Framebuffer geometry queried from `FBIOGET_VSCREENINFO` / `FBIOGET_FSCREENINFO`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FbInfo {
    pub width: u32,
    pub height: u32,
    pub line_length: usize,
    pub bits_per_pixel: u32,
    pub format: FbPixelFormat,
}

/// Lightweight handle allowing an external [`WindowRenderer`] to safely check whether its owning
/// [`PlatformApp`] is still alive (and bind a cleanup GL context on `Drop`) without holding a
/// reference to `PlatformApp`.
#[derive(Clone)]
pub struct PlatformLifecycleGuard {
    state: Rc<RefCell<AppHandleState>>,
}

impl PlatformLifecycleGuard {
    pub(crate) fn new(state: Rc<RefCell<AppHandleState>>) -> Self {
        Self { state }
    }

    /// Returns whether the associated [`PlatformApp`] has not yet shut down.
    pub fn is_alive(&self) -> bool {
        self.state.borrow().alive
    }

    /// Active windowing backend of the associated [`PlatformApp`].
    pub fn active_backend(&self) -> Backend {
        self.state.borrow().active_backend
    }

    /// On platforms without `gl_linux::Binding`, attempts to make any valid GL context current so
    /// a renderer's `Drop` implementation can safely delete GL objects.
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    pub fn make_any_current(&self) -> bool {
        self.state.borrow().make_any_current()
    }
}

/// Unified RGBA8 image resource registry implemented by every renderer backend (windowed GPU,
/// offscreen GPU, CPU software rasterizer, unified auto renderer, and custom third-party
/// renderers).
pub trait ImageStore {
    /// Registers an RGBA8 image backed by a shared `Arc<[u8]>` under caller-chosen `id`.
    fn register_rgba_image_arc_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()>;

    /// Updates an existing registered RGBA8 image backed by a shared `Arc<[u8]>`.
    fn update_rgba_image_arc(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()>;

    /// Returns whether an RGBA8 image is currently registered under `id`.
    fn has_rgba_image(&self, id: ImageId) -> bool;

    /// Releases any CPU/GPU resources associated with `id`.
    fn unregister_rgba_image(&mut self, id: ImageId);

    /// Registers an RGBA8 image by copying `rgba` into an `Arc<[u8]>`.
    fn register_rgba_image_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<()> {
        self.register_rgba_image_arc_with_id(id, width, height, Arc::from(rgba))
    }

    /// Updates an existing RGBA8 image by copying `rgba` into an `Arc<[u8]>`.
    fn update_rgba_image(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<()> {
        self.update_rgba_image_arc(id, width, height, Arc::from(rgba))
    }
}

/// Unified offscreen / pixel-buffer [`Scene`] renderer contract.
///
/// Implemented by GPU offscreen renderers (`OffscreenGlRenderer`), CPU rasterizers
/// (`SoftwareRasterizer`), the unified auto-selecting renderer (`OffscreenRenderer`), and any
/// custom third-party renderer plugged into `gedk::SceneRunner`.
pub trait SceneRenderer: ImageStore {
    /// Reports which concrete backend will execute rendering.
    fn backend_kind(&self) -> RenderBackendKind;

    /// Renders `scene` at physical pixel dimensions `size = (width, height)` and `scale` into
    /// tightly packed premultiplied BGRA8 (`size.0 * size.1 * 4` bytes) with row order `origin`.
    #[allow(clippy::too_many_arguments)]
    fn render_scene_to_bgra(
        &mut self,
        scene: &Scene,
        text_engine: &TextEngine,
        size: (u32, u32),
        scale: f32,
        clear: [f32; 4],
        origin: PixelOrigin,
        out_bgra: &mut Vec<u8>,
    ) -> Result<FrameRenderStats>;

    /// Renders `scene` at physical pixel dimensions `size = (width, height)` and `scale` into
    /// tightly packed straight RGBA8 (`size.0 * size.1 * 4` bytes) with row order `origin`.
    #[allow(clippy::too_many_arguments)]
    fn render_scene_to_rgba(
        &mut self,
        scene: &Scene,
        text_engine: &TextEngine,
        size: (u32, u32),
        scale: f32,
        clear: [f32; 4],
        origin: PixelOrigin,
        out_rgba: &mut Vec<u8>,
    ) -> Result<FrameRenderStats> {
        let mut bgra = Vec::new();
        let stats = self.render_scene_to_bgra(
            scene,
            text_engine,
            size,
            scale,
            clear,
            origin,
            &mut bgra,
        )?;
        let rgba = bgra_premul_to_rgba_straight(&bgra);
        out_rgba.clear();
        out_rgba.extend_from_slice(&rgba);
        Ok(stats)
    }
}

/// Unified live-window [`Scene`] renderer contract.
///
/// Implemented by `gedk_renderer::Renderer2D` and any custom third-party renderer plugged into
/// `gedk::run_with_renderer` or `gedk::Window::render_to_renderer`.
pub trait WindowRenderer: ImageStore {
    /// Reports which concrete backend is currently presenting frames.
    fn backend_kind(&self) -> RenderBackendKind;

    /// Marks graphics resources lost (for example after Android/iOS surface teardown).
    fn notify_context_lost(&mut self);

    /// Returns whether graphics resources are currently lost pending recreation.
    fn is_context_lost(&self) -> bool;

    /// Recreates graphics resources after [`Self::notify_context_lost`].
    fn recreate_graphics_resources(
        &mut self,
        app: &mut PlatformApp,
        window_id: WindowId,
    ) -> Result<()>;

    /// Registers a monochrome alpha-mask sprite and returns its [`SpriteId`].
    fn register_monochrome_sprite(
        &mut self,
        width: u32,
        height: u32,
        alpha: &[u8],
    ) -> Result<SpriteId>;

    /// Unregisters a monochrome sprite previously created with [`Self::register_monochrome_sprite`].
    fn unregister_monochrome_sprite(&mut self, id: SpriteId);

    /// Renders `scene` to `window_id` and presents/swaps buffers.
    fn render_window_scene(
        &mut self,
        app: &mut PlatformApp,
        window_id: WindowId,
        scene: &Scene,
        clear_rgba: [f32; 4],
    ) -> Result<FrameRenderStats>;

    /// Renders `scene` to `window_id`, reads back top-down straight RGBA8 pixels, and swaps.
    fn render_window_scene_and_readback(
        &mut self,
        app: &mut PlatformApp,
        window_id: WindowId,
        scene: &Scene,
        clear_rgba: [f32; 4],
    ) -> Result<Vec<u8>>;
}

/// Converts premultiplied BGRA8 pixels to straight RGBA8 (e.g. for PNG encoding or host consumers).
pub fn bgra_premul_to_rgba_straight(bgra: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; bgra.len()];
    for (src, dst) in bgra.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        let a = src[3];
        if a == 0 {
            dst.copy_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        } else {
            let af = f32::from(a) / 255.0;
            dst[0] = (f32::from(src[2]) / af).round().clamp(0.0, 255.0) as u8;
            dst[1] = (f32::from(src[1]) / af).round().clamp(0.0, 255.0) as u8;
            dst[2] = (f32::from(src[0]) / af).round().clamp(0.0, 255.0) as u8;
            dst[3] = a;
        }
    }
    out
}
