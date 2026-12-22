//! Linux desktop Core OpenGL through native EGL/GL ABIs, without a window-system
//! client library. Device and Mesa surfaceless platforms are the only platforms
//! opened here. Vendor drivers can themselves load window-system libraries; the
//! independent executable audit covers our ELF imports and explicit dlopen calls.
mod binding;
mod context;
mod framebuffer;

pub use binding::Binding;
pub use context::Context;
#[cfg(feature = "x11")]
pub(crate) use context::PbufferSurface;
pub use framebuffer::{DmaBuf, DmaBufPlane, Export, Framebuffer, Origin, Shm};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Error(pub i32);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Linux GL/EGL error {}", self.0)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;
