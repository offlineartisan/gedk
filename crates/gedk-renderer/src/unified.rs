//! Unified offscreen [`Scene`] renderer selecting between hardware GPU (`OffscreenGlRenderer`)
//! and pure-Rust CPU software rasterization (`SoftwareRasterizer`) behind a single type and
//! [`SceneRenderer`] / [`ImageStore`] implementation.

use std::sync::Arc;

use gedk_platform::error::{PlatformError, Result};
use gedk_platform::render::{
    FrameRenderStats, ImageStore, PixelOrigin, RenderBackendKind, RenderMode, SceneRenderer,
};
use gedk_platform::scene::{ImageId, Scene};
use gedk_platform::text::TextEngine;

#[cfg(all(
    feature = "gpu",
    any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "windows",
        target_os = "macos"
    )
))]
use crate::offscreen_gl::OffscreenGlRenderer;
#[cfg(feature = "software")]
use crate::software::SoftwareRasterizer;

enum OffscreenBackend {
    #[cfg(all(
        feature = "gpu",
        any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "windows",
            target_os = "macos"
        )
    ))]
    Gpu(Box<OffscreenGlRenderer>),
    #[cfg(feature = "software")]
    Software(Box<SoftwareRasterizer>),
}

/// Unified offscreen renderer that transparently uses hardware GPU (`OffscreenGlRenderer`) or
/// pure-Rust CPU rasterization (`SoftwareRasterizer`) based on [`RenderMode`].
///
/// With [`RenderMode::Auto`], tries hardware OpenGL/GLES first and falls back automatically to
/// CPU software rasterization on headless or GPU-less hosts (such as embedded Linux / Nerves or
/// minimal CI containers).
pub struct OffscreenRenderer {
    backend: OffscreenBackend,
}

impl OffscreenRenderer {
    /// Creates an offscreen renderer using [`RenderMode::Auto`] (GPU with automatic software
    /// fallback when both features are enabled).
    pub fn new() -> Result<Self> {
        Self::with_mode(RenderMode::Auto)
    }

    /// Creates an offscreen renderer honoring the requested [`RenderMode`].
    pub fn with_mode(mode: RenderMode) -> Result<Self> {
        match mode {
            RenderMode::Auto => {
                #[cfg(all(
                    feature = "gpu",
                    any(
                        target_os = "linux",
                        target_os = "freebsd",
                        target_os = "windows",
                        target_os = "macos"
                    )
                ))]
                {
                    match OffscreenGlRenderer::new() {
                        Ok(gpu) => {
                            return Ok(Self {
                                backend: OffscreenBackend::Gpu(Box::new(gpu)),
                            });
                        }
                        Err(_err) => {
                            #[cfg(not(feature = "software"))]
                            return Err(_err);
                        }
                    }
                }
                #[cfg(feature = "software")]
                {
                    Ok(Self {
                        backend: OffscreenBackend::Software(Box::new(SoftwareRasterizer::new())),
                    })
                }
                #[cfg(not(feature = "software"))]
                #[allow(unreachable_code)]
                {
                    Err(PlatformError::Unsupported(
                        "no offscreen rendering backend is enabled for this target".into(),
                    ))
                }
            }
            RenderMode::Gpu => {
                #[cfg(all(
                    feature = "gpu",
                    any(
                        target_os = "linux",
                        target_os = "freebsd",
                        target_os = "windows",
                        target_os = "macos"
                    )
                ))]
                {
                    Ok(Self {
                        backend: OffscreenBackend::Gpu(Box::new(OffscreenGlRenderer::new()?)),
                    })
                }
                #[cfg(not(all(
                    feature = "gpu",
                    any(
                        target_os = "linux",
                        target_os = "freebsd",
                        target_os = "windows",
                        target_os = "macos"
                    )
                )))]
                {
                    Err(PlatformError::Unsupported(
                        "GPU offscreen rendering is not enabled in this build".into(),
                    ))
                }
            }
            RenderMode::Software => {
                #[cfg(feature = "software")]
                {
                    Ok(Self {
                        backend: OffscreenBackend::Software(Box::new(SoftwareRasterizer::new())),
                    })
                }
                #[cfg(not(feature = "software"))]
                {
                    Err(PlatformError::Unsupported(
                        "software rasterizer is not enabled in this build".into(),
                    ))
                }
            }
        }
    }

    /// Returns which concrete backend is currently active.
    pub fn backend_kind(&self) -> RenderBackendKind {
        match &self.backend {
            #[cfg(all(
                feature = "gpu",
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "windows",
                    target_os = "macos"
                )
            ))]
            OffscreenBackend::Gpu(gpu) => gpu.backend_kind(),
            #[cfg(feature = "software")]
            OffscreenBackend::Software(sw) => sw.backend_kind(),
        }
    }

    /// Returns `true` when this renderer is executing on the GPU.
    pub fn is_gpu(&self) -> bool {
        self.backend_kind() != RenderBackendKind::Software
    }

    /// Accesses the underlying [`OffscreenGlRenderer`] when GPU rendering is active.
    #[cfg(all(
        feature = "gpu",
        any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "windows",
            target_os = "macos"
        )
    ))]
    pub fn as_gpu(&self) -> Option<&OffscreenGlRenderer> {
        match &self.backend {
            OffscreenBackend::Gpu(gpu) => Some(gpu),
            #[cfg(feature = "software")]
            OffscreenBackend::Software(_) => None,
        }
    }

    /// Mutably accesses the underlying [`OffscreenGlRenderer`] when GPU rendering is active.
    #[cfg(all(
        feature = "gpu",
        any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "windows",
            target_os = "macos"
        )
    ))]
    pub fn as_gpu_mut(&mut self) -> Option<&mut OffscreenGlRenderer> {
        match &mut self.backend {
            OffscreenBackend::Gpu(gpu) => Some(gpu),
            #[cfg(feature = "software")]
            OffscreenBackend::Software(_) => None,
        }
    }

    /// Accesses the underlying [`SoftwareRasterizer`] when CPU software rendering is active.
    #[cfg(feature = "software")]
    pub fn as_software(&self) -> Option<&SoftwareRasterizer> {
        match &self.backend {
            OffscreenBackend::Software(sw) => Some(sw),
            #[cfg(all(
                feature = "gpu",
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "windows",
                    target_os = "macos"
                )
            ))]
            OffscreenBackend::Gpu(_) => None,
        }
    }

    /// Mutably accesses the underlying [`SoftwareRasterizer`] when CPU software rendering is active.
    #[cfg(feature = "software")]
    pub fn as_software_mut(&mut self) -> Option<&mut SoftwareRasterizer> {
        match &mut self.backend {
            OffscreenBackend::Software(sw) => Some(sw),
            #[cfg(all(
                feature = "gpu",
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "windows",
                    target_os = "macos"
                )
            ))]
            OffscreenBackend::Gpu(_) => None,
        }
    }

    /// Exports the last GPU framebuffer via DMA-BUF/SHM on Linux/FreeBSD when GPU mode is active.
    #[cfg(all(feature = "gpu", any(target_os = "linux", target_os = "freebsd")))]
    pub fn export_frame(
        &self,
        accepts: impl FnOnce(&gedk_platform::gl_linux::DmaBuf) -> bool,
    ) -> Result<gedk_platform::gl_linux::Export> {
        let gpu = self.as_gpu().ok_or_else(|| {
            PlatformError::Unsupported("DMA-BUF frame export requires GPU rendering mode".into())
        })?;
        gpu.export_frame(accepts)
    }
}

impl ImageStore for OffscreenRenderer {
    fn register_rgba_image_arc_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        match &mut self.backend {
            #[cfg(all(
                feature = "gpu",
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "windows",
                    target_os = "macos"
                )
            ))]
            OffscreenBackend::Gpu(gpu) => {
                gpu.register_rgba_image_arc_with_id(id, width, height, rgba)
            }
            #[cfg(feature = "software")]
            OffscreenBackend::Software(sw) => {
                sw.register_rgba_image_arc_with_id(id, width, height, rgba)
            }
        }
    }

    fn update_rgba_image_arc(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        match &mut self.backend {
            #[cfg(all(
                feature = "gpu",
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "windows",
                    target_os = "macos"
                )
            ))]
            OffscreenBackend::Gpu(gpu) => gpu.update_rgba_image_arc(id, width, height, rgba),
            #[cfg(feature = "software")]
            OffscreenBackend::Software(sw) => sw.update_rgba_image_arc(id, width, height, rgba),
        }
    }

    fn has_rgba_image(&self, id: ImageId) -> bool {
        match &self.backend {
            #[cfg(all(
                feature = "gpu",
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "windows",
                    target_os = "macos"
                )
            ))]
            OffscreenBackend::Gpu(gpu) => gpu.has_rgba_image(id),
            #[cfg(feature = "software")]
            OffscreenBackend::Software(sw) => sw.has_rgba_image(id),
        }
    }

    fn unregister_rgba_image(&mut self, id: ImageId) {
        match &mut self.backend {
            #[cfg(all(
                feature = "gpu",
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "windows",
                    target_os = "macos"
                )
            ))]
            OffscreenBackend::Gpu(gpu) => gpu.unregister_rgba_image(id),
            #[cfg(feature = "software")]
            OffscreenBackend::Software(sw) => sw.unregister_rgba_image(id),
        }
    }
}

impl SceneRenderer for OffscreenRenderer {
    fn backend_kind(&self) -> RenderBackendKind {
        OffscreenRenderer::backend_kind(self)
    }

    fn render_scene_to_bgra(
        &mut self,
        scene: &Scene,
        text_engine: &TextEngine,
        size: (u32, u32),
        scale: f32,
        clear: [f32; 4],
        origin: PixelOrigin,
        out_bgra: &mut Vec<u8>,
    ) -> Result<FrameRenderStats> {
        match &mut self.backend {
            #[cfg(all(
                feature = "gpu",
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "windows",
                    target_os = "macos"
                )
            ))]
            OffscreenBackend::Gpu(gpu) => <OffscreenGlRenderer as SceneRenderer>::render_scene_to_bgra(
                gpu,
                scene,
                text_engine,
                size,
                scale,
                clear,
                origin,
                out_bgra,
            ),
            #[cfg(feature = "software")]
            OffscreenBackend::Software(sw) => {
                <SoftwareRasterizer as SceneRenderer>::render_scene_to_bgra(
                    sw,
                    scene,
                    text_engine,
                    size,
                    scale,
                    clear,
                    origin,
                    out_bgra,
                )
            }
        }
    }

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
        match &mut self.backend {
            #[cfg(all(
                feature = "gpu",
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "windows",
                    target_os = "macos"
                )
            ))]
            OffscreenBackend::Gpu(gpu) => <OffscreenGlRenderer as SceneRenderer>::render_scene_to_rgba(
                gpu,
                scene,
                text_engine,
                size,
                scale,
                clear,
                origin,
                out_rgba,
            ),
            #[cfg(feature = "software")]
            OffscreenBackend::Software(sw) => {
                <SoftwareRasterizer as SceneRenderer>::render_scene_to_rgba(
                    sw,
                    scene,
                    text_engine,
                    size,
                    scale,
                    clear,
                    origin,
                    out_rgba,
                )
            }
        }
    }
}
