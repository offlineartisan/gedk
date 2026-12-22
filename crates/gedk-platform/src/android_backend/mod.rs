//! Pure-Rust Android platform backend (`ANativeWindow` + `ALooper` + `EGL` + `GLES 3.0` + JNI
//! soft-keyboard IME + `AccessibilityNodeProvider`).
//!
//! Pure-Rust keycode/motion/IME/insets translators and the `AccessibilityNodeProvider` virtual
//! tree live in cross-platform modules so their unit tests execute on Linux as well as Android.

#[cfg(feature = "accessibility")]
pub mod accessibility;

#[cfg(target_os = "android")]
pub(crate) mod egl;

use crate::mobile::MobileTouchTracker;
use crate::types::{
    AppLifecycleState, KeyLocation, Modifiers, PlatformEvent, SoftKeyboardConfig,
    SoftKeyboardReturnKey, SoftKeyboardType, TouchPhase, WindowId, WindowInsets, WindowMetrics,
};

// Android AMotionEvent action constants.
pub const AMOTION_EVENT_ACTION_MASK: i32 = 0xff;
pub const AMOTION_EVENT_ACTION_DOWN: i32 = 0;
pub const AMOTION_EVENT_ACTION_UP: i32 = 1;
pub const AMOTION_EVENT_ACTION_MOVE: i32 = 2;
pub const AMOTION_EVENT_ACTION_CANCEL: i32 = 3;
pub const AMOTION_EVENT_ACTION_POINTER_DOWN: i32 = 5;
pub const AMOTION_EVENT_ACTION_POINTER_UP: i32 = 6;

// Android AKeyEvent meta masks.
pub const AMETA_ALT_ON: u32 = 0x02;
pub const AMETA_SHIFT_ON: u32 = 0x01;
pub const AMETA_CTRL_ON: u32 = 0x1000;
pub const AMETA_META_ON: u32 = 0x10000;

/// Maps an Android `AMotionEvent` masked action code to [`TouchPhase`].
pub fn android_motion_action_to_phase(action: i32) -> Option<TouchPhase> {
    match action & AMOTION_EVENT_ACTION_MASK {
        AMOTION_EVENT_ACTION_DOWN | AMOTION_EVENT_ACTION_POINTER_DOWN => Some(TouchPhase::Start),
        AMOTION_EVENT_ACTION_MOVE => Some(TouchPhase::Move),
        AMOTION_EVENT_ACTION_UP | AMOTION_EVENT_ACTION_POINTER_UP => Some(TouchPhase::End),
        AMOTION_EVENT_ACTION_CANCEL => Some(TouchPhase::Cancel),
        _ => None,
    }
}

/// Maps Android `AMETA_*` flags into [`Modifiers`].
pub fn android_meta_to_modifiers(meta: u32) -> Modifiers {
    let mut m = Modifiers::empty();
    if meta & AMETA_SHIFT_ON != 0 {
        m |= Modifiers::SHIFT;
    }
    if meta & AMETA_CTRL_ON != 0 {
        m |= Modifiers::CTRL;
    }
    if meta & AMETA_ALT_ON != 0 {
        m |= Modifiers::ALT;
    }
    if meta & AMETA_META_ON != 0 {
        m |= Modifiers::META;
    }
    m
}

/// Maps Android `AKEYCODE_*` values to canonical `gedk-platform` keycodes and locations.
pub fn android_keycode_to_canonical(akeycode: i32) -> (u32, KeyLocation) {
    const SPECIAL: u32 = 1 << 22;
    match akeycode {
        // 0..9 (AKEYCODE_0 = 7 .. AKEYCODE_9 = 16)
        7..=16 => (
            b'0' as u32 + (akeycode - 7) as u32,
            KeyLocation::Unspecified,
        ),
        // A..Z (AKEYCODE_A = 29 .. AKEYCODE_Z = 54)
        29..=54 => (
            b'A' as u32 + (akeycode - 29) as u32,
            KeyLocation::Unspecified,
        ),
        62 => (0x20, KeyLocation::Unspecified), // SPACE
        111 | 4 => (SPECIAL | 0x01, KeyLocation::Unspecified), // ESCAPE / BACK
        61 => (SPECIAL | 0x02, KeyLocation::Unspecified), // TAB
        67 => (SPECIAL | 0x04, KeyLocation::Unspecified), // DEL (Backspace)
        66 | 160 => (SPECIAL | 0x05, KeyLocation::Unspecified), // ENTER / NUMPAD_ENTER
        124 => (SPECIAL | 0x07, KeyLocation::Unspecified), // INSERT
        112 => (SPECIAL | 0x08, KeyLocation::Unspecified), // FORWARD_DEL
        122 => (SPECIAL | 0x0D, KeyLocation::Unspecified), // MOVE_HOME
        123 => (SPECIAL | 0x0E, KeyLocation::Unspecified), // MOVE_END
        21 => (SPECIAL | 0x0F, KeyLocation::Unspecified), // DPAD_LEFT
        19 => (SPECIAL | 0x10, KeyLocation::Unspecified), // DPAD_UP
        22 => (SPECIAL | 0x11, KeyLocation::Unspecified), // DPAD_RIGHT
        20 => (SPECIAL | 0x12, KeyLocation::Unspecified), // DPAD_DOWN
        92 => (SPECIAL | 0x13, KeyLocation::Unspecified), // PAGE_UP
        93 => (SPECIAL | 0x14, KeyLocation::Unspecified), // PAGE_DOWN
        59 => (SPECIAL | 0x15, KeyLocation::Left), // SHIFT_LEFT
        60 => (SPECIAL | 0x15, KeyLocation::Right), // SHIFT_RIGHT
        113 => (SPECIAL | 0x16, KeyLocation::Left), // CTRL_LEFT
        114 => (SPECIAL | 0x16, KeyLocation::Right), // CTRL_RIGHT
        117 => (SPECIAL | 0x17, KeyLocation::Left), // META_LEFT
        118 => (SPECIAL | 0x17, KeyLocation::Right), // META_RIGHT
        57 => (SPECIAL | 0x18, KeyLocation::Left), // ALT_LEFT
        58 => (SPECIAL | 0x18, KeyLocation::Right), // ALT_RIGHT
        // F1..F12 (AKEYCODE_F1 = 131 .. AKEYCODE_F12 = 142)
        131..=142 => (
            SPECIAL | (0x1C + (akeycode - 131) as u32),
            KeyLocation::Unspecified,
        ),
        other => (other.max(0) as u32, KeyLocation::Unspecified),
    }
}

/// Maps [`SoftKeyboardConfig`] into Android `(InputType, EditorInfo.imeOptions)` bitmasks.
pub fn soft_keyboard_to_android_input_type(config: SoftKeyboardConfig) -> (i32, i32) {
    const TYPE_CLASS_TEXT: i32 = 0x0001;
    const TYPE_CLASS_NUMBER: i32 = 0x0002;
    const TYPE_TEXT_VARIATION_URI: i32 = 0x0010;
    const TYPE_TEXT_VARIATION_EMAIL_ADDRESS: i32 = 0x0020;
    const TYPE_TEXT_VARIATION_PASSWORD: i32 = 0x0080;
    const TYPE_TEXT_FLAG_AUTO_CORRECT: i32 = 0x8000;
    const TYPE_TEXT_FLAG_NO_SUGGESTIONS: i32 = 0x80000;
    const TYPE_TEXT_FLAG_MULTI_LINE: i32 = 0x20000;
    const TYPE_NUMBER_FLAG_DECIMAL: i32 = 0x2000;

    let mut input_type = match config.keyboard_type {
        SoftKeyboardType::Default | SoftKeyboardType::Ascii | SoftKeyboardType::Search => {
            TYPE_CLASS_TEXT
        }
        SoftKeyboardType::Number => TYPE_CLASS_NUMBER,
        SoftKeyboardType::Decimal => TYPE_CLASS_NUMBER | TYPE_NUMBER_FLAG_DECIMAL,
        SoftKeyboardType::Url => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_URI,
        SoftKeyboardType::Email => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_EMAIL_ADDRESS,
        SoftKeyboardType::Password => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_PASSWORD,
    };
    if input_type & TYPE_CLASS_TEXT != 0 {
        if config.multiline {
            input_type |= TYPE_TEXT_FLAG_MULTI_LINE;
        }
        if config.autocorrect && config.keyboard_type != SoftKeyboardType::Password {
            input_type |= TYPE_TEXT_FLAG_AUTO_CORRECT;
        } else {
            input_type |= TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        }
    }
    let ime_action = match config.return_key {
        SoftKeyboardReturnKey::Default => 0, // IME_ACTION_UNSPECIFIED
        SoftKeyboardReturnKey::Go => 2,      // IME_ACTION_GO
        SoftKeyboardReturnKey::Search => 3,  // IME_ACTION_SEARCH
        SoftKeyboardReturnKey::Send => 4,    // IME_ACTION_SEND
        SoftKeyboardReturnKey::Next => 5,    // IME_ACTION_NEXT
        SoftKeyboardReturnKey::Done => 6,    // IME_ACTION_DONE
    };
    (input_type, ime_action)
}

/// Pure-Rust Android activity window state shared between unit tests and the Android runtime.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) struct AndroidWindowState {
    pub physical_size: (u32, u32),
    pub scale_factor: f32,
    pub safe_area_insets: WindowInsets,
    pub keyboard_insets: WindowInsets,
    pub focused: bool,
    pub surface_ready: bool,
    pub soft_keyboard_visible: bool,
    pub lifecycle: AppLifecycleState,
    pub touch_tracker: MobileTouchTracker,
    pub events: Vec<PlatformEvent>,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl AndroidWindowState {
    pub fn new(width: u32, height: u32, scale_factor: f32) -> Self {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        Self {
            physical_size: (width.max(1), height.max(1)),
            scale_factor: scale,
            safe_area_insets: WindowInsets::ZERO,
            keyboard_insets: WindowInsets::ZERO,
            focused: true,
            surface_ready: false,
            soft_keyboard_visible: false,
            lifecycle: AppLifecycleState::Created,
            touch_tracker: MobileTouchTracker::new(),
            events: Vec::new(),
        }
    }

    pub fn metrics(&self) -> WindowMetrics {
        let scale = self.scale_factor.max(0.5);
        let logical_size = (
            ((self.physical_size.0 as f32 / scale).round() as u32).max(1),
            ((self.physical_size.1 as f32 / scale).round() as u32).max(1),
        );
        WindowMetrics {
            physical_size: self.physical_size,
            logical_size,
            scale_factor: scale,
            safe_area_insets: self.safe_area_insets,
            keyboard_insets: self.keyboard_insets,
        }
    }

    pub fn on_resize(&mut self, phys_w: u32, phys_h: u32, scale_factor: f32) {
        let old = self.metrics();
        self.physical_size = (phys_w.max(1), phys_h.max(1));
        if scale_factor.is_finite() && scale_factor > 0.0 {
            self.scale_factor = scale_factor;
        }
        let m = self.metrics();
        if (m.scale_factor - old.scale_factor).abs() > 0.0001 {
            self.events.push(PlatformEvent::WindowScaleChanged {
                window_id: WindowId::PRIMARY,
                physical_size: m.physical_size,
                logical_size: m.logical_size,
                scale_factor: m.scale_factor,
            });
        }
        if m.physical_size != old.physical_size || m.logical_size != old.logical_size {
            self.events.push(PlatformEvent::WindowResized {
                window_id: WindowId::PRIMARY,
                physical_size: m.physical_size,
                logical_size: m.logical_size,
                scale_factor: m.scale_factor,
            });
        }
    }

    pub fn on_insets(&mut self, safe_area: WindowInsets, keyboard: WindowInsets) {
        self.safe_area_insets = safe_area;
        self.keyboard_insets = keyboard;
        let visible = keyboard.bottom > 0.0;
        let kb_changed = visible != self.soft_keyboard_visible;
        self.soft_keyboard_visible = visible;
        self.events.push(PlatformEvent::InsetsChanged {
            window_id: WindowId::PRIMARY,
            safe_area_insets: safe_area,
            keyboard_insets: keyboard,
        });
        if kb_changed {
            self.events.push(PlatformEvent::SoftKeyboardChanged {
                window_id: WindowId::PRIMARY,
                visible,
                height: keyboard.bottom,
            });
        }
    }

    pub fn on_touch(
        &mut self,
        touch_id: i32,
        action: i32,
        phys_x: f32,
        phys_y: f32,
        pressure: f32,
        timestamp_ms: u64,
    ) {
        let Some(phase) = android_motion_action_to_phase(action) else {
            return;
        };
        let inv = 1.0 / self.scale_factor.max(0.5);
        self.touch_tracker.record(
            WindowId::PRIMARY,
            touch_id,
            phase,
            phys_x * inv,
            phys_y * inv,
            pressure,
            timestamp_ms,
            &mut self.events,
        );
    }

    pub fn on_key(
        &mut self,
        akeycode: i32,
        meta: u32,
        pressed: bool,
        repeat: i32,
        unicode: Option<char>,
    ) {
        let (keycode, location) = android_keycode_to_canonical(akeycode);
        let modifiers = android_meta_to_modifiers(meta);
        self.events.push(PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode,
            physical_keycode: akeycode.max(0) as u32,
            unicode,
            location,
            pressed,
            echo: repeat > 0,
            modifiers,
        });
        if pressed
            && let Some(ch) = unicode
            && !ch.is_control()
        {
            self.events.push(PlatformEvent::TextInput {
                window_id: WindowId::PRIMARY,
                text: ch.to_string(),
            });
        }
    }

    pub fn on_ime_preedit(&mut self, text: String, cursor_start: i32, cursor_end: i32) {
        self.events.push(PlatformEvent::ImePreedit {
            window_id: WindowId::PRIMARY,
            text,
            cursor_start,
            cursor_end,
        });
    }

    pub fn on_ime_commit(&mut self, text: String) {
        self.events.push(PlatformEvent::ImeCommit {
            window_id: WindowId::PRIMARY,
            text,
        });
    }

    pub fn on_lifecycle(&mut self, state: AppLifecycleState) {
        self.lifecycle = state;
        if matches!(
            state,
            AppLifecycleState::Paused | AppLifecycleState::Stopped
        ) {
            self.touch_tracker
                .cancel_all(WindowId::PRIMARY, &mut self.events);
        }
        self.events
            .push(PlatformEvent::AppLifecycleChanged { state });
    }
}

#[cfg(target_os = "android")]
mod runtime {
    use super::AndroidWindowState;
    use super::egl::AndroidEgl;
    use crate::error::{PlatformError, Result};
    use crate::types::{
        AppLifecycleState, Appearance, DisplayId, DisplayInfo, PlatformConfig, PlatformEvent, Rect,
        SoftKeyboardConfig, WindowId, WindowInsets, WindowMetrics, WindowMode,
    };
    use std::cell::{Cell, RefCell};
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::ptr::null_mut;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    const RTLD_LAZY: c_int = 0x1;
    const RTLD_LOCAL: c_int = 0x0;
    const ALOOPER_POLL_ERROR: c_int = -4;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    type ALooperForThreadFn = unsafe extern "C" fn() -> *mut c_void;
    type ALooperPrepareFn = unsafe extern "C" fn(c_int) -> *mut c_void;
    type ALooperWakeFn = unsafe extern "C" fn(*mut c_void);
    type ALooperPollOnceFn =
        unsafe extern "C" fn(c_int, *mut c_int, *mut c_int, *mut *mut c_void) -> c_int;
    type ANativeWindowGetDimFn = unsafe extern "C" fn(*mut c_void) -> i32;

    struct AndroidLibFns {
        alooper_for_thread: Option<ALooperForThreadFn>,
        alooper_prepare: Option<ALooperPrepareFn>,
        alooper_wake: Option<ALooperWakeFn>,
        alooper_poll_once: Option<ALooperPollOnceFn>,
        anative_window_width: Option<ANativeWindowGetDimFn>,
        anative_window_height: Option<ANativeWindowGetDimFn>,
    }

    impl AndroidLibFns {
        fn load() -> Self {
            let lib = unsafe { dlopen(c"libandroid.so".as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
            if lib.is_null() {
                return Self {
                    alooper_for_thread: None,
                    alooper_prepare: None,
                    alooper_wake: None,
                    alooper_poll_once: None,
                    anative_window_width: None,
                    anative_window_height: None,
                };
            }
            unsafe {
                let load_ptr = |name: &CStr| -> *mut c_void { dlsym(lib, name.as_ptr()) };
                let p_for = load_ptr(c"ALooper_forThread");
                let p_prep = load_ptr(c"ALooper_prepare");
                let p_wake = load_ptr(c"ALooper_wake");
                let p_poll = load_ptr(c"ALooper_pollOnce");
                let p_w = load_ptr(c"ANativeWindow_getWidth");
                let p_h = load_ptr(c"ANativeWindow_getHeight");
                Self {
                    alooper_for_thread: (!p_for.is_null())
                        .then(|| std::mem::transmute::<*mut c_void, ALooperForThreadFn>(p_for)),
                    alooper_prepare: (!p_prep.is_null())
                        .then(|| std::mem::transmute::<*mut c_void, ALooperPrepareFn>(p_prep)),
                    alooper_wake: (!p_wake.is_null())
                        .then(|| std::mem::transmute::<*mut c_void, ALooperWakeFn>(p_wake)),
                    alooper_poll_once: (!p_poll.is_null())
                        .then(|| std::mem::transmute::<*mut c_void, ALooperPollOnceFn>(p_poll)),
                    anative_window_width: (!p_w.is_null())
                        .then(|| std::mem::transmute::<*mut c_void, ANativeWindowGetDimFn>(p_w)),
                    anative_window_height: (!p_h.is_null())
                        .then(|| std::mem::transmute::<*mut c_void, ANativeWindowGetDimFn>(p_h)),
                }
            }
        }
    }

    /// Thread-safe `ALooper_wake` + condvar fallback handle for `EventWaker` on Android.
    pub(crate) struct Wake {
        looper: AtomicPtr<c_void>,
        wake_fn: Option<ALooperWakeFn>,
        closed: AtomicBool,
        state: Mutex<bool>,
        ready: Condvar,
    }

    // SAFETY: `ALooper_wake` is explicitly documented thread-safe by the Android NDK.
    unsafe impl Send for Wake {}
    unsafe impl Sync for Wake {}

    impl Wake {
        fn new(looper: *mut c_void, wake_fn: Option<ALooperWakeFn>) -> Self {
            Self {
                looper: AtomicPtr::new(looper),
                wake_fn,
                closed: AtomicBool::new(false),
                state: Mutex::new(false),
                ready: Condvar::new(),
            }
        }

        pub fn wake(&self) {
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            {
                let mut pending = self.state.lock().unwrap();
                *pending = true;
                self.ready.notify_all();
            }
            let ptr = self.looper.load(Ordering::Acquire);
            if !ptr.is_null()
                && let Some(wake_fn) = self.wake_fn
            {
                unsafe { wake_fn(ptr) };
            }
        }

        fn wait(&self, timeout: Option<Duration>) {
            let pending = self.state.lock().unwrap();
            let mut pending = if let Some(t) = timeout {
                self.ready
                    .wait_timeout_while(pending, t, |p| !*p && !self.closed.load(Ordering::Acquire))
                    .unwrap()
                    .0
            } else {
                self.ready
                    .wait_while(pending, |p| !*p && !self.closed.load(Ordering::Acquire))
                    .unwrap()
            };
            *pending = false;
        }

        fn shutdown(&self) {
            self.closed.store(true, Ordering::Release);
            let mut pending = self.state.lock().unwrap();
            *pending = true;
            self.ready.notify_all();
        }
    }

    type SoftKeyboardHandler = Box<dyn Fn(Option<SoftKeyboardConfig>)>;

    /// Native Android display, EGL/GLES 3.0, ALooper, and JNI IME backend.
    pub(crate) struct AndroidBackend {
        egl: AndroidEgl,
        android_fns: AndroidLibFns,
        has_looper: bool,
        state: RefCell<AndroidWindowState>,
        clipboard: RefCell<String>,
        appearance: Cell<Appearance>,
        native_window: Cell<*mut c_void>,
        soft_keyboard_handler: RefCell<Option<SoftKeyboardHandler>>,
        pub wake: Arc<Wake>,
    }

    impl AndroidBackend {
        pub fn new(config: &PlatformConfig) -> Result<Rc<Self>> {
            let egl = AndroidEgl::new()?;
            let android_fns = AndroidLibFns::load();
            let mut looper = android_fns
                .alooper_for_thread
                .map_or(null_mut(), |f| unsafe { f() });
            if looper.is_null()
                && let Some(prepare) = android_fns.alooper_prepare
            {
                looper = unsafe { prepare(0) };
            }
            let has_looper = !looper.is_null();
            let wake = Arc::new(Wake::new(looper, android_fns.alooper_wake));
            Ok(Rc::new(Self {
                egl,
                android_fns,
                has_looper,
                state: RefCell::new(AndroidWindowState::new(config.width, config.height, 1.0)),
                clipboard: RefCell::new(String::new()),
                appearance: Cell::new(Appearance::Unknown),
                native_window: Cell::new(null_mut()),
                soft_keyboard_handler: RefCell::new(None),
                wake,
            }))
        }

        pub fn set_soft_keyboard_handler(&self, handler: SoftKeyboardHandler) {
            *self.soft_keyboard_handler.borrow_mut() = Some(handler);
        }

        /// Attaches an `ANativeWindow*` received from `APP_CMD_INIT_WINDOW` / `SurfaceHolder`.
        ///
        /// # Safety
        /// `native_window` must be a valid non-null `ANativeWindow*`.
        pub unsafe fn attach_native_window(
            &self,
            native_window: *mut c_void,
            scale_factor: f32,
        ) -> Result<()> {
            let (egl_w, egl_h) = unsafe { self.egl.attach_native_window(native_window)? };
            self.native_window.set(native_window);
            let w = self
                .android_fns
                .anative_window_width
                .map_or(egl_w, |f| unsafe { f(native_window) }.max(1) as u32);
            let h = self
                .android_fns
                .anative_window_height
                .map_or(egl_h, |f| unsafe { f(native_window) }.max(1) as u32);
            let mut st = self.state.borrow_mut();
            st.surface_ready = true;
            st.on_resize(w, h, scale_factor);
            st.events.push(PlatformEvent::SurfaceCreated {
                window_id: WindowId::PRIMARY,
            });
            Ok(())
        }

        pub fn detach_native_window(&self) {
            self.egl.detach_native_window();
            self.native_window.set(null_mut());
            let mut st = self.state.borrow_mut();
            st.surface_ready = false;
            st.events.push(PlatformEvent::SurfaceDestroyed {
                window_id: WindowId::PRIMARY,
            });
        }

        pub fn recreate_context(&self) -> Result<()> {
            self.egl.recreate_after_context_loss()?;
            let win = self.native_window.get();
            if !win.is_null() {
                let _ = unsafe { self.egl.attach_native_window(win)? };
            }
            Ok(())
        }

        pub fn metrics(&self, id: WindowId) -> Result<WindowMetrics> {
            if id != WindowId::PRIMARY {
                return Err(PlatformError::InvalidWindow(id.0));
            }
            Ok(self.state.borrow().metrics())
        }

        pub fn set_insets(&self, id: WindowId, safe_area: WindowInsets, keyboard: WindowInsets) {
            if id == WindowId::PRIMARY {
                self.state.borrow_mut().on_insets(safe_area, keyboard);
                self.wake.wake();
            }
        }

        pub fn push_surface_state(&self, ready: bool) {
            let mut st = self.state.borrow_mut();
            st.surface_ready = ready;
            st.events.push(if ready {
                PlatformEvent::SurfaceCreated {
                    window_id: WindowId::PRIMARY,
                }
            } else {
                PlatformEvent::SurfaceDestroyed {
                    window_id: WindowId::PRIMARY,
                }
            });
            self.wake.wake();
        }

        pub fn make_current(&self, id: WindowId) -> Result<()> {
            if id != WindowId::PRIMARY {
                return Err(PlatformError::InvalidWindow(id.0));
            }
            self.egl.make_current()
        }

        pub fn make_any_current(&self) -> Result<()> {
            self.egl.make_current()
        }

        pub fn swap(&self, id: WindowId) -> Result<()> {
            if id != WindowId::PRIMARY {
                return Err(PlatformError::InvalidWindow(id.0));
            }
            self.egl.swap()
        }

        pub fn proc_address(&self, name: &CStr) -> *const c_void {
            self.egl.proc_address(name)
        }

        pub fn set_vsync(&self, enabled: bool) {
            self.egl.set_vsync(enabled);
        }

        pub fn vsync(&self) -> bool {
            self.egl.vsync()
        }

        pub fn show_soft_keyboard(&self, config: SoftKeyboardConfig) {
            if let Some(handler) = self.soft_keyboard_handler.borrow().as_ref() {
                handler(Some(config));
            }
        }

        pub fn hide_soft_keyboard(&self) {
            if let Some(handler) = self.soft_keyboard_handler.borrow().as_ref() {
                handler(None);
            }
        }

        pub fn soft_keyboard_visible(&self) -> bool {
            self.state.borrow().soft_keyboard_visible
        }

        pub fn poll_events(&self) -> Vec<PlatformEvent> {
            if self.has_looper
                && let Some(poll_once) = self.android_fns.alooper_poll_once
            {
                let mut events: c_int = 0;
                let mut data: *mut c_void = null_mut();
                unsafe {
                    let _ = poll_once(0, null_mut(), &mut events, &mut data);
                }
            }
            std::mem::take(&mut self.state.borrow_mut().events)
        }

        /// Blocks until at least one queued event, ALooper fd/wake, or condvar wake arrives,
        /// or `timeout` elapses, without consuming `state.events`.
        pub fn wait(&self, timeout: Option<Duration>) {
            if !self.state.borrow().events.is_empty() {
                return;
            }
            if self.has_looper
                && let Some(poll_once) = self.android_fns.alooper_poll_once
            {
                let ms = timeout.map_or(-1, |d| d.as_millis().min(i32::MAX as u128) as c_int);
                let mut events: c_int = 0;
                let mut data: *mut c_void = null_mut();
                let rc = unsafe { poll_once(ms, null_mut(), &mut events, &mut data) };
                if rc != ALOOPER_POLL_ERROR {
                    return;
                }
            }
            self.wake.wait(timeout);
        }

        pub fn is_focused(&self, id: WindowId) -> Result<bool> {
            if id != WindowId::PRIMARY {
                return Err(PlatformError::InvalidWindow(id.0));
            }
            Ok(self.state.borrow().focused)
        }

        pub fn mode(&self, id: WindowId) -> Result<WindowMode> {
            if id != WindowId::PRIMARY {
                return Err(PlatformError::InvalidWindow(id.0));
            }
            Ok(WindowMode::Fullscreen)
        }

        pub fn clipboard(&self) -> String {
            self.clipboard.borrow().clone()
        }

        pub fn set_clipboard(&self, text: &str) {
            *self.clipboard.borrow_mut() = text.to_string();
        }

        pub fn appearance(&self) -> Appearance {
            self.appearance.get()
        }

        pub fn displays(&self) -> Vec<DisplayInfo> {
            let m = self.state.borrow().metrics();
            let usable = m.usable_rect();
            vec![DisplayInfo {
                id: DisplayId(0),
                is_primary: true,
                bounds: Rect::new(0.0, 0.0, m.logical_size.0 as f32, m.logical_size.1 as f32),
                usable_bounds: usable,
                dpi: (m.scale_factor * 160.0).round() as i32,
                scale: m.scale_factor,
                refresh_rate: 60.0,
            }]
        }

        pub fn push_touch(
            &self,
            touch_id: i32,
            action: i32,
            phys_x: f32,
            phys_y: f32,
            pressure: f32,
            timestamp_ms: u64,
        ) {
            self.state.borrow_mut().on_touch(
                touch_id,
                action,
                phys_x,
                phys_y,
                pressure,
                timestamp_ms,
            );
            self.wake.wake();
        }

        pub fn push_key(
            &self,
            akeycode: i32,
            meta: u32,
            pressed: bool,
            repeat: i32,
            unicode: Option<char>,
        ) {
            self.state
                .borrow_mut()
                .on_key(akeycode, meta, pressed, repeat, unicode);
            self.wake.wake();
        }

        pub fn push_ime_preedit(&self, text: String, cursor_start: i32, cursor_end: i32) {
            self.state
                .borrow_mut()
                .on_ime_preedit(text, cursor_start, cursor_end);
            self.wake.wake();
        }

        pub fn push_ime_commit(&self, text: String) {
            self.state.borrow_mut().on_ime_commit(text);
            self.wake.wake();
        }

        pub fn push_lifecycle(&self, state: AppLifecycleState) {
            self.state.borrow_mut().on_lifecycle(state);
            self.wake.wake();
        }

        pub fn push_resize(&self, phys_w: u32, phys_h: u32, scale_factor: f32) {
            let target = (phys_w.max(1), phys_h.max(1));
            let win = self.native_window.get();
            if !win.is_null() && self.egl.surface_size() != Some(target) {
                // Recreate the EGL window surface when Android rotates or resizes the
                // SurfaceView in-place without surfaceDestroyed, so the very next frame's
                // backbuffer matches the new physical dimensions immediately.
                let _ = unsafe { self.egl.attach_native_window(win) };
            }
            self.state
                .borrow_mut()
                .on_resize(target.0, target.1, scale_factor);
            self.wake.wake();
        }

        pub fn push_appearance(&self, appearance: Appearance) {
            if self.appearance.get() != appearance {
                self.appearance.set(appearance);
                self.state
                    .borrow_mut()
                    .events
                    .push(PlatformEvent::AppearanceChanged { appearance });
                self.wake.wake();
            }
        }

        pub fn shutdown(&self) {
            self.wake.shutdown();
            self.detach_native_window();
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) use runtime::{AndroidBackend, Wake};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Rect;

    #[test]
    fn android_touch_key_insets_and_lifecycle_state_machine() {
        let mut st = AndroidWindowState::new(1080, 2400, 3.0);
        let m = st.metrics();
        assert_eq!(m.physical_size, (1080, 2400));
        assert_eq!(m.logical_size, (360, 800));
        assert_eq!(m.scale_factor, 3.0);

        st.on_insets(
            WindowInsets::new(48.0, 0.0, 24.0, 0.0),
            WindowInsets::new(0.0, 0.0, 280.0, 0.0),
        );
        let usable = st.metrics().usable_rect();
        assert_eq!(usable, Rect::new(0.0, 48.0, 360.0, 472.0));
        assert!(st.soft_keyboard_visible);

        st.on_touch(0, AMOTION_EVENT_ACTION_DOWN, 300.0, 600.0, 0.75, 100);
        st.on_touch(0, AMOTION_EVENT_ACTION_MOVE, 330.0, 615.0, 0.80, 116);
        st.on_touch(0, AMOTION_EVENT_ACTION_UP, 330.0, 615.0, 0.0, 132);
        st.on_key(29, AMETA_CTRL_ON, true, 0, Some('a'));
        st.on_ime_preedit("ni".to_string(), 0, 2);
        st.on_ime_commit("你".to_string());
        st.on_lifecycle(AppLifecycleState::Paused);

        assert!(st.events.iter().any(|e| matches!(
            e,
            PlatformEvent::TouchStart { x, y, .. } if (*x - 100.0).abs() < 0.01 && (*y - 200.0).abs() < 0.01
        )));
        assert!(st.events.iter().any(|e| matches!(
            e,
            PlatformEvent::TouchMove { delta_x, delta_y, .. } if (*delta_x - 10.0).abs() < 0.01 && (*delta_y - 5.0).abs() < 0.01
        )));
        assert!(st.events.iter().any(|e| matches!(
            e,
            PlatformEvent::Key { keycode, modifiers, .. } if *keycode == b'A' as u32 && modifiers.contains(Modifiers::CTRL)
        )));
        assert!(st.events.iter().any(|e| matches!(
            e,
            PlatformEvent::ImeCommit { text, .. } if text == "你"
        )));
        assert!(st.events.iter().any(|e| matches!(
            e,
            PlatformEvent::AppLifecycleChanged {
                state: AppLifecycleState::Paused
            }
        )));

        let (input_type, ime_action) = soft_keyboard_to_android_input_type(SoftKeyboardConfig {
            keyboard_type: SoftKeyboardType::Email,
            return_key: SoftKeyboardReturnKey::Send,
            multiline: false,
            autocorrect: false,
        });
        assert_ne!(input_type & 0x0020, 0);
        assert_eq!(ime_action, 4);
    }
}
