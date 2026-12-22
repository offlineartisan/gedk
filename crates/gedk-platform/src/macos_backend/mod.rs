//! Pure-Rust macOS Cocoa/AppKit display, OpenGL 3.2 Core, `NSTextInputClient` IME,
//! desktop integration, and file-dialog backend (`GEDK_IMPL=macos=rust`).
//!
//! Pure coordinate, keycode, UTF-16 IME cursor, and window-flag helpers live in [`coords`]
//! and [`keys`] so their unit tests execute on both Linux and macOS.
pub(crate) mod coords;
pub(crate) mod keys;

#[cfg(target_os = "macos")]
mod desktop;
#[cfg(target_os = "macos")]
mod dialogs;
#[cfg(target_os = "macos")]
pub(crate) mod gl;
#[cfg(target_os = "macos")]
mod view;
#[cfg(all(target_os = "macos", feature = "accessibility"))]
pub(crate) use view::OkitContentView;

#[cfg(target_os = "macos")]
mod runtime {
    use super::coords;
    use super::desktop;
    use super::dialogs;
    use super::gl;
    use super::view::{
        OkitApplicationDelegate, OkitContentView, OkitWindow, OkitWindowDelegate, WindowState,
    };
    use crate::*;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, ProtocolObject};
    use objc2::{ClassType, MainThreadMarker, MainThreadOnly, Message, msg_send};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSColor, NSColorSpace, NSCursor, NSEvent,
        NSEventMask, NSEventModifierFlags, NSEventType, NSFloatingWindowLevel, NSMenu,
        NSNormalWindowLevel, NSRequestUserAttentionType, NSView, NSWindow,
        NSWindowCollectionBehavior, NSWindowOrderingMode, NSWindowStyleMask,
    };
    use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSSize, NSString};
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::ffi::c_void;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    /// Magic subtype tag on synthetic `ApplicationDefined` wake events posted by [`Wake::wake`].
    const WAKE_EVENT_SUBTYPE: i16 = 0x4f4b;

    pub(crate) struct Wake {
        closed: AtomicBool,
        pending: AtomicBool,
    }

    // SAFETY: `NSApplication.postEvent:atStart:` is explicitly thread-safe in AppKit, and
    // `Wake` only reads/writes atomics and calls ObjC runtime APIs inside an autorelease pool.
    unsafe impl Send for Wake {}
    unsafe impl Sync for Wake {}

    impl Wake {
        fn new() -> Self {
            Self {
                closed: AtomicBool::new(false),
                pending: AtomicBool::new(false),
            }
        }

        pub fn wake(&self) {
            self.pending.store(true, Ordering::Release);
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            autoreleasepool(|_| {
                if let Some(cls) = AnyClass::get(c"NSApplication") {
                    let app: *mut AnyObject = unsafe { msg_send![cls, sharedApplication] };
                    if !app.is_null()
                        && let Some(ev) = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                            NSEventType::ApplicationDefined,
                            NSPoint::ZERO,
                            NSEventModifierFlags::empty(),
                            0.0,
                            0,
                            None,
                            WAKE_EVENT_SUBTYPE,
                            0,
                            0,
                        )
                    {
                        unsafe {
                            let _: () = msg_send![app, postEvent: &*ev, atStart: false];
                        }
                    }
                }
            });
        }

        fn shutdown(&self) {
            self.closed.store(true, Ordering::Release);
            self.pending.store(true, Ordering::Release);
        }

        fn take_pending(&self) -> bool {
            self.pending.swap(false, Ordering::AcqRel)
        }
    }

    pub(super) struct Shared {
        pub events: RefCell<Vec<PlatformEvent>>,
        pub extended: Cell<bool>,
        pub cursor_shape: Cell<CursorShape>,
        pub custom_cursors: RefCell<HashMap<CursorShape, Retained<NSCursor>>>,
        pub mouse: Cell<MouseMode>,
        pub appearance: Cell<Appearance>,
        pub gl: Option<Rc<gl::MacGl>>,
    }

    pub(super) struct NativeWindow {
        pub id: WindowId,
        pub state: Rc<WindowState>,
        pub window: Option<Retained<OkitWindow>>,
        pub _delegate: Option<Retained<OkitWindowDelegate>>,
        pub view: Retained<OkitContentView>,
        pub parent: Option<WindowId>,
        pub metal_layer: Option<Retained<objc2_quartz_core::CAMetalLayer>>,
    }

    impl NativeWindow {
        pub fn host_or_owned_window(&self) -> Option<Retained<NSWindow>> {
            if let Some(win) = &self.window {
                let ns_win: &NSWindow = win;
                Some(ns_win.retain())
            } else {
                self.view.window()
            }
        }

        pub fn metrics(&self) -> WindowMetrics {
            self.state.metrics_for_view(&self.view)
        }
    }

    pub(crate) struct MacOSBackend {
        pub(super) mtm: MainThreadMarker,
        pub(super) app_id: String,
        host_pumped: bool,
        _app_delegate: Option<Retained<OkitApplicationDelegate>>,
        windows: RefCell<BTreeMap<i32, Rc<NativeWindow>>>,
        external: RefCell<HashSet<i32>>,
        next: Cell<i32>,
        graphics: Option<Rc<gl::MacGl>>,
        graphics_error: i32,
        metal_device: Option<Retained<ProtocolObject<dyn objc2_metal::MTLDevice>>>,
        vsync: Cell<bool>,
        pub(super) shared: Rc<Shared>,
        pub wake: Arc<Wake>,
        pub(super) keep_on: desktop::KeepScreenOn,
        pub(super) dialogs: dialogs::Dialogs,
    }

    impl MacOSBackend {
        pub fn new(config: &PlatformConfig, app_id: &str) -> Result<Rc<Self>> {
            let mtm = MainThreadMarker::new().ok_or_else(|| {
                PlatformError::BackendUnavailable(
                    "macOS backend must be initialized on the main thread".into(),
                )
            })?;
            let app = NSApplication::sharedApplication(mtm);
            let prefer_metal = std::env::var_os("GEDK_MACOS_METAL")
                .is_some_and(|v| !v.is_empty() && v != "0");
            // Initialize only the chosen presentation backend without eagerly compiling MSL
            // shaders; each `Renderer2D` compiles its Metal pipelines lazily on its first frame.
            let (graphics, graphics_error, metal_device) = if prefer_metal {
                match crate::metal_layer::default_device() {
                    Some(dev) => (None, 0, Some(dev)),
                    None => match gl::MacGl::new() {
                        Ok(gl) => (Some(Rc::new(gl)), 0, None),
                        Err(PlatformError::EglError(code)) => (None, code, None),
                        Err(error) => return Err(error),
                    },
                }
            } else {
                match gl::MacGl::new() {
                    Ok(gl) => (Some(Rc::new(gl)), 0, None),
                    Err(PlatformError::EglError(code)) => (
                        None,
                        code,
                        crate::metal_layer::default_device(),
                    ),
                    Err(error) => return Err(error),
                }
            };
            let shared = Rc::new(Shared {
                events: RefCell::new(Vec::new()),
                extended: Cell::new(false),
                cursor_shape: Cell::new(CursorShape::Arrow),
                custom_cursors: RefCell::new(HashMap::new()),
                mouse: Cell::new(MouseMode::Visible),
                appearance: Cell::new(desktop::system_appearance(mtm)),
                gl: graphics.as_ref().map(Rc::clone),
            });

            let app_delegate = if config.host_pumped {
                // In host-pumped plug-in mode, never replace the host DAW's NSApp delegate,
                // activation policy, main menu, or call finishLaunching.
                None
            } else {
                app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
                let delegate = if app.delegate().is_none() {
                    let del = OkitApplicationDelegate::new(Rc::clone(&shared), mtm);
                    app.setDelegate(Some(ProtocolObject::from_ref(&*del)));
                    Some(del)
                } else {
                    None
                };
                if app.mainMenu().is_none() {
                    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
                    app.setMainMenu(Some(&menu));
                }
                static LAUNCHED: AtomicBool = AtomicBool::new(false);
                if !LAUNCHED.swap(true, Ordering::AcqRel) {
                    app.finishLaunching();
                }
                delegate
            };

            let result = Rc::new(Self {
                mtm,
                app_id: app_id.to_owned(),
                host_pumped: config.host_pumped,
                _app_delegate: app_delegate,
                windows: RefCell::new(BTreeMap::new()),
                external: RefCell::new(HashSet::new()),
                next: Cell::new(1),
                graphics,
                graphics_error,
                metal_device,
                vsync: Cell::new(true),
                shared,
                wake: Arc::new(Wake::new()),
                keep_on: desktop::KeepScreenOn::new(),
                dialogs: dialogs::Dialogs::new(),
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

        pub(super) fn window(&self, id: WindowId) -> Result<Rc<NativeWindow>> {
            self.windows
                .borrow()
                .get(&id.0)
                .filter(|w| !w.state.destroyed.get())
                .cloned()
                .ok_or(PlatformError::InvalidWindow(id.0))
        }

        #[cfg(feature = "accessibility")]
        pub fn native_a11y_handle(&self, id: WindowId) -> Result<Retained<OkitContentView>> {
            Ok(self.window(id)?.view.clone())
        }

        pub fn ids(&self) -> Vec<WindowId> {
            self.windows
                .borrow()
                .values()
                .filter(|w| !w.state.destroyed.get())
                .map(|w| w.id)
                .collect()
        }

        pub fn create(&self, config: &WindowConfig) -> Result<WindowId> {
            let id = WindowId(self.next.get());
            self.next
                .set(id.0.checked_add(1).ok_or(PlatformError::Internal)?);
            if let Err(error) = self.create_with_id(id, config) {
                let _ = self.destroy_inner(id, true);
                return Err(error);
            }
            Ok(id)
        }

        fn create_with_id(&self, id: WindowId, config: &WindowConfig) -> Result<()> {
            let width = (if config.width == 0 { 320 } else { config.width }) as f64;
            let height = (if config.height == 0 {
                240
            } else {
                config.height
            }) as f64;

            if let Some(fp) = config.foreign_parent {
                let ForeignParent::AppKit(parent_ptr) = fp else {
                    return Err(PlatformError::InvalidWindowConfig(
                        "expected AppKit NSView parent".into(),
                    ));
                };
                if parent_ptr.is_null() {
                    return Err(PlatformError::InvalidWindowConfig(
                        "null AppKit NSView parent".into(),
                    ));
                }
                let is_view: bool = unsafe {
                    let obj = parent_ptr.cast::<AnyObject>();
                    msg_send![obj, isKindOfClass: NSView::class()]
                };
                if !is_view {
                    return Err(PlatformError::InvalidWindowConfig(
                        "foreign parent pointer is not an NSView".into(),
                    ));
                }
                let parent_view: &NSView = unsafe { &*parent_ptr.cast::<NSView>() };
                let state = Rc::new(WindowState {
                    id,
                    shared: Rc::clone(&self.shared),
                    foreign: true,
                    explicit_destroy: Cell::new(false),
                    destroyed: Cell::new(false),
                    flags: Cell::new(config.flags),
                    min: Cell::new((0, 0)),
                    max: Cell::new((0, 0)),
                    fullscreen: Cell::new(None),
                    focused: Cell::new(false),
                    previous: Cell::new(WindowMetrics::new((1, 1), (1, 1), 1.0)),
                    pointer: Cell::new(None),
                    mouse_down_control: Cell::new(false),
                    ignore_momentum_scroll: Cell::new(false),
                    ime_active: Cell::new(false),
                    ime_in_progress: Cell::new(false),
                    ime_suppress_next_keyup: Cell::new(false),
                    ime_rect: Cell::new(Rect::default()),
                    ime_marked_text: RefCell::new(String::new()),
                    key_pushed_this_keydown: Cell::new(false),
                    resize_edge: Cell::new(None),
                });
                let frame = NSRect::new(NSPoint::ZERO, NSSize::new(width, height));
                let view = OkitContentView::new(frame, Rc::clone(&state), self.mtm);
                parent_view.addSubview(&view);
                let metrics = state.metrics_for_view(&view);
                state.previous.set(metrics);
                let metal_layer = if self.use_metal_presentation() {
                    self.make_metal_layer_for_view(&view, metrics)
                } else {
                    if let Some(gl) = &self.graphics {
                        gl.attach_window(
                            id,
                            &view,
                            metrics.physical_size.0,
                            metrics.physical_size.1,
                            config.flags.contains(WindowFlags::TRANSPARENT),
                            self.mtm,
                        )?;
                    }
                    None
                };
                self.windows.borrow_mut().insert(
                    id.0,
                    Rc::new(NativeWindow {
                        id,
                        state,
                        window: None,
                        _delegate: None,
                        view,
                        parent: None,
                        metal_layer,
                    }),
                );
                return Ok(());
            }

            // Validate parent if specified.
            let parent_win = config.parent.map(|p| self.window(p)).transpose()?;
            let primary_h = desktop::primary_screen_height(self.mtm);
            let (top_x, top_y) = if let (Some(parent), Some(anchor)) = (&parent_win, config.anchor)
            {
                let (px, py) = self.content_top_left_origin(parent, primary_h);
                coords::anchored_popup_top_left(px, py, anchor)
            } else if let Some(parent) = &parent_win {
                let (px, py) = self.content_top_left_origin(parent, primary_h);
                (px + 40.0, py + 40.0)
            } else {
                let usable = self
                    .displays()
                    .ok()
                    .and_then(|d| d.into_iter().next())
                    .map_or(Rect::new(0.0, 0.0, 1440.0, 900.0), |d| d.usable_bounds);
                (
                    usable.x as f64 + ((usable.width as f64 - width) * 0.5).max(0.0),
                    usable.y as f64 + ((usable.height as f64 - height) * 0.5).max(0.0),
                )
            };
            let (appkit_x, appkit_y) =
                coords::top_left_origin_to_appkit(top_x, top_y, height, primary_h);
            let content_rect =
                NSRect::new(NSPoint::new(appkit_x, appkit_y), NSSize::new(width, height));
            let style = NSWindowStyleMask(coords::window_style_mask(config.flags));

            let state = Rc::new(WindowState {
                id,
                shared: Rc::clone(&self.shared),
                foreign: false,
                explicit_destroy: Cell::new(false),
                destroyed: Cell::new(false),
                flags: Cell::new(config.flags),
                min: Cell::new((0, 0)),
                max: Cell::new((0, 0)),
                fullscreen: Cell::new(None),
                focused: Cell::new(false),
                previous: Cell::new(WindowMetrics::new((1, 1), (1, 1), 1.0)),
                pointer: Cell::new(None),
                mouse_down_control: Cell::new(false),
                ignore_momentum_scroll: Cell::new(false),
                ime_active: Cell::new(false),
                ime_in_progress: Cell::new(false),
                ime_suppress_next_keyup: Cell::new(false),
                ime_rect: Cell::new(Rect::default()),
                ime_marked_text: RefCell::new(String::new()),
                key_pushed_this_keydown: Cell::new(false),
                resize_edge: Cell::new(None),
            });

            let win = OkitWindow::new(content_rect, style, Rc::clone(&state), self.mtm);
            unsafe {
                win.setReleasedWhenClosed(false);
            }
            win.setTitle(&NSString::from_str(&config.title));
            win.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
            win.setAcceptsMouseMovedEvents(true);
            win.setRestorable(false);
            win.setColorSpace(Some(&NSColorSpace::sRGBColorSpace()));

            let view = OkitContentView::new(
                NSRect::new(NSPoint::ZERO, NSSize::new(width, height)),
                Rc::clone(&state),
                self.mtm,
            );
            let delegate = OkitWindowDelegate::new(Rc::clone(&state), self.mtm);
            win.setContentView(Some(&view));
            win.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

            apply_window_flags(&win, config.flags);

            let metrics = state.metrics_for_view(&view);
            state.previous.set(metrics);

            let metal_layer = if self.use_metal_presentation() {
                self.make_metal_layer_for_view(&view, metrics)
            } else {
                if let Some(gl) = &self.graphics {
                    gl.attach_window(
                        id,
                        &view,
                        metrics.physical_size.0,
                        metrics.physical_size.1,
                        config.flags.contains(WindowFlags::TRANSPARENT),
                        self.mtm,
                    )?;
                }
                None
            };
            self.windows.borrow_mut().insert(
                id.0,
                Rc::new(NativeWindow {
                    id,
                    state,
                    window: Some(win),
                    _delegate: Some(delegate),
                    view,
                    parent: config.parent,
                    metal_layer,
                }),
            );
            Ok(())
        }

        fn use_metal_presentation(&self) -> bool {
            self.metal_device.is_some()
        }

        fn make_metal_layer_for_view(
            &self,
            view: &NSView,
            metrics: WindowMetrics,
        ) -> Option<Retained<objc2_quartz_core::CAMetalLayer>> {
            let device = self.metal_device.as_ref()?;
            let layer = objc2_quartz_core::CAMetalLayer::new();
            crate::metal_layer::configure_layer_for_device(
                device,
                &layer,
                metrics.physical_size.0,
                metrics.physical_size.1,
                metrics.scale_factor,
                self.vsync.get(),
            );
            // AppKit layer-hosting views require `setLayer:` BEFORE `setWantsLayer:YES`.
            view.setLayer(Some(&layer));
            view.setWantsLayer(true);
            Some(layer)
        }

        fn sync_metal_layer(&self, w: &NativeWindow) {
            if let (Some(layer), Some(device)) = (&w.metal_layer, self.metal_device.as_ref()) {
                let m = w.metrics();
                crate::metal_layer::configure_layer_for_device(
                    device,
                    layer,
                    m.physical_size.0,
                    m.physical_size.1,
                    m.scale_factor,
                    self.vsync.get(),
                );
            }
        }

        pub fn has_metal_renderer(&self) -> bool {
            self.use_metal_presentation()
        }

        pub fn metal_device(&self) -> Option<Retained<ProtocolObject<dyn objc2_metal::MTLDevice>>> {
            self.metal_device.clone()
        }

        pub fn metal_layer(
            &self,
            id: WindowId,
        ) -> Result<Retained<objc2_quartz_core::CAMetalLayer>> {
            let win = self.window(id)?;
            win.metal_layer.clone().ok_or(PlatformError::ContextLost)
        }

        fn content_top_left_origin(&self, w: &NativeWindow, primary_h: f64) -> (f64, f64) {
            let bounds = w.view.bounds();
            let win_rect = w.view.convertRect_toView(bounds, None);
            let screen_rect = if let Some(ns_win) = w.host_or_owned_window() {
                ns_win.convertRectToScreen(win_rect)
            } else {
                win_rect
            };
            let top_left = coords::screen_rect_to_top_left(
                screen_rect.origin.x,
                screen_rect.origin.y,
                screen_rect.size.width,
                screen_rect.size.height,
                primary_h,
            );
            (top_left.x as f64, top_left.y as f64)
        }

        pub fn show(&self, id: WindowId) -> Result<()> {
            let w = self.window(id)?;
            let Some(win) = &w.window else {
                return Ok(());
            };
            if id == WindowId::PRIMARY && !self.host_pumped {
                let app = NSApplication::sharedApplication(self.mtm);
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
            }
            if win.isMiniaturized() {
                return Ok(());
            }
            if w.state.flags.get().contains(WindowFlags::NO_FOCUS) {
                let relative_parent = w
                    .parent
                    .and_then(|pid| self.window(pid).ok())
                    .and_then(|p| p.host_or_owned_window());
                if let Some(parent_ns) = relative_parent {
                    win.orderWindow_relativeTo(
                        NSWindowOrderingMode::Above,
                        parent_ns.windowNumber(),
                    );
                } else {
                    win.orderFront(None);
                }
            } else {
                win.makeKeyAndOrderFront(None);
                let _ = win.makeFirstResponder(Some(&w.view));
            }
            Ok(())
        }

        pub fn destroy(&self, id: WindowId) -> Result<()> {
            if id == WindowId::PRIMARY {
                return Err(PlatformError::CannotDestroyPrimaryWindow);
            }
            self.destroy_inner(id, false)
        }

        fn destroy_inner(&self, id: WindowId, allow_missing: bool) -> Result<()> {
            if self.external.borrow_mut().remove(&id.0) {
                self.windows.borrow_mut().remove(&id.0);
                return Ok(());
            }
            let entry = self.windows.borrow_mut().remove(&id.0);
            let Some(w) = entry else {
                return if allow_missing {
                    Ok(())
                } else {
                    Err(PlatformError::InvalidWindow(id.0))
                };
            };
            w.state.explicit_destroy.set(true);
            w.state.destroyed.set(true);
            if let Some(gl) = &self.graphics {
                gl.detach_window(id);
            }
            if w.state.foreign {
                w.view.removeFromSuperview();
            } else if let Some(win) = &w.window {
                win.setDelegate(None);
                win.setContentView(None);
                win.close();
            }
            Ok(())
        }

        pub fn set_title(&self, id: WindowId, title: &str) -> Result<()> {
            let w = self.window(id)?;
            if let Some(win) = &w.window {
                win.setTitle(&NSString::from_str(title));
            }
            Ok(())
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
            let w = self.window(id)?;
            let size = NSSize::new(width as f64, height as f64);
            if let Some(win) = &w.window {
                win.setContentSize(size);
            } else {
                w.view.setFrameSize(size);
            }
            w.state.emit_metric_events(&w.view, self.mtm);
            self.sync_metal_layer(&w);
            Ok(())
        }

        pub fn position(&self, id: WindowId) -> Result<(i32, i32)> {
            let w = self.window(id)?;
            if w.state.foreign {
                let frame = w.view.frame();
                let parent_h = unsafe { w.view.superview() }
                    .map_or(frame.size.height, |sv| sv.bounds().size.height);
                let top_y = parent_h - (frame.origin.y + frame.size.height);
                return Ok((frame.origin.x.round() as i32, top_y.round() as i32));
            }
            let primary_h = desktop::primary_screen_height(self.mtm);
            let (x, y) = self.content_top_left_origin(&w, primary_h);
            Ok((x.round() as i32, y.round() as i32))
        }

        pub fn set_position(&self, id: WindowId, x: i32, y: i32) -> Result<()> {
            let w = self.window(id)?;
            if w.state.foreign {
                let frame = w.view.frame();
                let parent_h = unsafe { w.view.superview() }
                    .map_or(frame.size.height, |sv| sv.bounds().size.height);
                let appkit_y = parent_h - (y as f64 + frame.size.height);
                w.view.setFrameOrigin(NSPoint::new(x as f64, appkit_y));
                return Ok(());
            }
            if let Some(win) = &w.window {
                let primary_h = desktop::primary_screen_height(self.mtm);
                let content_h = w.view.bounds().size.height;
                let (ax, ay) =
                    coords::top_left_origin_to_appkit(x as f64, y as f64, content_h, primary_h);
                let content_rect = NSRect::new(NSPoint::new(ax, ay), w.view.bounds().size);
                let frame_rect = win.frameRectForContentRect(content_rect);
                win.setFrameOrigin(frame_rect.origin);
            }
            Ok(())
        }

        pub fn min_size(&self, id: WindowId) -> Result<(u32, u32)> {
            Ok(self.window(id)?.state.min.get())
        }

        pub fn max_size(&self, id: WindowId) -> Result<(u32, u32)> {
            Ok(self.window(id)?.state.max.get())
        }

        pub fn set_min_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
            let w = self.window(id)?;
            w.state.min.set((width, height));
            if let Some(win) = &w.window {
                win.setContentMinSize(NSSize::new(width as f64, height as f64));
            }
            Ok(())
        }

        pub fn set_max_size(&self, id: WindowId, width: u32, height: u32) -> Result<()> {
            let w = self.window(id)?;
            w.state.max.set((width, height));
            if let Some(win) = &w.window {
                let mw = if width == 0 { f64::MAX } else { width as f64 };
                let mh = if height == 0 { f64::MAX } else { height as f64 };
                win.setContentMaxSize(NSSize::new(mw, mh));
            }
            Ok(())
        }

        pub fn mode(&self, id: WindowId) -> Result<WindowMode> {
            let w = self.window(id)?;
            if let Some(fs) = w.state.fullscreen.get() {
                return Ok(fs);
            }
            let Some(win) = &w.window else {
                return Ok(WindowMode::Windowed);
            };
            if win.styleMask().contains(NSWindowStyleMask::FullScreen) {
                Ok(WindowMode::Fullscreen)
            } else if win.isMiniaturized() {
                Ok(WindowMode::Minimized)
            } else if win.isZoomed() {
                Ok(WindowMode::Maximized)
            } else {
                Ok(WindowMode::Windowed)
            }
        }

        pub fn set_mode(&self, id: WindowId, mode: WindowMode) -> Result<()> {
            let w = self.window(id)?;
            let Some(win) = &w.window else {
                return Ok(());
            };
            let currently_fs = win.styleMask().contains(NSWindowStyleMask::FullScreen);
            let want_fs = matches!(
                mode,
                WindowMode::Fullscreen | WindowMode::ExclusiveFullscreen
            );
            if want_fs != currently_fs {
                w.state.fullscreen.set(want_fs.then_some(mode));
                win.toggleFullScreen(None);
                return Ok(());
            }
            match mode {
                WindowMode::Minimized => {
                    if !win.isMiniaturized() {
                        win.miniaturize(None);
                    }
                }
                WindowMode::Maximized => {
                    if win.isMiniaturized() {
                        win.deminiaturize(None);
                    }
                    if !win.isZoomed() {
                        win.zoom(None);
                    }
                }
                WindowMode::Windowed => {
                    if win.isMiniaturized() {
                        win.deminiaturize(None);
                    }
                    if win.isZoomed() {
                        win.zoom(None);
                    }
                }
                WindowMode::Fullscreen | WindowMode::ExclusiveFullscreen => {}
            }
            Ok(())
        }

        pub fn flag(&self, id: WindowId, flag: WindowFlags) -> Result<bool> {
            coords::validate_flag(flag)?;
            Ok(self.window(id)?.state.flags.get().contains(flag))
        }

        pub fn set_flag(&self, id: WindowId, flag: WindowFlags, enabled: bool) -> Result<()> {
            coords::validate_flag(flag)?;
            let w = self.window(id)?;
            let mut flags = w.state.flags.get();
            flags.set(flag, enabled);
            w.state.flags.set(flags);
            if let Some(win) = &w.window {
                let mut mask = NSWindowStyleMask(coords::window_style_mask(flags));
                if win.styleMask().contains(NSWindowStyleMask::FullScreen) {
                    mask |= NSWindowStyleMask::FullScreen;
                }
                win.setStyleMask(mask);
                apply_window_flags(win, flags);
            }
            if flag == WindowFlags::TRANSPARENT
                && let Some(gl) = &self.graphics
            {
                gl.set_transparency(id, enabled, self.mtm);
            }
            Ok(())
        }

        pub fn activate(&self, id: WindowId) -> Result<()> {
            let w = self.window(id)?;
            if !self.host_pumped {
                let app = NSApplication::sharedApplication(self.mtm);
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
            }
            if let Some(win) = &w.window {
                win.makeKeyAndOrderFront(None);
                let _ = win.makeFirstResponder(Some(&w.view));
            } else if let Some(host_win) = w.view.window() {
                host_win.makeKeyAndOrderFront(None);
                let _ = host_win.makeFirstResponder(Some(&w.view));
            }
            Ok(())
        }

        pub fn focused(&self, id: WindowId) -> Result<bool> {
            let w = self.window(id)?;
            if let Some(win) = &w.window {
                Ok(win.isKeyWindow())
            } else if let Some(host_win) = w.view.window() {
                let is_first = host_win.firstResponder().is_some_and(|r| {
                    std::ptr::eq(
                        &*r as *const _ as *const c_void,
                        &*w.view as *const _ as *const c_void,
                    )
                });
                Ok(host_win.isKeyWindow() && is_first)
            } else {
                Ok(false)
            }
        }

        pub fn attention(&self, id: WindowId) -> Result<()> {
            let _ = self.window(id)?;
            let app = NSApplication::sharedApplication(self.mtm);
            app.requestUserAttention(NSRequestUserAttentionType::InformationalRequest);
            Ok(())
        }

        pub fn drag(&self, id: WindowId, edge: Option<WindowResizeEdge>) -> Result<()> {
            let w = self.window(id)?;
            let Some(win) = &w.window else {
                return Ok(());
            };
            match edge {
                None => {
                    let app = NSApplication::sharedApplication(self.mtm);
                    if let Some(event) = app.currentEvent() {
                        win.performWindowDragWithEvent(&event);
                    }
                }
                Some(edge) => {
                    w.state.resize_edge.set(Some(edge));
                }
            }
            Ok(())
        }

        fn graphics(&self) -> Result<&gl::MacGl> {
            self.graphics
                .as_deref()
                .ok_or(PlatformError::EglError(self.graphics_error))
        }

        pub fn make_any_current(&self) -> Result<()> {
            self.graphics()?.make_any_current()
        }

        pub fn make_current(&self, id: WindowId) -> Result<()> {
            let _ = self.window(id)?;
            self.graphics()?.make_current(id)
        }

        pub fn swap(&self, id: WindowId) -> Result<()> {
            let _ = self.window(id)?;
            self.graphics()?.swap(id)
        }

        pub fn set_vsync(&self, id: WindowId, enabled: bool) -> Result<()> {
            let w = self.window(id)?;
            self.vsync.set(enabled);
            if let Some(gl) = &self.graphics {
                gl.set_vsync(enabled);
            }
            self.sync_metal_layer(&w);
            Ok(())
        }

        pub fn vsync(&self, id: WindowId) -> Result<bool> {
            let _ = self.window(id)?;
            if !self.use_metal_presentation()
                && let Some(gl) = &self.graphics
            {
                return Ok(gl.vsync());
            }
            Ok(self.vsync.get())
        }

        pub fn set_ime_active(&self, id: WindowId, active: bool) -> Result<()> {
            let w = self.window(id)?;
            if !active {
                w.view.cancel_composition();
            }
            w.state.ime_active.set(active);
            Ok(())
        }

        pub fn set_ime_rect(&self, id: WindowId, rect: Rect) -> Result<()> {
            let w = self.window(id)?;
            w.state.ime_rect.set(rect);
            Ok(())
        }

        pub fn set_extended(&self, enabled: bool) {
            self.shared.extended.set(enabled);
        }

        pub fn poll(&self) -> Vec<PlatformEvent> {
            autoreleasepool(|_| {
                if !self.host_pumped {
                    let app = NSApplication::sharedApplication(self.mtm);
                    let distant_past = NSDate::distantPast();
                    let mode = unsafe { NSDefaultRunLoopMode };
                    loop {
                        let ev = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                            NSEventMask::Any,
                            Some(&distant_past),
                            mode,
                            true,
                        );
                        let Some(ev) = ev else {
                            break;
                        };
                        if ev.r#type() == NSEventType::ApplicationDefined
                            && ev.subtype().0 == WAKE_EVENT_SUBTYPE
                        {
                            continue;
                        }
                        app.sendEvent(&ev);
                    }
                }

                let windows: Vec<_> = self.windows.borrow().values().cloned().collect();
                for w in windows {
                    if w.state.destroyed.get() {
                        if !w.state.explicit_destroy.get() {
                            self.external.borrow_mut().insert(w.id.0);
                            self.windows.borrow_mut().remove(&w.id.0);
                        }
                    } else {
                        w.state.emit_metric_events(&w.view, self.mtm);
                        self.sync_metal_layer(&w);
                    }
                }

                let current_appearance = desktop::system_appearance(self.mtm);
                if self.shared.appearance.replace(current_appearance) != current_appearance
                    && self.shared.extended.get()
                {
                    self.shared
                        .events
                        .borrow_mut()
                        .push(PlatformEvent::AppearanceChanged {
                            appearance: current_appearance,
                        });
                }
            });

            let mut events = std::mem::take(&mut *self.shared.events.borrow_mut());
            events.extend(self.dialogs.take());
            events
        }

        pub fn wait(&self, timeout: Option<Duration>) -> Result<()> {
            if !self.shared.events.borrow().is_empty()
                || self.dialogs.pending()
                || self.wake.take_pending()
            {
                return Ok(());
            }
            autoreleasepool(|_| {
                let app = NSApplication::sharedApplication(self.mtm);
                let until = match timeout {
                    None => NSDate::distantFuture(),
                    Some(d) if d.is_zero() => NSDate::distantPast(),
                    Some(d) => NSDate::dateWithTimeIntervalSinceNow(d.as_secs_f64()),
                };
                let mode = unsafe { NSDefaultRunLoopMode };
                // Peek without dequeuing so `poll()` drains the Cocoa queue intact.
                let _ = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&until),
                    mode,
                    false,
                );
            });
            let _ = self.wake.take_pending();
            Ok(())
        }
    }

    impl Drop for MacOSBackend {
        fn drop(&mut self) {
            self.dialogs.shutdown();
            self.wake.shutdown();
            // Restore pointer visibility/association if captured or hidden.
            let _ = self.set_mouse_mode(MouseMode::Visible);
            let windows = std::mem::take(self.windows.get_mut());
            for (raw_id, w) in windows {
                w.state.explicit_destroy.set(true);
                w.state.destroyed.set(true);
                if let Some(gl) = &self.graphics {
                    gl.detach_window(WindowId(raw_id));
                }
                if w.state.foreign {
                    w.view.removeFromSuperview();
                } else if let Some(win) = &w.window {
                    win.setDelegate(None);
                    win.setContentView(None);
                    win.close();
                }
            }
            if self._app_delegate.is_some() {
                let app = NSApplication::sharedApplication(self.mtm);
                app.setDelegate(None);
            }
        }
    }

    fn apply_window_flags(win: &OkitWindow, flags: WindowFlags) {
        let on_top = flags.contains(WindowFlags::ALWAYS_ON_TOP);
        win.setLevel(if on_top {
            NSFloatingWindowLevel
        } else {
            NSNormalWindowLevel
        });

        let transparent = flags.contains(WindowFlags::TRANSPARENT);
        win.setOpaque(!transparent);
        if transparent {
            win.setBackgroundColor(Some(&NSColor::clearColor()));
            win.setHasShadow(false);
        } else {
            win.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
            let borderless =
                flags.contains(WindowFlags::BORDERLESS) && !flags.contains(WindowFlags::POPUP);
            win.setHasShadow(!borderless);
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use runtime::{MacOSBackend, Wake};
