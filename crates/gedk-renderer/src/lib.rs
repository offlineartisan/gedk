//! Unified rendering engine for [`gedk-platform`](gedk_platform).
//!
//! Brings every `gedk` rendering backend under one crate and one set of MIT traits
//! (`gedk_platform::render::{ImageStore, SceneRenderer, WindowRenderer}`):
//!
//! - **OpenGL 3.3 Core / GLES 3.0 Pull Renderer** (`gpu` feature) — C11 pull-based uber-shader,
//!   GL 4.3 3-pass compute frustum culling + indirect draw, Slug curve-tile path rendering, SIMD
//!   quad/glyph packers, and retained scroll replay.
//! - **Apple Metal Pull Renderer** (`gpu` feature, macOS/iOS) — `CAMetalLayer` + `MTLBuffer` pull
//!   pipeline sharing the exact C11 ABI layout.
//! - **Windowed Renderer ([`Renderer2D`] / [`Frame`])** (`gpu` feature) — live OS window rendering
//!   supporting Metal pull, OpenGL/GLES pull, and immediate-mode 2D primitives.
//! - **Offscreen GPU Renderer ([`OffscreenGlRenderer`])** (`gpu` feature) — independent FBO
//!   rendering, GPU timer queries, and Linux DMA-BUF / SHM frame export.
//! - **CPU Software Rasterizer ([`SoftwareRasterizer`])** (`software` feature) — pure-Rust
//!   zero-GPU rasterizer and Linux `fbdev` scanout sink.
//! - **Unified Offscreen Facade ([`OffscreenRenderer`])** — transparent GPU / CPU dispatch via
//!   [`RenderMode::Auto`], [`RenderMode::Gpu`], or [`RenderMode::Software`].

#[cfg(feature = "gpu")]
mod glyph_atlas;
#[cfg(all(
    feature = "gpu",
    any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "windows",
        target_os = "macos"
    )
))]
pub mod offscreen_gl;
#[cfg(feature = "gpu")]
mod scene_gl;
#[cfg(feature = "software")]
pub mod software;
#[cfg(any(feature = "gpu", feature = "software"))]
pub mod unified;
#[cfg(feature = "gpu")]
pub mod windowed;

pub use gedk_platform::render::{
    CompletedGpuFrameStats, FbInfo, FbPixelFormat, FrameRenderStats, ImageStore,
    PendingRegionPixels, PixelOrigin, RenderBackendKind, RenderMode, SceneRenderer,
    SoftwareRenderStats, WindowRenderer, bgra_premul_to_rgba_straight,
};

#[cfg(all(
    feature = "gpu",
    any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "windows",
        target_os = "macos"
    )
))]
pub use offscreen_gl::OffscreenGlRenderer;
#[cfg(feature = "gpu")]
pub use scene_gl::metal_pull;
#[cfg(feature = "gpu")]
pub use scene_gl::metal_pull::{OKIT_METAL_SHADER_SOURCE, verify_metal_abi_layout};
#[cfg(feature = "gpu")]
pub use scene_gl::SceneStream;
#[cfg(all(feature = "software", target_os = "linux"))]
pub use software::FbdevSink;
#[cfg(feature = "software")]
pub use software::{SoftwareRasterizer, pack_bgra_to_fbdev};
#[cfg(any(feature = "gpu", feature = "software"))]
pub use unified::OffscreenRenderer;
#[cfg(feature = "gpu")]
pub use windowed::{Frame, Renderer2D};
