//! Pure-Rust iOS UIKit platform backend (`UIWindow`, `UIView`, `CAMetalLayer`, `CADisplayLink`,
//! `UITouch`, `UITextInput` IME, `UIAccessibility` bridge, and Metal pull-based rendering).
//!
//! Pure-Rust touch/insets/IME/keyboard translators and the `UIAccessibility` mirror compile and
//! run unit tests on Linux as well as iOS.

#[cfg(feature = "accessibility")]
pub mod accessibility;

use crate::mobile::MobileTouchTracker;
use crate::types::{
    AppLifecycleState, PlatformEvent, SoftKeyboardConfig, SoftKeyboardReturnKey, SoftKeyboardType,
    TouchPhase, WindowId, WindowInsets, WindowMetrics,
};

/// Maps [`SoftKeyboardConfig`] to UIKit `(UIKeyboardType, UIReturnKeyType)` raw integer values.
pub fn soft_keyboard_to_uikit(config: SoftKeyboardConfig) -> (isize, isize) {
    // UIKeyboardType raw values from UIKit/UITextInputTraits.h
    let kb_type: isize = match config.keyboard_type {
        SoftKeyboardType::Default => 0,  // UIKeyboardTypeDefault
        SoftKeyboardType::Ascii => 1,    // UIKeyboardTypeASCIICapable
        SoftKeyboardType::Url => 3,      // UIKeyboardTypeURL
        SoftKeyboardType::Number => 4,   // UIKeyboardTypeNumberPad
        SoftKeyboardType::Email => 7,    // UIKeyboardTypeEmailAddress
        SoftKeyboardType::Decimal => 8,  // UIKeyboardTypeDecimalPad
        SoftKeyboardType::Search => 10,  // UIKeyboardTypeWebSearch
        SoftKeyboardType::Password => 1, // ASCIICapable + isSecureTextEntry
    };
    // UIReturnKeyType raw values
    let ret_key: isize = match config.return_key {
        SoftKeyboardReturnKey::Default => 0, // UIReturnKeyDefault
        SoftKeyboardReturnKey::Go => 1,      // UIReturnKeyGo
        SoftKeyboardReturnKey::Next => 4,    // UIReturnKeyNext
        SoftKeyboardReturnKey::Search => 6,  // UIReturnKeySearch
        SoftKeyboardReturnKey::Send => 7,    // UIReturnKeySend
        SoftKeyboardReturnKey::Done => 9,    // UIReturnKeyDone
    };
    (kb_type, ret_key)
}

/// Pure-Rust iOS window, safe-area/keyboard insets, touch, and `UITextInput` IME state machine.
#[allow(dead_code)]
pub(crate) struct IosWindowState {
    pub logical_size: (u32, u32),
    pub scale_factor: f32,
    pub safe_area_insets: WindowInsets,
    pub keyboard_insets: WindowInsets,
    pub focused: bool,
    pub surface_ready: bool,
    pub soft_keyboard_visible: bool,
    pub lifecycle: AppLifecycleState,
    pub marked_text: String,
    pub touch_tracker: MobileTouchTracker,
    pub events: Vec<PlatformEvent>,
}

#[allow(dead_code)]
impl IosWindowState {
    pub fn new(logical_w: u32, logical_h: u32, scale_factor: f32) -> Self {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        Self {
            logical_size: (logical_w.max(1), logical_h.max(1)),
            scale_factor: scale,
            safe_area_insets: WindowInsets::ZERO,
            keyboard_insets: WindowInsets::ZERO,
            focused: true,
            surface_ready: false,
            soft_keyboard_visible: false,
            lifecycle: AppLifecycleState::Created,
            marked_text: String::new(),
            touch_tracker: MobileTouchTracker::new(),
            events: Vec::new(),
        }
    }

    pub fn metrics(&self) -> WindowMetrics {
        let scale = self.scale_factor.max(1.0);
        let physical_size = (
            ((self.logical_size.0 as f32 * scale).round() as u32).max(1),
            ((self.logical_size.1 as f32 * scale).round() as u32).max(1),
        );
        WindowMetrics {
            physical_size,
            logical_size: self.logical_size,
            scale_factor: scale,
            safe_area_insets: self.safe_area_insets,
            keyboard_insets: self.keyboard_insets,
        }
    }

    pub fn on_resize(&mut self, logical_w: u32, logical_h: u32, scale_factor: f32) {
        let old = self.metrics();
        self.logical_size = (logical_w.max(1), logical_h.max(1));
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
        phase: TouchPhase,
        x_points: f32,
        y_points: f32,
        pressure: f32,
        timestamp_ms: u64,
    ) {
        self.touch_tracker.record(
            WindowId::PRIMARY,
            touch_id,
            phase,
            x_points,
            y_points,
            pressure,
            timestamp_ms,
            &mut self.events,
        );
    }

    pub fn on_insert_text(&mut self, text: &str) {
        if !self.marked_text.is_empty() {
            self.marked_text.clear();
            self.events.push(PlatformEvent::ImePreedit {
                window_id: WindowId::PRIMARY,
                text: String::new(),
                cursor_start: 0,
                cursor_end: 0,
            });
        }
        self.events.push(PlatformEvent::ImeCommit {
            window_id: WindowId::PRIMARY,
            text: text.to_string(),
        });
    }

    pub fn on_set_marked_text(
        &mut self,
        text: &str,
        selected_utf16_start: usize,
        selected_utf16_len: usize,
    ) {
        self.marked_text = text.to_string();
        let start = utf16_to_char_idx(text, selected_utf16_start) as i32;
        let end = utf16_to_char_idx(
            text,
            selected_utf16_start.saturating_add(selected_utf16_len),
        ) as i32;
        self.events.push(PlatformEvent::ImePreedit {
            window_id: WindowId::PRIMARY,
            text: text.to_string(),
            cursor_start: start,
            cursor_end: end,
        });
    }

    pub fn on_unmark_text(&mut self) {
        if !self.marked_text.is_empty() {
            let committed = std::mem::take(&mut self.marked_text);
            self.events.push(PlatformEvent::ImePreedit {
                window_id: WindowId::PRIMARY,
                text: String::new(),
                cursor_start: 0,
                cursor_end: 0,
            });
            self.events.push(PlatformEvent::ImeCommit {
                window_id: WindowId::PRIMARY,
                text: committed,
            });
        }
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

#[allow(dead_code)]
fn utf16_to_char_idx(text: &str, utf16_offset: usize) -> usize {
    let mut u16_pos = 0usize;
    let mut chars = 0usize;
    for ch in text.chars() {
        if u16_pos >= utf16_offset {
            break;
        }
        u16_pos += ch.len_utf16();
        chars += 1;
    }
    chars
}

#[cfg(target_os = "ios")]
mod runtime {
    use super::IosWindowState;
    use crate::error::{PlatformError, Result};
    use crate::metal_layer;
    use crate::types::{
        AppLifecycleState, Appearance, DisplayId, DisplayInfo, PlatformConfig, PlatformEvent, Rect,
        SoftKeyboardConfig, TouchPhase, WindowId, WindowInsets, WindowMetrics, WindowMode,
    };
    use objc2::MainThreadMarker;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::ProtocolObject;
    use objc2_foundation::NSString;
    use objc2_metal::MTLDevice;
    use objc2_quartz_core::CAMetalLayer;
    use objc2_ui_kit::{UIPasteboard, UIScreen, UITraitEnvironment, UIUserInterfaceStyle};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    /// Thread-safe wake handle for iOS run-loop integration.
    pub(crate) struct Wake {
        closed: AtomicBool,
        state: Mutex<bool>,
        ready: Condvar,
    }

    impl Wake {
        fn new() -> Self {
            Self {
                closed: AtomicBool::new(false),
                state: Mutex::new(false),
                ready: Condvar::new(),
            }
        }

        pub fn wake(&self) {
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            let mut pending = self.state.lock().unwrap();
            *pending = true;
            self.ready.notify_all();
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

    /// Native iOS UIKit + `CAMetalLayer` + Metal device backend.
    pub(crate) struct IosBackend {
        mtm: MainThreadMarker,
        state: RefCell<IosWindowState>,
        metal_layer: RefCell<Option<Retained<CAMetalLayer>>>,
        metal_device: Option<Retained<ProtocolObject<dyn MTLDevice>>>,
        soft_keyboard_handler: RefCell<Option<SoftKeyboardHandler>>,
        vsync: Cell<bool>,
        pub wake: Arc<Wake>,
    }

    impl IosBackend {
        pub fn new(config: &PlatformConfig) -> Result<Rc<Self>> {
            let mtm = MainThreadMarker::new().ok_or_else(|| {
                PlatformError::BackendUnavailable(
                    "iOS backend must be initialized on the main thread".into(),
                )
            })?;
            let (logical_w, logical_h, scale) = autoreleasepool(|_| {
                #[allow(deprecated)]
                let screen = UIScreen::mainScreen(mtm);
                let bounds = screen.bounds();
                let scale = screen.scale() as f32;
                let sw = bounds.size.width.round().max(0.0) as u32;
                let sh = bounds.size.height.round().max(0.0) as u32;
                let w = if sw > 0 { sw } else { config.width.max(1) };
                let h = if sh > 0 { sh } else { config.height.max(1) };
                (w, h, scale.max(1.0))
            });
            let metal_device = metal_layer::default_device();
            Ok(Rc::new(Self {
                mtm,
                state: RefCell::new(IosWindowState::new(logical_w, logical_h, scale)),
                metal_layer: RefCell::new(None),
                metal_device,
                soft_keyboard_handler: RefCell::new(None),
                vsync: Cell::new(true),
                wake: Arc::new(Wake::new()),
            }))
        }

        pub fn set_soft_keyboard_handler(&self, handler: SoftKeyboardHandler) {
            *self.soft_keyboard_handler.borrow_mut() = Some(handler);
        }

        /// Attaches a host `UIView`'s `CAMetalLayer*` (retained via Objective-C ARC).
        ///
        /// # Safety
        /// `layer_ptr` must be a valid non-null `CAMetalLayer*` owned by a live `UIView`.
        pub unsafe fn attach_metal_layer_raw(
            &self,
            layer_ptr: *mut std::ffi::c_void,
        ) -> Result<()> {
            if layer_ptr.is_null() {
                return Err(PlatformError::InvalidArgument(
                    "iOS CAMetalLayer pointer must be non-null".into(),
                ));
            }
            let layer = unsafe { Retained::retain(layer_ptr.cast::<CAMetalLayer>()) }
                .ok_or(PlatformError::InvalidArgument("null CAMetalLayer".into()))?;
            let m = self.state.borrow().metrics();
            if let Some(ref device) = self.metal_device {
                metal_layer::configure_layer_for_device(
                    device,
                    &layer,
                    m.physical_size.0,
                    m.physical_size.1,
                    m.scale_factor,
                    self.vsync.get(),
                );
            }
            *self.metal_layer.borrow_mut() = Some(layer);
            let mut st = self.state.borrow_mut();
            st.surface_ready = true;
            st.events.push(PlatformEvent::SurfaceCreated {
                window_id: WindowId::PRIMARY,
            });
            self.wake.wake();
            Ok(())
        }

        pub fn detach_metal_layer(&self) {
            *self.metal_layer.borrow_mut() = None;
            let mut st = self.state.borrow_mut();
            st.surface_ready = false;
            st.events.push(PlatformEvent::SurfaceDestroyed {
                window_id: WindowId::PRIMARY,
            });
            self.wake.wake();
        }

        pub fn has_metal_renderer(&self) -> bool {
            self.metal_device.is_some() && self.metal_layer.borrow().is_some()
        }

        pub fn metal_device(&self) -> Option<Retained<ProtocolObject<dyn MTLDevice>>> {
            self.metal_device.clone()
        }

        pub fn metal_layer(&self) -> Result<Retained<CAMetalLayer>> {
            self.metal_layer
                .borrow()
                .clone()
                .ok_or(PlatformError::ContextLost)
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

        fn sync_metal_layer(&self) {
            if let (Some(layer), Some(device)) = (
                self.metal_layer.borrow().as_ref(),
                self.metal_device.as_ref(),
            ) {
                let m = self.state.borrow().metrics();
                metal_layer::configure_layer_for_device(
                    device,
                    layer,
                    m.physical_size.0,
                    m.physical_size.1,
                    m.scale_factor,
                    self.vsync.get(),
                );
            }
        }

        pub fn set_vsync(&self, enabled: bool) {
            self.vsync.set(enabled);
            self.sync_metal_layer();
        }

        pub fn push_resize(&self, logical_w: u32, logical_h: u32, scale_factor: f32) {
            self.state
                .borrow_mut()
                .on_resize(logical_w, logical_h, scale_factor);
            self.sync_metal_layer();
            self.wake.wake();
        }

        pub fn push_insert_text(&self, text: &str) {
            self.state.borrow_mut().on_insert_text(text);
            self.wake.wake();
        }

        pub fn push_marked_text(
            &self,
            text: &str,
            selected_utf16_start: usize,
            selected_utf16_len: usize,
        ) {
            self.state.borrow_mut().on_set_marked_text(
                text,
                selected_utf16_start,
                selected_utf16_len,
            );
            self.wake.wake();
        }

        pub fn push_unmark_text(&self) {
            self.state.borrow_mut().on_unmark_text();
            self.wake.wake();
        }

        pub fn vsync(&self) -> bool {
            self.vsync.get()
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
            // UIApplicationMain owns and pumps NSRunLoop.mainRunLoop on iOS; pumping it
            // recursively from poll_events re-enters CoreAnimation/UIKit callbacks
            // (layoutSubviews, CADisplayLink, lifecycle hooks) while callers hold borrows.
            std::mem::take(&mut self.state.borrow_mut().events)
        }

        /// Blocks until queued events or a wake signal arrives, or `timeout` elapses, without
        /// consuming `state.events`.
        pub fn wait(&self, timeout: Option<Duration>) {
            if !self.state.borrow().events.is_empty() {
                return;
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
            autoreleasepool(|_| {
                let pb = UIPasteboard::generalPasteboard();
                unsafe { pb.string() }
                    .map(|s| s.to_string())
                    .unwrap_or_default()
            })
        }

        pub fn set_clipboard(&self, text: &str) {
            autoreleasepool(|_| {
                let pb = UIPasteboard::generalPasteboard();
                let ns = NSString::from_str(text);
                unsafe { pb.setString(Some(&ns)) };
            });
        }

        pub fn appearance(&self) -> Appearance {
            autoreleasepool(|_| {
                #[allow(deprecated)]
                let screen = UIScreen::mainScreen(self.mtm);
                let style = unsafe { screen.traitCollection().userInterfaceStyle() };
                if style == UIUserInterfaceStyle::Dark {
                    Appearance::Dark
                } else if style == UIUserInterfaceStyle::Light {
                    Appearance::Light
                } else {
                    Appearance::Unknown
                }
            })
        }

        pub fn displays(&self) -> Vec<DisplayInfo> {
            let m = self.state.borrow().metrics();
            let usable = m.usable_rect();
            vec![DisplayInfo {
                id: DisplayId(0),
                is_primary: true,
                bounds: Rect::new(0.0, 0.0, m.logical_size.0 as f32, m.logical_size.1 as f32),
                usable_bounds: usable,
                dpi: (m.scale_factor * 163.0).round() as i32,
                scale: m.scale_factor,
                refresh_rate: 60.0,
            }]
        }

        pub fn push_touch(
            &self,
            touch_id: i32,
            phase: TouchPhase,
            x: f32,
            y: f32,
            pressure: f32,
            timestamp_ms: u64,
        ) {
            self.state
                .borrow_mut()
                .on_touch(touch_id, phase, x, y, pressure, timestamp_ms);
            self.wake.wake();
        }

        pub fn push_lifecycle(&self, state: AppLifecycleState) {
            self.state.borrow_mut().on_lifecycle(state);
            self.wake.wake();
        }

        pub fn shutdown(&self) {
            self.wake.shutdown();
            *self.metal_layer.borrow_mut() = None;
        }
    }
}

#[cfg(target_os = "ios")]
pub(crate) use runtime::{IosBackend, Wake};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Rect;

    #[test]
    fn ios_state_handles_safe_area_keyboard_insets_touch_and_ime() {
        let mut st = IosWindowState::new(390, 844, 3.0);
        let m = st.metrics();
        assert_eq!(m.physical_size, (1170, 2532));
        assert_eq!(m.logical_size, (390, 844));
        assert_eq!(m.scale_factor, 3.0);

        st.on_insets(
            WindowInsets::new(59.0, 0.0, 34.0, 0.0),
            WindowInsets::new(0.0, 0.0, 300.0, 0.0),
        );
        assert_eq!(
            st.metrics().usable_rect(),
            Rect::new(0.0, 59.0, 390.0, 485.0)
        );
        assert!(st.soft_keyboard_visible);

        st.on_touch(7, TouchPhase::Start, 120.0, 400.0, 0.5, 500);
        st.on_touch(7, TouchPhase::Move, 130.0, 410.0, 0.6, 516);
        st.on_touch(7, TouchPhase::End, 130.0, 410.0, 0.0, 532);

        st.on_set_marked_text("にほん", 0, 2);
        st.on_unmark_text();
        st.on_insert_text("!");
        st.on_lifecycle(AppLifecycleState::LowMemory);

        assert!(st.events.iter().any(|e| matches!(
            e,
            PlatformEvent::ImePreedit { text, cursor_start: 0, cursor_end: 2, .. } if text == "にほん"
        )));
        assert!(st.events.iter().any(|e| matches!(
            e,
            PlatformEvent::ImeCommit { text, .. } if text == "にほん"
        )));
        assert!(st.events.iter().any(|e| matches!(
            e,
            PlatformEvent::ImeCommit { text, .. } if text == "!"
        )));
        assert!(st.events.iter().any(|e| matches!(
            e,
            PlatformEvent::AppLifecycleChanged {
                state: AppLifecycleState::LowMemory
            }
        )));

        let (kb, ret) = soft_keyboard_to_uikit(SoftKeyboardConfig {
            keyboard_type: SoftKeyboardType::Url,
            return_key: SoftKeyboardReturnKey::Go,
            multiline: false,
            autocorrect: false,
        });
        assert_eq!(kb, 3);
        assert_eq!(ret, 1);
    }
}
