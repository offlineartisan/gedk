//! Dynamic Android EGL 1.4+ / OpenGL ES 3.0 context and `ANativeWindow` surface management.
//!
//! Dynamically opens `libEGL.so` and `libGLESv3.so` (falling back to `libGLESv2.so`) via
//! `dlopen`/`dlsym` so cross-compilation requires zero Android NDK link stubs.

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{null, null_mut};

use crate::error::{PlatformError, Result};

type EglDisplay = *mut c_void;
type EglConfig = *mut c_void;
type EglContext = *mut c_void;
type EglSurface = *mut c_void;
type EglNativeDisplayType = *mut c_void;
type EglNativeWindowType = *mut c_void;
type EglInt = i32;
type EglBoolean = u32;
type EglEnum = u32;

const RTLD_LAZY: c_int = 0x1;
const RTLD_LOCAL: c_int = 0x0;

const EGL_FALSE: EglBoolean = 0;
const EGL_NO_DISPLAY: EglDisplay = null_mut();
const EGL_NO_CONTEXT: EglContext = null_mut();
const EGL_NO_SURFACE: EglSurface = null_mut();
const EGL_DEFAULT_DISPLAY: EglNativeDisplayType = null_mut();

const EGL_SUCCESS: EglInt = 0x3000;
const EGL_CONTEXT_LOST: EglInt = 0x300E;
const EGL_ALPHA_SIZE: EglInt = 0x3021;
const EGL_BLUE_SIZE: EglInt = 0x3022;
const EGL_GREEN_SIZE: EglInt = 0x3023;
const EGL_RED_SIZE: EglInt = 0x3024;
const EGL_SURFACE_TYPE: EglInt = 0x3033;
const EGL_NONE: EglInt = 0x3038;
const EGL_RENDERABLE_TYPE: EglInt = 0x3040;
const EGL_HEIGHT: EglInt = 0x3056;
const EGL_WIDTH: EglInt = 0x3057;
const EGL_CONTEXT_CLIENT_VERSION: EglInt = 0x3098;
const EGL_OPENGL_ES_API: EglEnum = 0x30A0;
const EGL_PBUFFER_BIT: EglInt = 0x0001;
const EGL_WINDOW_BIT: EglInt = 0x0004;
const EGL_OPENGL_ES3_BIT: EglInt = 0x0040;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

struct EglFns {
    egl_lib: *mut c_void,
    gles_lib: *mut c_void,
    egl_get_error: unsafe extern "C" fn() -> EglInt,
    egl_get_display: unsafe extern "C" fn(EglNativeDisplayType) -> EglDisplay,
    egl_initialize: unsafe extern "C" fn(EglDisplay, *mut EglInt, *mut EglInt) -> EglBoolean,
    egl_terminate: unsafe extern "C" fn(EglDisplay) -> EglBoolean,
    egl_bind_api: unsafe extern "C" fn(EglEnum) -> EglBoolean,
    egl_choose_config: unsafe extern "C" fn(
        EglDisplay,
        *const EglInt,
        *mut EglConfig,
        EglInt,
        *mut EglInt,
    ) -> EglBoolean,
    egl_create_context:
        unsafe extern "C" fn(EglDisplay, EglConfig, EglContext, *const EglInt) -> EglContext,
    egl_destroy_context: unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean,
    egl_create_window_surface: unsafe extern "C" fn(
        EglDisplay,
        EglConfig,
        EglNativeWindowType,
        *const EglInt,
    ) -> EglSurface,
    egl_create_pbuffer_surface:
        unsafe extern "C" fn(EglDisplay, EglConfig, *const EglInt) -> EglSurface,
    egl_destroy_surface: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
    egl_make_current:
        unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> EglBoolean,
    egl_swap_buffers: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
    egl_swap_interval: unsafe extern "C" fn(EglDisplay, EglInt) -> EglBoolean,
    egl_query_surface:
        unsafe extern "C" fn(EglDisplay, EglSurface, EglInt, *mut EglInt) -> EglBoolean,
    egl_get_proc_address: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

impl EglFns {
    fn load() -> Result<Self> {
        let egl_lib = unsafe { dlopen(c"libEGL.so".as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
        if egl_lib.is_null() {
            return Err(PlatformError::BackendUnavailable(
                "failed to load libEGL.so on Android".into(),
            ));
        }
        let mut gles_lib = unsafe { dlopen(c"libGLESv3.so".as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
        if gles_lib.is_null() {
            gles_lib = unsafe { dlopen(c"libGLESv2.so".as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
        }
        if gles_lib.is_null() {
            unsafe { dlclose(egl_lib) };
            return Err(PlatformError::BackendUnavailable(
                "failed to load libGLESv3.so or libGLESv2.so on Android".into(),
            ));
        }

        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let ptr = unsafe { dlsym(egl_lib, $name.as_ptr()) };
                if ptr.is_null() {
                    unsafe {
                        dlclose(gles_lib);
                        dlclose(egl_lib);
                    }
                    return Err(PlatformError::EglError(-1));
                }
                unsafe { std::mem::transmute::<*mut c_void, $ty>(ptr) }
            }};
        }

        Ok(Self {
            egl_lib,
            gles_lib,
            egl_get_error: sym!(c"eglGetError", unsafe extern "C" fn() -> EglInt),
            egl_get_display: sym!(
                c"eglGetDisplay",
                unsafe extern "C" fn(*mut c_void) -> EglDisplay
            ),
            egl_initialize: sym!(
                c"eglInitialize",
                unsafe extern "C" fn(EglDisplay, *mut EglInt, *mut EglInt) -> EglBoolean
            ),
            egl_terminate: sym!(
                c"eglTerminate",
                unsafe extern "C" fn(EglDisplay) -> EglBoolean
            ),
            egl_bind_api: sym!(c"eglBindAPI", unsafe extern "C" fn(EglEnum) -> EglBoolean),
            egl_choose_config: sym!(
                c"eglChooseConfig",
                unsafe extern "C" fn(
                    EglDisplay,
                    *const EglInt,
                    *mut EglConfig,
                    EglInt,
                    *mut EglInt,
                ) -> EglBoolean
            ),
            egl_create_context: sym!(
                c"eglCreateContext",
                unsafe extern "C" fn(
                    EglDisplay,
                    EglConfig,
                    EglContext,
                    *const EglInt,
                ) -> EglContext
            ),
            egl_destroy_context: sym!(
                c"eglDestroyContext",
                unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean
            ),
            egl_create_window_surface: sym!(
                c"eglCreateWindowSurface",
                unsafe extern "C" fn(
                    EglDisplay,
                    EglConfig,
                    *mut c_void,
                    *const EglInt,
                ) -> EglSurface
            ),
            egl_create_pbuffer_surface: sym!(
                c"eglCreatePbufferSurface",
                unsafe extern "C" fn(EglDisplay, EglConfig, *const EglInt) -> EglSurface
            ),
            egl_destroy_surface: sym!(
                c"eglDestroySurface",
                unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean
            ),
            egl_make_current: sym!(
                c"eglMakeCurrent",
                unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> EglBoolean
            ),
            egl_swap_buffers: sym!(
                c"eglSwapBuffers",
                unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean
            ),
            egl_swap_interval: sym!(
                c"eglSwapInterval",
                unsafe extern "C" fn(EglDisplay, EglInt) -> EglBoolean
            ),
            egl_query_surface: sym!(
                c"eglQuerySurface",
                unsafe extern "C" fn(EglDisplay, EglSurface, EglInt, *mut EglInt) -> EglBoolean
            ),
            egl_get_proc_address: sym!(
                c"eglGetProcAddress",
                unsafe extern "C" fn(*const c_char) -> *const c_void
            ),
        })
    }

    fn proc_address(&self, name: &CStr) -> *const c_void {
        let p = unsafe { (self.egl_get_proc_address)(name.as_ptr()) };
        if !p.is_null() {
            return p;
        }
        unsafe { dlsym(self.gles_lib, name.as_ptr()).cast_const() }
    }
}

impl Drop for EglFns {
    fn drop(&mut self) {
        if !self.gles_lib.is_null() {
            unsafe { dlclose(self.gles_lib) };
        }
        if !self.egl_lib.is_null() {
            unsafe { dlclose(self.egl_lib) };
        }
    }
}

struct EglState {
    display: EglDisplay,
    config: EglConfig,
    context: EglContext,
    pbuffer_surface: EglSurface,
    window_surface: EglSurface,
}

/// Android EGL + GLES 3.0 manager supporting dynamic `ANativeWindow` attachment, background
/// pbuffer fallback, VSync swap interval, and `EGL_CONTEXT_LOST` detection + recreation.
pub(crate) struct AndroidEgl {
    fns: EglFns,
    state: RefCell<EglState>,
    vsync: Cell<bool>,
}

impl AndroidEgl {
    pub fn new() -> Result<Self> {
        let fns = EglFns::load()?;
        let state = Self::create_context(&fns)?;
        Ok(Self {
            fns,
            state: RefCell::new(state),
            vsync: Cell::new(true),
        })
    }

    fn create_context(fns: &EglFns) -> Result<EglState> {
        let display = unsafe { (fns.egl_get_display)(EGL_DEFAULT_DISPLAY) };
        if display == EGL_NO_DISPLAY {
            return Err(PlatformError::EglError(unsafe { (fns.egl_get_error)() }));
        }
        let mut major: EglInt = 0;
        let mut minor: EglInt = 0;
        if unsafe { (fns.egl_initialize)(display, &mut major, &mut minor) } == EGL_FALSE {
            return Err(PlatformError::EglError(unsafe { (fns.egl_get_error)() }));
        }
        let _ = unsafe { (fns.egl_bind_api)(EGL_OPENGL_ES_API) };

        let attribs: [EglInt; 13] = [
            EGL_SURFACE_TYPE,
            EGL_WINDOW_BIT | EGL_PBUFFER_BIT,
            EGL_RENDERABLE_TYPE,
            EGL_OPENGL_ES3_BIT,
            EGL_RED_SIZE,
            8,
            EGL_GREEN_SIZE,
            8,
            EGL_BLUE_SIZE,
            8,
            EGL_ALPHA_SIZE,
            8,
            EGL_NONE,
        ];
        let mut config: EglConfig = null_mut();
        let mut num_config: EglInt = 0;
        if unsafe {
            (fns.egl_choose_config)(display, attribs.as_ptr(), &mut config, 1, &mut num_config)
        } == EGL_FALSE
            || num_config <= 0
            || config.is_null()
        {
            unsafe { (fns.egl_terminate)(display) };
            return Err(PlatformError::EglError(unsafe { (fns.egl_get_error)() }));
        }

        let ctx_attribs: [EglInt; 3] = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
        let context = unsafe {
            (fns.egl_create_context)(display, config, EGL_NO_CONTEXT, ctx_attribs.as_ptr())
        };
        if context == EGL_NO_CONTEXT {
            unsafe { (fns.egl_terminate)(display) };
            return Err(PlatformError::EglError(unsafe { (fns.egl_get_error)() }));
        }

        let pbuf_attribs: [EglInt; 5] = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
        let pbuffer_surface =
            unsafe { (fns.egl_create_pbuffer_surface)(display, config, pbuf_attribs.as_ptr()) };

        Ok(EglState {
            display,
            config,
            context,
            pbuffer_surface,
            window_surface: EGL_NO_SURFACE,
        })
    }

    pub fn proc_address(&self, name: &CStr) -> *const c_void {
        self.fns.proc_address(name)
    }

    /// Attaches an `ANativeWindow*` to a fresh `EGLSurface`.
    ///
    /// # Safety
    /// `native_window` must be a valid non-null `ANativeWindow*` retained by the caller.
    pub unsafe fn attach_native_window(&self, native_window: *mut c_void) -> Result<(u32, u32)> {
        if native_window.is_null() {
            return Err(PlatformError::InvalidArgument(
                "ANativeWindow pointer is null".into(),
            ));
        }
        let mut st = self.state.borrow_mut();
        if st.window_surface != EGL_NO_SURFACE {
            unsafe {
                let _ = (self.fns.egl_make_current)(
                    st.display,
                    EGL_NO_SURFACE,
                    EGL_NO_SURFACE,
                    EGL_NO_CONTEXT,
                );
                let _ = (self.fns.egl_destroy_surface)(st.display, st.window_surface);
            }
            st.window_surface = EGL_NO_SURFACE;
        }
        let surf = unsafe {
            (self.fns.egl_create_window_surface)(st.display, st.config, native_window, null())
        };
        if surf == EGL_NO_SURFACE {
            let err = unsafe { (self.fns.egl_get_error)() };
            if err == EGL_CONTEXT_LOST {
                return Err(PlatformError::ContextLost);
            }
            return Err(PlatformError::EglError(err));
        }
        st.window_surface = surf;
        let mut w: EglInt = 0;
        let mut h: EglInt = 0;
        unsafe {
            let _ = (self.fns.egl_query_surface)(st.display, surf, EGL_WIDTH, &mut w);
            let _ = (self.fns.egl_query_surface)(st.display, surf, EGL_HEIGHT, &mut h);
        }
        drop(st);
        self.make_current()?;
        self.apply_vsync(self.vsync.get());
        Ok((w.max(1) as u32, h.max(1) as u32))
    }

    pub fn surface_size(&self) -> Option<(u32, u32)> {
        let st = self.state.borrow();
        if st.window_surface == EGL_NO_SURFACE {
            return None;
        }
        let mut w: EglInt = 0;
        let mut h: EglInt = 0;
        unsafe {
            let _ = (self.fns.egl_query_surface)(st.display, st.window_surface, EGL_WIDTH, &mut w);
            let _ = (self.fns.egl_query_surface)(st.display, st.window_surface, EGL_HEIGHT, &mut h);
        }
        if w > 0 && h > 0 {
            Some((w as u32, h as u32))
        } else {
            None
        }
    }

    pub fn detach_native_window(&self) {
        let mut st = self.state.borrow_mut();
        if st.window_surface != EGL_NO_SURFACE {
            unsafe {
                let _ = (self.fns.egl_make_current)(
                    st.display,
                    EGL_NO_SURFACE,
                    EGL_NO_SURFACE,
                    EGL_NO_CONTEXT,
                );
                let _ = (self.fns.egl_destroy_surface)(st.display, st.window_surface);
            }
            st.window_surface = EGL_NO_SURFACE;
        }
    }

    /// Recreates the EGL context and pbuffer after `PlatformError::ContextLost`.
    pub fn recreate_after_context_loss(&self) -> Result<()> {
        let mut st = self.state.borrow_mut();
        if st.display != EGL_NO_DISPLAY {
            unsafe {
                let _ = (self.fns.egl_make_current)(
                    st.display,
                    EGL_NO_SURFACE,
                    EGL_NO_SURFACE,
                    EGL_NO_CONTEXT,
                );
                if st.window_surface != EGL_NO_SURFACE {
                    let _ = (self.fns.egl_destroy_surface)(st.display, st.window_surface);
                }
                if st.pbuffer_surface != EGL_NO_SURFACE {
                    let _ = (self.fns.egl_destroy_surface)(st.display, st.pbuffer_surface);
                }
                if st.context != EGL_NO_CONTEXT {
                    let _ = (self.fns.egl_destroy_context)(st.display, st.context);
                }
                let _ = (self.fns.egl_terminate)(st.display);
            }
            st.display = EGL_NO_DISPLAY;
            st.config = null_mut();
            st.context = EGL_NO_CONTEXT;
            st.pbuffer_surface = EGL_NO_SURFACE;
            st.window_surface = EGL_NO_SURFACE;
        }
        *st = Self::create_context(&self.fns)?;
        Ok(())
    }

    pub fn make_current(&self) -> Result<()> {
        let st = self.state.borrow();
        let surf = if st.window_surface != EGL_NO_SURFACE {
            st.window_surface
        } else {
            st.pbuffer_surface
        };
        if unsafe { (self.fns.egl_make_current)(st.display, surf, surf, st.context) } == EGL_FALSE {
            let err = unsafe { (self.fns.egl_get_error)() };
            if err == EGL_CONTEXT_LOST {
                return Err(PlatformError::ContextLost);
            }
            return Err(PlatformError::EglError(err));
        }
        Ok(())
    }

    pub fn swap(&self) -> Result<()> {
        let st = self.state.borrow();
        if st.window_surface == EGL_NO_SURFACE {
            return Ok(());
        }
        if unsafe { (self.fns.egl_swap_buffers)(st.display, st.window_surface) } == EGL_FALSE {
            let err = unsafe { (self.fns.egl_get_error)() };
            if err == EGL_CONTEXT_LOST {
                return Err(PlatformError::ContextLost);
            }
            if err != EGL_SUCCESS {
                return Err(PlatformError::EglError(err));
            }
        }
        Ok(())
    }

    pub fn set_vsync(&self, enabled: bool) {
        self.vsync.set(enabled);
        self.apply_vsync(enabled);
    }

    pub fn vsync(&self) -> bool {
        self.vsync.get()
    }

    fn apply_vsync(&self, enabled: bool) {
        let st = self.state.borrow();
        if st.display != EGL_NO_DISPLAY {
            unsafe {
                let _ = (self.fns.egl_swap_interval)(st.display, i32::from(enabled));
            }
        }
    }
}

impl Drop for AndroidEgl {
    fn drop(&mut self) {
        let st = self.state.get_mut();
        if st.display != EGL_NO_DISPLAY {
            unsafe {
                let _ = (self.fns.egl_make_current)(
                    st.display,
                    EGL_NO_SURFACE,
                    EGL_NO_SURFACE,
                    EGL_NO_CONTEXT,
                );
                if st.window_surface != EGL_NO_SURFACE {
                    let _ = (self.fns.egl_destroy_surface)(st.display, st.window_surface);
                }
                if st.pbuffer_surface != EGL_NO_SURFACE {
                    let _ = (self.fns.egl_destroy_surface)(st.display, st.pbuffer_surface);
                }
                if st.context != EGL_NO_CONTEXT {
                    let _ = (self.fns.egl_destroy_context)(st.display, st.context);
                }
                let _ = (self.fns.egl_terminate)(st.display);
            }
        }
    }
}
