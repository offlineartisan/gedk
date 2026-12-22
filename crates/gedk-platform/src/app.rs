use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use crate::accessibility::AccessibilityTree;
#[cfg(feature = "accessibility")]
use crate::accessibility::ConsumerTrees;
use crate::error::{PlatformError, Result};
use crate::testing::Testing;
use crate::text::{TextEngine, TextEngineState};
#[cfg(any(target_os = "android", target_os = "ios"))]
use crate::types::AppLifecycleState;
#[cfg(target_os = "ios")]
use crate::types::TouchPhase;
use crate::types::{
    AccessibilityMode, AccessibilityPreferences, Appearance, Backend, CursorShape, DisplayId,
    DisplayInfo, Event, FileDialogOptions, ForeignParent, MouseMode, PlatformConfig, PlatformEvent,
    PrimaryWindowMode, Rect, SoftKeyboardConfig, WindowConfig, WindowFlags, WindowId, WindowInsets,
    WindowMetrics, WindowMode, WindowResizeEdge,
};

const STATE_UNINITIALIZED: u8 = 0;
const STATE_INITIALIZING: u8 = 1;
const STATE_INITIALIZED: u8 = 2;
const STATE_SHUT_DOWN: u8 = 3;

static LIFECYCLE_STATE: AtomicU8 = AtomicU8::new(STATE_UNINITIALIZED);

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn env_non_empty(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|v| !v.is_empty())
}

fn validate_backend_pre_bootstrap(backend: Backend) -> std::result::Result<(), String> {
    if backend == Backend::Headless {
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        match backend {
            Backend::FreeBsd => Err("Backend::FreeBsd is only available on FreeBSD".to_string()),
            Backend::MacOS => Err("Backend::MacOS is only available on macOS".to_string()),
            Backend::Windows => Err("Backend::Windows is only available on Windows".to_string()),
            Backend::Android => Err("Backend::Android is only available on Android".to_string()),
            Backend::Ios => Err("Backend::Ios is only available on iOS".to_string()),
            Backend::Wayland if !cfg!(feature = "wayland") => {
                Err("Wayland support is disabled".into())
            }
            Backend::X11 if !cfg!(feature = "x11") => Err("X11 support is disabled".into()),
            Backend::Auto
                if !(cfg!(feature = "wayland") && env_non_empty("WAYLAND_DISPLAY")
                    || cfg!(feature = "x11") && env_non_empty("DISPLAY")) =>
            {
                Err("no enabled display backend has a display environment".into())
            }
            Backend::Wayland if !env_non_empty("WAYLAND_DISPLAY") => {
                Err("WAYLAND_DISPLAY is not set".to_string())
            }
            Backend::X11 if !env_non_empty("DISPLAY") => Err("DISPLAY is not set".to_string()),
            Backend::Auto | Backend::Wayland | Backend::X11 | Backend::Headless => Ok(()),
        }
    }

    #[cfg(target_os = "freebsd")]
    {
        match backend {
            Backend::MacOS => Err("Backend::MacOS is only available on macOS".to_string()),
            Backend::Windows => Err("Backend::Windows is only available on Windows".to_string()),
            Backend::Android => Err("Backend::Android is only available on Android".to_string()),
            Backend::Ios => Err("Backend::Ios is only available on iOS".to_string()),
            Backend::Wayland if !cfg!(feature = "wayland") => {
                Err("Wayland support is disabled".into())
            }
            Backend::X11 if !cfg!(feature = "x11") => Err("X11 support is disabled".into()),
            Backend::Wayland if !env_non_empty("WAYLAND_DISPLAY") => {
                Err("WAYLAND_DISPLAY is not set".to_string())
            }
            Backend::X11 if !env_non_empty("DISPLAY") => Err("DISPLAY is not set".to_string()),
            Backend::FreeBsd if !crate::freebsd_backend::has_display_device() => {
                Err("no FreeBSD VT framebuffer device found".to_string())
            }
            Backend::Auto
                if !(cfg!(feature = "wayland") && env_non_empty("WAYLAND_DISPLAY")
                    || cfg!(feature = "x11") && env_non_empty("DISPLAY")
                    || crate::freebsd_backend::has_display_device()) =>
            {
                Err(
                    "no enabled display backend has a display environment or framebuffer device"
                        .into(),
                )
            }
            Backend::Auto
            | Backend::Wayland
            | Backend::X11
            | Backend::FreeBsd
            | Backend::Headless => Ok(()),
        }
    }

    #[cfg(target_os = "macos")]
    {
        match backend {
            Backend::Wayland => {
                Err("Backend::Wayland is only available on Linux and FreeBSD".to_string())
            }
            Backend::X11 => Err("Backend::X11 is only available on Linux and FreeBSD".to_string()),
            Backend::FreeBsd => Err("Backend::FreeBsd is only available on FreeBSD".to_string()),
            Backend::Windows => Err("Backend::Windows is only available on Windows".to_string()),
            Backend::Android => Err("Backend::Android is only available on Android".to_string()),
            Backend::Ios => Err("Backend::Ios is only available on iOS".to_string()),
            Backend::Auto | Backend::MacOS | Backend::Headless => Ok(()),
        }
    }

    #[cfg(target_os = "windows")]
    {
        match backend {
            Backend::Wayland => {
                Err("Backend::Wayland is only available on Linux and FreeBSD".to_string())
            }
            Backend::X11 => Err("Backend::X11 is only available on Linux and FreeBSD".to_string()),
            Backend::FreeBsd => Err("Backend::FreeBsd is only available on FreeBSD".to_string()),
            Backend::MacOS => Err("Backend::MacOS is only available on macOS".to_string()),
            Backend::Android => Err("Backend::Android is only available on Android".to_string()),
            Backend::Ios => Err("Backend::Ios is only available on iOS".to_string()),
            Backend::Auto | Backend::Windows | Backend::Headless => Ok(()),
        }
    }

    #[cfg(target_os = "android")]
    {
        match backend {
            Backend::Wayland => {
                Err("Backend::Wayland is only available on Linux and FreeBSD".to_string())
            }
            Backend::X11 => Err("Backend::X11 is only available on Linux and FreeBSD".to_string()),
            Backend::FreeBsd => Err("Backend::FreeBsd is only available on FreeBSD".to_string()),
            Backend::MacOS => Err("Backend::MacOS is only available on macOS".to_string()),
            Backend::Windows => Err("Backend::Windows is only available on Windows".to_string()),
            Backend::Ios => Err("Backend::Ios is only available on iOS".to_string()),
            Backend::Auto | Backend::Android | Backend::Headless => Ok(()),
        }
    }

    #[cfg(target_os = "ios")]
    {
        match backend {
            Backend::Wayland => {
                Err("Backend::Wayland is only available on Linux and FreeBSD".to_string())
            }
            Backend::X11 => Err("Backend::X11 is only available on Linux and FreeBSD".to_string()),
            Backend::FreeBsd => Err("Backend::FreeBsd is only available on FreeBSD".to_string()),
            Backend::MacOS => Err("Backend::MacOS is only available on macOS".to_string()),
            Backend::Windows => Err("Backend::Windows is only available on Windows".to_string()),
            Backend::Android => Err("Backend::Android is only available on Android".to_string()),
            Backend::Auto | Backend::Ios | Backend::Headless => Ok(()),
        }
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        Err(format!("{backend:?} is not supported on this OS"))
    }
}

/// Safe handle for querying and mutating a window owned by [`PlatformApp`].
#[derive(Debug, Copy, Clone)]
pub struct Window<'a> {
    app: &'a PlatformApp,
    id: WindowId,
}

impl<'a> Window<'a> {
    pub fn id(&self) -> WindowId {
        self.id
    }

    pub fn set_title(&self, title: &str) -> Result<()> {
        self.app.set_window_title(self.id, title)
    }

    pub fn set_size(&self, width: u32, height: u32) -> Result<()> {
        self.app.set_window_size(self.id, width, height)
    }

    pub fn metrics(&self) -> Result<WindowMetrics> {
        self.app.window_metrics(self.id)
    }

    pub fn physical_size(&self) -> Result<(u32, u32)> {
        self.app.physical_size(self.id)
    }

    pub fn logical_size(&self) -> Result<(u32, u32)> {
        self.app.logical_size(self.id)
    }

    pub fn scale_factor(&self) -> Result<f32> {
        self.app.scale_factor(self.id)
    }

    pub fn make_current(&self) -> Result<()> {
        self.app.make_current(self.id)
    }

    pub fn swap_buffers(&self) -> Result<()> {
        self.app.swap_buffers(self.id)
    }

    /// Configures the requested VSync policy. See [`PlatformApp::set_vsync`] for backend semantics.
    pub fn set_vsync(&self, enabled: bool) -> Result<()> {
        self.app.set_vsync(self.id, enabled)
    }

    /// Returns the requested VSync policy. See [`PlatformApp::vsync`] for backend semantics.
    pub fn vsync(&self) -> Result<bool> {
        self.app.vsync(self.id)
    }

    pub fn set_ime_active(&self, active: bool) -> Result<()> {
        self.app.set_ime_active(self.id, active)
    }

    pub fn set_ime_rect(&self, logical_rect: Rect) -> Result<()> {
        self.app.set_ime_rect(self.id, logical_rect)
    }

    pub fn position(&self) -> Result<(i32, i32)> {
        self.app.window_position(self.id)
    }

    pub fn set_position(&self, x: i32, y: i32) -> Result<()> {
        self.app.set_window_position(self.id, x, y)
    }

    pub fn set_min_size(&self, width: u32, height: u32) -> Result<()> {
        self.app.set_window_min_size(self.id, width, height)
    }

    pub fn min_size(&self) -> Result<(u32, u32)> {
        self.app.window_min_size(self.id)
    }

    pub fn set_max_size(&self, width: u32, height: u32) -> Result<()> {
        self.app.set_window_max_size(self.id, width, height)
    }

    pub fn max_size(&self) -> Result<(u32, u32)> {
        self.app.window_max_size(self.id)
    }

    pub fn mode(&self) -> Result<WindowMode> {
        self.app.window_mode(self.id)
    }

    pub fn set_mode(&self, mode: WindowMode) -> Result<()> {
        self.app.set_window_mode(self.id, mode)
    }

    pub fn set_flag(&self, flag: WindowFlags, enabled: bool) -> Result<()> {
        self.app.set_window_flag(self.id, flag, enabled)
    }

    pub fn flag(&self, flag: WindowFlags) -> Result<bool> {
        self.app.window_flag(self.id, flag)
    }

    pub fn set_decorated(&self, decorated: bool) -> Result<()> {
        self.app.set_window_decorated(self.id, decorated)
    }

    pub fn is_decorated(&self) -> Result<bool> {
        self.app.window_is_decorated(self.id)
    }

    pub fn activate(&self) -> Result<()> {
        self.app.activate_window(self.id)
    }

    pub fn is_focused(&self) -> Result<bool> {
        self.app.is_window_focused(self.id)
    }

    pub fn request_attention(&self) -> Result<()> {
        self.app.request_window_attention(self.id)
    }

    pub fn start_drag(&self) -> Result<()> {
        self.app.start_window_drag(self.id)
    }

    pub fn start_resize(&self, edge: WindowResizeEdge) -> Result<()> {
        self.app.start_window_resize(self.id, edge)
    }

    pub fn current_display(&self) -> Result<DisplayId> {
        self.app.window_current_display(self.id)
    }

    /// Sets the window icon from raw RGBA8 pixels (`rgba8.len() == width * height * 4`).
    pub fn set_icon(&self, width: u32, height: u32, rgba8: &[u8]) -> Result<()> {
        self.app.set_window_icon(self.id, width, height, rgba8)
    }
}

enum EventWakerInner {
    Headless(Arc<crate::headless::WakeChannel>),
    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
    Wayland(Arc<crate::wayland_backend::Wake>),
    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
    X11(Arc<crate::x11_backend::Wake>),
    #[cfg(target_os = "freebsd")]
    FreeBsd(Arc<crate::freebsd_backend::Wake>),
    #[cfg(target_os = "windows")]
    Windows(Arc<crate::windows_backend::Wake>),
    #[cfg(target_os = "macos")]
    MacOS(Arc<crate::macos_backend::Wake>),
    #[cfg(target_os = "android")]
    Android(Arc<crate::android_backend::Wake>),
    #[cfg(target_os = "ios")]
    Ios(Arc<crate::ios_backend::Wake>),
}

/// Thread-safe handle that wakes a thread blocked in [`PlatformApp::wait_events`].
///
/// Cloning is cheap (`Arc`), and calling [`Self::wake`] after [`PlatformApp`] has dropped
/// is a safe no-op.
#[derive(Clone)]
pub struct EventWaker {
    inner: Arc<EventWakerInner>,
}

impl std::fmt::Debug for EventWaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventWaker").finish_non_exhaustive()
    }
}

impl EventWaker {
    pub(crate) fn headless(wake: Arc<crate::headless::WakeChannel>) -> Self {
        Self {
            inner: Arc::new(EventWakerInner::Headless(wake)),
        }
    }

    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
    pub(crate) fn wayland(wake: Arc<crate::wayland_backend::Wake>) -> Self {
        Self {
            inner: Arc::new(EventWakerInner::Wayland(wake)),
        }
    }

    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
    pub(crate) fn x11(wake: Arc<crate::x11_backend::Wake>) -> Self {
        Self {
            inner: Arc::new(EventWakerInner::X11(wake)),
        }
    }

    #[cfg(target_os = "freebsd")]
    pub(crate) fn freebsd(wake: Arc<crate::freebsd_backend::Wake>) -> Self {
        Self {
            inner: Arc::new(EventWakerInner::FreeBsd(wake)),
        }
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn windows(wake: Arc<crate::windows_backend::Wake>) -> Self {
        Self {
            inner: Arc::new(EventWakerInner::Windows(wake)),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn macos(wake: Arc<crate::macos_backend::Wake>) -> Self {
        Self {
            inner: Arc::new(EventWakerInner::MacOS(wake)),
        }
    }

    #[cfg(target_os = "android")]
    pub(crate) fn android(wake: Arc<crate::android_backend::Wake>) -> Self {
        Self {
            inner: Arc::new(EventWakerInner::Android(wake)),
        }
    }

    #[cfg(target_os = "ios")]
    pub(crate) fn ios(wake: Arc<crate::ios_backend::Wake>) -> Self {
        Self {
            inner: Arc::new(EventWakerInner::Ios(wake)),
        }
    }

    /// Wakes the UI thread if blocked in [`PlatformApp::wait_events`], or latches a wake so the
    /// next [`PlatformApp::wait_events`] returns immediately.
    pub fn wake(&self) {
        match &*self.inner {
            EventWakerInner::Headless(wake) => wake.wake(),
            #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
            EventWakerInner::Wayland(wake) => wake.wake(),
            #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
            EventWakerInner::X11(wake) => wake.wake(),
            #[cfg(target_os = "freebsd")]
            EventWakerInner::FreeBsd(wake) => wake.wake(),
            #[cfg(target_os = "windows")]
            EventWakerInner::Windows(wake) => wake.wake(),
            #[cfg(target_os = "macos")]
            EventWakerInner::MacOS(wake) => wake.wake(),
            #[cfg(target_os = "android")]
            EventWakerInner::Android(wake) => wake.wake(),
            #[cfg(target_os = "ios")]
            EventWakerInner::Ios(wake) => wake.wake(),
        }
    }
}

/// Shared live/shut-down handle state between [`PlatformApp`] and independently owned handles
/// such as [`crate::Renderer2D`].
pub(crate) struct AppHandleState {
    pub(crate) active_backend: Backend,
    pub(crate) alive: bool,
    #[cfg(target_os = "windows")]
    pub(crate) windows_backend: Option<std::rc::Weak<crate::windows_backend::WindowsBackend>>,
    #[cfg(target_os = "macos")]
    pub(crate) macos_backend: Option<std::rc::Weak<crate::macos_backend::MacOSBackend>>,
    #[cfg(target_os = "android")]
    pub(crate) android_backend: Option<std::rc::Weak<crate::android_backend::AndroidBackend>>,
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
impl AppHandleState {
    pub(crate) fn make_any_current(&self) -> bool {
        if !self.alive || self.active_backend == Backend::Headless {
            return false;
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows_backend {
            return windows
                .upgrade()
                .is_some_and(|windows| windows.make_any_current().is_ok());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos_backend {
            return macos
                .upgrade()
                .is_some_and(|macos| macos.make_any_current().is_ok());
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android_backend {
            return android
                .upgrade()
                .is_some_and(|android| android.make_any_current().is_ok());
        }
        false
    }
}

/// Process-global owner of the pure-Rust display backend, text engine, and accessibility bridges.
///
/// `PlatformApp` is `!Send` and `!Sync` (pinned to the main UI thread) and enforces a
/// single-instance lifecycle per process via an atomic state machine.
pub struct PlatformApp {
    pub(crate) headless: Option<RefCell<crate::headless::Headless>>,
    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
    pub(crate) wayland: Option<Rc<crate::wayland_backend::WaylandBackend>>,
    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
    pub(crate) x11: Option<Rc<crate::x11_backend::X11Backend>>,
    #[cfg(target_os = "freebsd")]
    pub(crate) freebsd: Option<Rc<crate::freebsd_backend::FreeBsdBackend>>,
    #[cfg(target_os = "windows")]
    pub(crate) windows: Option<Rc<crate::windows_backend::WindowsBackend>>,
    #[cfg(target_os = "macos")]
    pub(crate) macos: Option<Rc<crate::macos_backend::MacOSBackend>>,
    #[cfg(target_os = "android")]
    pub(crate) android: Option<Rc<crate::android_backend::AndroidBackend>>,
    #[cfg(target_os = "ios")]
    pub(crate) ios: Option<Rc<crate::ios_backend::IosBackend>>,
    #[cfg(all(
        feature = "accessibility",
        any(target_os = "linux", target_os = "freebsd")
    ))]
    atspi_status: Option<crate::linux_desktop::StatusMonitor>,
    #[cfg(feature = "accessibility")]
    pub(crate) rust_accessibility: Rc<RefCell<crate::rust_accessibility::Bridge>>,
    #[cfg(feature = "accessibility")]
    native_adapters: Box<crate::native_accessibility::NativeAdapters>,
    active_backend: Backend,
    accessibility_mode: AccessibilityMode,
    primary_window_mode: PrimaryWindowMode,
    host_pumped: bool,
    app_id: String,
    handle_state: Rc<RefCell<AppHandleState>>,
    text_state: Rc<RefCell<TextEngineState>>,
    /// Last title set on each live window, so the UI layer can name the window's
    /// accessibility root after it.
    window_titles: RefCell<HashMap<WindowId, String>>,
    #[cfg(feature = "accessibility")]
    consumer_trees: Rc<RefCell<ConsumerTrees>>,
    // `!Send` + `!Sync` marker.
    _not_send_sync: PhantomData<*mut ()>,
}

impl PlatformApp {
    /// Initializes the pure-Rust platform display backend, text engine, and accessibility bridge.
    ///
    /// Enforces the single-instance process invariant:
    /// - Returns `Err(PlatformError::AlreadyInitialized)` if already initializing or initialized.
    /// - Returns `Err(PlatformError::AlreadyShutDown)` if previously shut down in this process.
    /// - Pre-bootstrap validation errors (e.g., `Backend::Wayland` without `WAYLAND_DISPLAY`, or
    ///   `AccessibilityMode::Always` when compiled without the `accessibility` feature)
    ///   transition back to `UNINITIALIZED` so a configuration error does not brick the process.
    pub fn new(config: PlatformConfig) -> Result<Self> {
        loop {
            match LIFECYCLE_STATE.compare_exchange(
                STATE_UNINITIALIZED,
                STATE_INITIALIZING,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(STATE_INITIALIZING) | Err(STATE_INITIALIZED) => {
                    return Err(PlatformError::AlreadyInitialized);
                }
                Err(STATE_SHUT_DOWN) => {
                    return Err(PlatformError::AlreadyShutDown);
                }
                Err(_) => continue,
            }
        }

        // Pre-bootstrap environment & feature validation: failure restores UNINITIALIZED.
        if let Err(error) = crate::implementation::validate_environment() {
            LIFECYCLE_STATE.store(STATE_UNINITIALIZED, Ordering::Release);
            return Err(error);
        }
        if !cfg!(feature = "accessibility")
            && config.accessibility_mode == AccessibilityMode::Always
        {
            LIFECYCLE_STATE.store(STATE_UNINITIALIZED, Ordering::Release);
            return Err(PlatformError::AccessibilityUnavailable);
        }
        if let Err(reason) = validate_backend_pre_bootstrap(config.backend) {
            LIFECYCLE_STATE.store(STATE_UNINITIALIZED, Ordering::Release);
            return Err(PlatformError::BackendUnavailable(reason));
        }

        let app_id_str = config
            .app_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("gedk-platform");

        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let mut headless = None;
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        let mut wayland = None;
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        let mut x11 = None;
        #[cfg(target_os = "freebsd")]
        let mut freebsd = None;
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let active_backend = {
            let mut initialize = || -> Result<Backend> {
                if config.backend == Backend::Headless {
                    headless = Some(RefCell::new(crate::headless::Headless::new(
                        &config, app_id_str,
                    )));
                    return Ok(Backend::Headless);
                }
                #[allow(unused_mut)]
                let mut last_error = PlatformError::BackendUnavailable(
                    "no enabled display backend is available".into(),
                );
                #[cfg(feature = "wayland")]
                if config.backend == Backend::Wayland
                    || (config.backend == Backend::Auto && env_non_empty("WAYLAND_DISPLAY"))
                {
                    match crate::wayland_backend::WaylandBackend::new(&config, app_id_str) {
                        Ok(backend) => {
                            wayland = Some(backend);
                            return Ok(Backend::Wayland);
                        }
                        Err(error) => last_error = error,
                    }
                }
                #[cfg(feature = "x11")]
                if config.backend == Backend::X11
                    || (config.backend == Backend::Auto && env_non_empty("DISPLAY"))
                {
                    match crate::x11_backend::X11Backend::new(&config, app_id_str) {
                        Ok(backend) => {
                            x11 = Some(backend);
                            return Ok(Backend::X11);
                        }
                        Err(error) => last_error = error,
                    }
                }
                #[cfg(target_os = "freebsd")]
                if config.backend == Backend::FreeBsd || config.backend == Backend::Auto {
                    match crate::freebsd_backend::FreeBsdBackend::new(&config, app_id_str) {
                        Ok(backend) => {
                            freebsd = Some(backend);
                            return Ok(Backend::FreeBsd);
                        }
                        Err(error) => last_error = error,
                    }
                }
                Err(last_error)
            };
            match initialize() {
                Ok(backend) => backend,
                Err(error) => {
                    LIFECYCLE_STATE.store(STATE_SHUT_DOWN, Ordering::Release);
                    return Err(error);
                }
            }
        };

        #[cfg(target_os = "windows")]
        let (headless, windows, active_backend) = match config.backend {
            Backend::Headless => (
                Some(RefCell::new(crate::headless::Headless::new(
                    &config, app_id_str,
                ))),
                None,
                Backend::Headless,
            ),
            Backend::Auto | Backend::Windows => {
                match crate::windows_backend::WindowsBackend::new(&config) {
                    Ok(win) => (None, Some(win), Backend::Windows),
                    Err(error) => {
                        LIFECYCLE_STATE.store(STATE_SHUT_DOWN, Ordering::Release);
                        return Err(error);
                    }
                }
            }
            Backend::Wayland
            | Backend::X11
            | Backend::FreeBsd
            | Backend::MacOS
            | Backend::Android
            | Backend::Ios => {
                unreachable!("validated pre-bootstrap")
            }
        };

        #[cfg(target_os = "macos")]
        let (headless, macos, active_backend) = match config.backend {
            Backend::Headless => (
                Some(RefCell::new(crate::headless::Headless::new(
                    &config, app_id_str,
                ))),
                None,
                Backend::Headless,
            ),
            Backend::Auto | Backend::MacOS => {
                match crate::macos_backend::MacOSBackend::new(&config, app_id_str) {
                    Ok(mac) => (None, Some(mac), Backend::MacOS),
                    Err(error) => {
                        LIFECYCLE_STATE.store(STATE_SHUT_DOWN, Ordering::Release);
                        return Err(error);
                    }
                }
            }
            Backend::Wayland
            | Backend::X11
            | Backend::FreeBsd
            | Backend::Windows
            | Backend::Android
            | Backend::Ios => {
                unreachable!("validated pre-bootstrap")
            }
        };

        #[cfg(target_os = "android")]
        let (headless, android, active_backend) = match config.backend {
            Backend::Headless => (
                Some(RefCell::new(crate::headless::Headless::new(
                    &config, app_id_str,
                ))),
                None,
                Backend::Headless,
            ),
            Backend::Auto | Backend::Android => {
                match crate::android_backend::AndroidBackend::new(&config) {
                    Ok(and) => (None, Some(and), Backend::Android),
                    Err(error) => {
                        LIFECYCLE_STATE.store(STATE_SHUT_DOWN, Ordering::Release);
                        return Err(error);
                    }
                }
            }
            Backend::Wayland
            | Backend::X11
            | Backend::FreeBsd
            | Backend::Windows
            | Backend::MacOS
            | Backend::Ios => {
                unreachable!("validated pre-bootstrap")
            }
        };

        #[cfg(target_os = "ios")]
        let (headless, ios, active_backend) = match config.backend {
            Backend::Headless => (
                Some(RefCell::new(crate::headless::Headless::new(
                    &config, app_id_str,
                ))),
                None,
                Backend::Headless,
            ),
            Backend::Auto | Backend::Ios => match crate::ios_backend::IosBackend::new(&config) {
                Ok(ios_b) => (None, Some(ios_b), Backend::Ios),
                Err(error) => {
                    LIFECYCLE_STATE.store(STATE_SHUT_DOWN, Ordering::Release);
                    return Err(error);
                }
            },
            Backend::Wayland
            | Backend::X11
            | Backend::FreeBsd
            | Backend::Windows
            | Backend::MacOS
            | Backend::Android => {
                unreachable!("validated pre-bootstrap")
            }
        };

        #[cfg(not(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "windows",
            target_os = "macos",
            target_os = "android",
            target_os = "ios"
        )))]
        let (headless, active_backend) = (
            Some(RefCell::new(crate::headless::Headless::new(
                &config, app_id_str,
            ))),
            Backend::Headless,
        );

        LIFECYCLE_STATE.store(STATE_INITIALIZED, Ordering::Release);

        #[cfg(feature = "accessibility")]
        let rust_accessibility = Rc::new(RefCell::new(crate::rust_accessibility::Bridge::new()));
        #[cfg(feature = "accessibility")]
        let native_a11y_enabled = {
            let base = config.accessibility_mode != AccessibilityMode::Disabled
                && active_backend != Backend::Headless;
            #[cfg(target_os = "freebsd")]
            {
                base && (active_backend != Backend::FreeBsd
                    || env_non_empty("DBUS_SESSION_BUS_ADDRESS"))
            }
            #[cfg(not(target_os = "freebsd"))]
            {
                base
            }
        };
        #[cfg(feature = "accessibility")]
        let native_adapters = Box::new(crate::native_accessibility::NativeAdapters::new(
            native_a11y_enabled,
            Some(Rc::clone(&rust_accessibility)),
        ));

        let handle_state = Rc::new(RefCell::new(AppHandleState {
            active_backend,
            alive: true,
            #[cfg(target_os = "windows")]
            windows_backend: windows.as_ref().map(Rc::downgrade),
            #[cfg(target_os = "macos")]
            macos_backend: macos.as_ref().map(Rc::downgrade),
            #[cfg(target_os = "android")]
            android_backend: android.as_ref().map(Rc::downgrade),
        }));

        #[cfg_attr(
            not(all(
                any(target_os = "linux", target_os = "freebsd"),
                feature = "accessibility"
            )),
            allow(unused_mut)
        )]
        let mut app = Self {
            headless,
            #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
            wayland,
            #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
            x11,
            #[cfg(target_os = "freebsd")]
            freebsd,
            #[cfg(target_os = "windows")]
            windows,
            #[cfg(target_os = "macos")]
            macos,
            #[cfg(target_os = "android")]
            android,
            #[cfg(target_os = "ios")]
            ios,
            #[cfg(all(
                feature = "accessibility",
                any(target_os = "linux", target_os = "freebsd")
            ))]
            atspi_status: None,
            #[cfg(feature = "accessibility")]
            rust_accessibility,
            #[cfg(feature = "accessibility")]
            native_adapters,
            active_backend,
            accessibility_mode: config.accessibility_mode,
            primary_window_mode: config.primary_window_mode,
            host_pumped: config.host_pumped,
            app_id: app_id_str.to_string(),
            handle_state,
            text_state: Rc::new(RefCell::new(TextEngineState::new())),
            window_titles: RefCell::new(HashMap::from([(WindowId::PRIMARY, config.title)])),
            #[cfg(feature = "accessibility")]
            consumer_trees: Rc::new(RefCell::new(ConsumerTrees::new())),
            _not_send_sync: PhantomData,
        };

        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &app.wayland {
            for id in wayland.ids() {
                app.register_wayland_window(id)?;
            }
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &app.x11 {
            for id in x11.ids() {
                app.register_x11_window(id)?;
            }
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &app.freebsd {
            for id in freebsd.ids() {
                app.register_freebsd_window(id)?;
            }
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &app.windows {
            for id in windows.ids() {
                app.register_windows_window(id)?;
                windows.show(id)?;
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &app.macos {
            for id in macos.ids() {
                app.register_macos_window(id)?;
                macos.show(id)?;
            }
        }
        #[cfg(target_os = "android")]
        if app.android.is_some() {
            app.register_android_window(WindowId::PRIMARY)?;
        }
        #[cfg(target_os = "ios")]
        if app.ios.is_some() {
            app.register_ios_window(WindowId::PRIMARY)?;
        }
        #[cfg(feature = "accessibility")]
        if config.primary_window_mode != PrimaryWindowMode::Hidden {
            app.rust_accessibility
                .borrow_mut()
                .create(WindowId::PRIMARY);
        }
        #[cfg(all(
            feature = "accessibility",
            any(target_os = "linux", target_os = "freebsd")
        ))]
        if app.is_accessibility_supported() && native_a11y_enabled {
            app.atspi_status = Some(crate::linux_desktop::StatusMonitor::new(app.waker()?));
        }
        #[cfg(feature = "accessibility")]
        app.native_adapters.set_waker(app.waker()?);

        Ok(app)
    }

    pub(crate) fn flush_native_accessibility(&self) {
        #[cfg(feature = "accessibility")]
        for id in self.native_adapters.window_ids() {
            let Some(state) = self.native_adapters.callback_state(id) else {
                continue;
            };
            if let Ok(mut tree) = self.a11y_window(id) {
                if state.activated.load(Ordering::Acquire) {
                    tree.native_activate(state.needs_full_tree.swap(false, Ordering::AcqRel));
                } else {
                    tree.native_deactivate();
                }
                for request in state.take_actions() {
                    tree.inject(id, request, false);
                }
                let update = tree.native_update();
                drop(tree);
                #[cfg(target_os = "ios")]
                if let Ok(scale) = self.scale_factor(id) {
                    self.native_adapters
                        .with_ios_bridge(id, |bridge| bridge.set_scale_factor(scale));
                }
                if let Some(update) = update {
                    self.native_adapters.update(id, update);
                }
                let initial = if self.native_adapters.needs_initial_focus(id) {
                    self.is_window_focused(id).ok()
                } else {
                    None
                };
                self.native_adapters.flush_focus(id, initial);
            }
        }
    }

    fn observe_platform_event(&self, event: &PlatformEvent) {
        #[cfg(feature = "accessibility")]
        if let PlatformEvent::WindowFocusChanged { window_id, focused } = event {
            self.native_adapters.note_focus(*window_id, *focused);
        }
        if let PlatformEvent::WindowDestroyed { window_id } = event {
            self.cleanup_window_state(*window_id);
        }
    }

    fn take_a11y_events(&self) -> Vec<PlatformEvent> {
        self.flush_native_accessibility();
        #[cfg_attr(not(feature = "accessibility"), allow(unused_mut))]
        let mut events = Vec::new();
        #[cfg(feature = "accessibility")]
        events.extend(
            self.rust_accessibility
                .borrow_mut()
                .windows
                .values_mut()
                .flat_map(|w| std::mem::take(&mut w.actions)),
        );
        events
    }

    pub(crate) fn validate_a11y(&self, id: WindowId, commit: bool) -> Result<()> {
        self.window_metrics(id)?;
        if commit {
            return Ok(());
        }
        if !cfg!(feature = "accessibility") {
            return Err(PlatformError::AccessibilityUnavailable);
        }
        if self.accessibility_mode == AccessibilityMode::Disabled {
            return Err(PlatformError::AccessibilityError(
                "accessibility is disabled".into(),
            ));
        }
        Ok(())
    }

    #[cfg(feature = "accessibility")]
    pub(crate) fn a11y_window(
        &self,
        id: WindowId,
    ) -> Result<std::cell::RefMut<'_, crate::rust_accessibility::WindowTree>> {
        self.validate_a11y(id, false)?;
        let scale = self.scale_factor(id)?;
        let mut bridge = self.rust_accessibility.borrow_mut();
        bridge.create(id);
        let mut window = std::cell::RefMut::map(bridge, |b| b.windows.get_mut(&id).unwrap());
        window.set_scale(scale);
        Ok(window)
    }

    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
    fn sync_wayland_bounds(&self, id: WindowId) {
        #[cfg(feature = "accessibility")]
        if let Some(wayland) = &self.wayland
            && let Ok(metrics) = wayland.metrics(id)
        {
            let rect = accesskit::Rect::new(
                0.0,
                0.0,
                metrics.physical_size.0 as f64,
                metrics.physical_size.1 as f64,
            );
            self.native_adapters.set_bounds(id, rect, rect);
        }
        #[cfg(not(feature = "accessibility"))]
        let _ = id;
    }

    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
    fn sync_x11_bounds(&self, id: WindowId) {
        #[cfg(feature = "accessibility")]
        if let Some(x11) = &self.x11
            && let (Ok((x, y)), Ok(m)) = (x11.position(id), x11.metrics(id))
        {
            let r = accesskit::Rect::new(
                x as f64,
                y as f64,
                (x as f64) + (m.physical_size.0 as f64),
                (y as f64) + (m.physical_size.1 as f64),
            );
            self.native_adapters.set_bounds(id, r, r);
        }
        #[cfg(not(feature = "accessibility"))]
        let _ = id;
    }

    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
    fn register_wayland_window(&self, id: WindowId) -> Result<()> {
        #[cfg(feature = "accessibility")]
        {
            self.native_adapters.window(id, std::ptr::null_mut(), false);
            self.sync_wayland_bounds(id);
        }
        #[cfg(not(feature = "accessibility"))]
        let _ = id;
        Ok(())
    }

    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
    fn register_x11_window(&self, id: WindowId) -> Result<()> {
        #[cfg(feature = "accessibility")]
        {
            self.native_adapters.window(id, std::ptr::null_mut(), false);
            self.sync_x11_bounds(id);
        }
        #[cfg(not(feature = "accessibility"))]
        let _ = id;
        Ok(())
    }

    #[cfg(target_os = "freebsd")]
    fn sync_freebsd_bounds(&self, id: WindowId) {
        #[cfg(feature = "accessibility")]
        if let Some(freebsd) = &self.freebsd
            && let (Ok((x, y)), Ok(m)) = (freebsd.position(id), freebsd.metrics(id))
        {
            let r = accesskit::Rect::new(
                x as f64,
                y as f64,
                (x as f64) + (m.physical_size.0 as f64),
                (y as f64) + (m.physical_size.1 as f64),
            );
            self.native_adapters.set_bounds(id, r, r);
        }
        #[cfg(not(feature = "accessibility"))]
        let _ = id;
    }

    #[cfg(target_os = "freebsd")]
    fn register_freebsd_window(&self, id: WindowId) -> Result<()> {
        #[cfg(feature = "accessibility")]
        {
            self.native_adapters.window(id, std::ptr::null_mut(), false);
            self.sync_freebsd_bounds(id);
        }
        #[cfg(not(feature = "accessibility"))]
        let _ = id;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    fn register_windows_window(&self, id: WindowId) -> Result<()> {
        #[cfg(feature = "accessibility")]
        {
            let windows = self.windows.as_ref().unwrap();
            self.native_adapters.window(id, windows.hwnd(id)?, false);
        }
        #[cfg(not(feature = "accessibility"))]
        let _ = id;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn register_macos_window(&self, id: WindowId) -> Result<()> {
        #[cfg(feature = "accessibility")]
        {
            self.rust_accessibility.borrow_mut().create(id);
            let macos = self.macos.as_ref().unwrap();
            self.native_adapters
                .window(id, macos.native_a11y_handle(id)?, false);
        }
        #[cfg(not(feature = "accessibility"))]
        let _ = id;
        Ok(())
    }

    #[cfg(target_os = "android")]
    fn register_android_window(&self, id: WindowId) -> Result<()> {
        #[cfg(feature = "accessibility")]
        {
            self.rust_accessibility.borrow_mut().create(id);
            self.native_adapters.window(id, std::ptr::null_mut(), false);
        }
        #[cfg(not(feature = "accessibility"))]
        let _ = id;
        Ok(())
    }

    #[cfg(target_os = "ios")]
    fn register_ios_window(&self, id: WindowId) -> Result<()> {
        #[cfg(feature = "accessibility")]
        {
            self.rust_accessibility.borrow_mut().create(id);
            self.native_adapters.window(id, std::ptr::null_mut(), false);
        }
        #[cfg(not(feature = "accessibility"))]
        let _ = id;
        Ok(())
    }

    /// Returns a lightweight lifecycle guard so external renderers can safely detect whether
    /// this [`PlatformApp`] is still alive (and bind a cleanup context on `Drop`).
    pub fn lifecycle_guard(&self) -> crate::render::PlatformLifecycleGuard {
        crate::render::PlatformLifecycleGuard::new(Rc::clone(&self.handle_state))
    }

    /// Returns the resolved active display backend (`Wayland`, `X11`, `MacOS`, `Windows`, or `Headless`).
    pub fn active_backend(&self) -> Backend {
        self.active_backend
    }

    /// Returns the configured accessibility mode.
    pub fn accessibility_mode(&self) -> AccessibilityMode {
        self.accessibility_mode
    }

    /// Returns the configured primary window mode (`Standard` or `Hidden`).
    pub fn primary_window_mode(&self) -> PrimaryWindowMode {
        self.primary_window_mode
    }

    /// Returns whether the application was initialized in host-pumped event-loop mode.
    pub fn is_host_pumped(&self) -> bool {
        self.host_pumped
    }

    /// Returns a handle to the primary window (`WindowId::PRIMARY = 0`).
    pub fn primary_window(&self) -> Window<'_> {
        Window {
            app: self,
            id: WindowId::PRIMARY,
        }
    }

    /// Returns a handle to any window ID.
    pub fn window(&self, id: WindowId) -> Window<'_> {
        Window { app: self, id }
    }

    /// Creates a secondary native window or breakout popup window.
    ///
    /// Creating a window with [`WindowFlags::POPUP`] requires BOTH `parent: Some(...)`
    /// AND `anchor: Some(rect)` with positive dimensions; omitting either returns
    /// `Err(PlatformError::InvalidWindowConfig)`.
    pub fn create_window(&mut self, config: WindowConfig) -> Result<WindowId> {
        if config.parent.is_some() && config.foreign_parent.is_some() {
            return Err(PlatformError::InvalidWindowConfig(
                "WindowConfig cannot specify both parent and foreign_parent".to_string(),
            ));
        }
        if self.primary_window_mode == PrimaryWindowMode::Hidden
            && config.parent == Some(WindowId::PRIMARY)
        {
            return Err(PlatformError::InvalidWindowConfig(
                "cannot use WindowId::PRIMARY as parent in PrimaryWindowMode::Hidden".to_string(),
            ));
        }
        if let Some(fp) = config.foreign_parent {
            if fp.is_null_or_zero() {
                return Err(PlatformError::InvalidWindowConfig(
                    "ForeignParent handle must be non-zero / non-null".to_string(),
                ));
            }
            if config.flags.contains(WindowFlags::POPUP) {
                return Err(PlatformError::InvalidWindowConfig(
                    "WindowFlags::POPUP cannot be combined with foreign_parent".to_string(),
                ));
            }
            match (self.active_backend, fp) {
                (Backend::Headless, _) => {}
                (Backend::Wayland, _) => {
                    return Err(PlatformError::InvalidWindowConfig(
                        "ForeignParent is unsupported on Backend::Wayland; use Backend::X11"
                            .to_string(),
                    ));
                }
                (Backend::X11, ForeignParent::X11(_))
                | (Backend::Windows, ForeignParent::Win32(_))
                | (Backend::MacOS, ForeignParent::AppKit(_)) => {}
                (backend, parent) => {
                    return Err(PlatformError::InvalidWindowConfig(format!(
                        "ForeignParent {parent:?} does not match active backend {backend:?}"
                    )));
                }
            }
        }

        if config.flags.contains(WindowFlags::POPUP) {
            if config.parent.is_none() {
                return Err(PlatformError::InvalidWindowConfig(
                    "WindowFlags::POPUP requires parent: Some(WindowId)".to_string(),
                ));
            }
            match config.anchor {
                None => {
                    return Err(PlatformError::InvalidWindowConfig(
                        "WindowFlags::POPUP requires anchor: Some(Rect)".to_string(),
                    ));
                }
                Some(r) if r.width <= 0.0 || r.height <= 0.0 => {
                    return Err(PlatformError::InvalidWindowConfig(
                        "WindowFlags::POPUP anchor rect must have positive width and height"
                            .to_string(),
                    ));
                }
                Some(_) => {}
            }
        }

        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            let id = wayland.create(&config)?;
            if let Err(error) = self.register_wayland_window(id) {
                let _ = wayland.destroy(id);
                self.cleanup_window_state(id);
                return Err(error);
            }
            self.window_titles.borrow_mut().insert(id, config.title);
            return Ok(id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            let id = x11.create(&config)?;
            if let Err(error) = self.register_x11_window(id) {
                let _ = x11.destroy(id);
                self.cleanup_window_state(id);
                return Err(error);
            }
            self.window_titles.borrow_mut().insert(id, config.title);
            return Ok(id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            let id = freebsd.create(&config)?;
            if let Err(error) = self.register_freebsd_window(id) {
                let _ = freebsd.destroy(id);
                self.cleanup_window_state(id);
                return Err(error);
            }
            self.window_titles.borrow_mut().insert(id, config.title);
            return Ok(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            let id = windows.create(&config)?;
            if let Err(error) = self
                .register_windows_window(id)
                .and_then(|()| windows.show(id))
            {
                let _ = windows.destroy(id);
                self.cleanup_window_state(id);
                return Err(error);
            }
            self.window_titles.borrow_mut().insert(id, config.title);
            return Ok(id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            let id = macos.create(&config)?;
            if let Err(error) = self.register_macos_window(id).and_then(|()| macos.show(id)) {
                let _ = macos.destroy(id);
                self.cleanup_window_state(id);
                return Err(error);
            }
            self.window_titles.borrow_mut().insert(id, config.title);
            return Ok(id);
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            return Err(PlatformError::Unsupported(
                "multiple native windows are unsupported on Android".into(),
            ));
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            return Err(PlatformError::Unsupported(
                "multiple native windows are unsupported on iOS".into(),
            ));
        }
        let headless = self.headless.as_ref().ok_or(PlatformError::Internal)?;
        let title = config.title.clone();
        let id = headless.borrow_mut().create(config)?;
        #[cfg(feature = "accessibility")]
        self.rust_accessibility.borrow_mut().create(id);
        self.window_titles.borrow_mut().insert(id, title);
        Ok(id)
    }

    /// Destroys a secondary window. Calling this on [`WindowId::PRIMARY`] returns
    /// `Err(PlatformError::CannotDestroyPrimaryWindow)`.
    pub fn destroy_window(&mut self, id: WindowId) -> Result<()> {
        if id == WindowId::PRIMARY {
            return Err(PlatformError::CannotDestroyPrimaryWindow);
        }
        #[cfg(feature = "accessibility")]
        self.native_adapters.remove(id);
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            wayland.destroy(id)?;
            self.cleanup_window_state(id);
            return Ok(());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            x11.destroy(id)?;
            self.cleanup_window_state(id);
            return Ok(());
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            freebsd.destroy(id)?;
            self.cleanup_window_state(id);
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            windows.destroy(id)?;
            self.cleanup_window_state(id);
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            macos.destroy(id)?;
            self.cleanup_window_state(id);
            return Ok(());
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            return Err(PlatformError::InvalidWindow(id.0));
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().destroy(id, false)?;
            self.cleanup_window_state(id);
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub(crate) fn cleanup_window_state(&self, id: WindowId) {
        #[cfg(feature = "accessibility")]
        {
            self.native_adapters.remove(id);
            self.rust_accessibility.borrow_mut().windows.remove(&id);
            self.consumer_trees.borrow_mut().remove(id);
        }
        self.window_titles.borrow_mut().remove(&id);
    }

    pub fn set_window_title(&self, id: WindowId, title: &str) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            wayland.set_title(id, title)?;
            self.window_titles.borrow_mut().insert(id, title.into());
            return Ok(());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            x11.set_title(id, title)?;
            self.window_titles.borrow_mut().insert(id, title.into());
            return Ok(());
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            freebsd.set_title(id, title)?;
            self.window_titles.borrow_mut().insert(id, title.into());
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            windows.set_title(id, title)?;
            self.window_titles.borrow_mut().insert(id, title.into());
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            macos.set_title(id, title)?;
            self.window_titles.borrow_mut().insert(id, title.into());
            return Ok(());
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(id)?;
            self.window_titles.borrow_mut().insert(id, title.into());
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(id)?;
            self.window_titles.borrow_mut().insert(id, title.into());
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().window_mut(id)?.state.title = title.into();
            self.window_titles.borrow_mut().insert(id, title.into());
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Returns the title last given to window `id` through [`WindowConfig`],
    /// [`PlatformConfig`] or [`set_window_title`](Self::set_window_title), or `None` for an
    /// unknown window. An empty title means the window was created without one.
    pub fn window_title(&self, id: WindowId) -> Option<String> {
        self.window_titles.borrow().get(&id).cloned()
    }

    /// Borrows the cached window title without allocating. The borrow must end before
    /// changing window titles or mutably borrowing the platform.
    pub fn window_title_ref(&self, id: WindowId) -> Option<std::cell::Ref<'_, str>> {
        std::cell::Ref::filter_map(self.window_titles.borrow(), |titles| {
            titles.get(&id).map(String::as_str)
        })
        .ok()
    }

    /// Programmatically resizes `id` to `(width, height)` in logical pixels, synchronously
    /// updating native bounds, GL surface dimensions, cached [`WindowMetrics`], and AccessKit
    /// window bounds.
    pub fn set_window_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            wayland.set_size(id, width, height)?;
            self.sync_wayland_bounds(id);
            return Ok(());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            x11.set_size(id, width, height)?;
            self.sync_x11_bounds(id);
            return Ok(());
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            freebsd.set_size(id, width, height)?;
            self.sync_freebsd_bounds(id);
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_size(id, width, height);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_size(id, width, height);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = (width, height);
            let _ = android.metrics(id)?;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = (width, height);
            let _ = ios.metrics(id)?;
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            if width == 0 || height == 0 {
                return Err(PlatformError::InvalidArgument(
                    "window size must be positive".into(),
                ));
            }
            headless.borrow_mut().window_mut(id)?.resize(width, height);
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Returns a coherent snapshot of the window's physical size, logical size, and DPI scale
    /// factor.
    pub fn window_metrics(&self, id: WindowId) -> Result<WindowMetrics> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.metrics(id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.metrics(id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.metrics(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.metrics(id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.metrics(id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return android.metrics(id);
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return ios.metrics(id);
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().window(id)?.metrics());
        }
        Err(PlatformError::Internal)
    }

    pub(crate) fn push_mobile_insets(
        &self,
        id: WindowId,
        safe_area_insets: WindowInsets,
        keyboard_insets: WindowInsets,
    ) -> bool {
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            android.set_insets(id, safe_area_insets, keyboard_insets);
            return true;
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            ios.set_insets(id, safe_area_insets, keyboard_insets);
            return true;
        }
        if let Some(headless) = &self.headless {
            let mut h = headless.borrow_mut();
            if let Ok(win) = h.window_mut(id) {
                let prev_kb_visible = win.state.ime_active || win.keyboard_insets.bottom > 0.0;
                win.safe_area_insets = safe_area_insets;
                win.keyboard_insets = keyboard_insets;
                let now_kb_visible = keyboard_insets.bottom > 0.0;
                win.state.ime_active = now_kb_visible;
                h.events.push(PlatformEvent::InsetsChanged {
                    window_id: id,
                    safe_area_insets,
                    keyboard_insets,
                });
                if now_kb_visible != prev_kb_visible {
                    h.events.push(PlatformEvent::SoftKeyboardChanged {
                        window_id: id,
                        visible: now_kb_visible,
                        height: keyboard_insets.bottom,
                    });
                }
                return true;
            }
        }
        false
    }

    pub(crate) fn push_mobile_lifecycle(&self, state: crate::types::AppLifecycleState) -> bool {
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            android.push_lifecycle(state);
            return true;
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            ios.push_lifecycle(state);
            return true;
        }
        if let Some(headless) = &self.headless {
            headless
                .borrow_mut()
                .events
                .push(PlatformEvent::AppLifecycleChanged { state });
            return true;
        }
        let _ = state;
        false
    }

    pub(crate) fn push_mobile_surface(&self, window_id: WindowId, ready: bool) -> bool {
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            android.push_surface_state(ready);
            return true;
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            ios.push_surface_state(ready);
            return true;
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().events.push(if ready {
                PlatformEvent::SurfaceCreated { window_id }
            } else {
                PlatformEvent::SurfaceDestroyed { window_id }
            });
            return true;
        }
        let _ = (window_id, ready);
        false
    }

    /// Requests the mobile soft keyboard to appear with `config` (no-op on desktop backends).
    pub fn show_soft_keyboard(&self, id: WindowId, config: SoftKeyboardConfig) -> Result<()> {
        let _ = self.window_metrics(id)?;
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            android.show_soft_keyboard(config);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            ios.show_soft_keyboard(config);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            let mut h = headless.borrow_mut();
            let win = h.window_mut(id)?;
            win.state.ime_active = true;
            if win.keyboard_insets.is_zero() {
                win.keyboard_insets = WindowInsets::new(0.0, 0.0, 280.0, 0.0);
            }
            let kb = win.keyboard_insets;
            let safe = win.safe_area_insets;
            h.events.push(PlatformEvent::InsetsChanged {
                window_id: id,
                safe_area_insets: safe,
                keyboard_insets: kb,
            });
            h.events.push(PlatformEvent::SoftKeyboardChanged {
                window_id: id,
                visible: true,
                height: kb.bottom,
            });
            return Ok(());
        }
        let _ = config;
        Ok(())
    }

    /// Requests the mobile soft keyboard to hide (no-op on desktop backends).
    pub fn hide_soft_keyboard(&self, id: WindowId) -> Result<()> {
        let _ = self.window_metrics(id)?;
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            android.hide_soft_keyboard();
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            ios.hide_soft_keyboard();
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            let mut h = headless.borrow_mut();
            let win = h.window_mut(id)?;
            win.state.ime_active = false;
            win.keyboard_insets = WindowInsets::ZERO;
            let safe = win.safe_area_insets;
            h.events.push(PlatformEvent::InsetsChanged {
                window_id: id,
                safe_area_insets: safe,
                keyboard_insets: WindowInsets::ZERO,
            });
            h.events.push(PlatformEvent::SoftKeyboardChanged {
                window_id: id,
                visible: false,
                height: 0.0,
            });
            return Ok(());
        }
        Ok(())
    }

    /// Returns whether a soft keyboard is currently visible for `id`.
    pub fn soft_keyboard_visible(&self, id: WindowId) -> Result<bool> {
        let m = self.window_metrics(id)?;
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return Ok(android.soft_keyboard_visible());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return Ok(ios.soft_keyboard_visible());
        }
        Ok(m.keyboard_insets.bottom > 0.0)
    }

    /// Returns the window's physical framebuffer size in pixels (matching `glViewport` / `glReadPixels`).
    pub fn physical_size(&self, id: WindowId) -> Result<(u32, u32)> {
        Ok(self.window_metrics(id)?.physical_size)
    }

    /// Returns the window's logical size (`round(physical / scale_factor).max(1)`).
    pub fn logical_size(&self, id: WindowId) -> Result<(u32, u32)> {
        Ok(self.window_metrics(id)?.logical_size)
    }

    /// Returns the window's positive DPI scale factor.
    pub fn scale_factor(&self, id: WindowId) -> Result<f32> {
        Ok(self.window_metrics(id)?.scale_factor)
    }

    /// Activates or deactivates per-window inline IME.
    pub fn set_ime_active(&self, id: WindowId, active: bool) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_ime_active(id, active);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_ime_active(id, active);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_ime_active(id, active);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_ime_active(id, active);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_ime_active(id, active);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(id)?;
            if active {
                android.show_soft_keyboard(SoftKeyboardConfig::default());
            } else {
                android.hide_soft_keyboard();
            }
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(id)?;
            if active {
                ios.show_soft_keyboard(SoftKeyboardConfig::default());
            } else {
                ios.hide_soft_keyboard();
            }
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().window_mut(id)?.state.ime_active = active;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Reports the live caret rectangle in logical surface-local coordinates to the display server.
    pub fn set_ime_rect(&self, id: WindowId, logical_rect: Rect) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_ime_rect(id, logical_rect);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_ime_rect(id, logical_rect);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_ime_rect(id, logical_rect);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_ime_rect(id, logical_rect);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_ime_rect(id, logical_rect);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = (logical_rect, android.metrics(id)?);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = (logical_rect, ios.metrics(id)?);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().window_mut(id)?.state.ime_rect = (
                logical_rect.x.round() as i32,
                logical_rect.y.round() as i32,
                logical_rect.width.round().max(1.) as i32,
                logical_rect.height.round().max(1.) as i32,
            );
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    // ---- Window controls & chrome ----

    pub fn window_position(&self, id: WindowId) -> Result<(i32, i32)> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.position(id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.position(id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.position(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.position(id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.position(id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(id)?;
            return Ok((0, 0));
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(id)?;
            return Ok((0, 0));
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().window(id)?.position);
        }
        Err(PlatformError::Internal)
    }

    pub fn set_window_position(&self, id: WindowId, x: i32, y: i32) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_position(id, x, y);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_position(id, x, y);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_position(id, x, y);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_position(id, x, y);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_position(id, x, y);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = (x, y, android.metrics(id)?);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = (x, y, ios.metrics(id)?);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().window_mut(id)?.position = (x, y);
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub fn set_window_min_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_min_size(id, width, height);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_min_size(id, width, height);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_min_size(id, width, height);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_min_size(id, width, height);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_min_size(id, width, height);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = (width, height, android.metrics(id)?);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = (width, height, ios.metrics(id)?);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().window_mut(id)?.min_size = (width, height);
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub fn window_min_size(&self, id: WindowId) -> Result<(u32, u32)> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.min_size(id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.min_size(id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.min_size(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.min_size(id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.min_size(id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(id)?;
            return Ok((0, 0));
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(id)?;
            return Ok((0, 0));
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().window(id)?.min_size);
        }
        Err(PlatformError::Internal)
    }

    pub fn set_window_max_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_max_size(id, width, height);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_max_size(id, width, height);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_max_size(id, width, height);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_max_size(id, width, height);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_max_size(id, width, height);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = (width, height, android.metrics(id)?);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = (width, height, ios.metrics(id)?);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().window_mut(id)?.max_size = (width, height);
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub fn window_max_size(&self, id: WindowId) -> Result<(u32, u32)> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.max_size(id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.max_size(id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.max_size(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.max_size(id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.max_size(id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(id)?;
            return Ok((0, 0));
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(id)?;
            return Ok((0, 0));
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().window(id)?.max_size);
        }
        Err(PlatformError::Internal)
    }

    pub fn window_mode(&self, id: WindowId) -> Result<WindowMode> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.mode(id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.mode(id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.mode(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.mode(id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.mode(id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return android.mode(id);
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return ios.mode(id);
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().window(id)?.mode);
        }
        Err(PlatformError::Internal)
    }

    pub fn set_window_mode(&self, id: WindowId, mode: WindowMode) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_mode(id, mode);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_mode(id, mode);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_mode(id, mode);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_mode(id, mode);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_mode(id, mode);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = (mode, android.metrics(id)?);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = (mode, ios.metrics(id)?);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().window_mut(id)?.mode = mode;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub fn set_window_flag(&self, id: WindowId, flag: WindowFlags, enabled: bool) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_flag(id, flag, enabled);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_flag(id, flag, enabled);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_flag(id, flag, enabled);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_flag(id, flag, enabled);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_flag(id, flag, enabled);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = (flag, enabled, android.metrics(id)?);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = (flag, enabled, ios.metrics(id)?);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            return headless
                .borrow_mut()
                .window_mut(id)?
                .set_flag(flag, enabled);
        }
        Err(PlatformError::Internal)
    }

    pub fn window_flag(&self, id: WindowId, flag: WindowFlags) -> Result<bool> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.flag(id, flag);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.flag(id, flag);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.flag(id, flag);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.flag(id, flag);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.flag(id, flag);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = (flag, android.metrics(id)?);
            return Ok(false);
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = (flag, ios.metrics(id)?);
            return Ok(false);
        }
        if let Some(headless) = &self.headless {
            return headless.borrow().window(id)?.flag(flag);
        }
        Err(PlatformError::Internal)
    }

    pub fn set_window_decorated(&self, id: WindowId, decorated: bool) -> Result<()> {
        self.set_window_flag(id, WindowFlags::BORDERLESS, !decorated)
    }

    pub fn window_is_decorated(&self, id: WindowId) -> Result<bool> {
        Ok(!self.window_flag(id, WindowFlags::BORDERLESS)?)
    }

    pub fn activate_window(&self, id: WindowId) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.activate(id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.activate(id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.activate(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.activate(id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.activate(id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(id)?;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(id)?;
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            let mut h = headless.borrow_mut();
            h.window(id)?;
            for (&wid, w) in &mut h.windows {
                w.state.focused = wid == id.0;
            }
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub fn is_window_focused(&self, id: WindowId) -> Result<bool> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.focused(id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.focused(id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.is_focused(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.focused(id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.focused(id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return android.is_focused(id);
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return ios.is_focused(id);
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().window(id)?.state.focused);
        }
        Err(PlatformError::Internal)
    }

    pub fn request_window_attention(&self, id: WindowId) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.attention(id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.attention(id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.request_attention(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.attention(id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.attention(id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(id)?;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(id)?;
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow().window(id)?;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub fn start_window_drag(&self, id: WindowId) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.drag(id, None);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.drag(id, None);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.start_drag(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.drag(id, None);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.drag(id, None);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(id)?;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(id)?;
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow().window(id)?;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub fn start_window_resize(&self, id: WindowId, edge: WindowResizeEdge) -> Result<()> {
        let _ = edge;
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.drag(id, Some(edge));
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.drag(id, Some(edge));
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.start_resize(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.drag(id, Some(edge));
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.drag(id, Some(edge));
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(id)?;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(id)?;
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow().window(id)?;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    // ---- Clipboard ----

    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_clipboard(text);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_clipboard(text);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_clipboard(text);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_clipboard(text);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_clipboard(text);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            android.set_clipboard(text);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            ios.set_clipboard(text);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().clipboard = text.into();
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub fn clipboard(&self) -> Result<String> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.clipboard();
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.clipboard();
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.clipboard();
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.clipboard();
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.clipboard();
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return Ok(android.clipboard());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return Ok(ios.clipboard());
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().clipboard.clone());
        }
        Err(PlatformError::Internal)
    }

    pub fn has_clipboard(&self) -> Result<bool> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return Ok(wayland.has_clipboard());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return Ok(x11.has_clipboard());
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return Ok(freebsd.has_clipboard());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return Ok(windows.has_clipboard());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return Ok(macos.has_clipboard());
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return Ok(!android.clipboard().is_empty());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return Ok(!ios.clipboard().is_empty());
        }
        if let Some(headless) = &self.headless {
            return Ok(!headless.borrow().clipboard.is_empty());
        }
        Err(PlatformError::Internal)
    }

    pub fn set_primary_clipboard(&self, text: &str) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_primary_clipboard(text);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_primary_clipboard(text);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_primary_clipboard(text);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_clipboard(text);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_clipboard(text);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            android.set_clipboard(text);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            ios.set_clipboard(text);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().primary_clipboard = text.into();
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub fn primary_clipboard(&self) -> Result<String> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.primary_clipboard();
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.primary_clipboard();
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.primary_clipboard();
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.clipboard();
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.clipboard();
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return Ok(android.clipboard());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return Ok(ios.clipboard());
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().primary_clipboard.clone());
        }
        Err(PlatformError::Internal)
    }

    // ---- Cursor ----

    pub fn set_cursor_shape(&self, shape: CursorShape) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_cursor(shape);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_cursor(shape);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_cursor(shape);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_cursor(shape);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_cursor(shape);
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            let _ = shape;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            let _ = shape;
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().cursor = shape;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    pub fn cursor_shape(&self) -> Result<CursorShape> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return Ok(wayland.cursor());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return Ok(x11.cursor());
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return Ok(freebsd.cursor());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return Ok(windows.cursor());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return Ok(macos.cursor());
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            return Ok(CursorShape::Arrow);
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            return Ok(CursorShape::Arrow);
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().cursor);
        }
        Err(PlatformError::Internal)
    }

    /// Replaces `shape` with a custom RGBA8 cursor image (at most 256×256) with the given hotspot.
    pub fn set_custom_cursor_image(
        &self,
        shape: CursorShape,
        width: u32,
        height: u32,
        rgba8: &[u8],
        hotspot: (f32, f32),
    ) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.custom_cursor(shape, width, height, rgba8, hotspot);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.custom_cursor(shape, width, height, rgba8, hotspot);
        }
        #[cfg(target_os = "freebsd")]
        if self.freebsd.is_some() {
            let _ = shape;
            crate::headless::validate_image(width, height, rgba8)?;
            if width > 256
                || height > 256
                || !hotspot.0.is_finite()
                || !hotspot.1.is_finite()
                || hotspot.0 < 0.
                || hotspot.1 < 0.
                || hotspot.0 >= width as f32
                || hotspot.1 >= height as f32
            {
                return Err(PlatformError::InvalidArgument(
                    "invalid cursor dimensions or hotspot".into(),
                ));
            }
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.custom_cursor(shape, width, height, rgba8, hotspot);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.custom_cursor(shape, width, height, rgba8, hotspot);
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            let _ = (shape, width, height, rgba8, hotspot);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            let _ = (shape, width, height, rgba8, hotspot);
            return Ok(());
        }
        if self.headless.is_some() {
            let _ = shape;
            crate::headless::validate_image(width, height, rgba8)?;
            if width > 256
                || height > 256
                || !hotspot.0.is_finite()
                || !hotspot.1.is_finite()
                || hotspot.0 < 0.
                || hotspot.1 < 0.
                || hotspot.0 >= width as f32
                || hotspot.1 >= height as f32
            {
                return Err(PlatformError::InvalidArgument(
                    "invalid cursor dimensions or hotspot".into(),
                ));
            }
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Resets `shape` back to the system default cursor image.
    pub fn clear_custom_cursor_image(&self, shape: CursorShape) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.clear_cursor(shape);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.clear_cursor(shape);
        }
        #[cfg(target_os = "freebsd")]
        if self.freebsd.is_some() {
            let _ = shape;
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.clear_cursor(shape);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.clear_cursor(shape);
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            let _ = shape;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            let _ = shape;
            return Ok(());
        }
        if self.headless.is_some() {
            let _ = shape;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    // ---- Icons ----

    /// Returns the configured application identifier (`PlatformConfig::app_id`).
    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    /// Sets the application-wide/default icon from raw RGBA8 pixels (`rgba8.len() == width * height * 4`).
    ///
    /// Note: Wayland's `xdg-toplevel-icon-v1` protocol requires square icons (`width == height`).
    pub fn set_icon(&self, width: u32, height: u32, rgba8: &[u8]) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_default_icon(width, height, rgba8);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_default_icon(width, height, rgba8);
        }
        #[cfg(target_os = "freebsd")]
        if self.freebsd.is_some() {
            return crate::headless::validate_image(width, height, rgba8);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            windows.set_default_icon(width, height, rgba8)?;
            for id in windows.ids() {
                windows.set_icon(id, width, height, rgba8)?;
            }
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_app_icon(width, height, rgba8);
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            return crate::headless::validate_image(width, height, rgba8);
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            return crate::headless::validate_image(width, height, rgba8);
        }
        if self.headless.is_some() {
            return crate::headless::validate_image(width, height, rgba8);
        }
        Err(PlatformError::Internal)
    }

    /// Sets the icon for `window_id` from raw RGBA8 pixels (`rgba8.len() == width * height * 4`).
    pub fn set_window_icon(
        &self,
        window_id: WindowId,
        width: u32,
        height: u32,
        rgba8: &[u8],
    ) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_icon(window_id, width, height, rgba8);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_icon(window_id, width, height, rgba8);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            let _ = freebsd.metrics(window_id)?;
            return crate::headless::validate_image(width, height, rgba8);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_icon(window_id, width, height, rgba8);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_window_icon(window_id, width, height, rgba8);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(window_id)?;
            return crate::headless::validate_image(width, height, rgba8);
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(window_id)?;
            return crate::headless::validate_image(width, height, rgba8);
        }
        if let Some(headless) = &self.headless {
            headless.borrow().window(window_id)?;
            return crate::headless::validate_image(width, height, rgba8);
        }
        Err(PlatformError::Internal)
    }

    // ---- Mouse capture, confinement, and warp ----

    /// Sets the pointer visibility / capture / confinement mode.
    pub fn set_mouse_mode(&self, mode: MouseMode) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_mouse_mode(mode);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_mouse_mode(mode);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_mouse_mode(mode);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_mouse_mode(mode);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_mouse_mode(mode);
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            let _ = mode;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            let _ = mode;
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().mouse = mode;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Returns the current pointer mode.
    pub fn mouse_mode(&self) -> Result<MouseMode> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return Ok(wayland.mouse_mode());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return Ok(x11.mouse_mode());
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return Ok(freebsd.mouse_mode());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return Ok(windows.mouse_mode());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return Ok(macos.mouse_mode());
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            return Ok(MouseMode::Visible);
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            return Ok(MouseMode::Visible);
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().mouse);
        }
        Err(PlatformError::Internal)
    }

    /// Warps the pointer to logical coordinates `(x, y)` inside `window_id`.
    pub fn warp_mouse(&self, window_id: WindowId, x: f32, y: f32) -> Result<()> {
        let _ = (x, y);
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.warp(window_id, x, y);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.warp(window_id, x, y);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.warp_mouse(window_id, x, y);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.warp(window_id, x, y);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.warp(window_id, x, y);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(window_id)?;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(window_id)?;
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow().window(window_id)?;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    // ---- Screen keep-on & OS accessibility preferences ----

    /// Prevents the display from sleeping/dimming when `enabled` is `true`
    /// (implemented on Wayland, Windows, and macOS; no-op on X11).
    pub fn set_keep_screen_on(&self, enabled: bool) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_keep_on(enabled);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_keep_on(enabled);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            freebsd.set_keep_on(enabled);
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_keep_on(enabled);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_keep_on(enabled);
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            let _ = enabled;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            let _ = enabled;
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().keep_on = enabled;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Returns whether screen keep-on is currently enabled.
    pub fn is_screen_kept_on(&self) -> Result<bool> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return Ok(wayland.keep_on());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return Ok(x11.keep_on());
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return Ok(freebsd.keep_on());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return Ok(windows.keep_on());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return Ok(macos.keep_on());
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            return Ok(false);
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            return Ok(false);
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().keep_on);
        }
        Err(PlatformError::Internal)
    }

    /// Queries OS accessibility preferences (high contrast, reduce motion, reduce transparency).
    pub fn accessibility_preferences(&self) -> Result<AccessibilityPreferences> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return Ok(wayland.preferences());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return Ok(x11.preferences());
        }
        #[cfg(target_os = "freebsd")]
        if self.freebsd.is_some() {
            return Ok(AccessibilityPreferences::default());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return Ok(windows.preferences());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return Ok(macos.preferences());
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            return Ok(AccessibilityPreferences::default());
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            return Ok(AccessibilityPreferences::default());
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().preferences);
        }
        Err(PlatformError::Internal)
    }

    // ---- Displays (multi-monitor) ----

    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.displays();
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.displays();
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return Ok(freebsd.displays());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.displays();
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.displays();
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return Ok(android.displays());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return Ok(ios.displays());
        }
        if self.headless.is_some() {
            return Ok(vec![DisplayInfo {
                id: DisplayId(0),
                is_primary: true,
                bounds: Rect::new(0., 0., 1920., 1080.),
                usable_bounds: Rect::new(0., 0., 1920., 1040.),
                dpi: 96,
                scale: 1.,
                refresh_rate: 60.,
            }]);
        }
        Err(PlatformError::Internal)
    }

    pub fn primary_display(&self) -> Result<DisplayId> {
        if self.headless.is_some() {
            return Ok(DisplayId(0));
        }
        self.displays()?
            .into_iter()
            .find(|d| d.is_primary)
            .map(|d| d.id)
            .ok_or(PlatformError::Internal)
    }

    pub fn window_current_display(&self, id: WindowId) -> Result<DisplayId> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.current_display(id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.current_display(id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.window_current_display(id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.current_display(id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.current_display(id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(id)?;
            return Ok(DisplayId(0));
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(id)?;
            return Ok(DisplayId(0));
        }
        if let Some(headless) = &self.headless {
            headless.borrow().window(id)?;
            return Ok(DisplayId(0));
        }
        Err(PlatformError::Internal)
    }

    // ---- Appearance, open_url, native file dialogs ----

    pub fn appearance(&self) -> Result<Appearance> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return Ok(wayland.appearance());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return Ok(x11.appearance());
        }
        #[cfg(target_os = "freebsd")]
        if self.freebsd.is_some() {
            return Ok(Appearance::Dark);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return Ok(windows.appearance());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return Ok(macos.appearance());
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return Ok(android.appearance());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return Ok(ios.appearance());
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().appearance);
        }
        Err(PlatformError::Internal)
    }

    pub fn accent_color(&self) -> Result<[f32; 4]> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return Ok(wayland.accent());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.accent();
        }
        #[cfg(target_os = "freebsd")]
        if self.freebsd.is_some() {
            return Ok([0.2, 0.5, 0.95, 1.]);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.accent();
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.accent();
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            return Ok([0.2, 0.5, 0.95, 1.]);
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            return Ok([0.0, 0.478, 1.0, 1.]);
        }
        if self.headless.is_some() {
            return Ok([0.2, 0.5, 0.95, 1.]);
        }
        Err(PlatformError::Internal)
    }

    pub fn open_url(&self, uri: &str) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.open_url(uri);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.open_url(uri);
        }
        #[cfg(target_os = "freebsd")]
        if self.freebsd.is_some() {
            if uri.is_empty() {
                return Err(PlatformError::InvalidArgument("empty URI".into()));
            }
            return Err(PlatformError::Unsupported(
                "open_url requires a desktop portal or browser session".into(),
            ));
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.open_url(uri);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.open_url(uri);
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            let _ = uri;
            return Err(PlatformError::Unsupported(
                "open_url requires host Android Activity Intent".into(),
            ));
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            let _ = uri;
            return Err(PlatformError::Unsupported(
                "open_url requires UIApplication openURL host delegate".into(),
            ));
        }
        if let Some(headless) = &self.headless {
            if uri.is_empty() {
                return Err(PlatformError::InvalidArgument("empty URI".into()));
            }
            headless.borrow_mut().last_url = uri.into();
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Opens an asynchronous native open/save file dialog. The result arrives via
    /// [`PlatformEvent::FileDialogResult`] (polled with [`Self::poll_platform_events`])
    /// carrying the returned `request_id`.
    pub fn show_file_dialog(
        &self,
        window_id: WindowId,
        options: &FileDialogOptions,
    ) -> Result<u64> {
        let _ = options;
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.show_file_dialog(window_id, options);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.show_file_dialog(window_id, options);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            let _ = freebsd.metrics(window_id)?;
            return Err(PlatformError::Unsupported(
                "native file dialogs require a desktop portal session".into(),
            ));
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.show_file_dialog(window_id, options);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.show_file_dialog(window_id, options);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(window_id)?;
            return Err(PlatformError::Unsupported(
                "file dialogs use Android Storage Access Framework host intent".into(),
            ));
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(window_id)?;
            return Err(PlatformError::Unsupported(
                "file dialogs use UIDocumentPickerViewController host delegate".into(),
            ));
        }
        if let Some(headless) = &self.headless {
            let mut h = headless.borrow_mut();
            h.window(window_id)?;
            h.extended = true;
            let request_id = h.next_dialog;
            h.next_dialog += 1;
            let (confirmed, paths) = h.dialog.clone();
            h.events.push(PlatformEvent::FileDialogResult {
                window_id,
                request_id,
                confirmed,
                paths,
            });
            return Ok(request_id);
        }
        Err(PlatformError::Internal)
    }

    /// Cancels an active file dialog request by `request_id`.
    pub fn cancel_file_dialog(&self, request_id: u64) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            wayland.cancel_file_dialog(request_id);
            return Ok(());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.cancel_file_dialog(request_id);
        }
        #[cfg(target_os = "freebsd")]
        if self.freebsd.is_some() {
            let _ = request_id;
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            windows.cancel_file_dialog(request_id);
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            macos.cancel_file_dialog(request_id);
            return Ok(());
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            let _ = request_id;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            let _ = request_id;
            return Ok(());
        }
        if self.headless.is_some() {
            let _ = request_id;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Returns the active OpenGL framebuffer object ID bound for `window_id` (`0` for default).
    pub fn current_framebuffer_id(&self, window_id: WindowId) -> u32 {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.active_framebuffer_id(window_id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.framebuffer_id(window_id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.current_framebuffer_id(window_id);
        }
        let _ = window_id;
        0
    }

    /// Binds the shared OpenGL context to `window_id`'s surface.
    pub fn make_current(&self, window_id: WindowId) -> Result<()> {
        if self.primary_window_mode == PrimaryWindowMode::Hidden && window_id == WindowId::PRIMARY {
            return Err(PlatformError::InvalidWindow(window_id.0));
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.make_current(window_id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.make_current(window_id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.make_current(window_id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.make_current(window_id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.make_current(window_id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return android.make_current(window_id);
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(window_id)?;
            return Ok(());
        }
        Err(PlatformError::HeadlessNoFramebuffer)
    }

    /// Swaps/presents the framebuffer for `window_id`.
    pub fn swap_buffers(&self, window_id: WindowId) -> Result<()> {
        if self.primary_window_mode == PrimaryWindowMode::Hidden && window_id == WindowId::PRIMARY {
            return Err(PlatformError::InvalidWindow(window_id.0));
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.swap(window_id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.swap(window_id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.swap_buffers(window_id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.swap(window_id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.swap(window_id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return android.swap(window_id);
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(window_id)?;
            return Ok(());
        }
        Err(PlatformError::HeadlessNoFramebuffer)
    }

    /// Configures the requested VSync policy on `window_id`.
    pub fn set_vsync(&self, window_id: WindowId, enabled: bool) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.set_vsync(window_id, enabled);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.set_vsync(window_id, enabled);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.set_vsync(window_id, enabled);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.set_vsync(window_id, enabled);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.set_vsync(window_id, enabled);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(window_id)?;
            android.set_vsync(enabled);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(window_id)?;
            ios.set_vsync(enabled);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless
                .borrow_mut()
                .window_mut(window_id)?
                .state
                .vsync_enabled = enabled;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Returns the **requested VSync policy** for `window_id`.
    pub fn vsync(&self, window_id: WindowId) -> Result<bool> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.vsync(window_id);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.vsync(window_id);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.vsync(window_id);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.vsync(window_id);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.vsync(window_id);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = android.metrics(window_id)?;
            return Ok(android.vsync());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(window_id)?;
            return Ok(ios.vsync());
        }
        if let Some(headless) = &self.headless {
            return Ok(headless.borrow().window(window_id)?.state.vsync_enabled);
        }
        Err(PlatformError::Internal)
    }

    /// Resolves an OpenGL function pointer portably across platforms
    /// (`eglGetProcAddress` on Linux, Apple OpenGL framework `dlsym` on macOS,
    /// `wglGetProcAddress` with `opengl32.dll` fallback on Windows).
    pub fn gl_proc_address(&self, name: &str) -> *const c_void {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.gl_proc_address(name);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.gl_proc_address(name);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.gl_proc_address(name);
        }
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "android"))]
        {
            let Ok(cstr) = std::ffi::CString::new(name) else {
                return std::ptr::null();
            };
            #[cfg(target_os = "windows")]
            if self.windows.is_some() {
                return crate::windows_backend::wgl::proc_address(&cstr);
            }
            #[cfg(target_os = "macos")]
            if self.macos.is_some() {
                return crate::macos_backend::gl::proc_address(&cstr);
            }
            #[cfg(target_os = "android")]
            if let Some(android) = &self.android {
                return android.proc_address(&cstr);
            }
        }
        let _ = name;
        std::ptr::null()
    }

    /// Pumps display, input, IME, metric-diff, and accessibility action queues and flushes
    /// idle assistive-technology activations on the UI thread.
    pub fn poll_events(&mut self) -> Result<Vec<Event>> {
        Ok(self
            .poll_platform_events_inner(false)?
            .into_iter()
            .filter_map(|event| {
                #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
                let event = if self.x11.is_some() {
                    let mut event = event;
                    if let PlatformEvent::PointerScroll { delta_x, .. } = &mut event {
                        *delta_x = -*delta_x;
                    }
                    event
                } else {
                    event
                };
                #[cfg(target_os = "windows")]
                let event = if self.windows.is_some() {
                    let mut event = event;
                    if let PlatformEvent::PointerScroll { delta_x, .. } = &mut event {
                        *delta_x = -*delta_x;
                    }
                    event
                } else {
                    event
                };
                event.into_legacy_event()
            })
            .collect())
    }

    /// Creates a thread-safe [`EventWaker`] that can wake [`Self::wait_events`] from any thread.
    pub fn waker(&self) -> Result<EventWaker> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return Ok(EventWaker::wayland(Arc::clone(&wayland.wake)));
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return Ok(EventWaker::x11(Arc::clone(&x11.wake)));
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return Ok(EventWaker::freebsd(freebsd.waker()));
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return Ok(EventWaker::windows(Arc::clone(&windows.wake)));
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return Ok(EventWaker::macos(Arc::clone(&macos.wake)));
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            return Ok(EventWaker::android(Arc::clone(&android.wake)));
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return Ok(EventWaker::ios(Arc::clone(&ios.wake)));
        }
        if let Some(headless) = &self.headless {
            return Ok(EventWaker::headless(Arc::clone(&headless.borrow().wake)));
        }
        Err(PlatformError::Internal)
    }

    /// Blocks until at least one OS, accessibility, file-dialog, or [`EventWaker`] event arrives,
    /// or until `timeout` elapses (`None` waits indefinitely).
    ///
    /// Does not consume events; follow with [`Self::poll_events`] or [`Self::poll_platform_events`].
    pub fn wait_events(&self, timeout: Option<Duration>) -> Result<()> {
        #[cfg(feature = "accessibility")]
        if self.native_adapters.has_pending_work() {
            return Ok(());
        }
        #[cfg(feature = "accessibility")]
        if self
            .rust_accessibility
            .borrow()
            .windows
            .values()
            .any(|window| !window.actions.is_empty())
        {
            return Ok(());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            return wayland.wait(timeout);
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            return x11.wait(timeout, None);
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            return freebsd.wait_events(timeout);
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            return windows.wait(timeout, std::ptr::null_mut());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.wait(timeout);
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            android.wait(timeout);
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            ios.wait(timeout);
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            let h = headless.borrow();
            if !h.events.is_empty() {
                return Ok(());
            }
            h.wake.wait(timeout);
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Enables or disables extended platform event production (enter/exit, precise pan scroll,
    /// magnify, touch, drag-and-drop, appearance changes). Calling [`Self::poll_platform_events`]
    /// enables this automatically.
    pub fn set_platform_events_enabled(&mut self, enabled: bool) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            wayland.set_extended(enabled);
            return Ok(());
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            x11.set_extended(enabled);
            return Ok(());
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            freebsd.set_platform_events_enabled(enabled);
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            windows.set_extended(enabled);
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            macos.set_extended(enabled);
            return Ok(());
        }
        #[cfg(target_os = "android")]
        if self.android.is_some() {
            let _ = enabled;
            return Ok(());
        }
        #[cfg(target_os = "ios")]
        if self.ios.is_some() {
            let _ = enabled;
            return Ok(());
        }
        if let Some(headless) = &self.headless {
            headless.borrow_mut().extended = enabled;
            return Ok(());
        }
        Err(PlatformError::Internal)
    }

    /// Opt-in platform event pump returning rich [`PlatformEvent`] records (including key
    /// unicode/location, pointer enter/exit, precise scroll, gestures, touch, file drop with
    /// coordinates, file dialog results, and appearance changes) while preserving [`Self::poll_events`]
    /// for legacy callers.
    pub fn poll_platform_events(&mut self) -> Result<Vec<PlatformEvent>> {
        self.poll_platform_events_inner(true)
    }

    fn poll_platform_events_inner(&mut self, enable: bool) -> Result<Vec<PlatformEvent>> {
        let mut events = Vec::new();
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.wayland {
            if enable {
                wayland.set_extended(true);
            }
            events.extend(wayland.poll());
            for id in wayland.ids() {
                self.sync_wayland_bounds(id);
            }
        }
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            if enable {
                x11.set_extended(true);
            }
            events.extend(x11.poll());
            for id in x11.ids() {
                self.sync_x11_bounds(id);
            }
        }
        #[cfg(target_os = "freebsd")]
        if let Some(freebsd) = &self.freebsd {
            if enable {
                freebsd.set_platform_events_enabled(true);
            }
            events.extend(freebsd.poll_platform_events()?);
            for id in freebsd.ids() {
                self.sync_freebsd_bounds(id);
            }
        }
        #[cfg(target_os = "windows")]
        if let Some(windows) = &self.windows {
            if enable {
                windows.set_extended(true);
            }
            events.extend(windows.poll());
        }
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            if enable {
                macos.set_extended(true);
            }
            events.extend(macos.poll());
        }
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let _ = enable;
            events.extend(android.poll_events());
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = enable;
            events.extend(ios.poll_events());
        }
        if let Some(headless) = &self.headless {
            let mut h = headless.borrow_mut();
            if enable {
                h.extended = true;
            }
            events.extend(h.poll());
        }
        for event in &events {
            self.observe_platform_event(event);
        }
        events.extend(self.take_a11y_events());
        Ok(events)
    }

    /// Returns a safe handle to the pure-Rust text engine.
    pub fn text_engine(&self) -> TextEngine {
        TextEngine::new(Rc::clone(&self.text_state))
    }

    /// Returns true if accessibility is supported (`Auto` or `Always`; false for `Disabled`).
    pub fn is_accessibility_supported(&self) -> bool {
        cfg!(feature = "accessibility") && self.accessibility_mode != AccessibilityMode::Disabled
    }

    /// Returns true when any assistive technology / screen reader is active.
    pub fn is_screen_reader_active(&self) -> bool {
        if !self.is_accessibility_supported() {
            return false;
        }
        #[cfg(all(
            feature = "accessibility",
            any(target_os = "linux", target_os = "freebsd")
        ))]
        if self
            .atspi_status
            .as_ref()
            .is_some_and(|d| d.screen_reader())
        {
            return true;
        }
        #[cfg(feature = "accessibility")]
        {
            if self.native_adapters.any_active() {
                return true;
            }
            self.rust_accessibility
                .borrow()
                .windows
                .values()
                .any(|w| w.adapter.active)
        }
        #[cfg(not(feature = "accessibility"))]
        {
            false
        }
    }

    /// Returns a per-window handle for updating and committing the window's accessibility tree.
    pub fn accessibility_tree(&mut self, window_id: WindowId) -> AccessibilityTree<'_> {
        AccessibilityTree {
            app: self,
            window_id,
            #[cfg(feature = "accessibility")]
            consumer_trees: &self.consumer_trees,
            _marker: PhantomData,
        }
    }

    /// Returns the grouped testing handle exposing offline and backend-specific test hooks.
    pub fn testing(&mut self) -> Testing<'_> {
        Testing::new(
            self,
            self.active_backend,
            self.is_accessibility_supported(),
            self.text_engine(),
        )
    }

    /// Returns `true` when the active Apple backend (`MacOS` or `Ios`) initialized the
    /// Metal pull-based 2D renderer over `CAMetalLayer`.
    pub fn has_metal_renderer(&self) -> bool {
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.has_metal_renderer();
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return ios.has_metal_renderer();
        }
        false
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn metal_device(
        &self,
    ) -> Option<objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_metal::MTLDevice>>>
    {
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.metal_device();
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            return ios.metal_device();
        }
        None
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn metal_layer(
        &self,
        window_id: WindowId,
    ) -> Result<objc2::rc::Retained<objc2_quartz_core::CAMetalLayer>> {
        #[cfg(target_os = "macos")]
        if let Some(macos) = &self.macos {
            return macos.metal_layer(window_id);
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = &self.ios {
            let _ = ios.metrics(window_id)?;
            return ios.metal_layer();
        }
        let _ = window_id;
        Err(PlatformError::Unsupported(
            "Metal pull renderer is not active on this backend".into(),
        ))
    }

    /// Attaches an Android `ANativeWindow*` received from `NativeActivity`/`GameActivity`.
    ///
    /// # Safety
    /// `native_window` must be a valid non-null `ANativeWindow*`.
    #[cfg(target_os = "android")]
    pub unsafe fn attach_android_native_window(
        &self,
        native_window: *mut c_void,
        scale_factor: f32,
    ) -> Result<()> {
        let android = self
            .android
            .as_ref()
            .ok_or_else(|| PlatformError::Unsupported("not running on Android backend".into()))?;
        unsafe { android.attach_native_window(native_window, scale_factor) }
    }

    /// Detaches the active Android `ANativeWindow*` on `APP_CMD_TERM_WINDOW`.
    #[cfg(target_os = "android")]
    pub fn detach_android_native_window(&self) {
        if let Some(android) = &self.android {
            android.detach_native_window();
        }
    }

    /// Recreates the Android EGL context and window surface after `EGL_CONTEXT_LOST`.
    #[cfg(target_os = "android")]
    pub fn recreate_android_context(&self) -> Result<()> {
        let android = self
            .android
            .as_ref()
            .ok_or_else(|| PlatformError::Unsupported("not running on Android backend".into()))?;
        android.recreate_context()
    }

    /// Feeds an Android `AMotionEvent` touch sample into the backend queue.
    #[cfg(target_os = "android")]
    pub fn push_android_touch(
        &self,
        touch_id: i32,
        action: i32,
        phys_x: f32,
        phys_y: f32,
        pressure: f32,
        timestamp_ms: u64,
    ) {
        if let Some(android) = &self.android {
            android.push_touch(touch_id, action, phys_x, phys_y, pressure, timestamp_ms);
        }
    }

    /// Feeds an Android `AKeyEvent` sample into the backend queue.
    #[cfg(target_os = "android")]
    pub fn push_android_key(
        &self,
        akeycode: i32,
        meta: u32,
        pressed: bool,
        repeat: i32,
        unicode: Option<char>,
    ) {
        if let Some(android) = &self.android {
            android.push_key(akeycode, meta, pressed, repeat, unicode);
        }
    }

    /// Feeds an Android IME preedit update into the backend queue.
    #[cfg(target_os = "android")]
    pub fn push_android_ime_preedit(&self, text: String, cursor_start: i32, cursor_end: i32) {
        if let Some(android) = &self.android {
            android.push_ime_preedit(text, cursor_start, cursor_end);
        }
    }

    /// Feeds an Android IME text commit into the backend queue.
    #[cfg(target_os = "android")]
    pub fn push_android_ime_commit(&self, text: String) {
        if let Some(android) = &self.android {
            android.push_ime_commit(text);
        }
    }

    /// Feeds an Android lifecycle transition (`Created`/`Started`/`Resumed`/`Paused`/`Stopped`/`Destroyed`).
    #[cfg(target_os = "android")]
    pub fn push_android_lifecycle(&self, state: AppLifecycleState) {
        if let Some(android) = &self.android {
            android.push_lifecycle(state);
        }
    }

    /// Updates Android safe-area and soft-keyboard insets (in logical dp).
    #[cfg(target_os = "android")]
    pub fn push_android_insets(&self, safe_area: WindowInsets, keyboard: WindowInsets) {
        if let Some(android) = &self.android {
            android.set_insets(WindowId::PRIMARY, safe_area, keyboard);
        }
    }

    /// Updates Android physical surface size and scale factor (e.g. from `surfaceChanged`).
    #[cfg(target_os = "android")]
    pub fn push_android_resize(&self, phys_w: u32, phys_h: u32, scale_factor: f32) {
        if let Some(android) = &self.android {
            android.push_resize(phys_w, phys_h, scale_factor);
        }
    }

    /// Updates Android system appearance (light/dark mode) from `Configuration.uiMode`.
    #[cfg(target_os = "android")]
    pub fn push_android_appearance(&self, appearance: Appearance) {
        if let Some(android) = &self.android {
            android.push_appearance(appearance);
        }
    }

    /// Registers the host JNI callback invoked by [`Self::show_soft_keyboard`] (`Some(config)`)
    /// and [`Self::hide_soft_keyboard`] (`None`).
    #[cfg(target_os = "android")]
    pub fn set_android_soft_keyboard_handler(
        &self,
        handler: Box<dyn Fn(Option<SoftKeyboardConfig>)>,
    ) {
        if let Some(android) = &self.android {
            android.set_soft_keyboard_handler(handler);
        }
    }

    /// Activates or deactivates Android accessibility (`AccessibilityManager` / TalkBack state),
    /// triggering initial tree delivery through [`Self::poll_platform_events`].
    #[cfg(all(target_os = "android", feature = "accessibility"))]
    pub fn set_android_accessibility_active(&self, active: bool) {
        self.native_adapters
            .set_mobile_active(WindowId::PRIMARY, active);
        if active {
            self.flush_native_accessibility();
        }
    }

    /// Queries a virtual node from Android's `AccessibilityNodeProvider` mirror.
    ///
    /// Node bounds come from `WindowTree::native_update()`, which already supplies physical pixels.
    #[cfg(all(target_os = "android", feature = "accessibility"))]
    pub fn android_accessibility_node(
        &self,
        virtual_view_id: i32,
    ) -> Option<crate::android_backend::accessibility::AndroidVirtualNode> {
        self.native_adapters
            .with_android_provider(WindowId::PRIMARY, |provider| {
                provider.create_node_info(virtual_view_id).cloned()
            })?
    }

    /// Routes an Android `AccessibilityNodeProvider.performAction` call into the live AccessKit
    /// action queue (`CallbackState`) and wakes the UI thread.
    #[cfg(all(target_os = "android", feature = "accessibility"))]
    pub fn android_accessibility_perform_action(
        &self,
        virtual_view_id: i32,
        action: i32,
        text_arg: Option<&str>,
    ) -> bool {
        let req = self
            .native_adapters
            .with_android_provider(WindowId::PRIMARY, |provider| {
                provider.perform_action(virtual_view_id, action, text_arg.map(str::to_owned))
            })
            .flatten();
        if let Some(request) = req {
            self.native_adapters
                .enqueue_mobile_action(WindowId::PRIMARY, request);
            return true;
        }
        false
    }

    /// Attaches a host iOS `UIView`'s `CAMetalLayer*` for Metal pull-based presentation.
    ///
    /// # Safety
    /// `layer_ptr` must be a valid non-null `CAMetalLayer*` owned by a live `UIView`.
    #[cfg(target_os = "ios")]
    pub unsafe fn attach_ios_metal_layer(&self, layer_ptr: *mut c_void) -> Result<()> {
        let ios = self
            .ios
            .as_ref()
            .ok_or_else(|| PlatformError::Unsupported("not running on iOS backend".into()))?;
        unsafe { ios.attach_metal_layer_raw(layer_ptr) }
    }

    /// Detaches the active iOS `CAMetalLayer`.
    #[cfg(target_os = "ios")]
    pub fn detach_ios_metal_layer(&self) {
        if let Some(ios) = &self.ios {
            ios.detach_metal_layer();
        }
    }

    /// Feeds an iOS `UITextInput.insertText:` commit into the backend queue.
    #[cfg(target_os = "ios")]
    pub fn push_ios_insert_text(&self, text: &str) {
        if let Some(ios) = &self.ios {
            ios.push_insert_text(text);
        }
    }

    /// Feeds an iOS `UITextInput.setMarkedText:selectedRange:` preedit update into the queue.
    #[cfg(target_os = "ios")]
    pub fn push_ios_marked_text(
        &self,
        text: &str,
        selected_utf16_start: usize,
        selected_utf16_len: usize,
    ) {
        if let Some(ios) = &self.ios {
            ios.push_marked_text(text, selected_utf16_start, selected_utf16_len);
        }
    }

    /// Feeds an iOS `UITextInput.unmarkText` commit into the backend queue.
    #[cfg(target_os = "ios")]
    pub fn push_ios_unmark_text(&self) {
        if let Some(ios) = &self.ios {
            ios.push_unmark_text();
        }
    }

    /// Registers the host UIKit responder callback invoked by [`Self::show_soft_keyboard`]
    /// (`Some(config)`) and [`Self::hide_soft_keyboard`] (`None`).
    #[cfg(target_os = "ios")]
    pub fn set_ios_soft_keyboard_handler(&self, handler: Box<dyn Fn(Option<SoftKeyboardConfig>)>) {
        if let Some(ios) = &self.ios {
            ios.set_soft_keyboard_handler(handler);
        }
    }

    /// Activates or deactivates iOS VoiceOver accessibility (`UIAccessibilityIsVoiceOverRunning`),
    /// triggering initial tree delivery into `IosAccessibilityBridge`.
    #[cfg(all(target_os = "ios", feature = "accessibility"))]
    pub fn set_ios_accessibility_active(&self, active: bool) {
        self.native_adapters
            .set_mobile_active(WindowId::PRIMARY, active);
        if active {
            self.flush_native_accessibility();
        }
    }

    /// Returns flattened `UIAccessibilityElement` snapshots for the iOS `UIAccessibilityContainer`,
    /// with `frame_points` converted to logical UIKit points using the live window scale factor.
    #[cfg(all(target_os = "ios", feature = "accessibility"))]
    pub fn ios_accessibility_elements(
        &self,
    ) -> Vec<crate::ios_backend::accessibility::IosAccessibilityElementData> {
        let scale = self.scale_factor(WindowId::PRIMARY).unwrap_or(1.0);
        self.native_adapters
            .with_ios_bridge(WindowId::PRIMARY, |bridge| {
                bridge.set_scale_factor(scale);
                (0..bridge.accessibility_element_count())
                    .filter_map(|i| bridge.accessibility_element_at(i).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Hit-tests the iOS `UIAccessibility` tree at logical point `(x, y)`.
    #[cfg(all(target_os = "ios", feature = "accessibility"))]
    pub fn ios_accessibility_hit_test(
        &self,
        x: f32,
        y: f32,
    ) -> Option<crate::ios_backend::accessibility::IosAccessibilityElementData> {
        let scale = self.scale_factor(WindowId::PRIMARY).unwrap_or(1.0);
        self.native_adapters
            .with_ios_bridge(WindowId::PRIMARY, |bridge| {
                bridge.set_scale_factor(scale);
                bridge.hit_test_point(x, y).cloned()
            })?
    }

    /// Dispatches VoiceOver `accessibilityActivate` on `node_id` into the AccessKit action queue.
    #[cfg(all(target_os = "ios", feature = "accessibility"))]
    pub fn ios_accessibility_perform_activate(&self, node_id: u64) -> bool {
        let req = self
            .native_adapters
            .with_ios_bridge(WindowId::PRIMARY, |bridge| bridge.perform_activate(node_id))
            .flatten();
        if let Some(request) = req {
            self.native_adapters
                .enqueue_mobile_action(WindowId::PRIMARY, request);
            return true;
        }
        false
    }

    /// Dispatches VoiceOver `accessibilityIncrement` on `node_id` into the AccessKit action queue.
    #[cfg(all(target_os = "ios", feature = "accessibility"))]
    pub fn ios_accessibility_perform_increment(&self, node_id: u64) -> bool {
        let req = self
            .native_adapters
            .with_ios_bridge(WindowId::PRIMARY, |bridge| {
                bridge.perform_increment(node_id)
            })
            .flatten();
        if let Some(request) = req {
            self.native_adapters
                .enqueue_mobile_action(WindowId::PRIMARY, request);
            return true;
        }
        false
    }

    /// Dispatches VoiceOver `accessibilityDecrement` on `node_id` into the AccessKit action queue.
    #[cfg(all(target_os = "ios", feature = "accessibility"))]
    pub fn ios_accessibility_perform_decrement(&self, node_id: u64) -> bool {
        let req = self
            .native_adapters
            .with_ios_bridge(WindowId::PRIMARY, |bridge| {
                bridge.perform_decrement(node_id)
            })
            .flatten();
        if let Some(request) = req {
            self.native_adapters
                .enqueue_mobile_action(WindowId::PRIMARY, request);
            return true;
        }
        false
    }

    /// Feeds an iOS `UITouch` sample into the backend queue.
    #[cfg(target_os = "ios")]
    pub fn push_ios_touch(
        &self,
        touch_id: i32,
        phase: TouchPhase,
        x_points: f32,
        y_points: f32,
        pressure: f32,
        timestamp_ms: u64,
    ) {
        if let Some(ios) = &self.ios {
            ios.push_touch(touch_id, phase, x_points, y_points, pressure, timestamp_ms);
        }
    }

    /// Feeds an iOS lifecycle transition into the backend queue.
    #[cfg(target_os = "ios")]
    pub fn push_ios_lifecycle(&self, state: AppLifecycleState) {
        if let Some(ios) = &self.ios {
            ios.push_lifecycle(state);
        }
    }

    /// Updates iOS safe-area and soft-keyboard insets (in logical points).
    #[cfg(target_os = "ios")]
    pub fn push_ios_insets(&self, safe_area: WindowInsets, keyboard: WindowInsets) {
        if let Some(ios) = &self.ios {
            ios.set_insets(WindowId::PRIMARY, safe_area, keyboard);
        }
    }

    /// Updates the iOS window logical dimensions and display scale, resizing the `CAMetalLayer`.
    #[cfg(target_os = "ios")]
    pub fn push_ios_resize(&self, logical_w: u32, logical_h: u32, scale_factor: f32) {
        if let Some(ios) = &self.ios {
            ios.push_resize(logical_w, logical_h, scale_factor);
        }
    }

    /// Queries a GL string (e.g. `GL_RENDERER` = `0x1F01`, `GL_VERSION` = `0x1F02`)
    /// using the active OpenGL context.
    pub fn gl_get_string(&self, name_enum: u32) -> Option<String> {
        let ptr = self.gl_proc_address("glGetString");
        if ptr.is_null() {
            return None;
        }
        let gl_get_string: unsafe extern "C" fn(u32) -> *const c_char = unsafe {
            std::mem::transmute::<*const c_void, unsafe extern "C" fn(u32) -> *const c_char>(ptr)
        };
        let cstr_ptr = unsafe { gl_get_string(name_enum) };
        if cstr_ptr.is_null() {
            return None;
        }
        Some(
            unsafe { CStr::from_ptr(cstr_ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    }
}

impl std::fmt::Debug for PlatformApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlatformApp")
            .field("active_backend", &self.active_backend)
            .field("accessibility_mode", &self.accessibility_mode)
            .finish()
    }
}

impl Drop for PlatformApp {
    fn drop(&mut self) {
        if let Some(headless) = &self.headless {
            headless.borrow().wake.shutdown();
        }
        #[cfg(all(
            feature = "accessibility",
            any(target_os = "linux", target_os = "freebsd")
        ))]
        drop(self.atspi_status.take());
        #[cfg(feature = "accessibility")]
        self.native_adapters.clear();
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            #[cfg(feature = "wayland")]
            drop(self.wayland.take());
            #[cfg(feature = "x11")]
            drop(self.x11.take());
            #[cfg(target_os = "freebsd")]
            drop(self.freebsd.take());
        }
        #[cfg(target_os = "windows")]
        drop(self.windows.take());
        #[cfg(target_os = "macos")]
        drop(self.macos.take());
        #[cfg(target_os = "android")]
        if let Some(android) = self.android.take() {
            android.shutdown();
        }
        #[cfg(target_os = "ios")]
        if let Some(ios) = self.ios.take() {
            ios.shutdown();
        }
        self.handle_state.borrow_mut().alive = false;
        self.text_state.borrow_mut().mark_shut_down();
        LIFECYCLE_STATE.store(STATE_SHUT_DOWN, Ordering::Release);
    }
}

/// Shared callback-driven mobile host abstractions compatible with iOS `UIApplicationMain`
/// (`CADisplayLink` / `UIApplicationDelegate`) and Android `NativeActivity` / `GameActivity`
/// (`ANativeWindow` / `ALooper` / `Choreographer`) without changing desktop pull-driven
/// [`crate::PlatformApp`] semantics.
pub mod mobile {
    use std::collections::HashMap;

    use crate::app::PlatformApp;
    use crate::error::Result;
    use crate::types::{AppLifecycleState, PlatformEvent, TouchPhase, WindowId, WindowInsets};

    /// Callback interface implemented by mobile/embedded applications whose run loop is owned by
    /// the OS (`UIApplicationMain` on iOS or `NativeActivity`/`GameActivity` on Android).
    ///
    /// Every callback receives `&mut PlatformApp` so handlers can open a [`crate::Renderer2D::frame`]
    /// and update [`PlatformApp::accessibility_tree`] directly inside `on_frame`/`on_event`.
    pub trait MobileAppHandler {
        /// Invoked on mobile lifecycle transitions (`Created`, `Started`, `Resumed`, `Paused`,
        /// `Stopped`, `LowMemory`, `Destroyed`).
        fn on_lifecycle(&mut self, _app: &mut PlatformApp, _state: AppLifecycleState) {}

        /// Invoked when the native rendering surface (`ANativeWindow` or `CAMetalLayer`) becomes
        /// available for drawing.
        fn on_surface_created(&mut self, _app: &mut PlatformApp, _window_id: WindowId) {}

        /// Invoked before the native rendering surface is torn down. Callers should stop rendering
        /// and notify [`crate::Renderer2D::notify_context_lost`] when the graphics context is gone.
        fn on_surface_destroyed(&mut self, _app: &mut PlatformApp, _window_id: WindowId) {}

        /// Invoked for every platform event (touch, IME, insets, resize, accessibility actions).
        fn on_event(&mut self, _app: &mut PlatformApp, _event: PlatformEvent) {}

        /// Invoked on each display refresh tick (`CADisplayLink` / `Choreographer`) while the app is
        /// resumed and has a live rendering surface.
        fn on_frame(&mut self, _app: &mut PlatformApp, _window_id: WindowId, _timestamp_ns: u64) {}
    }

    /// Callback-driven mobile host bridging OS-owned lifecycle, surface, input, and vsync callbacks
    /// onto a [`PlatformApp`] and [`MobileAppHandler`].
    pub struct MobileCallbackHost<H: MobileAppHandler> {
        app: PlatformApp,
        handler: H,
        lifecycle: AppLifecycleState,
        surface_ready: bool,
        primary_window: WindowId,
    }

    impl<H: MobileAppHandler> MobileCallbackHost<H> {
        /// Wraps an initialized [`PlatformApp`] and handler for callback-driven execution.
        pub fn new(app: PlatformApp, handler: H) -> Self {
            Self {
                app,
                handler,
                lifecycle: AppLifecycleState::Created,
                surface_ready: false,
                primary_window: WindowId::PRIMARY,
            }
        }

        pub fn app(&self) -> &PlatformApp {
            &self.app
        }

        pub fn app_mut(&mut self) -> &mut PlatformApp {
            &mut self.app
        }

        pub fn handler(&self) -> &H {
            &self.handler
        }

        pub fn handler_mut(&mut self) -> &mut H {
            &mut self.handler
        }

        pub fn lifecycle_state(&self) -> AppLifecycleState {
            self.lifecycle
        }

        pub fn is_surface_ready(&self) -> bool {
            self.surface_ready
        }

        /// Dispatches a lifecycle transition from the OS host (`onStart`, `onResume`, `onPause`,
        /// `applicationDidBecomeActive`, `applicationDidEnterBackground`, etc.) through the
        /// backend event queue and drains it immediately so every event is delivered once.
        pub fn dispatch_lifecycle(&mut self, state: AppLifecycleState) {
            if self.app.push_mobile_lifecycle(state) {
                let _ = self.drain_events();
            } else {
                self.dispatch_single_event(PlatformEvent::AppLifecycleChanged { state });
            }
        }

        /// Dispatches native surface creation through the backend event queue and drains it.
        ///
        /// Hosts that already call `attach_android_native_window` or `attach_ios_metal_layer`
        /// should call [`Self::drain_events`] or [`Self::dispatch_frame`] instead of calling this
        /// a second time, because attaching the surface already queues [`PlatformEvent::SurfaceCreated`].
        pub fn dispatch_surface_created(&mut self, window_id: WindowId) {
            if self.app.push_mobile_surface(window_id, true) {
                let _ = self.drain_events();
            } else {
                self.dispatch_single_event(PlatformEvent::SurfaceCreated { window_id });
            }
        }

        /// Dispatches native surface teardown through the backend event queue and drains it.
        pub fn dispatch_surface_destroyed(&mut self, window_id: WindowId) {
            if self.app.push_mobile_surface(window_id, false) {
                let _ = self.drain_events();
            } else {
                self.dispatch_single_event(PlatformEvent::SurfaceDestroyed { window_id });
            }
        }

        /// Updates safe-area and soft-keyboard insets through the backend event queue and drains
        /// immediately, delivering both [`PlatformEvent::InsetsChanged`] and any resulting
        /// [`PlatformEvent::SoftKeyboardChanged`] exactly once.
        pub fn dispatch_insets(
            &mut self,
            window_id: WindowId,
            safe_area_insets: WindowInsets,
            keyboard_insets: WindowInsets,
        ) {
            if self
                .app
                .push_mobile_insets(window_id, safe_area_insets, keyboard_insets)
            {
                let _ = self.drain_events();
            } else {
                self.dispatch_single_event(PlatformEvent::InsetsChanged {
                    window_id,
                    safe_area_insets,
                    keyboard_insets,
                });
            }
        }

        fn dispatch_single_event(&mut self, ev: PlatformEvent) {
            match ev {
                PlatformEvent::AppLifecycleChanged { state } => {
                    self.lifecycle = state;
                    self.handler.on_lifecycle(&mut self.app, state);
                }
                PlatformEvent::SurfaceCreated { window_id } => {
                    self.primary_window = window_id;
                    self.surface_ready = true;
                    self.handler.on_surface_created(&mut self.app, window_id);
                }
                PlatformEvent::SurfaceDestroyed { window_id } => {
                    if self.primary_window == window_id {
                        self.surface_ready = false;
                    }
                    self.handler.on_surface_destroyed(&mut self.app, window_id);
                }
                _ => {}
            }
            self.handler.on_event(&mut self.app, ev);
        }

        /// Drains pending backend events from [`PlatformApp::poll_platform_events`], updating
        /// host lifecycle/surface state from the single backend event stream and invoking
        /// `on_lifecycle`, `on_surface_created`, `on_surface_destroyed`, and `on_event`.
        pub fn drain_events(&mut self) -> Result<usize> {
            let events = self.app.poll_platform_events()?;
            let count = events.len();
            for ev in events {
                self.dispatch_single_event(ev);
            }
            Ok(count)
        }

        /// Drives one display-link / Choreographer frame tick: drains pending events and invokes
        /// [`MobileAppHandler::on_frame`] when the app is active (`Started` or `Resumed`) and a
        /// rendering surface is ready.
        pub fn dispatch_frame(&mut self, timestamp_ns: u64) -> Result<bool> {
            let _ = self.drain_events()?;
            let can_draw = self.surface_ready
                && matches!(
                    self.lifecycle,
                    AppLifecycleState::Started | AppLifecycleState::Resumed
                );
            if can_draw {
                self.handler
                    .on_frame(&mut self.app, self.primary_window, timestamp_ns);
            }
            Ok(can_draw)
        }

        /// Consumes the host and returns `(app, handler)`.
        pub fn into_inner(self) -> (PlatformApp, H) {
            (self.app, self.handler)
        }
    }

    /// Per-contact state tracked by [`MobileTouchTracker`].
    #[derive(Debug, Copy, Clone)]
    struct ActiveTouch {
        x: f32,
        y: f32,
    }

    /// Multi-touch normalizer shared by Android (`AMotionEvent`) and iOS (`UITouch`) backends.
    ///
    /// Tracks per-pointer previous coordinates to synthesize accurate `(delta_x, delta_y)` values,
    /// detects double taps within a configurable time/distance window, and emits canonical
    /// [`PlatformEvent::TouchStart`]/[`PlatformEvent::TouchMove`]/[`PlatformEvent::TouchEnd`]/
    /// [`PlatformEvent::TouchCancel`] events.
    #[derive(Debug, Default)]
    pub struct MobileTouchTracker {
        active: HashMap<i32, ActiveTouch>,
        last_tap_ms: Option<u64>,
        last_tap_pos: Option<(f32, f32)>,
    }

    impl MobileTouchTracker {
        const DOUBLE_TAP_WINDOW_MS: u64 = 320;
        const DOUBLE_TAP_MAX_DIST_SQ: f32 = 36.0 * 36.0;

        pub fn new() -> Self {
            Self::default()
        }

        pub fn active_count(&self) -> usize {
            self.active.len()
        }

        /// Translates a raw touch contact sample into canonical [`PlatformEvent`]s.
        #[allow(clippy::too_many_arguments)]
        pub fn record(
            &mut self,
            window_id: WindowId,
            touch_id: i32,
            phase: TouchPhase,
            x: f32,
            y: f32,
            pressure: f32,
            timestamp_ms: u64,
            out: &mut Vec<PlatformEvent>,
        ) {
            match phase {
                TouchPhase::Start => {
                    let double_tap = match (self.last_tap_ms, self.last_tap_pos) {
                        (Some(prev_ms), Some((px, py))) => {
                            let dt = timestamp_ms.saturating_sub(prev_ms);
                            let dx = x - px;
                            let dy = y - py;
                            dt <= Self::DOUBLE_TAP_WINDOW_MS
                                && (dx * dx + dy * dy) <= Self::DOUBLE_TAP_MAX_DIST_SQ
                        }
                        _ => false,
                    };
                    if double_tap {
                        self.last_tap_ms = None;
                        self.last_tap_pos = None;
                    } else {
                        self.last_tap_ms = Some(timestamp_ms);
                        self.last_tap_pos = Some((x, y));
                    }
                    self.active.insert(touch_id, ActiveTouch { x, y });
                    out.push(PlatformEvent::TouchStart {
                        window_id,
                        touch_id,
                        x,
                        y,
                        pressure,
                        double_tap,
                    });
                }
                TouchPhase::Move => {
                    let (delta_x, delta_y) = match self.active.get_mut(&touch_id) {
                        Some(prev) => {
                            let dx = x - prev.x;
                            let dy = y - prev.y;
                            prev.x = x;
                            prev.y = y;
                            (dx, dy)
                        }
                        None => {
                            self.active.insert(touch_id, ActiveTouch { x, y });
                            (0.0, 0.0)
                        }
                    };
                    out.push(PlatformEvent::TouchMove {
                        window_id,
                        touch_id,
                        x,
                        y,
                        delta_x,
                        delta_y,
                        pressure,
                    });
                }
                TouchPhase::End => {
                    self.active.remove(&touch_id);
                    out.push(PlatformEvent::TouchEnd {
                        window_id,
                        touch_id,
                        x,
                        y,
                    });
                }
                TouchPhase::Cancel => {
                    self.active.remove(&touch_id);
                    out.push(PlatformEvent::TouchCancel {
                        window_id,
                        touch_id,
                        x,
                        y,
                    });
                }
            }
        }

        /// Cancels all currently active touches (e.g. when the app pauses or loses focus).
        pub fn cancel_all(&mut self, window_id: WindowId, out: &mut Vec<PlatformEvent>) {
            let mut entries: Vec<(i32, ActiveTouch)> = self.active.drain().collect();
            entries.sort_by_key(|(id, _)| *id);
            for (touch_id, pos) in entries {
                out.push(PlatformEvent::TouchCancel {
                    window_id,
                    touch_id,
                    x: pos.x,
                    y: pos.y,
                });
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn touch_tracker_emits_start_move_end_cancel_and_double_tap() {
            let mut tracker = MobileTouchTracker::new();
            let mut events = Vec::new();
            let w = WindowId::PRIMARY;

            tracker.record(
                w,
                1,
                TouchPhase::Start,
                100.0,
                200.0,
                0.8,
                1000,
                &mut events,
            );
            tracker.record(w, 1, TouchPhase::Move, 112.5, 204.0, 0.9, 1016, &mut events);
            tracker.record(w, 1, TouchPhase::End, 112.5, 204.0, 0.0, 1050, &mut events);
            // Second tap within 320ms and 36px -> double_tap = true
            tracker.record(
                w,
                2,
                TouchPhase::Start,
                104.0,
                203.0,
                0.7,
                1180,
                &mut events,
            );
            tracker.cancel_all(w, &mut events);

            assert_eq!(tracker.active_count(), 0);
            assert_eq!(events.len(), 5);
            assert_eq!(
                events[0],
                PlatformEvent::TouchStart {
                    window_id: w,
                    touch_id: 1,
                    x: 100.0,
                    y: 200.0,
                    pressure: 0.8,
                    double_tap: false,
                }
            );
            assert_eq!(
                events[1],
                PlatformEvent::TouchMove {
                    window_id: w,
                    touch_id: 1,
                    x: 112.5,
                    y: 204.0,
                    delta_x: 12.5,
                    delta_y: 4.0,
                    pressure: 0.9,
                }
            );
            assert_eq!(
                events[2],
                PlatformEvent::TouchEnd {
                    window_id: w,
                    touch_id: 1,
                    x: 112.5,
                    y: 204.0,
                }
            );
            assert_eq!(
                events[3],
                PlatformEvent::TouchStart {
                    window_id: w,
                    touch_id: 2,
                    x: 104.0,
                    y: 203.0,
                    pressure: 0.7,
                    double_tap: true,
                }
            );
            assert_eq!(
                events[4],
                PlatformEvent::TouchCancel {
                    window_id: w,
                    touch_id: 2,
                    x: 104.0,
                    y: 203.0,
                }
            );
        }
    }
}
