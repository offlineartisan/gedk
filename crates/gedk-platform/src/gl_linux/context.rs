use super::framebuffer::{DmaBufFns, Gl};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use super::{Error, Result};
use std::ffi::{CStr, CString, c_char, c_int, c_void};

static EGL_DISPLAY_REFS: OnceLock<Mutex<HashMap<usize, usize>>> = OnceLock::new();

fn display_refs() -> &'static Mutex<HashMap<usize, usize>> {
    EGL_DISPLAY_REFS.get_or_init(|| Mutex::new(HashMap::new()))
}

type EglDisplay = *mut c_void;
type EglConfig = *mut c_void;
type EglContext = *mut c_void;
type EglSurface = *mut c_void;
type EglDevice = *mut c_void;
type EglBoolean = u32;
type EglInt = i32;
type EglEnum = u32;

const RTLD_NOW: c_int = 0x0002;
const RTLD_LOCAL: c_int = 0x0000;

const EGL_FALSE: EglBoolean = 0;
const EGL_NONE: EglInt = 0x3038;
const EGL_SURFACE_TYPE: EglInt = 0x3033;
const EGL_PBUFFER_BIT: EglInt = 0x0001;
const EGL_RENDERABLE_TYPE: EglInt = 0x3040;
const EGL_OPENGL_BIT: EglInt = 0x0008;
const EGL_RED_SIZE: EglInt = 0x3024;
const EGL_GREEN_SIZE: EglInt = 0x3023;
const EGL_BLUE_SIZE: EglInt = 0x3022;
const EGL_ALPHA_SIZE: EglInt = 0x3021;
const EGL_WIDTH: EglInt = 0x3057;
const EGL_HEIGHT: EglInt = 0x3056;
const EGL_OPENGL_API: EglEnum = 0x30A2;
const EGL_CONTEXT_MAJOR_VERSION: EglInt = 0x3098;
const EGL_CONTEXT_MINOR_VERSION: EglInt = 0x30FB;
const EGL_CONTEXT_OPENGL_PROFILE_MASK: EglInt = 0x30FD;
const EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT: EglInt = 0x0001;
const EGL_PLATFORM_DEVICE_EXT: EglEnum = 0x313F;
const EGL_PLATFORM_SURFACELESS_MESA: EglEnum = 0x31DD;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

#[allow(non_snake_case)]
struct EglFns {
    eglGetProcAddress: unsafe extern "C" fn(*const c_char) -> *const c_void,
    eglInitialize: unsafe extern "C" fn(EglDisplay, *mut EglInt, *mut EglInt) -> EglBoolean,
    eglTerminate: unsafe extern "C" fn(EglDisplay) -> EglBoolean,
    eglBindAPI: unsafe extern "C" fn(EglEnum) -> EglBoolean,
    eglChooseConfig: unsafe extern "C" fn(
        EglDisplay,
        *const EglInt,
        *mut EglConfig,
        EglInt,
        *mut EglInt,
    ) -> EglBoolean,
    eglCreateContext:
        unsafe extern "C" fn(EglDisplay, EglConfig, EglContext, *const EglInt) -> EglContext,
    eglDestroyContext: unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean,
    eglCreatePbufferSurface:
        unsafe extern "C" fn(EglDisplay, EglConfig, *const EglInt) -> EglSurface,
    eglDestroySurface: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
    eglMakeCurrent:
        unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> EglBoolean,
    eglGetCurrentContext: unsafe extern "C" fn() -> EglContext,
    eglGetCurrentDisplay: unsafe extern "C" fn() -> EglDisplay,
    eglGetCurrentSurface: unsafe extern "C" fn(EglEnum) -> EglSurface,
}

/// Owns a desktop OpenGL Core context (negotiating 4.6 -> 4.4 -> 3.3) and its EGL display reference.
/// Native handles enforce thread affinity (`!Send` and `!Sync`).
pub(super) struct NativeContext {
    #[cfg(test)]
    proc_address_loads: std::cell::Cell<usize>,
    egl_lib: *mut c_void,
    gl_lib: *mut c_void,
    fns: EglFns,
    pub(super) display: EglDisplay,
    #[cfg(feature = "x11")]
    pub(super) config: EglConfig,
    #[cfg(feature = "x11")]
    pub(super) has_pbuffer: bool,
    surface: EglSurface,
    pub(super) context: EglContext,
}

unsafe fn sym<T>(lib: *mut c_void, name: &CStr) -> Option<T> {
    let p = unsafe { dlsym(lib, name.as_ptr()) };
    if p.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute_copy(&p) })
    }
}

impl NativeContext {
    pub fn create() -> Result<Self> {
        let egl_lib = unsafe { dlopen(c"libEGL.so.1".as_ptr(), RTLD_NOW | RTLD_LOCAL) };
        if egl_lib.is_null() {
            return Err(Error(-1));
        }
        let gl_lib = unsafe { dlopen(c"libGL.so.1".as_ptr(), RTLD_NOW | RTLD_LOCAL) };

        let load_fns = || -> Option<EglFns> {
            unsafe {
                Some(EglFns {
                    eglGetProcAddress: sym(egl_lib, c"eglGetProcAddress")?,
                    eglInitialize: sym(egl_lib, c"eglInitialize")?,
                    eglTerminate: sym(egl_lib, c"eglTerminate")?,
                    eglBindAPI: sym(egl_lib, c"eglBindAPI")?,
                    eglChooseConfig: sym(egl_lib, c"eglChooseConfig")?,
                    eglCreateContext: sym(egl_lib, c"eglCreateContext")?,
                    eglDestroyContext: sym(egl_lib, c"eglDestroyContext")?,
                    eglCreatePbufferSurface: sym(egl_lib, c"eglCreatePbufferSurface")?,
                    eglDestroySurface: sym(egl_lib, c"eglDestroySurface")?,
                    eglMakeCurrent: sym(egl_lib, c"eglMakeCurrent")?,
                    eglGetCurrentContext: sym(egl_lib, c"eglGetCurrentContext")?,
                    eglGetCurrentDisplay: sym(egl_lib, c"eglGetCurrentDisplay")?,
                    eglGetCurrentSurface: sym(egl_lib, c"eglGetCurrentSurface")?,
                })
            }
        };
        let Some(fns) = load_fns() else {
            unsafe {
                if !gl_lib.is_null() {
                    dlclose(gl_lib);
                }
                dlclose(egl_lib);
            }
            return Err(Error(-2));
        };

        let get_platform_display: Option<
            unsafe extern "C" fn(EglEnum, *mut c_void, *const EglInt) -> EglDisplay,
        > = unsafe {
            let p = (fns.eglGetProcAddress)(c"eglGetPlatformDisplayEXT".as_ptr());
            if p.is_null() {
                None
            } else {
                Some(std::mem::transmute::<
                    *const c_void,
                    unsafe extern "C" fn(EglEnum, *mut c_void, *const EglInt) -> EglDisplay,
                >(p))
            }
        };
        let query_devices: Option<
            unsafe extern "C" fn(EglInt, *mut EglDevice, *mut EglInt) -> EglBoolean,
        > = unsafe {
            let p = (fns.eglGetProcAddress)(c"eglQueryDevicesEXT".as_ptr());
            if p.is_null() {
                None
            } else {
                Some(std::mem::transmute::<
                    *const c_void,
                    unsafe extern "C" fn(EglInt, *mut EglDevice, *mut EglInt) -> EglBoolean,
                >(p))
            }
        };

        let mut candidate_displays: Vec<EglDisplay> = Vec::new();
        if let (Some(qdev), Some(gpd)) = (query_devices, get_platform_display) {
            let mut devices: [EglDevice; 8] = [std::ptr::null_mut(); 8];
            let mut num_devices: EglInt = 0;
            let ok = unsafe {
                qdev(
                    devices.len() as EglInt,
                    devices.as_mut_ptr(),
                    &mut num_devices,
                )
            };
            if ok != EGL_FALSE && num_devices > 0 {
                for &dev in devices
                    .iter()
                    .take((num_devices as usize).min(devices.len()))
                {
                    let dpy = unsafe { gpd(EGL_PLATFORM_DEVICE_EXT, dev, std::ptr::null()) };
                    if !dpy.is_null() {
                        candidate_displays.push(dpy);
                    }
                }
            }
        }
        if let Some(gpd) = get_platform_display {
            let dpy = unsafe {
                gpd(
                    EGL_PLATFORM_SURFACELESS_MESA,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            if !dpy.is_null() {
                candidate_displays.push(dpy);
            }
        }

        let config_attribs_pbuffer = [
            EGL_SURFACE_TYPE,
            EGL_PBUFFER_BIT,
            EGL_RENDERABLE_TYPE,
            EGL_OPENGL_BIT,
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
        let config_attribs_surfaceless = [
            EGL_RENDERABLE_TYPE,
            EGL_OPENGL_BIT,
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
        let ctx_attrib_candidates: [[EglInt; 7]; 4] = [
            [
                EGL_CONTEXT_MAJOR_VERSION,
                4,
                EGL_CONTEXT_MINOR_VERSION,
                6,
                EGL_CONTEXT_OPENGL_PROFILE_MASK,
                EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
                EGL_NONE,
            ],
            [
                EGL_CONTEXT_MAJOR_VERSION,
                4,
                EGL_CONTEXT_MINOR_VERSION,
                4,
                EGL_CONTEXT_OPENGL_PROFILE_MASK,
                EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
                EGL_NONE,
            ],
            [
                EGL_CONTEXT_MAJOR_VERSION,
                4,
                EGL_CONTEXT_MINOR_VERSION,
                3,
                EGL_CONTEXT_OPENGL_PROFILE_MASK,
                EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
                EGL_NONE,
            ],
            [
                EGL_CONTEXT_MAJOR_VERSION,
                3,
                EGL_CONTEXT_MINOR_VERSION,
                3,
                EGL_CONTEXT_OPENGL_PROFILE_MASK,
                EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
                EGL_NONE,
            ],
        ];
        let pbuf_attribs = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];

        for display in candidate_displays {
            let mut refs = display_refs()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let key = display as usize;
            let already_held = refs.get(&key).copied().unwrap_or(0) > 0;
            let mut major: EglInt = 0;
            let mut minor: EglInt = 0;
            if unsafe { (fns.eglInitialize)(display, &mut major, &mut minor) } == EGL_FALSE {
                continue;
            }
            if unsafe { (fns.eglBindAPI)(EGL_OPENGL_API) } == EGL_FALSE {
                if !already_held {
                    unsafe { (fns.eglTerminate)(display) };
                }
                continue;
            }

            let mut config: EglConfig = std::ptr::null_mut();
            let mut num_cfg: EglInt = 0;
            let mut has_pbuffer = unsafe {
                (fns.eglChooseConfig)(
                    display,
                    config_attribs_pbuffer.as_ptr(),
                    &mut config,
                    1,
                    &mut num_cfg,
                ) != EGL_FALSE
                    && num_cfg > 0
            };
            if !has_pbuffer {
                let ok = unsafe {
                    (fns.eglChooseConfig)(
                        display,
                        config_attribs_surfaceless.as_ptr(),
                        &mut config,
                        1,
                        &mut num_cfg,
                    ) != EGL_FALSE
                        && num_cfg > 0
                };
                if !ok {
                    // Mesa's surfaceless EGL platform (notably on FreeBSD Mesa 26.2.2 llvmpipe)
                    // can return 0 configs for EGL_OPENGL_BIT while supporting
                    // EGL_KHR_no_config_context (`config = EGL_NO_CONFIG_KHR = NULL`).
                    config = std::ptr::null_mut();
                }
            }

            let mut context: EglContext = std::ptr::null_mut();
            for ctx_attribs in &ctx_attrib_candidates {
                context = unsafe {
                    (fns.eglCreateContext)(
                        display,
                        config,
                        std::ptr::null_mut(),
                        ctx_attribs.as_ptr(),
                    )
                };
                if !context.is_null() {
                    break;
                }
            }
            if context.is_null() {
                if !already_held {
                    unsafe { (fns.eglTerminate)(display) };
                }
                continue;
            }

            // Prefer surfaceless makeCurrent; fall back to 1x1 pbuffer when required.
            let mut surface: EglSurface = std::ptr::null_mut();
            let surfaceless_ok = unsafe {
                (fns.eglMakeCurrent)(display, std::ptr::null_mut(), std::ptr::null_mut(), context)
                    != EGL_FALSE
            };
            if !surfaceless_ok {
                if has_pbuffer {
                    surface = unsafe {
                        (fns.eglCreatePbufferSurface)(display, config, pbuf_attribs.as_ptr())
                    };
                }
                if surface.is_null()
                    || unsafe { (fns.eglMakeCurrent)(display, surface, surface, context) }
                        == EGL_FALSE
                {
                    has_pbuffer = false;
                    if !surface.is_null() {
                        unsafe { (fns.eglDestroySurface)(display, surface) };
                    }
                    unsafe {
                        (fns.eglDestroyContext)(display, context);
                        if !already_held {
                            (fns.eglTerminate)(display);
                        }
                    }
                    let _ = has_pbuffer;
                    continue;
                }
            }

            *refs.entry(key).or_insert(0) += 1;
            drop(refs);

            return Ok(Self {
                #[cfg(test)]
                proc_address_loads: std::cell::Cell::new(0),
                egl_lib,
                gl_lib,
                fns,
                display,
                #[cfg(feature = "x11")]
                config,
                #[cfg(feature = "x11")]
                has_pbuffer,
                surface,
                context,
            });
        }

        unsafe {
            if !gl_lib.is_null() {
                dlclose(gl_lib);
            }
            dlclose(egl_lib);
        }
        Err(Error(-3))
    }

    pub fn make_current(&self) -> Result<()> {
        self.make_current_with_surface(self.surface)
    }

    pub(crate) fn make_current_with_surface(&self, surface: EglSurface) -> Result<()> {
        if unsafe {
            (self.fns.eglGetCurrentContext)() == self.context
                && (self.fns.eglGetCurrentSurface)(0x3059) == surface
                && (self.fns.eglGetCurrentSurface)(0x305A) == surface
        } {
            return Ok(());
        }
        if unsafe { (self.fns.eglBindAPI)(EGL_OPENGL_API) } == EGL_FALSE {
            return Err(Error(-4));
        }
        if unsafe {
            (self.fns.eglGetCurrentContext)() == self.context
                && (self.fns.eglGetCurrentDisplay)() == self.display
                && (self.fns.eglGetCurrentSurface)(0x3059) == surface
                && (self.fns.eglGetCurrentSurface)(0x305A) == surface
        } {
            return Ok(());
        }
        let ok = unsafe { (self.fns.eglMakeCurrent)(self.display, surface, surface, self.context) };
        if ok == EGL_FALSE {
            Err(Error(-4))
        } else {
            Ok(())
        }
    }

    #[cfg(feature = "x11")]
    pub(crate) fn create_pbuffer_surface(&self) -> Result<Option<EglSurface>> {
        if !self.has_pbuffer {
            return Ok(None);
        }
        let attribs = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
        let surface = unsafe {
            (self.fns.eglCreatePbufferSurface)(self.display, self.config, attribs.as_ptr())
        };
        if surface.is_null() {
            Ok(None)
        } else {
            Ok(Some(surface))
        }
    }

    #[cfg(feature = "x11")]
    pub(crate) fn destroy_pbuffer_surface(&self, surface: EglSurface) {
        if surface.is_null() {
            return;
        }
        unsafe {
            (self.fns.eglBindAPI)(EGL_OPENGL_API);
            if (self.fns.eglGetCurrentDisplay)() == self.display
                && ((self.fns.eglGetCurrentSurface)(0x3059) == surface
                    || (self.fns.eglGetCurrentSurface)(0x305A) == surface)
            {
                let _ = (self.fns.eglMakeCurrent)(
                    self.display,
                    self.surface,
                    self.surface,
                    self.context,
                );
            }
            (self.fns.eglDestroySurface)(self.display, surface);
        }
    }

    /// Resolves a native entry point. The returned address is valid while this
    /// context lives; calling it requires the correct ABI and current context.
    pub fn get_proc_address(&self, name: &str) -> *const c_void {
        #[cfg(test)]
        self.proc_address_loads
            .set(self.proc_address_loads.get() + 1);
        let Ok(cname) = CString::new(name) else {
            return std::ptr::null();
        };
        let p = unsafe { (self.fns.eglGetProcAddress)(cname.as_ptr()) };
        if !p.is_null() {
            return p;
        }
        let native = unsafe { dlsym(self.egl_lib, cname.as_ptr()) };
        if !native.is_null() {
            return native;
        }
        if !self.gl_lib.is_null() {
            let p2 = unsafe { dlsym(self.gl_lib, cname.as_ptr()) };
            if !p2.is_null() {
                return p2;
            }
        }
        std::ptr::null()
    }
}

impl Drop for NativeContext {
    fn drop(&mut self) {
        let mut refs = display_refs()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = self.display as usize;
        let last_ref = match refs.get_mut(&key) {
            Some(count) if *count > 1 => {
                *count -= 1;
                false
            }
            Some(_) => {
                refs.remove(&key);
                true
            }
            None => true,
        };
        unsafe {
            (self.fns.eglBindAPI)(EGL_OPENGL_API);
            if (self.fns.eglGetCurrentContext)() == self.context {
                (self.fns.eglMakeCurrent)(
                    self.display,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
            }
            if !self.surface.is_null() {
                (self.fns.eglDestroySurface)(self.display, self.surface);
            }
            (self.fns.eglDestroyContext)(self.display, self.context);
            if last_ref {
                (self.fns.eglTerminate)(self.display);
            }
            if !self.gl_lib.is_null() {
                dlclose(self.gl_lib);
            }
            dlclose(self.egl_lib);
        }
        drop(refs);
    }
}

struct ContextInner {
    native: NativeContext,
    gl: Gl,
    dma_buf: Option<DmaBufFns>,
}

/// Shared ownership of a desktop Core context. Framebuffers retain a clone, so
/// renderers and swapchains can own both contexts and buffers without borrowing
/// themselves. Rc preserves the native context's thread affinity.
#[derive(Clone)]
pub struct Context {
    inner: Rc<ContextInner>,
}
impl Context {
    pub fn create() -> Result<Self> {
        let native = NativeContext::create()?;
        let gl = Gl::load(&native)?;
        let dma_buf = DmaBufFns::load(&native);
        Ok(Self {
            inner: Rc::new(ContextInner {
                native,
                gl,
                dma_buf,
            }),
        })
    }
    pub fn make_current(&self) -> Result<()> {
        self.inner.native.make_current()
    }
    #[cfg(feature = "x11")]
    pub(crate) fn make_current_with_surface(&self, surface: *mut c_void) -> Result<()> {
        self.inner.native.make_current_with_surface(surface)
    }
    #[cfg(feature = "x11")]
    pub(crate) fn create_pbuffer_surface(&self) -> Result<Option<PbufferSurface>> {
        Ok(self
            .inner
            .native
            .create_pbuffer_surface()?
            .map(|raw| PbufferSurface {
                ctx: self.clone(),
                raw,
            }))
    }
    /// Resolves a native entry point; the address remains valid while any clone
    /// of this context or any of its framebuffers is alive.
    pub fn get_proc_address(&self, name: &str) -> *const c_void {
        self.inner.native.get_proc_address(name)
    }
    #[cfg(test)]
    pub fn proc_address_loads(&self) -> usize {
        self.inner.native.proc_address_loads.get()
    }
    pub(super) fn gl(&self) -> &Gl {
        &self.inner.gl
    }
    pub(super) fn dma_buf(&self) -> Option<&DmaBufFns> {
        self.inner.dma_buf.as_ref()
    }
    pub(super) fn display(&self) -> *mut c_void {
        self.inner.native.display
    }
    pub(super) fn native_context(&self) -> *mut c_void {
        self.inner.native.context
    }
}

/// Owned 1x1 offscreen EGL pbuffer surface bound to a `Context`'s display.
#[cfg(feature = "x11")]
pub(crate) struct PbufferSurface {
    ctx: Context,
    raw: EglSurface,
}

#[cfg(feature = "x11")]
impl PbufferSurface {
    pub(crate) fn raw(&self) -> *mut c_void {
        self.raw
    }
}

#[cfg(feature = "x11")]
impl Drop for PbufferSurface {
    fn drop(&mut self) {
        self.ctx.inner.native.destroy_pbuffer_surface(self.raw);
    }
}
