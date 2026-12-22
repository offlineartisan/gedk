//! Device panels: gedk views that the plug-in runtime opens as the device's editor.
//!
//! A panel is an ordinary gedk view. It keeps the [`Device`] it gets in
//! [`DevicePanel::new`], and its `render` builds elements from the device's values:
//!
//! ```ignore
//! use gedk_fx_ui::prelude::*;
//! use crate::params;
//!
//! pub struct Panel {
//!     device: Device,
//! }
//!
//! impl DevicePanel for Panel {
//!     const SIZE: (u32, u32) = (240, 120);
//!
//!     fn new(device: Device, _cx: &mut Context<Self>) -> Self {
//!         Self { device }
//!     }
//! }
//!
//! impl Render for Panel {
//!     fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
//!         let theme = window.theme(cx.app());
//!         div()
//!             .size_full()
//!             .flex()
//!             .items_center()
//!             .justify_center()
//!             .bg(theme.background)
//!             .child(knob(&self.device, params::GAIN))
//!     }
//! }
//! ```
//!
//! [`PanelHost`] mounts a panel: inside a plug-in host's window, or with no window for
//! tests and offscreen renders. The panel redraws when the device's
//! [`revision`](Device::revision) changes, so a panel that only reads the device never needs
//! to call `cx.notify()` itself.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use gedk::prelude::*;
use gedk_platform::{
    AccessibilityPreferences, Appearance, Backend, ForeignParent,
    PlatformApp, PlatformConfig, PlatformError, PlatformEvent, PrimaryWindowMode,
    WindowConfig, WindowId,
};
use gedk_renderer::{OffscreenGlRenderer, Renderer2D};

use crate::device::{Device, DevicePort};

/// The font that panels draw text with unless they load their own: JetBrains Mono
/// (SIL Open Font License 1.1, see `assets/OFL.txt`).
pub const PANEL_FONT: &[u8] = include_bytes!("../assets/JetBrainsMono-Regular.ttf");

/// An gedk view that is a device's editor.
pub trait DevicePanel: Render + Sized + 'static {
    /// The logical size the editor opens at, in pixels.
    const SIZE: (u32, u32);

    /// Builds the panel for `device`.
    fn new(device: Device, cx: &mut Context<Self>) -> Self;
}

/// A mounted panel's root view, without its type.
pub trait PanelRoot {
    /// Draws the view into `window`.
    fn draw(&self, window: &mut Window, app: &mut App);
    /// Draws the view when it or the window changed. Returns whether it drew.
    fn draw_if_needed(&self, window: &mut Window, app: &mut App) -> bool;
    /// Marks the view as changed.
    fn notify(&self, app: &mut App);
}

impl<V: Render + 'static> PanelRoot for Entity<V> {
    fn draw(&self, window: &mut Window, app: &mut App) {
        window.draw(self, app);
    }

    fn draw_if_needed(&self, window: &mut Window, app: &mut App) -> bool {
        window.draw_if_needed(self, app)
    }

    fn notify(&self, app: &mut App) {
        app.update_entity(self, |_, cx| cx.notify());
    }
}

/// How to build a device's panel: its size and a function that mounts it.
#[derive(Clone, Copy)]
pub struct PanelSpec {
    /// The logical size the editor opens at.
    pub size: (u32, u32),
    /// Mounts the panel's root view in `app`.
    pub mount: fn(Device, &mut App) -> Box<dyn PanelRoot>,
}

impl PanelSpec {
    /// The spec of panel type `P`.
    pub const fn of<P: DevicePanel>() -> Self {
        Self {
            size: P::SIZE,
            mount: mount::<P>,
        }
    }
}

fn mount<P: DevicePanel>(device: Device, app: &mut App) -> Box<dyn PanelRoot> {
    Box::new(app.new_entity(|cx| P::new(device, cx)))
}

/// The colour a panel window is cleared to before each frame.
const CLEAR_COLOR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

/// The platform that every panel of this thread draws through.
///
/// gedk allows one `PlatformApp` per process, for the life of the process, so the
/// registry is created by the first panel and never dropped. Each embedded panel is one
/// child window of it.
struct Registry {
    platform: PlatformApp,
    renderer: Option<Renderer2D>,
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    offscreen: Option<OffscreenGlRenderer>,
    /// Events taken from the platform for each window, waiting for its panel's tick.
    queues: HashMap<WindowId, Vec<PlatformEvent>>,
}

thread_local! {
    static REGISTRY: RefCell<Option<Registry>> = const { RefCell::new(None) };
}

/// Runs `f` on this thread's registry, creating it for `backend` when it does not exist.
fn with_registry<R>(
    backend: Backend,
    f: impl FnOnce(&mut Registry) -> Result<R, String>,
) -> Result<R, String> {
    REGISTRY.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let config = PlatformConfig {
                backend,
                primary_window_mode: PrimaryWindowMode::Hidden,
                host_pumped: true,
                ..Default::default()
            };
            let platform = PlatformApp::new(config).map_err(|e| match e {
                PlatformError::AlreadyInitialized | PlatformError::AlreadyShutDown => {
                    "the panels of one plug-in must all run on one thread".to_string()
                }
                e => format!("platform: {e}"),
            })?;
            *slot = Some(Registry {
                platform,
                renderer: None,
                #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
                offscreen: None,
                queues: HashMap::new(),
            });
        }
        let registry = slot.as_mut().expect("registry");
        f(registry)
    })
}

/// Runs `f` on this thread's registry when it exists.
fn with_existing<R>(f: impl FnOnce(&mut Registry) -> R) -> Option<R> {
    REGISTRY.with(|cell| cell.borrow_mut().as_mut().map(f))
}

impl Registry {
    /// Takes the platform's pending events into the per-window queues.
    fn pump(&mut self) {
        if let Ok(events) = self.platform.poll_platform_events() {
            for event in events {
                if let Some(id) = event_window(&event) {
                    self.queues.entry(id).or_default().push(event);
                }
            }
        }
    }
}

/// The window an event belongs to.
fn event_window(event: &PlatformEvent) -> Option<WindowId> {
    match event {
        PlatformEvent::WindowCloseRequested { window_id }
        | PlatformEvent::WindowDestroyed { window_id }
        | PlatformEvent::WindowResized { window_id, .. }
        | PlatformEvent::WindowScaleChanged { window_id, .. }
        | PlatformEvent::WindowFocusChanged { window_id, .. }
        | PlatformEvent::PointerMoved { window_id, .. }
        | PlatformEvent::PointerButton { window_id, .. }
        | PlatformEvent::PointerScroll { window_id, .. }
        | PlatformEvent::Key { window_id, .. }
        | PlatformEvent::TextInput { window_id, .. }
        | PlatformEvent::ImePreedit { window_id, .. }
        | PlatformEvent::ImeCommit { window_id, .. }
        | PlatformEvent::AccessibilityAction { window_id, .. } => Some(*window_id),
        _ => None,
    }
}

/// Loads [`PANEL_FONT`] into the platform's text engine and attaches the engine to `app`.
fn attach_text(platform: &PlatformApp, app: &mut App) {
    let mut engine = platform.text_engine();
    let font = engine.load_font_bytes(PANEL_FONT).ok();
    app.attach_text_engine(engine, font);
}

/// A mounted panel: its gedk app, window and root view, and its child window when
/// it is embedded in a host.
///
/// A host is tied to the thread that made it. Every panel of one plug-in must be made on
/// the same thread, because gedk has one platform per process.
pub struct PanelHost {
    app: App,
    window: Window,
    root: Box<dyn PanelRoot>,
    device: Device,
    child: Option<WindowId>,
    size: (u32, u32),
    scale: f32,
    seen_revision: u64,
    frames: u64,
}

impl PanelHost {
    /// Mounts the panel with no window. Draw it with [`Self::tick`] and read its pixels
    /// with [`Self::render_rgba`]. On a thread that has embedded panels, it shares their
    /// platform.
    pub fn headless(spec: &PanelSpec, port: Arc<dyn DevicePort>, scale: f32) -> Result<Self, String> {
        let mut app = App::new();
        with_registry(Backend::Headless, |r| {
            attach_text(&r.platform, &mut app);
            Ok(())
        })?;
        Ok(Self::mount(spec, port, app, None, scale))
    }

    /// Opens the panel as a child window of a plug-in host's window `parent`.
    pub fn embedded(
        spec: &PanelSpec,
        port: Arc<dyn DevicePort>,
        parent: ForeignParent,
        scale: f32,
    ) -> Result<Self, String> {
        let backend = match parent {
            ForeignParent::X11(_) => Backend::X11,
            ForeignParent::Win32(_) => Backend::Windows,
            ForeignParent::AppKit(_) => Backend::MacOS,
        };
        let mut app = App::new();
        let child = with_registry(backend, |r| {
            if r.platform.active_backend() != backend {
                return Err(format!(
                    "this thread's panels use the {:?} backend, not {backend:?}",
                    r.platform.active_backend()
                ));
            }
            let child = r
                .platform
                .create_window(WindowConfig {
                    title: "gedk".to_string(),
                    width: spec.size.0.max(1),
                    height: spec.size.1.max(1),
                    foreign_parent: Some(parent),
                    ..Default::default()
                })
                .map_err(|e| format!("child window: {e}"))?;
            if r.renderer.is_none() {
                match Renderer2D::new(&r.platform) {
                    Ok(renderer) => r.renderer = Some(renderer),
                    Err(e) => {
                        let _ = r.platform.destroy_window(child);
                        return Err(format!("renderer: {e}"));
                    }
                }
            }
            attach_text(&r.platform, &mut app);
            if let Ok(waker) = r.platform.waker() {
                app.attach_event_waker(waker);
            }
            r.queues.insert(child, Vec::new());
            Ok(child)
        })?;
        Ok(Self::mount(spec, port, app, Some(child), scale))
    }

    fn mount(
        spec: &PanelSpec,
        port: Arc<dyn DevicePort>,
        mut app: App,
        child: Option<WindowId>,
        scale: f32,
    ) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let device = Device::new(port);
        let root = (spec.mount)(device.clone(), &mut app);
        let size = (spec.size.0.max(1), spec.size.1.max(1));
        let mut window = Window::new(
            child.unwrap_or(WindowId::PRIMARY),
            Size::new(px(size.0 as f32), px(size.1 as f32)),
            scale,
        );
        if child.is_none() {
            window.set_os_preferences(Appearance::Dark, AccessibilityPreferences::default());
        }
        let seen_revision = device.revision();
        let mut host = Self {
            app,
            window,
            root,
            device,
            child,
            size,
            scale,
            seen_revision,
            frames: 0,
        };
        host.root.draw(&mut host.window, &mut host.app);
        host.present();
        host
    }

    /// The device the panel controls.
    pub fn device(&self) -> &Device {
        &self.device
    }

    /// The logical size of the panel.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Whether the panel has a window in a host.
    pub fn is_embedded(&self) -> bool {
        self.child.is_some()
    }

    /// The gedk window, for tests that read the scene or the accessibility tree.
    pub fn window(&self) -> &Window {
        &self.window
    }

    /// The gedk app, for tests.
    pub fn app_mut(&mut self) -> &mut App {
        &mut self.app
    }

    /// The number of frames drawn so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Dispatches one platform event, such as a mouse event in tests.
    pub fn dispatch(&mut self, event: &PlatformEvent) {
        self.window.handle_platform_event(event, &mut self.app);
    }

    /// Runs one frame: takes the host window's events, redraws when the panel or the
    /// device changed, and presents the frame. Returns whether it drew.
    pub fn tick(&mut self) -> bool {
        if let Some(child) = self.child {
            let events = with_existing(|r| {
                r.pump();
                r.queues.get_mut(&child).map(std::mem::take).unwrap_or_default()
            })
            .unwrap_or_default();
            for event in &events {
                self.window.handle_platform_event(event, &mut self.app);
            }
        }
        self.app.drain_foreground_tasks();
        self.window.tick_animation_clock();
        let revision = self.device.revision();
        if revision != self.seen_revision {
            self.seen_revision = revision;
            self.root.notify(&mut self.app);
        }
        let drew = self.root.draw_if_needed(&mut self.window, &mut self.app);
        if drew {
            self.present();
        }
        drew
    }

    /// Resizes the panel to logical `(width, height)` and redraws it.
    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        self.size = (width, height);
        if let Some(child) = self.child {
            with_existing(|r| {
                let _ = r.platform.set_window_size(child, width, height);
            });
        }
        self.window.set_viewport_size(
            Size::new(px(width as f32), px(height as f32)),
            self.scale,
        );
        self.root.draw(&mut self.window, &mut self.app);
        self.present();
    }

    fn present(&mut self) {
        self.frames += 1;
        if self.child.is_none() {
            return;
        }
        let window = &mut self.window;
        with_existing(|r| {
            let _ = window.sync_platform_state(&r.platform);
            let _ = window.sync_accessibility(&mut r.platform);
            if let Some(renderer) = r.renderer.as_mut() {
                let _ = window.render_to_renderer(renderer, &mut r.platform, CLEAR_COLOR);
            }
        });
    }

    /// Draws the current frame offscreen and returns `(width, height, rgba8)` in physical
    /// pixels, top-down with straight alpha. Supported on Linux, Windows and macOS.
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    pub fn render_rgba(&mut self) -> Result<(u32, u32, Vec<u8>), String> {
        Err("offscreen rendering is not available on this platform".to_string())
    }

    /// Draws the current frame offscreen and returns `(width, height, rgba8)` in physical
    /// pixels, top-down with straight alpha. Supported on Linux, Windows and macOS.
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    pub fn render_rgba(&mut self) -> Result<(u32, u32, Vec<u8>), String> {
        self.root.draw(&mut self.window, &mut self.app);
        let w = (self.size.0 as f32 * self.scale).round() as u32;
        let h = (self.size.1 as f32 * self.scale).round() as u32;
        let scale = self.scale;
        let window = &self.window;
        with_existing(|r| {
            if r.offscreen.is_none() {
                r.offscreen =
                    Some(OffscreenGlRenderer::new().map_err(|e| format!("offscreen GL: {e}"))?);
            }
            let gl = r.offscreen.as_mut().expect("offscreen renderer");
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            window
                .upload_pending_images_offscreen(gl)
                .map_err(|e| format!("images: {e}"))?;
            let text = r.platform.text_engine();
            let rgba = gl
                .render_scene_with_text_to_rgba(window.scene(), &text, w, h, scale, CLEAR_COLOR)
                .map_err(|e| format!("render: {e}"))?;
            Ok((w, h, rgba))
        })
        .unwrap_or_else(|| Err("no platform on this thread".to_string()))
    }
}

impl Drop for PanelHost {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            with_existing(|r| {
                r.queues.remove(&child);
                let _ = r.platform.destroy_window(child);
            });
        }
    }
}
