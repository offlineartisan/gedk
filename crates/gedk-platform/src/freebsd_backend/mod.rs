//! Bare-metal FreeBSD display + evdev backend for running full gedk GUIs
//! without X11, Wayland, or D-Bus.
//!
//! Architecture:
//! - Display scanout: FreeBSD VT framebuffer (`VT(efifb)` via `/dev/ttyv0` or `/dev/fb0`).
//! - GPU rendering: shared desktop OpenGL 3.3+ Core context via `crate::gl_linux`
//!   (`EGL_PLATFORM_SURFACELESS_MESA` + `EGL_NO_CONFIG_KHR` on Mesa 26.2.2) with per-window FBOs.
//! - Input: non-blocking `/dev/input/event*` evdev keyboard/pointer/tablet reader fed through
//!   the pure-Rust `crate::xkb` (`kbvm`) engine (with US-QWERTY fallback when XKB data is absent).
//! - Compositing: single-window direct bottom-up scanout (with 1-row cursor staging) and
//!   Z-ordered multi-window/popup compositing with a software cursor overlay.

mod evdev;
mod scanout;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_int, c_short, c_void};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::error::{PlatformError, Result};
use crate::gl_linux::{Context as GlContext, Framebuffer as GlFramebuffer};
use crate::types::{
    CursorShape, DisplayId, DisplayInfo, MouseMode, PlatformConfig, PlatformEvent,
    PrimaryWindowMode, Rect, WindowConfig, WindowFlags, WindowId, WindowMetrics, WindowMode,
};

pub(crate) use scanout::has_display_device;

const O_NONBLOCK: c_int = 0x0004;
const O_CLOEXEC: c_int = 0x0010_0000;
const POLLIN: c_short = 0x0001;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

unsafe extern "C" {
    fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    fn poll(fds: *mut PollFd, nfds: usize, timeout: c_int) -> c_int;
}

/// Thread-safe pipe-backed waker polled alongside `/dev/input/event*` fds in `wait_events`.
pub(crate) struct Wake {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
    pending: AtomicBool,
    closed: AtomicBool,
}

// SAFETY: FreeBSD pipe fds are safe to write from any thread and poll from the UI thread.
unsafe impl Send for Wake {}
unsafe impl Sync for Wake {}

impl Wake {
    fn new() -> Result<Self> {
        let mut fds = [-1 as c_int; 2];
        if unsafe { pipe2(fds.as_mut_ptr(), O_NONBLOCK | O_CLOEXEC) } != 0 {
            return Err(PlatformError::Io(std::io::Error::last_os_error()));
        }
        Ok(Self {
            read_fd: unsafe { OwnedFd::from_raw_fd(fds[0]) },
            write_fd: unsafe { OwnedFd::from_raw_fd(fds[1]) },
            pending: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        })
    }

    pub(crate) fn wake(&self) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.pending.store(true, Ordering::Release);
        let byte: u8 = 1;
        unsafe {
            let _ = write(self.write_fd.as_raw_fd(), (&byte as *const u8).cast(), 1);
        }
    }

    fn drain(&self) {
        self.pending.store(false, Ordering::Release);
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe { read(self.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

struct FbWindow {
    id: WindowId,
    title: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    min_size: (u32, u32),
    max_size: (u32, u32),
    flags: WindowFlags,
    mode: WindowMode,
    vsync: bool,
    fb: GlFramebuffer,
    /// Native bottom-up premultiplied BGRA8 snapshot read directly from this window's OpenGL FBO.
    bgra_bottom_up: Vec<u8>,
    has_frame: bool,
    ime_active: bool,
    ime_rect: Rect,
}

struct Inner {
    scanout: scanout::Scanout,
    evdev: evdev::EvdevHub,
    gl: GlContext,
    windows: HashMap<WindowId, FbWindow>,
    z_order: Vec<WindowId>,
    next_id: i32,
    focused_window: Option<WindowId>,
    hovered_window: Option<WindowId>,
    primary_hidden: bool,
    cursor_x: f32,
    cursor_y: f32,
    cursor_shape: CursorShape,
    mouse_mode: MouseMode,
    keep_on: bool,
    clipboard: String,
    primary_clipboard: String,
    platform_events_enabled: bool,
    events: VecDeque<PlatformEvent>,
    /// Single-scanline scratch buffer (`fb_w * 4` bytes) for stamping the software cursor during
    /// row presentation without mutating window or composition buffers.
    cursor_row_scratch: Vec<u8>,
    /// Lazily allocated cursor-free full-screen composition buffer used only while multiple
    /// framed windows or non-fullscreen framed surfaces are active; released on return to
    /// single-window direct scanout.
    composite_buf: Vec<u8>,
    /// Pre-built `poll(2)` descriptor array (`[wake_fd, evdev_fd_0, ...]`) reused across
    /// `wait_events` and `poll_platform_events` to avoid per-tick allocations and redundant reads.
    poll_fds: Vec<PollFd>,
    /// Reusable scratch buffer for draining `evdev::RawInput` without per-tick allocation.
    raw_scratch: Vec<evdev::RawInput>,
    scene_dirty: bool,
    cursor_dirty: bool,
    last_cursor: Option<scanout::CursorOverlay>,
    last_present: Instant,
}

pub(crate) struct FreeBsdBackend {
    inner: RefCell<Inner>,
    wake: Arc<Wake>,
}

impl FreeBsdBackend {
    pub(crate) fn new(config: &PlatformConfig, _app_id: &str) -> Result<Rc<Self>> {
        let scanout = scanout::Scanout::open()?;
        let (fb_w, fb_h) = scanout.size();
        let gl = GlContext::create().map_err(PlatformError::from)?;
        let evdev = evdev::EvdevHub::open();
        let wake = Arc::new(Wake::new()?);

        let primary_hidden = config.primary_window_mode == PrimaryWindowMode::Hidden;
        let mut windows = HashMap::new();
        let mut z_order = Vec::new();
        let mut events = VecDeque::new();
        let mut focused_window = None;

        if !primary_hidden {
            let w = fb_w.max(1);
            let h = fb_h.max(1);
            let fb = GlFramebuffer::new(&gl, w, h).map_err(PlatformError::from)?;
            let flags = if config.resizable {
                WindowFlags::RESIZABLE
            } else {
                WindowFlags::empty()
            };
            windows.insert(
                WindowId::PRIMARY,
                FbWindow {
                    id: WindowId::PRIMARY,
                    title: config.title.clone(),
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                    min_size: (0, 0),
                    max_size: (0, 0),
                    flags,
                    mode: WindowMode::Fullscreen,
                    vsync: true,
                    fb,
                    bgra_bottom_up: Vec::new(),
                    has_frame: false,
                    ime_active: false,
                    ime_rect: Rect::default(),
                },
            );
            z_order.push(WindowId::PRIMARY);
            focused_window = Some(WindowId::PRIMARY);
            events.push_back(PlatformEvent::WindowFocusChanged {
                window_id: WindowId::PRIMARY,
                focused: true,
            });
        }

        let (cursor_x, cursor_y) = evdev
            .initial_abs_position(fb_w, fb_h)
            .unwrap_or(((fb_w as f32) * 0.5, (fb_h as f32) * 0.5));

        let ev_fds = evdev.raw_fds();
        let mut poll_fds = Vec::with_capacity(1 + ev_fds.len());
        poll_fds.push(PollFd {
            fd: wake.read_fd.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        });
        for fd in ev_fds {
            poll_fds.push(PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            });
        }

        let inner = Inner {
            scanout,
            evdev,
            gl,
            windows,
            z_order,
            next_id: 1,
            focused_window,
            hovered_window: None,
            primary_hidden,
            cursor_x,
            cursor_y,
            cursor_shape: CursorShape::Arrow,
            mouse_mode: MouseMode::Visible,
            keep_on: false,
            clipboard: String::new(),
            primary_clipboard: String::new(),
            platform_events_enabled: false,
            events,
            cursor_row_scratch: Vec::new(),
            composite_buf: Vec::new(),
            poll_fds,
            raw_scratch: Vec::with_capacity(32),
            scene_dirty: false,
            cursor_dirty: false,
            last_cursor: None,
            last_present: Instant::now(),
        };

        Ok(Rc::new(Self {
            inner: RefCell::new(inner),
            wake,
        }))
    }

    pub(crate) fn waker(&self) -> Arc<Wake> {
        Arc::clone(&self.wake)
    }

    pub(crate) fn ids(&self) -> Vec<WindowId> {
        self.inner.borrow().z_order.clone()
    }

    pub(crate) fn create(&self, config: &WindowConfig) -> Result<WindowId> {
        let mut inner = self.inner.borrow_mut();
        let (fb_w, fb_h) = inner.scanout.size();
        let w = config.width.clamp(1, fb_w.max(1));
        let h = config.height.clamp(1, fb_h.max(1));

        let (x, y) = if config.flags.contains(WindowFlags::POPUP) {
            let parent_id = config
                .parent
                .ok_or_else(|| PlatformError::InvalidWindowConfig("popup missing parent".into()))?;
            let parent = inner
                .windows
                .get(&parent_id)
                .ok_or(PlatformError::InvalidWindow(parent_id.0))?;
            let anchor = config.anchor.unwrap_or_default();
            let raw_x = parent.x + anchor.x.round() as i32;
            let raw_y = parent.y + (anchor.y + anchor.height).round() as i32;
            let max_x = (fb_w as i32 - w as i32).max(0);
            let max_y = (fb_h as i32 - h as i32).max(0);
            (raw_x.clamp(0, max_x), raw_y.clamp(0, max_y))
        } else {
            let offset = (inner.z_order.len() as i32) * 28;
            let cx =
                ((fb_w as i32 - w as i32) / 2 + offset).clamp(0, (fb_w as i32 - w as i32).max(0));
            let cy =
                ((fb_h as i32 - h as i32) / 2 + offset).clamp(0, (fb_h as i32 - h as i32).max(0));
            (cx, cy)
        };

        let fb = GlFramebuffer::new(&inner.gl, w, h).map_err(PlatformError::from)?;
        let id = WindowId(inner.next_id);
        inner.next_id += 1;

        let no_focus = config.flags.contains(WindowFlags::NO_FOCUS);

        inner.windows.insert(
            id,
            FbWindow {
                id,
                title: config.title.clone(),
                x,
                y,
                width: w,
                height: h,
                min_size: (0, 0),
                max_size: (0, 0),
                flags: config.flags,
                mode: WindowMode::Windowed,
                vsync: true,
                fb,
                bgra_bottom_up: Vec::new(),
                has_frame: false,
                ime_active: false,
                ime_rect: Rect::default(),
            },
        );
        inner.z_order.push(id);
        if !no_focus {
            if let Some(prev) = inner.focused_window.replace(id) {
                inner.events.push_back(PlatformEvent::WindowFocusChanged {
                    window_id: prev,
                    focused: false,
                });
            }
            inner.events.push_back(PlatformEvent::WindowFocusChanged {
                window_id: id,
                focused: true,
            });
        }
        Ok(id)
    }

    pub(crate) fn destroy(&self, id: WindowId) -> Result<()> {
        if id == WindowId::PRIMARY {
            return Err(PlatformError::CannotDestroyPrimaryWindow);
        }
        let mut inner = self.inner.borrow_mut();
        if inner.windows.remove(&id).is_none() {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        inner.z_order.retain(|&wid| wid != id);
        if inner.hovered_window == Some(id) {
            inner.hovered_window = None;
        }
        if inner.focused_window == Some(id) {
            inner.focused_window = inner.z_order.last().copied();
            if let Some(next) = inner.focused_window {
                inner.events.push_back(PlatformEvent::WindowFocusChanged {
                    window_id: next,
                    focused: true,
                });
            }
        }
        inner.scene_dirty = true;
        inner.present(true);
        Ok(())
    }

    fn require_window(inner: &Inner, id: WindowId) -> Result<&FbWindow> {
        if inner.primary_hidden && id == WindowId::PRIMARY {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        inner
            .windows
            .get(&id)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }

    fn require_window_mut(inner: &mut Inner, id: WindowId) -> Result<&mut FbWindow> {
        if inner.primary_hidden && id == WindowId::PRIMARY {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        inner
            .windows
            .get_mut(&id)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }

    pub(crate) fn set_title(&self, id: WindowId, title: &str) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        Self::require_window_mut(&mut inner, id)?.title = title.to_string();
        Ok(())
    }

    pub(crate) fn set_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let (fb_w, fb_h) = inner.scanout.size();
        let w = width.clamp(1, fb_w.max(1));
        let h = height.clamp(1, fb_h.max(1));
        let gl = inner.gl.clone();
        let win = Self::require_window_mut(&mut inner, id)?;
        if win.width != w || win.height != h {
            win.fb = GlFramebuffer::new(&gl, w, h).map_err(PlatformError::from)?;
            win.width = w;
            win.height = h;
            win.bgra_bottom_up.clear();
            win.has_frame = false;
            inner.scene_dirty = true;
            inner.events.push_back(PlatformEvent::WindowResized {
                window_id: id,
                physical_size: (w, h),
                logical_size: (w, h),
                scale_factor: 1.0,
            });
        }
        Ok(())
    }

    pub(crate) fn metrics(&self, id: WindowId) -> Result<WindowMetrics> {
        let inner = self.inner.borrow();
        let win = Self::require_window(&inner, id)?;
        Ok(WindowMetrics::new(
            (win.width, win.height),
            (win.width, win.height),
            1.0,
        ))
    }

    pub(crate) fn set_ime_active(&self, id: WindowId, active: bool) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        Self::require_window_mut(&mut inner, id)?.ime_active = active;
        Ok(())
    }

    pub(crate) fn set_ime_rect(&self, id: WindowId, rect: Rect) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        Self::require_window_mut(&mut inner, id)?.ime_rect = rect;
        Ok(())
    }

    pub(crate) fn position(&self, id: WindowId) -> Result<(i32, i32)> {
        let inner = self.inner.borrow();
        let win = Self::require_window(&inner, id)?;
        Ok((win.x, win.y))
    }

    pub(crate) fn set_position(&self, id: WindowId, x: i32, y: i32) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let win = Self::require_window_mut(&mut inner, id)?;
        if win.x != x || win.y != y {
            win.x = x;
            win.y = y;
            inner.scene_dirty = true;
        }
        Ok(())
    }

    pub(crate) fn set_min_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        Self::require_window_mut(&mut inner, id)?.min_size = (width, height);
        Ok(())
    }

    pub(crate) fn min_size(&self, id: WindowId) -> Result<(u32, u32)> {
        let inner = self.inner.borrow();
        Ok(Self::require_window(&inner, id)?.min_size)
    }

    pub(crate) fn set_max_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        Self::require_window_mut(&mut inner, id)?.max_size = (width, height);
        Ok(())
    }

    pub(crate) fn max_size(&self, id: WindowId) -> Result<(u32, u32)> {
        let inner = self.inner.borrow();
        Ok(Self::require_window(&inner, id)?.max_size)
    }

    pub(crate) fn mode(&self, id: WindowId) -> Result<WindowMode> {
        let inner = self.inner.borrow();
        Ok(Self::require_window(&inner, id)?.mode)
    }

    pub(crate) fn set_mode(&self, id: WindowId, mode: WindowMode) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        Self::require_window_mut(&mut inner, id)?.mode = mode;
        Ok(())
    }

    pub(crate) fn set_flag(&self, id: WindowId, flag: WindowFlags, enabled: bool) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let win = Self::require_window_mut(&mut inner, id)?;
        win.flags.set(flag, enabled);
        Ok(())
    }

    pub(crate) fn flag(&self, id: WindowId, flag: WindowFlags) -> Result<bool> {
        let inner = self.inner.borrow();
        Ok(Self::require_window(&inner, id)?.flags.contains(flag))
    }

    pub(crate) fn activate(&self, id: WindowId) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        Self::require_window(&inner, id)?;
        if inner.focused_window != Some(id) {
            if let Some(prev) = inner.focused_window.replace(id) {
                inner.events.push_back(PlatformEvent::WindowFocusChanged {
                    window_id: prev,
                    focused: false,
                });
            }
            inner.events.push_back(PlatformEvent::WindowFocusChanged {
                window_id: id,
                focused: true,
            });
        }
        if let Some(pos) = inner.z_order.iter().position(|&wid| wid == id)
            && pos + 1 < inner.z_order.len()
        {
            inner.z_order.remove(pos);
            inner.z_order.push(id);
            inner.scene_dirty = true;
        }
        Ok(())
    }

    pub(crate) fn is_focused(&self, id: WindowId) -> Result<bool> {
        let inner = self.inner.borrow();
        Self::require_window(&inner, id)?;
        Ok(inner.focused_window == Some(id))
    }

    pub(crate) fn request_attention(&self, id: WindowId) -> Result<()> {
        let inner = self.inner.borrow();
        Self::require_window(&inner, id)?;
        Ok(())
    }

    pub(crate) fn start_drag(&self, id: WindowId) -> Result<()> {
        let inner = self.inner.borrow();
        Self::require_window(&inner, id)?;
        Ok(())
    }

    pub(crate) fn start_resize(&self, id: WindowId) -> Result<()> {
        let inner = self.inner.borrow();
        Self::require_window(&inner, id)?;
        Ok(())
    }

    pub(crate) fn set_clipboard(&self, text: &str) -> Result<()> {
        self.inner.borrow_mut().clipboard = text.to_string();
        Ok(())
    }

    pub(crate) fn clipboard(&self) -> Result<String> {
        Ok(self.inner.borrow().clipboard.clone())
    }

    pub(crate) fn has_clipboard(&self) -> bool {
        !self.inner.borrow().clipboard.is_empty()
    }

    pub(crate) fn set_primary_clipboard(&self, text: &str) -> Result<()> {
        self.inner.borrow_mut().primary_clipboard = text.to_string();
        Ok(())
    }

    pub(crate) fn primary_clipboard(&self) -> Result<String> {
        Ok(self.inner.borrow().primary_clipboard.clone())
    }

    pub(crate) fn set_cursor(&self, shape: CursorShape) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        if inner.cursor_shape != shape {
            inner.cursor_shape = shape;
            inner.cursor_dirty = true;
        }
        Ok(())
    }

    pub(crate) fn cursor(&self) -> CursorShape {
        self.inner.borrow().cursor_shape
    }

    pub(crate) fn set_keep_on(&self, enabled: bool) {
        self.inner.borrow_mut().keep_on = enabled;
    }

    pub(crate) fn keep_on(&self) -> bool {
        self.inner.borrow().keep_on
    }

    pub(crate) fn set_mouse_mode(&self, mode: MouseMode) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        if inner.mouse_mode != mode {
            inner.mouse_mode = mode;
            inner.cursor_dirty = true;
        }
        Ok(())
    }

    pub(crate) fn mouse_mode(&self) -> MouseMode {
        self.inner.borrow().mouse_mode
    }

    pub(crate) fn warp_mouse(&self, id: WindowId, x: f32, y: f32) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let (fb_w, fb_h) = inner.scanout.size();
        let win = Self::require_window(&inner, id)?;
        let gx = (win.x as f32 + x).clamp(0.0, fb_w.saturating_sub(1) as f32);
        let gy = (win.y as f32 + y).clamp(0.0, fb_h.saturating_sub(1) as f32);
        if inner.cursor_x != gx || inner.cursor_y != gy {
            inner.cursor_x = gx;
            inner.cursor_y = gy;
            inner.cursor_dirty = true;
        }
        Ok(())
    }

    pub(crate) fn displays(&self) -> Vec<DisplayInfo> {
        let inner = self.inner.borrow();
        let (w, h) = inner.scanout.size();
        let rect = Rect::new(0.0, 0.0, w as f32, h as f32);
        vec![DisplayInfo {
            id: DisplayId(0),
            is_primary: true,
            bounds: rect,
            usable_bounds: rect,
            dpi: 96,
            scale: 1.0,
            refresh_rate: inner.scanout.refresh_rate(),
        }]
    }

    pub(crate) fn window_current_display(&self, id: WindowId) -> Result<DisplayId> {
        let inner = self.inner.borrow();
        Self::require_window(&inner, id)?;
        Ok(DisplayId(0))
    }

    pub(crate) fn current_framebuffer_id(&self, id: WindowId) -> u32 {
        let inner = self.inner.borrow();
        inner.windows.get(&id).map_or(0, |w| w.fb.id())
    }

    pub(crate) fn make_current(&self, id: WindowId) -> Result<()> {
        let inner = self.inner.borrow();
        let win = Self::require_window(&inner, id)?;
        win.fb.bind().map_err(PlatformError::from)
    }

    pub(crate) fn swap_buffers(&self, id: WindowId) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let (fb_w, fb_h) = inner.scanout.size();
        let partial_y_range = {
            let win = Self::require_window_mut(&mut inner, id)?;
            win.fb
                .read_bgra_bottom_up_into(&mut win.bgra_bottom_up)
                .map_err(PlatformError::from)?;
            let was_framed = win.has_frame;
            win.has_frame = true;
            if was_framed && (win.x > 0 || win.y > 0 || win.width < fb_w || win.height < fb_h) {
                let y0 = win.y.clamp(0, fb_h as i32) as usize;
                let y1 = (win.y.saturating_add(win.height as i32)).clamp(y0 as i32, fb_h as i32)
                    as usize;
                (y0 < y1).then_some((y0, y1))
            } else {
                None
            }
        };
        if let Some(y_range) = partial_y_range
            && !inner.scene_dirty
            && !inner.composite_buf.is_empty()
        {
            inner.present_partial_scene(y_range);
        } else {
            inner.scene_dirty = true;
            inner.present(true);
        }
        Ok(())
    }

    pub(crate) fn set_vsync(&self, id: WindowId, enabled: bool) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        Self::require_window_mut(&mut inner, id)?.vsync = enabled;
        Ok(())
    }

    pub(crate) fn vsync(&self, id: WindowId) -> Result<bool> {
        let inner = self.inner.borrow();
        Ok(Self::require_window(&inner, id)?.vsync)
    }

    pub(crate) fn gl_proc_address(&self, name: &str) -> *const c_void {
        self.inner.borrow().gl.get_proc_address(name)
    }

    pub(crate) fn set_platform_events_enabled(&self, enabled: bool) {
        self.inner.borrow_mut().platform_events_enabled = enabled;
    }

    pub(crate) fn poll_platform_events(&self) -> Result<Vec<PlatformEvent>> {
        let mut inner = self.inner.borrow_mut();
        inner.poll_ready_inputs(&self.wake, 0);
        if inner.scene_dirty || inner.cursor_dirty {
            inner.present(false);
        }
        Ok(inner.events.drain(..).collect())
    }

    pub(crate) fn wait_events(&self, timeout: Option<Duration>) -> Result<()> {
        if self.wake.pending.load(Ordering::Acquire) {
            self.wake.drain();
            return Ok(());
        }
        let mut inner = self.inner.borrow_mut();
        if !inner.events.is_empty() {
            return Ok(());
        }
        let timeout_ms: c_int = match timeout {
            None => -1,
            Some(d) => d.as_millis().min(c_int::MAX as u128) as c_int,
        };
        inner.poll_ready_inputs(&self.wake, timeout_ms);
        Ok(())
    }
}

impl Drop for FreeBsdBackend {
    fn drop(&mut self) {
        self.wake.close();
    }
}

impl Inner {
    fn hit_test(&self, gx: f32, gy: f32) -> Option<(WindowId, f32, f32)> {
        for &id in self.z_order.iter().rev() {
            if let Some(win) = self.windows.get(&id) {
                let lx = gx - win.x as f32;
                let ly = gy - win.y as f32;
                if lx >= 0.0 && ly >= 0.0 && lx < win.width as f32 && ly < win.height as f32 {
                    return Some((id, lx, ly));
                }
            }
        }
        self.focused_window
            .and_then(|id| self.windows.get(&id))
            .map(|win| (win.id, gx - win.x as f32, gy - win.y as f32))
    }

    fn poll_ready_inputs(&mut self, wake: &Wake, timeout_ms: c_int) {
        for pfd in &mut self.poll_fds {
            pfd.revents = 0;
        }
        let ret = unsafe { poll(self.poll_fds.as_mut_ptr(), self.poll_fds.len(), timeout_ms) };
        if ret <= 0 {
            return;
        }
        if let Some(wake_pfd) = self.poll_fds.first()
            && (wake_pfd.revents & POLLIN) != 0
        {
            wake.drain();
        }
        let (fb_w, fb_h) = self.scanout.size();
        self.raw_scratch.clear();
        for (dev_idx, pfd) in self.poll_fds.iter().skip(1).enumerate() {
            if (pfd.revents & POLLIN) != 0 {
                self.evdev
                    .poll_device(dev_idx, fb_w, fb_h, &mut self.raw_scratch);
            }
        }
        if self.raw_scratch.is_empty() {
            return;
        }
        let mut raw = std::mem::take(&mut self.raw_scratch);
        self.dispatch_raw_inputs(&mut raw, fb_w, fb_h);
        raw.clear();
        self.raw_scratch = raw;
    }

    fn dispatch_raw_inputs(&mut self, raw: &mut Vec<evdev::RawInput>, fb_w: u32, fb_h: u32) {
        let modifiers = self.evdev.modifiers();

        for ev in raw.drain(..) {
            match ev {
                evdev::RawInput::Key {
                    keycode,
                    physical_keycode,
                    unicode,
                    location,
                    pressed,
                    echo,
                    modifiers,
                    text,
                } => {
                    let Some(window_id) =
                        self.focused_window.or_else(|| self.z_order.last().copied())
                    else {
                        continue;
                    };
                    self.events.push_back(PlatformEvent::Key {
                        window_id,
                        keycode,
                        physical_keycode,
                        unicode,
                        location,
                        pressed,
                        echo,
                        modifiers,
                    });
                    if let Some(text) = text {
                        self.events
                            .push_back(PlatformEvent::TextInput { window_id, text });
                    }
                }
                evdev::RawInput::PointerMotion {
                    abs_x,
                    abs_y,
                    rel_dx,
                    rel_dy,
                } => {
                    let old_x = self.cursor_x;
                    let old_y = self.cursor_y;
                    let max_x = fb_w.saturating_sub(1) as f32;
                    let max_y = fb_h.saturating_sub(1) as f32;
                    if let Some(ax) = abs_x {
                        self.cursor_x = ax.clamp(0.0, max_x);
                    } else {
                        self.cursor_x = (self.cursor_x + rel_dx).clamp(0.0, max_x);
                    }
                    if let Some(ay) = abs_y {
                        self.cursor_y = ay.clamp(0.0, max_y);
                    } else {
                        self.cursor_y = (self.cursor_y + rel_dy).clamp(0.0, max_y);
                    }
                    let dx = if rel_dx != 0.0 {
                        rel_dx
                    } else {
                        self.cursor_x - old_x
                    };
                    let dy = if rel_dy != 0.0 {
                        rel_dy
                    } else {
                        self.cursor_y - old_y
                    };
                    if self.cursor_x != old_x || self.cursor_y != old_y {
                        self.cursor_dirty = true;
                    }

                    if let Some((window_id, lx, ly)) = self.hit_test(self.cursor_x, self.cursor_y) {
                        if self.hovered_window != Some(window_id) {
                            if let Some(prev) = self.hovered_window.replace(window_id) {
                                self.events
                                    .push_back(PlatformEvent::PointerExited { window_id: prev });
                            }
                            self.events
                                .push_back(PlatformEvent::PointerEntered { window_id });
                        }
                        self.events.push_back(PlatformEvent::PointerMoved {
                            window_id,
                            x: lx,
                            y: ly,
                            delta_x: dx,
                            delta_y: dy,
                            modifiers,
                        });
                    }
                }
                evdev::RawInput::PointerButton { button, pressed } => {
                    if let Some((window_id, lx, ly)) = self.hit_test(self.cursor_x, self.cursor_y) {
                        if pressed
                            && self.focused_window != Some(window_id)
                            && self
                                .windows
                                .get(&window_id)
                                .is_some_and(|w| !w.flags.contains(WindowFlags::NO_FOCUS))
                        {
                            if let Some(prev) = self.focused_window.replace(window_id) {
                                self.events.push_back(PlatformEvent::WindowFocusChanged {
                                    window_id: prev,
                                    focused: false,
                                });
                            }
                            self.events.push_back(PlatformEvent::WindowFocusChanged {
                                window_id,
                                focused: true,
                            });
                        }
                        self.events.push_back(PlatformEvent::PointerButton {
                            window_id,
                            button,
                            pressed,
                            x: lx,
                            y: ly,
                            modifiers,
                        });
                    }
                }
                evdev::RawInput::PointerScroll { delta_x, delta_y } => {
                    if let Some((window_id, lx, ly)) = self.hit_test(self.cursor_x, self.cursor_y) {
                        self.events.push_back(PlatformEvent::PointerScroll {
                            window_id,
                            delta_x,
                            delta_y,
                            x: lx,
                            y: ly,
                            modifiers,
                        });
                    }
                }
            }
        }
    }

    fn current_cursor(&self) -> Option<scanout::CursorOverlay> {
        matches!(self.mouse_mode, MouseMode::Visible | MouseMode::Confined).then(|| {
            scanout::CursorOverlay {
                x: self.cursor_x.round() as i32,
                y: self.cursor_y.round() as i32,
                shape: self.cursor_shape,
            }
        })
    }

    fn composite_rows(&mut self, y_start: usize, y_end: usize) {
        let (fb_w, fb_h) = self.scanout.size();
        let fb_w_usize = fb_w as usize;
        let fb_h_usize = fb_h as usize;
        let y0 = y_start.min(fb_h_usize);
        let y1 = y_end.min(fb_h_usize);
        if y0 >= y1 {
            return;
        }

        // Find the topmost opaque framed window covering the entire framebuffer width across
        // `[y0, y1)` so we can skip zero-filling `composite_buf` and skip fully occluded windows.
        let mut start_idx = 0usize;
        let mut covered_opaque = false;
        for (idx, &id) in self.z_order.iter().enumerate() {
            let Some(win) = self.windows.get(&id) else {
                continue;
            };
            if win.has_frame
                && !win.flags.contains(WindowFlags::TRANSPARENT)
                && win.x <= 0
                && win.y <= y0 as i32
                && win.x + (win.width as i32) >= fb_w as i32
                && win.y + (win.height as i32) >= y1 as i32
            {
                start_idx = idx;
                covered_opaque = true;
            }
        }
        if !covered_opaque {
            let row_bytes = fb_w_usize * 4;
            self.composite_buf[y0 * row_bytes..y1 * row_bytes].fill(0);
        }

        for &id in &self.z_order[start_idx..] {
            let Some(win) = self.windows.get(&id) else {
                continue;
            };
            if !win.has_frame {
                continue;
            }
            let win_w = win.width as i32;
            let win_h = win.height as i32;
            let dy_lo = win.y.max(y0 as i32);
            let dy_hi = (win.y + win_h).min(y1 as i32);
            if dy_lo >= dy_hi {
                continue;
            }
            let src_x0 = (-win.x).max(0);
            let src_x1 = (fb_w as i32 - win.x).min(win_w);
            if src_x1 <= src_x0 {
                continue;
            }
            let dst_x0 = (win.x + src_x0) as usize;
            let count = (src_x1 - src_x0) as usize;
            let transparent = win.flags.contains(WindowFlags::TRANSPARENT);
            let row_bytes = count * 4;
            for dy in dy_lo..dy_hi {
                let sy = (dy - win.y) as usize;
                let src_y = (win.height as usize) - 1 - sy;
                let src_off = (src_y * (win.width as usize) + (src_x0 as usize)) * 4;
                let dst_off = ((dy as usize) * fb_w_usize + dst_x0) * 4;
                let src_row = &win.bgra_bottom_up[src_off..src_off + row_bytes];
                let dst_row = &mut self.composite_buf[dst_off..dst_off + row_bytes];
                if !transparent {
                    dst_row.copy_from_slice(src_row);
                } else {
                    blend_premultiplied_bgra_row(dst_row, src_row);
                }
            }
        }
    }

    fn present_partial_scene(&mut self, y_range: (usize, usize)) {
        let (fb_w, fb_h) = self.scanout.size();
        let fb_w_usize = fb_w as usize;
        let fb_h_usize = fb_h as usize;
        let expected_len = fb_w_usize * fb_h_usize * 4;
        if self.composite_buf.len() != expected_len {
            self.scene_dirty = true;
            self.present(true);
            return;
        }
        self.composite_rows(y_range.0, y_range.1);
        let new_cursor = self.current_cursor();
        let cursor_changed = new_cursor != self.last_cursor;
        let (cursor_ranges, cursor_count) = if cursor_changed {
            scanout::merge_dirty_ranges(
                self.last_cursor.and_then(|c| c.row_range(fb_h_usize)),
                new_cursor.and_then(|c| c.row_range(fb_h_usize)),
            )
        } else {
            ([(0, 0); 2], 0)
        };
        let mut all_ranges = [(0usize, 0usize); 3];
        let mut n = 0usize;
        all_ranges[n] = y_range;
        n += 1;
        for &(r0, r1) in &cursor_ranges[..cursor_count] {
            all_ranges[n] = (r0, r1);
            n += 1;
        }
        all_ranges[..n].sort_unstable_by_key(|r| r.0);
        let mut merged = [(0usize, 0usize); 3];
        let mut merged_n = 0usize;
        for &(r0, r1) in &all_ranges[..n] {
            if merged_n > 0 && r0 <= merged[merged_n - 1].1 {
                merged[merged_n - 1].1 = merged[merged_n - 1].1.max(r1);
            } else {
                merged[merged_n] = (r0, r1);
                merged_n += 1;
            }
        }
        self.scanout.present_bgra_rows(
            fb_w,
            fb_h,
            &self.composite_buf,
            false,
            new_cursor,
            &mut self.cursor_row_scratch,
            Some(&merged[..merged_n]),
        );
        self.last_cursor = new_cursor;
        self.cursor_dirty = false;
        self.last_present = Instant::now();
    }

    fn present(&mut self, force_full_scene: bool) {
        let mut framed_count = 0usize;
        let mut sole_framed_id = None;
        for &id in &self.z_order {
            if self.windows.get(&id).is_some_and(|w| w.has_frame) {
                framed_count += 1;
                sole_framed_id = Some(id);
            }
        }
        if framed_count == 0 {
            self.scene_dirty = false;
            self.cursor_dirty = false;
            return;
        }

        let (fb_w, fb_h) = self.scanout.size();
        let fb_w_usize = fb_w as usize;
        let fb_h_usize = fb_h as usize;
        let expected_len = fb_w_usize * fb_h_usize * 4;
        let new_cursor = self.current_cursor();
        let full_scene = force_full_scene || self.scene_dirty;

        if !full_scene && new_cursor == self.last_cursor {
            self.cursor_dirty = false;
            return;
        }

        let (merged_ranges, range_count) = scanout::merge_dirty_ranges(
            self.last_cursor.and_then(|c| c.row_range(fb_h_usize)),
            new_cursor.and_then(|c| c.row_range(fb_h_usize)),
        );
        if !full_scene && range_count == 0 {
            self.last_cursor = new_cursor;
            self.cursor_dirty = false;
            return;
        }

        // Fast path: a single fullscreen framed window presents directly from its bottom-up FBO
        // readback without holding `composite_buf`.
        let single_full_id = (framed_count == 1)
            .then_some(sole_framed_id)
            .flatten()
            .filter(|id| {
                self.windows.get(id).is_some_and(|w| {
                    w.has_frame
                        && w.x == 0
                        && w.y == 0
                        && w.width == fb_w
                        && w.height == fb_h
                        && w.bgra_bottom_up.len() == expected_len
                })
            });

        if let Some(win_id) = single_full_id {
            if !self.composite_buf.is_empty() {
                self.composite_buf = Vec::new();
            }
            let win = &self.windows[&win_id];
            let dirty = (!full_scene).then_some(&merged_ranges[..range_count]);
            self.scanout.present_bgra_rows(
                fb_w,
                fb_h,
                &win.bgra_bottom_up,
                true,
                new_cursor,
                &mut self.cursor_row_scratch,
                dirty,
            );
            self.last_cursor = new_cursor;
            self.scene_dirty = false;
            self.cursor_dirty = false;
            self.last_present = Instant::now();
            return;
        }

        // Multi-window / non-fullscreen path: keep `composite_buf` cursor-free so cursor-only
        // updates skip re-compositing and rewrite only the `<= 32` dirty cursor scanlines.
        let needs_recomposite = full_scene || self.composite_buf.len() != expected_len;
        if needs_recomposite {
            if self.composite_buf.len() != expected_len {
                self.composite_buf.resize(expected_len, 0);
            }
            self.composite_rows(0, fb_h_usize);
        }

        let dirty = (!needs_recomposite).then_some(&merged_ranges[..range_count]);
        self.scanout.present_bgra_rows(
            fb_w,
            fb_h,
            &self.composite_buf,
            false,
            new_cursor,
            &mut self.cursor_row_scratch,
            dirty,
        );
        self.last_cursor = new_cursor;
        self.scene_dirty = false;
        self.cursor_dirty = false;
        self.last_present = Instant::now();
    }
}

/// Blends a tightly-packed premultiplied BGRA8 source row over `dst_row` using a branchless,
/// division-free bit-exact `/ 255` formula over `[u8; 4]` chunks so LLVM auto-vectorizes the loop.
#[inline]
fn blend_premultiplied_bgra_row(dst_row: &mut [u8], src_row: &[u8]) {
    let (dst_pxs, _) = dst_row.as_chunks_mut::<4>();
    let (src_pxs, _) = src_row.as_chunks::<4>();
    for (dst_px, src_px) in dst_pxs.iter_mut().zip(src_pxs.iter()) {
        let inv = u32::from(255 - src_px[3]);
        let b = u32::from(dst_px[0]) * inv + 128;
        let g = u32::from(dst_px[1]) * inv + 128;
        let r = u32::from(dst_px[2]) * inv + 128;
        dst_px[0] = (u32::from(src_px[0]) + ((b + (b >> 8)) >> 8)).min(255) as u8;
        dst_px[1] = (u32::from(src_px[1]) + ((g + (g >> 8)) >> 8)).min(255) as u8;
        dst_px[2] = (u32::from(src_px[2]) + ((r + (r >> 8)) >> 8)).min(255) as u8;
        dst_px[3] = 255;
    }
}

#[cfg(test)]
mod tests {
    use super::blend_premultiplied_bgra_row;

    #[test]
    fn div255_blend_matches_exact_rounded_division_for_all_byte_pairs() {
        let mut dst = [0u8; 4];
        let mut src = [0u8; 4];
        for sa in 0u8..=255 {
            let inv = u32::from(255 - sa);
            for d in 0u8..=255 {
                dst = [d, d, d, 255];
                src = [0, 0, 0, sa];
                blend_premultiplied_bgra_row(&mut dst, &src);
                let expected = if sa == 0 {
                    d
                } else if sa == 255 {
                    0
                } else {
                    ((u32::from(d) * inv + 127) / 255) as u8
                };
                assert_eq!(dst[0], expected, "mismatch for d={d}, sa={sa}");
            }
        }
    }
}
