//! Independent, thread-confined macOS offscreen context. No AppKit or PlatformApp lifecycle.
use std::ffi::{CString, c_int, c_void};
use std::marker::PhantomData;
use std::ptr;
use std::rc::Rc;

use crate::{PlatformError, Result};

#[link(name = "OpenGL", kind = "framework")]
unsafe extern "C" {
    fn CGLChoosePixelFormat(
        attributes: *const c_int,
        format: *mut *mut c_void,
        count: *mut c_int,
    ) -> c_int;
    fn CGLDestroyPixelFormat(format: *mut c_void) -> c_int;
    fn CGLCreateContext(
        format: *mut c_void,
        shared: *mut c_void,
        context: *mut *mut c_void,
    ) -> c_int;
    fn CGLDestroyContext(context: *mut c_void) -> c_int;
    fn CGLGetCurrentContext() -> *mut c_void;
    fn CGLSetCurrentContext(context: *mut c_void) -> c_int;
    fn CGLRetainContext(context: *mut c_void) -> *mut c_void;
    fn CGLReleaseContext(context: *mut c_void);
}

/// Saves a retained context from this thread, restoring it even on an error path.
/// Must never move to another thread; CGL current context is thread-local.
pub(crate) struct CurrentContext {
    previous: *mut c_void,
    _thread: PhantomData<Rc<()>>,
}
impl CurrentContext {
    pub fn save() -> Self {
        // SAFETY: CGL returns this thread's current context; retain keeps it valid until Drop.
        let previous = unsafe {
            let previous = CGLGetCurrentContext();
            if !previous.is_null() {
                CGLRetainContext(previous);
            }
            previous
        };
        Self {
            previous,
            _thread: PhantomData,
        }
    }
}
impl Drop for CurrentContext {
    fn drop(&mut self) {
        // SAFETY: previous is null or retained by save(), and this guard cannot change threads.
        unsafe {
            CGLSetCurrentContext(self.previous);
            if !self.previous.is_null() {
                CGLReleaseContext(self.previous);
            }
        }
    }
}

pub(crate) struct Context {
    raw: *mut c_void,
    _thread: PhantomData<Rc<()>>,
}
impl Context {
    pub fn create() -> Result<Self> {
        // CGL OpenGLProfile, 3.2 Core (macOS supplies 4.1), Accelerated, ColorSize, AlphaSize.
        let attributes = [99, 0x3200, 73, 8, 24, 11, 8, 0];
        let mut format = ptr::null_mut();
        let mut count = 0;
        let mut raw = ptr::null_mut();
        // SAFETY: valid terminated attributes and initialized out-pointers. No shared namespace.
        unsafe {
            check(CGLChoosePixelFormat(
                attributes.as_ptr(),
                &mut format,
                &mut count,
            ))?;
            if format.is_null() {
                return Err(PlatformError::BackendUnavailable(
                    "CGL pixel format unavailable".into(),
                ));
            }
            let result = CGLCreateContext(format, ptr::null_mut(), &mut raw);
            CGLDestroyPixelFormat(format);
            check(result)?;
        }
        if raw.is_null() {
            return Err(PlatformError::BackendUnavailable(
                "CGL context unavailable".into(),
            ));
        }
        let context = Self {
            raw,
            _thread: PhantomData,
        };
        context.make_current()?;
        Ok(context)
    }
    pub fn make_current(&self) -> Result<()> {
        // SAFETY: owned live context, confined to the thread on which it was created.
        check(unsafe { CGLSetCurrentContext(self.raw) })
    }
    pub fn get_proc_address(&self, name: &str) -> *const c_void {
        CString::new(name).map_or(ptr::null(), |name| {
            crate::macos_backend::gl::proc_address(&name)
        })
    }
}
impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: owned context and same thread. Do not leave a dangling current context.
        unsafe {
            if CGLGetCurrentContext() == self.raw {
                CGLSetCurrentContext(ptr::null_mut());
            }
            CGLDestroyContext(self.raw);
        }
    }
}
fn check(error: c_int) -> Result<()> {
    if error == 0 {
        Ok(())
    } else {
        Err(PlatformError::BackendUnavailable(format!(
            "CGL error {error}"
        )))
    }
}
