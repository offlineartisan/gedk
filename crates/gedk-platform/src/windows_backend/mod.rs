//! UI-thread Win32 ownership. No Godot display objects or native callback trampoline.
mod ime;
mod keys;
pub(crate) mod wgl;

use crate::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub(super) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub(super) fn last_error() -> PlatformError {
    PlatformError::Io(std::io::Error::last_os_error())
}
fn checked(value: i32) -> Result<()> {
    if value == 0 {
        Err(last_error())
    } else {
        Ok(())
    }
}
fn class_name() -> &'static [u16] {
    static NAME: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    NAME.get_or_init(|| wide("GedkRustWindow"))
}
pub(crate) fn register_class() -> Result<()> {
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *REGISTERED.get_or_init(|| unsafe {
        let class = WNDCLASSW {
            style: CS_OWNDC | CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            hInstance: GetModuleHandleW(null()),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class_name().as_ptr(),
            ..Default::default()
        };
        RegisterClassW(&class) != 0
    }) {
        Ok(())
    } else {
        Err(last_error())
    }
}

pub(crate) struct Wake {
    handle: HANDLE,
    closed: AtomicBool,
}
// SAFETY: a kernel event may be signaled and closed from any thread. Arc retains it
// until all callers have returned; shutdown only changes the atomic and signals it.
unsafe impl Send for Wake {}
unsafe impl Sync for Wake {}
impl Wake {
    fn new() -> Result<Self> {
        let handle = unsafe { CreateEventW(null(), 0, 0, null()) };
        if handle.is_null() {
            return Err(last_error());
        }
        Ok(Self {
            handle,
            closed: AtomicBool::new(false),
        })
    }
    pub fn wake(&self) {
        if !self.closed.load(Ordering::Acquire) {
            unsafe {
                SetEvent(self.handle);
            }
        }
    }
    fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        unsafe {
            SetEvent(self.handle);
        }
    }
}
impl Drop for Wake {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

struct Shared {
    events: RefCell<Vec<PlatformEvent>>,
    extended: Cell<bool>,
    cursor: Cell<HCURSOR>,
    mouse: Cell<MouseMode>,
    appearance: Cell<Appearance>,
}
struct NativeWindow {
    id: WindowId,
    hwnd: Cell<HWND>,
    dc: Cell<HDC>,
    graphics: Option<Rc<wgl::Wgl>>,
    shared: Rc<Shared>,
    explicit_destroy: Cell<bool>,
    foreign: bool,
    flags: Cell<WindowFlags>,
    min: Cell<(u32, u32)>,
    max: Cell<(u32, u32)>,
    fullscreen: Cell<Option<WindowMode>>,
    restore: Cell<RECT>,
    vsync: Cell<bool>,
    previous: Cell<WindowMetrics>,
    pointer: Cell<Option<(f32, f32)>>,
    buttons: Cell<u32>,
    surrogate: Cell<Option<u16>>,
    ime: ime::Ime,
    icon: Cell<HICON>,
}
impl NativeWindow {
    fn push(&self, event: PlatformEvent) {
        self.shared.events.borrow_mut().push(event);
    }
    fn metrics(&self) -> WindowMetrics {
        let mut r = RECT::default();
        unsafe {
            GetClientRect(self.hwnd.get(), &mut r);
        }
        let scale = unsafe { GetDpiForWindow(self.hwnd.get()) }.max(96) as f32 / 96.;
        let physical_size = (
            (r.right - r.left).max(1) as u32,
            (r.bottom - r.top).max(1) as u32,
        );
        WindowMetrics::new(
            physical_size,
            (
                ((physical_size.0 as f32 / scale).round() as u32).max(1),
                ((physical_size.1 as f32 / scale).round() as u32).max(1),
            ),
            scale,
        )
    }
    fn metric_events(&self) {
        let m = self.metrics();
        let old = self.previous.replace(m);
        if (m.scale_factor - old.scale_factor).abs() > 0.0001 {
            self.push(PlatformEvent::WindowScaleChanged {
                window_id: self.id,
                physical_size: m.physical_size,
                logical_size: m.logical_size,
                scale_factor: m.scale_factor,
            });
        }
        if m.physical_size != old.physical_size || m.logical_size != old.logical_size {
            self.push(PlatformEvent::WindowResized {
                window_id: self.id,
                physical_size: m.physical_size,
                logical_size: m.logical_size,
                scale_factor: m.scale_factor,
            });
        }
    }
    fn local(&self, lparam: LPARAM) -> (f32, f32) {
        let s = self.metrics().scale_factor;
        (
            (lparam as u16 as i16) as f32 / s,
            ((lparam >> 16) as u16 as i16) as f32 / s,
        )
    }
}
impl Drop for NativeWindow {
    fn drop(&mut self) {
        if !self.icon.get().is_null() {
            unsafe {
                DestroyIcon(self.icon.get());
            }
        }
    }
}

pub(crate) struct WindowsBackend {
    host_pumped: bool,
    windows: RefCell<BTreeMap<i32, Rc<NativeWindow>>>,
    external: RefCell<HashSet<i32>>,
    next: Cell<i32>,
    graphics: Option<Rc<wgl::Wgl>>,
    graphics_error: i32,
    shared: Rc<Shared>,
    pub wake: Arc<Wake>,
    cursor_shape: Cell<CursorShape>,
    custom_cursors: RefCell<HashMap<CursorShape, HCURSOR>>,
    keep_on: Cell<bool>,
    dialogs: dialogs::Dialogs,
    default_icon: RefCell<Option<(u32, u32, Vec<u8>)>>,
}
impl WindowsBackend {
    pub fn new(config: &PlatformConfig) -> Result<Rc<Self>> {
        // A plug-in must not change its host's process policy. A thread override grants
        // PMv2 coordinates to our HWNDs even when the host selected another policy.
        if !config.host_pumped {
            unsafe {
                SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            }
        }
        register_class()?;
        Self::with_graphics(config, wgl::Wgl::new())
    }
    fn with_graphics(config: &PlatformConfig, graphics: Result<wgl::Wgl>) -> Result<Rc<Self>> {
        let (graphics, graphics_error) = match graphics {
            Ok(graphics) => (Some(Rc::new(graphics)), 0),
            Err(PlatformError::EglError(code)) => (None, code),
            Err(error) => return Err(error),
        };
        let result = Rc::new(Self {
            host_pumped: config.host_pumped,
            windows: RefCell::new(BTreeMap::new()),
            external: RefCell::new(HashSet::new()),
            next: Cell::new(1),
            graphics,
            graphics_error,
            shared: Rc::new(Shared {
                events: RefCell::new(Vec::new()),
                extended: Cell::new(false),
                cursor: Cell::new(unsafe { LoadCursorW(null_mut(), IDC_ARROW) }),
                mouse: Cell::new(MouseMode::Visible),
                appearance: Cell::new(desktop::system_appearance()),
            }),
            wake: Arc::new(Wake::new()?),
            cursor_shape: Cell::new(CursorShape::Arrow),
            custom_cursors: RefCell::new(HashMap::new()),
            keep_on: Cell::new(false),
            dialogs: dialogs::Dialogs::new(),
            default_icon: RefCell::new(None),
        });
        if config.primary_window_mode != PrimaryWindowMode::Hidden {
            result.create_with_id(
                WindowId::PRIMARY,
                &WindowConfig {
                    title: config.title.clone(),
                    width: if config.width == 0 { 640 } else { config.width },
                    height: if config.height == 0 {
                        480
                    } else {
                        config.height
                    },
                    flags: if config.resizable {
                        WindowFlags::RESIZABLE
                    } else {
                        WindowFlags::empty()
                    },
                    ..Default::default()
                },
            )?;
        }
        Ok(result)
    }
    fn window(&self, id: WindowId) -> Result<Rc<NativeWindow>> {
        self.windows
            .borrow()
            .get(&id.0)
            .filter(|w| !w.hwnd.get().is_null())
            .cloned()
            .ok_or(PlatformError::InvalidWindow(id.0))
    }
    pub fn hwnd(&self, id: WindowId) -> Result<HWND> {
        Ok(self.window(id)?.hwnd.get())
    }
    pub fn ids(&self) -> Vec<WindowId> {
        self.windows
            .borrow()
            .values()
            .filter(|w| !w.hwnd.get().is_null())
            .map(|w| w.id)
            .collect()
    }
    pub fn create(&self, config: &WindowConfig) -> Result<WindowId> {
        let id = WindowId(self.next.get());
        self.next
            .set(id.0.checked_add(1).ok_or(PlatformError::Internal)?);
        if let Err(error) = self.create_with_id(id, config) {
            let window = self.windows.borrow_mut().remove(&id.0);
            if let Some(window) = window {
                window.explicit_destroy.set(true);
                unsafe {
                    DestroyWindow(window.hwnd.get());
                }
            }
            return Err(error);
        }
        Ok(id)
    }
    fn create_with_id(&self, id: WindowId, config: &WindowConfig) -> Result<()> {
        let parent = match config.foreign_parent {
            Some(ForeignParent::Win32(handle)) => {
                if unsafe { IsWindow(handle) } == 0 {
                    return Err(PlatformError::InvalidWindowConfig(
                        "invalid foreign HWND".into(),
                    ));
                }
                handle
            }
            Some(_) => {
                return Err(PlatformError::InvalidWindowConfig(
                    "expected Win32 parent".into(),
                ));
            }
            None => config
                .parent
                .map(|p| self.hwnd(p))
                .transpose()?
                .unwrap_or(null_mut()),
        };
        let foreign = config.foreign_parent.is_some();
        let (style, exstyle) = styles(config.flags, foreign);
        let window = Rc::new(NativeWindow {
            id,
            hwnd: Cell::new(null_mut()),
            dc: Cell::new(null_mut()),
            graphics: self.graphics.as_ref().map(Rc::clone),
            shared: Rc::clone(&self.shared),
            explicit_destroy: Cell::new(false),
            foreign,
            flags: Cell::new(config.flags),
            min: Cell::new((0, 0)),
            max: Cell::new((0, 0)),
            fullscreen: Cell::new(None),
            restore: Cell::new(RECT::default()),
            vsync: Cell::new(true),
            previous: Cell::new(WindowMetrics::new((1, 1), (1, 1), 1.)),
            pointer: Cell::new(None),
            buttons: Cell::new(0),
            surrogate: Cell::new(None),
            ime: ime::Ime::new()?,
            icon: Cell::new(null_mut()),
        });
        let dpi_context = DpiContext::new();
        let dpi = if parent.is_null() {
            unsafe { GetDpiForSystem() }
        } else {
            unsafe { GetDpiForWindow(parent) }
        }
        .max(96);
        let mut r = RECT {
            right: (((if config.width == 0 { 320 } else { config.width }) as f64) * dpi as f64
                / 96.)
                .round() as i32,
            bottom: (((if config.height == 0 {
                240
            } else {
                config.height
            }) as f64)
                * dpi as f64
                / 96.)
                .round() as i32,
            ..Default::default()
        };
        unsafe {
            AdjustWindowRectExForDpi(&mut r, style, 0, exstyle, dpi);
        }
        let mut pos = POINT {
            x: if foreign { 0 } else { CW_USEDEFAULT },
            y: if foreign { 0 } else { CW_USEDEFAULT },
        };
        if let Some(anchor) = config.anchor {
            let scale = dpi as f32 / 96.;
            pos = POINT {
                x: (anchor.x * scale).round() as i32,
                y: ((anchor.y + anchor.height) * scale).round() as i32,
            };
            unsafe {
                ClientToScreen(parent, &mut pos);
            }
        }
        let hwnd = unsafe {
            CreateWindowExW(
                exstyle,
                class_name().as_ptr(),
                wide(&config.title).as_ptr(),
                style,
                pos.x,
                pos.y,
                r.right - r.left,
                r.bottom - r.top,
                parent,
                null_mut(),
                GetModuleHandleW(null()),
                Rc::as_ptr(&window).cast(),
            )
        };
        drop(dpi_context);
        if hwnd.is_null() {
            return Err(last_error());
        }
        let dc = unsafe { GetDC(hwnd) };
        window.dc.set(dc);
        if let Some(graphics) = &self.graphics
            && let Err(error) = graphics.attach(dc)
        {
            window.explicit_destroy.set(true);
            unsafe {
                DestroyWindow(hwnd);
            }
            return Err(error);
        }
        window.ime.attach(hwnd);
        window.previous.set(window.metrics());
        self.windows.borrow_mut().insert(id.0, window);
        self.dark_mode(hwnd);
        if config.flags.contains(WindowFlags::TRANSPARENT) {
            self.transparency(id, true)?;
        }
        let icon = self.default_icon.borrow().clone();
        if let Some((width, height, pixels)) = icon {
            self.set_icon(id, width, height, &pixels)?;
        }
        Ok(())
    }
    // Registration happens between creation and show, so the first WM_GETOBJECT can
    // synchronously activate the authoritative Rust tree through SubclassingAdapter.
    pub fn show(&self, id: WindowId) -> Result<()> {
        let window = self.window(id)?;
        unsafe {
            ShowWindow(
                window.hwnd.get(),
                if window.flags.get().contains(WindowFlags::NO_FOCUS) {
                    SW_SHOWNOACTIVATE
                } else {
                    SW_SHOW
                },
            );
        }
        Ok(())
    }
    pub fn destroy(&self, id: WindowId) -> Result<()> {
        if id == WindowId::PRIMARY {
            return Err(PlatformError::CannotDestroyPrimaryWindow);
        }
        if self.external.borrow_mut().remove(&id.0) {
            self.windows.borrow_mut().remove(&id.0);
            return Ok(());
        }
        let externally_destroyed =
            self.windows.borrow().get(&id.0).is_some_and(|window| {
                window.hwnd.get().is_null() && !window.explicit_destroy.get()
            });
        if externally_destroyed {
            self.windows.borrow_mut().remove(&id.0);
            return Ok(());
        }
        let window = self.window(id)?;
        window.explicit_destroy.set(true);
        checked(unsafe { DestroyWindow(window.hwnd.get()) })?;
        self.windows.borrow_mut().remove(&id.0);
        Ok(())
    }
    pub fn set_title(&self, id: WindowId, title: &str) -> Result<()> {
        checked(unsafe { SetWindowTextW(self.hwnd(id)?, wide(title).as_ptr()) })
    }
    pub fn metrics(&self, id: WindowId) -> Result<WindowMetrics> {
        Ok(self.window(id)?.metrics())
    }
    pub fn set_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(PlatformError::InvalidArgument(
                "window size must be positive".into(),
            ));
        }
        let window = self.window(id)?;
        let hwnd = window.hwnd.get();
        let scale = window.metrics().scale_factor;
        let mut r = RECT {
            right: (width as f32 * scale).round() as i32,
            bottom: (height as f32 * scale).round() as i32,
            ..Default::default()
        };
        unsafe {
            AdjustWindowRectExForDpi(
                &mut r,
                GetWindowLongPtrW(hwnd, GWL_STYLE) as u32,
                0,
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
                GetDpiForWindow(hwnd),
            );
        }
        checked(unsafe {
            SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        })
    }
    pub fn position(&self, id: WindowId) -> Result<(i32, i32)> {
        let window = self.window(id)?;
        let mut r = RECT::default();
        checked(unsafe { GetWindowRect(window.hwnd.get(), &mut r) })?;
        let mut p = POINT {
            x: r.left,
            y: r.top,
        };
        if window.foreign {
            unsafe {
                ScreenToClient(GetParent(window.hwnd.get()), &mut p);
            }
        }
        Ok((p.x, p.y))
    }
    pub fn set_position(&self, id: WindowId, x: i32, y: i32) -> Result<()> {
        checked(unsafe {
            SetWindowPos(
                self.hwnd(id)?,
                null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        })
    }
    pub fn min_size(&self, id: WindowId) -> Result<(u32, u32)> {
        Ok(self.window(id)?.min.get())
    }
    pub fn max_size(&self, id: WindowId) -> Result<(u32, u32)> {
        Ok(self.window(id)?.max.get())
    }
    pub fn set_min_size(&self, id: WindowId, w: u32, h: u32) -> Result<()> {
        self.window(id)?.min.set((w, h));
        Ok(())
    }
    pub fn set_max_size(&self, id: WindowId, w: u32, h: u32) -> Result<()> {
        self.window(id)?.max.set((w, h));
        Ok(())
    }
    pub fn mode(&self, id: WindowId) -> Result<WindowMode> {
        let w = self.window(id)?;
        Ok(if let Some(mode) = w.fullscreen.get() {
            mode
        } else if unsafe { IsIconic(w.hwnd.get()) } != 0 {
            WindowMode::Minimized
        } else if unsafe { IsZoomed(w.hwnd.get()) } != 0 {
            WindowMode::Maximized
        } else {
            WindowMode::Windowed
        })
    }
    pub fn set_mode(&self, id: WindowId, mode: WindowMode) -> Result<()> {
        let w = self.window(id)?;
        let hwnd = w.hwnd.get();
        let fullscreen = matches!(
            mode,
            WindowMode::Fullscreen | WindowMode::ExclusiveFullscreen
        );
        if w.fullscreen.replace(fullscreen.then_some(mode)).is_some() != fullscreen {
            if fullscreen {
                let mut r = RECT::default();
                unsafe {
                    GetWindowRect(hwnd, &mut r);
                }
                w.restore.set(r);
                let mut monitor = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                unsafe {
                    GetMonitorInfoW(
                        MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                        &mut monitor,
                    );
                    SetWindowLongPtrW(
                        hwnd,
                        GWL_STYLE,
                        (WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN) as isize,
                    );
                }
                let r = monitor.rcMonitor;
                checked(unsafe {
                    SetWindowPos(
                        hwnd,
                        HWND_TOP,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_FRAMECHANGED | SWP_NOACTIVATE,
                    )
                })?;
            } else {
                let r = w.restore.get();
                unsafe {
                    SetWindowLongPtrW(hwnd, GWL_STYLE, styles(w.flags.get(), w.foreign).0 as isize);
                }
                checked(unsafe {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                })?;
            }
        }
        unsafe {
            ShowWindow(
                hwnd,
                match mode {
                    WindowMode::Minimized => SW_MINIMIZE,
                    WindowMode::Maximized => SW_MAXIMIZE,
                    WindowMode::Windowed => SW_RESTORE,
                    _ => SW_SHOW,
                },
            );
        }
        Ok(())
    }
    pub fn flag(&self, id: WindowId, flag: WindowFlags) -> Result<bool> {
        validate_flag(flag)?;
        Ok(self.window(id)?.flags.get().contains(flag))
    }
    pub fn set_flag(&self, id: WindowId, flag: WindowFlags, enabled: bool) -> Result<()> {
        validate_flag(flag)?;
        let w = self.window(id)?;
        let mut flags = w.flags.get();
        flags.set(flag, enabled);
        w.flags.set(flags);
        let (mut style, exstyle) = styles(flags, w.foreign);
        if w.fullscreen.get().is_some() {
            style = WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS;
        }
        let visible = unsafe { GetWindowLongPtrW(w.hwnd.get(), GWL_STYLE) as u32 } & WS_VISIBLE;
        unsafe {
            SetWindowLongPtrW(w.hwnd.get(), GWL_STYLE, (style | visible) as isize);
            SetWindowLongPtrW(w.hwnd.get(), GWL_EXSTYLE, exstyle as isize);
        }
        if flag == WindowFlags::TRANSPARENT {
            self.transparency(id, enabled)?;
        }
        checked(unsafe {
            SetWindowPos(
                w.hwnd.get(),
                if flags.contains(WindowFlags::ALWAYS_ON_TOP) {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        })
    }
    pub fn activate(&self, id: WindowId) -> Result<()> {
        let hwnd = self.hwnd(id)?;
        unsafe {
            SetForegroundWindow(GetAncestor(hwnd, GA_ROOT));
            SetFocus(hwnd);
        }
        Ok(())
    }
    pub fn focused(&self, id: WindowId) -> Result<bool> {
        Ok(unsafe { GetFocus() } == self.hwnd(id)?)
    }
    pub fn attention(&self, id: WindowId) -> Result<()> {
        let f = FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>() as u32,
            hwnd: self.hwnd(id)?,
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 3,
            dwTimeout: 0,
        };
        unsafe {
            FlashWindowEx(&f);
        }
        Ok(())
    }
    pub fn drag(&self, id: WindowId, edge: Option<WindowResizeEdge>) -> Result<()> {
        let hit = match edge {
            None => HTCAPTION,
            Some(WindowResizeEdge::TopLeft) => HTTOPLEFT,
            Some(WindowResizeEdge::Top) => HTTOP,
            Some(WindowResizeEdge::TopRight) => HTTOPRIGHT,
            Some(WindowResizeEdge::Left) => HTLEFT,
            Some(WindowResizeEdge::Right) => HTRIGHT,
            Some(WindowResizeEdge::BottomLeft) => HTBOTTOMLEFT,
            Some(WindowResizeEdge::Bottom) => HTBOTTOM,
            Some(WindowResizeEdge::BottomRight) => HTBOTTOMRIGHT,
        };
        unsafe {
            ReleaseCapture();
            SendMessageW(self.hwnd(id)?, WM_NCLBUTTONDOWN, hit as usize, 0);
        }
        Ok(())
    }
    fn graphics(&self) -> Result<&wgl::Wgl> {
        self.graphics
            .as_deref()
            .ok_or(PlatformError::EglError(self.graphics_error))
    }
    pub fn make_any_current(&self) -> Result<()> {
        self.graphics()?.make_any_current()
    }
    pub fn make_current(&self, id: WindowId) -> Result<()> {
        let w = self.window(id)?;
        self.graphics()?.make_current(w.dc.get(), w.vsync.get())
    }
    pub fn swap(&self, id: WindowId) -> Result<()> {
        let w = self.window(id)?;
        self.graphics()?.swap(w.dc.get(), w.vsync.get())
    }
    pub fn set_vsync(&self, id: WindowId, enabled: bool) -> Result<()> {
        self.window(id)?.vsync.set(enabled);
        if self.graphics.is_some() {
            self.make_current(id)?;
        }
        Ok(())
    }
    pub fn vsync(&self, id: WindowId) -> Result<bool> {
        Ok(self.window(id)?.vsync.get())
    }
    pub fn set_ime_active(&self, id: WindowId, active: bool) -> Result<()> {
        let w = self.window(id)?;
        if !active {
            w.ime.cancel(&w);
        }
        w.ime.set_active(w.hwnd.get(), active);
        Ok(())
    }
    pub fn set_ime_rect(&self, id: WindowId, rect: Rect) -> Result<()> {
        let w = self.window(id)?;
        w.ime.set_rect(rect, w.metrics().scale_factor);
        Ok(())
    }
    pub fn set_extended(&self, enabled: bool) {
        self.shared.extended.set(enabled);
    }
    pub fn poll(&self) -> Vec<PlatformEvent> {
        if !self.host_pumped {
            let mut msg = MSG::default();
            // Win32 synthesizes motion during PeekMessage. Drain discrete events fully
            // (including the WM_CHAR posted by TranslateMessage), but take each motion
            // class only once so continuous pointer input cannot monopolize the UI.
            unsafe {
                loop {
                    let found =
                        PeekMessageW(&mut msg, null_mut(), 0, WM_NCMOUSEMOVE - 1, PM_REMOVE) != 0
                            || PeekMessageW(
                                &mut msg,
                                null_mut(),
                                WM_NCMOUSEMOVE + 1,
                                WM_INPUT - 1,
                                PM_REMOVE,
                            ) != 0
                            || PeekMessageW(
                                &mut msg,
                                null_mut(),
                                WM_INPUT + 1,
                                WM_MOUSEMOVE - 1,
                                PM_REMOVE,
                            ) != 0
                            || PeekMessageW(
                                &mut msg,
                                null_mut(),
                                WM_MOUSEMOVE + 1,
                                u32::MAX,
                                PM_REMOVE,
                            ) != 0;
                    if !found {
                        break;
                    }
                    self.dispatch_message(&msg);
                }
                for kind in [WM_NCMOUSEMOVE, WM_INPUT, WM_MOUSEMOVE] {
                    if PeekMessageW(&mut msg, null_mut(), kind, kind, PM_REMOVE) != 0 {
                        self.dispatch_message(&msg);
                    }
                }
            }
        }
        let windows: Vec<_> = self.windows.borrow().values().cloned().collect();
        for window in windows {
            if window.hwnd.get().is_null() {
                if !window.explicit_destroy.get() {
                    self.external.borrow_mut().insert(window.id.0);
                    self.windows.borrow_mut().remove(&window.id.0);
                }
            } else {
                window.metric_events();
            }
        }
        let mut events = std::mem::take(&mut *self.shared.events.borrow_mut());
        events.extend(self.dialogs.take());
        events
    }
    fn dispatch_message(&self, msg: &MSG) {
        if msg.message == WM_QUIT {
            self.shared
                .events
                .borrow_mut()
                .push(PlatformEvent::WindowCloseRequested {
                    window_id: WindowId::PRIMARY,
                });
        } else {
            unsafe {
                TranslateMessage(msg);
                DispatchMessageW(msg);
            }
        }
    }
    pub fn wait(&self, timeout: Option<Duration>, cpp_wake: *mut c_void) -> Result<()> {
        if !self.shared.events.borrow().is_empty() || self.dialogs.pending() {
            return Ok(());
        }
        let ms = timeout.map_or(u32::MAX, |t| {
            t.as_millis().min((u32::MAX - 1) as u128) as u32
        });
        let handles = [self.wake.handle, cpp_wake];
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(
                if cpp_wake.is_null() { 1 } else { 2 },
                handles.as_ptr(),
                ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if result == WAIT_FAILED {
            Err(last_error())
        } else {
            Ok(())
        }
    }
    fn dark_mode(&self, hwnd: HWND) {
        let dark = i32::from(self.appearance() == Appearance::Dark);
        unsafe {
            windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                20,
                (&dark as *const i32).cast(),
                size_of::<i32>() as u32,
            );
        }
    }
}
impl Drop for WindowsBackend {
    fn drop(&mut self) {
        self.dialogs.shutdown();
        self.wake.shutdown();
        // No registry borrow spans DestroyWindow: it synchronously invokes window_proc.
        let windows = std::mem::take(self.windows.get_mut());
        for w in windows.into_values() {
            if !w.hwnd.get().is_null() {
                w.explicit_destroy.set(true);
                unsafe {
                    DestroyWindow(w.hwnd.get());
                }
            }
        }
        for cursor in self.custom_cursors.get_mut().values() {
            unsafe {
                DestroyCursor(*cursor);
            }
        }
        unsafe {
            ClipCursor(null());
        }
        if self.keep_on.get() {
            let _ = self.set_keep_on(false);
        }
    }
}
struct DpiContext(DPI_AWARENESS_CONTEXT);
impl DpiContext {
    fn new() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}
impl Drop for DpiContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}
fn validate_flag(flag: WindowFlags) -> Result<()> {
    if flag.bits().count_ones() != 1 || !WindowFlags::all().contains(flag) {
        Err(PlatformError::InvalidArgument(
            "expected a single window flag".into(),
        ))
    } else {
        Ok(())
    }
}
fn styles(flags: WindowFlags, foreign: bool) -> (u32, u32) {
    let mut style = WS_CLIPCHILDREN | WS_CLIPSIBLINGS;
    style |= if foreign {
        WS_CHILD
    } else if flags.intersects(WindowFlags::POPUP | WindowFlags::BORDERLESS) {
        WS_POPUP
    } else {
        WS_OVERLAPPED
            | WS_CAPTION
            | WS_SYSMENU
            | WS_MINIMIZEBOX
            | if flags.contains(WindowFlags::RESIZABLE) {
                WS_THICKFRAME | WS_MAXIMIZEBOX
            } else {
                0
            }
    };
    let mut exstyle = if flags.contains(WindowFlags::POPUP) {
        WS_EX_TOOLWINDOW
    } else {
        0
    };
    if flags.contains(WindowFlags::NO_FOCUS) {
        exstyle |= WS_EX_NOACTIVATE;
    }
    if flags.contains(WindowFlags::ALWAYS_ON_TOP) {
        exstyle |= WS_EX_TOPMOST;
    }
    (style, exstyle)
}

fn modifiers() -> Modifiers {
    let mut result = Modifiers::empty();
    for (key, modifier) in [
        (VK_SHIFT, Modifiers::SHIFT),
        (VK_CONTROL, Modifiers::CTRL),
        (VK_MENU, Modifiers::ALT),
        (VK_LWIN, Modifiers::META),
        (VK_RWIN, Modifiers::META),
    ] {
        if unsafe { GetKeyState(key as i32) } < 0 {
            result.insert(modifier);
        }
    }
    result
}
unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Keep panic unwinding on the Rust side of the Win32 ABI. All reentrant native calls
    // below hold Rc/Cell state, never a mutable registry or event-queue borrow.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        dispatch(hwnd, msg, wp, lp)
    }))
    .unwrap_or_else(|_| std::process::abort())
}
unsafe fn dispatch(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = unsafe { &*(lp as *const CREATESTRUCTW) };
        let ptr = create.lpCreateParams.cast::<NativeWindow>();
        if !ptr.is_null() {
            unsafe {
                Rc::increment_strong_count(ptr);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            }
            unsafe { &*ptr }.hwnd.set(hwnd);
        }
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const NativeWindow;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // A temporary strong reference survives nested DestroyWindow / WM_NCDESTROY.
    unsafe {
        Rc::increment_strong_count(ptr);
    }
    let w = unsafe { Rc::from_raw(ptr) };
    let id = w.id;
    match msg {
        WM_CLOSE => {
            w.push(PlatformEvent::WindowCloseRequested { window_id: id });
            return 0;
        }
        WM_NCDESTROY => {
            w.ime.detach(hwnd);
            let dc = w.dc.replace(null_mut());
            if !dc.is_null() {
                if let Some(graphics) = &w.graphics {
                    graphics.release(dc);
                }
                unsafe {
                    ReleaseDC(hwnd, dc);
                }
            }
            w.hwnd.set(null_mut());
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(ptr));
            }
            if !w.explicit_destroy.get() {
                w.push(PlatformEvent::WindowDestroyed { window_id: id });
            }
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            let appearance = desktop::system_appearance();
            let dark = i32::from(appearance == Appearance::Dark);
            unsafe {
                windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                    hwnd,
                    20,
                    (&dark as *const i32).cast(),
                    size_of::<i32>() as u32,
                );
            }
            if w.shared.appearance.replace(appearance) != appearance && w.shared.extended.get() {
                w.push(PlatformEvent::AppearanceChanged { appearance });
            }
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            unsafe {
                BeginPaint(hwnd, &mut paint);
                EndPaint(hwnd, &paint);
            }
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_SETFOCUS | WM_KILLFOCUS => {
            let focused = msg == WM_SETFOCUS;
            if !focused {
                unsafe {
                    ClipCursor(null());
                }
                w.buttons.set(0);
                w.ime.cancel(&w);
            } else {
                apply_confinement(hwnd, w.shared.mouse.get());
            }
            w.push(PlatformEvent::WindowFocusChanged {
                window_id: id,
                focused,
            });
        }
        WM_MOUSEACTIVATE if w.flags.get().contains(WindowFlags::NO_FOCUS) => {
            return MA_NOACTIVATE as isize;
        }
        WM_SETCURSOR if lp as u16 as u32 == HTCLIENT => {
            let hidden = matches!(
                w.shared.mouse.get(),
                MouseMode::Hidden | MouseMode::Captured | MouseMode::ConfinedHidden
            );
            unsafe {
                SetCursor(if hidden {
                    null_mut()
                } else {
                    w.shared.cursor.get()
                });
            }
            return 1;
        }
        WM_GETMINMAXINFO => {
            let m = unsafe { &mut *(lp as *mut MINMAXINFO) };
            let scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.;
            let min = w.min.get();
            let max = w.max.get();
            let frame = |size: (u32, u32)| {
                let mut r = RECT {
                    right: (size.0 as f32 * scale).round() as i32,
                    bottom: (size.1 as f32 * scale).round() as i32,
                    ..Default::default()
                };
                unsafe {
                    AdjustWindowRectExForDpi(
                        &mut r,
                        GetWindowLongPtrW(hwnd, GWL_STYLE) as u32,
                        0,
                        GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
                        GetDpiForWindow(hwnd).max(96),
                    );
                }
                (r.right - r.left, r.bottom - r.top)
            };
            let a = frame(min);
            let b = frame(max);
            if min.0 != 0 {
                m.ptMinTrackSize.x = a.0;
            }
            if min.1 != 0 {
                m.ptMinTrackSize.y = a.1;
            }
            if max.0 != 0 {
                m.ptMaxTrackSize.x = b.0;
            }
            if max.1 != 0 {
                m.ptMaxTrackSize.y = b.1;
            }
            return 0;
        }
        WM_DPICHANGED => {
            if lp != 0 {
                let r = unsafe { &*(lp as *const RECT) };
                unsafe {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
            w.ime.reposition(w.metrics().scale_factor);
            return 0;
        }
        WM_MOUSEMOVE => {
            let (x, y) = w.local(lp);
            if w.shared.mouse.get() == MouseMode::Captured {
                let size = w.metrics().logical_size;
                let center = (size.0 as f32 * 0.5, size.1 as f32 * 0.5);
                let dx = x - center.0;
                let dy = y - center.1;
                if dx.abs() < 0.5 && dy.abs() < 0.5 {
                    return 0;
                }
                let scale = w.metrics().scale_factor;
                let mut screen = POINT {
                    x: (center.0 * scale).round() as i32,
                    y: (center.1 * scale).round() as i32,
                };
                unsafe {
                    ClientToScreen(hwnd, &mut screen);
                    SetCursorPos(screen.x, screen.y);
                }
                w.pointer.set(Some(center));
                w.push(PlatformEvent::PointerMoved {
                    window_id: id,
                    x: center.0,
                    y: center.1,
                    delta_x: dx,
                    delta_y: dy,
                    modifiers: modifiers(),
                });
                return 0;
            }
            let previous = w.pointer.replace(Some((x, y)));
            if previous.is_none() {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    TrackMouseEvent(&mut track);
                }
                if w.shared.extended.get() {
                    w.push(PlatformEvent::PointerEntered { window_id: id });
                }
            }
            let (px, py) = previous.unwrap_or((x, y));
            w.push(PlatformEvent::PointerMoved {
                window_id: id,
                x,
                y,
                delta_x: x - px,
                delta_y: y - py,
                modifiers: modifiers(),
            });
            return 0;
        }
        WM_MOUSELEAVE => {
            w.pointer.set(None);
            if w.shared.extended.get() {
                w.push(PlatformEvent::PointerExited { window_id: id });
            }
            return 0;
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP
        | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MBUTTONDBLCLK | WM_XBUTTONDOWN
        | WM_XBUTTONUP | WM_XBUTTONDBLCLK => {
            let (button, pressed) = match msg {
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => (POINTER_BUTTON_LEFT, true),
                WM_LBUTTONUP => (POINTER_BUTTON_LEFT, false),
                WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => (POINTER_BUTTON_RIGHT, true),
                WM_RBUTTONUP => (POINTER_BUTTON_RIGHT, false),
                WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => (POINTER_BUTTON_MIDDLE, true),
                WM_MBUTTONUP => (POINTER_BUTTON_MIDDLE, false),
                _ => (
                    if wp >> 16 == 1 {
                        POINTER_BUTTON_XBUTTON1
                    } else {
                        POINTER_BUTTON_XBUTTON2
                    },
                    msg != WM_XBUTTONUP,
                ),
            };
            let bit = 1 << button;
            if pressed {
                w.buttons.set(w.buttons.get() | bit);
                unsafe {
                    SetCapture(hwnd);
                    if !w.flags.get().contains(WindowFlags::NO_FOCUS) {
                        SetFocus(hwnd);
                    }
                }
            } else {
                w.buttons.set(w.buttons.get() & !bit);
                if w.buttons.get() == 0 {
                    unsafe {
                        ReleaseCapture();
                    }
                }
            }
            let (x, y) = w.local(lp);
            w.push(PlatformEvent::PointerButton {
                window_id: id,
                button,
                pressed,
                x,
                y,
                modifiers: modifiers(),
            });
            return 1;
        }
        WM_CAPTURECHANGED => {
            w.buttons.set(0);
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let mut point = POINT {
                x: lp as u16 as i16 as i32,
                y: (lp >> 16) as u16 as i16 as i32,
            };
            unsafe {
                ScreenToClient(hwnd, &mut point);
            }
            let delta = (wp >> 16) as u16 as i16 as f32 / 120.;
            let s = w.metrics().scale_factor;
            w.push(PlatformEvent::PointerScroll {
                window_id: id,
                delta_x: if msg == WM_MOUSEHWHEEL { -delta } else { 0. },
                delta_y: if msg == WM_MOUSEWHEEL { delta } else { 0. },
                x: point.x as f32 / s,
                y: point.y as f32 / s,
                modifiers: modifiers(),
            });
            return 0;
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            let scan = ((lp >> 16) & 0xff) as u32;
            let extended = lp & (1 << 24) != 0;
            let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            if wp != VK_PROCESSKEY as usize && !w.ime.composing.get() {
                let mut logical = keys::logical(wp as u32);
                if wp == VK_RETURN as usize && extended {
                    logical = (1 << 22) | 6;
                }
                w.push(PlatformEvent::Key {
                    window_id: id,
                    keycode: logical,
                    physical_keycode: keys::physical(scan, extended),
                    unicode: None,
                    location: keys::location(scan, extended),
                    pressed,
                    echo: pressed && lp & (1 << 30) != 0,
                    modifiers: modifiers(),
                });
                if w.foreign && !w.ime.active.get() {
                    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
                    if root != hwnd {
                        unsafe {
                            PostMessageW(root, msg, wp, lp);
                        }
                    }
                }
            }
            // Preserve native Alt-F4 / system menu processing for unhandled system keys.
            if msg == WM_KEYDOWN || msg == WM_KEYUP {
                return 0;
            }
        }
        WM_CHAR | WM_SYSCHAR | WM_UNICHAR => {
            if msg == WM_UNICHAR && wp == 0xffff {
                return 1;
            }
            if w.ime.composing.get() {
                return 0;
            }
            let character = if msg == WM_UNICHAR {
                char::from_u32(wp as u32)
            } else {
                let unit = wp as u16;
                if (0xd800..=0xdbff).contains(&unit) {
                    w.surrogate.set(Some(unit));
                    None
                } else if (0xdc00..=0xdfff).contains(&unit) {
                    w.surrogate.take().and_then(|high| {
                        char::from_u32(
                            0x10000 + (((high as u32 - 0xd800) << 10) | (unit as u32 - 0xdc00)),
                        )
                    })
                } else {
                    w.surrogate.set(None);
                    char::from_u32(unit as u32)
                }
            };
            if let Some(c) = character.filter(|c| !c.is_control()) {
                w.push(PlatformEvent::TextInput {
                    window_id: id,
                    text: c.to_string(),
                });
                // Godot exposes Unicode on the paired key event as well as TextInput.
                if let Some(PlatformEvent::Key { unicode, .. }) = w.shared.events.borrow_mut().iter_mut().rev().find(|e| matches!(e, PlatformEvent::Key { window_id, pressed: true, .. } if *window_id == id)) { *unicode = Some(c); }
            }
            return 0;
        }
        WM_IME_SETCONTEXT => {
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp & !(0x80000000u32 as isize)) };
        }
        WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION | WM_IME_ENDCOMPOSITION | WM_IME_CHAR
            if w.ime.message(&w, msg, lp) =>
        {
            return 0;
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

mod desktop;
mod dialogs;

fn apply_confinement(hwnd: HWND, mode: MouseMode) {
    unsafe {
        if matches!(
            mode,
            MouseMode::Captured | MouseMode::Confined | MouseMode::ConfinedHidden
        ) {
            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect);
            MapWindowPoints(hwnd, null_mut(), (&mut rect as *mut RECT).cast(), 2);
            ClipCursor(&rect);
        } else {
            ClipCursor(null());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windowing_survives_unavailable_core_context() {
        register_class().unwrap();
        let backend = WindowsBackend::with_graphics(
            &PlatformConfig::default(),
            Err(PlatformError::EglError(-123)),
        )
        .unwrap();
        assert!(backend.metrics(WindowId::PRIMARY).is_ok());
        backend.show(WindowId::PRIMARY).unwrap();
        backend.set_ime_active(WindowId::PRIMARY, true).unwrap();
        backend
            .set_ime_rect(WindowId::PRIMARY, Rect::new(5., 10., 1., 20.))
            .unwrap();
        backend.set_vsync(WindowId::PRIMARY, false).unwrap();
        assert!(!backend.vsync(WindowId::PRIMARY).unwrap());
        let popup = backend
            .create(&WindowConfig {
                flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
                parent: Some(WindowId::PRIMARY),
                anchor: Some(Rect::new(0., 0., 20., 10.)),
                ..Default::default()
            })
            .unwrap();
        backend.show(popup).unwrap();
        assert!(matches!(
            backend.make_current(popup),
            Err(PlatformError::EglError(-123))
        ));
        assert!(matches!(
            backend.swap(popup),
            Err(PlatformError::EglError(-123))
        ));
        backend.destroy(popup).unwrap();
    }
}
