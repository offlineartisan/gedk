//! Hot-reloadable Workbench UI session boundary (`DeskSessionApi`) and host controller
//! (`HotDeskHost`).
//!
//! `gedk`'s host binary keeps `PlatformApp`, `Renderer2D`, the live OS `WindowId`, and POSIX
//! signals alive, while the Workbench UI (`App`, `Window`, `DeskAppView`, and Fix Right Here)
//! runs behind [`DeskSessionApi`] inside `libgedk_workbench_hot.so` (or falls back to the
//! built-in copy when no hot library is present).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr, CString};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gedk::platform::{
    AccessibilityPreferences, Appearance, PlatformApp, PlatformEvent, WindowId,
};
use gedk::renderer::Renderer2D;
use gedk::prelude::*;
use gedk::{stage_library, HotLibrary, HotModuleAbiError, HotModuleAbiHeader};

use crate::config::AppConfig;
use crate::ui::theme;
use crate::ui::{bind_desk_keys, DeskAppView};

/// Incremented whenever [`DeskSessionApi`] or [`DeskHotActions`] layout changes.
pub const DESK_HOT_ABI_VERSION: u32 = 4;

const RESTART_SNAPSHOT_FILE: &str = "gedk-restart-snapshot.json";
const FRAME_INTERVAL: Duration = Duration::from_nanos(16_666_667);
const TELEMETRY_WINDOW: usize = 120;

#[derive(Debug, Clone, Copy, Default)]
struct FrameTimingSample {
    poll_events_us: u32,
    tick_us: u32,
    draw_us: u32,
    sync_platform_us: u32,
    sync_a11y_us: u32,
    surface_flush_us: u32,
    render_gpu_us: u32,
    frame_total_us: u32,
    scene_quads: u32,
    scene_mono: u32,
    scene_poly: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct StagePercentiles {
    p50_us: u32,
    p95_us: u32,
    max_us: u32,
}

#[derive(Default)]
struct FrameTelemetry {
    samples: VecDeque<(Instant, FrameTimingSample)>,
}

impl FrameTelemetry {
    fn record(&mut self, sample: FrameTimingSample, at: Instant) {
        if self.samples.len() >= TELEMETRY_WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back((at, sample));
    }

    fn percentiles(&self, f: impl Fn(&FrameTimingSample) -> u32) -> StagePercentiles {
        if self.samples.is_empty() {
            return StagePercentiles::default();
        }
        let mut vals: Vec<u32> = self.samples.iter().map(|(_, s)| f(s)).collect();
        vals.sort_unstable();
        let at = |p: f64| vals[((vals.len() - 1) as f64 * p).round() as usize];
        StagePercentiles {
            p50_us: at(0.50),
            p95_us: at(0.95),
            max_us: *vals.last().unwrap_or(&0),
        }
    }

    fn fps(&self) -> f64 {
        if self.samples.len() < 2 {
            return 0.0;
        }
        let first = self.samples.front().unwrap().0;
        let last = self.samples.back().unwrap().0;
        let secs = last.saturating_duration_since(first).as_secs_f64();
        if secs <= 0.0 {
            0.0
        } else {
            (self.samples.len() - 1) as f64 / secs
        }
    }

    fn json(&self) -> serde_json::Value {
        let stage = |p: StagePercentiles| {
            serde_json::json!({ "p50_us": p.p50_us, "p95_us": p.p95_us, "max_us": p.max_us })
        };
        let last = self.samples.back().map(|(_, s)| *s).unwrap_or_default();
        serde_json::json!({
            "samples": self.samples.len(),
            "fps": self.fps(),
            "poll_events": stage(self.percentiles(|s| s.poll_events_us)),
            "tick": stage(self.percentiles(|s| s.tick_us)),
            "draw": stage(self.percentiles(|s| s.draw_us)),
            "sync_platform": stage(self.percentiles(|s| s.sync_platform_us)),
            "sync_a11y": stage(self.percentiles(|s| s.sync_a11y_us)),
            "surface_flush": stage(self.percentiles(|s| s.surface_flush_us)),
            "render_gpu": stage(self.percentiles(|s| s.render_gpu_us)),
            "frame_total": stage(self.percentiles(|s| s.frame_total_us)),
            "last_quads": last.scene_quads,
            "last_mono": last.scene_mono,
            "last_poly": last.scene_poly,
        })
    }
}

/// Serializable Workbench UI state preserved across live hot reloads and confirmed restarts.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DeskUiSnapshot {
    pub fix_here_thread_id: Option<String>,
    pub fix_here_scope: Option<String>,
    pub fix_here_open: bool,
    #[serde(default)]
    pub fix_here_base_commit: Option<String>,
    #[serde(default)]
    pub fix_here_last_applied_fingerprint: Option<u64>,
    #[serde(default)]
    pub fix_here_last_seen_run_count: usize,
    #[serde(default)]
    pub fix_here_workspace_baseline_head: Option<String>,
    #[serde(default)]
    pub fix_here_workspace_baseline_stamps: Vec<(String, Option<(u64, u128)>)>,
    /// Transient confirmation toast displayed right after a live reload or restart.
    pub post_reload_toast: Option<String>,
}

/// Signals sent from `DeskAppView`'s Fix Right Here callbacks to the host event loop.
#[derive(Default)]
pub struct HotHostSignals {
    pub pending_hot_reload: Option<(PathBuf, String)>,
    pub restart_confirmed: Option<Option<PathBuf>>,
}

/// Shared handle held by `DeskAppView` and drained by [`LiveDeskSession::tick`].
pub type HotHostSignalSlot = Rc<RefCell<HotHostSignals>>;

/// Actions returned from [`DeskSessionApi::tick`] to the host event loop in `main.rs`.
#[repr(C)]
pub struct DeskHotActions {
    pub quit: bool,
    pub close_window: bool,
    pub start_window_drag: bool,
    pub hot_reload_path: *const c_char,
    pub hot_reload_summary: *const c_char,
    pub restart_confirmed: bool,
    pub restart_binary_path: *const c_char,
}

impl Default for DeskHotActions {
    fn default() -> Self {
        Self {
            quit: false,
            close_window: false,
            start_window_drag: false,
            hot_reload_path: std::ptr::null(),
            hot_reload_summary: std::ptr::null(),
            restart_confirmed: false,
            restart_binary_path: std::ptr::null(),
        }
    }
}

/// C-ABI vtable exported by `gedk-workbench-hot` (`gedk_desk_session_api`) and by the built-in fallback.
#[repr(C)]
pub struct DeskSessionApi {
    pub abi: HotModuleAbiHeader,
    pub create: unsafe extern "C" fn(
        platform: *const Rc<RefCell<PlatformApp>>,
        config_json: *const u8,
        config_len: usize,
        snapshot_json: *const u8,
        snapshot_len: usize,
        appearance: u32,
        high_contrast: bool,
        reduce_motion: bool,
    ) -> *mut c_void,
    pub set_window: unsafe extern "C" fn(
        session: *mut c_void,
        has_window: bool,
        window_id: i32,
        width: f32,
        height: f32,
        scale_factor: f32,
        appearance: u32,
        high_contrast: bool,
        reduce_motion: bool,
    ),
    pub handle_event: unsafe extern "C" fn(
        session: *mut c_void,
        event: *const PlatformEvent,
    ) -> bool,
    pub tick: unsafe extern "C" fn(
        session: *mut c_void,
        shown: bool,
        out_actions: *mut DeskHotActions,
    ),
    pub draw: unsafe extern "C" fn(
        session: *mut c_void,
        platform: *const Rc<RefCell<PlatformApp>>,
        renderer: *mut Renderer2D,
        poll_events_us: u32,
        tick_us: u32,
        out_frames: *mut u64,
    ) -> bool,
    pub next_wait_ms: unsafe extern "C" fn(session: *mut c_void, default_ms: u64) -> u64,
    pub write_telemetry: unsafe extern "C" fn(session: *mut c_void, frames: u64, waits: u64),
    pub print_metrics: unsafe extern "C" fn(session: *mut c_void, frames: u64, waits: u64),
    pub save_snapshot: unsafe extern "C" fn(
        session: *mut c_void,
        user_data: *mut c_void,
        cb: extern "C" fn(*const u8, usize, *mut c_void),
    ),
    pub report_reload_error: unsafe extern "C" fn(
        session: *mut c_void,
        msg_ptr: *const u8,
        msg_len: usize,
    ),
    pub report_restart_required: unsafe extern "C" fn(
        session: *mut c_void,
        msg_ptr: *const u8,
        msg_len: usize,
    ),
    pub destroy: unsafe extern "C" fn(session: *mut c_void),
}

// SAFETY: `DeskSessionApi` only contains function pointers and static immutable C strings.
unsafe impl Sync for DeskSessionApi {}

static API: DeskSessionApi = DeskSessionApi {
    abi: gedk::hot_module_abi_header!(DESK_HOT_ABI_VERSION),
    create: session_create,
    set_window: session_set_window,
    handle_event: session_handle_event,
    tick: session_tick,
    draw: session_draw,
    next_wait_ms: session_next_wait_ms,
    write_telemetry: session_write_telemetry,
    print_metrics: session_print_metrics,
    save_snapshot: session_save_snapshot,
    report_reload_error: session_report_reload_error,
    report_restart_required: session_report_restart_required,
    destroy: session_destroy,
};

/// Returns the static [`DeskSessionApi`] table for this crate build.
pub fn desk_session_api() -> *const DeskSessionApi {
    &API
}

fn encode_appearance(a: Appearance) -> u32 {
    match a {
        Appearance::Light => 1,
        Appearance::Dark => 2,
        _ => 0,
    }
}

fn decode_appearance(code: u32) -> Appearance {
    match code {
        1 => Appearance::Light,
        2 => Appearance::Dark,
        _ => Appearance::default(),
    }
}

fn make_a11y_prefs(high_contrast: bool, reduce_motion: bool) -> AccessibilityPreferences {
    AccessibilityPreferences {
        high_contrast: Some(high_contrast),
        reduce_motion: Some(reduce_motion),
        ..Default::default()
    }
}

struct SessionWindow {
    window_id: WindowId,
    window: Window,
}

struct LiveDeskSession {
    app: App,
    root: Entity<DeskAppView>,
    window: Option<SessionWindow>,
    signals: HotHostSignalSlot,
    start_instant: Instant,
    next_frame: Instant,
    telemetry: FrameTelemetry,
    metrics_enabled: bool,
    frames: u64,
    current_appearance: Appearance,
    current_a11y_prefs: AccessibilityPreferences,
    last_reload_path: Option<CString>,
    last_reload_summary: Option<CString>,
    last_restart_binary: Option<CString>,
}

unsafe extern "C" fn session_create(
    platform: *const Rc<RefCell<PlatformApp>>,
    config_json: *const u8,
    config_len: usize,
    snapshot_json: *const u8,
    snapshot_len: usize,
    appearance: u32,
    high_contrast: bool,
    reduce_motion: bool,
) -> *mut c_void {
    let platform = unsafe { &*platform };
    let cfg_bytes = unsafe { std::slice::from_raw_parts(config_json, config_len) };
    let config: AppConfig = match serde_json::from_slice(cfg_bytes) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("gedk-workbench-hot: failed to decode AppConfig: {err}");
            return std::ptr::null_mut();
        }
    };
    let snapshot: Option<DeskUiSnapshot> = if !snapshot_json.is_null() && snapshot_len > 0 {
        let bytes = unsafe { std::slice::from_raw_parts(snapshot_json, snapshot_len) };
        serde_json::from_slice(bytes).ok()
    } else {
        None
    };

    let (text_engine, waker) = {
        let p = platform.borrow();
        (p.text_engine(), p.waker().ok())
    };
    let appearance = decode_appearance(appearance);
    let a11y_prefs = make_a11y_prefs(high_contrast, reduce_motion);

    let mut app = App::new();
    app.attach_text_engine(text_engine, None);
    if let Some(ref w) = waker {
        app.attach_event_waker(w.clone());
    }
    app.attach_platform_services(PlatformServices::from_platform(Rc::clone(platform)));
    theme::startup(
        &mut app,
        appearance != Appearance::Light,
        a11y_prefs.high_contrast.unwrap_or(false),
    );
    bind_desk_keys(&mut app);

    let signals: HotHostSignalSlot = Rc::default();
    let metrics_enabled = config.metrics_enabled;
    let signals_for_view = Rc::clone(&signals);
    let root = app.new_entity(|cx| {
        let mut view = DeskAppView::new_live(config, cx);
        view.attach_hot_host_signals(signals_for_view, cx);
        if let Some(snap) = snapshot {
            view.restore_ui_snapshot(snap, cx);
        }
        view
    });

    let now = Instant::now();
    let session = Box::new(LiveDeskSession {
        app,
        root,
        window: None,
        signals,
        start_instant: now,
        next_frame: now,
        telemetry: FrameTelemetry::default(),
        metrics_enabled,
        frames: 0,
        current_appearance: appearance,
        current_a11y_prefs: a11y_prefs,
        last_reload_path: None,
        last_reload_summary: None,
        last_restart_binary: None,
    });
    Box::into_raw(session).cast()
}

unsafe extern "C" fn session_set_window(
    session: *mut c_void,
    has_window: bool,
    window_id: i32,
    width: f32,
    height: f32,
    scale_factor: f32,
    appearance: u32,
    high_contrast: bool,
    reduce_motion: bool,
) {
    let s = unsafe { &mut *(session.cast::<LiveDeskSession>()) };
    s.current_appearance = decode_appearance(appearance);
    s.current_a11y_prefs = make_a11y_prefs(high_contrast, reduce_motion);
    if has_window {
        let mut w = Window::new(
            WindowId(window_id),
            Size::new(px(width), px(height)),
            scale_factor,
        );
        w.set_os_preferences(s.current_appearance, s.current_a11y_prefs);
        w.mark_dirty();
        let desk = s.app.read_entity(&s.root);
        let target_focus = desk.initial_focus_id(&s.app);
        if let Some(id) = target_focus {
            w.focus_id(id, &mut s.app);
        }
        s.window = Some(SessionWindow {
            window_id: WindowId(window_id),
            window: w,
        });
    } else {
        s.window = None;
    }
}

unsafe extern "C" fn session_handle_event(
    session: *mut c_void,
    event: *const PlatformEvent,
) -> bool {
    let s = unsafe { &mut *(session.cast::<LiveDeskSession>()) };
    let event = unsafe { &*event };
    match event {
        PlatformEvent::AppearanceChanged { appearance: next } => {
            s.current_appearance = *next;
            theme::appearance(
                &mut s.app,
                *next != Appearance::Light,
                s.current_a11y_prefs.high_contrast.unwrap_or(false),
            );
            if let Some(ref mut w) = s.window {
                w.window.mark_dirty();
            }
        }
        PlatformEvent::WindowCloseRequested { window_id } => {
            return s.window.as_ref().is_some_and(|w| w.window_id == *window_id);
        }
        _ => {}
    }
    if let Some(ref mut w) = s.window {
        w.window.handle_platform_event(event, &mut s.app);
    }
    false
}

unsafe extern "C" fn session_tick(
    session: *mut c_void,
    shown: bool,
    out_actions: *mut DeskHotActions,
) {
    let s = unsafe { &mut *(session.cast::<LiveDeskSession>()) };
    s.app.drain_foreground_tasks();

    let start_window_drag = s
        .app
        .update_entity(&s.root, |desk, _| desk.take_window_drag_requested());
    let close_window = s
        .app
        .update_entity(&s.root, |desk, _| desk.take_close_requested());

    let app = &mut s.app;
    let window = &mut s.window;
    app.update_entity(&s.root, |desk, cx| {
        if shown && !desk.window_shown() {
            if let Some(dw) = window.as_mut() {
                desk.focus_on_reopen(&mut dw.window, cx.app_mut());
            }
        }
        desk.drawn_frames = Some(s.frames);
        desk.tick_workbench(shown, cx);
    });

    let desk_fix_here = s.app.read_entity(&s.root).fix_here().clone();
    if desk_fix_here.read(&s.app).has_pending_hot_reload() {
        if let Some(ref mut dw) = s.window {
            FixHereController::apply_pending_hot_reload(&desk_fix_here, &mut dw.window, &mut s.app);
        } else if let Some((path, summary)) = s
            .app
            .update_entity(&desk_fix_here, |fh, fcx| fh.take_pending_hot_reload_artifact(fcx))
        {
            s.signals.borrow_mut().pending_hot_reload = Some((path, summary));
        }
    }

    let mut actions = DeskHotActions {
        quit: s.app.is_quit_requested(),
        close_window,
        start_window_drag,
        ..Default::default()
    };

    s.last_reload_path = None;
    s.last_reload_summary = None;
    s.last_restart_binary = None;

    let mut sig = s.signals.borrow_mut();
    if let Some((path, summary)) = sig.pending_hot_reload.take() {
        if let Ok(c_path) = CString::new(path.to_string_lossy().as_bytes()) {
            actions.hot_reload_path = c_path.as_ptr();
            s.last_reload_path = Some(c_path);
        }
        if let Ok(c_sum) = CString::new(summary.as_bytes()) {
            actions.hot_reload_summary = c_sum.as_ptr();
            s.last_reload_summary = Some(c_sum);
        }
    }
    if let Some(opt_bin) = sig.restart_confirmed.take() {
        actions.restart_confirmed = true;
        if let Some(bin) = opt_bin {
            if let Ok(c_bin) = CString::new(bin.to_string_lossy().as_bytes()) {
                actions.restart_binary_path = c_bin.as_ptr();
                s.last_restart_binary = Some(c_bin);
            }
        }
    }
    drop(sig);

    unsafe {
        *out_actions = actions;
    }
}

unsafe extern "C" fn session_draw(
    session: *mut c_void,
    platform: *const Rc<RefCell<PlatformApp>>,
    renderer: *mut Renderer2D,
    poll_events_us: u32,
    tick_us: u32,
    out_frames: *mut u64,
) -> bool {
    let s = unsafe { &mut *(session.cast::<LiveDeskSession>()) };
    let platform = unsafe { &*platform };
    let renderer_opt = if renderer.is_null() {
        None
    } else {
        Some(unsafe { &mut *renderer })
    };

    let draw_start = Instant::now();
    let frame_due = draw_start >= s.next_frame;
    let Some(dw) = s
        .window
        .as_mut()
        .filter(|dw| frame_due || !dw.window.has_pending_animation_frame())
    else {
        unsafe {
            *out_frames = s.frames;
        }
        return false;
    };

    dw.window.tick_animation_clock();
    let t_draw = Instant::now();
    if !dw.window.draw_if_needed(&s.root, &mut s.app) {
        unsafe {
            *out_frames = s.frames;
        }
        return false;
    }

    let draw_us = t_draw.elapsed().as_micros().min(u32::MAX as u128) as u32;
    s.frames += 1;
    s.next_frame = if draw_start.saturating_duration_since(s.next_frame) < FRAME_INTERVAL {
        s.next_frame + FRAME_INTERVAL
    } else {
        draw_start + FRAME_INTERVAL
    };

    let clear_color = s.app.theme().background.to_array();
    let mut p = platform.borrow_mut();
    let t_plat = Instant::now();
    let _ = dw.window.sync_platform_state(&p);
    let sync_platform_us = t_plat.elapsed().as_micros().min(u32::MAX as u128) as u32;
    let t_a11y = Instant::now();
    let _ = dw.window.sync_accessibility(&mut p);
    let sync_a11y_us = t_a11y.elapsed().as_micros().min(u32::MAX as u128) as u32;
    let mut surface_flush_us = 0u32;
    let mut render_gpu_us = 0u32;
    if let Some(r) = renderer_opt {
        let t_flush = Instant::now();
        crate::workbench::surface::flush(r);
        if let Some(wb) = s.root.read(&s.app).workbench() {
            wb.read(&s.app).flush_sections(r);
        }
        surface_flush_us = t_flush.elapsed().as_micros().min(u32::MAX as u128) as u32;
        let t_gpu = Instant::now();
        if let Err(err) = dw.window.render_to_renderer(r, &mut p, clear_color) {
            eprintln!("gedk: render error: {err}");
        }
        render_gpu_us = t_gpu.elapsed().as_micros().min(u32::MAX as u128) as u32;
    }

    let frame_end = Instant::now();
    let frame_total_us = frame_end
        .saturating_duration_since(draw_start)
        .as_micros()
        .saturating_add(poll_events_us as u128)
        .saturating_add(tick_us as u128)
        .min(u32::MAX as u128) as u32;
    let scene = dw.window.scene();
    s.telemetry.record(
        FrameTimingSample {
            poll_events_us,
            tick_us,
            draw_us,
            sync_platform_us,
            sync_a11y_us,
            surface_flush_us,
            render_gpu_us,
            frame_total_us,
            scene_quads: scene.quads().len() as u32,
            scene_mono: scene.monochrome_sprites().len() as u32,
            scene_poly: scene.polychrome_sprites().len() as u32,
        },
        frame_end,
    );
    if s.metrics_enabled && s.frames == 1 {
        let ms = s.start_instant.elapsed().as_secs_f64() * 1000.0;
        println!("METRIC first_frame_ms {ms:.3}");
        let _ = std::io::stdout().flush();
    }
    unsafe {
        *out_frames = s.frames;
    }
    true
}

unsafe extern "C" fn session_next_wait_ms(session: *mut c_void, default_ms: u64) -> u64 {
    let s = unsafe { &mut *(session.cast::<LiveDeskSession>()) };
    if s.app.has_pending_foreground_work() {
        return 0;
    }
    let mut wait = Duration::from_millis(default_ms);
    {
        let desk = s.app.read_entity(&s.root);
        if let Some(dw) = &s.window {
            if dw.window.has_pending_animation_frame() {
                wait = wait.min(s.next_frame.saturating_duration_since(Instant::now()));
            } else if dw.window.needs_redraw_for(&s.root, &s.app) {
                return 0;
            }
        }
        if let Some(t) = desk.next_wait() {
            wait = wait.min(t);
        }
    }
    if let Some(t) = s.app.next_timer_deadline() {
        wait = wait.min(t);
    }
    if wait.is_zero() {
        0
    } else {
        (wait.as_millis() as u64).max(1)
    }
}

unsafe extern "C" fn session_write_telemetry(session: *mut c_void, frames: u64, waits: u64) {
    let s = unsafe { &*(session.cast::<LiveDeskSession>()) };
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join("gedk-workbench-telemetry.json");
    let tmp = dir.join(format!("gedk-workbench-telemetry.{}.tmp", std::process::id()));
    let desk = s.app.read_entity(&s.root);
    let payload = serde_json::json!({
        "pid": std::process::id(),
        "frames": frames,
        "waits": waits,
        "window_shown": desk.window_shown(),
        "rss_kb": read_proc_vmrss_kb(),
        "vmhwm_kb": read_proc_vmhwm_kb(),
        "frame_loop": s.telemetry.json(),
        "workbench": desk.workbench_telemetry_json(&s.app),
    });
    if let Ok(bytes) = serde_json::to_vec_pretty(&payload) {
        if fs::write(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

fn read_proc_vmrss_kb() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let num = rest.split_whitespace().next()?;
            return num.parse::<u64>().ok();
        }
    }
    None
}

unsafe extern "C" fn session_print_metrics(_session: *mut c_void, frames: u64, waits: u64) {
    println!("METRIC frames {frames}");
    println!("METRIC waits {waits}");
    if let Some(kb) = read_proc_vmhwm_kb() {
        println!("METRIC app_vmhwm_kb {kb}");
    }
    let _ = std::io::stdout().flush();
}

unsafe extern "C" fn session_save_snapshot(
    session: *mut c_void,
    user_data: *mut c_void,
    cb: extern "C" fn(*const u8, usize, *mut c_void),
) {
    let s = unsafe { &*(session.cast::<LiveDeskSession>()) };
    let snap = s.app.read_entity(&s.root).capture_ui_snapshot(&s.app);
    if let Ok(bytes) = serde_json::to_vec(&snap) {
        cb(bytes.as_ptr(), bytes.len(), user_data);
    }
}

unsafe extern "C" fn session_report_reload_error(
    session: *mut c_void,
    msg_ptr: *const u8,
    msg_len: usize,
) {
    if session.is_null() || msg_ptr.is_null() || msg_len == 0 {
        return;
    }
    let s = unsafe { &mut *(session.cast::<LiveDeskSession>()) };
    let bytes = unsafe { std::slice::from_raw_parts(msg_ptr, msg_len) };
    let message = String::from_utf8_lossy(bytes).into_owned();
    let fix_here = s.app.read_entity(&s.root).fix_here().clone();
    s.app.update_entity(&fix_here, |fh, fcx| {
        fh.report_reload_failure(message, None, fcx);
    });
    if let Some(ref mut dw) = s.window {
        dw.window.mark_dirty();
    }
}

unsafe extern "C" fn session_report_restart_required(
    session: *mut c_void,
    msg_ptr: *const u8,
    msg_len: usize,
) {
    if session.is_null() || msg_ptr.is_null() || msg_len == 0 {
        return;
    }
    let s = unsafe { &mut *(session.cast::<LiveDeskSession>()) };
    let bytes = unsafe { std::slice::from_raw_parts(msg_ptr, msg_len) };
    let reason = String::from_utf8_lossy(bytes).into_owned();
    let fix_here = s.app.read_entity(&s.root).fix_here().clone();
    s.app.update_entity(&fix_here, |fh, fcx| {
        fh.report_restart_required(reason, None, None, fcx);
    });
    if let Some(ref mut dw) = s.window {
        dw.window.mark_dirty();
    }
}

unsafe extern "C" fn session_destroy(session: *mut c_void) {
    if session.is_null() {
        return;
    }
    let mut s = unsafe { Box::from_raw(session.cast::<LiveDeskSession>()) };
    s.app.update_entity(&s.root, |this, cx| this.shutdown(cx));
    s.window = None;
    drop(s);
}

fn read_proc_vmhwm_kb() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            if let Some(num) = rest.split_whitespace().next() {
                if let Ok(kb) = num.parse::<u64>() {
                    return Some(kb);
                }
            }
        }
    }
    None
}

// ============================================================================
// Host-side dynamic session loader used by `main.rs`
// ============================================================================

/// Parameters describing the host's currently open OS window when swapping UI modules.
#[derive(Clone, Copy)]
pub struct HostWindowSpec {
    pub window_id: WindowId,
    pub width: f32,
    pub height: f32,
    pub scale_factor: f32,
}

/// Actions decoded safely from [`DeskHotActions`] for `main.rs`.
pub struct DecodedHotActions {
    pub quit: bool,
    pub close_window: bool,
    pub start_window_drag: bool,
    pub hot_reload: Option<(PathBuf, String)>,
    pub restart_confirmed: Option<Option<PathBuf>>,
}

/// Reason a live UI hot swap could not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotSwapError {
    RestartRequired(String),
    LoadFailed(String),
}

impl std::fmt::Display for HotSwapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RestartRequired(msg) | Self::LoadFailed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for HotSwapError {}

/// Host-side manager for the active UI session (`libgedk_workbench_hot.so` or built-in fallback).
pub struct HotDeskHost {
    api: *const DeskSessionApi,
    session: *mut c_void,
    _loaded_libs: Vec<HotLibrary>,
}

impl HotDeskHost {
    pub fn start(
        platform: &Rc<RefCell<PlatformApp>>,
        config: &AppConfig,
        initial_snapshot: Option<Vec<u8>>,
        appearance: Appearance,
        a11y: AccessibilityPreferences,
    ) -> Result<Self, String> {
        let mut loaded_libs = Vec::new();
        let api = if cfg!(feature = "hot-reload")
            && std::env::var_os("GEDK_NO_HOT_RELOAD").is_none()
        {
            match load_initial_hot_library() {
                Ok(Some((lib, api))) => {
                    append_hot_reload_log(&format!(
                        "startup: loaded initial hot library {} (handle=0x{:x})",
                        lib.path().display(),
                        lib.raw_handle()
                    ));
                    loaded_libs.push(lib);
                    api
                }
                Ok(None) => {
                    append_hot_reload_log("startup: using built-in UI (no fresher hot library)");
                    desk_session_api()
                }
                Err(err) => {
                    append_hot_reload_log(&format!(
                        "startup: hot UI library unavailable ({err}); using built-in UI"
                    ));
                    eprintln!("gedk: hot UI library unavailable ({err}); using built-in UI");
                    desk_session_api()
                }
            }
        } else {
            desk_session_api()
        };

        let config_bytes = serde_json::to_vec(config)
            .map_err(|err| format!("failed to serialize AppConfig: {err}"))?;
        let (snap_ptr, snap_len) = match &initial_snapshot {
            Some(bytes) => (bytes.as_ptr(), bytes.len()),
            None => (std::ptr::null(), 0),
        };
        let session = unsafe {
            ((*api).create)(
                platform as *const _,
                config_bytes.as_ptr(),
                config_bytes.len(),
                snap_ptr,
                snap_len,
                encode_appearance(appearance),
                a11y.high_contrast.unwrap_or(false),
                a11y.reduce_motion.unwrap_or(false),
            )
        };
        if session.is_null() {
            return Err("Workbench UI session creation failed".to_string());
        }
        Ok(Self {
            api,
            session,
            _loaded_libs: loaded_libs,
        })
    }

    pub fn set_window(
        &mut self,
        win: Option<HostWindowSpec>,
        appearance: Appearance,
        a11y: AccessibilityPreferences,
    ) {
        let (has, id, w, h, scale) = match win {
            Some(spec) => (true, spec.window_id.0, spec.width, spec.height, spec.scale_factor),
            None => (false, 0, 0.0, 0.0, 1.0),
        };
        unsafe {
            ((*self.api).set_window)(
                self.session,
                has,
                id,
                w,
                h,
                scale,
                encode_appearance(appearance),
                a11y.high_contrast.unwrap_or(false),
                a11y.reduce_motion.unwrap_or(false),
            );
        }
    }

    pub fn handle_event(&mut self, event: &PlatformEvent) -> bool {
        unsafe { ((*self.api).handle_event)(self.session, event as *const _) }
    }

    pub fn tick(&mut self, shown: bool) -> DecodedHotActions {
        let mut raw = DeskHotActions::default();
        unsafe {
            ((*self.api).tick)(self.session, shown, &mut raw as *mut _);
        }
        let hot_reload = if !raw.hot_reload_path.is_null() {
            let path = PathBuf::from(
                unsafe { CStr::from_ptr(raw.hot_reload_path) }
                    .to_string_lossy()
                    .into_owned(),
            );
            let summary = if !raw.hot_reload_summary.is_null() {
                unsafe { CStr::from_ptr(raw.hot_reload_summary) }
                    .to_string_lossy()
                    .into_owned()
            } else {
                "Applied live".to_string()
            };
            Some((path, summary))
        } else {
            None
        };
        let restart_confirmed = if raw.restart_confirmed {
            let bin = if !raw.restart_binary_path.is_null() {
                Some(PathBuf::from(
                    unsafe { CStr::from_ptr(raw.restart_binary_path) }
                        .to_string_lossy()
                        .into_owned(),
                ))
            } else {
                None
            };
            Some(bin)
        } else {
            None
        };
        DecodedHotActions {
            quit: raw.quit,
            close_window: raw.close_window,
            start_window_drag: raw.start_window_drag,
            hot_reload,
            restart_confirmed,
        }
    }

    pub fn draw(
        &mut self,
        platform: &Rc<RefCell<PlatformApp>>,
        renderer: Option<&mut Renderer2D>,
        poll_events_us: u32,
        tick_us: u32,
    ) -> (bool, u64) {
        let mut frames = 0u64;
        let renderer_ptr = renderer
            .map(|r| r as *mut Renderer2D)
            .unwrap_or(std::ptr::null_mut());
        let redrew = unsafe {
            ((*self.api).draw)(
                self.session,
                platform as *const _,
                renderer_ptr,
                poll_events_us,
                tick_us,
                &mut frames as *mut _,
            )
        };
        (redrew, frames)
    }

    pub fn next_wait_ms(&self, default_ms: u64) -> u64 {
        unsafe { ((*self.api).next_wait_ms)(self.session, default_ms) }
    }

    pub fn write_telemetry(&self, frames: u64, waits: u64) {
        unsafe {
            ((*self.api).write_telemetry)(self.session, frames, waits);
        }
    }

    pub fn print_metrics(&self, frames: u64, waits: u64) {
        unsafe {
            ((*self.api).print_metrics)(self.session, frames, waits);
        }
    }

    pub fn save_snapshot_bytes(&self) -> Vec<u8> {
        extern "C" fn collect(ptr: *const u8, len: usize, user_data: *mut c_void) {
            if ptr.is_null() || len == 0 || user_data.is_null() {
                return;
            }
            let out = unsafe { &mut *(user_data.cast::<Vec<u8>>()) };
            out.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, len) });
        }
        let mut out = Vec::new();
        unsafe {
            ((*self.api).save_snapshot)(
                self.session,
                (&mut out as *mut Vec<u8>).cast(),
                collect,
            );
        }
        out
    }

    pub fn report_reload_error(&mut self, message: &str) {
        if self.session.is_null() {
            return;
        }
        unsafe {
            ((*self.api).report_reload_error)(self.session, message.as_ptr(), message.len());
        }
    }

    pub fn report_restart_required(&mut self, reason: &str) {
        if self.session.is_null() {
            return;
        }
        unsafe {
            ((*self.api).report_restart_required)(self.session, reason.as_ptr(), reason.len());
        }
    }

    pub fn hot_swap(
        &mut self,
        staged_path: &Path,
        summary: String,
        platform: &Rc<RefCell<PlatformApp>>,
        config: &AppConfig,
        window_spec: Option<HostWindowSpec>,
        appearance: Appearance,
        a11y: AccessibilityPreferences,
    ) -> Result<(), HotSwapError> {
        append_hot_reload_log(&format!(
            "hot_swap: attempting load from {} ({summary})",
            staged_path.display()
        ));
        let (mut lib, mut new_api) = match open_and_verify_hot_library(staged_path) {
            Ok(pair) => pair,
            Err(err) => {
                append_hot_reload_log(&format!("hot_swap: open/verify failed: {err}"));
                return Err(err);
            }
        };

        if self
            ._loaded_libs
            .iter()
            .any(|existing| existing.raw_handle() == lib.raw_handle())
        {
            let retry_seq = (self._loaded_libs.len() as u64).saturating_add(1);
            let fresh_staged = stage_library(staged_path, &hot_stage_dir(), retry_seq)
                .map_err(HotSwapError::LoadFailed)?;
            let (fresh_lib, fresh_api) = open_and_verify_hot_library(&fresh_staged)?;
            if self
                ._loaded_libs
                .iter()
                .any(|existing| existing.raw_handle() == fresh_lib.raw_handle())
            {
                let msg = format!(
                    "Dynamic loader returned a cached library handle for {} even after re-staging to {}",
                    staged_path.display(),
                    fresh_staged.display()
                );
                append_hot_reload_log(&format!("hot_swap: failed: {msg}"));
                return Err(HotSwapError::LoadFailed(msg));
            }
            lib = fresh_lib;
            new_api = fresh_api;
        }

        let mut snap: DeskUiSnapshot =
            serde_json::from_slice(&self.save_snapshot_bytes()).unwrap_or_default();
        snap.post_reload_toast = Some(summary.clone());
        let snap_bytes = serde_json::to_vec(&snap).unwrap_or_default();
        let config_bytes = serde_json::to_vec(config)
            .map_err(|err| HotSwapError::LoadFailed(format!("failed to serialize AppConfig: {err}")))?;

        let prev_api = self.api;

        if !self.session.is_null() {
            unsafe {
                ((*self.api).destroy)(self.session);
            }
            self.session = std::ptr::null_mut();
        }

        let new_session = unsafe {
            ((*new_api).create)(
                platform as *const _,
                config_bytes.as_ptr(),
                config_bytes.len(),
                snap_bytes.as_ptr(),
                snap_bytes.len(),
                encode_appearance(appearance),
                a11y.high_contrast.unwrap_or(false),
                a11y.reduce_motion.unwrap_or(false),
            )
        };
        if new_session.is_null() {
            let recovered_prev = unsafe {
                ((*prev_api).create)(
                    platform as *const _,
                    config_bytes.as_ptr(),
                    config_bytes.len(),
                    snap_bytes.as_ptr(),
                    snap_bytes.len(),
                    encode_appearance(appearance),
                    a11y.high_contrast.unwrap_or(false),
                    a11y.reduce_motion.unwrap_or(false),
                )
            };
            if !recovered_prev.is_null() {
                self.api = prev_api;
                self.session = recovered_prev;
                self.set_window(window_spec, appearance, a11y);
                let msg =
                    "Hot-reloaded UI failed to initialize; restored previous UI module.".to_string();
                append_hot_reload_log(&format!("hot_swap: failed: {msg}"));
                return Err(HotSwapError::LoadFailed(msg));
            }

            let fallback = desk_session_api();
            let recovered = if fallback != prev_api {
                unsafe {
                    ((*fallback).create)(
                        platform as *const _,
                        config_bytes.as_ptr(),
                        config_bytes.len(),
                        snap_bytes.as_ptr(),
                        snap_bytes.len(),
                        encode_appearance(appearance),
                        a11y.high_contrast.unwrap_or(false),
                        a11y.reduce_motion.unwrap_or(false),
                    )
                }
            } else {
                std::ptr::null_mut()
            };
            self.api = fallback;
            self.session = recovered;
            self.set_window(window_spec, appearance, a11y);
            let msg = "Hot-reloaded UI failed to initialize; restored built-in UI.".to_string();
            append_hot_reload_log(&format!("hot_swap: failed: {msg}"));
            return Err(HotSwapError::LoadFailed(msg));
        }

        let handle = lib.raw_handle();
        let loaded_path = lib.path().display().to_string();
        self.api = new_api;
        self.session = new_session;
        self._loaded_libs.push(lib);
        self.set_window(window_spec, appearance, a11y);
        append_hot_reload_log(&format!(
            "hot_swap: SUCCESS loaded {loaded_path} (handle=0x{handle:x}, generation={}, summary={summary})",
            self._loaded_libs.len()
        ));
        Ok(())
    }

    pub fn persist_restart_snapshot(&self, data_dir: &Path) {
        let mut snap: DeskUiSnapshot =
            serde_json::from_slice(&self.save_snapshot_bytes()).unwrap_or_default();
        snap.post_reload_toast = Some("Restarted with your fix".to_string());
        if let Ok(bytes) = serde_json::to_vec(&snap) {
            let _ = fs::create_dir_all(data_dir);
            let path = data_dir.join(RESTART_SNAPSHOT_FILE);
            let _ = fs::write(&path, bytes);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
            }
        }
    }

    pub fn take_restart_snapshot(data_dir: &Path) -> Option<Vec<u8>> {
        let path = data_dir.join(RESTART_SNAPSHOT_FILE);
        let bytes = fs::read(&path).ok()?;
        let _ = fs::remove_file(&path);
        Some(bytes)
    }
}

impl Drop for HotDeskHost {
    fn drop(&mut self) {
        if !self.session.is_null() {
            unsafe {
                ((*self.api).destroy)(self.session);
            }
            self.session = std::ptr::null_mut();
        }
    }
}

/// Expected filename of the hot-reloadable Workbench UI shared library.
pub fn hot_lib_filename() -> &'static str {
    if cfg!(target_os = "macos") {
        "libgedk_workbench_hot.dylib"
    } else if cfg!(windows) {
        "gedk_workbench_hot.dll"
    } else {
        "libgedk_workbench_hot.so"
    }
}

/// Directory used to stage unique-named copies of `libgedk_workbench_hot` before `dlopen`.
pub fn hot_stage_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("gedk-hot-reload")
}

/// Appends one timestamped diagnostic line to `$XDG_RUNTIME_DIR/gedk-hot-reload/reload.log`.
pub fn append_hot_reload_log(line: &str) {
    let dir = hot_stage_dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("reload.log");
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > 256 * 1024 {
            let _ = fs::write(&path, b"");
        }
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "[{secs} pid={}] {line}", std::process::id());
    }
}

pub fn is_hot_library_fresh_for_exe(exe_path: &Path, candidate_path: &Path) -> bool {
    if !candidate_path.is_file() {
        return false;
    }
    let Ok(exe_mtime) = fs::metadata(exe_path).and_then(|m| m.modified()) else {
        return false;
    };
    let Ok(lib_mtime) = fs::metadata(candidate_path).and_then(|m| m.modified()) else {
        return false;
    };
    lib_mtime >= exe_mtime
}

fn load_initial_hot_library() -> Result<Option<(HotLibrary, *const DeskSessionApi)>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_real = fs::canonicalize(&exe).unwrap_or(exe);
    let Some(dir) = exe_real.parent() else {
        return Ok(None);
    };
    let candidate = dir.join(hot_lib_filename());
    if !candidate.is_file() {
        return Ok(None);
    }
    if !is_hot_library_fresh_for_exe(&exe_real, &candidate) {
        eprintln!(
            "gedk: ignoring stale {} (older than {}); using built-in UI",
            candidate.display(),
            exe_real.display()
        );
        return Ok(None);
    }
    let staged = stage_library(&candidate, &hot_stage_dir(), 0)?;
    open_and_verify_hot_library(&staged)
        .map(Some)
        .map_err(|err| err.to_string())
}

fn format_abi_mismatch(err: HotModuleAbiError) -> String {
    match err {
        HotModuleAbiError::AbiVersionMismatch { expected, actual } => format!(
            "Hot UI ABI version changed since startup (module v{actual}, host v{expected}); restart required"
        ),
        HotModuleAbiError::RustcVersionMismatch { expected, actual } => format!(
            "rustc changed since startup (module `{actual}`, host `{expected}`); restart required"
        ),
        HotModuleAbiError::PlatformBuildIdMismatch { expected, actual } => format!(
            "gedk-platform changed since startup (module `{actual}`, host `{expected}`); restart required"
        ),
    }
}

pub fn classify_hot_open_error(err: String) -> HotSwapError {
    if err.contains("undefined symbol") && err.contains("gedk_platform") {
        HotSwapError::RestartRequired(format!(
            "Hot UI module links incompatible gedk-platform symbols; restart required ({err})"
        ))
    } else {
        HotSwapError::LoadFailed(err)
    }
}

fn open_and_verify_hot_library(
    path: &Path,
) -> Result<(HotLibrary, *const DeskSessionApi), HotSwapError> {
    type ApiFn = extern "C" fn() -> *const DeskSessionApi;
    let lib = unsafe { HotLibrary::open(path) }.map_err(classify_hot_open_error)?;
    let sym: ApiFn =
        unsafe { lib.symbol(c"gedk_desk_session_api") }.map_err(HotSwapError::LoadFailed)?;
    let api = sym();
    if api.is_null() {
        return Err(HotSwapError::LoadFailed(format!(
            "{} returned null DeskSessionApi",
            path.display()
        )));
    }
    if let Err(abi_err) = unsafe { (*api).abi.verify(DESK_HOT_ABI_VERSION) } {
        return Err(HotSwapError::RestartRequired(format_abi_mismatch(abi_err)));
    }
    Ok((lib, api))
}
