//! One core context, switched between compatible DCs. VAOs remain valid across windows.
use super::*;
use std::ffi::CStr;
use windows_sys::Win32::Graphics::OpenGL::*;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

/// Restores the caller's thread-local WGL binding after independent offscreen work.
pub(crate) struct CurrentContext {
    dc: HDC,
    context: HGLRC,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
impl CurrentContext {
    pub fn save() -> Self {
        // SAFETY: query this thread's current binding; caller owns its lifetime until return.
        unsafe {
            Self {
                dc: wglGetCurrentDC(),
                context: wglGetCurrentContext(),
                _thread: std::marker::PhantomData,
            }
        }
    }
}
impl Drop for CurrentContext {
    fn drop(&mut self) {
        // SAFETY: guard stays on this thread; the caller's binding remains live through the call.
        unsafe {
            wglMakeCurrent(self.dc, self.context);
        }
    }
}

type Choose =
    unsafe extern "system" fn(HDC, *const i32, *const f32, u32, *mut i32, *mut u32) -> i32;
type Create = unsafe extern "system" fn(HDC, HGLRC, *const i32) -> HGLRC;
type Interval = unsafe extern "system" fn(i32) -> i32;

struct Drawable {
    hwnd: HWND,
    dc: HDC,
}
impl Drawable {
    fn new() -> Result<Self> {
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name().as_ptr(),
                wide("").as_ptr(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        if hwnd.is_null() {
            return Err(gl_error());
        }
        let dc = unsafe { GetDC(hwnd) };
        if dc.is_null() {
            unsafe {
                DestroyWindow(hwnd);
            }
            return Err(gl_error());
        }
        Ok(Self { hwnd, dc })
    }
}
impl Drop for Drawable {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(self.hwnd, self.dc);
            DestroyWindow(self.hwnd);
        }
    }
}

pub(crate) struct Wgl {
    // Retains a drawable even when every visible window has been destroyed.
    scratch: Drawable,
    context: HGLRC,
    pixel_format: i32,
    interval: Option<Interval>,
    applied_intervals: RefCell<HashMap<usize, bool>>,
}
impl Wgl {
    pub fn new() -> Result<Self> {
        let bootstrap = Drawable::new()?;
        let descriptor = descriptor();
        let format = unsafe { ChoosePixelFormat(bootstrap.dc, &descriptor) };
        if format == 0 || unsafe { SetPixelFormat(bootstrap.dc, format, &descriptor) } == 0 {
            return Err(gl_error());
        }
        let legacy = unsafe { wglCreateContext(bootstrap.dc) };
        if legacy.is_null() {
            return Err(gl_error());
        }
        if unsafe { wglMakeCurrent(bootstrap.dc, legacy) } == 0 {
            unsafe {
                wglDeleteContext(legacy);
            }
            return Err(gl_error());
        }
        let result = (|| {
            let choose_ptr = proc_address(c"wglChoosePixelFormatARB");
            let create_ptr = proc_address(c"wglCreateContextAttribsARB");
            if choose_ptr.is_null() || create_ptr.is_null() {
                return Err(PlatformError::EglError(-1));
            }
            let choose: Choose = unsafe { std::mem::transmute(choose_ptr) };
            let create: Create = unsafe { std::mem::transmute(create_ptr) };
            let scratch = Drawable::new()?;
            let attributes = [
                0x2001, 1, 0x2010, 1, 0x2011, 1, 0x2013, 0x202B, 0x2014, 32, 0x201B, 8, 0x2022, 24,
                0x2023, 8, 0,
            ];
            let mut pixel_format = 0;
            let mut count = 0;
            if unsafe {
                choose(
                    scratch.dc,
                    attributes.as_ptr(),
                    null(),
                    1,
                    &mut pixel_format,
                    &mut count,
                )
            } == 0
                || count == 0
            {
                return Err(gl_error());
            }
            let mut desc = descriptor;
            unsafe {
                DescribePixelFormat(
                    scratch.dc,
                    pixel_format,
                    size_of::<PIXELFORMATDESCRIPTOR>() as u32,
                    &mut desc,
                );
            }
            if unsafe { SetPixelFormat(scratch.dc, pixel_format, &desc) } == 0 {
                return Err(gl_error());
            }
            // Negotiate OpenGL 4.6 -> 4.4 -> 4.3 -> 3.3 Core so desktop GPUs expose persistent
            // SSBOs (4.4+) and compute culling (4.3+) while older drivers/Wine stay on 3.3 Core.
            let candidates = [
                [0x2091, 4, 0x2092, 6, 0x9126, 1, 0],
                [0x2091, 4, 0x2092, 4, 0x9126, 1, 0],
                [0x2091, 4, 0x2092, 3, 0x9126, 1, 0],
                [0x2091, 3, 0x2092, 3, 0x9126, 1, 0],
            ];
            let mut context = null_mut();
            for attribs in &candidates {
                context = unsafe { create(scratch.dc, null_mut(), attribs.as_ptr()) };
                if !context.is_null() {
                    break;
                }
            }
            if context.is_null() {
                return Err(gl_error());
            }
            Ok(Self {
                scratch,
                context,
                pixel_format,
                interval: None,
                applied_intervals: RefCell::new(HashMap::new()),
            })
        })();
        unsafe {
            wglMakeCurrent(null_mut(), null_mut());
            wglDeleteContext(legacy);
        }
        let mut result = result?;
        result.make_any_current()?;
        let interval = proc_address(c"wglSwapIntervalEXT");
        if !interval.is_null() {
            result.interval =
                Some(unsafe { std::mem::transmute::<*const c_void, Interval>(interval) });
        }
        Ok(result)
    }
    pub fn attach(&self, dc: HDC) -> Result<()> {
        let mut desc = descriptor();
        unsafe {
            DescribePixelFormat(
                dc,
                self.pixel_format,
                size_of::<PIXELFORMATDESCRIPTOR>() as u32,
                &mut desc,
            );
        }
        if unsafe { SetPixelFormat(dc, self.pixel_format, &desc) } == 0 {
            return Err(gl_error());
        }
        Ok(())
    }
    fn bind(&self, dc: HDC) -> Result<()> {
        // Hosts and offscreen renderers may have changed both the context and DC.
        if (unsafe { wglGetCurrentContext() } != self.context || unsafe { wglGetCurrentDC() } != dc)
            && unsafe { wglMakeCurrent(dc, self.context) } == 0
        {
            return Err(gl_error());
        }
        Ok(())
    }
    pub fn make_current(&self, dc: HDC, vsync: bool) -> Result<()> {
        self.bind(dc)?;
        let changed = self.applied_intervals.borrow().get(&(dc as usize)) != Some(&vsync);
        if let Some(interval) = self.interval
            && changed
        {
            if unsafe { interval(i32::from(vsync)) } == 0 {
                return Err(gl_error());
            }
            self.applied_intervals
                .borrow_mut()
                .insert(dc as usize, vsync);
        }
        Ok(())
    }
    pub fn make_any_current(&self) -> Result<()> {
        self.bind(self.scratch.dc)
    }
    pub fn swap(&self, dc: HDC, vsync: bool) -> Result<()> {
        self.make_current(dc, vsync)?;
        if unsafe { SwapBuffers(dc) } == 0 {
            return Err(gl_error());
        }
        Ok(())
    }
    pub fn release(&self, dc: HDC) {
        self.applied_intervals.borrow_mut().remove(&(dc as usize));
        if unsafe { wglGetCurrentDC() } == dc {
            let _ = self.make_any_current();
        }
    }
}
impl Drop for Wgl {
    fn drop(&mut self) {
        unsafe {
            if wglGetCurrentContext() == self.context {
                wglMakeCurrent(null_mut(), null_mut());
            }
            wglDeleteContext(self.context);
        }
    }
}
fn descriptor() -> PIXELFORMATDESCRIPTOR {
    PIXELFORMATDESCRIPTOR {
        nSize: size_of::<PIXELFORMATDESCRIPTOR>() as u16,
        nVersion: 1,
        dwFlags: PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER,
        iPixelType: PFD_TYPE_RGBA,
        cColorBits: 32,
        cAlphaBits: 8,
        cDepthBits: 24,
        cStencilBits: 8,
        ..Default::default()
    }
}
pub(crate) fn proc_address(name: &CStr) -> *const c_void {
    let address = unsafe { wglGetProcAddress(name.as_ptr().cast()) }
        .map(|f| f as *const c_void)
        .unwrap_or(null());
    if !address.is_null() && ![1usize, 2, 3, usize::MAX].contains(&(address as usize)) {
        return address;
    }
    // LoadLibrary's reference intentionally lasts for the process: GL function tables outlive
    // individual contexts, including independent offscreen renderers.
    static OPENGL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let module =
        *OPENGL.get_or_init(|| unsafe { LoadLibraryW(wide("opengl32.dll").as_ptr()) as usize });
    if module == 0 {
        return null();
    }
    unsafe { GetProcAddress(module as _, name.as_ptr().cast()) }
        .map_or(null(), |f| f as *const c_void)
}

fn gl_error() -> PlatformError {
    let code = unsafe { GetLastError() };
    PlatformError::EglError(if code == 0 { -1 } else { code as i32 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static INTERVAL_CALLS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "system" fn interval(_: i32) -> i32 {
        INTERVAL_CALLS.fetch_add(1, Ordering::Relaxed);
        1
    }
    #[test]
    fn swap_interval_changes_only_with_drawable_policy() {
        register_class().unwrap();
        let mut graphics = Wgl::new().unwrap();
        graphics.interval = Some(interval);
        let first = Drawable::new().unwrap();
        let second = Drawable::new().unwrap();
        graphics.attach(first.dc).unwrap();
        graphics.attach(second.dc).unwrap();
        graphics.make_current(first.dc, true).unwrap();
        graphics.make_current(first.dc, true).unwrap();
        graphics.swap(first.dc, true).unwrap();
        assert_eq!(INTERVAL_CALLS.load(Ordering::Relaxed), 1);
        graphics.make_any_current().unwrap();
        graphics.make_current(first.dc, true).unwrap();
        assert_eq!(INTERVAL_CALLS.load(Ordering::Relaxed), 1);
        graphics.make_current(first.dc, false).unwrap();
        assert_eq!(INTERVAL_CALLS.load(Ordering::Relaxed), 2);
        graphics.make_current(second.dc, true).unwrap();
        graphics.make_current(first.dc, false).unwrap();
        assert_eq!(INTERVAL_CALLS.load(Ordering::Relaxed), 3);
        graphics.release(first.dc);
        graphics.release(second.dc);
    }
}
