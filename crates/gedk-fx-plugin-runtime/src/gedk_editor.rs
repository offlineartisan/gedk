//! Plug-in editors whose panel is a Rust gedk view (`<entry>.panel.rs`).
//!
//! The panel reads and edits the device through [`LinkPort`], a
//! [`DevicePort`](gedk_fx_ui::DevicePort) over the instance's [`PanelLink`]. Its edits reach
//! the host the same way a compiled panel's do: through the link's gesture ring, which the
//! editor drains into its [`PanelBackend`] every frame.
//!
//! gedk allows one platform per process, created once and kept for the life of the
//! process, so all of a plug-in's editors share one thread. On Linux and the BSDs that is a
//! panel thread that this module starts with the first editor; it waits, idle, while no
//! editor is open. On Windows and macOS it is the host's GUI thread, where `spawn` is
//! called, and a timer on that thread draws the editors.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gedk_fx_ui::gedk_platform::ForeignParent;
use gedk_fx_ui::{
    DevicePort, DisplayId, MeterId, PanelHost, PanelSpec, ParamCurve, ParamId, ParamInfo,
    ParamKind as UiParamKind,
};

use crate::link::{GestureEvent, GestureKind, PanelLink};
use crate::spec::{DisplaySpec, EffectSpec, ParamKind, ParamScale, ParamSpec};
use crate::{PanelBackend, RawParentWindow};

/// The time between two frames of an editor.
const FRAME_MS: u64 = 16;

/// The description of `spec` that a panel reads.
pub fn param_info(spec: &ParamSpec) -> ParamInfo {
    ParamInfo {
        name: spec.display_label(),
        unit: spec.unit,
        kind: match spec.kind {
            ParamKind::Continuous => UiParamKind::Continuous,
            ParamKind::Toggle => UiParamKind::Toggle,
            ParamKind::Choice => UiParamKind::Choice,
        },
        min: spec.min,
        max: spec.max,
        step: spec.step,
        default: spec.default,
        curve: match spec.scale {
            ParamScale::Linear => ParamCurve::Linear,
            ParamScale::Log(center) => ParamCurve::Log(center),
            ParamScale::Sqr(exp) => ParamCurve::Sqr(exp),
        },
        choices: spec.choices,
    }
}

/// A [`DevicePort`] over one instance's [`PanelLink`].
pub struct LinkPort {
    link: Arc<PanelLink>,
    params: &'static [ParamSpec],
    displays: &'static [DisplaySpec],
    meters: usize,
    /// Which parameters are inside a gesture that the panel began.
    open: Mutex<Vec<bool>>,
}

impl LinkPort {
    /// A port for an effect `S` over `link`.
    pub fn for_spec<S: EffectSpec>(link: Arc<PanelLink>) -> Arc<Self> {
        Self::new(link, S::PARAMS, S::DISPLAYS, S::METERS.len())
    }

    pub fn new(
        link: Arc<PanelLink>,
        params: &'static [ParamSpec],
        displays: &'static [DisplaySpec],
        meters: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            link,
            params,
            displays,
            meters,
            open: Mutex::new(vec![false; params.len()]),
        })
    }

    fn push(&self, kind: GestureKind, param: usize, value: f64) {
        self.link.gestures.push(GestureEvent {
            kind,
            param: param as u32,
            value,
        });
    }

    fn set_open(&self, param: usize, open: bool) {
        if let Ok(mut flags) = self.open.lock()
            && let Some(flag) = flags.get_mut(param)
        {
            *flag = open;
        }
    }

    fn is_open(&self, param: usize) -> bool {
        self.open
            .lock()
            .ok()
            .and_then(|flags| flags.get(param).copied())
            .unwrap_or(false)
    }
}

impl DevicePort for LinkPort {
    fn param_count(&self) -> usize {
        self.params.len()
    }

    fn param_info(&self, id: ParamId) -> Option<ParamInfo> {
        self.params.get(id.0).map(param_info)
    }

    fn value(&self, id: ParamId) -> f64 {
        self.link.param(id.0).unwrap_or(0.0)
    }

    fn begin_edit(&self, id: ParamId) {
        let Some(value) = self.link.param(id.0) else {
            return;
        };
        self.set_open(id.0, true);
        self.push(GestureKind::Begin, id.0, value);
    }

    fn set_value(&self, id: ParamId, value: f64) {
        let Some(prev) = self.link.param(id.0) else {
            return;
        };
        if prev == value {
            return;
        }
        self.link.set_param_from_panel(id.0, value);
        if self.is_open(id.0) {
            self.push(GestureKind::Change, id.0, value);
        } else {
            self.push(GestureKind::Begin, id.0, prev);
            self.push(GestureKind::Change, id.0, value);
            self.push(GestureKind::End, id.0, value);
        }
    }

    fn end_edit(&self, id: ParamId) {
        let Some(value) = self.link.param(id.0) else {
            return;
        };
        self.set_open(id.0, false);
        self.push(GestureKind::End, id.0, value);
    }

    fn meter(&self, id: MeterId) -> f64 {
        if id.0 >= self.meters {
            return 0.0;
        }
        self.link.meter(id.0).unwrap_or(0.0)
    }

    fn read_display(&self, id: DisplayId, dst: &mut [f64]) -> usize {
        self.link.read_display(id.0, dst)
    }

    fn display_len(&self, id: DisplayId) -> usize {
        self.displays
            .get(id.0)
            .map_or_else(|| self.link.display_len(id.0), |d| d.len)
    }

    fn revision(&self) -> u64 {
        let mut revision = 0u64;
        for i in 0..self.params.len() {
            revision = revision.wrapping_add(self.link.param_version(i).unwrap_or(0));
        }
        for i in 0..self.link.meter_count() {
            revision = revision.wrapping_add(self.link.meter_version(i).unwrap_or(0));
        }
        for i in 0..self.link.display_count() {
            revision = revision.wrapping_add(self.link.display_version(i).unwrap_or(0));
        }
        revision
    }
}

/// An open editor on the panel thread.
struct LiveEditor<B: PanelBackend> {
    host: PanelHost,
    backend: B,
    link: Arc<PanelLink>,
}

trait Tick {
    fn tick(&mut self);
}

impl<B: PanelBackend> Tick for LiveEditor<B> {
    fn tick(&mut self) {
        self.backend.sync(&self.link);
        self.host.tick();
        if self.backend.drains_gestures() {
            while let Some(event) = self.link.gestures.pop() {
                self.backend.gesture(event);
            }
        }
    }
}

thread_local! {
    /// The editors open on this thread, by id.
    static EDITORS: RefCell<HashMap<u64, Box<dyn Tick>>> = RefCell::new(HashMap::new());
}

static NEXT_EDITOR: AtomicU64 = AtomicU64::new(1);

/// The parent handle that gedk embeds into, from the host's handle.
fn foreign_parent(parent: RawParentWindow) -> Option<ForeignParent> {
    match parent {
        RawParentWindow::X11 { window, .. } if window != 0 => Some(ForeignParent::X11(window)),
        RawParentWindow::Win32(hwnd) if !hwnd.is_null() => Some(ForeignParent::Win32(hwnd)),
        RawParentWindow::AppKit(view) if !view.is_null() => Some(ForeignParent::AppKit(view)),
        _ => None,
    }
}

/// Opens the editor on the current thread and registers it under a new id.
fn open_here<B: PanelBackend>(
    spec: PanelSpec,
    parent: ForeignParent,
    link: Arc<PanelLink>,
    port: Arc<dyn DevicePort>,
    backend: B,
    scale: f32,
) -> Result<u64, String> {
    let host = PanelHost::embedded(&spec, port, parent, scale)?;
    let id = NEXT_EDITOR.fetch_add(1, Ordering::Relaxed);
    let mut editor = LiveEditor { host, backend, link };
    editor.tick();
    EDITORS.with(|editors| editors.borrow_mut().insert(id, Box::new(editor)));
    Ok(id)
}

fn tick_here(id: u64) {
    // Take the editor out while it draws, so a host callback that re-enters this module
    // (such as a close from inside a gesture) never finds the map borrowed.
    let Some(mut editor) = EDITORS.with(|editors| editors.borrow_mut().remove(&id)) else {
        return;
    };
    editor.tick();
    EDITORS.with(|editors| {
        editors.borrow_mut().entry(id).or_insert(editor);
    });
}

fn close_here(id: u64) {
    let editor = EDITORS.with(|editors| editors.borrow_mut().remove(&id));
    drop(editor);
}

/// An open gedk editor. Dropping it closes the editor.
pub struct OfflineKitEditorHandle {
    id: u64,
    size: (u32, u32),
    #[cfg(windows)]
    timer: usize,
    #[cfg(target_os = "macos")]
    ticker: Option<macos::Ticker>,
}

impl OfflineKitEditorHandle {
    /// The logical size of the editor.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }
}

/// Draws one headless frame of a Rust panel at scale 1, for `--smoke-test`, and returns its
/// width, height and RGBA byte count. `None` when the panel or offscreen GL cannot start.
pub fn render_headless<S: EffectSpec>(
    spec: &PanelSpec,
    link: Arc<PanelLink>,
) -> Option<(u32, u32, usize)> {
    let port = LinkPort::for_spec::<S>(link);
    let mut host = PanelHost::headless(spec, port, 1.0).ok()?;
    host.tick();
    let (w, h, rgba) = host.render_rgba().ok()?;
    Some((w, h, rgba.len()))
}

/// Opens the panel `spec` as a child of `parent`, for the instance behind `link`.
///
/// Returns `None` when the parent handle is unusable or gedk cannot open a window
/// in it, such as under Wayland or when the panels of this plug-in already run on another
/// thread.
pub fn open_editor<B: PanelBackend>(
    parent: RawParentWindow,
    spec: PanelSpec,
    link: Arc<PanelLink>,
    port: Arc<dyn DevicePort>,
    backend: B,
    scale: Option<f64>,
) -> Option<OfflineKitEditorHandle> {
    let parent = foreign_parent(parent)?;
    let scale = scale
        .filter(|s| s.is_finite() && *s > 0.0)
        .map_or(1.0, |s| s as f32);
    let size = spec.size;
    platform::open(spec, parent, link, port, backend, scale, size)
}

impl Drop for OfflineKitEditorHandle {
    fn drop(&mut self) {
        platform::close(self);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    //! One panel thread per process, started with the first editor.

    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use gedk_fx_ui::DevicePort;
    use gedk_fx_ui::PanelSpec;
    use gedk_fx_ui::gedk_platform::ForeignParent;

    use super::{
        EDITORS, FRAME_MS, OfflineKitEditorHandle, close_here, open_here,
    };
    use crate::PanelBackend;
    use crate::link::PanelLink;

    type OpenFn = Box<dyn FnOnce() -> Result<u64, String> + Send>;

    enum Command {
        Open(OpenFn, Sender<Result<u64, String>>),
        Close(u64, Sender<()>),
    }

    /// A raw window handle crossing to the panel thread.
    struct SendParent(ForeignParent);
    // SAFETY: the handle is an X11 window id here, a number valid from any thread.
    unsafe impl Send for SendParent {}

    fn commands() -> &'static Mutex<Sender<Command>> {
        static COMMANDS: OnceLock<Mutex<Sender<Command>>> = OnceLock::new();
        COMMANDS.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("gedk-fx-panels".to_string())
                .spawn(move || run(rx))
                .expect("spawn the gedk panel thread");
            Mutex::new(tx)
        })
    }

    fn send(command: Command) -> bool {
        commands()
            .lock()
            .map(|tx| tx.send(command).is_ok())
            .unwrap_or(false)
    }

    fn run(rx: Receiver<Command>) {
        let frame = Duration::from_millis(FRAME_MS);
        let mut next_frame = Instant::now() + frame;
        loop {
            let open = EDITORS.with(|editors| !editors.borrow().is_empty());
            let command = if open {
                let wait = next_frame.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(command) => Some(command),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            } else {
                // No editor: wait without waking.
                match rx.recv() {
                    Ok(command) => Some(command),
                    Err(_) => return,
                }
            };
            match command {
                Some(Command::Open(open, reply)) => {
                    let _ = reply.send(open());
                }
                Some(Command::Close(id, reply)) => {
                    close_here(id);
                    let _ = reply.send(());
                }
                None => {}
            }
            if Instant::now() >= next_frame {
                next_frame = Instant::now() + frame;
                let ids: Vec<u64> =
                    EDITORS.with(|editors| editors.borrow().keys().copied().collect());
                for id in ids {
                    super::tick_here(id);
                }
            }
        }
    }

    pub(super) fn open<B: PanelBackend>(
        spec: PanelSpec,
        parent: ForeignParent,
        link: Arc<PanelLink>,
        port: Arc<dyn DevicePort>,
        backend: B,
        scale: f32,
        size: (u32, u32),
    ) -> Option<OfflineKitEditorHandle> {
        let parent = SendParent(parent);
        let open: OpenFn = Box::new(move || {
            let parent = parent;
            open_here(spec, parent.0, link, port, backend, scale)
        });
        let (reply, result) = mpsc::channel();
        if !send(Command::Open(open, reply)) {
            return None;
        }
        match result.recv() {
            Ok(Ok(id)) => Some(OfflineKitEditorHandle { id, size }),
            Ok(Err(err)) => {
                eprintln!("gedk: cannot open the panel: {err}");
                None
            }
            Err(_) => None,
        }
    }

    pub(super) fn close(handle: &mut OfflineKitEditorHandle) {
        let (reply, done) = mpsc::channel();
        if send(Command::Close(handle.id, reply)) {
            let _ = done.recv();
        }
    }
}

#[cfg(windows)]
mod platform {
    //! Editors on the host's GUI thread, drawn from a thread timer.

    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::Arc;

    use gedk_fx_ui::DevicePort;
    use gedk_fx_ui::PanelSpec;
    use gedk_fx_ui::gedk_platform::ForeignParent;

    use super::{FRAME_MS, OfflineKitEditorHandle, close_here, open_here, tick_here};
    use crate::PanelBackend;
    use crate::link::PanelLink;

    type TimerProc = unsafe extern "system" fn(*mut c_void, u32, usize, u32);

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetTimer(
            hwnd: *mut c_void,
            id_event: usize,
            elapse_ms: u32,
            timer_func: Option<TimerProc>,
        ) -> usize;
        fn KillTimer(hwnd: *mut c_void, id_event: usize) -> i32;
    }

    thread_local! {
        /// Editor ids by the id of the thread timer that draws them.
        static TIMERS: RefCell<HashMap<usize, u64>> = RefCell::new(HashMap::new());
    }

    unsafe extern "system" fn on_timer(_hwnd: *mut c_void, _msg: u32, timer: usize, _time: u32) {
        if let Some(id) = TIMERS.with(|timers| timers.borrow().get(&timer).copied()) {
            tick_here(id);
        }
    }

    pub(super) fn open<B: PanelBackend>(
        spec: PanelSpec,
        parent: ForeignParent,
        link: Arc<PanelLink>,
        port: Arc<dyn DevicePort>,
        backend: B,
        scale: f32,
        size: (u32, u32),
    ) -> Option<OfflineKitEditorHandle> {
        let id = match open_here(spec, parent, link, port, backend, scale) {
            Ok(id) => id,
            Err(err) => {
                eprintln!("gedk: cannot open the panel: {err}");
                return None;
            }
        };
        // SAFETY: a thread timer (no window) whose callback runs in this thread's message
        // loop, which the host pumps.
        let timer = unsafe { SetTimer(std::ptr::null_mut(), 0, FRAME_MS as u32, Some(on_timer)) };
        if timer != 0 {
            TIMERS.with(|timers| timers.borrow_mut().insert(timer, id));
        }
        Some(OfflineKitEditorHandle { id, size, timer })
    }

    pub(super) fn close(handle: &mut OfflineKitEditorHandle) {
        if handle.timer != 0 {
            TIMERS.with(|timers| timers.borrow_mut().remove(&handle.timer));
            // SAFETY: the timer was made on this thread by `open`.
            unsafe {
                KillTimer(std::ptr::null_mut(), handle.timer);
            }
            handle.timer = 0;
        }
        close_here(handle.id);
    }
}

#[cfg(target_os = "macos")]
mod macos {
    //! A background ticker that asks the main queue to draw one editor.

    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use super::FRAME_MS;

    #[repr(C)]
    struct DispatchQueueS {
        _private: [u8; 0],
    }

    unsafe extern "C" {
        static _dispatch_main_q: DispatchQueueS;
        fn dispatch_async_f(
            queue: *mut c_void,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }

    struct TickContext {
        id: u64,
        stop: Arc<AtomicBool>,
        pending: Arc<AtomicBool>,
    }

    extern "C" fn run_tick(ctx: *mut c_void) {
        // SAFETY: `ctx` is the box that `Ticker` leaked for this one call.
        let ctx = unsafe { Box::from_raw(ctx as *mut TickContext) };
        ctx.pending.store(false, Ordering::Release);
        if !ctx.stop.load(Ordering::Acquire) {
            super::tick_here(ctx.id);
        }
    }

    /// Dispatches one draw of editor `id` to the main queue per frame, at most one at a time.
    pub(super) struct Ticker {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl Ticker {
        pub(super) fn start(id: u64) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let pending = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            let thread = std::thread::spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(FRAME_MS));
                    if stop_bg.load(Ordering::Acquire)
                        || pending
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_err()
                    {
                        continue;
                    }
                    let ctx = Box::new(TickContext {
                        id,
                        stop: stop_bg.clone(),
                        pending: pending.clone(),
                    });
                    let main_q = std::ptr::addr_of!(_dispatch_main_q) as *mut c_void;
                    // SAFETY: `run_tick` takes back the box on the main queue.
                    unsafe {
                        dispatch_async_f(main_q, Box::into_raw(ctx) as *mut c_void, run_tick);
                    }
                }
            });
            Self {
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for Ticker {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    //! Editors on the main thread, drawn from ticks dispatched to the main queue.

    use std::sync::Arc;

    use gedk_fx_ui::DevicePort;
    use gedk_fx_ui::PanelSpec;
    use gedk_fx_ui::gedk_platform::ForeignParent;

    use super::{OfflineKitEditorHandle, close_here, macos::Ticker, open_here};
    use crate::PanelBackend;
    use crate::link::PanelLink;

    pub(super) fn open<B: PanelBackend>(
        spec: PanelSpec,
        parent: ForeignParent,
        link: Arc<PanelLink>,
        port: Arc<dyn DevicePort>,
        backend: B,
        scale: f32,
        size: (u32, u32),
    ) -> Option<OfflineKitEditorHandle> {
        let id = match open_here(spec, parent, link, port, backend, scale) {
            Ok(id) => id,
            Err(err) => {
                eprintln!("gedk: cannot open the panel: {err}");
                return None;
            }
        };
        Some(OfflineKitEditorHandle {
            id,
            size,
            ticker: Some(Ticker::start(id)),
        })
    }

    pub(super) fn close(handle: &mut OfflineKitEditorHandle) {
        drop(handle.ticker.take());
        close_here(handle.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::ParamSpec;

    const PARAMS: &[ParamSpec] = &[ParamSpec {
        number: 1,
        name: "Gain",
        label: "",
        kind: ParamKind::Continuous,
        default: 0.0,
        min: -24.0,
        max: 12.0,
        step: 0.1,
        choices: &[],
        scale: ParamScale::Linear,
        hidden: false,
        unit: "dB",
        midi_cc: None,
        smooth_ms: 0.0,
    }];

    fn drain(link: &PanelLink) -> Vec<(GestureKind, u32, f64)> {
        let mut out = Vec::new();
        while let Some(ev) = link.gestures.pop() {
            out.push((ev.kind, ev.param, ev.value));
        }
        out
    }

    #[test]
    fn link_port_edits_reach_the_link_as_gestures() {
        let link = Arc::new(PanelLink::new(&[0.0], 1, &[], 0, 0));
        let port = LinkPort::new(link.clone(), PARAMS, &[], 1);
        let gain = ParamId(0);
        assert_eq!(port.param_info(gain).map(|p| p.unit), Some("dB"));

        let before = port.revision();
        port.set_value(gain, -6.0);
        assert_eq!(link.param(0), Some(-6.0));
        assert_ne!(port.revision(), before);
        assert_eq!(
            drain(&link),
            vec![
                (GestureKind::Begin, 0, 0.0),
                (GestureKind::Change, 0, -6.0),
                (GestureKind::End, 0, -6.0),
            ]
        );

        port.begin_edit(gain);
        port.set_value(gain, -3.0);
        port.set_value(gain, -3.0);
        port.end_edit(gain);
        assert_eq!(
            drain(&link),
            vec![
                (GestureKind::Begin, 0, -6.0),
                (GestureKind::Change, 0, -3.0),
                (GestureKind::End, 0, -3.0),
            ]
        );
    }
}
