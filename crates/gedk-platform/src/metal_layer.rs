//! Minimal Apple `MTLDevice` and `CAMetalLayer` setup helpers used by `macos_backend` and
//! `ios_backend` without depending on any Metal shader or rendering backend.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::CGSize;
use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice, MTLPixelFormat};
use objc2_quartz_core::CAMetalLayer;

/// Returns the system default `MTLDevice` without compiling shaders or creating pipelines.
pub(crate) fn default_device() -> Option<Retained<ProtocolObject<dyn MTLDevice>>> {
    MTLCreateSystemDefaultDevice()
}

/// Configures a `CAMetalLayer` to present BGRA8 frames from `device`.
pub(crate) fn configure_layer_for_device(
    device: &ProtocolObject<dyn MTLDevice>,
    layer: &CAMetalLayer,
    phys_w: u32,
    phys_h: u32,
    scale: f32,
    vsync: bool,
) {
    layer.setDevice(Some(device));
    layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    layer.setFramebufferOnly(false);
    layer.setContentsScale(f64::from(scale.max(1.0)));
    layer.setDrawableSize(CGSize::new(
        f64::from(phys_w.max(1)),
        f64::from(phys_h.max(1)),
    ));
    #[cfg(target_os = "macos")]
    layer.setDisplaySyncEnabled(vsync);
    #[cfg(not(target_os = "macos"))]
    let _ = vsync;
}
