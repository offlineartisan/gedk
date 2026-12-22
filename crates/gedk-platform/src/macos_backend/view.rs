//! AppKit `define_class!` subclasses: `OkitWindow`, `OkitWindowDelegate`, `OkitContentView`,
//! and `OkitApplicationDelegate`.
//!
//! All callbacks interact with `Rc<WindowState>` / `Rc<Shared>` using `Cell` and short-lived
//! `RefCell` borrows so reentrant Cocoa notifications never panic on overlapping borrows.
use super::coords;
use super::keys;
use super::runtime::Shared;
use crate::*;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationDelegate, NSApplicationTerminateReply, NSDragOperation,
    NSDraggingDestination, NSDraggingInfo, NSEvent, NSEventModifierFlags, NSEventPhase,
    NSPasteboardTypeFileURL, NSResponder, NSTextInputClient, NSTextInputContext, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSWindow, NSWindowDelegate,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSNotFound, NSNotification, NSObject,
    NSObjectProtocol, NSPoint, NSRange, NSRangePointer, NSRect, NSSize, NSString, NSUInteger,
    NSURL,
};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

pub(super) struct WindowState {
    pub id: WindowId,
    pub shared: Rc<Shared>,
    pub foreign: bool,
    pub explicit_destroy: Cell<bool>,
    pub destroyed: Cell<bool>,
    pub flags: Cell<WindowFlags>,
    pub min: Cell<(u32, u32)>,
    pub max: Cell<(u32, u32)>,
    pub fullscreen: Cell<Option<WindowMode>>,
    pub focused: Cell<bool>,
    pub previous: Cell<WindowMetrics>,
    pub pointer: Cell<Option<(f32, f32)>>,
    pub mouse_down_control: Cell<bool>,
    pub ignore_momentum_scroll: Cell<bool>,
    pub ime_active: Cell<bool>,
    pub ime_in_progress: Cell<bool>,
    pub ime_suppress_next_keyup: Cell<bool>,
    pub ime_rect: Cell<Rect>,
    pub ime_marked_text: RefCell<String>,
    pub key_pushed_this_keydown: Cell<bool>,
    pub resize_edge: Cell<Option<WindowResizeEdge>>,
}

impl WindowState {
    pub fn push(&self, event: PlatformEvent) {
        self.shared.events.borrow_mut().push(event);
    }

    pub fn metrics_for_view(&self, view: &NSView) -> WindowMetrics {
        let bounds = view.bounds();
        let backing = view.convertRectToBacking(bounds);
        let mut scale = view
            .window()
            .and_then(|win| {
                win.screen()
                    .map(|s| s.backingScaleFactor())
                    .or_else(|| Some(win.backingScaleFactor()))
            })
            .unwrap_or_else(|| {
                if bounds.size.width > 0.0 && backing.size.width > 0.0 {
                    backing.size.width / bounds.size.width
                } else {
                    1.0
                }
            }) as f32;
        if !scale.is_finite() || scale <= 0.0 {
            scale = 1.0;
        }
        let logical_size = (
            (bounds.size.width.round() as i64).max(1) as u32,
            (bounds.size.height.round() as i64).max(1) as u32,
        );
        let physical_size = (
            (backing.size.width.round() as i64).max(1) as u32,
            (backing.size.height.round() as i64).max(1) as u32,
        );
        WindowMetrics::new(physical_size, logical_size, scale)
    }

    pub fn emit_metric_events(&self, view: &NSView, mtm: MainThreadMarker) {
        let m = self.metrics_for_view(view);
        let old = self.previous.replace(m);
        let scale_changed = (m.scale_factor - old.scale_factor).abs() > 0.0001;
        let size_changed =
            m.physical_size != old.physical_size || m.logical_size != old.logical_size;
        if (scale_changed || size_changed)
            && let Some(gl) = &self.shared.gl
        {
            gl.resize_window(self.id, view, m.physical_size.0, m.physical_size.1, mtm);
        }
        if scale_changed {
            self.push(PlatformEvent::WindowScaleChanged {
                window_id: self.id,
                physical_size: m.physical_size,
                logical_size: m.logical_size,
                scale_factor: m.scale_factor,
            });
        }
        if size_changed {
            self.push(PlatformEvent::WindowResized {
                window_id: self.id,
                physical_size: m.physical_size,
                logical_size: m.logical_size,
                scale_factor: m.scale_factor,
            });
        }
    }
}

// ---- OkitWindow (NSWindow subclass) ----

pub(super) struct WindowIvars {
    state: Rc<WindowState>,
}

define_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = WindowIvars]
    pub(super) struct OkitWindow;

    unsafe impl NSObjectProtocol for OkitWindow {}

    impl OkitWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            !self.ivars().state.flags.get().contains(WindowFlags::NO_FOCUS)
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            let flags = self.ivars().state.flags.get();
            !flags.contains(WindowFlags::NO_FOCUS) && !flags.contains(WindowFlags::POPUP)
        }

        /// Forward VoiceOver focus queries to the content view's AccessKit adapter.
        #[unsafe(method(accessibilityFocusedUIElement))]
        fn accessibility_focused_ui_element(&self) -> *mut AnyObject {
            if let Some(view) = self.contentView() {
                unsafe { msg_send![&*view, accessibilityFocusedUIElement] }
            } else {
                std::ptr::null_mut()
            }
        }
    }
);

impl OkitWindow {
    pub fn new(
        content_rect: NSRect,
        style_mask: objc2_app_kit::NSWindowStyleMask,
        state: Rc<WindowState>,
        mtm: MainThreadMarker,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(WindowIvars { state });
        unsafe {
            msg_send![
                super(this),
                initWithContentRect: content_rect,
                styleMask: style_mask,
                backing: objc2_app_kit::NSBackingStoreType::Buffered,
                defer: false
            ]
        }
    }
}

// ---- OkitWindowDelegate (NSWindowDelegate) ----

pub(super) struct WindowDelegateIvars {
    state: Rc<WindowState>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = WindowDelegateIvars]
    pub(super) struct OkitWindowDelegate;

    unsafe impl NSObjectProtocol for OkitWindowDelegate {}

    unsafe impl NSWindowDelegate for OkitWindowDelegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _sender: &NSWindow) -> bool {
            let s = &self.ivars().state;
            if s.explicit_destroy.get() {
                true
            } else {
                s.push(PlatformEvent::WindowCloseRequested { window_id: s.id });
                false
            }
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            let s = &self.ivars().state;
            if !s.destroyed.replace(true) {
                if let Some(gl) = &s.shared.gl {
                    gl.detach_window(s.id);
                }
                if !s.explicit_destroy.get() {
                    s.push(PlatformEvent::WindowDestroyed { window_id: s.id });
                }
            }
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, notification: &NSNotification) {
            self.handle_resize(notification);
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing_properties(&self, notification: &NSNotification) {
            let s = &self.ivars().state;
            if let Some(win) = notification
                .object()
                .and_then(|o| o.downcast::<NSWindow>().ok())
                && let Some(view) = win.contentView()
            {
                if let Some(layer) = view.layer() {
                    layer.setContentsScale(win.backingScaleFactor());
                }
                s.emit_metric_events(&view, self.mtm());
            }
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, notification: &NSNotification) {
            let s = &self.ivars().state;
            s.focused.set(true);
            if let Some(win) = notification
                .object()
                .and_then(|o| o.downcast::<NSWindow>().ok())
                && let Some(view) = win.contentView()
            {
                s.emit_metric_events(&view, self.mtm());
            }
            s.push(PlatformEvent::WindowFocusChanged {
                window_id: s.id,
                focused: true,
            });
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            let s = &self.ivars().state;
            s.focused.set(false);
            s.resize_edge.set(None);
            if s.ime_in_progress.replace(false) || !s.ime_marked_text.borrow().is_empty() {
                s.ime_marked_text.borrow_mut().clear();
                if s.ime_active.get() {
                    s.push(PlatformEvent::ImePreedit {
                        window_id: s.id,
                        text: String::new(),
                        cursor_start: 0,
                        cursor_end: 0,
                    });
                }
            }
            s.push(PlatformEvent::WindowFocusChanged {
                window_id: s.id,
                focused: false,
            });
        }

        #[unsafe(method(windowDidMiniaturize:))]
        fn window_did_miniaturize(&self, _notification: &NSNotification) {
            let s = &self.ivars().state;
            if s.focused.replace(false) {
                s.push(PlatformEvent::WindowFocusChanged {
                    window_id: s.id,
                    focused: false,
                });
            }
        }

        #[unsafe(method(windowDidDeminiaturize:))]
        fn window_did_deminiaturize(&self, notification: &NSNotification) {
            let s = &self.ivars().state;
            if let Some(win) = notification
                .object()
                .and_then(|o| o.downcast::<NSWindow>().ok())
                && win.isKeyWindow()
                && !s.focused.replace(true)
            {
                s.push(PlatformEvent::WindowFocusChanged {
                    window_id: s.id,
                    focused: true,
                });
            }
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn window_did_enter_full_screen(&self, notification: &NSNotification) {
            let s = &self.ivars().state;
            if s.fullscreen.get().is_none() {
                s.fullscreen.set(Some(WindowMode::Fullscreen));
            }
            self.handle_resize(notification);
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn window_did_exit_full_screen(&self, notification: &NSNotification) {
            let s = &self.ivars().state;
            s.fullscreen.set(None);
            self.handle_resize(notification);
        }
    }
);

impl OkitWindowDelegate {
    pub fn new(state: Rc<WindowState>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(WindowDelegateIvars { state });
        unsafe { msg_send![super(this), init] }
    }

    fn handle_resize(&self, notification: &NSNotification) {
        let s = &self.ivars().state;
        if let Some(win) = notification
            .object()
            .and_then(|o| o.downcast::<NSWindow>().ok())
            && let Some(view) = win.contentView()
        {
            s.emit_metric_events(&view, self.mtm());
        }
    }
}

// ---- OkitApplicationDelegate (NSApplicationDelegate) ----

pub(super) struct AppDelegateIvars {
    shared: Rc<Shared>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = AppDelegateIvars]
    pub(super) struct OkitApplicationDelegate;

    unsafe impl NSObjectProtocol for OkitApplicationDelegate {}

    unsafe impl NSApplicationDelegate for OkitApplicationDelegate {
        #[unsafe(method(applicationShouldTerminate:))]
        fn application_should_terminate(
            &self,
            _sender: &NSApplication,
        ) -> NSApplicationTerminateReply {
            self.ivars()
                .shared
                .events
                .borrow_mut()
                .push(PlatformEvent::WindowCloseRequested {
                    window_id: WindowId::PRIMARY,
                });
            NSApplicationTerminateReply::TerminateCancel
        }
    }
);

impl OkitApplicationDelegate {
    pub fn new(shared: Rc<Shared>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(AppDelegateIvars { shared });
        unsafe { msg_send![super(this), init] }
    }
}

// ---- OkitContentView (NSView + NSTextInputClient + NSDraggingDestination) ----

#[cfg(feature = "accessibility")]
type ViewAccessibility = crate::native_accessibility::MacAccessibility;

pub(crate) struct ContentViewIvars {
    #[cfg(feature = "accessibility")]
    accessibility: RefCell<std::rc::Weak<RefCell<ViewAccessibility>>>,
    state: Rc<WindowState>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ContentViewIvars]
    pub(crate) struct OkitContentView;

    unsafe impl NSObjectProtocol for OkitContentView {}

    impl OkitContentView {
        #[cfg(feature = "accessibility")]
        #[unsafe(method(accessibilityChildren))]
        fn accessibility_children(&self) -> *mut AnyObject {
            self.with_accessibility(ViewAccessibility::children)
                .unwrap_or_else(|| unsafe { msg_send![super(self), accessibilityChildren] })
        }

        #[cfg(feature = "accessibility")]
        #[unsafe(method(accessibilityFocusedUIElement))]
        fn accessibility_focused_ui_element(&self) -> *mut AnyObject {
            self.with_accessibility(ViewAccessibility::focused_element)
                .unwrap_or_else(|| unsafe { msg_send![super(self), accessibilityFocusedUIElement] })
        }

        #[cfg(feature = "accessibility")]
        #[unsafe(method(accessibilityHitTest:))]
        fn accessibility_hit_test(&self, point: NSPoint) -> *mut AnyObject {
            self.with_accessibility(|adapter| adapter.hit_test(point))
                .unwrap_or_else(|| unsafe { msg_send![super(self), accessibilityHitTest: point] })
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            !self.ivars().state.flags.get().contains(WindowFlags::NO_FOCUS)
        }

        #[unsafe(method(canBecomeKeyView))]
        fn can_become_key_view(&self) -> bool {
            !self.ivars().state.flags.get().contains(WindowFlags::NO_FOCUS)
        }

        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool {
            !self
                .ivars()
                .state
                .flags
                .get()
                .contains(WindowFlags::TRANSPARENT)
        }

        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, new_size: NSSize) {
            unsafe {
                let _: () = msg_send![super(self), setFrameSize: new_size];
            }
            self.ivars().state.emit_metric_events(self, self.mtm());
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn view_did_change_backing_properties(&self) {
            unsafe {
                let _: () = msg_send![super(self), viewDidChangeBackingProperties];
            }
            self.ivars().state.emit_metric_events(self, self.mtm());
        }

        #[unsafe(method(viewDidMoveToSuperview))]
        fn view_did_move_to_superview(&self) {
            unsafe {
                let _: () = msg_send![super(self), viewDidMoveToSuperview];
            }
            let s = &self.ivars().state;
            if s.foreign
                && unsafe { self.superview() }.is_none()
                && !s.explicit_destroy.get()
                && !s.destroyed.replace(true)
            {
                if let Some(gl) = &s.shared.gl {
                    gl.detach_window(s.id);
                }
                s.push(PlatformEvent::WindowDestroyed { window_id: s.id });
            }
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            unsafe {
                let _: () = msg_send![super(self), viewDidMoveToWindow];
            }
            let s = &self.ivars().state;
            if s.foreign && self.window().is_some() {
                s.emit_metric_events(self, self.mtm());
            } else if s.foreign
                && self.window().is_none()
                && unsafe { self.superview() }.is_none()
                && !s.explicit_destroy.get()
                && !s.destroyed.replace(true)
            {
                if let Some(gl) = &s.shared.gl {
                    gl.detach_window(s.id);
                }
                s.push(PlatformEvent::WindowDestroyed { window_id: s.id });
            }
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            self.refresh_tracking_areas();
            unsafe {
                let _: () = msg_send![super(self), updateTrackingAreas];
            }
        }

        #[unsafe(method(cursorUpdate:))]
        fn cursor_update(&self, _event: &NSEvent) {
            let shared = &self.ivars().state.shared;
            let shape = shared.cursor_shape.get();
            let cursor = shared
                .custom_cursors
                .borrow()
                .get(&shape)
                .cloned()
                .unwrap_or_else(|| super::desktop::system_cursor(shape));
            cursor.set();
        }

        // ---- Pointer events ----

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let s = &self.ivars().state;
            s.resize_edge.set(None);
            if s.foreign
                && !s.flags.get().contains(WindowFlags::NO_FOCUS)
                && let Some(win) = self.window()
            {
                let _ = win.makeFirstResponder(Some(self));
            }
            let ctrl = event
                .modifierFlags()
                .contains(NSEventModifierFlags::Control);
            s.mouse_down_control.set(ctrl);
            let button = if ctrl {
                POINTER_BUTTON_RIGHT
            } else {
                POINTER_BUTTON_LEFT
            };
            self.emit_mouse_button(event, button, true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let s = &self.ivars().state;
            s.resize_edge.set(None);
            let button = if s.mouse_down_control.replace(false) {
                POINTER_BUTTON_RIGHT
            } else {
                POINTER_BUTTON_LEFT
            };
            self.emit_mouse_button(event, button, false);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let s = &self.ivars().state;
            if let Some(edge) = s.resize_edge.get()
                && let Some(win) = self.window()
            {
                apply_edge_resize(&win, s, edge, event.deltaX(), event.deltaY());
                return;
            }
            self.emit_mouse_moved(event);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.emit_mouse_moved(event);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.emit_mouse_button(event, POINTER_BUTTON_RIGHT, true);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.emit_mouse_button(event, POINTER_BUTTON_RIGHT, false);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.emit_mouse_moved(event);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            if let Some(btn) = map_other_button(event.buttonNumber()) {
                self.emit_mouse_button(event, btn, true);
            }
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            if let Some(btn) = map_other_button(event.buttonNumber()) {
                self.emit_mouse_button(event, btn, false);
            }
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.emit_mouse_moved(event);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            let s = &self.ivars().state;
            if s.shared.mouse.get() != MouseMode::Captured && s.shared.extended.get() {
                s.push(PlatformEvent::PointerEntered { window_id: s.id });
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            let s = &self.ivars().state;
            s.pointer.set(None);
            if s.shared.mouse.get() != MouseMode::Captured && s.shared.extended.get() {
                s.push(PlatformEvent::PointerExited { window_id: s.id });
            }
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let s = &self.ivars().state;
            if event.momentumPhase() != NSEventPhase::None {
                if s.ignore_momentum_scroll.get() {
                    return;
                }
            } else {
                s.ignore_momentum_scroll.set(false);
            }
            let (x, y) = self.event_logical_pos(event);
            let modifiers = keys::modifiers_from_flags(event.modifierFlags().0);
            let precise = event.hasPreciseScrollingDeltas();
            let (dx, dy) = if precise {
                (event.scrollingDeltaX(), event.scrollingDeltaY())
            } else {
                (event.deltaX(), event.deltaY())
            };
            let is_gesture =
                event.phase() != NSEventPhase::None || event.momentumPhase() != NSEventPhase::None;
            if is_gesture && s.shared.extended.get() {
                s.push(PlatformEvent::PointerScrollPrecise {
                    window_id: s.id,
                    delta_x: dx as f32,
                    delta_y: dy as f32,
                    x,
                    y,
                    modifiers,
                });
            }
            let (sx, sy) = if precise {
                ((dx / 32.0) as f32, (dy / 32.0) as f32)
            } else {
                (dx as f32, dy as f32)
            };
            if sx.abs() > f32::EPSILON || sy.abs() > f32::EPSILON {
                s.push(PlatformEvent::PointerScroll {
                    window_id: s.id,
                    delta_x: sx,
                    delta_y: sy,
                    x,
                    y,
                    modifiers,
                });
            }
        }

        #[unsafe(method(magnifyWithEvent:))]
        fn magnify_with_event(&self, event: &NSEvent) {
            let s = &self.ivars().state;
            if !s.shared.extended.get() {
                return;
            }
            let (x, y) = self.event_logical_pos(event);
            let modifiers = keys::modifiers_from_flags(event.modifierFlags().0);
            s.push(PlatformEvent::MagnifyGesture {
                window_id: s.id,
                factor: (event.magnification() + 1.0) as f32,
                x,
                y,
                modifiers,
            });
        }

        // ---- Keyboard events ----

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let s = &self.ivars().state;
            s.ignore_momentum_scroll.set(true);
            s.key_pushed_this_keydown.set(false);

            let ime_active = s.ime_active.get();
            if !s.ime_in_progress.get() {
                let raw_key = event.keyCode();
                let mod_flags = event.modifierFlags().0;
                let modifiers = keys::modifiers_from_flags(mod_flags);
                let keycode = keys::remap_key(raw_key, mod_flags);
                let physical_keycode = keys::translate_physical(raw_key);
                let location = keys::translate_location(raw_key);
                let echo = event.isARepeat();

                let filtered_text = if !ime_active {
                    event.characters().map(|chars| {
                        chars
                            .to_string()
                            .chars()
                            .filter_map(keys::filter_text_char)
                            .collect::<String>()
                    })
                } else {
                    None
                };
                let unicode = filtered_text
                    .as_deref()
                    .and_then(|t| t.chars().next())
                    .filter(|_| filtered_text.as_ref().is_some_and(|t| t.chars().count() == 1));

                s.push(PlatformEvent::Key {
                    window_id: s.id,
                    keycode,
                    physical_keycode,
                    unicode,
                    location,
                    pressed: true,
                    echo,
                    modifiers,
                });
                s.key_pushed_this_keydown.set(true);

                if !ime_active
                    && let Some(text) = filtered_text
                    && !text.is_empty()
                {
                    s.push(PlatformEvent::TextInput {
                        window_id: s.id,
                        text,
                    });
                }
            }

            if ime_active {
                let events = NSArray::from_slice(&[event]);
                self.interpretKeyEvents(&events);
            }
            s.key_pushed_this_keydown.set(false);
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            let s = &self.ivars().state;
            if s.ime_suppress_next_keyup.replace(false) {
                return;
            }
            if s.ime_in_progress.get() {
                return;
            }
            let raw_key = event.keyCode();
            let mod_flags = event.modifierFlags().0;
            s.push(PlatformEvent::Key {
                window_id: s.id,
                keycode: keys::remap_key(raw_key, mod_flags),
                physical_keycode: keys::translate_physical(raw_key),
                unicode: None,
                location: keys::translate_location(raw_key),
                pressed: false,
                echo: event.isARepeat(),
                modifiers: keys::modifiers_from_flags(mod_flags),
            });
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            let s = &self.ivars().state;
            s.ignore_momentum_scroll.set(true);
            let raw_key = event.keyCode();
            let mod_flags = event.modifierFlags().0;
            let Some((pressed, remaining_flags)) = keys::modifier_key_state(raw_key, mod_flags)
            else {
                return;
            };
            s.push(PlatformEvent::Key {
                window_id: s.id,
                keycode: keys::translate_physical(raw_key),
                physical_keycode: keys::translate_physical(raw_key),
                unicode: None,
                location: keys::translate_location(raw_key),
                pressed,
                echo: false,
                modifiers: keys::modifiers_from_flags(remaining_flags),
            });
        }
    }

    // ---- NSTextInputClient (IME) ----

    unsafe impl NSTextInputClient for OkitContentView {
        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            !self.ivars().state.ime_marked_text.borrow().is_empty()
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            let utf16_len = self
                .ivars()
                .state
                .ime_marked_text
                .borrow()
                .encode_utf16()
                .count();
            if utf16_len == 0 {
                NSRange::new(NSNotFound as usize, 0)
            } else {
                NSRange::new(0, utf16_len)
            }
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            NSRange::new(NSNotFound as usize, 0)
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        unsafe fn set_marked_text(
            &self,
            string: &AnyObject,
            selected_range: NSRange,
            _replacement_range: NSRange,
        ) {
            let text = extract_ns_text(string);
            *self.ivars().state.ime_marked_text.borrow_mut() = text.clone();
            if text.is_empty() {
                self.do_unmark_text();
                return;
            }
            let s = &self.ivars().state;
            if !s.ime_active.get() {
                return;
            }
            if !s.ime_in_progress.replace(true) && s.key_pushed_this_keydown.replace(false) {
                pop_last_key_event(&s.shared, s.id);
            }
            let (cursor_start, cursor_end) =
                coords::ime_range_from_nsrange(&text, selected_range.location, selected_range.length);
            s.push(PlatformEvent::ImePreedit {
                window_id: s.id,
                text,
                cursor_start,
                cursor_end,
            });
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            self.do_unmark_text();
        }

        #[unsafe(method(insertText:replacementRange:))]
        unsafe fn insert_text(&self, string: &AnyObject, _replacement_range: NSRange) {
            let raw_text = extract_ns_text(string);
            let filtered: String = raw_text
                .chars()
                .filter_map(keys::filter_text_char)
                .collect();
            let s = &self.ivars().state;
            if filtered.is_empty() {
                self.cancel_composition();
                return;
            }
            let had_marked_text = !s.ime_marked_text.borrow().is_empty();
            let from_ime =
                s.ime_in_progress.get() || had_marked_text || !s.key_pushed_this_keydown.get();
            if s.ime_active.get() && from_ime {
                if !s.ime_in_progress.get()
                    && had_marked_text
                    && s.key_pushed_this_keydown.replace(false)
                {
                    pop_last_key_event(&s.shared, s.id);
                }
                if s.ime_in_progress.replace(false) {
                    s.ime_suppress_next_keyup.set(true);
                }
                s.ime_marked_text.borrow_mut().clear();
                if let Some(ctx) = NSTextInputContext::currentInputContext(self.mtm()) {
                    ctx.discardMarkedText();
                }
                if had_marked_text {
                    s.push(PlatformEvent::ImePreedit {
                        window_id: s.id,
                        text: String::new(),
                        cursor_start: 0,
                        cursor_end: 0,
                    });
                }
                s.push(PlatformEvent::ImeCommit {
                    window_id: s.id,
                    text: filtered,
                });
                return;
            }

            // Direct non-IME text insertion during keyDown with IME enabled.
            if filtered.chars().count() == 1
                && let Some(c) = filtered.chars().next()
                && let Some(PlatformEvent::Key { unicode, .. }) = s
                    .shared
                    .events
                    .borrow_mut()
                    .iter_mut()
                    .rev()
                    .find(|e| matches!(e, PlatformEvent::Key { window_id, pressed: true, .. } if *window_id == s.id))
            {
                *unicode = Some(c);
            }
            s.push(PlatformEvent::TextInput {
                window_id: s.id,
                text: filtered,
            });
            self.cancel_composition();
        }

        #[unsafe(method(doCommandBySelector:))]
        unsafe fn do_command_by_selector(&self, _selector: Sel) {}

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes_for_marked_text(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        unsafe fn attributed_substring_for_proposed_range(
            &self,
            _range: NSRange,
            _actual_range: NSRangePointer,
        ) -> Option<Retained<NSAttributedString>> {
            None
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index_for_point(&self, _point: NSPoint) -> NSUInteger {
            0
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        unsafe fn first_rect_for_character_range(
            &self,
            _range: NSRange,
            _actual_range: NSRangePointer,
        ) -> NSRect {
            let s = &self.ivars().state;
            if !s.ime_active.get() {
                return NSRect::ZERO;
            }
            let view_h = self.bounds().size.height;
            let (rx, ry, rw, rh) = coords::logical_rect_to_view_rect(s.ime_rect.get(), view_h);
            let view_rect = NSRect::new(NSPoint::new(rx, ry), NSSize::new(rw, rh));
            let win_rect = self.convertRect_toView(view_rect, None);
            if let Some(win) = self.window() {
                win.convertRectToScreen(win_rect)
            } else {
                win_rect
            }
        }
    }

    // ---- NSDraggingDestination (Drag-and-Drop Files) ----

    unsafe impl NSDraggingDestination for OkitContentView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(
            &self,
            _sender: &ProtocolObject<dyn NSDraggingInfo>,
        ) -> NSDragOperation {
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(
            &self,
            _sender: &ProtocolObject<dyn NSDraggingInfo>,
        ) -> NSDragOperation {
            NSDragOperation::Copy
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            let s = &self.ivars().state;
            let pboard = sender.draggingPasteboard();
            let mut paths = Vec::new();
            if let Some(items) = pboard.pasteboardItems() {
                let file_url_type = unsafe { NSPasteboardTypeFileURL };
                for i in 0..items.len() {
                    let item = items.objectAtIndex(i);
                    if let Some(url_str) = item.stringForType(file_url_type)
                        && let Some(url) = NSURL::URLWithString(&url_str)
                        && let Some(path) = url.path()
                    {
                        let p = path.to_string();
                        if !p.is_empty() {
                            paths.push(PathBuf::from(p));
                        }
                    }
                }
            }
            if paths.is_empty() {
                false
            } else {
                let win_pt = sender.draggingLocation();
                let view_pt = self.convertPoint_fromView(win_pt, None);
                let pos =
                    coords::view_point_to_logical(view_pt.x, view_pt.y, self.bounds().size.height);
                s.push(PlatformEvent::FilesDropped {
                    window_id: s.id,
                    paths,
                    position: Some(pos),
                });
                true
            }
        }
    }
);

impl OkitContentView {
    #[cfg(feature = "accessibility")]
    pub(crate) fn set_accessibility(&self, adapter: std::rc::Weak<RefCell<ViewAccessibility>>) {
        self.ivars().accessibility.replace(adapter);
    }

    #[cfg(feature = "accessibility")]
    fn with_accessibility(
        &self,
        query: impl FnOnce(&mut ViewAccessibility) -> *mut AnyObject,
    ) -> Option<*mut AnyObject> {
        // AppKit may query during initialization, teardown, or a nested notification.
        let adapter = self.ivars().accessibility.borrow().upgrade()?;
        let mut state = adapter.try_borrow_mut().ok()?;
        Some(query(&mut state))
    }

    pub(super) fn new(
        frame: NSRect,
        state: Rc<WindowState>,
        mtm: MainThreadMarker,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ContentViewIvars {
            state,
            tracking_area: RefCell::new(None),
            #[cfg(feature = "accessibility")]
            accessibility: RefCell::default(),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setWantsLayer(true);
        let types = NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]);
        view.registerForDraggedTypes(&types);
        view.refresh_tracking_areas();
        view
    }

    fn refresh_tracking_areas(&self) {
        if let Some(old) = self.ivars().tracking_area.borrow_mut().take() {
            self.removeTrackingArea(&old);
        }
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveInKeyWindow
            | NSTrackingAreaOptions::CursorUpdate
            | NSTrackingAreaOptions::InVisibleRect;
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                self.bounds(),
                options,
                Some(self),
                None,
            )
        };
        self.addTrackingArea(&area);
        *self.ivars().tracking_area.borrow_mut() = Some(area);
    }

    fn do_unmark_text(&self) {
        let s = &self.ivars().state;
        let had_composition = s.ime_in_progress.get() || !s.ime_marked_text.borrow().is_empty();
        if s.ime_in_progress.replace(false) {
            s.ime_suppress_next_keyup.set(true);
        }
        s.ime_marked_text.borrow_mut().clear();
        if s.ime_active.get() && had_composition {
            s.push(PlatformEvent::ImePreedit {
                window_id: s.id,
                text: String::new(),
                cursor_start: 0,
                cursor_end: 0,
            });
        }
    }

    pub fn cancel_composition(&self) {
        self.do_unmark_text();
        if let Some(ctx) = NSTextInputContext::currentInputContext(self.mtm()) {
            ctx.discardMarkedText();
        }
    }

    fn event_logical_pos(&self, event: &NSEvent) -> (f32, f32) {
        let win_pt = event.locationInWindow();
        let view_pt = self.convertPoint_fromView(win_pt, None);
        coords::view_point_to_logical(view_pt.x, view_pt.y, self.bounds().size.height)
    }

    fn emit_mouse_button(&self, event: &NSEvent, button: u32, pressed: bool) {
        let s = &self.ivars().state;
        let (x, y) = self.event_logical_pos(event);
        s.pointer.set(Some((x, y)));
        s.push(PlatformEvent::PointerButton {
            window_id: s.id,
            button,
            pressed,
            x,
            y,
            modifiers: keys::modifiers_from_flags(event.modifierFlags().0),
        });
    }

    fn emit_mouse_moved(&self, event: &NSEvent) {
        let s = &self.ivars().state;
        let (x, y) = self.event_logical_pos(event);
        let (dx, dy) = if s.shared.mouse.get() == MouseMode::Captured {
            (event.deltaX() as f32, event.deltaY() as f32)
        } else {
            let prev = s.pointer.replace(Some((x, y)));
            let (px, py) = prev.unwrap_or((x, y));
            (x - px, y - py)
        };
        s.push(PlatformEvent::PointerMoved {
            window_id: s.id,
            x,
            y,
            delta_x: dx,
            delta_y: dy,
            modifiers: keys::modifiers_from_flags(event.modifierFlags().0),
        });
    }
}

fn map_other_button(number: isize) -> Option<u32> {
    match number {
        2 => Some(POINTER_BUTTON_MIDDLE),
        3 => Some(POINTER_BUTTON_XBUTTON1),
        4 => Some(POINTER_BUTTON_XBUTTON2),
        _ => None,
    }
}

fn extract_ns_text(obj: &AnyObject) -> String {
    if let Some(attr) = obj.downcast_ref::<NSAttributedString>() {
        attr.string().to_string()
    } else if let Some(ns) = obj.downcast_ref::<NSString>() {
        ns.to_string()
    } else {
        String::new()
    }
}

fn pop_last_key_event(shared: &Shared, id: WindowId) {
    let mut events = shared.events.borrow_mut();
    if let Some(pos) = events.iter().rposition(
        |e| matches!(e, PlatformEvent::Key { window_id, pressed: true, .. } if *window_id == id),
    ) {
        events.remove(pos);
    }
}

fn apply_edge_resize(
    win: &NSWindow,
    state: &WindowState,
    edge: WindowResizeEdge,
    dx: f64,
    dy: f64,
) {
    let frame = win.frame();
    let min = state.min.get();
    let max = state.max.get();
    let min_w = (min.0 as f64).max(1.0);
    let min_h = (min.1 as f64).max(1.0);
    let max_w = if max.0 > 0 { max.0 as f64 } else { f64::MAX };
    let max_h = if max.1 > 0 { max.1 as f64 } else { f64::MAX };

    let mut x = frame.origin.x;
    let mut y = frame.origin.y;
    let mut w = frame.size.width;
    let mut h = frame.size.height;

    match edge {
        WindowResizeEdge::Left | WindowResizeEdge::TopLeft | WindowResizeEdge::BottomLeft => {
            let new_w = (w - dx).clamp(min_w, max_w);
            x += w - new_w;
            w = new_w;
        }
        WindowResizeEdge::Right | WindowResizeEdge::TopRight | WindowResizeEdge::BottomRight => {
            w = (w + dx).clamp(min_w, max_w);
        }
        _ => {}
    }
    match edge {
        WindowResizeEdge::Top | WindowResizeEdge::TopLeft | WindowResizeEdge::TopRight => {
            h = (h - dy).clamp(min_h, max_h);
        }
        WindowResizeEdge::Bottom | WindowResizeEdge::BottomLeft | WindowResizeEdge::BottomRight => {
            let new_h = (h + dy).clamp(min_h, max_h);
            y += h - new_h;
            h = new_h;
        }
        _ => {}
    }
    win.setFrame_display(NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)), true);
}
