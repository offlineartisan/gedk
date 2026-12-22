use thiserror::Error;

use crate::text::FontId;
use crate::types::AccessibilityElementId;

/// Errors returned by the safe `gedk-platform` Rust API.
#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("gedk-platform singleton servers are already initialized in this process")]
    AlreadyInitialized,

    #[error("gedk-platform singleton servers were already shut down in this process")]
    AlreadyShutDown,

    #[error("no requested display backend is available: {0}")]
    BackendUnavailable(String),

    #[error("invalid or stale window id: {0}")]
    InvalidWindow(i32),

    #[error("invalid or freed font id: {}", .0.raw())]
    InvalidFont(FontId),

    #[error("invalid or freed shaped text rid: {0}")]
    InvalidShapedText(u64),

    #[error("invalid or stale accessibility element id: {}", .0.raw())]
    InvalidAccessibilityElement(AccessibilityElementId),

    #[error("cannot destroy the primary application window")]
    CannotDestroyPrimaryWindow,

    #[error("invalid window configuration: {0}")]
    InvalidWindowConfig(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("EGL error (code 0x{0:04x})")]
    EglError(i32),

    #[error("GPU graphics context was lost and resources must be recreated")]
    ContextLost,

    #[error("headless backend has no GLES3 framebuffer")]
    HeadlessNoFramebuffer,

    #[error("text server error: {0}")]
    TextError(String),

    #[error("accessibility server error: {0}")]
    AccessibilityError(String),

    #[error(
        "accessibility support was disabled at compile time (enable the `accessibility` feature)"
    )]
    AccessibilityUnavailable,

    #[error("operation is unsupported on the active platform backend: {0}")]
    Unsupported(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("internal platform error")]
    Internal,
}

pub type Result<T> = std::result::Result<T, PlatformError>;

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl From<crate::gl_linux::Error> for PlatformError {
    fn from(error: crate::gl_linux::Error) -> Self {
        Self::EglError(error.0)
    }
}
