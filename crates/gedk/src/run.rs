//! One-call application runner: opens the primary window, loads a default font, and drives the
//! event → update → draw → present loop for a root view (plus any secondary windows or native
//! popups opened dynamically via [`App::open_window`] / [`App::open_popup`]).
//!
//! [`run`] is the shortest path to a window. Hosts that own their event loop (audio plugins,
//! embedded panels, game-style loops) can instead drive [`Window`] and
//! [`gedk_platform::PlatformApp`] directly; `run` is a thin wrapper over those calls.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gedk_platform::render::WindowRenderer;
use gedk_platform::testing::{NotoFont, find_noto_font};
use gedk_platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, PlatformEvent, Result, WindowConfig,
    WindowFlags, WindowId, WindowMode,
};

use crate::app::{
    ManagedRoot, PendingWindowClose, PendingWindowSpec, TypedManagedRoot, WindowToken,
};
use crate::platform_services::PlatformServices;
use crate::{App, Entity, Render, Size, Window, px};

/// Options for the primary window opened by [`run`].
#[derive(Debug, Clone)]
pub struct WindowOptions {
    /// Application identifier (e.g., `"org.example.myapp"`). Sets Wayland `xdg_toplevel`
    /// `app_id` and X11 `WM_CLASS`, is passed to macOS screen keep-on assertions, and is stored
    /// for [`PlatformApp::app_id`] on Windows and headless backends. Defaults to
    /// `"gedk-platform"` when `None`.
    pub app_id: Option<String>,
    /// Window title.
    pub title: String,
    /// Initial logical width in pixels.
    pub width: u32,
    /// Initial logical height in pixels.
    pub height: u32,
    /// Optional initial top-left screen position `(x, y)` in logical coordinates.
    pub position: Option<(i32, i32)>,
    /// Whether the user can resize the window.
    pub resizable: bool,
    /// Optional minimum logical size.
    pub min_size: Option<(u32, u32)>,
    /// Optional maximum logical size.
    pub max_size: Option<(u32, u32)>,
    /// Start the window maximized when `true`.
    pub maximized: bool,
    /// Optional RGBA8 window icon `(width, height, rgba_bytes)` applied at startup.
    pub icon: Option<(u32, u32, Vec<u8>)>,
    /// Display backend. [`Backend::Auto`] picks Wayland, then X11, on Linux.
    pub backend: Backend,
    /// When to publish the accessibility tree to the OS.
    pub accessibility: AccessibilityMode,
    /// Color the window is cleared to before each frame, as RGBA components in 0..=1 (sRGB values,
    /// passed to the GPU unchanged).
    pub clear_color: [f32; 4],
    /// Stop after this many loop iterations. Useful for smoke tests and benchmarks.
    pub max_frames: Option<u64>,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            app_id: None,
            title: "gedk".to_string(),
            width: 960,
            height: 640,
            position: None,
            resizable: true,
            min_size: None,
            max_size: None,
            maximized: false,
            icon: None,
            backend: Backend::Auto,
            accessibility: AccessibilityMode::Auto,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            max_frames: None,
        }
    }
}

type CloseHandler = Box<dyn FnMut(&mut Window, &mut App) -> bool>;

/// Mutable access to the application state while [`run_with_renderer`] (or [`run`]) builds the
/// root view.
pub struct CustomRunContext<'a, R: WindowRenderer> {
    /// The retained UI application (entities, keymap, globals, fonts, live platform services).
    pub app: &'a mut App,
    /// The platform layer (windows, displays, clipboard, text engine).
    pub platform: &'a PlatformApp,
    /// The active window renderer, or `None` on the headless backend. Use it to register images
    /// and monochrome sprites before the first frame.
    pub renderer: Option<&'a mut R>,
    close_handler: &'a mut Option<CloseHandler>,
}

impl<R: WindowRenderer> CustomRunContext<'_, R> {
    /// Registers a close-request interceptor on the primary window (for example, to prompt before
    /// discarding unsaved changes). Return `true` to allow closing or `false` to cancel.
    pub fn on_close_requested(
        &mut self,
        handler: impl FnMut(&mut Window, &mut App) -> bool + 'static,
    ) {
        *self.close_handler = Some(Box::new(handler));
    }
}

/// Default [`CustomRunContext`] bound to [`gedk_renderer::Renderer2D`].
#[cfg(feature = "renderer-gpu")]
pub type RunContext<'a> = CustomRunContext<'a, gedk_renderer::Renderer2D>;

struct ManagedWindow {
    window_id: WindowId,
    token: Option<WindowToken>,
    window: Window,
    root: Box<dyn ManagedRoot>,
    clear_color: [f32; 4],
    close_on_focus_loss: bool,
    focused: bool,
}

/// Opens a window and runs `build`'s root view until the primary window is closed or
/// [`App::quit`] is called.
///
/// `build` runs once, after the platform, renderer, live [`PlatformServices`], and default font
/// are ready, and returns the root view. Register key bindings, fonts, close interceptors, and
/// globals through [`RunContext`] there.
///
/// Views and event handlers can reach platform services (clipboard, URL opening, native file
/// dialogs, mouse modes, window icons, custom cursors, screen keep-on, and OS accessibility
/// preferences) through `cx.platform()` or the convenience methods on [`App`] / [`crate::Context`],
/// and can open secondary top-level windows or native popups with [`App::open_window`] and
/// [`App::open_popup`].
///
/// When idle with no pending animations, timers, or tasks, the loop blocks in
/// [`PlatformApp::wait_events`] and wakes immediately on OS input, AccessKit actions, file-dialog
/// results, scheduled timers, or background task completion.
///
/// Only one [`PlatformApp`] can exist per process, so `run` can be called once.
///
/// ```no_run
/// use gedk::prelude::*;
///
/// struct Hello;
///
/// impl Render for Hello {
///     fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
///         div().size_full().flex().items_center().justify_center().child("Hello, gedk")
///     }
/// }
///
/// fn main() -> gedk::platform::Result<()> {
///     gedk::run(WindowOptions::default(), |cx| cx.app.new_entity(|_| Hello))
/// }
/// ```
#[cfg(feature = "renderer-gpu")]
pub fn run<V: Render + 'static>(
    options: WindowOptions,
    build: impl FnOnce(&mut RunContext<'_>) -> Entity<V>,
) -> Result<()> {
    run_with_renderer(options, gedk_renderer::Renderer2D::new, build)
}

/// Opens a window and runs `build`'s root view using any caller-supplied [`WindowRenderer`]
/// implementation (for example, a custom renderer built against MIT `gedk-platform`).
pub fn run_with_renderer<V: Render + 'static, R: WindowRenderer>(
    options: WindowOptions,
    make_renderer: impl FnOnce(&PlatformApp) -> Result<R>,
    build: impl FnOnce(&mut CustomRunContext<'_, R>) -> Entity<V>,
) -> Result<()> {
    let platform = Rc::new(RefCell::new(PlatformApp::new(PlatformConfig {
        backend: options.backend,
        accessibility_mode: options.accessibility,
        app_id: options.app_id.clone(),
        title: options.title.clone(),
        width: options.width,
        height: options.height,
        resizable: options.resizable,
        ..Default::default()
    })?));

    let (
        bundled_ids,
        default_font,
        text_engine,
        mut renderer,
        waker,
        metrics,
        appearance,
        a11y_prefs,
    ) = {
        let p = platform.borrow();
        if let Some((x, y)) = options.position {
            let _ = p.set_window_position(WindowId::PRIMARY, x, y);
        }
        if let Some((w, h)) = options.min_size {
            p.set_window_min_size(WindowId::PRIMARY, w, h)?;
        }
        if let Some((w, h)) = options.max_size {
            let _ = p.set_window_max_size(WindowId::PRIMARY, w, h);
        }
        if options.maximized {
            let _ = p.set_window_mode(WindowId::PRIMARY, WindowMode::Maximized);
        }
        if let Some((w, h, ref rgba)) = options.icon {
            p.set_icon(w, h, rgba)?;
            let _ = p.set_window_icon(WindowId::PRIMARY, w, h, rgba);
        }

        let mut text_engine = p.text_engine();
        #[cfg(feature = "bundled-fonts")]
        let bundled_ids = match crate::bundled_fonts::load_into_engine(&mut text_engine) {
            Ok(ids) => Some(ids),
            Err(err) => {
                crate::logging::okit_warn!(
                    "failed to load bundled default fonts ({err}); falling back to system fonts"
                );
                None
            }
        };
        #[cfg(not(feature = "bundled-fonts"))]
        let bundled_ids: Option<()> = None;

        let default_font = {
            #[cfg(feature = "bundled-fonts")]
            {
                bundled_ids.map(|ids| ids.sans)
            }
            #[cfg(not(feature = "bundled-fonts"))]
            {
                None
            }
        }
        .or_else(|| {
            text_engine
                .load_system_font("sans-serif", 400, 100, false)
                .ok()
        })
        .or_else(|| {
            find_noto_font(NotoFont::Latin)
                .ok()
                .flatten()
                .and_then(|path| text_engine.load_font_file(path).ok())
        });
        if default_font.is_none() {
            crate::logging::okit_warn!(
                "no default system sans-serif or Noto Latin font found; text will not render until a font is registered"
            );
        }

        let renderer = if p.active_backend() == Backend::Headless {
            None
        } else {
            Some(make_renderer(&p)?)
        };

        let waker = p.waker()?;
        let metrics = p.window_metrics(WindowId::PRIMARY)?;
        let appearance = p.appearance().unwrap_or_default();
        let a11y_prefs = p.accessibility_preferences().unwrap_or_default();
        (
            bundled_ids,
            default_font,
            text_engine,
            renderer,
            waker,
            metrics,
            appearance,
            a11y_prefs,
        )
    };

    let mut app = App::new();
    app.attach_text_engine(text_engine, default_font);
    #[cfg(feature = "bundled-fonts")]
    if let Some(ids) = bundled_ids {
        crate::bundled_fonts::register_on_app(&mut app, ids);
    }
    #[cfg(not(feature = "bundled-fonts"))]
    {
        let _ = bundled_ids;
        if let Some(engine) = app.text_engine_mut()
            && let Ok(mono) = engine.load_system_font("monospace", 400, 100, false)
        {
            app.register_font_family("monospace", mono);
        }
    }
    app.attach_event_waker(waker);
    // Attach live PlatformServices BEFORE `build` so startup code calling `cx.app.clipboard()`,
    // `cx.app.platform()`, etc. reaches the real OS backend instead of the in-memory test host.
    app.attach_platform_services(PlatformServices::from_platform(Rc::clone(&platform)));

    let mut primary_close_handler: Option<CloseHandler> = None;
    let root = {
        let p = platform.borrow();
        build(&mut CustomRunContext {
            app: &mut app,
            platform: &p,
            renderer: renderer.as_mut(),
            close_handler: &mut primary_close_handler,
        })
    };

    let mut primary_window = Window::new(
        WindowId::PRIMARY,
        Size::new(
            px(metrics.logical_size.0 as f32),
            px(metrics.logical_size.1 as f32),
        ),
        metrics.scale_factor,
    );
    primary_window.set_os_preferences(appearance, a11y_prefs);
    if let Some(handler) = primary_close_handler {
        primary_window.on_close_requested(handler);
    }

    let mut windows = vec![ManagedWindow {
        window_id: WindowId::PRIMARY,
        token: None,
        window: primary_window,
        root: Box::new(TypedManagedRoot { entity: root }),
        clear_color: options.clear_color,
        close_on_focus_loss: false,
        focused: true,
    }];
    let mut active_cursor_window = WindowId::PRIMARY;

    let mut frames = 0u64;
    loop {
        if app.is_quit_requested() || options.max_frames.is_some_and(|max| frames >= max) {
            return Ok(());
        }
        frames += 1;

        // 1. Process queued secondary window / popup opens.
        for req in app.take_pending_window_opens() {
            let (cfg, pos, min_sz, max_sz, maximized, icon, clear_color, close_on_blur) =
                match req.spec {
                    PendingWindowSpec::TopLevel(opts) => {
                        let flags = if opts.resizable {
                            WindowFlags::RESIZABLE
                        } else {
                            WindowFlags::empty()
                        };
                        (
                            WindowConfig {
                                title: opts.title,
                                width: opts.width.max(1),
                                height: opts.height.max(1),
                                flags,
                                parent: None,
                                foreign_parent: None,
                                anchor: None,
                            },
                            opts.position,
                            opts.min_size,
                            opts.max_size,
                            opts.maximized,
                            opts.icon,
                            opts.clear_color,
                            false,
                        )
                    }
                    PendingWindowSpec::Popup(opts) => (
                        WindowConfig {
                            title: String::new(),
                            width: opts.rect.width.round().max(1.0) as u32,
                            height: opts.rect.height.round().max(1.0) as u32,
                            flags: WindowFlags::POPUP | WindowFlags::BORDERLESS,
                            parent: Some(opts.parent),
                            foreign_parent: None,
                            anchor: Some(opts.rect),
                        },
                        None,
                        None,
                        None,
                        false,
                        None,
                        opts.clear_color,
                        opts.close_on_focus_loss,
                    ),
                };

            let created = {
                let mut p = platform.borrow_mut();
                match p.create_window(cfg) {
                    Ok(wid) => {
                        if let Some((x, y)) = pos {
                            let _ = p.set_window_position(wid, x, y);
                        }
                        if let Some((w, h)) = min_sz {
                            let _ = p.set_window_min_size(wid, w, h);
                        }
                        if let Some((w, h)) = max_sz {
                            let _ = p.set_window_max_size(wid, w, h);
                        }
                        if maximized {
                            let _ = p.set_window_mode(wid, WindowMode::Maximized);
                        }
                        if let Some((w, h, ref rgba)) = icon {
                            let _ = p.set_window_icon(wid, w, h, rgba);
                        }
                        let m = p.window_metrics(wid).ok();
                        let ap = p.appearance().unwrap_or(appearance);
                        let pr = p.accessibility_preferences().unwrap_or(a11y_prefs);
                        Some((wid, m, ap, pr))
                    }
                    Err(err) => {
                        crate::logging::okit_warn!("failed to create secondary window: {err}");
                        None
                    }
                }
            };

            if let Some((wid, m, ap, pr)) = created {
                let (lw, lh, sf) = m
                    .map(|m| {
                        (
                            m.logical_size.0 as f32,
                            m.logical_size.1 as f32,
                            m.scale_factor,
                        )
                    })
                    .unwrap_or((320.0, 240.0, 1.0));
                let mut ui_window = Window::new(wid, Size::new(px(lw), px(lh)), sf);
                ui_window.set_os_preferences(ap, pr);
                let managed_root = (req.build)(&mut ui_window, &mut app);
                windows.push(ManagedWindow {
                    window_id: wid,
                    token: Some(req.token),
                    window: ui_window,
                    root: managed_root,
                    clear_color,
                    close_on_focus_loss: close_on_blur,
                    focused: true,
                });
                active_cursor_window = wid;
            }
        }

        // 2. Process queued programmatic window closes.
        let mut to_close_ids: Vec<WindowId> = Vec::new();
        for close in app.take_pending_window_closes() {
            match close {
                PendingWindowClose::Id(id) => to_close_ids.push(id),
                PendingWindowClose::Token(tok) => {
                    if let Some(mw) = windows.iter().find(|w| w.token == Some(tok)) {
                        to_close_ids.push(mw.window_id);
                    }
                }
            }
        }

        // 3. Poll OS events and dispatch to every managed window.
        let events = platform.borrow_mut().poll_platform_events()?;
        for event in events {
            match &event {
                PlatformEvent::PointerMoved { window_id, .. }
                | PlatformEvent::PointerEntered { window_id } => {
                    active_cursor_window = *window_id;
                }
                PlatformEvent::WindowFocusChanged { window_id, focused } => {
                    if *focused {
                        active_cursor_window = *window_id;
                    }
                    if let Some(mw) = windows.iter_mut().find(|w| w.window_id == *window_id) {
                        mw.focused = *focused;
                        if !*focused && mw.close_on_focus_loss {
                            to_close_ids.push(*window_id);
                        }
                    }
                }
                PlatformEvent::WindowCloseRequested { window_id } => {
                    if let Some(mw) = windows.iter_mut().find(|w| w.window_id == *window_id)
                        && mw.window.should_close(&mut app)
                    {
                        to_close_ids.push(*window_id);
                    }
                    continue;
                }
                _ => {}
            }
            for mw in &mut windows {
                mw.window.handle_platform_event(&event, &mut app);
            }
        }

        // Apply any closed windows (exiting cleanly if primary or all windows closed).
        if !to_close_ids.is_empty() {
            to_close_ids.sort_by_key(|w| w.raw());
            to_close_ids.dedup();
            for wid in to_close_ids {
                if wid == WindowId::PRIMARY {
                    return Ok(());
                }
                if let Some(idx) = windows.iter().position(|w| w.window_id == wid) {
                    let mut closed = windows.remove(idx);
                    // The renderer outlives the window, so free its image textures now.
                    if let Some(renderer) = renderer.as_mut() {
                        closed.window.clear_lazy_image_cache();
                        let _ = closed.window.upload_pending_images(renderer);
                    }
                    let _ = platform.borrow_mut().destroy_window(wid);
                }
            }
            if windows.is_empty() {
                return Ok(());
            }
        }

        if app.is_quit_requested() {
            return Ok(());
        }

        // 4. Drain foreground tasks, UI-thread async futures, and due timers.
        app.drain_foreground_tasks();
        if app.is_quit_requested() {
            return Ok(());
        }

        // 5. Tick animation clocks and redraw dirty windows.
        let mut any_redrew = false;
        for mw in &mut windows {
            mw.window.tick_animation_clock();
            if mw.root.draw_if_needed(&mut mw.window, &mut app) {
                any_redrew = true;
                let mut p = platform.borrow_mut();
                if mw.window_id == active_cursor_window {
                    mw.window.sync_platform_state(&p)?;
                }
                mw.window.sync_accessibility(&mut p)?;
                if let Some(renderer) = renderer.as_mut() {
                    mw.window
                        .render_to_renderer(renderer, &mut p, mw.clear_color)?;
                }
            }
        }

        let any_needs_redraw = windows
            .iter()
            .any(|mw| mw.root.needs_redraw(&mw.window, &app));
        let any_animating = windows
            .iter()
            .any(|mw| mw.window.has_pending_animation_frame());

        if !any_redrew
            && options.max_frames.is_none()
            && !app.has_pending_foreground_work()
            && !app.has_pending_window_ops()
            && !any_needs_redraw
        {
            let anim_timeout = if any_animating {
                Some(Duration::from_millis(8))
            } else {
                None
            };
            let timer_timeout = app.next_timer_deadline();
            let timeout = match (anim_timeout, timer_timeout) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            platform.borrow().wait_events(timeout)?;
        }
    }
}
