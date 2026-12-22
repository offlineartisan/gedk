//! Pure-Rust Wayland display, input, IME, CSD, and OpenGL presentation backend.
//!
//! Uses `wayland-client` with the pure-Rust `wayland-backend` client, `crate::xkb` for
//! XKB/Compose keyboard state, `crate::gl_linux` for EGL/GL3.3 Core offscreen rendering
//! with `zwp_linux_dmabuf_v1` / `wl_shm` presentation, and `crate::linux_desktop` for
//! `zbus` portal integration. Zero `libwayland-client`, zero `libwayland-egl`, zero
//! `libdecor`, zero `libxkbcommon`, zero `libdbus-1`.

mod csd;
mod dialogs;

use crate::evdev_keys as keys;

use crate::error::{PlatformError, Result};
use crate::gl_linux::{self, Origin};
use crate::linux_desktop::portal::Desktop;
use crate::testing::WaylandDecorationState;
use crate::types::{
    AccessibilityPreferences, Appearance, CursorShape, DisplayId, DisplayInfo, FileDialogOptions,
    KeyLocation, Modifiers, MouseMode, PlatformConfig, PlatformEvent, PrimaryWindowMode, Rect,
    WindowConfig, WindowFlags, WindowId, WindowMetrics, WindowMode, WindowResizeEdge,
};
use crate::xkb::{Compose, ComposeStatus, Feed, Keymap, State as XkbState};

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{c_char, c_int, c_short, c_void};
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface, wl_touch,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1, zwp_idle_inhibitor_v1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1, zwp_pointer_gestures_v1,
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
    zwp_primary_selection_offer_v1, zwp_primary_selection_source_v1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3, zwp_text_input_v3,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_protocols::xdg::toplevel_icon::v1::client::{
    xdg_toplevel_icon_manager_v1, xdg_toplevel_icon_v1,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};

#[cfg(target_os = "linux")]
const O_CLOEXEC: c_int = 0o2000000;
#[cfg(target_os = "freebsd")]
const O_CLOEXEC: c_int = 0x0010_0000;
#[cfg(target_os = "linux")]
const O_NONBLOCK: c_int = 0o4000;
#[cfg(target_os = "freebsd")]
const O_NONBLOCK: c_int = 0x0004;
const PROT_READ: c_int = 1;
const MAP_PRIVATE: c_int = 2;
const POLLIN: c_short = 0x0001;
const VSYNC_FALLBACK_TIMEOUT: Duration = Duration::from_millis(100);
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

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
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: isize,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, length: usize) -> c_int;
    fn memfd_create(name: *const c_char, flags: u32) -> c_int;
}

/// Thread-safe pipe-backed waker for `poll(2)` inside `wait_events`.
pub(crate) struct Wake {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
    pending: AtomicBool,
    closed: AtomicBool,
}

// SAFETY: Linux pipe file descriptors can be written from any thread and polled from the UI thread.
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

    fn drain(&self) -> bool {
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe { read(self.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
        self.pending.swap(false, Ordering::AcqRel)
    }

    fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    fn raw_read_fd(&self) -> RawFd {
        self.read_fd.as_raw_fd()
    }

    pub(crate) fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        let byte: u8 = 1;
        unsafe {
            let _ = write(self.write_fd.as_raw_fd(), (&byte as *const u8).cast(), 1);
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::wayland_backend) enum SurfaceRole {
    Window(WindowId),
    Csd(WindowId, csd::CsdPart),
    Cursor,
}

#[derive(Clone, Copy)]
struct FrameCallbackData {
    window_id: WindowId,
    generation: u64,
}

#[derive(Clone, Copy)]
enum BufferData {
    Shm,
    DmaBuf { window_id: WindowId, slot: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DmaBufMode {
    /// Not yet probed for this backend/compositor.
    Unprobed,
    /// Compositor accepts bottom-left GL textures directly via `Flags::YInvert`.
    DirectYInvert,
    /// Compositor rejected `Flags::YInvert`, so we GPU-blit Y-flip into
    /// `FrameSlot::present_fb` and present top-down with `Flags::empty()`.
    FlippedTopDown,
    /// DMA-BUF is unavailable or rejected in both orientations; use `wl_shm`.
    Unavailable,
}

struct FrameSlot {
    fb: gl_linux::Framebuffer,
    /// Lazily allocated top-down presentation target when the compositor rejects `Flags::YInvert`.
    present_fb: Option<gl_linux::Framebuffer>,
    busy: bool,
    /// Cached DMA-BUF `wl_buffer` kept alive across `wl_buffer.release` until resize/destroy.
    wl_buffer: Option<wl_buffer::WlBuffer>,
    /// True when `wl_buffer` exports `present_fb` (top-down) instead of `fb` (bottom-left).
    wl_buffer_flipped: bool,
}

struct OutputState {
    global_name: u32,
    wl_output: wl_output::WlOutput,
    xdg_output: Option<zxdg_output_v1::ZxdgOutputV1>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    logical_pos: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
    phys_mm: (i32, i32),
    scale: i32,
    refresh_mhz: i32,
}

impl OutputState {
    fn to_display_info(&self, id: i32, is_primary: bool) -> DisplayInfo {
        let (x, y) = self.logical_pos.unwrap_or((self.x, self.y));
        let scale = self.scale.max(1) as f32;
        let (w, h) = self.logical_size.unwrap_or_else(|| {
            (
                ((self.width.max(1) as f32) / scale).round().max(1.0) as i32,
                ((self.height.max(1) as f32) / scale).round().max(1.0) as i32,
            )
        });
        let dpi = if self.phys_mm.0 > 0 && self.width > 0 {
            ((self.width as f32 * 25.4) / self.phys_mm.0 as f32).round() as i32
        } else {
            (96.0 * scale).round() as i32
        };
        let refresh_rate = if self.refresh_mhz > 0 {
            self.refresh_mhz as f32 / 1000.0
        } else {
            60.0
        };
        let bounds = Rect::new(x as f32, y as f32, w.max(1) as f32, h.max(1) as f32);
        DisplayInfo {
            id: DisplayId(id),
            is_primary,
            bounds,
            usable_bounds: bounds,
            dpi: dpi.max(72),
            scale,
            refresh_rate,
        }
    }
}

enum WindowRole {
    Toplevel {
        toplevel: xdg_toplevel::XdgToplevel,
        decoration: Option<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>,
        csd: Option<Box<csd::CsdFrame>>,
        server_side_decoration: Option<bool>,
    },
    Popup {
        popup: xdg_popup::XdgPopup,
        parent: WindowId,
    },
}

struct WaylandWindow {
    id: WindowId,
    surface: wl_surface::WlSurface,
    xdg_surface: xdg_surface::XdgSurface,
    viewport: Option<wp_viewport::WpViewport>,
    fractional_scale: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    role: WindowRole,
    flags: WindowFlags,
    mode: WindowMode,
    logical_size: (u32, u32),
    pending_configure_size: Option<(u32, u32)>,
    pending_configure_states: Vec<xdg_toplevel::State>,
    scale_factor: f32,
    fractional_scale_value: Option<f32>,
    outputs: HashSet<ObjectId>,
    min_size: (u32, u32),
    max_size: (u32, u32),
    configured: bool,
    ever_ready: bool,
    focused: bool,
    suspended: bool,
    previous_metrics: WindowMetrics,
    slots: Vec<FrameSlot>,
    active_slot: usize,
    next_frame_gen: u64,
    completed_frame_gen: u64,
    pending_frame_wait_gen: Option<u64>,
    ime_active: bool,
    ime_rect: Rect,
}

impl WaylandWindow {
    fn metrics(&self) -> WindowMetrics {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let lw = self.logical_size.0.max(1);
        let lh = self.logical_size.1.max(1);
        let pw = ((lw as f32 * scale).round() as u32).max(1);
        let ph = ((lh as f32 * scale).round() as u32).max(1);
        WindowMetrics::new((pw, ph), (lw, lh), scale)
    }

    fn ensure_active_framebuffer(
        &mut self,
        gl: &gl_linux::Context,
        dmabuf_buffers: &mut HashMap<ObjectId, (WindowId, usize)>,
    ) -> Result<&gl_linux::Framebuffer> {
        let (pw, ph) = self.metrics().physical_size;
        // Drop slots whose dimensions no longer match.
        self.slots.retain(|slot| {
            let keep = slot.fb.size() == (pw, ph);
            if !keep && let Some(buf) = &slot.wl_buffer {
                dmabuf_buffers.remove(&buf.id());
                buf.destroy();
            }
            keep
        });
        if let Some(slot) = self.slots.get(self.active_slot)
            && !slot.busy
        {
            return Ok(&self.slots[self.active_slot].fb);
        }
        if let Some(idx) = self.slots.iter().position(|s| !s.busy) {
            self.active_slot = idx;
            return Ok(&self.slots[idx].fb);
        }
        if self.slots.len() < 3 {
            let fb =
                gl_linux::Framebuffer::new(gl, pw, ph).map_err(|e| PlatformError::EglError(e.0))?;
            self.slots.push(FrameSlot {
                fb,
                present_fb: None,
                busy: false,
                wl_buffer: None,
                wl_buffer_flipped: false,
            });
            self.active_slot = self.slots.len() - 1;
            return Ok(&self.slots[self.active_slot].fb);
        }
        self.active_slot = 0;
        Ok(&self.slots[0].fb)
    }

    fn active_framebuffer_id(&self) -> u32 {
        self.slots
            .get(self.active_slot)
            .map_or(0, |slot| slot.fb.id())
    }

    fn ensure_slot_for_swap(
        &mut self,
        gl: &gl_linux::Context,
        dmabuf_buffers: &mut HashMap<ObjectId, (WindowId, usize)>,
    ) -> Result<usize> {
        let (pw, ph) = self.metrics().physical_size;
        if let Some(slot) = self.slots.get(self.active_slot)
            && slot.fb.size() == (pw, ph)
        {
            return Ok(self.active_slot);
        }
        let _ = self.ensure_active_framebuffer(gl, dmabuf_buffers)?;
        Ok(self.active_slot)
    }

    fn destroy_protocol_objects(
        mut self,
        dmabuf_buffers: &mut HashMap<ObjectId, (WindowId, usize)>,
    ) {
        for slot in self.slots.drain(..) {
            if let Some(buf) = slot.wl_buffer {
                dmabuf_buffers.remove(&buf.id());
                buf.destroy();
            }
        }
        match self.role {
            WindowRole::Toplevel {
                toplevel,
                decoration,
                csd,
                ..
            } => {
                if let Some(csd) = csd {
                    csd.destroy();
                }
                if let Some(dec) = decoration {
                    dec.destroy();
                }
                toplevel.destroy();
            }
            WindowRole::Popup { popup, .. } => {
                popup.destroy();
            }
        }
        if let Some(fs) = self.fractional_scale {
            fs.destroy();
        }
        if let Some(vp) = self.viewport {
            vp.destroy();
        }
        self.xdg_surface.destroy();
        self.surface.destroy();
    }
}

struct PendingIme {
    preedit_text: Option<String>,
    preedit_cursor_begin: i32,
    preedit_cursor_end: i32,
    commit_text: Option<String>,
}

struct CustomCursor {
    buffer: wl_buffer::WlBuffer,
    width: i32,
    height: i32,
    hotspot: (i32, i32),
}

struct RepeatKey {
    window_id: WindowId,
    evdev: u32,
    next_fire: Instant,
}

#[derive(Default)]
struct PointerFrameAccum {
    discrete_x: i32,
    discrete_y: i32,
    axis_x: f64,
    axis_y: f64,
    has_axis: bool,
    is_continuous: bool,
}

pub(super) struct AppState {
    // Globals
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    xdg_wm_base: Option<xdg_wm_base::XdgWmBase>,
    xdg_output_manager: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    decoration_manager: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    fractional_scale_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    cursor_shape_manager: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    dmabuf_formats: HashMap<u32, HashSet<u64>>,
    dmabuf_probe_results: HashMap<(u32, u64, u32), bool>,
    dmabuf_probe_outcome: Option<Option<wl_buffer::WlBuffer>>,
    dmabuf_buffers: HashMap<ObjectId, (WindowId, usize)>,
    dmabuf_mode: DmaBufMode,
    seat: Option<wl_seat::WlSeat>,
    data_device_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    primary_selection_manager:
        Option<zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1>,
    text_input_manager: Option<zwp_text_input_manager_v3::ZwpTextInputManagerV3>,
    pointer_constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    relative_pointer_manager: Option<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1>,
    pointer_gestures: Option<zwp_pointer_gestures_v1::ZwpPointerGesturesV1>,
    idle_inhibit_manager: Option<zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1>,
    activation: Option<xdg_activation_v1::XdgActivationV1>,
    toplevel_icon_manager: Option<xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1>,

    // Seat-bound objects
    pointer: Option<wl_pointer::WlPointer>,
    cursor_shape_device: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    touch: Option<wl_touch::WlTouch>,
    data_device: Option<wl_data_device::WlDataDevice>,
    primary_selection_device: Option<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1>,
    text_input: Option<zwp_text_input_v3::ZwpTextInputV3>,
    relative_pointer: Option<zwp_relative_pointer_v1::ZwpRelativePointerV1>,
    pinch_gesture: Option<zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1>,
    locked_pointer: Option<zwp_locked_pointer_v1::ZwpLockedPointerV1>,
    confined_pointer: Option<zwp_confined_pointer_v1::ZwpConfinedPointerV1>,
    idle_inhibitor: Option<zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1>,

    // Outputs
    outputs: Vec<OutputState>,

    // Windows
    windows: BTreeMap<i32, WaylandWindow>,
    next_window_id: i32,
    app_id: String,
    vsync_enabled: bool,
    extended_events: bool,
    events: Vec<PlatformEvent>,
    active_focus_popups: Vec<WindowId>,

    // Input state
    pointer_focus: Option<SurfaceRole>,
    pointer_pos: (f32, f32),
    pointer_enter_serial: u32,
    pointer_frame: PointerFrameAccum,
    last_serial: u32,
    last_implicit_grab_serial: Option<u32>,
    keyboard_focus: Option<WindowId>,
    keymap: Option<Keymap>,
    xkb_state: XkbState,
    compose: Option<Compose>,
    modifiers: Modifiers,
    repeat_rate: i32,
    repeat_delay: i32,
    repeat_key: Option<RepeatKey>,
    touch_points: HashMap<i32, (WindowId, f32, f32)>,
    pinch_scale: f32,

    // Cursor & mouse mode
    cursor_shape: CursorShape,
    cursor_surface: Option<wl_surface::WlSurface>,
    custom_cursors: HashMap<CursorShape, CustomCursor>,
    mouse_mode: MouseMode,

    // IME
    ime_focus: Option<WindowId>,
    ime_pending: PendingIme,
    ime_active_preedit: bool,

    // Clipboard & Primary Selection
    data_offers: HashMap<ObjectId, (wl_data_offer::WlDataOffer, Vec<String>)>,
    selection_offer: Option<ObjectId>,
    own_clipboard_source: Option<wl_data_source::WlDataSource>,
    own_clipboard_text: String,

    primary_offers: HashMap<
        ObjectId,
        (
            zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
            Vec<String>,
        ),
    >,
    primary_selection_offer: Option<ObjectId>,
    own_primary_source: Option<zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1>,
    own_primary_text: String,

    // Drag and Drop
    dnd_window: Option<WindowId>,
    dnd_offer: Option<ObjectId>,
    dnd_pos: (f32, f32),

    // Activation tokens pending delivery
    pending_activation_surfaces: HashMap<ObjectId, WindowId>,

    // Default icon pixels
    default_icon: Option<(u32, u32, Vec<u8>)>,
}

impl AppState {
    fn new(app_id: String) -> Self {
        let locale = Compose::locale_from_env();
        let compose = Compose::new(&locale).ok();
        Self {
            compositor: None,
            shm: None,
            subcompositor: None,
            xdg_wm_base: None,
            xdg_output_manager: None,
            decoration_manager: None,
            fractional_scale_manager: None,
            viewporter: None,
            cursor_shape_manager: None,
            dmabuf: None,
            dmabuf_formats: HashMap::new(),
            dmabuf_probe_results: HashMap::new(),
            dmabuf_probe_outcome: None,
            dmabuf_buffers: HashMap::new(),
            dmabuf_mode: DmaBufMode::Unprobed,
            seat: None,
            data_device_manager: None,
            primary_selection_manager: None,
            text_input_manager: None,
            pointer_constraints: None,
            relative_pointer_manager: None,
            pointer_gestures: None,
            idle_inhibit_manager: None,
            activation: None,
            toplevel_icon_manager: None,
            pointer: None,
            cursor_shape_device: None,
            keyboard: None,
            touch: None,
            data_device: None,
            primary_selection_device: None,
            text_input: None,
            relative_pointer: None,
            pinch_gesture: None,
            locked_pointer: None,
            confined_pointer: None,
            idle_inhibitor: None,
            outputs: Vec::new(),
            windows: BTreeMap::new(),
            next_window_id: 1,
            app_id,
            vsync_enabled: true,
            extended_events: false,
            events: Vec::new(),
            active_focus_popups: Vec::new(),
            pointer_focus: None,
            pointer_pos: (0.0, 0.0),
            pointer_enter_serial: 0,
            pointer_frame: PointerFrameAccum::default(),
            last_serial: 0,
            last_implicit_grab_serial: None,
            keyboard_focus: None,
            keymap: None,
            xkb_state: XkbState::default(),
            compose,
            modifiers: Modifiers::empty(),
            repeat_rate: 25,
            repeat_delay: 600,
            repeat_key: None,
            touch_points: HashMap::new(),
            pinch_scale: 1.0,
            cursor_shape: CursorShape::Arrow,
            cursor_surface: None,
            custom_cursors: HashMap::new(),
            mouse_mode: MouseMode::Visible,
            ime_focus: None,
            ime_pending: PendingIme {
                preedit_text: None,
                preedit_cursor_begin: 0,
                preedit_cursor_end: 0,
                commit_text: None,
            },
            ime_active_preedit: false,
            data_offers: HashMap::new(),
            selection_offer: None,
            own_clipboard_source: None,
            own_clipboard_text: String::new(),
            primary_offers: HashMap::new(),
            primary_selection_offer: None,
            own_primary_source: None,
            own_primary_text: String::new(),
            dnd_window: None,
            dnd_offer: None,
            dnd_pos: (0.0, 0.0),
            pending_activation_surfaces: HashMap::new(),
            default_icon: None,
        }
    }

    fn push_event(&mut self, event: PlatformEvent) {
        self.events.push(event);
    }

    fn effective_keyboard_target(&self, source: WindowId) -> WindowId {
        if let Some(&top_popup) = self.active_focus_popups.last()
            && self.windows.contains_key(&top_popup.0)
        {
            return top_popup;
        }
        source
    }

    fn recompute_window_scale(&mut self, id: WindowId) {
        let Some(win) = self.windows.get(&id.0) else {
            return;
        };
        let new_scale = if let Some(fs) = win.fractional_scale_value {
            fs
        } else {
            let mut max_int = 0i32;
            for oid in &win.outputs {
                if let Some(out) = self.outputs.iter().find(|o| o.wl_output.id() == *oid) {
                    max_int = max_int.max(out.scale.max(1));
                }
            }
            if max_int > 0 {
                max_int as f32
            } else {
                self.outputs
                    .first()
                    .map(|o| o.scale.max(1) as f32)
                    .unwrap_or(1.0)
            }
        };
        if let Some(win) = self.windows.get_mut(&id.0) {
            win.scale_factor = new_scale;
            let m = win.metrics();
            if win.viewport.is_none() {
                win.surface
                    .set_buffer_scale(new_scale.round().max(1.0) as i32);
            }
            let old = win.previous_metrics;
            if (m.scale_factor - old.scale_factor).abs() > 0.0001 {
                win.previous_metrics = m;
                self.events.push(PlatformEvent::WindowScaleChanged {
                    window_id: id,
                    physical_size: m.physical_size,
                    logical_size: m.logical_size,
                    scale_factor: m.scale_factor,
                });
                if m.physical_size != old.physical_size || m.logical_size != old.logical_size {
                    self.events.push(PlatformEvent::WindowResized {
                        window_id: id,
                        physical_size: m.physical_size,
                        logical_size: m.logical_size,
                        scale_factor: m.scale_factor,
                    });
                }
            }
        }
    }

    fn apply_cursor(&self) {
        let Some(pointer) = &self.pointer else {
            return;
        };
        if self.pointer_focus.is_none() {
            return;
        }
        if matches!(self.mouse_mode, MouseMode::Hidden | MouseMode::Captured) {
            pointer.set_cursor(self.pointer_enter_serial, None, 0, 0);
            return;
        }
        if let Some(custom) = self.custom_cursors.get(&self.cursor_shape)
            && let Some(surface) = &self.cursor_surface
        {
            surface.attach(Some(&custom.buffer), 0, 0);
            surface.damage_buffer(0, 0, custom.width, custom.height);
            surface.commit();
            pointer.set_cursor(
                self.pointer_enter_serial,
                Some(surface),
                custom.hotspot.0,
                custom.hotspot.1,
            );
            return;
        }
        if let Some(shape_dev) = &self.cursor_shape_device {
            shape_dev.set_shape(
                self.pointer_enter_serial,
                map_cursor_shape(self.cursor_shape),
            );
        }
    }

    fn sync_ime(&self, window_id: WindowId) {
        let Some(ti) = &self.text_input else {
            return;
        };
        if self.ime_focus != Some(window_id) {
            return;
        }
        let Some(win) = self.windows.get(&window_id.0) else {
            return;
        };
        if win.ime_active {
            ti.enable();
            ti.set_cursor_rectangle(
                win.ime_rect.x.round() as i32,
                win.ime_rect.y.round() as i32,
                win.ime_rect.width.round().max(1.0) as i32,
                win.ime_rect.height.round().max(1.0) as i32,
            );
            ti.commit();
        } else {
            ti.disable();
            ti.commit();
        }
    }

    fn update_pointer_constraints(&mut self, qh: &QueueHandle<AppState>) {
        if let Some(lock) = self.locked_pointer.take() {
            lock.destroy();
        }
        if let Some(confine) = self.confined_pointer.take() {
            confine.destroy();
        }
        let (Some(constraints), Some(pointer)) = (&self.pointer_constraints, &self.pointer) else {
            return;
        };
        let target_id = self
            .keyboard_focus
            .or(match self.pointer_focus {
                Some(SurfaceRole::Window(id)) => Some(id),
                _ => None,
            })
            .or_else(|| self.windows.keys().next().copied().map(WindowId));
        let Some(target_id) = target_id else {
            return;
        };
        let Some(win) = self.windows.get(&target_id.0) else {
            return;
        };
        match self.mouse_mode {
            MouseMode::Captured => {
                let lock = constraints.lock_pointer(
                    &win.surface,
                    pointer,
                    None,
                    zwp_pointer_constraints_v1::Lifetime::Persistent,
                    qh,
                    (),
                );
                self.locked_pointer = Some(lock);
            }
            MouseMode::Confined | MouseMode::ConfinedHidden => {
                let confine = constraints.confine_pointer(
                    &win.surface,
                    pointer,
                    None,
                    zwp_pointer_constraints_v1::Lifetime::Persistent,
                    qh,
                    (),
                );
                self.confined_pointer = Some(confine);
            }
            MouseMode::Visible | MouseMode::Hidden => {}
        }
        self.apply_cursor();
    }

    fn emit_key_event(&mut self, window_id: WindowId, evdev: u32, pressed: bool, echo: bool) {
        let target = self.effective_keyboard_target(window_id);
        let physical_keycode = keys::physical_keycode_from_evdev(evdev);
        let location = keys::location_from_evdev(evdev);
        let Some(keymap) = &self.keymap else {
            self.events.push(PlatformEvent::Key {
                window_id: target,
                keycode: physical_keycode,
                physical_keycode,
                unicode: None,
                location,
                pressed,
                echo,
                modifiers: self.modifiers,
            });
            return;
        };
        let lookup = if pressed {
            if echo {
                self.xkb_state
                    .repeat(keymap)
                    .unwrap_or_else(|| keymap.lookup(&self.xkb_state, evdev, 0))
            } else {
                self.xkb_state.press(keymap, evdev)
            }
        } else {
            self.xkb_state.release(keymap, evdev)
        };
        self.modifiers = keys::modifiers_from_xkb_mask(lookup.modifier_mask);
        let mut keycode = keys::keycode_from_keysym(lookup.one_sym);
        if keycode == 0 {
            keycode = keys::keycode_from_keysym(lookup.level_zero);
        }
        let mut text_to_emit: Option<String> = None;
        let mut unicode: Option<char> = None;

        if pressed {
            let mut composed = false;
            if let Some(compose) = &mut self.compose
                && compose.feed(lookup.one_sym) == Feed::Accepted
            {
                match compose.status() {
                    ComposeStatus::Composing | ComposeStatus::Cancelled => {
                        composed = true;
                    }
                    ComposeStatus::Composed => {
                        composed = true;
                        let s = compose.text().to_string();
                        if !s.is_empty() {
                            unicode = s.chars().next();
                            text_to_emit = Some(s);
                        }
                    }
                    ComposeStatus::Nothing => {}
                }
            }
            if !composed
                && lookup.utf32 != 0
                && let Some(ch) = char::from_u32(lookup.utf32)
            {
                unicode = Some(ch);
                if !ch.is_control()
                    && !self
                        .modifiers
                        .intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::META)
                {
                    text_to_emit = Some(ch.to_string());
                }
            }
        }

        self.events.push(PlatformEvent::Key {
            window_id: target,
            keycode,
            physical_keycode,
            unicode,
            location,
            pressed,
            echo,
            modifiers: self.modifiers,
        });
        if let Some(text) = text_to_emit {
            self.events.push(PlatformEvent::TextInput {
                window_id: target,
                text,
            });
        }
    }

    fn process_repeats(&mut self) {
        if self.repeat_rate <= 0 {
            return;
        }
        let interval = Duration::from_secs_f64(1.0 / (self.repeat_rate as f64));
        let now = Instant::now();
        let mut fires = Vec::new();
        if let Some(rep) = &mut self.repeat_key {
            let mut count = 0;
            while rep.next_fire <= now && count < 8 {
                fires.push((rep.window_id, rep.evdev));
                rep.next_fire += interval;
                count += 1;
            }
            if rep.next_fire <= now {
                rep.next_fire = now + interval;
            }
        }
        for (wid, evdev) in fires {
            if self.windows.contains_key(&wid.0) {
                self.emit_key_event(wid, evdev, true, true);
            } else {
                self.repeat_key = None;
                break;
            }
        }
    }

    fn next_repeat_timeout(&self) -> Option<Duration> {
        self.repeat_key
            .as_ref()
            .map(|rep| rep.next_fire.saturating_duration_since(Instant::now()))
    }

    fn on_dnd_enter(&mut self, window_id: WindowId, pos: (f32, f32)) {
        self.dnd_window = Some(window_id);
        self.dnd_pos = pos;
    }

    fn on_dnd_motion(&mut self, pos: (f32, f32)) {
        self.dnd_pos = pos;
    }

    fn on_dnd_drop_paths(&mut self, paths: Vec<PathBuf>) {
        let Some(window_id) = self.dnd_window.take() else {
            return;
        };
        let pos = self.dnd_pos;
        self.dnd_offer = None;
        if !paths.is_empty() {
            self.events.push(PlatformEvent::FilesDropped {
                window_id,
                paths,
                position: Some(pos),
            });
        }
    }

    fn apply_csd_state(&mut self, id: WindowId, qh: &QueueHandle<AppState>) {
        let (Some(compositor), Some(subcompositor), Some(shm)) =
            (&self.compositor, &self.subcompositor, &self.shm)
        else {
            return;
        };
        let Some(win) = self.windows.get_mut(&id.0) else {
            return;
        };
        let (lw, lh) = (win.logical_size.0 as i32, win.logical_size.1 as i32);
        let borderless =
            win.flags.contains(WindowFlags::BORDERLESS) || win.mode == WindowMode::Fullscreen;
        let focused = win.focused;
        if let WindowRole::Toplevel {
            csd,
            server_side_decoration,
            ..
        } = &mut win.role
        {
            let wants_csd = !borderless && *server_side_decoration == Some(false);
            if wants_csd {
                if let Some(frame) = csd.as_mut() {
                    frame.update(shm, qh, lw, lh, focused);
                } else {
                    let frame = csd::CsdFrame::create(
                        id,
                        &win.surface,
                        compositor,
                        subcompositor,
                        shm,
                        qh,
                        lw,
                        lh,
                        focused,
                    );
                    *csd = Some(Box::new(frame));
                }
                if let Some(frame) = csd.as_ref() {
                    let (gx, gy, gw, gh) = frame.window_geometry(lw, lh);
                    win.xdg_surface.set_window_geometry(gx, gy, gw, gh);
                }
            } else {
                if let Some(frame) = csd.take() {
                    frame.destroy();
                }
                win.xdg_surface.set_window_geometry(0, 0, lw, lh);
            }
        }
    }
}

fn map_cursor_shape(shape: CursorShape) -> wp_cursor_shape_device_v1::Shape {
    use wp_cursor_shape_device_v1::Shape;
    match shape {
        CursorShape::Arrow => Shape::Default,
        CursorShape::IBeam => Shape::Text,
        CursorShape::PointingHand => Shape::Pointer,
        CursorShape::Cross => Shape::Crosshair,
        CursorShape::Wait => Shape::Wait,
        CursorShape::Busy => Shape::Progress,
        CursorShape::Drag => Shape::Grab,
        CursorShape::CanDrop => Shape::Grabbing,
        CursorShape::Forbidden => Shape::NotAllowed,
        CursorShape::VSize => Shape::NsResize,
        CursorShape::HSize => Shape::EwResize,
        CursorShape::BDiagSize => Shape::NeswResize,
        CursorShape::FDiagSize => Shape::NwseResize,
        CursorShape::Move => Shape::Move,
        CursorShape::VSplit => Shape::RowResize,
        CursorShape::HSplit => Shape::ColResize,
        CursorShape::Help => Shape::Help,
    }
}

fn map_resize_edge(edge: WindowResizeEdge) -> xdg_toplevel::ResizeEdge {
    use xdg_toplevel::ResizeEdge;
    match edge {
        WindowResizeEdge::TopLeft => ResizeEdge::TopLeft,
        WindowResizeEdge::Top => ResizeEdge::Top,
        WindowResizeEdge::TopRight => ResizeEdge::TopRight,
        WindowResizeEdge::Left => ResizeEdge::Left,
        WindowResizeEdge::Right => ResizeEdge::Right,
        WindowResizeEdge::BottomLeft => ResizeEdge::BottomLeft,
        WindowResizeEdge::Bottom => ResizeEdge::Bottom,
        WindowResizeEdge::BottomRight => ResizeEdge::BottomRight,
    }
}

pub(super) fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let rest = trimmed
        .strip_prefix("file://localhost")
        .or_else(|| trimmed.strip_prefix("file://"))
        .unwrap_or(trimmed);
    let mut bytes = Vec::with_capacity(rest.len());
    let raw = rest.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let (Some(hi), Some(lo)) = (hex_val(raw[i + 1]), hex_val(raw[i + 2]))
        {
            bytes.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        bytes.push(raw[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn byte_offset_to_char_index(s: &str, byte_offset: i32) -> i32 {
    if byte_offset <= 0 {
        return 0;
    }
    let target = (byte_offset as usize).min(s.len());
    s.char_indices()
        .take_while(|(idx, _)| *idx < target)
        .count() as i32
}

fn rgba_to_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<AppState>,
    width: u32,
    height: u32,
    rgba8: &[u8],
) -> Result<wl_buffer::WlBuffer> {
    let mut bgra = Vec::with_capacity(rgba8.len());
    for px in rgba8.as_chunks::<4>().0 {
        let a = px[3] as u16;
        let r = ((px[0] as u16 * a + 127) / 255) as u8;
        let g = ((px[1] as u16 * a + 127) / 255) as u8;
        let b = ((px[2] as u16 * a + 127) / 255) as u8;
        bgra.extend_from_slice(&[b, g, r, px[3]]);
    }
    let fd = unsafe { memfd_create(c"gedk-shm".as_ptr(), 1) };
    if fd < 0 {
        return Err(PlatformError::Io(std::io::Error::last_os_error()));
    }
    let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    file.write_all(&bgra)?;
    let pool = shm.create_pool(file.as_fd(), bgra.len() as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        (width * 4) as i32,
        wl_shm::Format::Argb8888,
        qh,
        BufferData::Shm,
    );
    pool.destroy();
    Ok(buffer)
}

fn read_fd_with_timeout(fd: OwnedFd, timeout: Duration) -> Vec<u8> {
    let mut out = Vec::new();
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut pfd = PollFd {
            fd: fd.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        let ms = remaining.as_millis().min(i32::MAX as u128) as c_int;
        let ret = unsafe { poll(&mut pfd, 1, ms) };
        if ret <= 0 {
            break;
        }
        let n = unsafe { read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            out.extend_from_slice(&buf[..n as usize]);
        } else {
            break;
        }
    }
    out
}

// ============================================================================
// Wayland protocol Dispatch implementations
// ============================================================================

impl Dispatch<wl_registry::WlRegistry, ()> for AppState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_subcompositor" => {
                    state.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    state.xdg_wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "zxdg_output_manager_v1" => {
                    let mgr: zxdg_output_manager_v1::ZxdgOutputManagerV1 =
                        registry.bind(name, version.min(3), qh, ());
                    for out in &mut state.outputs {
                        if out.xdg_output.is_none() {
                            out.xdg_output =
                                Some(mgr.get_xdg_output(&out.wl_output, qh, out.global_name));
                        }
                    }
                    state.xdg_output_manager = Some(mgr);
                }
                "wl_output" => {
                    let wl_output: wl_output::WlOutput =
                        registry.bind(name, version.min(4), qh, name);
                    let xdg_output = state
                        .xdg_output_manager
                        .as_ref()
                        .map(|m| m.get_xdg_output(&wl_output, qh, name));
                    state.outputs.push(OutputState {
                        global_name: name,
                        wl_output,
                        xdg_output,
                        x: 0,
                        y: 0,
                        width: 1920,
                        height: 1080,
                        logical_pos: None,
                        logical_size: None,
                        phys_mm: (0, 0),
                        scale: 1,
                        refresh_mhz: 60_000,
                    });
                }
                "zxdg_decoration_manager_v1" => {
                    state.decoration_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    state.fractional_scale_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_viewporter" => {
                    state.viewporter = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_cursor_shape_manager_v1" => {
                    let mgr: wp_cursor_shape_manager_v1::WpCursorShapeManagerV1 =
                        registry.bind(name, version.min(1), qh, ());
                    if let Some(pointer) = &state.pointer
                        && state.cursor_shape_device.is_none()
                    {
                        state.cursor_shape_device = Some(mgr.get_pointer(pointer, qh, ()));
                    }
                    state.cursor_shape_manager = Some(mgr);
                }
                "zwp_linux_dmabuf_v1" => {
                    // Bind up to v3 so the compositor emits direct modifier events on the global.
                    if version >= 3 {
                        state.dmabuf = Some(registry.bind(name, 3, qh, ()));
                    }
                }
                "wl_seat" => {
                    if state.seat.is_none() {
                        let seat: wl_seat::WlSeat = registry.bind(name, version.min(9), qh, ());
                        if let Some(ddm) = &state.data_device_manager {
                            state.data_device = Some(ddm.get_data_device(&seat, qh, ()));
                        }
                        if let Some(psm) = &state.primary_selection_manager {
                            state.primary_selection_device = Some(psm.get_device(&seat, qh, ()));
                        }
                        if let Some(tim) = &state.text_input_manager {
                            state.text_input = Some(tim.get_text_input(&seat, qh, ()));
                        }
                        state.seat = Some(seat);
                    }
                }
                "wl_data_device_manager" => {
                    let ddm: wl_data_device_manager::WlDataDeviceManager =
                        registry.bind(name, version.min(3), qh, ());
                    if let Some(seat) = &state.seat
                        && state.data_device.is_none()
                    {
                        state.data_device = Some(ddm.get_data_device(seat, qh, ()));
                    }
                    state.data_device_manager = Some(ddm);
                }
                "zwp_primary_selection_device_manager_v1" => {
                    let psm: zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1 =
                        registry.bind(name, version.min(1), qh, ());
                    if let Some(seat) = &state.seat
                        && state.primary_selection_device.is_none()
                    {
                        state.primary_selection_device = Some(psm.get_device(seat, qh, ()));
                    }
                    state.primary_selection_manager = Some(psm);
                }
                "zwp_text_input_manager_v3" => {
                    let tim: zwp_text_input_manager_v3::ZwpTextInputManagerV3 =
                        registry.bind(name, version.min(1), qh, ());
                    if let Some(seat) = &state.seat
                        && state.text_input.is_none()
                    {
                        state.text_input = Some(tim.get_text_input(seat, qh, ()));
                    }
                    state.text_input_manager = Some(tim);
                }
                "zwp_pointer_constraints_v1" => {
                    state.pointer_constraints = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_relative_pointer_manager_v1" => {
                    let rpm: zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1 =
                        registry.bind(name, version.min(1), qh, ());
                    if let Some(pointer) = &state.pointer
                        && state.relative_pointer.is_none()
                    {
                        state.relative_pointer = Some(rpm.get_relative_pointer(pointer, qh, ()));
                    }
                    state.relative_pointer_manager = Some(rpm);
                }
                "zwp_pointer_gestures_v1" => {
                    let pg: zwp_pointer_gestures_v1::ZwpPointerGesturesV1 =
                        registry.bind(name, version.min(3), qh, ());
                    if let Some(pointer) = &state.pointer
                        && state.pinch_gesture.is_none()
                    {
                        state.pinch_gesture = Some(pg.get_pinch_gesture(pointer, qh, ()));
                    }
                    state.pointer_gestures = Some(pg);
                }
                "zwp_idle_inhibit_manager_v1" => {
                    state.idle_inhibit_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_activation_v1" => {
                    state.activation = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_toplevel_icon_manager_v1" => {
                    state.toplevel_icon_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.outputs.retain(|o| {
                    if o.global_name == name {
                        if let Some(xo) = &o.xdg_output {
                            xo.destroy();
                        }
                        if o.wl_output.version() >= 3 {
                            o.wl_output.release();
                        }
                        false
                    } else {
                        true
                    }
                });
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(AppState: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(AppState: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(AppState: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(AppState: ignore wl_subcompositor::WlSubcompositor);
wayland_client::delegate_noop!(AppState: ignore wl_subsurface::WlSubsurface);
wayland_client::delegate_noop!(AppState: ignore wl_region::WlRegion);
wayland_client::delegate_noop!(AppState: ignore wl_data_device_manager::WlDataDeviceManager);
wayland_client::delegate_noop!(AppState: ignore xdg_positioner::XdgPositioner);
wayland_client::delegate_noop!(AppState: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);
wayland_client::delegate_noop!(AppState: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
wayland_client::delegate_noop!(AppState: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
wayland_client::delegate_noop!(AppState: ignore wp_viewporter::WpViewporter);
wayland_client::delegate_noop!(AppState: ignore wp_viewport::WpViewport);
wayland_client::delegate_noop!(AppState: ignore wp_cursor_shape_manager_v1::WpCursorShapeManagerV1);
wayland_client::delegate_noop!(AppState: ignore wp_cursor_shape_device_v1::WpCursorShapeDeviceV1);
wayland_client::delegate_noop!(AppState: ignore zwp_text_input_manager_v3::ZwpTextInputManagerV3);
wayland_client::delegate_noop!(AppState: ignore zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1);
wayland_client::delegate_noop!(AppState: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1);
wayland_client::delegate_noop!(AppState: ignore zwp_locked_pointer_v1::ZwpLockedPointerV1);
wayland_client::delegate_noop!(AppState: ignore zwp_confined_pointer_v1::ZwpConfinedPointerV1);
wayland_client::delegate_noop!(AppState: ignore zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1);
wayland_client::delegate_noop!(AppState: ignore zwp_pointer_gestures_v1::ZwpPointerGesturesV1);
wayland_client::delegate_noop!(AppState: ignore zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1);
wayland_client::delegate_noop!(AppState: ignore zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1);
wayland_client::delegate_noop!(AppState: ignore xdg_activation_v1::XdgActivationV1);
wayland_client::delegate_noop!(AppState: ignore xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1);
wayland_client::delegate_noop!(AppState: ignore xdg_toplevel_icon_v1::XdgToplevelIconV1);

impl Dispatch<zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, ()> for AppState {
    fn event(
        state: &mut Self,
        params: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                state.dmabuf_probe_outcome = Some(Some(buffer));
                params.destroy();
            }
            zwp_linux_buffer_params_v1::Event::Failed => {
                state.dmabuf_probe_outcome = Some(None);
                params.destroy();
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        AppState,
        zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        [
            zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (wl_buffer::WlBuffer, ()),
        ]
    );
}

impl Dispatch<wl_buffer::WlBuffer, ()> for AppState {
    fn event(
        state: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event
            && let Some((window_id, slot)) = state.dmabuf_buffers.get(&buffer.id()).copied()
        {
            if let Some(win) = state.windows.get_mut(&window_id.0)
                && let Some(s) = win.slots.get_mut(slot)
                && s.wl_buffer.as_ref().is_some_and(|b| b.id() == buffer.id())
            {
                s.busy = false;
                return;
            }
            state.dmabuf_buffers.remove(&buffer.id());
            buffer.destroy();
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, BufferData> for AppState {
    fn event(
        state: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        data: &BufferData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            match *data {
                BufferData::Shm => {
                    buffer.destroy();
                }
                BufferData::DmaBuf { window_id, slot } => {
                    if let Some(win) = state.windows.get_mut(&window_id.0)
                        && let Some(s) = win.slots.get_mut(slot)
                        && s.wl_buffer.as_ref().is_some_and(|b| b.id() == buffer.id())
                    {
                        s.busy = false;
                        return;
                    }
                    buffer.destroy();
                }
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, FrameCallbackData> for AppState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        data: &FrameCallbackData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event
            && let Some(win) = state.windows.get_mut(&data.window_id.0)
        {
            win.completed_frame_gen = win.completed_frame_gen.max(data.generation);
            if win
                .pending_frame_wait_gen
                .is_some_and(|target| win.completed_frame_gen >= target)
            {
                win.pending_frame_wait_gen = None;
            }
        }
    }
}

impl Dispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for AppState {
    fn event(
        state: &mut Self,
        _: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_dmabuf_v1::Event::Modifier {
                format,
                modifier_hi,
                modifier_lo,
            } => {
                let modifier = ((modifier_hi as u64) << 32) | (modifier_lo as u64);
                state
                    .dmabuf_formats
                    .entry(format)
                    .or_default()
                    .insert(modifier);
            }
            zwp_linux_dmabuf_v1::Event::Format { format } => {
                state
                    .dmabuf_formats
                    .entry(format)
                    .or_default()
                    .insert(DRM_FORMAT_MOD_INVALID);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for AppState {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(out) = state
            .outputs
            .iter_mut()
            .find(|o| o.global_name == *global_name)
        else {
            return;
        };
        let mut scale_changed = false;
        match event {
            wl_output::Event::Geometry {
                x,
                y,
                physical_width,
                physical_height,
                ..
            } => {
                out.x = x;
                out.y = y;
                out.phys_mm = (physical_width, physical_height);
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                if let WEnum::Value(f) = flags
                    && f.contains(wl_output::Mode::Current)
                {
                    out.width = width;
                    out.height = height;
                    out.refresh_mhz = refresh;
                }
            }
            wl_output::Event::Scale { factor } => {
                out.scale = factor.max(1);
                scale_changed = true;
            }
            _ => {}
        }
        if scale_changed {
            let ids: Vec<WindowId> = state.windows.keys().copied().map(WindowId).collect();
            for id in ids {
                state.recompute_window_scale(id);
            }
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, u32> for AppState {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(out) = state
            .outputs
            .iter_mut()
            .find(|o| o.global_name == *global_name)
        else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                out.logical_pos = Some((x, y));
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                out.logical_size = Some((width, height));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, SurfaceRole> for AppState {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        role: &SurfaceRole,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let SurfaceRole::Window(id) = *role else {
            return;
        };
        match event {
            wl_surface::Event::Enter { output } => {
                if let Some(win) = state.windows.get_mut(&id.0) {
                    win.outputs.insert(output.id());
                }
                state.recompute_window_scale(id);
            }
            wl_surface::Event::Leave { output } => {
                if let Some(win) = state.windows.get_mut(&id.0) {
                    win.outputs.remove(&output.id());
                }
                state.recompute_window_scale(id);
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, WindowId> for AppState {
    fn event(
        state: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        window_id: &WindowId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && scale > 0
            && let Some(win) = state.windows.get_mut(&window_id.0)
        {
            win.fractional_scale_value = Some((scale as f32) / 120.0);
            state.recompute_window_scale(*window_id);
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for AppState {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, WindowId> for AppState {
    fn event(
        state: &mut Self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        window_id: &WindowId,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            let mut resized_event = None;
            let mut focus_event = None;
            let mut needs_csd_sync = false;
            if let Some(win) = state.windows.get_mut(&window_id.0) {
                if let Some((w, h)) = win.pending_configure_size.take()
                    && w > 0
                    && h > 0
                {
                    let (mut cw, mut ch) = (w, h);
                    if let WindowRole::Toplevel {
                        server_side_decoration: Some(false),
                        ..
                    } = &win.role
                        && !win.flags.contains(WindowFlags::BORDERLESS)
                        && !win
                            .pending_configure_states
                            .contains(&xdg_toplevel::State::Fullscreen)
                    {
                        cw = cw.saturating_sub((csd::BORDER_THICKNESS * 2) as u32).max(1);
                        ch = ch
                            .saturating_sub((csd::TITLEBAR_HEIGHT + csd::BORDER_THICKNESS) as u32)
                            .max(1);
                    }
                    win.logical_size = (cw, ch);
                }
                if !win.pending_configure_states.is_empty()
                    || matches!(win.role, WindowRole::Toplevel { .. })
                {
                    let states = std::mem::take(&mut win.pending_configure_states);
                    if matches!(win.role, WindowRole::Toplevel { .. }) {
                        win.mode = if states.contains(&xdg_toplevel::State::Fullscreen) {
                            WindowMode::Fullscreen
                        } else if states.contains(&xdg_toplevel::State::Maximized) {
                            WindowMode::Maximized
                        } else {
                            WindowMode::Windowed
                        };
                        win.suspended = states.contains(&xdg_toplevel::State::Suspended);
                        let activated = states.contains(&xdg_toplevel::State::Activated);
                        if win.configured && win.focused != activated {
                            win.focused = activated;
                            focus_event = Some(PlatformEvent::WindowFocusChanged {
                                window_id: *window_id,
                                focused: activated,
                            });
                        } else if !win.configured {
                            win.focused = activated;
                        }
                        if let WindowRole::Toplevel {
                            server_side_decoration,
                            ..
                        } = &mut win.role
                            && server_side_decoration.is_none()
                        {
                            // No decoration manager configure received; fall back to pure-Rust CSD.
                            *server_side_decoration = Some(false);
                        }
                        needs_csd_sync = true;
                    }
                }
                win.configured = true;
                win.ever_ready = true;
                let m = win.metrics();
                if let Some(vp) = &win.viewport {
                    vp.set_destination(m.logical_size.0 as i32, m.logical_size.1 as i32);
                }
                let old = win.previous_metrics;
                if m.physical_size != old.physical_size || m.logical_size != old.logical_size {
                    win.previous_metrics = m;
                    resized_event = Some(PlatformEvent::WindowResized {
                        window_id: *window_id,
                        physical_size: m.physical_size,
                        logical_size: m.logical_size,
                        scale_factor: m.scale_factor,
                    });
                }
            }
            if needs_csd_sync {
                state.apply_csd_state(*window_id, qh);
            }
            if let Some(ev) = focus_event {
                state.events.push(ev);
            }
            if let Some(ev) = resized_event {
                state.events.push(ev);
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, WindowId> for AppState {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        window_id: &WindowId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                if let Some(win) = state.windows.get_mut(&window_id.0) {
                    if width > 0 && height > 0 {
                        win.pending_configure_size = Some((width as u32, height as u32));
                    }
                    let mut parsed = Vec::new();
                    for chunk in states.as_chunks::<4>().0 {
                        let raw = u32::from_ne_bytes(*chunk);
                        if let Ok(st) = xdg_toplevel::State::try_from(raw) {
                            parsed.push(st);
                        }
                    }
                    win.pending_configure_states = parsed;
                }
            }
            xdg_toplevel::Event::Close => {
                state.events.push(PlatformEvent::WindowCloseRequested {
                    window_id: *window_id,
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, WindowId> for AppState {
    fn event(
        state: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        window_id: &WindowId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_popup::Event::Configure { width, height, .. } => {
                if width > 0
                    && height > 0
                    && let Some(win) = state.windows.get_mut(&window_id.0)
                {
                    win.pending_configure_size = Some((width as u32, height as u32));
                }
            }
            xdg_popup::Event::PopupDone => {
                state.active_focus_popups.retain(|&id| id != *window_id);
                state.events.push(PlatformEvent::WindowCloseRequested {
                    window_id: *window_id,
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, WindowId> for AppState {
    fn event(
        state: &mut Self,
        _: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        window_id: &WindowId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event
            && let WEnum::Value(mode) = mode
            && let Some(win) = state.windows.get_mut(&window_id.0)
            && let WindowRole::Toplevel {
                server_side_decoration,
                ..
            } = &mut win.role
        {
            match mode {
                zxdg_toplevel_decoration_v1::Mode::ServerSide => {
                    *server_side_decoration = Some(true);
                }
                zxdg_toplevel_decoration_v1::Mode::ClientSide => {
                    if win.ever_ready {
                        // Late mid-session CLIENT_SIDE configure: keep native xdg_toplevel intact.
                        eprintln!(
                            "[gedk] Wayland compositor sent late CLIENT_SIDE decoration configure for window {}; keeping native xdg_toplevel intact",
                            window_id.0
                        );
                    } else {
                        *server_side_decoration = Some(false);
                    }
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for AppState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                if state.pointer.is_none() {
                    let pointer = seat.get_pointer(qh, ());
                    if let Some(mgr) = &state.cursor_shape_manager {
                        state.cursor_shape_device = Some(mgr.get_pointer(&pointer, qh, ()));
                    }
                    if let Some(rpm) = &state.relative_pointer_manager {
                        state.relative_pointer = Some(rpm.get_relative_pointer(&pointer, qh, ()));
                    }
                    if let Some(pg) = &state.pointer_gestures {
                        state.pinch_gesture = Some(pg.get_pinch_gesture(&pointer, qh, ()));
                    }
                    state.pointer = Some(pointer);
                }
            } else {
                if let Some(dev) = state.cursor_shape_device.take() {
                    dev.destroy();
                }
                if let Some(rp) = state.relative_pointer.take() {
                    rp.destroy();
                }
                if let Some(pg) = state.pinch_gesture.take() {
                    pg.destroy();
                }
                if let Some(ptr) = state.pointer.take()
                    && ptr.version() >= 3
                {
                    ptr.release();
                }
            }

            if caps.contains(wl_seat::Capability::Keyboard) {
                if state.keyboard.is_none() {
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(kbd) = state.keyboard.take() {
                if kbd.version() >= 3 {
                    kbd.release();
                }
                state.keyboard_focus = None;
                state.repeat_key = None;
            }

            if caps.contains(wl_seat::Capability::Touch) {
                if state.touch.is_none() {
                    state.touch = Some(seat.get_touch(qh, ()));
                }
            } else if let Some(touch) = state.touch.take() {
                if touch.version() >= 3 {
                    touch.release();
                }
                state.touch_points.clear();
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for AppState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                state.last_serial = serial;
                state.pointer_enter_serial = serial;
                state.pointer_pos = (surface_x as f32, surface_y as f32);
                let role = surface.data::<SurfaceRole>().copied();
                state.pointer_focus = role;
                state.apply_cursor();
                if let Some(SurfaceRole::Window(window_id)) = role {
                    state
                        .events
                        .push(PlatformEvent::PointerEntered { window_id });
                    state.events.push(PlatformEvent::PointerMoved {
                        window_id,
                        x: surface_x as f32,
                        y: surface_y as f32,
                        delta_x: 0.0,
                        delta_y: 0.0,
                        modifiers: state.modifiers,
                    });
                }
            }
            wl_pointer::Event::Leave { serial, .. } => {
                state.last_serial = serial;
                let prev = state.pointer_focus.take();
                if let Some(SurfaceRole::Window(window_id)) = prev {
                    state
                        .events
                        .push(PlatformEvent::PointerExited { window_id });
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let (nx, ny) = (surface_x as f32, surface_y as f32);
                let (dx, dy) = (nx - state.pointer_pos.0, ny - state.pointer_pos.1);
                state.pointer_pos = (nx, ny);
                if let Some(SurfaceRole::Window(window_id)) = state.pointer_focus {
                    state.events.push(PlatformEvent::PointerMoved {
                        window_id,
                        x: nx,
                        y: ny,
                        delta_x: dx,
                        delta_y: dy,
                        modifiers: state.modifiers,
                    });
                }
            }
            wl_pointer::Event::Button {
                serial,
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                state.last_serial = serial;
                let pressed = btn_state == wl_pointer::ButtonState::Pressed;
                if pressed {
                    state.last_implicit_grab_serial = Some(serial);
                }
                match state.pointer_focus {
                    Some(SurfaceRole::Window(window_id)) => {
                        let (x, y) = state.pointer_pos;
                        state.events.push(PlatformEvent::PointerButton {
                            window_id,
                            button: keys::pointer_button_from_linux(button),
                            pressed,
                            x,
                            y,
                            modifiers: state.modifiers,
                        });
                    }
                    Some(SurfaceRole::Csd(window_id, part)) if pressed && button == 0x110 => {
                        let (x, y) = state.pointer_pos;
                        let action = state.windows.get(&window_id.0).and_then(|win| {
                            if let WindowRole::Toplevel {
                                csd: Some(frame), ..
                            } = &win.role
                            {
                                Some(frame.hit_test(part, x, y))
                            } else {
                                None
                            }
                        });
                        if let Some(action) = action {
                            match action {
                                csd::CsdAction::Close => {
                                    state
                                        .events
                                        .push(PlatformEvent::WindowCloseRequested { window_id });
                                }
                                csd::CsdAction::ToggleMaximize => {
                                    if let Some(win) = state.windows.get(&window_id.0)
                                        && let WindowRole::Toplevel { toplevel, .. } = &win.role
                                    {
                                        if win.mode == WindowMode::Maximized {
                                            toplevel.unset_maximized();
                                        } else {
                                            toplevel.set_maximized();
                                        }
                                    }
                                }
                                csd::CsdAction::Minimize => {
                                    if let Some(win) = state.windows.get(&window_id.0)
                                        && let WindowRole::Toplevel { toplevel, .. } = &win.role
                                    {
                                        toplevel.set_minimized();
                                    }
                                }
                                csd::CsdAction::Move => {
                                    if let (Some(seat), Some(win)) =
                                        (&state.seat, state.windows.get(&window_id.0))
                                        && let WindowRole::Toplevel { toplevel, .. } = &win.role
                                    {
                                        toplevel._move(seat, serial);
                                    }
                                }
                                csd::CsdAction::Resize(edge) => {
                                    if let (Some(seat), Some(win)) =
                                        (&state.seat, state.windows.get(&window_id.0))
                                        && let WindowRole::Toplevel { toplevel, .. } = &win.role
                                    {
                                        toplevel.resize(seat, serial, edge);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                state.pointer_frame.has_axis = true;
                match axis {
                    wl_pointer::Axis::VerticalScroll => state.pointer_frame.axis_y += value,
                    wl_pointer::Axis::HorizontalScroll => state.pointer_frame.axis_x += value,
                    _ => {}
                }
            }
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(axis),
                discrete,
            } => {
                state.pointer_frame.has_axis = true;
                match axis {
                    wl_pointer::Axis::VerticalScroll => state.pointer_frame.discrete_y += discrete,
                    wl_pointer::Axis::HorizontalScroll => {
                        state.pointer_frame.discrete_x += discrete
                    }
                    _ => {}
                }
            }
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(axis),
                value120,
            } => {
                state.pointer_frame.has_axis = true;
                match axis {
                    wl_pointer::Axis::VerticalScroll => {
                        state.pointer_frame.discrete_y += value120 / 120;
                    }
                    wl_pointer::Axis::HorizontalScroll => {
                        state.pointer_frame.discrete_x += value120 / 120;
                    }
                    _ => {}
                }
            }
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(src),
            } => {
                if matches!(
                    src,
                    wl_pointer::AxisSource::Finger | wl_pointer::AxisSource::Continuous
                ) {
                    state.pointer_frame.is_continuous = true;
                }
            }
            wl_pointer::Event::Frame => {
                let acc = std::mem::take(&mut state.pointer_frame);
                if acc.has_axis
                    && let Some(SurfaceRole::Window(window_id)) = state.pointer_focus
                {
                    let (x, y) = state.pointer_pos;
                    if acc.is_continuous && state.extended_events {
                        state.events.push(PlatformEvent::PointerScrollPrecise {
                            window_id,
                            delta_x: -acc.axis_x as f32,
                            delta_y: -acc.axis_y as f32,
                            x,
                            y,
                            modifiers: state.modifiers,
                        });
                    } else {
                        let dx = if acc.discrete_x != 0 {
                            -acc.discrete_x as f32
                        } else {
                            -(acc.axis_x as f32) / 10.0
                        };
                        let dy = if acc.discrete_y != 0 {
                            -acc.discrete_y as f32
                        } else {
                            -(acc.axis_y as f32) / 10.0
                        };
                        state.events.push(PlatformEvent::PointerScroll {
                            window_id,
                            delta_x: dx,
                            delta_y: dy,
                            x,
                            y,
                            modifiers: state.modifiers,
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_relative_pointer_v1::ZwpRelativePointerV1, ()> for AppState {
    fn event(
        state: &mut Self,
        _: &zwp_relative_pointer_v1::ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx, dy, .. } = event
            && state.mouse_mode == MouseMode::Captured
            && let Some(SurfaceRole::Window(window_id)) = state.pointer_focus
        {
            let (x, y) = state.pointer_pos;
            state.events.push(PlatformEvent::PointerMoved {
                window_id,
                x,
                y,
                delta_x: dx as f32,
                delta_y: dy as f32,
                modifiers: state.modifiers,
            });
        }
    }
}

impl Dispatch<zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1, ()> for AppState {
    fn event(
        state: &mut Self,
        _: &zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { .. } => {
                state.pinch_scale = 1.0;
            }
            zwp_pointer_gesture_pinch_v1::Event::Update { scale, .. } => {
                let s = scale as f32;
                let factor = if state.pinch_scale > 0.0 {
                    s / state.pinch_scale
                } else {
                    1.0
                };
                state.pinch_scale = s;
                if let Some(SurfaceRole::Window(window_id)) = state.pointer_focus {
                    let (x, y) = state.pointer_pos;
                    state.events.push(PlatformEvent::MagnifyGesture {
                        window_id,
                        factor,
                        x,
                        y,
                        modifiers: state.modifiers,
                    });
                }
            }
            zwp_pointer_gesture_pinch_v1::Event::End { .. } => {
                state.pinch_scale = 1.0;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for AppState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let len = size as usize;
                if len > 0 {
                    let ptr = unsafe {
                        mmap(
                            std::ptr::null_mut(),
                            len,
                            PROT_READ,
                            MAP_PRIVATE,
                            fd.as_raw_fd(),
                            0,
                        )
                    };
                    if !ptr.is_null() && ptr as isize != -1 {
                        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) };
                        if let Ok(map) = Keymap::compile(bytes) {
                            state.keymap = Some(map);
                            state.xkb_state = XkbState::default();
                        }
                        unsafe {
                            munmap(ptr, len);
                        }
                    }
                }
            }
            wl_keyboard::Event::Enter {
                serial, surface, ..
            } => {
                state.last_serial = serial;
                if let Some(&SurfaceRole::Window(window_id)) = surface.data::<SurfaceRole>() {
                    state.keyboard_focus = Some(window_id);
                    if let Some(win) = state.windows.get_mut(&window_id.0)
                        && !win.focused
                    {
                        win.focused = true;
                        state.events.push(PlatformEvent::WindowFocusChanged {
                            window_id,
                            focused: true,
                        });
                    }
                }
            }
            wl_keyboard::Event::Leave { serial, surface } => {
                state.last_serial = serial;
                state.repeat_key = None;
                state.xkb_state.focus_leave();
                if let Some(compose) = &mut state.compose {
                    compose.reset();
                }
                if let Some(&SurfaceRole::Window(window_id)) = surface.data::<SurfaceRole>() {
                    if state.keyboard_focus == Some(window_id) {
                        state.keyboard_focus = None;
                    }
                    if let Some(win) = state.windows.get_mut(&window_id.0)
                        && win.focused
                    {
                        win.focused = false;
                        state.events.push(PlatformEvent::WindowFocusChanged {
                            window_id,
                            focused: false,
                        });
                    }
                }
            }
            wl_keyboard::Event::Key {
                serial,
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                state.last_serial = serial;
                let pressed = key_state == wl_keyboard::KeyState::Pressed;
                if pressed {
                    state.last_implicit_grab_serial = Some(serial);
                }
                let Some(window_id) = state.keyboard_focus else {
                    return;
                };
                state.emit_key_event(window_id, key, pressed, false);
                if pressed {
                    if state.repeat_rate > 0 && state.xkb_state.repeat_owner() == Some(key) {
                        state.repeat_key = Some(RepeatKey {
                            window_id,
                            evdev: key,
                            next_fire: Instant::now()
                                + Duration::from_millis(state.repeat_delay.max(1) as u64),
                        });
                    }
                } else if state.repeat_key.as_ref().is_some_and(|r| r.evdev == key) {
                    state.repeat_key = None;
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state
                    .xkb_state
                    .update_mask(mods_depressed, mods_latched, mods_locked, group);
                if let Some(keymap) = &state.keymap {
                    let lookup = keymap.lookup(&state.xkb_state, 0, group);
                    state.modifiers = keys::modifiers_from_xkb_mask(lookup.modifier_mask);
                } else {
                    state.modifiers =
                        keys::modifiers_from_xkb_mask(mods_depressed | mods_latched | mods_locked);
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.repeat_rate = rate;
                state.repeat_delay = delay;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for AppState {
    fn event(
        state: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down {
                serial,
                surface,
                id,
                x,
                y,
                ..
            } => {
                state.last_serial = serial;
                state.last_implicit_grab_serial = Some(serial);
                if let Some(&SurfaceRole::Window(window_id)) = surface.data::<SurfaceRole>() {
                    state
                        .touch_points
                        .insert(id, (window_id, x as f32, y as f32));
                    state.events.push(PlatformEvent::Touch {
                        window_id,
                        touch_id: id,
                        pressed: true,
                        canceled: false,
                        double_tap: false,
                        x: x as f32,
                        y: y as f32,
                    });
                }
            }
            wl_touch::Event::Up { serial, id, .. } => {
                state.last_serial = serial;
                if let Some((window_id, x, y)) = state.touch_points.remove(&id) {
                    state.events.push(PlatformEvent::Touch {
                        window_id,
                        touch_id: id,
                        pressed: false,
                        canceled: false,
                        double_tap: false,
                        x,
                        y,
                    });
                }
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                if let Some((window_id, px, py)) = state.touch_points.get_mut(&id) {
                    let (nx, ny) = (x as f32, y as f32);
                    let (dx, dy) = (nx - *px, ny - *py);
                    *px = nx;
                    *py = ny;
                    let wid = *window_id;
                    state.events.push(PlatformEvent::TouchDrag {
                        window_id: wid,
                        touch_id: id,
                        x: nx,
                        y: ny,
                        delta_x: dx,
                        delta_y: dy,
                        pressure: 1.0,
                    });
                }
            }
            wl_touch::Event::Cancel => {
                let points: Vec<_> = state.touch_points.drain().collect();
                for (id, (window_id, x, y)) in points {
                    state.events.push(PlatformEvent::Touch {
                        window_id,
                        touch_id: id,
                        pressed: false,
                        canceled: true,
                        double_tap: false,
                        x,
                        y,
                    });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for AppState {
    fn event(
        state: &mut Self,
        _: &zwp_text_input_v3::ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                if let Some(&SurfaceRole::Window(window_id)) = surface.data::<SurfaceRole>() {
                    state.ime_focus = Some(window_id);
                    state.sync_ime(window_id);
                }
            }
            zwp_text_input_v3::Event::Leave { surface } => {
                if let Some(&SurfaceRole::Window(window_id)) = surface.data::<SurfaceRole>()
                    && state.ime_focus == Some(window_id)
                {
                    if state.ime_active_preedit {
                        state.ime_active_preedit = false;
                        state.events.push(PlatformEvent::ImePreedit {
                            window_id,
                            text: String::new(),
                            cursor_start: 0,
                            cursor_end: 0,
                        });
                    }
                    state.ime_focus = None;
                }
            }
            zwp_text_input_v3::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                state.ime_pending.preedit_text = Some(text.unwrap_or_default());
                state.ime_pending.preedit_cursor_begin = cursor_begin;
                state.ime_pending.preedit_cursor_end = cursor_end;
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                state.ime_pending.commit_text = text;
            }
            zwp_text_input_v3::Event::Done { .. } => {
                let commit = state.ime_pending.commit_text.take();
                let preedit = state.ime_pending.preedit_text.take();
                let cb = state.ime_pending.preedit_cursor_begin;
                let ce = state.ime_pending.preedit_cursor_end;
                state.ime_pending.preedit_cursor_begin = 0;
                state.ime_pending.preedit_cursor_end = 0;

                if let Some(window_id) = state.ime_focus {
                    let target = state.effective_keyboard_target(window_id);
                    if let Some(commit_text) = commit
                        && !commit_text.is_empty()
                    {
                        if state.ime_active_preedit {
                            state.ime_active_preedit = false;
                            state.events.push(PlatformEvent::ImePreedit {
                                window_id: target,
                                text: String::new(),
                                cursor_start: 0,
                                cursor_end: 0,
                            });
                        }
                        state.events.push(PlatformEvent::ImeCommit {
                            window_id: target,
                            text: commit_text,
                        });
                    }
                    if let Some(preedit_text) = preedit {
                        if preedit_text.is_empty() {
                            if state.ime_active_preedit {
                                state.ime_active_preedit = false;
                                state.events.push(PlatformEvent::ImePreedit {
                                    window_id: target,
                                    text: String::new(),
                                    cursor_start: 0,
                                    cursor_end: 0,
                                });
                            }
                        } else {
                            let len = preedit_text.chars().count() as i32;
                            let mut s = if cb < 0 {
                                len
                            } else {
                                byte_offset_to_char_index(&preedit_text, cb)
                            };
                            let mut e = if ce < 0 {
                                s
                            } else {
                                byte_offset_to_char_index(&preedit_text, ce)
                            };
                            if s > e {
                                std::mem::swap(&mut s, &mut e);
                            }
                            s = s.clamp(0, len);
                            e = e.clamp(s, len);
                            state.ime_active_preedit = true;
                            state.events.push(PlatformEvent::ImePreedit {
                                window_id: target,
                                text: preedit_text,
                                cursor_start: s,
                                cursor_end: e,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for AppState {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => {
                let oid = id.id();
                state.data_offers.insert(oid, (id, Vec::new()));
            }
            wl_data_device::Event::Selection { id } => {
                if let Some(prev) = state.selection_offer.take()
                    && state.dnd_offer.as_ref() != Some(&prev)
                    && let Some((offer, _)) = state.data_offers.remove(&prev)
                {
                    offer.destroy();
                }
                state.selection_offer = id.map(|o| o.id());
            }
            wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id,
            } => {
                state.last_serial = serial;
                if let Some(&SurfaceRole::Window(window_id)) = surface.data::<SurfaceRole>() {
                    state.on_dnd_enter(window_id, (x as f32, y as f32));
                    if let Some(offer) = id {
                        let oid = offer.id();
                        let accepts_uri = state
                            .data_offers
                            .get(&oid)
                            .is_some_and(|(_, mimes)| mimes.iter().any(|m| m == "text/uri-list"));
                        if accepts_uri {
                            offer.accept(serial, Some("text/uri-list".into()));
                            if offer.version() >= 3 {
                                offer.set_actions(
                                    wl_data_device_manager::DndAction::Copy,
                                    wl_data_device_manager::DndAction::Copy,
                                );
                            }
                        } else {
                            offer.accept(serial, None);
                        }
                        state.dnd_offer = Some(oid);
                    }
                }
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                state.on_dnd_motion((x as f32, y as f32));
            }
            wl_data_device::Event::Leave => {
                state.dnd_window = None;
                if let Some(oid) = state.dnd_offer.take()
                    && state.selection_offer.as_ref() != Some(&oid)
                    && let Some((offer, _)) = state.data_offers.remove(&oid)
                {
                    offer.destroy();
                }
            }
            wl_data_device::Event::Drop => {
                let mut paths = Vec::new();
                if let Some(oid) = state.dnd_offer.take()
                    && let Some((offer, mimes)) = state.data_offers.remove(&oid)
                {
                    if mimes.iter().any(|m| m == "text/uri-list") {
                        let mut fds = [-1 as c_int; 2];
                        if unsafe { pipe2(fds.as_mut_ptr(), O_NONBLOCK | O_CLOEXEC) } == 0 {
                            let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
                            let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
                            offer.receive("text/uri-list".into(), write_fd.as_fd());
                            drop(write_fd);
                            let _ = conn.flush();
                            let bytes = read_fd_with_timeout(read_fd, Duration::from_millis(500));
                            let text = String::from_utf8_lossy(&bytes);
                            for line in text.lines() {
                                if let Some(path) = decode_file_uri(line) {
                                    paths.push(path);
                                }
                            }
                        }
                    }
                    if offer.version() >= 3 {
                        offer.finish();
                    }
                    offer.destroy();
                }
                state.on_dnd_drop_paths(paths);
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(AppState, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for AppState {
    fn event(
        state: &mut Self,
        offer: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && let Some((_, mimes)) = state.data_offers.get_mut(&offer.id())
        {
            mimes.push(mime_type);
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for AppState {
    fn event(
        state: &mut Self,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { fd, .. } => {
                let mut file = std::fs::File::from(fd);
                let _ = file.write_all(state.own_clipboard_text.as_bytes());
            }
            wl_data_source::Event::Cancelled
                if state
                    .own_clipboard_source
                    .as_ref()
                    .is_some_and(|s| s.id() == source.id()) =>
            {
                if let Some(s) = state.own_clipboard_source.take() {
                    s.destroy();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, ()> for AppState {
    fn event(
        state: &mut Self,
        _: &zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_device_v1::Event::DataOffer { offer } => {
                let oid = offer.id();
                state.primary_offers.insert(oid, (offer, Vec::new()));
            }
            zwp_primary_selection_device_v1::Event::Selection { id } => {
                if let Some(prev) = state.primary_selection_offer.take()
                    && let Some((offer, _)) = state.primary_offers.remove(&prev)
                {
                    offer.destroy();
                }
                state.primary_selection_offer = id.map(|o| o.id());
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        AppState,
        zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        [
            zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE =>
                (zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, ()),
        ]
    );
}

impl Dispatch<zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, ()> for AppState {
    fn event(
        state: &mut Self,
        offer: &zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
        event: zwp_primary_selection_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event
            && let Some((_, mimes)) = state.primary_offers.get_mut(&offer.id())
        {
            mimes.push(mime_type);
        }
    }
}

impl Dispatch<zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1, ()> for AppState {
    fn event(
        state: &mut Self,
        source: &zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_source_v1::Event::Send { fd, .. } => {
                let mut file = std::fs::File::from(fd);
                let _ = file.write_all(state.own_primary_text.as_bytes());
            }
            zwp_primary_selection_source_v1::Event::Cancelled
                if state
                    .own_primary_source
                    .as_ref()
                    .is_some_and(|s| s.id() == source.id()) =>
            {
                if let Some(s) = state.own_primary_source.take() {
                    s.destroy();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, ()> for AppState {
    fn event(
        state: &mut Self,
        token_obj: &xdg_activation_token_v1::XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            if let Some(window_id) = state.pending_activation_surfaces.remove(&token_obj.id())
                && let Some(activation) = &state.activation
                && let Some(win) = state.windows.get(&window_id.0)
            {
                activation.activate(token, &win.surface);
            }
            token_obj.destroy();
        }
    }
}

// ============================================================================
// WaylandBackend public-within-crate API
// ============================================================================

struct Inner {
    conn: Connection,
    queue: EventQueue<AppState>,
    qh: QueueHandle<AppState>,
    state: AppState,
    gl: gl_linux::Context,
    keep_on_requested: bool,
}

pub(crate) struct WaylandBackend {
    inner: RefCell<Inner>,
    pub(crate) wake: Arc<Wake>,
    portal: Desktop,
    dialogs: dialogs::Dialogs,
}

impl WaylandBackend {
    pub(crate) fn new(config: &PlatformConfig, app_id: &str) -> Result<Rc<Self>> {
        let conn = Connection::connect_to_env()
            .map_err(|e| PlatformError::BackendUnavailable(format!("Wayland connect: {e}")))?;

        let mut queue: EventQueue<AppState> = conn.new_event_queue();
        let qh = queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());

        let mut state = AppState::new(app_id.to_string());
        queue
            .roundtrip(&mut state)
            .map_err(|e| PlatformError::BackendUnavailable(format!("Wayland roundtrip: {e}")))?;
        // Second roundtrip receives seat capabilities, output scales/modes, dmabuf modifiers, xdg_output.
        queue
            .roundtrip(&mut state)
            .map_err(|e| PlatformError::BackendUnavailable(format!("Wayland roundtrip: {e}")))?;

        if std::env::var("GEDK_FORCE_WAYLAND_POST_CONNECT_FAIL").as_deref() == Ok("1") {
            return Err(PlatformError::BackendUnavailable(
                "forced Wayland post-connect failure".into(),
            ));
        }

        if state.compositor.is_none() || state.shm.is_none() || state.xdg_wm_base.is_none() {
            return Err(PlatformError::BackendUnavailable(
                "Wayland compositor missing required wl_compositor/wl_shm/xdg_wm_base globals"
                    .into(),
            ));
        }

        if let Some(compositor) = &state.compositor {
            state.cursor_surface = Some(compositor.create_surface(&qh, SurfaceRole::Cursor));
        }

        let gl = gl_linux::Context::create().map_err(|e| PlatformError::EglError(e.0))?;
        let wake = Arc::new(Wake::new()?);
        let portal = Desktop::new(crate::EventWaker::wayland(Arc::clone(&wake)));

        let backend = Rc::new(Self {
            inner: RefCell::new(Inner {
                conn,
                queue,
                qh,
                state,
                gl,
                keep_on_requested: false,
            }),
            wake,
            portal,
            dialogs: dialogs::Dialogs::new(),
        });

        if config.primary_window_mode != PrimaryWindowMode::Hidden {
            let mut flags = WindowFlags::empty();
            if config.resizable {
                flags |= WindowFlags::RESIZABLE;
            }
            let primary_cfg = WindowConfig {
                title: config.title.clone(),
                width: if config.width == 0 { 640 } else { config.width },
                height: if config.height == 0 {
                    480
                } else {
                    config.height
                },
                flags,
                parent: None,
                foreign_parent: None,
                anchor: None,
            };
            backend.create_with_id(WindowId::PRIMARY, &primary_cfg)?;
        }

        Ok(backend)
    }

    pub(crate) fn ids(&self) -> Vec<WindowId> {
        self.inner
            .borrow()
            .state
            .windows
            .keys()
            .copied()
            .map(WindowId)
            .collect()
    }

    pub(crate) fn gl_proc_address(&self, name: &str) -> *const c_void {
        self.inner.borrow().gl.get_proc_address(name)
    }

    pub(crate) fn create(&self, config: &WindowConfig) -> Result<WindowId> {
        let id = {
            let mut inner = self.inner.borrow_mut();
            let id = WindowId(inner.state.next_window_id);
            inner.state.next_window_id += 1;
            id
        };
        self.create_with_id(id, config)?;
        Ok(id)
    }

    fn create_with_id(&self, id: WindowId, config: &WindowConfig) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn,
            queue,
            qh,
            state,
            gl,
            ..
        } = &mut *inner;

        let width = config.width.max(1);
        let height = config.height.max(1);

        let compositor = state
            .compositor
            .as_ref()
            .ok_or_else(|| PlatformError::BackendUnavailable("missing wl_compositor".into()))?;
        let wm_base = state
            .xdg_wm_base
            .as_ref()
            .ok_or_else(|| PlatformError::BackendUnavailable("missing xdg_wm_base".into()))?;

        let is_popup = config.flags.contains(WindowFlags::POPUP);
        if is_popup {
            let parent_id = config.parent.ok_or_else(|| {
                PlatformError::InvalidWindowConfig("POPUP requires parent".into())
            })?;
            if !state.windows.contains_key(&parent_id.0) {
                return Err(PlatformError::InvalidWindow(parent_id.0));
            }
        } else if let Some(parent_id) = config.parent
            && !state.windows.contains_key(&parent_id.0)
        {
            return Err(PlatformError::InvalidWindow(parent_id.0));
        }

        let surface = compositor.create_surface(qh, SurfaceRole::Window(id));
        let xdg_surface = wm_base.get_xdg_surface(&surface, qh, id);
        let viewport = state
            .viewporter
            .as_ref()
            .map(|vp| vp.get_viewport(&surface, qh, ()));
        let fractional_scale = state
            .fractional_scale_manager
            .as_ref()
            .map(|fsm| fsm.get_fractional_scale(&surface, qh, id));

        let initial_scale = state
            .outputs
            .first()
            .map(|o| o.scale.max(1) as f32)
            .unwrap_or(1.0);

        let role = if is_popup {
            let parent_id = config.parent.unwrap();
            let anchor = config.anchor.unwrap();
            let positioner = wm_base.create_positioner(qh, ());
            positioner.set_size(width as i32, height as i32);
            positioner.set_anchor_rect(
                anchor.x.round() as i32,
                anchor.y.round() as i32,
                anchor.width.round().max(1.0) as i32,
                anchor.height.round().max(1.0) as i32,
            );
            positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
            positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
            positioner.set_constraint_adjustment(
                xdg_positioner::ConstraintAdjustment::FlipX
                    | xdg_positioner::ConstraintAdjustment::FlipY
                    | xdg_positioner::ConstraintAdjustment::SlideX
                    | xdg_positioner::ConstraintAdjustment::SlideY
                    | xdg_positioner::ConstraintAdjustment::ResizeX
                    | xdg_positioner::ConstraintAdjustment::ResizeY,
            );
            let parent_xdg = &state.windows.get(&parent_id.0).unwrap().xdg_surface;
            let popup = xdg_surface.get_popup(Some(parent_xdg), &positioner, qh, id);
            positioner.destroy();

            let focus_taking = !config.flags.contains(WindowFlags::NO_FOCUS);
            if focus_taking
                && let (Some(seat), Some(serial)) = (&state.seat, state.last_implicit_grab_serial)
            {
                popup.grab(seat, serial);
            }
            if focus_taking {
                state.active_focus_popups.push(id);
            }
            WindowRole::Popup {
                popup,
                parent: parent_id,
            }
        } else {
            let toplevel = xdg_surface.get_toplevel(qh, id);
            toplevel.set_title(config.title.clone());
            toplevel.set_app_id(state.app_id.clone());
            if let Some(parent_id) = config.parent
                && let Some(parent_win) = state.windows.get(&parent_id.0)
                && let WindowRole::Toplevel {
                    toplevel: parent_tl,
                    ..
                } = &parent_win.role
            {
                toplevel.set_parent(Some(parent_tl));
            }
            if !config.flags.contains(WindowFlags::RESIZABLE) {
                toplevel.set_min_size(width as i32, height as i32);
                toplevel.set_max_size(width as i32, height as i32);
            }
            let decoration = state
                .decoration_manager
                .as_ref()
                .map(|dm| dm.get_toplevel_decoration(&toplevel, qh, id));
            if let Some(dec) = &decoration {
                let desired = if config.flags.contains(WindowFlags::BORDERLESS) {
                    zxdg_toplevel_decoration_v1::Mode::ClientSide
                } else {
                    zxdg_toplevel_decoration_v1::Mode::ServerSide
                };
                dec.set_mode(desired);
            }
            WindowRole::Toplevel {
                toplevel,
                decoration,
                csd: None,
                server_side_decoration: None,
            }
        };

        let metrics = WindowMetrics::new(
            (
                ((width as f32 * initial_scale).round() as u32).max(1),
                ((height as f32 * initial_scale).round() as u32).max(1),
            ),
            (width, height),
            initial_scale,
        );

        let win = WaylandWindow {
            id,
            surface,
            xdg_surface,
            viewport,
            fractional_scale,
            role,
            flags: config.flags,
            mode: WindowMode::Windowed,
            logical_size: (width, height),
            pending_configure_size: None,
            pending_configure_states: Vec::new(),
            scale_factor: initial_scale,
            fractional_scale_value: None,
            outputs: HashSet::new(),
            min_size: (0, 0),
            max_size: (0, 0),
            configured: false,
            ever_ready: false,
            focused: false,
            suspended: false,
            previous_metrics: metrics,
            slots: Vec::new(),
            active_slot: 0,
            next_frame_gen: 0,
            completed_frame_gen: 0,
            pending_frame_wait_gen: None,
            ime_active: false,
            ime_rect: Rect::default(),
        };
        win.surface.commit();
        state.windows.insert(id.0, win);

        // Wait for initial xdg_surface::configure before attaching initial buffer.
        for _ in 0..8 {
            queue.roundtrip(state).map_err(|e| {
                PlatformError::BackendUnavailable(format!("Wayland configure roundtrip: {e}"))
            })?;
            if state.windows.get(&id.0).is_some_and(|w| w.configured) {
                break;
            }
        }
        if let Some(win) = state.windows.get_mut(&id.0) {
            win.configured = true;
            win.ever_ready = true;
        }
        state.apply_csd_state(id, qh);

        // Commit initial cleared frame WITHOUT arming a VSync frame-callback wait so
        // the window is mapped immediately and first poll_events() never stalls.
        let clear = if config.flags.contains(WindowFlags::TRANSPARENT) {
            [0.0, 0.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        {
            let win = state
                .windows
                .get_mut(&id.0)
                .ok_or(PlatformError::InvalidWindow(id.0))?;
            let fb = win.ensure_active_framebuffer(gl, &mut state.dmabuf_buffers)?;
            fb.clear(clear).map_err(|e| PlatformError::EglError(e.0))?;
        }
        present_window_locked(conn, queue, qh, state, gl, id, false)?;
        let _ = queue.roundtrip(state);

        // Apply default app icon if one was already configured.
        let default_icon = state.default_icon.clone();
        drop(inner);
        if let Some((iw, ih, pixels)) = default_icon {
            let _ = self.set_icon(id, iw, ih, &pixels);
        }
        Ok(())
    }

    pub(crate) fn destroy(&self, id: WindowId) -> Result<()> {
        if id == WindowId::PRIMARY {
            return Err(PlatformError::CannotDestroyPrimaryWindow);
        }
        let mut inner = self.inner.borrow_mut();
        if !inner.state.windows.contains_key(&id.0) {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        // Destroy any child popups anchored to this window first.
        let child_popups: Vec<WindowId> = inner
            .state
            .windows
            .values()
            .filter_map(|w| match w.role {
                WindowRole::Popup { parent, .. } if parent == id => Some(w.id),
                _ => None,
            })
            .collect();
        for child in child_popups {
            inner.state.active_focus_popups.retain(|&p| p != child);
            if let Some(w) = inner.state.windows.remove(&child.0) {
                w.destroy_protocol_objects(&mut inner.state.dmabuf_buffers);
            }
        }
        inner.state.active_focus_popups.retain(|&p| p != id);
        if inner.state.keyboard_focus == Some(id) {
            inner.state.keyboard_focus = None;
            inner.state.repeat_key = None;
        }
        if inner.state.ime_focus == Some(id) {
            inner.state.ime_focus = None;
        }
        if let Some(SurfaceRole::Window(wid) | SurfaceRole::Csd(wid, _)) = inner.state.pointer_focus
            && wid == id
        {
            inner.state.pointer_focus = None;
        }
        if let Some(win) = inner.state.windows.remove(&id.0) {
            win.destroy_protocol_objects(&mut inner.state.dmabuf_buffers);
        }
        let _ = inner.conn.flush();
        Ok(())
    }

    pub(crate) fn metrics(&self, id: WindowId) -> Result<WindowMetrics> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        Ok(win.metrics())
    }

    pub(crate) fn set_title(&self, id: WindowId, title: &str) -> Result<()> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        if let WindowRole::Toplevel { toplevel, .. } = &win.role {
            toplevel.set_title(title.to_string());
            let _ = inner.conn.flush();
        }
        Ok(())
    }

    pub(crate) fn set_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(PlatformError::InvalidArgument(
                "window size must be positive".into(),
            ));
        }
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn, qh, state, ..
        } = &mut *inner;
        let win = state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        win.logical_size = (width, height);
        let m = win.metrics();
        if let Some(vp) = &win.viewport {
            vp.set_destination(width as i32, height as i32);
        }
        if !win.flags.contains(WindowFlags::RESIZABLE)
            && let WindowRole::Toplevel { toplevel, .. } = &win.role
        {
            toplevel.set_min_size(width as i32, height as i32);
            toplevel.set_max_size(width as i32, height as i32);
        }
        let old = win.previous_metrics;
        win.previous_metrics = m;
        if m.physical_size != old.physical_size || m.logical_size != old.logical_size {
            state.events.push(PlatformEvent::WindowResized {
                window_id: id,
                physical_size: m.physical_size,
                logical_size: m.logical_size,
                scale_factor: m.scale_factor,
            });
        }
        state.apply_csd_state(id, qh);
        let _ = conn.flush();
        Ok(())
    }

    pub(crate) fn position(&self, id: WindowId) -> Result<(i32, i32)> {
        let inner = self.inner.borrow();
        if !inner.state.windows.contains_key(&id.0) {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        Ok((0, 0))
    }

    pub(crate) fn set_position(&self, id: WindowId, _x: i32, _y: i32) -> Result<()> {
        let inner = self.inner.borrow();
        if !inner.state.windows.contains_key(&id.0) {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        Err(PlatformError::Unsupported(
            "Wayland does not support client-driven window positioning".into(),
        ))
    }

    pub(crate) fn set_min_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let win = inner
            .state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        win.min_size = (width, height);
        if win.flags.contains(WindowFlags::RESIZABLE)
            && let WindowRole::Toplevel { toplevel, .. } = &win.role
        {
            toplevel.set_min_size(width as i32, height as i32);
            win.surface.commit();
        }
        let _ = inner.conn.flush();
        Ok(())
    }

    pub(crate) fn min_size(&self, id: WindowId) -> Result<(u32, u32)> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        Ok(win.min_size)
    }

    pub(crate) fn set_max_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let win = inner
            .state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        win.max_size = (width, height);
        if win.flags.contains(WindowFlags::RESIZABLE)
            && let WindowRole::Toplevel { toplevel, .. } = &win.role
        {
            toplevel.set_max_size(width as i32, height as i32);
            win.surface.commit();
        }
        let _ = inner.conn.flush();
        Ok(())
    }

    pub(crate) fn max_size(&self, id: WindowId) -> Result<(u32, u32)> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        Ok(win.max_size)
    }

    pub(crate) fn mode(&self, id: WindowId) -> Result<WindowMode> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        Ok(win.mode)
    }

    pub(crate) fn set_mode(&self, id: WindowId, mode: WindowMode) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn, qh, state, ..
        } = &mut *inner;
        let win = state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        if let WindowRole::Toplevel { toplevel, .. } = &win.role {
            match mode {
                WindowMode::Windowed => {
                    toplevel.unset_fullscreen();
                    toplevel.unset_maximized();
                }
                WindowMode::Maximized => {
                    toplevel.unset_fullscreen();
                    toplevel.set_maximized();
                }
                WindowMode::Minimized => {
                    toplevel.set_minimized();
                }
                WindowMode::Fullscreen | WindowMode::ExclusiveFullscreen => {
                    toplevel.set_fullscreen(None);
                }
            }
            win.mode = mode;
            win.surface.commit();
        }
        state.apply_csd_state(id, qh);
        let _ = conn.flush();
        Ok(())
    }

    pub(crate) fn set_flag(&self, id: WindowId, flag: WindowFlags, enabled: bool) -> Result<()> {
        if flag.bits().count_ones() != 1 {
            return Err(PlatformError::InvalidArgument(
                "set_window_flag requires a single flag bit".into(),
            ));
        }
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn, qh, state, ..
        } = &mut *inner;
        let win = state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        win.flags.set(flag, enabled);
        if let WindowRole::Toplevel {
            toplevel,
            decoration,
            ..
        } = &win.role
        {
            if flag == WindowFlags::RESIZABLE {
                if enabled {
                    toplevel.set_min_size(win.min_size.0 as i32, win.min_size.1 as i32);
                    toplevel.set_max_size(win.max_size.0 as i32, win.max_size.1 as i32);
                } else {
                    toplevel.set_min_size(win.logical_size.0 as i32, win.logical_size.1 as i32);
                    toplevel.set_max_size(win.logical_size.0 as i32, win.logical_size.1 as i32);
                }
                win.surface.commit();
            } else if flag == WindowFlags::BORDERLESS {
                if let Some(dec) = decoration {
                    dec.set_mode(if enabled {
                        zxdg_toplevel_decoration_v1::Mode::ClientSide
                    } else {
                        zxdg_toplevel_decoration_v1::Mode::ServerSide
                    });
                }
                win.surface.commit();
            }
        }
        state.apply_csd_state(id, qh);
        let _ = conn.flush();
        Ok(())
    }

    pub(crate) fn flag(&self, id: WindowId, flag: WindowFlags) -> Result<bool> {
        if flag.bits().count_ones() != 1 {
            return Err(PlatformError::InvalidArgument(
                "window_flag requires a single flag bit".into(),
            ));
        }
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        Ok(win.flags.contains(flag))
    }

    pub(crate) fn activate(&self, id: WindowId) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn, qh, state, ..
        } = &mut *inner;
        if !state.windows.contains_key(&id.0) {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        if let Some(activation) = &state.activation {
            let token = activation.get_activation_token(qh, ());
            if let Some(seat) = &state.seat
                && state.last_serial != 0
            {
                token.set_serial(state.last_serial, seat);
            }
            if let Some(focused_id) = state.keyboard_focus
                && let Some(focused_win) = state.windows.get(&focused_id.0)
            {
                token.set_surface(&focused_win.surface);
            }
            token.set_app_id(state.app_id.clone());
            state.pending_activation_surfaces.insert(token.id(), id);
            token.commit();
            let _ = conn.flush();
        }
        Ok(())
    }

    pub(crate) fn focused(&self, id: WindowId) -> Result<bool> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        Ok(win.focused)
    }

    pub(crate) fn attention(&self, id: WindowId) -> Result<()> {
        self.activate(id)
    }

    pub(crate) fn drag(&self, id: WindowId, edge: Option<WindowResizeEdge>) -> Result<()> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        if let (Some(seat), Some(serial), WindowRole::Toplevel { toplevel, .. }) = (
            &inner.state.seat,
            inner.state.last_implicit_grab_serial,
            &win.role,
        ) {
            match edge {
                None => toplevel._move(seat, serial),
                Some(e) => toplevel.resize(seat, serial, map_resize_edge(e)),
            }
            let _ = inner.conn.flush();
        }
        Ok(())
    }

    pub(crate) fn set_ime_active(&self, id: WindowId, active: bool) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let win = inner
            .state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        win.ime_active = active;
        inner.state.sync_ime(id);
        let _ = inner.conn.flush();
        Ok(())
    }

    pub(crate) fn set_ime_rect(&self, id: WindowId, logical_rect: Rect) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let win = inner
            .state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        win.ime_rect = logical_rect;
        inner.state.sync_ime(id);
        let _ = inner.conn.flush();
        Ok(())
    }

    pub(crate) fn active_framebuffer_id(&self, id: WindowId) -> u32 {
        self.inner
            .borrow()
            .state
            .windows
            .get(&id.0)
            .map_or(0, WaylandWindow::active_framebuffer_id)
    }

    pub(crate) fn make_current(&self, id: WindowId) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let Inner { state, gl, .. } = &mut *inner;
        let win = state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        let fb = win.ensure_active_framebuffer(gl, &mut state.dmabuf_buffers)?;
        fb.bind().map_err(|e| PlatformError::EglError(e.0))
    }

    pub(crate) fn swap(&self, id: WindowId) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn,
            queue,
            qh,
            state,
            gl,
            ..
        } = &mut *inner;
        present_window_locked(conn, queue, qh, state, gl, id, true)
    }

    pub(crate) fn set_vsync(&self, id: WindowId, enabled: bool) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        if !inner.state.windows.contains_key(&id.0) {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        inner.state.vsync_enabled = enabled;
        if !enabled {
            for win in inner.state.windows.values_mut() {
                win.pending_frame_wait_gen = None;
            }
        }
        Ok(())
    }

    pub(crate) fn vsync(&self, id: WindowId) -> Result<bool> {
        let inner = self.inner.borrow();
        if !inner.state.windows.contains_key(&id.0) {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        Ok(inner.state.vsync_enabled)
    }

    pub(crate) fn set_extended(&self, enabled: bool) {
        self.inner.borrow_mut().state.extended_events = enabled;
    }

    pub(crate) fn set_clipboard(&self, text: &str) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn, qh, state, ..
        } = &mut *inner;
        state.own_clipboard_text = text.to_string();
        if let Some(old) = state.own_clipboard_source.take() {
            old.destroy();
        }
        if let (Some(ddm), Some(dd)) = (&state.data_device_manager, &state.data_device) {
            let source = ddm.create_data_source(qh, ());
            source.offer("text/plain;charset=utf-8".into());
            source.offer("text/plain".into());
            source.offer("UTF8_STRING".into());
            dd.set_selection(Some(&source), state.last_serial);
            state.own_clipboard_source = Some(source);
            let _ = conn.flush();
        }
        Ok(())
    }

    pub(crate) fn clipboard(&self) -> Result<String> {
        let inner = self.inner.borrow();
        if inner.state.own_clipboard_source.is_some() {
            return Ok(inner.state.own_clipboard_text.clone());
        }
        let Some(oid) = &inner.state.selection_offer else {
            return Ok(String::new());
        };
        let Some((offer, mimes)) = inner.state.data_offers.get(oid) else {
            return Ok(String::new());
        };
        let mime = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
            .into_iter()
            .find(|m| mimes.iter().any(|avail| avail == m));
        let Some(mime) = mime else {
            return Ok(String::new());
        };
        let mut fds = [-1 as c_int; 2];
        if unsafe { pipe2(fds.as_mut_ptr(), O_NONBLOCK | O_CLOEXEC) } != 0 {
            return Ok(String::new());
        }
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        offer.receive(mime.to_string(), write_fd.as_fd());
        drop(write_fd);
        let _ = inner.conn.flush();
        drop(inner);
        let bytes = read_fd_with_timeout(read_fd, Duration::from_millis(500));
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub(crate) fn has_clipboard(&self) -> bool {
        let inner = self.inner.borrow();
        if inner.state.own_clipboard_source.is_some() {
            return !inner.state.own_clipboard_text.is_empty();
        }
        inner
            .state
            .selection_offer
            .as_ref()
            .and_then(|oid| inner.state.data_offers.get(oid))
            .is_some_and(|(_, mimes)| {
                mimes.iter().any(|m| {
                    matches!(
                        m.as_str(),
                        "text/plain;charset=utf-8" | "UTF8_STRING" | "text/plain"
                    )
                })
            })
    }

    pub(crate) fn set_primary_clipboard(&self, text: &str) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn, qh, state, ..
        } = &mut *inner;
        state.own_primary_text = text.to_string();
        if let Some(old) = state.own_primary_source.take() {
            old.destroy();
        }
        if let (Some(psm), Some(pd)) = (
            &state.primary_selection_manager,
            &state.primary_selection_device,
        ) {
            let source = psm.create_source(qh, ());
            source.offer("text/plain;charset=utf-8".into());
            source.offer("text/plain".into());
            source.offer("UTF8_STRING".into());
            pd.set_selection(Some(&source), state.last_serial);
            state.own_primary_source = Some(source);
            let _ = conn.flush();
        }
        Ok(())
    }

    pub(crate) fn primary_clipboard(&self) -> Result<String> {
        let inner = self.inner.borrow();
        if inner.state.own_primary_source.is_some() {
            return Ok(inner.state.own_primary_text.clone());
        }
        let Some(oid) = &inner.state.primary_selection_offer else {
            return Ok(String::new());
        };
        let Some((offer, mimes)) = inner.state.primary_offers.get(oid) else {
            return Ok(String::new());
        };
        let mime = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
            .into_iter()
            .find(|m| mimes.iter().any(|avail| avail == m));
        let Some(mime) = mime else {
            return Ok(String::new());
        };
        let mut fds = [-1 as c_int; 2];
        if unsafe { pipe2(fds.as_mut_ptr(), O_NONBLOCK | O_CLOEXEC) } != 0 {
            return Ok(String::new());
        }
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        offer.receive(mime.to_string(), write_fd.as_fd());
        drop(write_fd);
        let _ = inner.conn.flush();
        drop(inner);
        let bytes = read_fd_with_timeout(read_fd, Duration::from_millis(500));
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub(crate) fn set_cursor(&self, shape: CursorShape) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        inner.state.cursor_shape = shape;
        inner.state.apply_cursor();
        let _ = inner.conn.flush();
        Ok(())
    }

    pub(crate) fn cursor(&self) -> CursorShape {
        self.inner.borrow().state.cursor_shape
    }

    pub(crate) fn custom_cursor(
        &self,
        shape: CursorShape,
        width: u32,
        height: u32,
        rgba8: &[u8],
        hotspot: (f32, f32),
    ) -> Result<()> {
        crate::headless::validate_image(width, height, rgba8)?;
        if width > 256
            || height > 256
            || !hotspot.0.is_finite()
            || !hotspot.1.is_finite()
            || hotspot.0 < 0.0
            || hotspot.1 < 0.0
            || hotspot.0 >= width as f32
            || hotspot.1 >= height as f32
        {
            return Err(PlatformError::InvalidArgument(
                "invalid cursor dimensions or hotspot".into(),
            ));
        }
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn, qh, state, ..
        } = &mut *inner;
        let shm = state
            .shm
            .as_ref()
            .ok_or_else(|| PlatformError::BackendUnavailable("missing wl_shm".into()))?;
        let buffer = rgba_to_shm_buffer(shm, qh, width, height, rgba8)?;
        if let Some(old) = state.custom_cursors.insert(
            shape,
            CustomCursor {
                buffer,
                width: width as i32,
                height: height as i32,
                hotspot: (hotspot.0.round() as i32, hotspot.1.round() as i32),
            },
        ) {
            old.buffer.destroy();
        }
        if state.cursor_shape == shape {
            state.apply_cursor();
        }
        let _ = conn.flush();
        Ok(())
    }

    pub(crate) fn clear_cursor(&self, shape: CursorShape) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        if let Some(old) = inner.state.custom_cursors.remove(&shape) {
            old.buffer.destroy();
        }
        if inner.state.cursor_shape == shape {
            inner.state.apply_cursor();
        }
        let _ = inner.conn.flush();
        Ok(())
    }

    pub(crate) fn set_default_icon(&self, width: u32, height: u32, rgba8: &[u8]) -> Result<()> {
        crate::headless::validate_image(width, height, rgba8)?;
        self.inner.borrow_mut().state.default_icon = Some((width, height, rgba8.to_vec()));
        for id in self.ids() {
            let _ = self.set_icon(id, width, height, rgba8);
        }
        Ok(())
    }

    pub(crate) fn set_icon(
        &self,
        id: WindowId,
        width: u32,
        height: u32,
        rgba8: &[u8],
    ) -> Result<()> {
        crate::headless::validate_image(width, height, rgba8)?;
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        if width == height
            && let (Some(icon_mgr), Some(shm), WindowRole::Toplevel { toplevel, .. }) = (
                &inner.state.toplevel_icon_manager,
                &inner.state.shm,
                &win.role,
            )
        {
            let buf = rgba_to_shm_buffer(shm, &inner.qh, width, height, rgba8)?;
            let icon = icon_mgr.create_icon(&inner.qh, ());
            icon.add_buffer(&buf, 1);
            icon_mgr.set_icon(toplevel, Some(&icon));
            icon.destroy();
            let _ = inner.conn.flush();
        }
        Ok(())
    }

    pub(crate) fn set_mouse_mode(&self, mode: MouseMode) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn, qh, state, ..
        } = &mut *inner;
        state.mouse_mode = mode;
        state.update_pointer_constraints(qh);
        let _ = conn.flush();
        Ok(())
    }

    pub(crate) fn mouse_mode(&self) -> MouseMode {
        self.inner.borrow().state.mouse_mode
    }

    pub(crate) fn warp(&self, id: WindowId, _x: f32, _y: f32) -> Result<()> {
        let inner = self.inner.borrow();
        if !inner.state.windows.contains_key(&id.0) {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        Ok(())
    }

    pub(crate) fn set_keep_on(&self, enabled: bool) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let Inner {
            conn,
            qh,
            state,
            keep_on_requested,
            ..
        } = &mut *inner;
        *keep_on_requested = enabled;
        if let Some(mgr) = &state.idle_inhibit_manager {
            if enabled {
                if state.idle_inhibitor.is_none()
                    && let Some(win) = state.windows.values().next()
                {
                    state.idle_inhibitor = Some(mgr.create_inhibitor(&win.surface, qh, ()));
                    let _ = conn.flush();
                }
            } else if let Some(inh) = state.idle_inhibitor.take() {
                inh.destroy();
                let _ = conn.flush();
            }
            return Ok(());
        }
        drop(inner);
        let _ = self.portal.keep_on(enabled);
        Ok(())
    }

    pub(crate) fn keep_on(&self) -> bool {
        self.inner.borrow().keep_on_requested || self.portal.kept_on()
    }

    pub(crate) fn displays(&self) -> Result<Vec<DisplayInfo>> {
        let inner = self.inner.borrow();
        if inner.state.outputs.is_empty() {
            return Ok(vec![DisplayInfo {
                id: DisplayId(0),
                is_primary: true,
                bounds: Rect::new(0.0, 0.0, 1920.0, 1080.0),
                usable_bounds: Rect::new(0.0, 0.0, 1920.0, 1080.0),
                dpi: 96,
                scale: 1.0,
                refresh_rate: 60.0,
            }]);
        }
        Ok(inner
            .state
            .outputs
            .iter()
            .enumerate()
            .map(|(i, o)| o.to_display_info(i as i32, i == 0))
            .collect())
    }

    pub(crate) fn current_display(&self, id: WindowId) -> Result<DisplayId> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        for (i, out) in inner.state.outputs.iter().enumerate() {
            if win.outputs.contains(&out.wl_output.id()) {
                return Ok(DisplayId(i as i32));
            }
        }
        Ok(DisplayId(0))
    }

    pub(crate) fn appearance(&self) -> Appearance {
        self.portal.appearance()
    }

    pub(crate) fn accent(&self) -> [f32; 4] {
        self.portal.accent()
    }

    pub(crate) fn preferences(&self) -> AccessibilityPreferences {
        self.portal.preferences()
    }

    pub(crate) fn open_url(&self, uri: &str) -> Result<()> {
        self.portal.open_uri(uri)
    }

    pub(crate) fn show_file_dialog(
        &self,
        window_id: WindowId,
        options: &FileDialogOptions,
    ) -> Result<u64> {
        let inner = self.inner.borrow();
        if !inner.state.windows.contains_key(&window_id.0) {
            return Err(PlatformError::InvalidWindow(window_id.0));
        }
        drop(inner);
        Ok(self.dialogs.show(
            window_id,
            options,
            crate::EventWaker::wayland(Arc::clone(&self.wake)),
        ))
    }

    pub(crate) fn cancel_file_dialog(&self, request_id: u64) {
        self.dialogs.cancel(request_id);
    }

    pub(crate) fn poll(&self) -> Vec<PlatformEvent> {
        let _ = self.wake.drain();
        let mut inner = self.inner.borrow_mut();
        pump_wayland_nonblocking(&mut inner);

        // VSync frame-callback pacing: wait only for live, unsuspended windows that have
        // an outstanding caller-submitted swap, capped at 100 ms fallback timeout.
        if inner.state.vsync_enabled && has_unsuspended_pending_frame(&inner.state) {
            let deadline = Instant::now() + VSYNC_FALLBACK_TIMEOUT;
            while has_unsuspended_pending_frame(&inner.state) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                wait_wayland_socket(&mut inner, remaining, None);
                pump_wayland_nonblocking(&mut inner);
            }
            for win in inner.state.windows.values_mut() {
                win.pending_frame_wait_gen = None;
            }
        } else {
            for win in inner.state.windows.values_mut() {
                if win.suspended {
                    win.pending_frame_wait_gen = None;
                }
            }
        }

        inner.state.process_repeats();
        let mut out = std::mem::take(&mut inner.state.events);
        drop(inner);
        out.extend(self.portal.take_events());
        out.extend(self.dialogs.take_events());
        out
    }

    pub(crate) fn wait(&self, timeout: Option<Duration>) -> Result<()> {
        if self.wake.is_pending() {
            return Ok(());
        }
        {
            let mut inner = self.inner.borrow_mut();
            pump_wayland_nonblocking(&mut inner);
            if !inner.state.events.is_empty() {
                return Ok(());
            }
            let effective_timeout = match (timeout, inner.state.next_repeat_timeout()) {
                (Some(t), Some(r)) => Some(t.min(r)),
                (Some(t), None) => Some(t),
                (None, Some(r)) => Some(r),
                (None, None) => None,
            };
            let wait_for = effective_timeout.unwrap_or(Duration::from_secs(3600));
            wait_wayland_socket(&mut inner, wait_for, Some(self.wake.raw_read_fd()));
            pump_wayland_nonblocking(&mut inner);
        }
        Ok(())
    }

    // ---- Wayland testing hooks ----

    pub(crate) fn test_dispatch_key_to_popup(
        &self,
        source_window_id: WindowId,
        keycode: u32,
        unicode: char,
    ) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        if !inner.state.windows.contains_key(&source_window_id.0) {
            return Err(PlatformError::InvalidWindow(source_window_id.0));
        }
        let target = inner.state.effective_keyboard_target(source_window_id);
        let ch = if unicode != '\0' { Some(unicode) } else { None };
        inner.state.push_event(PlatformEvent::Key {
            window_id: target,
            keycode,
            physical_keycode: keycode,
            unicode: ch,
            location: KeyLocation::Unspecified,
            pressed: true,
            echo: false,
            modifiers: Modifiers::empty(),
        });
        if let Some(c) = ch {
            inner.state.push_event(PlatformEvent::TextInput {
                window_id: target,
                text: c.to_string(),
            });
        }
        Ok(())
    }

    pub(crate) fn test_emulate_vsync_active(&self) -> bool {
        let inner = self.inner.borrow();
        inner.state.vsync_enabled && !inner.state.windows.is_empty()
    }

    pub(crate) fn test_dmabuf_active(&self) -> bool {
        let inner = self.inner.borrow();
        matches!(
            inner.state.dmabuf_mode,
            DmaBufMode::DirectYInvert | DmaBufMode::FlippedTopDown
        )
    }

    pub(crate) fn test_set_window_suspended(&self, id: WindowId, suspended: bool) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let win = inner
            .state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        win.suspended = suspended;
        Ok(())
    }

    pub(crate) fn test_completed_frame_gen(&self, id: WindowId) -> Result<u64> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        Ok(win.completed_frame_gen)
    }

    pub(crate) fn test_arm_frame_wait(&self, id: WindowId, target_gen: u64) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let win = inner
            .state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        win.pending_frame_wait_gen = Some(target_gen);
        Ok(())
    }

    pub(crate) fn test_deliver_frame_gen(&self, id: WindowId, frame_gen: u64) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        let win = inner
            .state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        win.completed_frame_gen = win.completed_frame_gen.max(frame_gen);
        if win
            .pending_frame_wait_gen
            .is_some_and(|target| win.completed_frame_gen >= target)
        {
            win.pending_frame_wait_gen = None;
        }
        Ok(())
    }

    pub(crate) fn test_is_frame_wait_pending(&self, id: WindowId) -> Result<bool> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        Ok(win
            .pending_frame_wait_gen
            .is_some_and(|target| win.completed_frame_gen < target))
    }

    pub(crate) fn test_decoration_state(
        &self,
        id: WindowId,
        inject_late_csd: bool,
    ) -> Result<WaylandDecorationState> {
        let inner = self.inner.borrow();
        let win = inner
            .state
            .windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        if inject_late_csd && win.ever_ready {
            eprintln!(
                "[gedk] simulated late CLIENT_SIDE decoration configure for window {}; keeping native xdg_toplevel intact",
                id.0
            );
        }
        Ok(WaylandDecorationState {
            ever_ready: win.ever_ready,
            ready: win.configured,
            has_xdg_toplevel: matches!(win.role, WindowRole::Toplevel { .. }),
            has_libdecor_frame: false,
            pending_libdecor_fallback: false,
            libdecor_context_loaded: false,
        })
    }

    pub(crate) fn test_simulate_dnd_drop(
        &self,
        id: WindowId,
        pointer_pos: (f32, f32),
        enter_pos: (f32, f32),
        motion_pos: Option<(f32, f32)>,
        paths: &[&str],
    ) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        if !inner.state.windows.contains_key(&id.0) {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        inner.state.pointer_pos = pointer_pos;
        inner.state.on_dnd_enter(id, enter_pos);
        if let Some(m) = motion_pos {
            inner.state.on_dnd_motion(m);
        }
        let path_bufs = paths.iter().map(PathBuf::from).collect();
        inner.state.on_dnd_drop_paths(path_bufs);
        Ok(())
    }
}

impl Drop for WaylandBackend {
    fn drop(&mut self) {
        self.wake.shutdown();
        let mut inner = self.inner.borrow_mut();
        let windows = std::mem::take(&mut inner.state.windows);
        for (_, win) in windows {
            win.destroy_protocol_objects(&mut inner.state.dmabuf_buffers);
        }
        for (_, cc) in inner.state.custom_cursors.drain() {
            cc.buffer.destroy();
        }
        if let Some(surf) = inner.state.cursor_surface.take() {
            surf.destroy();
        }
        if let Some(inh) = inner.state.idle_inhibitor.take() {
            inh.destroy();
        }
        if let Some(lock) = inner.state.locked_pointer.take() {
            lock.destroy();
        }
        if let Some(conf) = inner.state.confined_pointer.take() {
            conf.destroy();
        }
        if let Some(src) = inner.state.own_clipboard_source.take() {
            src.destroy();
        }
        if let Some(src) = inner.state.own_primary_source.take() {
            src.destroy();
        }
        let _ = inner.conn.flush();
    }
}

fn has_unsuspended_pending_frame(state: &AppState) -> bool {
    state.windows.values().any(|w| {
        !w.suspended
            && w.pending_frame_wait_gen
                .is_some_and(|target| w.completed_frame_gen < target)
    })
}

fn pump_wayland_nonblocking(inner: &mut Inner) {
    let _ = inner.conn.flush();
    let _ = inner.queue.dispatch_pending(&mut inner.state);
    if let Some(guard) = inner.queue.prepare_read() {
        let fd = guard.connection_fd().as_raw_fd();
        let mut pfd = PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        };
        if unsafe { poll(&mut pfd, 1, 0) } > 0 && (pfd.revents & POLLIN) != 0 {
            let _ = guard.read();
        } else {
            drop(guard);
        }
    }
    let _ = inner.queue.dispatch_pending(&mut inner.state);
}

fn wait_wayland_socket(inner: &mut Inner, timeout: Duration, wake_fd: Option<RawFd>) {
    let _ = inner.conn.flush();
    let _ = inner.queue.dispatch_pending(&mut inner.state);
    let Some(guard) = inner.queue.prepare_read() else {
        let _ = inner.queue.dispatch_pending(&mut inner.state);
        return;
    };
    let wl_fd = guard.connection_fd().as_raw_fd();
    let mut fds = [
        PollFd {
            fd: wl_fd,
            events: POLLIN,
            revents: 0,
        },
        PollFd {
            fd: wake_fd.unwrap_or(-1),
            events: POLLIN,
            revents: 0,
        },
    ];
    let nfds = if wake_fd.is_some() { 2 } else { 1 };
    let ms = timeout.as_millis().min(i32::MAX as u128) as c_int;
    let ret = unsafe { poll(fds.as_mut_ptr(), nfds, ms) };
    if ret > 0 && (fds[0].revents & POLLIN) != 0 {
        let _ = guard.read();
    } else {
        drop(guard);
    }
    let _ = inner.queue.dispatch_pending(&mut inner.state);
}

fn dmabuf_format_advertised(
    dmabuf_formats: &HashMap<u32, HashSet<u64>>,
    dma: &gl_linux::DmaBuf,
) -> bool {
    dmabuf_formats
        .get(&dma.fourcc)
        .is_some_and(|mods| mods.contains(&dma.modifier) || mods.contains(&DRM_FORMAT_MOD_INVALID))
}

fn create_dmabuf_wl_buffer(
    queue: &mut EventQueue<AppState>,
    qh: &QueueHandle<AppState>,
    state: &mut AppState,
    id: WindowId,
    active_slot: usize,
    dma: &gl_linux::DmaBuf,
    flags: zwp_linux_buffer_params_v1::Flags,
) -> Option<wl_buffer::WlBuffer> {
    if !dmabuf_format_advertised(&state.dmabuf_formats, dma) {
        return None;
    }
    let key = (dma.fourcc, dma.modifier, flags.bits());
    let probed = state.dmabuf_probe_results.get(&key).copied();
    if probed == Some(false) {
        return None;
    }
    let dmabuf_global = state.dmabuf.as_ref()?.clone();
    let params = dmabuf_global.create_params(qh, ());
    for (idx, plane) in dma.planes.iter().enumerate() {
        params.add(
            plane.fd.as_fd(),
            idx as u32,
            plane.offset,
            plane.stride,
            (dma.modifier >> 32) as u32,
            (dma.modifier & 0xffff_ffff) as u32,
        );
    }
    if probed == Some(true) {
        let buf = params.create_immed(
            dma.width as i32,
            dma.height as i32,
            dma.fourcc,
            flags,
            qh,
            BufferData::DmaBuf {
                window_id: id,
                slot: active_slot,
            },
        );
        params.destroy();
        Some(buf)
    } else {
        state.dmabuf_probe_outcome = None;
        params.create(dma.width as i32, dma.height as i32, dma.fourcc, flags);
        let _ = queue.roundtrip(state);
        let result = state.dmabuf_probe_outcome.take().flatten();
        state.dmabuf_probe_results.insert(key, result.is_some());
        if let Some(ref b) = result {
            state.dmabuf_buffers.insert(b.id(), (id, active_slot));
        }
        result
    }
}

fn present_window_locked(
    conn: &Connection,
    queue: &mut EventQueue<AppState>,
    qh: &QueueHandle<AppState>,
    state: &mut AppState,
    gl: &gl_linux::Context,
    id: WindowId,
    arm_vsync: bool,
) -> Result<()> {
    let dmabuf_supported = state.dmabuf.is_some();
    let (transparent, metrics, active_slot) = {
        let win = state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        let transparent = win.flags.contains(WindowFlags::TRANSPARENT);
        let metrics = win.metrics();
        let active_slot = win.ensure_slot_for_swap(gl, &mut state.dmabuf_buffers)?;
        (transparent, metrics, active_slot)
    };

    let (pw, ph) = metrics.physical_size;
    let (lw, lh) = metrics.logical_size;

    // Fast path: reuse this slot's cached DMA-BUF wl_buffer directly without
    // per-frame EGLImage / FD export churn.
    let cached_buf = {
        let win = state
            .windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))?;
        let slot = &mut win.slots[active_slot];
        if let Some(buf) = slot.wl_buffer.clone() {
            if slot.wl_buffer_flipped
                && let Some(pfb) = slot.present_fb.as_ref()
            {
                slot.fb
                    .blit_flip_y_to(pfb)
                    .map_err(|e| PlatformError::EglError(e.0))?;
            }
            slot.fb.finish().map_err(|e| PlatformError::EglError(e.0))?;
            slot.busy = true;
            Some(buf)
        } else {
            None
        }
    };

    let wl_buffer = if let Some(buf) = cached_buf {
        buf
    } else {
        let mut created: Option<(wl_buffer::WlBuffer, bool)> = None;

        if dmabuf_supported && state.dmabuf_mode != DmaBufMode::Unavailable {
            // 1. Try direct bottom-left DMA-BUF with Flags::YInvert unless already rejected.
            if matches!(
                state.dmabuf_mode,
                DmaBufMode::Unprobed | DmaBufMode::DirectYInvert
            ) {
                let dma_res = {
                    let win = state
                        .windows
                        .get(&id.0)
                        .ok_or(PlatformError::InvalidWindow(id.0))?;
                    win.slots[active_slot].fb.export_dmabuf()
                };
                match dma_res {
                    Ok(dma) => {
                        let flags = if dma.origin == Origin::BottomLeft {
                            zwp_linux_buffer_params_v1::Flags::YInvert
                        } else {
                            zwp_linux_buffer_params_v1::Flags::empty()
                        };
                        if let Some(buf) =
                            create_dmabuf_wl_buffer(queue, qh, state, id, active_slot, &dma, flags)
                        {
                            state.dmabuf_mode = DmaBufMode::DirectYInvert;
                            created = Some((buf, false));
                        } else if !dmabuf_format_advertised(&state.dmabuf_formats, &dma) {
                            // Format/modifier itself is unsupported regardless of YInvert.
                            state.dmabuf_mode = DmaBufMode::Unavailable;
                        }
                    }
                    Err(_) => {
                        state.dmabuf_mode = DmaBufMode::Unavailable;
                    }
                }
            }

            // 2. If Flags::YInvert was rejected (e.g. NVIDIA modifiers on wlroots/Hyprland),
            //    GPU-blit Y-flip into a per-slot presentation FBO and export upright with Flags::empty().
            if created.is_none() && state.dmabuf_mode != DmaBufMode::Unavailable {
                let flipped_dma = {
                    let win = state
                        .windows
                        .get_mut(&id.0)
                        .ok_or(PlatformError::InvalidWindow(id.0))?;
                    let slot = &mut win.slots[active_slot];
                    if slot.present_fb.as_ref().map(gl_linux::Framebuffer::size) != Some((pw, ph)) {
                        match gl_linux::Framebuffer::new(gl, pw, ph) {
                            Ok(pfb) => slot.present_fb = Some(pfb),
                            Err(_) => slot.present_fb = None,
                        }
                    }
                    if let Some(pfb) = slot.present_fb.as_ref() {
                        slot.fb
                            .blit_flip_y_to(pfb)
                            .and_then(|()| pfb.export_dmabuf())
                            .ok()
                    } else {
                        None
                    }
                };

                if let Some(dma) = flipped_dma
                    && let Some(buf) = create_dmabuf_wl_buffer(
                        queue,
                        qh,
                        state,
                        id,
                        active_slot,
                        &dma,
                        zwp_linux_buffer_params_v1::Flags::empty(),
                    )
                {
                    state.dmabuf_mode = DmaBufMode::FlippedTopDown;
                    created = Some((buf, true));
                } else {
                    state.dmabuf_mode = DmaBufMode::Unavailable;
                    if let Some(win) = state.windows.get_mut(&id.0)
                        && let Some(slot) = win.slots.get_mut(active_slot)
                    {
                        slot.present_fb = None;
                    }
                }
            }
        }

        if let Some((buf, flipped)) = created {
            if let Some(win) = state.windows.get_mut(&id.0)
                && let Some(slot) = win.slots.get_mut(active_slot)
            {
                slot.busy = true;
                slot.wl_buffer_flipped = flipped;
                if let Some(old) = slot.wl_buffer.replace(buf.clone()) {
                    state.dmabuf_buffers.remove(&old.id());
                    old.destroy();
                }
            }
            buf
        } else {
            // DMA-BUF unsupported or rejected in both orientations; fall back directly to wl_shm
            // without any wasted export_dmabuf() call on subsequent frames.
            let shm_buf = {
                let win = state
                    .windows
                    .get(&id.0)
                    .ok_or(PlatformError::InvalidWindow(id.0))?;
                win.slots[active_slot]
                    .fb
                    .export_shm()
                    .map_err(|e| PlatformError::EglError(e.0))?
            };
            shm_to_wl_buffer(state, qh, shm_buf, transparent)?
        }
    };

    let vsync_enabled = state.vsync_enabled;
    let compositor = state.compositor.as_ref();
    let win = state
        .windows
        .get_mut(&id.0)
        .ok_or(PlatformError::InvalidWindow(id.0))?;

    if let Some(vp) = &win.viewport {
        vp.set_destination(lw as i32, lh as i32);
    } else {
        win.surface
            .set_buffer_scale(metrics.scale_factor.round().max(1.0) as i32);
    }
    if !transparent && let Some(comp) = compositor {
        let region = comp.create_region(qh, ());
        region.add(0, 0, lw as i32, lh as i32);
        win.surface.set_opaque_region(Some(&region));
        region.destroy();
    }
    win.surface.attach(Some(&wl_buffer), 0, 0);
    if win.surface.version() >= 4 {
        win.surface.damage_buffer(0, 0, pw as i32, ph as i32);
    } else {
        win.surface.damage(0, 0, lw as i32, lh as i32);
    }
    if arm_vsync && vsync_enabled && !win.suspended {
        win.next_frame_gen += 1;
        let generation = win.next_frame_gen;
        let _cb = win.surface.frame(
            qh,
            FrameCallbackData {
                window_id: id,
                generation,
            },
        );
        win.pending_frame_wait_gen = Some(generation);
    }
    win.surface.commit();
    let _ = conn.flush();
    Ok(())
}

fn shm_to_wl_buffer(
    state: &AppState,
    qh: &QueueHandle<AppState>,
    shm_buf: gl_linux::Shm,
    transparent: bool,
) -> Result<wl_buffer::WlBuffer> {
    let shm_global = state
        .shm
        .as_ref()
        .ok_or_else(|| PlatformError::BackendUnavailable("missing wl_shm".into()))?;
    let format = if transparent {
        wl_shm::Format::Argb8888
    } else {
        wl_shm::Format::Xrgb8888
    };
    let pool = shm_global.create_pool(shm_buf.fd.as_fd(), shm_buf.len as i32, qh, ());
    let buf = pool.create_buffer(
        0,
        shm_buf.width as i32,
        shm_buf.height as i32,
        shm_buf.stride as i32,
        format,
        qh,
        BufferData::Shm,
    );
    pool.destroy();
    Ok(buf)
}
