use super::{Error, Result};
use std::ffi::{c_char, c_int, c_void};

unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(lib: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(lib: *mut c_void) -> c_int;
}

/// Borrowed native context identity captured while its owner is alive. Does not
/// retain a window surface: cleanup can bind the context after that window closes.
/// The raw handles keep this value on the creating thread.
pub struct Binding {
    library: *mut c_void,
    display: *mut c_void,
    context: *mut c_void,
    api: u32,
    get_display: unsafe extern "C" fn() -> *mut c_void,
    get_context: unsafe extern "C" fn() -> *mut c_void,
    bind_api: unsafe extern "C" fn(u32) -> u32,
    make_current: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> u32,
}
impl Binding {
    /// # Safety
    /// The current EGL context/display must remain alive until the last use of
    /// `make_any_current`. The caller owns their lifecycle and thread affinity.
    pub unsafe fn capture() -> Result<Self> {
        let library = unsafe { dlopen(c"libEGL.so.1".as_ptr(), 2) };
        if library.is_null() {
            return Err(Error(-10));
        }
        let load = |name: &std::ffi::CStr| unsafe { dlsym(library, name.as_ptr()) };
        let pointers = [
            load(c"eglGetCurrentDisplay"),
            load(c"eglGetCurrentContext"),
            load(c"eglMakeCurrent"),
            load(c"eglQueryAPI"),
            load(c"eglBindAPI"),
            load(c"eglQueryContext"),
        ];
        if pointers.iter().any(|p| p.is_null()) {
            unsafe {
                dlclose(library);
            }
            return Err(Error(-11));
        }
        unsafe {
            let get_display: unsafe extern "C" fn() -> *mut c_void =
                std::mem::transmute(pointers[0]);
            let get_context: unsafe extern "C" fn() -> *mut c_void =
                std::mem::transmute(pointers[1]);
            let query_api: unsafe extern "C" fn() -> u32 = std::mem::transmute(pointers[3]);
            let display = get_display();
            let context = get_context();
            if display.is_null() || context.is_null() {
                dlclose(library);
                return Err(Error(-12));
            }
            let query_context: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                i32,
                *mut i32,
            ) -> u32 = std::mem::transmute(pointers[5]);
            let mut api = 0;
            if query_context(display, context, 0x3097, &mut api) == 0 {
                api = query_api() as i32;
            }
            Ok(Self {
                library,
                display,
                context,
                api: api as u32,
                get_display,
                get_context,
                make_current: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> u32,
                >(pointers[2]),
                bind_api: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32) -> u32>(
                    pointers[4],
                ),
            })
        }
    }
    /// The captured context's EGL client API, independent of the thread's
    /// eglBindAPI setting at capture time.
    pub fn client_api(&self) -> u32 {
        self.api
    }

    /// Keeps an already-current context and its live window surfaces intact.
    /// Otherwise, rebinds the captured context without a window surface.
    ///
    /// # Safety
    /// The context and display captured by this binding must still be alive.
    pub unsafe fn make_any_current(&self) -> Result<()> {
        unsafe {
            if (self.bind_api)(self.api) == 0 {
                return Err(Error(-13));
            }
            if (self.get_display)() == self.display && (self.get_context)() == self.context {
                return Ok(());
            }
            if (self.make_current)(
                self.display,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                self.context,
            ) != 0
            {
                Ok(())
            } else {
                Err(Error(-13))
            }
        }
    }
}
impl Drop for Binding {
    fn drop(&mut self) {
        unsafe {
            dlclose(self.library);
        }
    }
}
