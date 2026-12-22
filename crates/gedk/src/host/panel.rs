use super::*;
use crate::platform::render::SceneRenderer;
use crate::platform::{
    FontId, KeyLocation, Modifiers, PixelOrigin, PlatformError, PlatformEvent, TextEngine,
    WindowId, key_name_to_keycode,
};
use crate::runner::SceneFrameStats as FrameStats;
use crate::{App, Entity, Size, Window, px};
use gedk_renderer::OffscreenRenderer;
use std::any::TypeId;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::{Rc, Weak};
use std::time::Instant;

struct SharedGraphics {
    renderer: RefCell<OffscreenRenderer>,
    text: TextEngine,
    default_font: FontId,
}

thread_local! {
    static SHARED_GRAPHICS: RefCell<HashMap<TypeId, Weak<SharedGraphics>>> =
        RefCell::new(HashMap::new());
}

fn shared_graphics<V: HostView + 'static>() -> crate::platform::Result<Rc<SharedGraphics>> {
    let key = TypeId::of::<V>();
    SHARED_GRAPHICS.with(|map| {
        let mut map = map.borrow_mut();
        if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
            return Ok(existing);
        }
        let renderer = OffscreenRenderer::with_mode(V::RENDER_MODE)?;
        let mut text = TextEngine::independent();
        let default_font = if let Some(font) = V::font() {
            text.load_font_bytes(font)?
        } else {
            text.load_system_font("sans-serif", 400, 100, false)?
        };
        let created = Rc::new(SharedGraphics {
            renderer: RefCell::new(renderer),
            text,
            default_font,
        });
        map.insert(key, Rc::downgrade(&created));
        Ok(created)
    })
}

struct SharedRunner<V: HostView> {
    app: App,
    window: Window,
    root: Entity<V>,
    graphics: Rc<SharedGraphics>,
    pixels: Vec<u8>,
    origin: PixelOrigin,
    size: (u32, u32),
    clear: Option<[f32; 4]>,
    rendered: bool,
    /// The control that held focus when the host moved focus to another pane.
    parked_focus: Option<crate::FocusId>,
    /// The focus the host last reported for this pane; `None` until it reports one.
    pane_focused: Option<bool>,
}

impl<V: HostView> SharedRunner<V> {
    fn new(size: (u32, u32), scale: f32) -> crate::platform::Result<Self> {
        let graphics = shared_graphics::<V>()?;
        let mut app = App::new();
        app.attach_text_engine(graphics.text.clone(), None);
        app.set_default_font(graphics.default_font);
        let root = app.new_entity(V::new);
        let window = Window::new(
            WindowId::PRIMARY,
            Size::new(px(size.0 as f32 / scale), px(size.1 as f32 / scale)),
            scale,
        );
        Ok(Self {
            app,
            window,
            root,
            graphics,
            pixels: Vec::new(),
            origin: PixelOrigin::BottomLeft,
            size,
            clear: None,
            rendered: false,
            parked_focus: None,
            pane_focused: None,
        })
    }
    fn resize(&mut self, size: (u32, u32), scale: f32) -> crate::platform::Result<()> {
        if size.0 == 0
            || size.1 == 0
            || size.0 > i32::MAX as u32
            || size.1 > i32::MAX as u32
            || !scale.is_finite()
            || scale < 0.25
        {
            return Err(PlatformError::InvalidArgument(
                "invalid offscreen size or scale".into(),
            ));
        }
        if self.size != size || self.window.scale_factor() != scale {
            self.window.set_viewport_size(
                Size::new(px(size.0 as f32 / scale), px(size.1 as f32 / scale)),
                scale,
            );
            self.size = size;
            self.rendered = false;
        }
        Ok(())
    }
    fn event(&mut self, event: &PlatformEvent) {
        // A module is one pane of the host's window. When the host moves focus to another
        // pane, park this pane's focus so it stops drawing a focus ring and caret beside the
        // host's own, then give it back when the host returns focus.
        if let PlatformEvent::WindowFocusChanged { focused, .. } = *event {
            self.pane_focused = Some(focused);
            if focused {
                let parked = self.parked_focus.take();
                if let Some(id) = parked.filter(|_| self.window.focused_id().is_none()) {
                    self.window.focus_id(id, &mut self.app);
                }
            } else if let Some(id) = self.window.focused_id() {
                self.parked_focus = Some(id);
                self.window.blur(&mut self.app);
            }
        }
        self.window.handle_platform_event(event, &mut self.app);
    }
    fn wants_tick(&mut self) -> bool {
        !self.rendered
            || self.window.needs_redraw_for(&self.root, &self.app)
            || self.window.has_pending_animation_frame()
            || self.window.has_pending_image_decodes()
            || self.app.has_pending_foreground_work()
            || self.app.has_pending_async_tasks()
            || self.app.next_timer_deadline().is_some()
    }
    fn pixels(&self) -> &[u8] {
        &self.pixels
    }
    fn frame(&mut self, clear: [f32; 4]) -> crate::platform::Result<FrameStats> {
        let start = Instant::now();
        self.app.drain_foreground_tasks();
        self.window.tick_animation_clock();
        let mut changed = self.window.draw_if_needed(&self.root, &mut self.app);
        if self.pane_focused == Some(false)
            && let Some(id) = self.window.focused_id()
        {
            // The view focused a control while the host's focus is in another pane.
            // Hold it until the host returns focus.
            self.parked_focus = Some(id);
            self.window.blur(&mut self.app);
            changed |= self.window.draw_if_needed(&self.root, &mut self.app);
        }
        let mut stats = FrameStats {
            preparation: start.elapsed(),
            ..Default::default()
        };
        if changed || !self.rendered || self.clear != Some(clear) {
            self.rendered = false;
            let start = Instant::now();
            let mut renderer = self.graphics.renderer.borrow_mut();
            self.window.upload_pending_images(&mut *renderer)?;
            stats.render = renderer.render_scene_to_bgra(
                self.window.scene(),
                self.app.text_engine().expect("runner text engine"),
                self.size,
                self.window.scale_factor(),
                clear,
                self.origin,
                &mut self.pixels,
            )?;
            stats.render_readback = start.elapsed();
            stats.redrawn = true;
            self.rendered = true;
            self.clear = Some(clear);
        }
        Ok(stats)
    }
}

struct Panel<V: HostView> {
    runner: SharedRunner<V>,
    error: String,
    failed: bool,
}
impl InputEvent {
    pub fn platform(self) -> Option<PlatformEvent> {
        if !self.x.is_finite() || !self.y.is_finite() {
            return None;
        }
        let window_id = WindowId::PRIMARY;
        let modifiers = Modifiers::from_bits_truncate(self.modifiers);
        let key = std::str::from_utf8(self.key.split(|b| *b == 0).next()?).ok()?;
        Some(match self.kind {
            0 => PlatformEvent::PointerMoved {
                window_id,
                x: self.x,
                y: self.y,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers,
            },
            1 => PlatformEvent::PointerButton {
                window_id,
                x: self.x,
                y: self.y,
                button: self.code,
                pressed: self.pressed != 0,
                modifiers,
            },
            2 => PlatformEvent::Key {
                window_id,
                keycode: key_name_to_keycode(key)?,
                physical_keycode: key_name_to_keycode(key)?,
                unicode: None,
                location: KeyLocation::Unspecified,
                pressed: self.pressed != 0,
                echo: false,
                modifiers,
            },
            3 => PlatformEvent::WindowFocusChanged {
                window_id,
                focused: self.pressed != 0,
            },
            4 => PlatformEvent::PointerScroll {
                window_id,
                x: self.x,
                y: self.y,
                delta_x: 0.0,
                delta_y: self.code as i32 as f32,
                modifiers,
            },
            5 => PlatformEvent::TextInput {
                window_id,
                text: key.to_owned(),
            },
            6 => PlatformEvent::PointerExited { window_id },
            7 => PlatformEvent::PointerEntered { window_id },
            _ => return None,
        })
    }
}
impl PanelApi {
    pub const fn of<V: HostView>() -> Self {
        Self {
            size: size_of::<Self>() as u32,
            reserved: 0,
            state_schema: V::STATE_SCHEMA,
            create: Some(create::<V>),
            free: Some(free::<V>),
            cook: Some(cook::<V>),
            copy: Some(copy::<V>),
            edit: Some(edit::<V>),
            error: Some(error::<V>),
            save: Some(save::<V>),
            restore: Some(restore::<V>),
        }
    }
}
// Keep the fixed-size v2 PanelApi intact. Only instances created here have a
// matching type-specific reader. Foreign panels and older modules need none.
type HitTest = unsafe fn(*const c_void, f32, f32) -> Option<String>;
type A11yTree = unsafe fn(*const c_void) -> String;
thread_local! {
    static HIT_TESTS: RefCell<HashMap<*const c_void, (HitTest, A11yTree)>> =
        RefCell::new(HashMap::new());
}

unsafe fn hit_test<V: HostView>(p: *const c_void, x: f32, y: f32) -> Option<String> {
    // SAFETY: registered by create::<V> until free::<V>, between cooks on this thread.
    let panel = unsafe { &*p.cast::<Panel<V>>() };
    crate::FixHereTarget::capture_at(&panel.runner.window, crate::point(px(x), px(y)), vec![])
        .panel_hit_json()
}

unsafe fn a11y_tree<V: HostView>(p: *const c_void) -> String {
    // SAFETY: registered by create::<V> until free::<V>, between cooks on this thread.
    let panel = unsafe { &*p.cast::<Panel<V>>() };
    crate::fix_here::panel_a11y_json(&panel.runner.window)
}

/// Optional Workbench extension. Call between cooks on the panel thread with a
/// live instance and a writable output buffer. Returns the UTF-8 byte count.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn gedk_panel_inspect_v1(
    p: *const c_void,
    x: f32,
    y: f32,
    out: *mut u8,
    cap: usize,
) -> usize {
    catch_unwind(AssertUnwindSafe(|| {
        let (read, _) = HIT_TESTS.with(|readers| readers.borrow().get(&p).copied())?;
        // SAFETY: the instance and reader are paired at creation. No cook is in progress.
        let json = unsafe { read(p, x, y) }?;
        if out.is_null() || json.len() > cap {
            return None;
        }
        // SAFETY: the caller lends cap writable bytes, distinct from this allocation.
        unsafe { std::ptr::copy_nonoverlapping(json.as_ptr(), out, json.len()) };
        Some(json.len())
    }))
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// Optional Workbench extension: the panel's accessibility nodes as a JSON array, so a
/// host can mirror them for assistive technology. Call between cooks on the panel thread
/// with a live instance. Returns the UTF-8 byte count, or 0 when the tree does not fit.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn gedk_panel_a11y_v1(
    p: *const c_void,
    out: *mut u8,
    cap: usize,
) -> usize {
    catch_unwind(AssertUnwindSafe(|| {
        let (_, read) = HIT_TESTS.with(|readers| readers.borrow().get(&p).copied())?;
        // SAFETY: the instance and reader are paired at creation. No cook is in progress.
        let json = unsafe { read(p) };
        if out.is_null() || json.len() > cap {
            return None;
        }
        // SAFETY: the caller lends cap writable bytes, distinct from this allocation.
        unsafe { std::ptr::copy_nonoverlapping(json.as_ptr(), out, json.len()) };
        Some(json.len())
    }))
    .ok()
    .flatten()
    .unwrap_or(0)
}

extern "C" fn create<V: HostView>() -> *mut c_void {
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(runner) = SharedRunner::<V>::new((480, 280), 1.0) else {
            return std::ptr::null_mut();
        };
        let instance = Box::into_raw(Box::new(Panel {
            runner,
            error: String::new(),
            failed: false,
        }))
        .cast::<c_void>();
        HIT_TESTS.with(|readers| {
            readers
                .borrow_mut()
                .insert(instance, (hit_test::<V>, a11y_tree::<V>))
        });
        instance
    }))
    .unwrap_or(std::ptr::null_mut())
}
unsafe extern "C" fn free<V: HostView>(p: *mut c_void) {
    if !p.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            HIT_TESTS.with(|readers| readers.borrow_mut().remove(&p.cast_const()));
            // SAFETY: p is an instance from create::<V>(), freed exactly once by the host.
            drop(unsafe { Box::from_raw(p.cast::<Panel<V>>()) });
        }));
    }
}
unsafe extern "C" fn cook<V: HostView>(
    p: *mut c_void,
    request: *const CookRequest,
    out: *mut CookStats,
) -> u32 {
    if p.is_null() || request.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: live exclusive instance, readable request, writable output by ABI contract.
    let (panel, r) = unsafe { (&mut *p.cast::<Panel<V>>(), &*request) };
    if !valid(r) || panel.failed {
        panel.error = "invalid request or failed panel".into();
        return 0;
    }
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<CookStats, String> {
        let runner = &mut panel.runner;
        runner
            .resize((r.width, r.height), r.scale)
            .map_err(|e| e.to_string())?;
        runner.app.update_entity(&runner.root, |view, cx| {
            // SAFETY: valid borrowed request as guaranteed by the ABI caller.
            view.edits_mut().acknowledge(r.edit_ack);
            let changed = unsafe { update(view.state(), r) };
            if view.advance(r.seconds) || changed {
                cx.notify();
            }
        });
        // SAFETY: event_count and pointer validated, ABI caller owns the buffer until return.
        for event in unsafe { slice(r.events, r.event_count) } {
            if event.kind == WORKBENCH_APPEARANCE {
                use crate::platform::Appearance;
                if runner.app.try_global::<crate::ThemeFamily>().is_none() {
                    runner.app.set_theme_family(crate::ThemeFamily::Workbench);
                }
                let mut prefs = runner.window.accessibility_preferences();
                prefs.high_contrast = Some(event.code & 2 != 0);
                let appearance = if event.code & 1 != 0 {
                    Appearance::Dark
                } else {
                    Appearance::Light
                };
                runner.window.set_os_preferences(appearance, prefs);
                runner.window.mark_dirty();
            } else if let Some(event) = event.platform() {
                runner.event(&event);
            }
        }
        let frame = runner.frame([0.0; 4]).map_err(|e| e.to_string())?;
        let wants = runner.wants_tick();
        let view = runner.app.read_entity(&runner.root);
        if view.edits().overflowed() {
            return Err("host edit queue overflow".into());
        }
        Ok(CookStats {
            size: size_of::<CookStats>() as u32,
            ready: 1,
            preparation_ms: frame.preparation.as_secs_f64() * 1000.0,
            render_readback_ms: frame.render_readback.as_secs_f64() * 1000.0,
            edit_serial: view.edits().serial(),
            redrawn: frame.redrawn.into(),
            wants_cook: (wants || view.animated()).into(),
        })
    }));
    match result {
        Ok(Ok(stats)) => {
            /* SAFETY: writable output by ABI contract. */
            unsafe {
                *out = stats;
            }
            1
        }
        Ok(Err(e)) => {
            panel.error = e;
            0
        }
        Err(_) => {
            panel.error = "panel panicked".into();
            panel.failed = true;
            0
        }
    }
}
unsafe extern "C" fn copy<V: HostView>(p: *mut c_void, pixels: *mut u8, len: usize) -> u32 {
    if p.is_null() || pixels.is_null() {
        return 0;
    }
    // SAFETY: p is a live instance, exclusively borrowed for this callback.
    let panel = unsafe { &*p.cast::<Panel<V>>() };
    if panel.runner.pixels().len() != len || len == 0 {
        return 0;
    }
    // SAFETY: host promises len writable bytes, distinct from the module's pixel storage.
    unsafe {
        std::ptr::copy_nonoverlapping(panel.runner.pixels().as_ptr(), pixels, len);
    }
    1
}
unsafe extern "C" fn edit<V: HostView>(
    p: *const c_void,
    index: usize,
    serial: *mut u64,
    value: *mut f64,
    name: *mut c_char,
    len: usize,
) -> u32 {
    if p.is_null() || serial.is_null() || value.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: instance and output buffers are live for this callback by ABI contract.
        unsafe {
            let panel = &*p.cast::<Panel<V>>();
            let view = panel.runner.app.read_entity(&panel.runner.root);
            let Some(edit) = view.edits().iter().nth(index) else {
                return 0;
            };
            *serial = edit.serial;
            *value = edit.value;
            write_text(&edit.name, name, len)
        }
    }))
    .unwrap_or(0)
}
unsafe extern "C" fn error<V: HostView>(p: *const c_void, out: *mut c_char, len: usize) -> u32 {
    if p.is_null() {
        return 0;
    }
    // SAFETY: live instance and exclusive output buffer by ABI contract.
    unsafe { write_text(&(*p.cast::<Panel<V>>()).error, out, len) }
}
unsafe extern "C" fn save<V: HostView>(p: *const c_void, out: *mut f64, cap: usize) -> usize {
    if p.is_null() || out.is_null() || cap > MAX_STATE {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: instance live during callback.
        let panel = unsafe { &*p.cast::<Panel<V>>() };
        let state = panel.runner.app.read_entity(&panel.runner.root).save_with_app(&panel.runner.app);
        if state.len() > cap {
            return cap.saturating_add(1);
        }
        // SAFETY: host owns cap writable numbers, state.len() checked above.
        unsafe {
            std::ptr::copy_nonoverlapping(state.as_ptr(), out, state.len());
        }
        state.len()
    }))
    .unwrap_or(0)
}
unsafe extern "C" fn restore<V: HostView>(p: *mut c_void, state: *const f64, n: usize) -> u32 {
    if p.is_null() || n > MAX_STATE || (n > 0 && state.is_null()) {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: caller owns instance exclusively and supplies n readable numbers.
        unsafe {
            let panel = &mut *p.cast::<Panel<V>>();
            panel.runner.app.update_entity(&panel.runner.root, |v, cx| {
                let restored = v.restore_with_app(slice(state, n), cx.app_mut());
                cx.notify();
                restored.into()
            })
        }
    }))
    .unwrap_or(0)
}
