//! Pure-Rust X11 display, input, XIM/Compose, and GL presentation backend (`x11=rust`).
//!
//! Uses `x11rb::rust_connection::RustConnection` (zero `libX11`, zero `libxcb`, zero C X11
//! bindings), `crate::xkb` for XKB/Compose, `crate::gl_linux` for Core OpenGL 3.3 + DRI3/SHM/
//! PutImage presentation, and `crate::linux_desktop` for pure-Rust `zbus` portal integration.

mod clipboard;
mod cursors;
mod dialogs;
mod displays;
mod dnd;
mod keys;
mod present;
pub(crate) mod xim;

use crate::linux_desktop::portal::Desktop;
use crate::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::{c_int, c_void};
use std::os::fd::{AsRawFd, RawFd};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xkb;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ButtonPressEvent, CLIENT_MESSAGE_EVENT, ClientMessageEvent, Colormap,
    ColormapAlloc, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, GrabMode,
    GrabStatus, InputFocus, KeyPressEvent, PropMode, StackMode, VisualClass, Visualid, Window,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    pub(super) Atoms: AtomsCookie {
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        WM_CHANGE_STATE,
        WM_STATE,
        UTF8_STRING,
        TEXT,
        TARGETS,
        INCR,
        CLIPBOARD,
        PRIMARY,
        _NET_WM_NAME,
        _NET_WM_ICON_NAME,
        _NET_WM_STATE,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_MODAL,
        _NET_WM_STATE_DEMANDS_ATTENTION,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_WINDOW_TYPE_POPUP_MENU,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_ICON,
        _NET_WM_PID,
        _NET_WM_MOVERESIZE,
        _NET_ACTIVE_WINDOW,
        _NET_WORKAREA,
        _NET_WM_PING,
        _MOTIF_WM_HINTS,
        _XKB_RULES_NAMES,
        XdndAware,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndActionCopy,
        XdndSelection,
        XdndTypeList,
        TEXT_URI_LIST: b"text/uri-list",
        OKIT_SELECTION_DATA,
    }
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

const POLLIN: i16 = 0x0001;
#[cfg(target_os = "linux")]
const O_NONBLOCK: c_int = 0x0800;
#[cfg(target_os = "freebsd")]
const O_NONBLOCK: c_int = 0x0004;
#[cfg(target_os = "linux")]
const O_CLOEXEC: c_int = 0x80000;
#[cfg(target_os = "freebsd")]
const O_CLOEXEC: c_int = 0x0010_0000;

unsafe extern "C" {
    fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn poll(fds: *mut PollFd, nfds: usize, timeout: c_int) -> c_int;
}

/// Thread-safe nonblocking pipe waker polled alongside the X11 socket fd.
pub(crate) struct Wake {
    read_fd: RawFd,
    write_fd: RawFd,
    closed: AtomicBool,
}

impl Wake {
    fn new() -> Result<Self> {
        let mut fds = [-1 as c_int; 2];
        if unsafe { pipe2(fds.as_mut_ptr(), O_NONBLOCK | O_CLOEXEC) } != 0 {
            return Err(PlatformError::Io(std::io::Error::last_os_error()));
        }
        Ok(Self {
            read_fd: fds[0],
            write_fd: fds[1],
            closed: AtomicBool::new(false),
        })
    }

    pub fn wake(&self) {
        if !self.closed.load(Ordering::Acquire) {
            let byte = 1u8;
            unsafe {
                let _ = write(self.write_fd, (&byte as *const u8).cast(), 1);
            }
        }
    }

    pub fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe { read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }

    pub fn read_fd(&self) -> RawFd {
        self.read_fd
    }

    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        let byte = 1u8;
        unsafe {
            let _ = write(self.write_fd, (&byte as *const u8).cast(), 1);
        }
    }
}

impl Drop for Wake {
    fn drop(&mut self) {
        unsafe {
            close(self.read_fd);
            close(self.write_fd);
        }
    }
}

struct X11Window {
    id: WindowId,
    xwin: Window,
    depth: u8,
    foreign: bool,
    override_redirect: bool,
    explicit_destroy: bool,
    flags: WindowFlags,
    mode: WindowMode,
    position: (i32, i32),
    requested_popup_pos: (i32, i32),
    popup_pos_fixups: u8,
    popup_safe_rect: Option<Rect>,
    physical_size: (u32, u32),
    logical_size: (u32, u32),
    scale: f32,
    previous_metrics: WindowMetrics,
    min_size: (u32, u32),
    max_size: (u32, u32),
    focused: bool,
    vsync: bool,
    pointer: Option<(f32, f32)>,
    held_keys: HashSet<u8>,
    surface: Option<present::WindowSurface>,
}

impl X11Window {
    fn metrics(&self) -> WindowMetrics {
        WindowMetrics::new(
            (self.physical_size.0.max(1), self.physical_size.1.max(1)),
            (self.logical_size.0.max(1), self.logical_size.1.max(1)),
            self.scale,
        )
    }
}

struct MutableState {
    windows: BTreeMap<i32, X11Window>,
    xwin_to_id: HashMap<Window, WindowId>,
    external_destroyed: HashSet<i32>,
    popup_stack: Vec<WindowId>,
    popup_grab_window: Window,
    next_id: i32,
    events: Vec<PlatformEvent>,
    deferred_x_events: VecDeque<XEvent>,
    presenter: present::Presenter,
    keyboard: keys::Keyboard,
    xim: xim::XimEngine,
    clipboard: clipboard::Clipboard,
    dnd: dnd::DndState,
    cursors: cursors::Cursors,
    mouse_mode: MouseMode,
    focused_window: Option<WindowId>,
    default_icon: Option<(u32, u32, Vec<u8>)>,
}

pub(crate) struct X11Backend {
    conn: Rc<RustConnection>,
    screen_num: usize,
    root: Window,
    root_depth: u8,
    root_visual: Visualid,
    argb32_visual: Option<(Visualid, Colormap)>,
    helper_window: Window,
    atoms: Atoms,
    app_id: String,
    scale: Cell<f32>,
    extended: Cell<bool>,
    has_xfixes: bool,
    has_xi2: bool,
    state: RefCell<MutableState>,
    portal: Desktop,
    dialogs: dialogs::Dialogs,
    pub wake: Arc<Wake>,
}

impl X11Backend {
    pub fn new(config: &PlatformConfig, app_id: &str) -> Result<Rc<Self>> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| PlatformError::BackendUnavailable(format!("X11 connect failed: {e}")))?;
        let conn = Rc::new(conn);
        let screen =
            conn.setup().roots.get(screen_num).ok_or_else(|| {
                PlatformError::BackendUnavailable("X11 screen unavailable".into())
            })?;
        let root = screen.root;
        let root_depth = screen.root_depth;
        let root_visual = screen.root_visual;

        let atoms = Atoms::new(&*conn)
            .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?
            .reply()
            .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;

        // Find a 32-bit TrueColor visual for transparent windows when supported by the server.
        let argb32_visual = find_argb32_visual(screen).and_then(|vis| {
            let cmap = conn.generate_id().ok()?;
            conn.create_colormap(ColormapAlloc::NONE, cmap, root, vis)
                .ok()?;
            Some((vis, cmap))
        });

        // Unmapped InputOnly helper window for ICCCM selection ownership.
        let helper_window = conn
            .generate_id()
            .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            helper_window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            root_visual,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;

        let has_xfixes = conn
            .xfixes_query_version(4, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();
        let has_xi2 = conn
            .xinput_xi_query_version(2, 2)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();

        let (scale, _dpi) = displays::detect_scale_and_dpi(&*conn, screen_num);
        let wake = Arc::new(Wake::new()?);
        let event_waker = crate::EventWaker::x11(Arc::clone(&wake));
        let portal = Desktop::new(event_waker.clone());
        let dialogs = dialogs::Dialogs::new(event_waker);

        let presenter = present::Presenter::new(&*conn);
        let keyboard = keys::Keyboard::new(&*conn, root, atoms._XKB_RULES_NAMES);
        let xim_engine = xim::XimEngine::new(Rc::clone(&conn), screen_num);
        let clipboard = clipboard::Clipboard::new(helper_window);
        let cursors = cursors::Cursors::new(&*conn, screen_num);

        let backend = Rc::new(Self {
            conn,
            screen_num,
            root,
            root_depth,
            root_visual,
            argb32_visual,
            helper_window,
            atoms,
            app_id: app_id.to_string(),
            scale: Cell::new(scale),
            extended: Cell::new(false),
            has_xfixes,
            has_xi2,
            state: RefCell::new(MutableState {
                windows: BTreeMap::new(),
                xwin_to_id: HashMap::new(),
                external_destroyed: HashSet::new(),
                popup_stack: Vec::new(),
                popup_grab_window: x11rb::NONE,
                next_id: 1,
                events: Vec::new(),
                deferred_x_events: VecDeque::new(),
                presenter,
                keyboard,
                xim: xim_engine,
                clipboard,
                dnd: dnd::DndState::default(),
                cursors,
                mouse_mode: MouseMode::Visible,
                focused_window: None,
                default_icon: None,
            }),
            portal,
            dialogs,
            wake,
        });

        if config.primary_window_mode != PrimaryWindowMode::Hidden {
            let primary_cfg = WindowConfig {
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
            };
            backend.create_with_id(WindowId::PRIMARY, &primary_cfg)?;
            backend.show(WindowId::PRIMARY)?;
        }

        let _ = backend.conn.flush();
        Ok(backend)
    }

    pub fn ids(&self) -> Vec<WindowId> {
        self.state.borrow().windows.values().map(|w| w.id).collect()
    }

    pub fn x11_window_id(&self, id: WindowId) -> Result<Window> {
        self.state
            .borrow()
            .windows
            .get(&id.0)
            .map(|w| w.xwin)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }

    pub fn create(&self, config: &WindowConfig) -> Result<WindowId> {
        let id = {
            let mut st = self.state.borrow_mut();
            let id = WindowId(st.next_id);
            st.next_id = st.next_id.checked_add(1).ok_or(PlatformError::Internal)?;
            id
        };
        if let Err(err) = self.create_with_id(id, config) {
            let _ = self.destroy_internal(id);
            return Err(err);
        }
        self.show(id)?;
        Ok(id)
    }

    fn create_with_id(&self, id: WindowId, config: &WindowConfig) -> Result<()> {
        let scale = self.scale.get();
        let logical_w = if config.width == 0 { 320 } else { config.width };
        let logical_h = if config.height == 0 {
            240
        } else {
            config.height
        };
        let phys_w = ((logical_w as f32 * scale).round() as u32).max(1);
        let phys_h = ((logical_h as f32 * scale).round() as u32).max(1);

        let is_popup = config.flags.contains(WindowFlags::POPUP);
        let foreign_xid = match config.foreign_parent {
            Some(ForeignParent::X11(xid)) => {
                if xid == 0 || xid > u64::from(u32::MAX) {
                    return Err(PlatformError::InvalidWindowConfig(
                        "invalid X11 foreign parent XID".into(),
                    ));
                }
                let xid = xid as Window;
                // Synchronously verify the foreign parent XID exists and is a real window.
                let attrs = self
                    .conn
                    .get_window_attributes(xid)
                    .map_err(|e| PlatformError::InvalidWindowConfig(e.to_string()))?
                    .reply()
                    .map_err(|_| {
                        PlatformError::InvalidWindowConfig(format!(
                            "foreign X11 parent {xid:#x} does not exist"
                        ))
                    })?;
                let geom = self
                    .conn
                    .get_geometry(xid)
                    .map_err(|e| PlatformError::InvalidWindowConfig(e.to_string()))?
                    .reply()
                    .map_err(|_| {
                        PlatformError::InvalidWindowConfig(format!(
                            "foreign X11 parent {xid:#x} geometry unavailable"
                        ))
                    })?;
                Some((xid, geom.depth, attrs.visual))
            }
            Some(_) => {
                return Err(PlatformError::InvalidWindowConfig(
                    "expected ForeignParent::X11 on X11 backend".into(),
                ));
            }
            None => None,
        };

        let parent_xwin_for_popup = if let Some(parent_id) = config.parent {
            Some(self.x11_window_id(parent_id)?)
        } else {
            None
        };

        let (parent_xwin, depth, visual, colormap) = if let Some((fxid, fdepth, fvis)) = foreign_xid
        {
            (fxid, fdepth, fvis, None)
        } else if config.flags.contains(WindowFlags::TRANSPARENT)
            && let Some((vis, cmap)) = self.argb32_visual
        {
            (self.root, 32, vis, Some(cmap))
        } else {
            (self.root, self.root_depth, self.root_visual, None)
        };

        // Compute initial screen coordinates (absolute root coords for override_redirect popups).
        let (pos_x, pos_y, popup_safe_rect) = if is_popup {
            let (mut rx, mut ry) = (0i32, 0i32);
            if let Some(pxwin) = parent_xwin_for_popup
                && let Ok(c) = self.conn.translate_coordinates(pxwin, self.root, 0, 0)
                && let Ok(r) = c.reply()
            {
                rx = i32::from(r.dst_x);
                ry = i32::from(r.dst_y);
            }
            if let Some(anchor) = config.anchor {
                let ax = rx + (anchor.x * scale).round() as i32;
                let ay = ry + (anchor.y * scale).round() as i32;
                let aw = (anchor.width * scale).round().max(1.0);
                let ah = (anchor.height * scale).round().max(1.0);
                let safe = Rect::new(ax as f32, ay as f32, aw, ah);
                (ax, ay + ah as i32, Some(safe))
            } else {
                (rx, ry, None)
            }
        } else {
            (0, 0, None)
        };

        let xwin = self
            .conn
            .generate_id()
            .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;

        let event_mask = EventMask::EXPOSURE
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::ENTER_WINDOW
            | EventMask::LEAVE_WINDOW
            | EventMask::FOCUS_CHANGE
            | EventMask::PROPERTY_CHANGE;

        let mut aux = CreateWindowAux::new()
            .event_mask(event_mask)
            .border_pixel(0)
            .background_pixel(0);
        if let Some(cmap) = colormap {
            aux = aux.colormap(cmap);
        }
        if is_popup {
            aux = aux.override_redirect(1).save_under(1);
        }

        self.conn
            .create_window(
                depth,
                xwin,
                parent_xwin,
                pos_x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                pos_y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                phys_w.min(u16::MAX as u32) as u16,
                phys_h.min(u16::MAX as u32) as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &aux,
            )
            .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?
            .check()
            .map_err(|e| {
                if foreign_xid.is_some() {
                    PlatformError::InvalidWindowConfig(format!(
                        "failed to create child inside foreign X11 parent: {e}"
                    ))
                } else {
                    PlatformError::BackendUnavailable(format!("X11 CreateWindow failed: {e}"))
                }
            })?;

        // Apply ICCCM / EWMH / Motif / Xdnd metadata.
        self.apply_title_properties(xwin, &config.title);
        if foreign_xid.is_none() {
            let protocols = [self.atoms.WM_DELETE_WINDOW, self.atoms._NET_WM_PING];
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                xwin,
                self.atoms.WM_PROTOCOLS,
                AtomEnum::ATOM,
                &protocols,
            );
            let mut wm_class = Vec::with_capacity(self.app_id.len() * 2 + 2);
            wm_class.extend_from_slice(self.app_id.as_bytes());
            wm_class.push(0);
            wm_class.extend_from_slice(self.app_id.as_bytes());
            wm_class.push(0);
            let _ = self.conn.change_property8(
                PropMode::REPLACE,
                xwin,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                &wm_class,
            );
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                xwin,
                self.atoms._NET_WM_PID,
                AtomEnum::CARDINAL,
                &[std::process::id()],
            );
            let win_type = if is_popup {
                self.atoms._NET_WM_WINDOW_TYPE_POPUP_MENU
            } else if config.flags.contains(WindowFlags::TRANSIENT) {
                self.atoms._NET_WM_WINDOW_TYPE_DIALOG
            } else {
                self.atoms._NET_WM_WINDOW_TYPE_NORMAL
            };
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                xwin,
                self.atoms._NET_WM_WINDOW_TYPE,
                AtomEnum::ATOM,
                &[win_type],
            );

            let mut wm_states = Vec::new();
            if config.flags.contains(WindowFlags::ALWAYS_ON_TOP) {
                wm_states.push(self.atoms._NET_WM_STATE_ABOVE);
            }
            if is_popup {
                // Tag override_redirect popups with _NET_WM_STATE_MODAL so XWayland compositors
                // with floating-workspace open-size rules preserve requested breakout geometry.
                wm_states.push(self.atoms._NET_WM_STATE_MODAL);
            }
            if !wm_states.is_empty() {
                let _ = self.conn.change_property32(
                    PropMode::REPLACE,
                    xwin,
                    self.atoms._NET_WM_STATE,
                    AtomEnum::ATOM,
                    &wm_states,
                );
            }

            // Skip WM_TRANSIENT_FOR on override_redirect popups (matching a150a0d).
            if !is_popup && let Some(pxwin) = parent_xwin_for_popup {
                let _ = self.conn.change_property32(
                    PropMode::REPLACE,
                    xwin,
                    AtomEnum::WM_TRANSIENT_FOR,
                    AtomEnum::WINDOW,
                    &[pxwin],
                );
            }

            self.apply_motif_hints(xwin, config.flags, is_popup);
            self.apply_size_hints(xwin, config.flags, (phys_w, phys_h), (0, 0), (0, 0));
            if !is_popup {
                dnd::DndState::advertise(&*self.conn, &self.atoms, xwin);
            }
        }

        let mut st = self.state.borrow_mut();
        let surface = st
            .presenter
            .create_surface(&*self.conn, xwin, phys_w, phys_h)
            .ok();
        let hidden_cursor = matches!(
            st.mouse_mode,
            MouseMode::Hidden | MouseMode::Captured | MouseMode::ConfinedHidden
        );
        st.cursors
            .apply_to_window(&*self.conn, self.root, xwin, hidden_cursor);
        st.xim.register_window(id, xwin);

        let default_icon = st.default_icon.clone();
        let metrics = WindowMetrics::new((phys_w, phys_h), (logical_w, logical_h), scale);
        st.xwin_to_id.insert(xwin, id);
        st.windows.insert(
            id.0,
            X11Window {
                id,
                xwin,
                depth,
                foreign: foreign_xid.is_some(),
                override_redirect: is_popup,
                explicit_destroy: false,
                flags: config.flags,
                mode: WindowMode::Windowed,
                position: (pos_x, pos_y),
                requested_popup_pos: (pos_x, pos_y),
                popup_pos_fixups: if is_popup { 2 } else { 0 },
                popup_safe_rect,
                physical_size: (phys_w, phys_h),
                logical_size: (logical_w, logical_h),
                scale,
                previous_metrics: metrics,
                min_size: (0, 0),
                max_size: (0, 0),
                focused: false,
                vsync: true,
                pointer: None,
                held_keys: HashSet::new(),
                surface,
            },
        );
        if is_popup {
            st.popup_stack.push(id);
        }
        drop(st);

        if foreign_xid.is_none()
            && let Some((iw, ih, pixels)) = default_icon
        {
            let _ = self.set_icon(id, iw, ih, &pixels);
        }
        Ok(())
    }

    pub fn show(&self, id: WindowId) -> Result<()> {
        let (xwin, is_popup, no_focus) = {
            let st = self.state.borrow();
            let w = st
                .windows
                .get(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            (
                w.xwin,
                w.override_redirect,
                w.flags.contains(WindowFlags::NO_FOCUS),
            )
        };
        let _ = self.conn.map_window(xwin);
        if is_popup {
            let _ = self.conn.configure_window(
                xwin,
                &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
            );
        }
        let _ = self.conn.sync();
        if is_popup && !no_focus {
            self.grab_popup_pointer(id);
        }
        Ok(())
    }

    pub fn destroy(&self, id: WindowId) -> Result<()> {
        if id == WindowId::PRIMARY {
            return Err(PlatformError::CannotDestroyPrimaryWindow);
        }
        if self.state.borrow_mut().external_destroyed.remove(&id.0) {
            return Ok(());
        }
        self.destroy_internal(id)
    }

    fn destroy_internal(&self, id: WindowId) -> Result<()> {
        let mut st = self.state.borrow_mut();
        let Some(mut w) = st.windows.remove(&id.0) else {
            return Err(PlatformError::InvalidWindow(id.0));
        };
        w.explicit_destroy = true;
        st.xwin_to_id.remove(&w.xwin);
        st.popup_stack.retain(|&pid| pid != id);
        if st.focused_window == Some(id) {
            st.focused_window = None;
        }
        st.xim.unregister_window(w.xwin);
        if let Some(mut surface) = w.surface.take() {
            st.presenter.destroy_surface(&*self.conn, &mut surface);
        }
        let next_grab = if st.popup_grab_window == w.xwin {
            st.popup_grab_window = x11rb::NONE;
            Some(st.popup_stack.last().copied())
        } else {
            None
        };
        let xwin = w.xwin;
        drop(st);

        let _ = self.conn.destroy_window(xwin);
        if let Some(next) = next_grab {
            if let Some(pid) = next {
                self.grab_popup_pointer(pid);
            } else {
                self.ungrab_popup_pointer();
            }
        }
        let _ = self.conn.flush();
        Ok(())
    }

    fn grab_popup_pointer(&self, id: WindowId) {
        let mut st = self.state.borrow_mut();
        if matches!(
            st.mouse_mode,
            MouseMode::Captured | MouseMode::Confined | MouseMode::ConfinedHidden
        ) {
            return;
        }
        let Some(xwin) = st.windows.get(&id.0).map(|w| w.xwin) else {
            return;
        };
        if st.popup_grab_window == xwin {
            return;
        }
        let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        if let Ok(cookie) = self.conn.grab_pointer(
            true,
            xwin,
            mask,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            x11rb::NONE,
            x11rb::NONE,
            x11rb::CURRENT_TIME,
        ) && let Ok(reply) = cookie.reply()
            && reply.status == GrabStatus::SUCCESS
        {
            st.popup_grab_window = xwin;
        }
    }

    fn ungrab_popup_pointer(&self) {
        let mut st = self.state.borrow_mut();
        if st.popup_grab_window == x11rb::NONE {
            return;
        }
        st.popup_grab_window = x11rb::NONE;
        if !matches!(
            st.mouse_mode,
            MouseMode::Captured | MouseMode::Confined | MouseMode::ConfinedHidden
        ) {
            let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
            let _ = self.conn.flush();
        }
    }

    fn apply_title_properties(&self, xwin: Window, title: &str) {
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            xwin,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            title.as_bytes(),
        );
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            xwin,
            self.atoms._NET_WM_NAME,
            self.atoms.UTF8_STRING,
            title.as_bytes(),
        );
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            xwin,
            self.atoms._NET_WM_ICON_NAME,
            self.atoms.UTF8_STRING,
            title.as_bytes(),
        );
    }

    fn apply_motif_hints(&self, xwin: Window, flags: WindowFlags, is_popup: bool) {
        const MWM_HINTS_DECORATIONS: u32 = 1 << 1;
        let decorated = !is_popup && !flags.contains(WindowFlags::BORDERLESS);
        let hints: [u32; 5] = [MWM_HINTS_DECORATIONS, 0, u32::from(decorated), 0, 0];
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            xwin,
            self.atoms._MOTIF_WM_HINTS,
            self.atoms._MOTIF_WM_HINTS,
            &hints,
        );
    }

    fn apply_size_hints(
        &self,
        xwin: Window,
        flags: WindowFlags,
        phys_size: (u32, u32),
        min: (u32, u32),
        max: (u32, u32),
    ) {
        // ICCCM WM_NORMAL_HINTS (18 u32s): flags, x, y, w, h, min_w, min_h, max_w, max_h, ...
        const P_MIN_SIZE: u32 = 1 << 4;
        const P_MAX_SIZE: u32 = 1 << 5;
        let mut hints = [0u32; 18];
        if !flags.contains(WindowFlags::RESIZABLE) {
            hints[0] = P_MIN_SIZE | P_MAX_SIZE;
            hints[5] = phys_size.0;
            hints[6] = phys_size.1;
            hints[7] = phys_size.0;
            hints[8] = phys_size.1;
        } else {
            if min.0 > 0 || min.1 > 0 {
                hints[0] |= P_MIN_SIZE;
                hints[5] = min.0.max(1);
                hints[6] = min.1.max(1);
            }
            if max.0 > 0 || max.1 > 0 {
                hints[0] |= P_MAX_SIZE;
                hints[7] = if max.0 > 0 { max.0 } else { 32767 };
                hints[8] = if max.1 > 0 { max.1 } else { 32767 };
            }
        }
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            xwin,
            AtomEnum::WM_NORMAL_HINTS,
            AtomEnum::WM_SIZE_HINTS,
            &hints,
        );
    }

    fn send_wm_state(&self, xwin: Window, action: u32, prop1: Atom, prop2: Atom) {
        let msg = ClientMessageEvent {
            response_type: CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: xwin,
            type_: self.atoms._NET_WM_STATE,
            data: [action, prop1, prop2, 1, 0].into(),
        };
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            msg,
        );
    }

    pub fn set_title(&self, id: WindowId, title: &str) -> Result<()> {
        let xwin = self.x11_window_id(id)?;
        self.apply_title_properties(xwin, title);
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn metrics(&self, id: WindowId) -> Result<WindowMetrics> {
        self.state
            .borrow()
            .windows
            .get(&id.0)
            .map(X11Window::metrics)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }

    pub fn set_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(PlatformError::InvalidArgument(
                "window size must be positive".into(),
            ));
        }
        let (xwin, phys_w, phys_h, flags, min_s, max_s, foreign) = {
            let mut st = self.state.borrow_mut();
            let w = st
                .windows
                .get_mut(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            let phys_w = ((width as f32 * w.scale).round() as u32).max(1);
            let phys_h = ((height as f32 * w.scale).round() as u32).max(1);
            w.logical_size = (width, height);
            w.physical_size = (phys_w, phys_h);
            (
                w.xwin, phys_w, phys_h, w.flags, w.min_size, w.max_size, w.foreign,
            )
        };
        if !foreign && !flags.contains(WindowFlags::RESIZABLE) {
            self.apply_size_hints(xwin, flags, (phys_w, phys_h), min_s, max_s);
        }
        let _ = self.conn.configure_window(
            xwin,
            &ConfigureWindowAux::new().width(phys_w).height(phys_h),
        );
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn position(&self, id: WindowId) -> Result<(i32, i32)> {
        let (xwin, foreign) = {
            let st = self.state.borrow();
            let w = st
                .windows
                .get(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            (w.xwin, w.foreign)
        };
        if foreign {
            if let Ok(c) = self.conn.get_geometry(xwin)
                && let Ok(g) = c.reply()
            {
                return Ok((i32::from(g.x), i32::from(g.y)));
            }
        } else if let Ok(c) = self.conn.translate_coordinates(xwin, self.root, 0, 0)
            && let Ok(r) = c.reply()
        {
            return Ok((i32::from(r.dst_x), i32::from(r.dst_y)));
        }
        Ok(self
            .state
            .borrow()
            .windows
            .get(&id.0)
            .map_or((0, 0), |w| w.position))
    }

    pub fn set_position(&self, id: WindowId, x: i32, y: i32) -> Result<()> {
        let xwin = {
            let mut st = self.state.borrow_mut();
            let w = st
                .windows
                .get_mut(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            w.position = (x, y);
            if w.override_redirect {
                w.requested_popup_pos = (x, y);
            }
            w.xwin
        };
        let _ = self
            .conn
            .configure_window(xwin, &ConfigureWindowAux::new().x(x).y(y));
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn min_size(&self, id: WindowId) -> Result<(u32, u32)> {
        self.state
            .borrow()
            .windows
            .get(&id.0)
            .map(|w| w.min_size)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }

    pub fn max_size(&self, id: WindowId) -> Result<(u32, u32)> {
        self.state
            .borrow()
            .windows
            .get(&id.0)
            .map(|w| w.max_size)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }

    pub fn set_min_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        let (xwin, flags, phys, min, max) = {
            let mut st = self.state.borrow_mut();
            let w = st
                .windows
                .get_mut(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            w.min_size = (width, height);
            let min_phys = (
                (width as f32 * w.scale).round() as u32,
                (height as f32 * w.scale).round() as u32,
            );
            let max_phys = (
                (w.max_size.0 as f32 * w.scale).round() as u32,
                (w.max_size.1 as f32 * w.scale).round() as u32,
            );
            (w.xwin, w.flags, w.physical_size, min_phys, max_phys)
        };
        self.apply_size_hints(xwin, flags, phys, min, max);
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn set_max_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        let (xwin, flags, phys, min, max) = {
            let mut st = self.state.borrow_mut();
            let w = st
                .windows
                .get_mut(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            w.max_size = (width, height);
            let min_phys = (
                (w.min_size.0 as f32 * w.scale).round() as u32,
                (w.min_size.1 as f32 * w.scale).round() as u32,
            );
            let max_phys = (
                (width as f32 * w.scale).round() as u32,
                (height as f32 * w.scale).round() as u32,
            );
            (w.xwin, w.flags, w.physical_size, min_phys, max_phys)
        };
        self.apply_size_hints(xwin, flags, phys, min, max);
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn mode(&self, id: WindowId) -> Result<WindowMode> {
        let xwin = self.x11_window_id(id)?;
        if let Ok(c) =
            self.conn
                .get_property(false, xwin, self.atoms._NET_WM_STATE, AtomEnum::ATOM, 0, 64)
            && let Ok(reply) = c.reply()
            && let Some(iter) = reply.value32()
        {
            let states: Vec<Atom> = iter.collect();
            if states.contains(&self.atoms._NET_WM_STATE_FULLSCREEN) {
                return Ok(WindowMode::Fullscreen);
            }
            if states.contains(&self.atoms._NET_WM_STATE_HIDDEN) {
                return Ok(WindowMode::Minimized);
            }
            if states.contains(&self.atoms._NET_WM_STATE_MAXIMIZED_HORZ)
                && states.contains(&self.atoms._NET_WM_STATE_MAXIMIZED_VERT)
            {
                return Ok(WindowMode::Maximized);
            }
        }
        self.state
            .borrow()
            .windows
            .get(&id.0)
            .map(|w| w.mode)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }

    pub fn set_mode(&self, id: WindowId, mode: WindowMode) -> Result<()> {
        let xwin = {
            let mut st = self.state.borrow_mut();
            let w = st
                .windows
                .get_mut(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            w.mode = mode;
            w.xwin
        };
        match mode {
            WindowMode::Windowed => {
                self.send_wm_state(xwin, 0, self.atoms._NET_WM_STATE_FULLSCREEN, 0);
                self.send_wm_state(
                    xwin,
                    0,
                    self.atoms._NET_WM_STATE_MAXIMIZED_HORZ,
                    self.atoms._NET_WM_STATE_MAXIMIZED_VERT,
                );
                let _ = self.conn.map_window(xwin);
            }
            WindowMode::Minimized => {
                let msg = ClientMessageEvent {
                    response_type: CLIENT_MESSAGE_EVENT,
                    format: 32,
                    sequence: 0,
                    window: xwin,
                    type_: self.atoms.WM_CHANGE_STATE,
                    data: [3, 0, 0, 0, 0].into(), // IconicState = 3
                };
                let _ = self.conn.send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    msg,
                );
            }
            WindowMode::Maximized => {
                self.send_wm_state(xwin, 0, self.atoms._NET_WM_STATE_FULLSCREEN, 0);
                self.send_wm_state(
                    xwin,
                    1,
                    self.atoms._NET_WM_STATE_MAXIMIZED_HORZ,
                    self.atoms._NET_WM_STATE_MAXIMIZED_VERT,
                );
            }
            WindowMode::Fullscreen | WindowMode::ExclusiveFullscreen => {
                self.send_wm_state(xwin, 1, self.atoms._NET_WM_STATE_FULLSCREEN, 0);
            }
        }
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn flag(&self, id: WindowId, flag: WindowFlags) -> Result<bool> {
        validate_single_flag(flag)?;
        self.state
            .borrow()
            .windows
            .get(&id.0)
            .map(|w| w.flags.contains(flag))
            .ok_or(PlatformError::InvalidWindow(id.0))
    }

    pub fn set_flag(&self, id: WindowId, flag: WindowFlags, enabled: bool) -> Result<()> {
        validate_single_flag(flag)?;
        let (xwin, flags, is_popup, phys, min, max) = {
            let mut st = self.state.borrow_mut();
            let w = st
                .windows
                .get_mut(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            w.flags.set(flag, enabled);
            let min_phys = (
                (w.min_size.0 as f32 * w.scale).round() as u32,
                (w.min_size.1 as f32 * w.scale).round() as u32,
            );
            let max_phys = (
                (w.max_size.0 as f32 * w.scale).round() as u32,
                (w.max_size.1 as f32 * w.scale).round() as u32,
            );
            (
                w.xwin,
                w.flags,
                w.override_redirect,
                w.physical_size,
                min_phys,
                max_phys,
            )
        };
        if flag == WindowFlags::BORDERLESS {
            self.apply_motif_hints(xwin, flags, is_popup);
        } else if flag == WindowFlags::RESIZABLE {
            self.apply_size_hints(xwin, flags, phys, min, max);
        } else if flag == WindowFlags::ALWAYS_ON_TOP {
            self.send_wm_state(xwin, u32::from(enabled), self.atoms._NET_WM_STATE_ABOVE, 0);
        }
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn activate(&self, id: WindowId) -> Result<()> {
        let xwin = self.x11_window_id(id)?;
        let msg = ClientMessageEvent {
            response_type: CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: xwin,
            type_: self.atoms._NET_ACTIVE_WINDOW,
            data: [1, x11rb::CURRENT_TIME, 0, 0, 0].into(),
        };
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            msg,
        );
        let _ = self
            .conn
            .set_input_focus(InputFocus::POINTER_ROOT, xwin, x11rb::CURRENT_TIME);
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn focused(&self, id: WindowId) -> Result<bool> {
        let xwin = self.x11_window_id(id)?;
        if let Ok(c) = self.conn.get_input_focus()
            && let Ok(r) = c.reply()
        {
            return Ok(r.focus == xwin);
        }
        self.state
            .borrow()
            .windows
            .get(&id.0)
            .map(|w| w.focused)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }

    pub fn attention(&self, id: WindowId) -> Result<()> {
        let xwin = self.x11_window_id(id)?;
        self.send_wm_state(xwin, 1, self.atoms._NET_WM_STATE_DEMANDS_ATTENTION, 0);
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn drag(&self, id: WindowId, edge: Option<WindowResizeEdge>) -> Result<()> {
        let xwin = self.x11_window_id(id)?;
        let direction: u32 = match edge {
            None => 8, // _NET_WM_MOVERESIZE_MOVE
            Some(WindowResizeEdge::TopLeft) => 0,
            Some(WindowResizeEdge::Top) => 1,
            Some(WindowResizeEdge::TopRight) => 2,
            Some(WindowResizeEdge::Right) => 3,
            Some(WindowResizeEdge::BottomRight) => 4,
            Some(WindowResizeEdge::Bottom) => 5,
            Some(WindowResizeEdge::BottomLeft) => 6,
            Some(WindowResizeEdge::Left) => 7,
        };
        let (rx, ry) = self
            .conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| (u32::from(r.root_x as u16), u32::from(r.root_y as u16)))
            .unwrap_or((0, 0));
        let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        let msg = ClientMessageEvent {
            response_type: CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: xwin,
            type_: self.atoms._NET_WM_MOVERESIZE,
            data: [rx, ry, direction, 1, 1].into(),
        };
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            msg,
        );
        let _ = self.conn.flush();
        Ok(())
    }

    // --- OpenGL & Presentation ---

    pub fn make_current(&self, id: WindowId) -> Result<()> {
        let mut st = self.state.borrow_mut();
        let state = &mut *st;
        let w = state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        let (pw, ph) = (w.physical_size.0.max(1), w.physical_size.1.max(1));
        if w.surface.is_none() {
            w.surface = Some(
                state
                    .presenter
                    .create_surface(&*self.conn, w.xwin, pw, ph)?,
            );
        }
        let surface = w.surface.as_mut().unwrap();
        state.presenter.make_current(surface, pw, ph)
    }

    pub fn framebuffer_id(&self, id: WindowId) -> u32 {
        self.state
            .borrow()
            .windows
            .get(&id.0)
            .and_then(|w| w.surface.as_ref())
            .map_or(0, present::Presenter::framebuffer_id)
    }

    pub fn swap(&self, id: WindowId) -> Result<()> {
        let mut st = self.state.borrow_mut();
        let state = &mut *st;
        let w = state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        let (pw, ph) = (w.physical_size.0.max(1), w.physical_size.1.max(1));
        if w.surface.is_none() {
            w.surface = Some(
                state
                    .presenter
                    .create_surface(&*self.conn, w.xwin, pw, ph)?,
            );
        }
        let xwin = w.xwin;
        let depth = w.depth;
        let vsync = w.vsync;
        let surface = w.surface.as_mut().unwrap();
        state
            .presenter
            .present(&*self.conn, xwin, depth, surface, vsync)
    }

    pub fn set_vsync(&self, id: WindowId, enabled: bool) -> Result<()> {
        let mut st = self.state.borrow_mut();
        let w = st
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        w.vsync = enabled;
        Ok(())
    }

    pub fn vsync(&self, id: WindowId) -> Result<bool> {
        self.state
            .borrow()
            .windows
            .get(&id.0)
            .map(|w| w.vsync)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }

    pub fn gl_proc_address(&self, name: &str) -> *const c_void {
        self.state.borrow().presenter.get_proc_address(name)
    }

    // --- IME ---

    pub fn set_ime_active(&self, id: WindowId, active: bool) -> Result<()> {
        let xwin = self.x11_window_id(id)?;
        self.state.borrow_mut().xim.set_active(xwin, active);
        Ok(())
    }

    pub fn set_ime_rect(&self, id: WindowId, rect: Rect) -> Result<()> {
        let (xwin, scale) = {
            let st = self.state.borrow();
            let w = st
                .windows
                .get(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            (w.xwin, w.scale)
        };
        self.state.borrow_mut().xim.set_spot_rect(xwin, rect, scale);
        Ok(())
    }

    // --- Clipboard ---

    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        self.state
            .borrow_mut()
            .clipboard
            .set(&*self.conn, &self.atoms, false, text)
    }

    pub fn clipboard(&self) -> Result<String> {
        let mut st = self.state.borrow_mut();
        let state = &mut *st;
        state.clipboard.get(
            &*self.conn,
            &self.atoms,
            false,
            &mut state.deferred_x_events,
        )
    }

    pub fn has_clipboard(&self) -> bool {
        self.state
            .borrow()
            .clipboard
            .has_clipboard(&*self.conn, &self.atoms)
    }

    pub fn set_primary_clipboard(&self, text: &str) -> Result<()> {
        self.state
            .borrow_mut()
            .clipboard
            .set(&*self.conn, &self.atoms, true, text)
    }

    pub fn primary_clipboard(&self) -> Result<String> {
        let mut st = self.state.borrow_mut();
        let state = &mut *st;
        state
            .clipboard
            .get(&*self.conn, &self.atoms, true, &mut state.deferred_x_events)
    }

    // --- Cursors, Mouse Mode, Icons ---

    pub fn set_cursor(&self, shape: CursorShape) -> Result<()> {
        let mut st = self.state.borrow_mut();
        st.cursors.shape = shape;
        let hidden = matches!(
            st.mouse_mode,
            MouseMode::Hidden | MouseMode::Captured | MouseMode::ConfinedHidden
        );
        let xwins: Vec<Window> = st.windows.values().map(|w| w.xwin).collect();
        for xwin in xwins {
            st.cursors
                .apply_to_window(&*self.conn, self.root, xwin, hidden);
        }
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn cursor(&self) -> CursorShape {
        self.state.borrow().cursors.shape
    }

    pub fn custom_cursor(
        &self,
        shape: CursorShape,
        width: u32,
        height: u32,
        rgba8: &[u8],
        hotspot: (f32, f32),
    ) -> Result<()> {
        let mut st = self.state.borrow_mut();
        st.cursors.set_custom(
            &*self.conn,
            self.root,
            shape,
            (width, height),
            rgba8,
            hotspot,
        )?;
        let current = st.cursors.shape;
        drop(st);
        if current == shape {
            self.set_cursor(shape)?;
        }
        Ok(())
    }

    pub fn clear_cursor(&self, shape: CursorShape) -> Result<()> {
        let mut st = self.state.borrow_mut();
        st.cursors.clear_custom(&*self.conn, shape);
        let current = st.cursors.shape;
        drop(st);
        if current == shape {
            self.set_cursor(shape)?;
        }
        Ok(())
    }

    pub fn set_default_icon(&self, width: u32, height: u32, rgba8: &[u8]) -> Result<()> {
        crate::headless::validate_image(width, height, rgba8)?;
        self.state.borrow_mut().default_icon = Some((width, height, rgba8.to_vec()));
        let ids = self.ids();
        for id in ids {
            let _ = self.set_icon(id, width, height, rgba8);
        }
        Ok(())
    }

    pub fn set_icon(&self, id: WindowId, width: u32, height: u32, rgba8: &[u8]) -> Result<()> {
        crate::headless::validate_image(width, height, rgba8)?;
        let xwin = self.x11_window_id(id)?;
        // _NET_WM_ICON is CARDINAL32: [width, height, ARGB32 pixels...].
        let mut data = Vec::with_capacity(2 + (width as usize) * (height as usize));
        data.push(width);
        data.push(height);
        for px in rgba8.as_chunks::<4>().0 {
            let argb = (u32::from(px[3]) << 24)
                | (u32::from(px[0]) << 16)
                | (u32::from(px[1]) << 8)
                | u32::from(px[2]);
            data.push(argb);
        }
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            xwin,
            self.atoms._NET_WM_ICON,
            AtomEnum::CARDINAL,
            &data,
        );
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn set_mouse_mode(&self, mode: MouseMode) -> Result<()> {
        let (old_mode, focused_xwin) = {
            let mut st = self.state.borrow_mut();
            let old = st.mouse_mode;
            st.mouse_mode = mode;
            let fx = st
                .focused_window
                .and_then(|id| st.windows.get(&id.0))
                .or_else(|| st.windows.values().next())
                .map(|w| w.xwin);
            (old, fx)
        };

        let was_confined = matches!(
            old_mode,
            MouseMode::Captured | MouseMode::Confined | MouseMode::ConfinedHidden
        );
        let now_confined = matches!(
            mode,
            MouseMode::Captured | MouseMode::Confined | MouseMode::ConfinedHidden
        );

        if was_confined && !now_confined {
            let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        }
        if now_confined && let Some(xwin) = focused_xwin {
            let _ = self.conn.grab_pointer(
                true,
                xwin,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                xwin,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            );
        }

        if self.has_xfixes
            && let Some(xwin) = focused_xwin
        {
            let was_hidden = matches!(
                old_mode,
                MouseMode::Hidden | MouseMode::Captured | MouseMode::ConfinedHidden
            );
            let now_hidden = matches!(
                mode,
                MouseMode::Hidden | MouseMode::Captured | MouseMode::ConfinedHidden
            );
            if now_hidden && !was_hidden {
                let _ = self.conn.xfixes_hide_cursor(xwin);
            } else if !now_hidden && was_hidden {
                let _ = self.conn.xfixes_show_cursor(xwin);
            }
        }

        if self.has_xi2 {
            let mask_val = if mode == MouseMode::Captured {
                xinput::XIEventMask::RAW_MOTION
            } else {
                xinput::XIEventMask::default()
            };
            let _ = self.conn.xinput_xi_select_events(
                self.root,
                &[xinput::EventMask {
                    deviceid: 2, // XIAllMasterDevices
                    mask: vec![mask_val],
                }],
            );
        }

        let shape = self.cursor();
        self.set_cursor(shape)
    }

    pub fn mouse_mode(&self) -> MouseMode {
        self.state.borrow().mouse_mode
    }

    pub fn warp(&self, id: WindowId, x: f32, y: f32) -> Result<()> {
        let (xwin, scale) = {
            let st = self.state.borrow();
            let w = st
                .windows
                .get(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            (w.xwin, w.scale)
        };
        let px = (x * scale).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        let py = (y * scale).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        let _ = self
            .conn
            .warp_pointer(x11rb::NONE, xwin, 0, 0, 0, 0, px, py);
        let _ = self.conn.flush();
        Ok(())
    }

    // --- Desktop / Portal / Displays / Dialogs ---

    pub fn set_keep_on(&self, enabled: bool) -> Result<()> {
        self.portal.keep_on(enabled)
    }

    pub fn keep_on(&self) -> bool {
        self.portal.kept_on()
    }

    pub fn appearance(&self) -> Appearance {
        self.portal.appearance()
    }

    pub fn accent(&self) -> Result<[f32; 4]> {
        Ok(self.portal.accent())
    }

    pub fn preferences(&self) -> AccessibilityPreferences {
        self.portal.preferences()
    }

    pub fn open_url(&self, uri: &str) -> Result<()> {
        self.portal.open_uri(uri)
    }

    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        displays::query_displays(&*self.conn, self.screen_num, self.atoms._NET_WORKAREA)
    }

    pub fn current_display(&self, id: WindowId) -> Result<DisplayId> {
        let (x, y) = self.position(id)?;
        let m = self.metrics(id)?;
        let cx = x as f32 + m.physical_size.0 as f32 * 0.5;
        let cy = y as f32 + m.physical_size.1 as f32 * 0.5;
        let all = self.displays()?;
        Ok(displays::display_for_point(&all, cx, cy))
    }

    pub fn show_file_dialog(&self, id: WindowId, options: &FileDialogOptions) -> Result<u64> {
        let xwin = self.x11_window_id(id)?;
        self.dialogs.show(id, xwin, options)
    }

    pub fn cancel_file_dialog(&self, request_id: u64) -> Result<()> {
        self.dialogs.cancel(request_id)
    }

    // --- Event Loop ---

    pub fn set_extended(&self, enabled: bool) {
        self.extended.set(enabled);
    }

    pub fn wait(&self, timeout: Option<Duration>, cpp_wake_fd: Option<RawFd>) -> Result<()> {
        {
            let st = self.state.borrow();
            if !st.events.is_empty() || !st.deferred_x_events.is_empty() || self.dialogs.pending() {
                return Ok(());
            }
        }
        let _ = self.conn.flush();
        // Check if x11rb already buffered an incoming event without blocking.
        if let Ok(Some(ev)) = self.conn.poll_for_event() {
            self.state.borrow_mut().deferred_x_events.push_back(ev);
            return Ok(());
        }

        let mut fds = Vec::with_capacity(3);
        fds.push(PollFd {
            fd: self.conn.stream().as_raw_fd(),
            events: POLLIN,
            revents: 0,
        });
        fds.push(PollFd {
            fd: self.wake.read_fd(),
            events: POLLIN,
            revents: 0,
        });
        if let Some(fd) = cpp_wake_fd
            && fd >= 0
        {
            fds.push(PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            });
        }
        let timeout_ms: c_int = match timeout {
            None => -1,
            Some(d) => d.as_millis().min(c_int::MAX as u128) as c_int,
        };
        let rc = unsafe { poll(fds.as_mut_ptr(), fds.len(), timeout_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(PlatformError::Io(err));
            }
        }
        if fds[1].revents & POLLIN != 0 {
            self.wake.drain();
        }
        Ok(())
    }

    pub fn poll(&self) -> Vec<PlatformEvent> {
        self.wake.drain();
        let _ = self.conn.flush();

        // Drain deferred X events first, then all queued socket events.
        loop {
            let next = { self.state.borrow_mut().deferred_x_events.pop_front() };
            let ev = match next {
                Some(ev) => ev,
                None => match self.conn.poll_for_event() {
                    Ok(Some(ev)) => ev,
                    _ => break,
                },
            };
            self.handle_x11_event(ev);
        }

        // Emit metric change events for any window whose size/scale changed.
        {
            let mut st = self.state.borrow_mut();
            let mut metric_events = Vec::new();
            for w in st.windows.values_mut() {
                let m = w.metrics();
                let old = w.previous_metrics;
                w.previous_metrics = m;
                if (m.scale_factor - old.scale_factor).abs() > 0.0001 {
                    metric_events.push(PlatformEvent::WindowScaleChanged {
                        window_id: w.id,
                        physical_size: m.physical_size,
                        logical_size: m.logical_size,
                        scale_factor: m.scale_factor,
                    });
                }
                if m.physical_size != old.physical_size || m.logical_size != old.logical_size {
                    metric_events.push(PlatformEvent::WindowResized {
                        window_id: w.id,
                        physical_size: m.physical_size,
                        logical_size: m.logical_size,
                        scale_factor: m.scale_factor,
                    });
                }
            }
            st.events.extend(metric_events);
        }

        let mut out = std::mem::take(&mut self.state.borrow_mut().events);
        let portal_events = self.portal.take_events();
        if self.extended.get() {
            out.extend(portal_events);
        }
        out.extend(self.dialogs.take());
        out
    }

    fn handle_x11_event(&self, ev: XEvent) {
        // 1. Let XIM inspect transport events first.
        let (xim_consumed, xim_outputs) = {
            let mut st = self.state.borrow_mut();
            let consumed = st.xim.filter_x11_event(&ev);
            let outputs = st.xim.take_outputs();
            (consumed, outputs)
        };
        for output in xim_outputs {
            match output {
                xim::XimOutput::Event(pe) => self.state.borrow_mut().events.push(pe),
                xim::XimOutput::ForwardedKey(kp) => self.dispatch_key_event(&kp, true),
            }
        }
        if xim_consumed {
            return;
        }

        match ev {
            XEvent::ClientMessage(msg) => self.handle_client_message(&msg),
            XEvent::ConfigureNotify(cfg) => self.handle_configure_notify(cfg),
            XEvent::DestroyNotify(dn) => self.handle_destroy_notify(dn.window),
            XEvent::FocusIn(fi) => self.handle_focus(fi.event, true),
            XEvent::FocusOut(fo) => self.handle_focus(fo.event, false),
            XEvent::EnterNotify(en) => {
                let mut st = self.state.borrow_mut();
                if let Some(&id) = st.xwin_to_id.get(&en.event)
                    && self.extended.get()
                {
                    st.events
                        .push(PlatformEvent::PointerEntered { window_id: id });
                }
            }
            XEvent::LeaveNotify(ln) => {
                let mut st = self.state.borrow_mut();
                if let Some(&id) = st.xwin_to_id.get(&ln.event) {
                    if let Some(w) = st.windows.get_mut(&id.0) {
                        w.pointer = None;
                    }
                    if self.extended.get() {
                        st.events
                            .push(PlatformEvent::PointerExited { window_id: id });
                    }
                }
            }
            XEvent::MotionNotify(mn) => self.handle_motion(mn),
            XEvent::ButtonPress(bp) => self.handle_button(bp, true),
            XEvent::ButtonRelease(br) => self.handle_button(br, false),
            XEvent::KeyPress(kp) => {
                let forwarded = self.state.borrow_mut().xim.try_forward_key(&kp);
                if !forwarded {
                    self.dispatch_key_event(&kp, true);
                }
            }
            XEvent::KeyRelease(kr) => self.dispatch_key_event(&kr, false),
            XEvent::SelectionRequest(req) => {
                self.state.borrow_mut().clipboard.handle_selection_request(
                    &*self.conn,
                    &self.atoms,
                    &req,
                );
            }
            XEvent::SelectionClear(sc) => {
                self.state
                    .borrow_mut()
                    .clipboard
                    .handle_selection_clear(&self.atoms, sc.selection);
            }
            XEvent::SelectionNotify(sn) => {
                let drop_ev = self.state.borrow_mut().dnd.handle_selection_notify(
                    &*self.conn,
                    &self.atoms,
                    &sn,
                );
                if let Some(ev) = drop_ev {
                    self.state.borrow_mut().events.push(ev);
                }
            }
            XEvent::PropertyNotify(pn) => {
                if pn.state == x11rb::protocol::xproto::Property::DELETE {
                    self.state.borrow_mut().clipboard.handle_property_deleted(
                        &*self.conn,
                        pn.window,
                        pn.atom,
                    );
                }
            }
            XEvent::XkbStateNotify(sn) => {
                self.state.borrow_mut().keyboard.update_state(
                    u32::from(u16::from(sn.base_mods)),
                    u32::from(u16::from(sn.latched_mods)),
                    u32::from(u16::from(sn.locked_mods)),
                    u32::from(u8::from(sn.locked_group)),
                );
            }
            XEvent::XkbNewKeyboardNotify(nkn) => {
                if nkn.changed.contains(xkb::NKNDetail::KEYCODES) {
                    let mut st = self.state.borrow_mut();
                    st.keyboard
                        .reload_keymap(&*self.conn, self.root, self.atoms._XKB_RULES_NAMES);
                    st.keyboard.sync_xkb_state(&*self.conn);
                }
            }
            XEvent::XkbMapNotify(_) => {
                let mut st = self.state.borrow_mut();
                st.keyboard
                    .reload_keymap(&*self.conn, self.root, self.atoms._XKB_RULES_NAMES);
                st.keyboard.sync_xkb_state(&*self.conn);
            }
            XEvent::MappingNotify(_) => {
                let mut st = self.state.borrow_mut();
                st.keyboard
                    .reload_keymap(&*self.conn, self.root, self.atoms._XKB_RULES_NAMES);
            }
            XEvent::XinputRawMotion(rm) => {
                let mut st = self.state.borrow_mut();
                if st.mouse_mode == MouseMode::Captured
                    && let Some(id) = st.focused_window
                    && let Some((logical_size, scale)) =
                        st.windows.get(&id.0).map(|w| (w.logical_size, w.scale))
                {
                    let (dx, dy) = extract_xi2_raw_deltas(&rm);
                    if dx != 0.0 || dy != 0.0 {
                        let center = (logical_size.0 as f32 * 0.5, logical_size.1 as f32 * 0.5);
                        st.events.push(PlatformEvent::PointerMoved {
                            window_id: id,
                            x: center.0,
                            y: center.1,
                            delta_x: dx / scale,
                            delta_y: dy / scale,
                            modifiers: Modifiers::empty(),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_client_message(&self, msg: &ClientMessageEvent) {
        let Some((id, scale)) = ({
            let st = self.state.borrow();
            st.xwin_to_id
                .get(&msg.window)
                .and_then(|&id| st.windows.get(&id.0).map(|w| (id, w.scale)))
        }) else {
            return;
        };

        if msg.type_ == self.atoms.WM_PROTOCOLS {
            let data = msg.data.as_data32();
            if data[0] == self.atoms.WM_DELETE_WINDOW {
                self.state
                    .borrow_mut()
                    .events
                    .push(PlatformEvent::WindowCloseRequested { window_id: id });
            } else if data[0] == self.atoms._NET_WM_PING {
                let mut pong = *msg;
                pong.window = self.root;
                let _ = self.conn.send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    pong,
                );
                let _ = self.conn.flush();
            }
            return;
        }

        let _ = self.state.borrow_mut().dnd.handle_client_message(
            &*self.conn,
            &self.atoms,
            msg,
            id,
            self.root,
            scale,
        );
    }

    fn handle_configure_notify(&self, cfg: x11rb::protocol::xproto::ConfigureNotifyEvent) {
        let mut fixup: Option<(Window, i32, i32)> = None;
        {
            let mut st = self.state.borrow_mut();
            let Some(&id) = st.xwin_to_id.get(&cfg.window) else {
                return;
            };
            let Some(w) = st.windows.get_mut(&id.0) else {
                return;
            };
            let new_w = u32::from(cfg.width).max(1);
            let new_h = u32::from(cfg.height).max(1);
            w.physical_size = (new_w, new_h);
            w.logical_size = (
                ((new_w as f32 / w.scale).round() as u32).max(1),
                ((new_h as f32 / w.scale).round() as u32).max(1),
            );
            let new_pos = (i32::from(cfg.x), i32::from(cfg.y));
            if w.override_redirect && w.popup_pos_fixups > 0 && new_pos != w.requested_popup_pos {
                w.popup_pos_fixups -= 1;
                fixup = Some((w.xwin, w.requested_popup_pos.0, w.requested_popup_pos.1));
                w.position = w.requested_popup_pos;
            } else {
                w.position = new_pos;
            }
        }
        if let Some((xwin, rx, ry)) = fixup {
            let _ = self
                .conn
                .configure_window(xwin, &ConfigureWindowAux::new().x(rx).y(ry));
            let _ = self.conn.flush();
        }
    }

    fn handle_destroy_notify(&self, xwin: Window) {
        let mut st = self.state.borrow_mut();
        let Some(id) = st.xwin_to_id.remove(&xwin) else {
            return;
        };
        let Some(mut w) = st.windows.remove(&id.0) else {
            return;
        };
        st.popup_stack.retain(|&pid| pid != id);
        if st.focused_window == Some(id) {
            st.focused_window = None;
        }
        if st.popup_grab_window == xwin {
            st.popup_grab_window = x11rb::NONE;
        }
        st.xim.unregister_window(xwin);
        if let Some(mut surface) = w.surface.take() {
            // Host already destroyed `xwin`, so skip FreeGC on a dead drawable if needed;
            // freeing client-side GL FBO/pbuffer is always safe!
            let _ = surface;
            // Note: Drop on WindowSurface releases its GL Framebuffer & PbufferSurface cleanly.
            let _ = &mut surface;
        }
        if !w.explicit_destroy {
            st.external_destroyed.insert(id.0);
            st.events
                .push(PlatformEvent::WindowDestroyed { window_id: id });
        }
    }

    fn handle_focus(&self, xwin: Window, focused: bool) {
        let mut st = self.state.borrow_mut();
        let Some(&id) = st.xwin_to_id.get(&xwin) else {
            return;
        };
        if let Some(w) = st.windows.get_mut(&id.0) {
            if w.focused == focused {
                return;
            }
            w.focused = focused;
            if !focused {
                w.held_keys.clear();
            }
        }
        if focused {
            st.focused_window = Some(id);
            st.keyboard.sync_xkb_state(&*self.conn);
        } else {
            if st.focused_window == Some(id) {
                st.focused_window = None;
            }
            st.keyboard.focus_leave();
        }
        st.xim.set_focus(xwin, focused);
        let xim_out = st.xim.take_outputs();
        for o in xim_out {
            if let xim::XimOutput::Event(pe) = o {
                st.events.push(pe);
            }
        }
        st.events.push(PlatformEvent::WindowFocusChanged {
            window_id: id,
            focused,
        });
    }

    fn handle_motion(&self, mn: x11rb::protocol::xproto::MotionNotifyEvent) {
        let mut st = self.state.borrow_mut();
        if st.mouse_mode == MouseMode::Captured && self.has_xi2 {
            // Relative motion is emitted from XI_RawMotion.
            return;
        }
        let Some(&id) = st.xwin_to_id.get(&mn.event) else {
            return;
        };
        let Some(w) = st.windows.get_mut(&id.0) else {
            return;
        };
        let x = f32::from(mn.event_x) / w.scale;
        let y = f32::from(mn.event_y) / w.scale;
        let (px, py) = w.pointer.replace((x, y)).unwrap_or((x, y));
        let modifiers = keys::modifiers_from_x11(mn.state);
        st.events.push(PlatformEvent::PointerMoved {
            window_id: id,
            x,
            y,
            delta_x: x - px,
            delta_y: y - py,
            modifiers,
        });
    }

    fn handle_button(&self, bp: ButtonPressEvent, pressed: bool) {
        // Active pointer-grab popup outside-click dismissal (matching a150a0d).
        if pressed {
            let dismiss_ids = self.popups_outside_point(f32::from(bp.root_x), f32::from(bp.root_y));
            if !dismiss_ids.is_empty() {
                {
                    let mut st = self.state.borrow_mut();
                    for pid in dismiss_ids {
                        st.events
                            .push(PlatformEvent::WindowCloseRequested { window_id: pid });
                    }
                }
                self.ungrab_popup_pointer();
                return;
            }
        }

        let mut st = self.state.borrow_mut();
        let Some(&id) = st.xwin_to_id.get(&bp.event) else {
            return;
        };
        let Some(w) = st.windows.get(&id.0) else {
            return;
        };
        let x = f32::from(bp.event_x) / w.scale;
        let y = f32::from(bp.event_y) / w.scale;
        let modifiers = keys::modifiers_from_x11(bp.state);

        // X11 scroll wheel buttons 4..=7.
        if (4..=7).contains(&bp.detail) {
            if pressed {
                let (delta_x, delta_y) = match bp.detail {
                    4 => (0.0, 1.0),
                    5 => (0.0, -1.0),
                    6 => (1.0, 0.0),
                    7 => (-1.0, 0.0),
                    _ => (0.0, 0.0),
                };
                st.events.push(PlatformEvent::PointerScroll {
                    window_id: id,
                    delta_x,
                    delta_y,
                    x,
                    y,
                    modifiers,
                });
            }
            return;
        }

        let button = match bp.detail {
            1 => POINTER_BUTTON_LEFT,
            2 => POINTER_BUTTON_MIDDLE,
            3 => POINTER_BUTTON_RIGHT,
            8 => POINTER_BUTTON_XBUTTON1,
            9 => POINTER_BUTTON_XBUTTON2,
            other => u32::from(other),
        };
        st.events.push(PlatformEvent::PointerButton {
            window_id: id,
            button,
            pressed,
            x,
            y,
            modifiers,
        });
    }

    fn popups_outside_point(&self, root_x: f32, root_y: f32) -> Vec<WindowId> {
        let st = self.state.borrow();
        if st.popup_stack.is_empty() {
            return Vec::new();
        }
        let mut to_dismiss = Vec::new();
        for &pid in st.popup_stack.iter().rev() {
            let Some(w) = st.windows.get(&pid.0) else {
                continue;
            };
            let rect = Rect::new(
                w.position.0 as f32,
                w.position.1 as f32,
                w.physical_size.0 as f32,
                w.physical_size.1 as f32,
            );
            if rect.contains(root_x, root_y) {
                break;
            }
            if w.popup_safe_rect
                .is_some_and(|safe| safe.contains(root_x, root_y))
            {
                break;
            }
            to_dismiss.push(pid);
        }
        to_dismiss
    }

    fn dispatch_key_event(&self, kp: &KeyPressEvent, pressed: bool) {
        let mut st = self.state.borrow_mut();
        let Some(&id) = st.xwin_to_id.get(&kp.event) else {
            return;
        };
        st.keyboard.update_from_core_state(kp.state);
        let lookup = st.keyboard.lookup_key(kp.detail, pressed);
        let phys = keys::physical_keycode(kp.detail);
        let logical = keys::logical_keycode(lookup.one_sym, phys);
        let location = keys::location_from_keycode(kp.detail);
        let modifiers = if st.keyboard.xkb_first_event.is_some() {
            keys::modifiers_from_xkb_mask(lookup.modifier_mask)
        } else {
            keys::modifiers_from_x11(kp.state)
        };

        let echo = if let Some(w) = st.windows.get_mut(&id.0) {
            if pressed {
                !w.held_keys.insert(kp.detail)
            } else {
                w.held_keys.remove(&kp.detail);
                false
            }
        } else {
            false
        };

        let mut text_to_emit: Option<(String, bool)> = None;
        let mut unicode: Option<char> = None;

        if pressed {
            match st.xim.feed_compose(lookup.one_sym) {
                xim::ComposeOutcome::Consumed => {
                    // Dead key / compose in progress: still emit Key event, no TextInput.
                }
                xim::ComposeOutcome::Composed(text) => {
                    unicode = text.chars().next().filter(|c| !c.is_control());
                    text_to_emit = Some((text, true));
                }
                xim::ComposeOutcome::PassThrough => {
                    let suppress_text =
                        modifiers.intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::META);
                    if !suppress_text
                        && let Some(c) = char::from_u32(lookup.utf32)
                        && !c.is_control()
                    {
                        unicode = Some(c);
                        text_to_emit = Some((c.to_string(), false));
                    }
                }
            }
        }

        st.events.push(PlatformEvent::Key {
            window_id: id,
            keycode: logical,
            physical_keycode: phys,
            unicode,
            location,
            pressed,
            echo,
            modifiers,
        });
        if let Some((text, is_compose)) = text_to_emit {
            if is_compose {
                st.events.push(PlatformEvent::ImeCommit {
                    window_id: id,
                    text,
                });
            } else {
                st.events.push(PlatformEvent::TextInput {
                    window_id: id,
                    text,
                });
            }
        }
    }
}

impl Drop for X11Backend {
    fn drop(&mut self) {
        self.wake.shutdown();
        let mut st = self.state.borrow_mut();
        let state = &mut *st;
        state.xim.shutdown();
        if state.popup_grab_window != x11rb::NONE {
            let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        }
        let windows = std::mem::take(&mut state.windows);
        for mut w in windows.into_values() {
            if let Some(mut surface) = w.surface.take() {
                state.presenter.destroy_surface(&*self.conn, &mut surface);
            }
            let _ = self.conn.destroy_window(w.xwin);
        }
        state.cursors.destroy(&*self.conn);
        let _ = self.conn.destroy_window(self.helper_window);
        if let Some((_, cmap)) = self.argb32_visual {
            let _ = self.conn.free_colormap(cmap);
        }
        let _ = self.conn.flush();
    }
}

fn find_argb32_visual(screen: &x11rb::protocol::xproto::Screen) -> Option<Visualid> {
    for depth in &screen.allowed_depths {
        if depth.depth == 32 {
            for vis in &depth.visuals {
                if vis.class == VisualClass::TRUE_COLOR {
                    return Some(vis.visual_id);
                }
            }
        }
    }
    None
}

fn validate_single_flag(flag: WindowFlags) -> Result<()> {
    if flag.bits().count_ones() != 1 || !WindowFlags::all().contains(flag) {
        Err(PlatformError::InvalidArgument(
            "expected a single window flag".into(),
        ))
    } else {
        Ok(())
    }
}

fn extract_xi2_raw_deltas(rm: &xinput::RawMotionEvent) -> (f32, f32) {
    let mut dx = 0.0f32;
    let mut dy = 0.0f32;
    let mut val_idx = 0usize;
    let mask = rm.valuator_mask.first().copied().unwrap_or(0);
    if (mask & 1) != 0 {
        if let Some(v) = rm.axisvalues_raw.get(val_idx) {
            dx = v.integral as f32 + (v.frac as f32 / (u32::MAX as f32 + 1.0));
        }
        val_idx += 1;
    }
    if (mask & 2) != 0
        && let Some(v) = rm.axisvalues_raw.get(val_idx)
    {
        dy = v.integral as f32 + (v.frac as f32 / (u32::MAX as f32 + 1.0));
    }
    (dx, dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keycode_and_modifier_mapping_matches_godot_contract() {
        const SPECIAL: u32 = 1 << 22;
        assert_eq!(keys::physical_keycode(0x09), SPECIAL | 0x01); // Escape
        assert_eq!(keys::physical_keycode(0x26), b'A' as u32);
        assert_eq!(keys::physical_keycode(0x24), SPECIAL | 0x05); // Enter
        assert_eq!(keys::logical_keycode(b'a' as u32, 0), b'A' as u32);
        assert_eq!(keys::logical_keycode(0xFF0D, 0), SPECIAL | 0x05);
        assert_eq!(keys::logical_keycode(0xFE20, 0), SPECIAL | 0x03); // BackTab
        assert_eq!(keys::location_from_keycode(0x32), KeyLocation::Left);
        assert_eq!(keys::location_from_keycode(0x3E), KeyLocation::Right);
        assert_eq!(keys::location_from_keycode(0x26), KeyLocation::Unspecified);
    }

    #[test]
    fn xim_positive_commit_classifier_matches_x11_contract() {
        assert!(!xim::classify_sequence(true, true, 38, 4));
        assert!(!xim::classify_sequence(true, true, 38, 2));
        assert!(xim::classify_sequence(false, false, 0, 2));
        assert!(xim::classify_sequence(true, false, 0, 2));
        assert!(xim::classify_sequence(true, false, 38, 2));
    }

    #[test]
    fn wake_pipe_signals_drains_and_shuts_down() {
        let wake = Wake::new().expect("create wake pipe");
        wake.wake();
        let mut pfd = PollFd {
            fd: wake.read_fd(),
            events: POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { poll(&mut pfd, 1, 0) }, 1);
        assert_ne!(pfd.revents & POLLIN, 0);
        wake.drain();
        pfd.revents = 0;
        assert_eq!(unsafe { poll(&mut pfd, 1, 0) }, 0);
        wake.shutdown();
        wake.drain();
        wake.wake(); // Post-shutdown wake is a no-op.
        pfd.revents = 0;
        assert_eq!(unsafe { poll(&mut pfd, 1, 0) }, 0);
    }
}
