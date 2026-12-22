//! Cross-platform standalone offscreen OpenGL context seam for external renderers.
//!
//! Creates an independent EGL (Linux/FreeBSD), WGL (Windows), or CGL (macOS) context without
//! touching [`crate::PlatformApp`]'s process-global lifecycle, so any GPU renderer crate (such as
//! `gedk-renderer` or a custom third-party backend) can render offscreen frames portably.

#[cfg(target_os = "windows")]
use std::ffi::CString;
use std::ffi::c_void;

use crate::error::Result;

/// RAII guard that saves the caller's thread-local OpenGL context (on macOS CGL and Windows WGL)
/// and restores it on drop. No-op on Linux/FreeBSD where offscreen contexts are surfaceless EGL.
pub struct HostGlContextGuard {
    #[cfg(target_os = "macos")]
    _inner: crate::cgl_offscreen::CurrentContext,
    #[cfg(target_os = "windows")]
    _inner: crate::windows_backend::wgl::CurrentContext,
}

impl HostGlContextGuard {
    pub fn save() -> Self {
        Self {
            #[cfg(target_os = "macos")]
            _inner: crate::cgl_offscreen::CurrentContext::save(),
            #[cfg(target_os = "windows")]
            _inner: crate::windows_backend::wgl::CurrentContext::save(),
        }
    }
}

/// Independent thread-confined offscreen OpenGL context.
pub struct OffscreenGlContext {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    inner: crate::gl_linux::Context,
    #[cfg(target_os = "macos")]
    inner: crate::cgl_offscreen::Context,
    #[cfg(target_os = "windows")]
    inner: crate::windows_backend::wgl::Wgl,
}

impl OffscreenGlContext {
    /// Creates a new offscreen OpenGL context and makes it current on the calling thread.
    pub fn create() -> Result<Self> {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            Ok(Self {
                inner: crate::gl_linux::Context::create()?,
            })
        }
        #[cfg(target_os = "macos")]
        {
            Ok(Self {
                inner: crate::cgl_offscreen::Context::create()?,
            })
        }
        #[cfg(target_os = "windows")]
        {
            crate::windows_backend::register_class()?;
            Ok(Self {
                inner: crate::windows_backend::wgl::Wgl::new()?,
            })
        }
    }

    /// Makes this offscreen OpenGL context current on the calling thread.
    pub fn make_current(&self) -> Result<()> {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            self.inner.make_current().map_err(Into::into)
        }
        #[cfg(target_os = "macos")]
        {
            self.inner.make_current()
        }
        #[cfg(target_os = "windows")]
        {
            self.inner.make_any_current()
        }
    }

    /// Resolves an OpenGL function pointer for this context.
    pub fn get_proc_address(&self, name: &str) -> *const c_void {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            self.inner.get_proc_address(name)
        }
        #[cfg(target_os = "macos")]
        {
            self.inner.get_proc_address(name)
        }
        #[cfg(target_os = "windows")]
        {
            CString::new(name).map_or(std::ptr::null(), |cname| {
                crate::windows_backend::wgl::proc_address(&cname)
            })
        }
    }

    /// Accesses the underlying Linux/FreeBSD EGL context for DMA-BUF framebuffer allocation.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub fn as_gl_linux(&self) -> &crate::gl_linux::Context {
        &self.inner
    }
}
