//! Pure-Rust macOS OpenGL 3.3 Core context management (`NSOpenGLPixelFormat` + `NSOpenGLContext`).
//!
//! Matches Godot's `GLManagerLegacy_MacOS` contract:
//! - OpenGL 3.2+ Core profile (`NSOpenGLProfileVersion3_2Core`, which provides OpenGL 4.1 Core /
//!   3.3 Core on macOS).
//! - Shared resource namespace across all windows via a persistent root `shared_context` that also
//!   serves `make_any_current()` when zero windows are open (e.g. `PrimaryWindowMode::Hidden`).
//! - Manager-wide VSync policy applied uniformly to live and newly created windows.
//! - Direct `dlopen` + `dlsym` against `/System/Library/Frameworks/OpenGL.framework/OpenGL` for GL
//!   entry points and CGL surface backing-size / swap-interval parameters.
#![allow(deprecated)]

use crate::{PlatformError, Result, WindowId};
use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadMarker, msg_send};
use objc2_app_kit::{
    NSOpenGLContext, NSOpenGLContextParameter, NSOpenGLPFAClosestPolicy, NSOpenGLPFAColorSize,
    NSOpenGLPFADepthSize, NSOpenGLPFADoubleBuffer, NSOpenGLPFAOpenGLProfile,
    NSOpenGLPFAStencilSize, NSOpenGLPixelFormat, NSOpenGLPixelFormatAttribute,
    NSOpenGLProfileVersion3_2Core, NSView,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{NonNull, null};
use std::sync::OnceLock;

const RTLD_LAZY: c_int = 0x1;
const K_CGL_CP_SWAP_INTERVAL: c_int = 222;
const K_CGL_CP_SURFACE_BACKING_SIZE: c_int = 304;
const K_CGL_CE_SURFACE_BACKING_SIZE: c_int = 304;

type CglEnableFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type CglSetParameterFn = unsafe extern "C" fn(*mut c_void, c_int, *const i32) -> c_int;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

fn opengl_handle() -> *mut c_void {
    static HANDLE: OnceLock<usize> = OnceLock::new();
    let ptr = *HANDLE.get_or_init(|| unsafe {
        dlopen(
            c"/System/Library/Frameworks/OpenGL.framework/OpenGL".as_ptr(),
            RTLD_LAZY,
        ) as usize
    });
    ptr as *mut c_void
}

/// Resolves an OpenGL function pointer from macOS's OpenGL framework via `dlsym`.
pub(crate) fn proc_address(name: &CStr) -> *const c_void {
    let handle = opengl_handle();
    if handle.is_null() {
        return null();
    }
    unsafe { dlsym(handle, name.as_ptr()).cast_const() }
}

struct CglFns {
    enable: Option<CglEnableFn>,
    set_parameter: Option<CglSetParameterFn>,
}

impl CglFns {
    fn load() -> Self {
        let enable = proc_address(c"CGLEnable");
        let set_parameter = proc_address(c"CGLSetParameter");
        Self {
            enable: (!enable.is_null())
                .then(|| unsafe { std::mem::transmute::<*const c_void, CglEnableFn>(enable) }),
            set_parameter: (!set_parameter.is_null()).then(|| unsafe {
                std::mem::transmute::<*const c_void, CglSetParameterFn>(set_parameter)
            }),
        }
    }
}

pub(crate) struct MacGl {
    pixel_format: Retained<NSOpenGLPixelFormat>,
    /// Persistent off-window root context so shared textures/shaders/buffers survive across
    /// window creation/destruction and `make_any_current()` works in `PrimaryWindowMode::Hidden`.
    shared_context: Retained<NSOpenGLContext>,
    contexts: RefCell<HashMap<WindowId, Retained<NSOpenGLContext>>>,
    vsync: Cell<bool>,
    cgl: CglFns,
}

impl MacGl {
    pub fn new() -> Result<Self> {
        let attributes: [NSOpenGLPixelFormatAttribute; 11] = [
            NSOpenGLPFADoubleBuffer,
            NSOpenGLPFAClosestPolicy,
            NSOpenGLPFAOpenGLProfile,
            NSOpenGLProfileVersion3_2Core,
            NSOpenGLPFAColorSize,
            32,
            NSOpenGLPFADepthSize,
            24,
            NSOpenGLPFAStencilSize,
            8,
            0,
        ];
        let pixel_format = unsafe {
            NSOpenGLPixelFormat::initWithAttributes(
                NSOpenGLPixelFormat::alloc(),
                NonNull::new(attributes.as_ptr().cast_mut()).unwrap(),
            )
        }
        .ok_or(PlatformError::EglError(-1))?;
        let shared_context = NSOpenGLContext::initWithFormat_shareContext(
            NSOpenGLContext::alloc(),
            &pixel_format,
            None,
        )
        .ok_or(PlatformError::EglError(-2))?;
        Ok(Self {
            pixel_format,
            shared_context,
            contexts: RefCell::new(HashMap::new()),
            vsync: Cell::new(true),
            cgl: CglFns::load(),
        })
    }

    pub fn attach_window(
        &self,
        id: WindowId,
        view: &NSView,
        phys_w: u32,
        phys_h: u32,
        transparent: bool,
        mtm: MainThreadMarker,
    ) -> Result<()> {
        let context = NSOpenGLContext::initWithFormat_shareContext(
            NSOpenGLContext::alloc(),
            &self.pixel_format,
            Some(&self.shared_context),
        )
        .ok_or(PlatformError::EglError(-3))?;
        unsafe {
            let _: () = msg_send![view, setWantsBestResolutionOpenGLSurface: true];
        }
        context.setView(Some(view), mtm);
        self.apply_swap_interval(&context, self.vsync.get());
        self.apply_opacity(&context, !transparent);
        self.apply_backing_size(&context, phys_w, phys_h);
        context.update(mtm);
        self.contexts.borrow_mut().insert(id, context);
        self.make_current(id)
    }

    pub fn resize_window(
        &self,
        id: WindowId,
        view: &NSView,
        phys_w: u32,
        phys_h: u32,
        mtm: MainThreadMarker,
    ) {
        if let Some(context) = self.contexts.borrow().get(&id) {
            unsafe {
                let _: () = msg_send![view, setWantsBestResolutionOpenGLSurface: true];
            }
            self.apply_backing_size(context, phys_w, phys_h);
            context.update(mtm);
        }
    }

    pub fn set_transparency(&self, id: WindowId, transparent: bool, mtm: MainThreadMarker) {
        if let Some(context) = self.contexts.borrow().get(&id) {
            self.apply_opacity(context, !transparent);
            context.update(mtm);
        }
    }

    pub fn detach_window(&self, id: WindowId) {
        if let Some(context) = self.contexts.borrow_mut().remove(&id) {
            if NSOpenGLContext::currentContext().is_some_and(|cur| *cur == *context) {
                NSOpenGLContext::clearCurrentContext();
            }
            context.clearDrawable();
        }
    }

    pub fn make_current(&self, id: WindowId) -> Result<()> {
        let contexts = self.contexts.borrow();
        let context = contexts
            .get(&id)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        if NSOpenGLContext::currentContext().is_none_or(|cur| *cur != **context) {
            context.makeCurrentContext();
            if NSOpenGLContext::currentContext().is_none_or(|cur| *cur != **context) {
                return Err(PlatformError::EglError(-4));
            }
        }
        Ok(())
    }

    pub fn make_any_current(&self) -> Result<()> {
        if NSOpenGLContext::currentContext().is_none_or(|cur| *cur != *self.shared_context) {
            self.shared_context.makeCurrentContext();
            if NSOpenGLContext::currentContext().is_none_or(|cur| *cur != *self.shared_context) {
                return Err(PlatformError::EglError(-5));
            }
        }
        Ok(())
    }

    pub fn swap(&self, id: WindowId) -> Result<()> {
        let contexts = self.contexts.borrow();
        let context = contexts
            .get(&id)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        context.flushBuffer();
        Ok(())
    }

    pub fn set_vsync(&self, enabled: bool) {
        self.vsync.set(enabled);
        for context in self.contexts.borrow().values() {
            self.apply_swap_interval(context, enabled);
        }
    }

    pub fn vsync(&self) -> bool {
        self.vsync.get()
    }

    fn apply_swap_interval(&self, context: &NSOpenGLContext, enabled: bool) {
        let interval: i32 = i32::from(enabled);
        let cgl_ctx = cgl_context_obj(context);
        if !cgl_ctx.is_null()
            && let Some(set_param) = self.cgl.set_parameter
        {
            unsafe {
                let _ = set_param(cgl_ctx, K_CGL_CP_SWAP_INTERVAL, &interval);
            }
        } else {
            set_context_parameter(context, NSOpenGLContextParameter::SwapInterval, &interval);
        }
    }

    fn apply_opacity(&self, context: &NSOpenGLContext, opaque: bool) {
        let opacity: i32 = i32::from(opaque);
        set_context_parameter(context, NSOpenGLContextParameter::SurfaceOpacity, &opacity);
    }

    fn apply_backing_size(&self, context: &NSOpenGLContext, phys_w: u32, phys_h: u32) {
        let cgl_ctx = cgl_context_obj(context);
        if cgl_ctx.is_null() {
            return;
        }
        let dim = [phys_w.max(1) as i32, phys_h.max(1) as i32];
        if let Some(set_param) = self.cgl.set_parameter {
            unsafe {
                let _ = set_param(cgl_ctx, K_CGL_CP_SURFACE_BACKING_SIZE, dim.as_ptr());
            }
        }
        if let Some(enable) = self.cgl.enable {
            unsafe {
                let _ = enable(cgl_ctx, K_CGL_CE_SURFACE_BACKING_SIZE);
            }
        }
    }
}

impl Drop for MacGl {
    fn drop(&mut self) {
        let contexts = std::mem::take(self.contexts.get_mut());
        let current = NSOpenGLContext::currentContext();
        let owns_current = current.as_ref().is_some_and(|cur| {
            **cur == *self.shared_context || contexts.values().any(|ctx| **ctx == **cur)
        });
        if owns_current {
            NSOpenGLContext::clearCurrentContext();
        }
        for context in contexts.into_values() {
            context.clearDrawable();
        }
        self.shared_context.clearDrawable();
    }
}

fn cgl_context_obj(context: &NSOpenGLContext) -> *mut c_void {
    // Use `objc_msgSend` directly rather than `msg_send!`: AppKit encodes the return type of
    // `-[NSOpenGLContext CGLContextObj]` as a pointer to the private `_CGLContextObject` struct
    // rather than `void *`, which trips `objc2`'s debug-mode type-encoding check.
    type MsgSendCgl =
        unsafe extern "C" fn(*const NSOpenGLContext, objc2::runtime::Sel) -> *mut c_void;
    let f: MsgSendCgl = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as *const ()) };
    unsafe {
        f(
            context as *const NSOpenGLContext,
            objc2::sel!(CGLContextObj),
        )
    }
}

fn set_context_parameter(
    context: &NSOpenGLContext,
    param: NSOpenGLContextParameter,
    values: *const i32,
) {
    unsafe {
        let _: () = msg_send![context, setValues: values, forParameter: param];
    }
}
