//! The module worker: the desk binary started as `gedk --workbench-worker <module>`.
//!
//! It loads one staged module, answers cooks on fd 3 and writes frames into shared memory on
//! fd 4. It never touches `AppConfig`, the desk's GL, fonts, zbus or the tray, runs everything
//! on its main thread, never calls `dlclose`, and leaves with `_exit` so no destructor runs.
//! Killing the worker is how a module is unloaded.

use std::ffi::{c_char, c_void, CStr, CString};
use std::mem::size_of;
use std::path::Path;
use std::time::Instant;

use gedk::host::{
    CookRequest, CookStats, Create, Error, InputEvent, Module, PanelApi, Restore, Save,
    ABI_VERSION, MAX_CHANNELS, MAX_DIMENSION, MAX_EDITS, MAX_EVENTS, MAX_STATE,
};

use super::pixels;
use super::wire::{
    carry_allowed, CookJob, CookReply, ModuleInfo, RestoreOutcome, StateCarry, WireEdit, WireEvent,
    WireStats, MAX_EDIT_NAME,
};

/// A module that passed every load check. The references live for the life of the process
/// because the library is never closed.
pub(crate) struct Loaded {
    /// The module table returned by `gedk_module`.
    // The worker reads only the panel today; the descriptor stays part of the load result
    // for the engine table a later ABI version may host.
    #[allow(dead_code)]
    pub module: &'static Module,
    /// The module's panel table.
    pub panel: &'static PanelApi,
    /// The name, version and state schema the desk is told about.
    pub info: ModuleInfo,
    inspect: Option<InspectFn>,
    a11y: Option<A11yFn>,
}

/// The longest module name or version accepted, in bytes, including the terminating NUL.
const MAX_MODULE_STRING: usize = 4096;
/// The size of the buffer handed to the module's `error` callback.
const ERROR_BUFFER: usize = 4096;
/// The error text gedk's panel writes when a callback panicked; the panel is then
/// failed for good.
const PANICKED: &str = "panel panicked";

/// `PanelApi::cook`.
type CookFn = unsafe extern "C" fn(*mut c_void, *const CookRequest, *mut CookStats) -> u32;
type InspectFn = unsafe extern "C" fn(*const c_void, f32, f32, *mut u8, usize) -> usize;
/// `gedk_panel_a11y_v1`: the panel's accessibility tree as JSON.
type A11yFn = unsafe extern "C" fn(*const c_void, *mut u8, usize) -> usize;
/// The largest accessibility tree a worker sends, in bytes.
const A11Y_BUFFER: usize = 256 * 1024;
/// `PanelApi::copy`.
type CopyFn = unsafe extern "C" fn(*mut c_void, *mut u8, usize) -> u32;
/// `PanelApi::edit`.
type EditFn =
    unsafe extern "C" fn(*const c_void, usize, *mut u64, *mut f64, *mut c_char, usize) -> u32;

/// The panel functions the worker calls, checked non-null once at load so no call site
/// unwraps. `free` is checked too but never kept, because the worker never frees an instance.
#[derive(Clone, Copy)]
struct Table {
    create: Create,
    cook: CookFn,
    copy: CopyFn,
    edit: EditFn,
    error: Error,
    save: Save,
    restore: Restore,
}

impl Table {
    /// Returns the table's functions, or user-facing copy naming the first one missing.
    fn of(p: &PanelApi) -> Result<Self, String> {
        let missing = |what: &str| format!("The module's panel has no {what} function.");
        if p.free.is_none() {
            return Err(missing("free"));
        }
        Ok(Self {
            create: p.create.ok_or_else(|| missing("create"))?,
            cook: p.cook.ok_or_else(|| missing("cook"))?,
            copy: p.copy.ok_or_else(|| missing("copy"))?,
            edit: p.edit.ok_or_else(|| missing("edit"))?,
            error: p.error.ok_or_else(|| missing("error"))?,
            save: p.save.ok_or_else(|| missing("save"))?,
            restore: p.restore.ok_or_else(|| missing("restore"))?,
        })
    }
}

/// Runs the worker and never returns. `argv[2]` is the staged library path.
///
/// Contract:
/// - sets `RLIMIT_CORE` to 0, then [`load`]s the module and sends `Loaded` or `LoadFailed`
///   (then exits 0 after `LoadFailed`);
/// - creates the instance lazily on the first `Cook`; a null `create` answers
///   `ok:false, error:"create returned nothing"`;
/// - for each `Cook`: prepends a kind-3 event when `focus` is set; restores `restore` before
///   cooking only if `carry_allowed`, reporting `Applied`, `Skipped` or `Rejected` (a
///   rejection keeps the fresh instance); cooks; on `redrawn` copies the frame into a scratch
///   buffer and converts it into shared memory with `pixels::bgra_premul_bu_to_rgba_td`, setting
///   `frame`; collects unacknowledged edits; saves state after every successful cook
///   (`cap+1` becomes `state: None` plus a log line on stderr);
/// - an error text of "panel panicked" sets `panicked:true` and poisons the instance, so
///   every later cook answers `ok:false` without calling the module;
/// - writes 0 for any non-finite timing so the reply always serialises;
/// - calls `_exit(0)` on EOF on fd 3 and `_exit(2)` on a protocol error.
pub fn run() -> ! {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        process::run()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        eprintln!("gedk: the Workbench worker runs on Linux and macOS");
        std::process::exit(2)
    }
}

/// Loads `path` with `dlopen(RTLD_NOW|RTLD_LOCAL)` and `dlsym("gedk_module")`, then applies the
/// reference loader's checks: `abi == 2`, `Module` size 40, non-null name and version (each
/// under 4096 bytes of UTF-8), a non-null panel, `PanelApi` size 80, `reserved == 0`, and all
/// nine function pointers non-null. `EngineApi` is ignored.
///
/// The error is user-facing copy, for example "This library has no gedk_module export.",
/// "Built for module ABI 1; the Workbench loads ABI 2." or "The module returned no panel. Its
/// log may say why."
///
/// # Safety
/// Loading runs the library's initialisers, which can do anything. Call it only in a worker.
pub(crate) unsafe fn load(path: &Path) -> Result<Loaded, String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        // SAFETY: the caller accepts running the library's code in this process.
        unsafe { process::open(path) }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = path;
        Err("The Workbench runs on Linux and macOS.".into())
    }
}

/// Applies the load checks to the descriptor `gedk_module` returned and reads its strings.
///
/// # Safety
/// `m` must be null or point at memory that stays mapped for the life of the process. A
/// descriptor whose pointers lead to unmapped memory can still crash the process, which is
/// why this runs only in a worker.
unsafe fn check_module(m: *const Module) -> Result<(Loaded, Table), String> {
    if m.is_null() {
        return Err("The library's gedk_module returned no module.".into());
    }
    if !m.is_aligned() {
        return Err("The library's gedk_module returned a misaligned module.".into());
    }
    // SAFETY: non-null and aligned; the caller promises it stays mapped.
    let module: &'static Module = unsafe { &*m };
    if module.abi != ABI_VERSION {
        return Err(format!(
            "Built for module ABI {}; the Workbench loads ABI {ABI_VERSION}.",
            module.abi
        ));
    }
    if module.size as usize != size_of::<Module>() {
        return Err(format!(
            "The module descriptor is {} bytes; ABI {ABI_VERSION} uses {}.",
            module.size,
            size_of::<Module>()
        ));
    }
    // SAFETY: the descriptor passed its size check, so these are its string fields.
    let name = unsafe { module_string(module.name, "name") }?;
    // SAFETY: as above.
    let version = unsafe { module_string(module.version, "version") }?;
    if module.panel.is_null() {
        return Err("The module returned no panel. Its log may say why.".into());
    }
    if !module.panel.is_aligned() {
        return Err("The module's panel table is misaligned.".into());
    }
    // SAFETY: non-null and aligned; module tables are static data in the library.
    let panel: &'static PanelApi = unsafe { &*module.panel };
    if panel.size as usize != size_of::<PanelApi>() {
        return Err(format!(
            "The module's panel table is {} bytes; ABI {ABI_VERSION} uses {}.",
            panel.size,
            size_of::<PanelApi>()
        ));
    }
    if panel.reserved != 0 {
        return Err("The module's panel table sets a reserved field.".into());
    }
    let table = Table::of(panel)?;
    let info = ModuleInfo {
        app_size: None,
        name,
        version,
        schema: panel.state_schema,
    };
    Ok((
        Loaded {
            module,
            panel,
            info,
            inspect: None,
            a11y: None,
        },
        table,
    ))
}

/// Reads one of the descriptor's strings: non-null, NUL-terminated within
/// [`MAX_MODULE_STRING`] bytes, and UTF-8.
///
/// # Safety
/// `p` must be null or readable up to its NUL or [`MAX_MODULE_STRING`] bytes.
unsafe fn module_string(p: *const c_char, what: &str) -> Result<String, String> {
    if p.is_null() {
        return Err(format!("The module has no {what}."));
    }
    let p = p.cast::<u8>();
    let mut len = 0;
    // SAFETY: the caller promises the bytes up to the NUL or the cap are readable; the loop
    // never reads past the cap.
    while len < MAX_MODULE_STRING && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    if len == MAX_MODULE_STRING {
        return Err(format!(
            "The module {what} is longer than {} bytes.",
            MAX_MODULE_STRING - 1
        ));
    }
    // SAFETY: the loop above read exactly these `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(p, len) };
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| format!("The module {what} is not valid UTF-8."))
}

/// Returns `v`, or 0 when it is NaN or infinite, so every timing serialises.
fn finite_or_zero(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

/// Writes one `gedk:` line to stderr, which the desk shows in the module's log.
fn note(msg: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "gedk: workbench worker: {msg}");
}

/// The C-side buffers one cook borrows. They outlive the `CookRequest` that points into them.
struct Prepared {
    /// Channel names as C strings; `name_ptrs` points into them.
    names: Vec<CString>,
    /// One pointer per channel name.
    name_ptrs: Vec<*const c_char>,
    /// One value per channel.
    values: Vec<f32>,
    /// The `driven` string.
    driven: CString,
    /// The events, focus first when the job asks for it.
    events: Vec<InputEvent>,
}

impl Prepared {
    /// Checks `job` against the ABI's limits and a frame buffer of `frame_len` bytes, and
    /// builds its C-side buffers. The error is lowercase text for `CookReply::error`.
    fn new(job: &CookJob, frame_len: usize) -> Result<Self, String> {
        let (w, h) = (job.width, job.height);
        if !(1..=MAX_DIMENSION).contains(&w) || !(1..=MAX_DIMENSION).contains(&h) {
            return Err(format!(
                "the job asks for a {w}x{h} frame; each side must be 1 to {MAX_DIMENSION}"
            ));
        }
        if (w as usize) * (h as usize) * 4 > frame_len {
            return Err(format!("a {w}x{h} frame does not fit the frame buffer"));
        }
        if !job.scale.is_finite() || !(0.25..=16.0).contains(&job.scale) {
            return Err(format!(
                "the job's scale {} is outside 0.25 to 16",
                job.scale
            ));
        }
        if !job.seconds.is_finite() {
            return Err("the job's clock is not a finite number".into());
        }
        if job.channels.len() > MAX_CHANNELS {
            return Err(format!(
                "{} channels exceed the cap of {MAX_CHANNELS}",
                job.channels.len()
            ));
        }
        let event_count = job.events.len() + usize::from(job.focus.is_some());
        if event_count > MAX_EVENTS {
            return Err(format!(
                "{event_count} events exceed the cap of {MAX_EVENTS}"
            ));
        }
        let mut names = Vec::with_capacity(job.channels.len());
        let mut values = Vec::with_capacity(job.channels.len());
        for (name, value) in &job.channels {
            let c = CString::new(name.as_str())
                .map_err(|_| format!("channel name {name:?} contains a NUL byte"))?;
            names.push(c);
            values.push(*value);
        }
        let name_ptrs = names.iter().map(|c| c.as_ptr()).collect();
        let driven = CString::new(job.driven.as_str())
            .map_err(|_| "the driven string contains a NUL byte".to_string())?;
        let mut events = Vec::with_capacity(event_count);
        if let Some(focused) = job.focus {
            // Focus goes first so a focus-tracked element is focused before the job's keys.
            events.push(WireEvent::focus(focused).to_abi());
        }
        events.extend(job.events.iter().map(WireEvent::to_abi));
        Ok(Self {
            names,
            name_ptrs,
            values,
            driven,
            events,
        })
    }

    /// Returns the request for `job`, borrowing these buffers.
    fn request(&self, job: &CookJob) -> CookRequest {
        CookRequest {
            size: size_of::<CookRequest>() as u32,
            width: job.width,
            height: job.height,
            scale: job.scale,
            seconds: job.seconds,
            names: self.name_ptrs.as_ptr(),
            values: self.values.as_ptr(),
            channels: self.names.len(),
            driven: self.driven.as_ptr(),
            events: self.events.as_ptr(),
            event_count: self.events.len(),
            edit_ack: job.edit_ack,
        }
    }
}

/// One module instance and everything the worker keeps between cooks.
struct Runner {
    /// The module's functions.
    table: Table,
    /// The module's name and schema, used for restore checks and saved state.
    info: ModuleInfo,
    /// The instance, or null until a `create` succeeds.
    instance: *mut c_void,
    /// Set once the module reported a panic; no module function is called again.
    poisoned: bool,
    /// Set once the oversized-state line was logged, so it is logged once, not every cook.
    warned_state: bool,
}

impl Runner {
    fn new(table: Table, info: ModuleInfo) -> Self {
        Self {
            table,
            info,
            instance: std::ptr::null_mut(),
            poisoned: false,
            warned_state: false,
        }
    }

    /// Answers one cook, writing any new frame into `frame`.
    ///
    /// # Safety
    /// `table` must be a module's checked panel functions, and every call must come from the
    /// thread that made the first one.
    unsafe fn cook(&mut self, job: &CookJob, frame: &mut [u8]) -> CookReply {
        let mut reply = CookReply {
            seq: job.seq,
            ..CookReply::default()
        };
        if self.poisoned {
            reply.error = Some(PANICKED.into());
            reply.panicked = true;
            return reply;
        }
        let prepared = match Prepared::new(job, frame.len()) {
            Ok(p) => p,
            Err(e) => {
                reply.error = Some(e);
                return reply;
            }
        };
        if self.instance.is_null() {
            let instance = (self.table.create)();
            if instance.is_null() {
                reply.error = Some("create returned nothing".into());
                return reply;
            }
            self.instance = instance;
        }
        if let Some(carry) = &job.restore {
            reply.restore = match carry_allowed(carry, &self.info.name, self.info.schema) {
                Err(skip) => RestoreOutcome::Skipped(skip),
                Ok(()) => {
                    let values = carry.values();
                    // SAFETY: a live instance and `values.len()` readable numbers.
                    let accepted = unsafe {
                        (self.table.restore)(self.instance, values.as_ptr(), values.len())
                    };
                    if accepted != 0 {
                        RestoreOutcome::Applied
                    } else {
                        RestoreOutcome::Rejected
                    }
                }
            };
        }

        let request = prepared.request(job);
        let mut stats = CookStats {
            size: size_of::<CookStats>() as u32,
            ..CookStats::default()
        };
        // SAFETY: a live instance; `request` borrows `prepared`, which outlives the call.
        let cooked = unsafe { (self.table.cook)(self.instance, &request, &mut stats) } != 0;
        if !cooked {
            let text = self.error_text();
            if text == PANICKED {
                self.poisoned = true;
                reply.panicked = true;
            }
            reply.error = Some(text);
            return reply;
        }
        if stats.size as usize != size_of::<CookStats>() || stats.ready == 0 {
            reply.error = Some("the module reported a cook without a result".into());
            return reply;
        }
        reply.stats = WireStats {
            preparation_ms: finite_or_zero(stats.preparation_ms),
            render_readback_ms: finite_or_zero(stats.render_readback_ms),
            convert_ms: 0.0,
            edit_serial: stats.edit_serial,
            redrawn: stats.redrawn != 0,
            wants_cook: stats.wants_cook != 0,
        };

        if reply.stats.redrawn {
            let started = Instant::now();
            let len = job.width as usize * job.height as usize * 4;
            // SAFETY: a live instance and `len` writable bytes in the shared frame buffer that the
            // desk only reads after receiving `FromWorker::Cooked`.
            let copied = unsafe { (self.table.copy)(self.instance, frame.as_mut_ptr(), len) };
            if copied == 0 {
                reply.error = Some("the module drew a frame that could not be copied".into());
                return reply;
            }
            pixels::bgra_premul_bu_to_rgba_td_in_place(&mut frame[..len], job.width, job.height);
            reply.frame = Some((job.width, job.height));
            reply.stats.convert_ms = finite_or_zero(started.elapsed().as_secs_f64() * 1000.0);
        }

        match self.edits() {
            Ok(edits) => reply.edits = edits,
            Err(e) => {
                reply.error = Some(e);
                reply.frame = None;
                return reply;
            }
        }
        reply.state = self.save();
        reply.ok = true;
        reply
    }

    /// Returns the module's error text, or a fallback when it has none.
    fn error_text(&self) -> String {
        let mut buf = [0 as c_char; ERROR_BUFFER];
        // SAFETY: a live instance and a buffer of `buf.len()` bytes.
        let wrote = unsafe { (self.table.error)(self.instance, buf.as_mut_ptr(), buf.len()) };
        // The module may not terminate its text, so the last byte is forced to NUL.
        buf[ERROR_BUFFER - 1] = 0;
        // SAFETY: `buf` is NUL-terminated by the line above.
        let text = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();
        if wrote == 0 || text.is_empty() {
            "the cook failed and the module gave no reason".into()
        } else {
            text.into_owned()
        }
    }

    /// Returns the edits the module has not had acknowledged, in its order. An unterminated
    /// or non-UTF-8 name, or a non-finite value, is an error: the module broke the ABI.
    fn edits(&self) -> Result<Vec<WireEdit>, String> {
        let mut edits = Vec::new();
        for index in 0..MAX_EDITS {
            let mut serial = 0u64;
            let mut value = 0f64;
            let mut name = [0u8; MAX_EDIT_NAME + 1];
            // SAFETY: a live instance and output buffers of the sizes passed.
            let more = unsafe {
                (self.table.edit)(
                    self.instance,
                    index,
                    &mut serial,
                    &mut value,
                    name.as_mut_ptr().cast(),
                    name.len(),
                )
            };
            if more == 0 {
                break;
            }
            let end = name
                .iter()
                .position(|b| *b == 0)
                .ok_or_else(|| format!("edit {serial} has an unterminated name"))?;
            let name = std::str::from_utf8(&name[..end])
                .map_err(|_| format!("edit {serial} has a name that is not UTF-8"))?;
            if !value.is_finite() {
                return Err(format!("edit {serial} has a non-finite value"));
            }
            edits.push(WireEdit {
                serial,
                name: name.to_owned(),
                value,
            });
        }
        Ok(edits)
    }

    /// Saves the instance's state. More than `MAX_STATE` values returns `None` and logs once.
    fn save(&mut self) -> Option<StateCarry> {
        let mut buf = [0f64; MAX_STATE];
        // SAFETY: a live instance and `MAX_STATE` writable numbers.
        let n = unsafe { (self.table.save)(self.instance, buf.as_mut_ptr(), MAX_STATE) };
        if n > MAX_STATE {
            if !self.warned_state {
                self.warned_state = true;
                note(&format!(
                    "{} keeps more than {MAX_STATE} state values, so its state is not carried \
                     across reloads",
                    self.info.name
                ));
            }
            return None;
        }
        Some(StateCarry::from_values(
            &self.info.name,
            self.info.schema,
            &buf[..n],
        ))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod process {
    //! The Unix process plumbing: descriptors, the frame mapping, `dlopen` and the loop.

    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::mem::ManuallyDrop;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use gedk::host::Module;

    use super::{check_module, note, Loaded, Runner, Table};
    use crate::workbench::wire::{
        self, CookReply, FromWorker, ToWorker, FD_CONTROL, FD_FRAME, FRAME_BYTES, MAX_MESSAGE,
    };

    /// Exits at once with `code`, running no destructor and no atexit handler, so module
    /// teardown code never runs.
    fn exit(code: i32) -> ! {
        // SAFETY: `_exit` is always safe to call.
        unsafe { libc::_exit(code) }
    }

    /// The worker's whole life. See [`super::run`].
    pub(super) fn run() -> ! {
        // SAFETY: these calls change only this process's own limits, name and descriptors.
        unsafe {
            let none = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            libc::setrlimit(libc::RLIMIT_CORE, &none);
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_NAME, c"btv-wb-module".as_ptr());
        }
        if let Err(e) = isolate_fds() {
            note(&e);
            exit(2);
        }
        #[cfg(target_os = "macos")]
        if let Err(e) = watch_parent() {
            note(&format!("could not monitor the desk: {e}"));
            exit(2);
        }
        // SAFETY: fd 3 is open (checked above) and owned by nothing else in this process.
        // ManuallyDrop keeps it open; the process leaves with `_exit`.
        let mut control = ManuallyDrop::new(unsafe { File::from_raw_fd(FD_CONTROL) });

        let frame = match map_frame() {
            Ok(f) => f,
            Err(e) => {
                note(&e);
                send(
                    &mut control,
                    &FromWorker::LoadFailed("The worker could not open its frame buffer.".into()),
                );
                exit(2)
            }
        };
        let Some(path) = std::env::args_os().nth(2).map(PathBuf::from) else {
            send(
                &mut control,
                &FromWorker::LoadFailed("The worker was started without a module.".into()),
            );
            exit(2)
        };
        // SAFETY: this process exists to run the module; nothing else lives here.
        let loaded = match unsafe { super::load(&path) } {
            Ok(l) => l,
            Err(e) => {
                send(&mut control, &FromWorker::LoadFailed(e));
                exit(0)
            }
        };
        let table = match Table::of(loaded.panel) {
            Ok(t) => t,
            Err(e) => {
                send(&mut control, &FromWorker::LoadFailed(e));
                exit(0)
            }
        };
        send(&mut control, &FromWorker::Loaded(loaded.info.clone()));

        // SAFETY: `map_frame` mapped FRAME_BYTES writable bytes that live until `_exit`, and
        // nothing else in this process refers to them.
        let frame = unsafe { std::slice::from_raw_parts_mut(frame, FRAME_BYTES) };
        let mut runner = Runner::new(table, loaded.info);
        let (mut a11y_buf, mut a11y_sent): (Option<Vec<u8>>, Option<u64>) = (None, None);
        loop {
            let mut job = match wire::read_msg::<_, ToWorker>(&mut *control) {
                Ok(ToWorker::Cook(job)) => job,
                Err(e) if is_disconnect(&e) => exit(0),
                Err(e) => {
                    note(&format!(
                        "the desk sent a message the worker cannot read: {e}"
                    ));
                    exit(2)
                }
            };
            // Older and third-party v2 tables only understand the original event kinds.
            if loaded.inspect.is_none() {
                job.events.retain(|e| e.kind != wire::kind::APPEARANCE);
            }
            let inspected = job.inspect.map(|(id, x, y)| {
                let hit = loaded.inspect.and_then(|inspect| {
                    if runner.poisoned || runner.instance.is_null() {
                        return None;
                    }
                    let mut buf = [0u8; 8192];
                    // SAFETY: optional v1 symbol in this panel's library. We own the
                    // instance between cooks and only lend the buffer for this call.
                    let n = unsafe { inspect(runner.instance, x, y, buf.as_mut_ptr(), buf.len()) };
                    serde_json::from_slice(buf.get(..n)?).ok()
                });
                (id, hit)
            });
            // SAFETY: the table passed `check_module`, and this loop is the only caller.
            let mut reply = unsafe { runner.cook(&job, frame) };
            reply.inspected = inspected;
            if !job.a11y {
                a11y_sent = None;
            } else if let Some(read) = loaded
                .a11y
                .filter(|_| reply.ok && !runner.poisoned && !runner.instance.is_null())
            {
                let buf = a11y_buf.get_or_insert_with(|| vec![0u8; super::A11Y_BUFFER]);
                // SAFETY: optional v1 symbol in this panel's library. We own the instance
                // between cooks and only lend the buffer for this call.
                let n = unsafe { read(runner.instance, buf.as_mut_ptr(), buf.len()) };
                let tree = buf.get(..n).filter(|_| n > 0);
                let hash = tree.map(|t| {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    t.hash(&mut h);
                    h.finish()
                });
                if hash.is_some() && hash != a11y_sent {
                    a11y_sent = hash;
                    reply.a11y = tree.and_then(|t| String::from_utf8(t.to_vec()).ok());
                }
            }
            send_reply(&mut control, reply);
        }
    }

    // Unlike a control socket EOF, a parent exit must interrupt even a hung
    // module constructor or cook. Register before loading any module code.
    #[cfg(target_os = "macos")]
    fn watch_parent() -> io::Result<()> {
        use std::os::fd::{AsRawFd, OwnedFd};
        use std::ptr::{null, null_mut};

        let parent = unsafe { libc::getppid() };
        if parent == 1 {
            exit(0);
        }
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the queue is private to this worker and moves into the waiter.
        let queue = unsafe { OwnedFd::from_raw_fd(fd) };
        let change = libc::kevent {
            ident: parent as usize,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: null_mut(),
        };
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0
            || unsafe { libc::kevent(fd, &change, 1, null_mut(), 0, null()) } < 0
        {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::getppid() } != parent {
            exit(0);
        }
        std::thread::Builder::new()
            .name("gedk-parent".into())
            .spawn(move || {
                let mut event = std::mem::MaybeUninit::uninit();
                loop {
                    let n = unsafe {
                        libc::kevent(queue.as_raw_fd(), null(), 0, event.as_mut_ptr(), 1, null())
                    };
                    if n > 0 {
                        exit(0);
                    }
                    if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                        exit(2);
                    }
                }
            })?;
        Ok(())
    }

    /// Checks that fds 3 and 4 exist, keeps them out of any process the module starts, points
    /// fd 0 at `/dev/null` and fd 1 at fd 2, and closes every other descriptor.
    fn isolate_fds() -> Result<(), String> {
        for fd in [FD_CONTROL, FD_FRAME] {
            // SAFETY: fcntl on a descriptor number has no memory effects.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                return Err(format!(
                    "--workbench-worker runs only under the desk, with fd {fd} open"
                ));
            }
        }
        // SAFETY: plain descriptor syscalls on this process's own table.
        unsafe {
            let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
            // A result of 0 already is stdin, and closing it would undo the redirect.
            if null > 0 {
                libc::dup2(null, 0);
                libc::close(null);
            }
            // Module stdout shares the log with stderr, so a stray println can never reach
            // the control socket even if a caller wired fd 1 elsewhere.
            libc::dup2(2, 1);
        }
        close_from(FD_FRAME + 1);
        Ok(())
    }

    /// Closes every descriptor numbered `first` or above, so the module inherits nothing of
    /// the desk's.
    fn close_from(first: i32) {
        #[cfg(target_os = "linux")]
        let path = {
            // SAFETY: close_range only closes descriptors.
            if unsafe { libc::syscall(libc::SYS_close_range, first as u32, u32::MAX, 0u32) } == 0 {
                return;
            }
            "/proc/self/fd"
        };
        #[cfg(target_os = "macos")]
        let path = "/dev/fd";
        let Ok(dir) = std::fs::read_dir(path) else {
            return;
        };
        let fds: Vec<i32> = dir
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .filter(|fd| *fd >= first)
            .collect();
        for fd in fds {
            // SAFETY: closing a descriptor; the directory's own one is already gone.
            unsafe { libc::close(fd) };
        }
    }

    /// Maps the frame buffer on fd 4 writable and closes the descriptor. The mapping is
    /// `FRAME_BYTES` long and lives until the process exits.
    fn map_frame() -> Result<*mut u8, String> {
        // SAFETY: fstat writes only into `st`.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(FD_FRAME, &mut st) } != 0 {
            return Err(format!(
                "fd {FD_FRAME} cannot be inspected: {}",
                io::Error::last_os_error()
            ));
        }
        if (st.st_size as u64) < FRAME_BYTES as u64 {
            return Err(format!(
                "the frame buffer holds {} bytes; it needs {FRAME_BYTES}",
                st.st_size
            ));
        }
        // SAFETY: a fresh shared mapping of a descriptor checked to be large enough.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                FRAME_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                FD_FRAME,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(format!(
                "the frame buffer cannot be mapped: {}",
                io::Error::last_os_error()
            ));
        }
        // The mapping keeps shared memory alive, so the descriptor is not needed any more.
        // SAFETY: closing a descriptor this process owns.
        unsafe { libc::close(FD_FRAME) };
        Ok(p.cast())
    }

    /// Opens the library and checks its descriptor.
    ///
    /// # Safety
    /// See [`super::load`].
    pub(super) unsafe fn open(path: &Path) -> Result<Loaded, String> {
        // dlopen searches the library path for a bare file name, so a relative name gets an
        // explicit directory.
        let path = if path.as_os_str().as_bytes().contains(&b'/') {
            path.to_path_buf()
        } else {
            Path::new(".").join(path)
        };
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| "The library path contains a NUL byte.".to_string())?;
        // SAFETY: dlopen and dlsym take NUL-terminated strings; dlerror's text is copied
        // before any other dl call can replace it.
        unsafe {
            libc::dlerror();
            let handle = libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if handle.is_null() {
                return Err(format!("The library could not be loaded: {}", dl_error()));
            }
            let symbol = libc::dlsym(handle, c"gedk_module".as_ptr());
            if symbol.is_null() {
                return Err("This library has no gedk_module export.".into());
            }
            let entry: extern "C" fn() -> *const Module = std::mem::transmute(symbol);
            let (mut loaded, _) = check_module(entry())?;
            // Optional adapter ABI. Evaluate user code only inside the worker.
            let size = libc::dlsym(handle, c"gedk_window_size_v1".as_ptr());
            if !size.is_null() {
                let read: extern "C" fn() -> u64 = std::mem::transmute(size);
                let packed = read();
                let dims = ((packed >> 32) as u32, packed as u32);
                if dims.0 > 0 && dims.1 > 0 {
                    loaded.info.app_size = Some(dims);
                }
            }
            let inspect = libc::dlsym(handle, c"gedk_panel_inspect_v1".as_ptr());
            if !inspect.is_null() {
                loaded.inspect = Some(std::mem::transmute::<*mut libc::c_void, super::InspectFn>(
                    inspect,
                ));
            }
            let a11y = libc::dlsym(handle, c"gedk_panel_a11y_v1".as_ptr());
            if !a11y.is_null() {
                loaded.a11y = Some(std::mem::transmute::<*mut libc::c_void, super::A11yFn>(
                    a11y,
                ));
            }
            Ok(loaded)
        }
    }

    /// Returns the text of the last `dl*` failure.
    ///
    /// # Safety
    /// Call it right after the failing `dl*` call, on the same thread.
    unsafe fn dl_error() -> String {
        // SAFETY: dlerror returns null or a NUL-terminated string valid until the next call.
        let p = unsafe { libc::dlerror() };
        if p.is_null() {
            "no reason given".into()
        } else {
            // SAFETY: non-null and NUL-terminated, per dlerror's contract.
            unsafe { std::ffi::CStr::from_ptr(p) }
                .to_string_lossy()
                .into_owned()
        }
    }

    /// Returns true when `e` means the desk closed its end.
    fn is_disconnect(e: &io::Error) -> bool {
        matches!(
            e.kind(),
            io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
        )
    }

    /// Sends one message, or exits: 0 when the desk has gone, 2 on any other failure.
    fn send(control: &mut File, m: &FromWorker) {
        if let Err(e) = wire::write_msg(control, m) {
            if is_disconnect(&e) {
                exit(0);
            }
            note(&format!("a reply could not be sent: {e}"));
            exit(2);
        }
    }

    /// Sends a cook reply. One over the message cap is replaced by a failed reply that says
    /// so, so the desk always gets an answer to its cook.
    fn send_reply(control: &mut File, reply: CookReply) {
        let seq = reply.seq;
        match wire::write_msg(control, &FromWorker::Cooked(reply)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                let small = CookReply {
                    seq,
                    error: Some(format!(
                        "the cook reply was larger than the {MAX_MESSAGE}-byte message cap"
                    )),
                    ..CookReply::default()
                };
                send(control, &FromWorker::Cooked(small));
            }
            Err(e) if is_disconnect(&e) => exit(0),
            Err(e) => {
                note(&format!("a reply could not be sent: {e}"));
                exit(2);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::wire::{kind, CarrySkip};
    use std::ptr::null;

    // ---- An in-process fake panel, so the cook logic runs without dlopen. ----

    const OK: u8 = 0;
    const PANICS: u8 = 1;
    const NULL_CREATE: u8 = 2;
    const REJECTS: u8 = 3;
    const BIG_STATE: u8 = 4;
    const NAN_TIMING: u8 = 5;
    const BAD_EDIT: u8 = 6;
    const NO_COPY: u8 = 7;

    /// The fake's instance. It counts clicks, records event kinds and draws one solid colour.
    #[derive(Default)]
    struct Fake {
        mode: u8,
        cooks: u32,
        kinds: Vec<u32>,
        clicks: f64,
        size: (u32, u32),
        pixels: Vec<u8>,
        edits: Vec<(u64, f64)>,
        serial: u64,
        error: &'static CStr,
    }

    extern "C" fn create<const M: u8>() -> *mut c_void {
        if M == NULL_CREATE {
            return std::ptr::null_mut();
        }
        Box::into_raw(Box::new(Fake {
            mode: M,
            error: c"",
            ..Fake::default()
        }))
        .cast()
    }

    unsafe extern "C" fn free(p: *mut c_void) {
        drop(unsafe { Box::from_raw(p.cast::<Fake>()) });
    }

    unsafe extern "C" fn cook(p: *mut c_void, r: *const CookRequest, out: *mut CookStats) -> u32 {
        let (f, r) = unsafe { (&mut *p.cast::<Fake>(), &*r) };
        f.cooks += 1;
        if f.mode == PANICS {
            f.error = c"panel panicked";
            return 0;
        }
        f.edits.retain(|(s, _)| *s > r.edit_ack);
        let events = unsafe { std::slice::from_raw_parts(r.events, r.event_count) };
        let mut dirty = f.size != (r.width, r.height);
        for e in events {
            f.kinds.push(e.kind);
            if e.kind == kind::BUTTON && e.pressed != 0 {
                f.clicks += 1.0;
                f.serial += 1;
                f.edits.push((f.serial, f.clicks));
                dirty = true;
            }
        }
        if dirty {
            f.size = (r.width, r.height);
            // Premultiplied blue at alpha 128, bottom row distinct: opaque green.
            let mut px = Vec::new();
            for y in 0..r.height {
                for _ in 0..r.width {
                    px.extend_from_slice(if y == 0 {
                        &[0, 255, 0, 255]
                    } else {
                        &[128, 0, 0, 128]
                    });
                }
            }
            f.pixels = px;
        }
        let ms = if f.mode == NAN_TIMING { f64::NAN } else { 1.5 };
        unsafe {
            *out = CookStats {
                size: size_of::<CookStats>() as u32,
                ready: 1,
                preparation_ms: ms,
                render_readback_ms: if f.mode == NAN_TIMING {
                    f64::INFINITY
                } else {
                    2.0
                },
                edit_serial: f.serial,
                redrawn: dirty as u32,
                wants_cook: 0,
            };
        }
        1
    }

    unsafe extern "C" fn copy(p: *mut c_void, out: *mut u8, len: usize) -> u32 {
        let f = unsafe { &*p.cast::<Fake>() };
        if f.mode == NO_COPY || len != f.pixels.len() {
            return 0;
        }
        unsafe { std::ptr::copy_nonoverlapping(f.pixels.as_ptr(), out, len) };
        1
    }

    unsafe extern "C" fn edit(
        p: *const c_void,
        index: usize,
        serial: *mut u64,
        value: *mut f64,
        name: *mut c_char,
        len: usize,
    ) -> u32 {
        let f = unsafe { &*p.cast::<Fake>() };
        let Some((s, v)) = f.edits.get(index) else {
            return 0;
        };
        let text: &[u8] = b"clicks\0";
        assert!(len >= text.len());
        unsafe {
            *serial = *s;
            *value = if f.mode == BAD_EDIT { f64::NAN } else { *v };
            std::ptr::copy_nonoverlapping(text.as_ptr(), name.cast(), text.len());
        }
        1
    }

    unsafe extern "C" fn error(p: *const c_void, out: *mut c_char, len: usize) -> u32 {
        let f = unsafe { &*p.cast::<Fake>() };
        let bytes = f.error.to_bytes_with_nul();
        if bytes.len() > len {
            return 0;
        }
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast(), bytes.len()) };
        1
    }

    unsafe extern "C" fn save(p: *const c_void, out: *mut f64, cap: usize) -> usize {
        let f = unsafe { &*p.cast::<Fake>() };
        if f.mode == BIG_STATE {
            return cap + 1;
        }
        unsafe { *out = f.clicks };
        1
    }

    unsafe extern "C" fn restore(p: *mut c_void, v: *const f64, n: usize) -> u32 {
        let f = unsafe { &mut *p.cast::<Fake>() };
        if f.mode == REJECTS || n != 1 {
            return 0;
        }
        f.clicks = unsafe { *v };
        1
    }

    fn runner<const M: u8>(schema: u64) -> Runner {
        let table = Table {
            create: create::<M>,
            cook,
            copy,
            edit,
            error,
            save,
            restore,
        };
        let info = ModuleInfo {
            app_size: None,
            name: "fake".into(),
            version: "1".into(),
            schema,
        };
        Runner::new(table, info)
    }

    fn fake(r: &Runner) -> &Fake {
        assert!(!r.instance.is_null());
        unsafe { &*r.instance.cast::<Fake>() }
    }

    fn job(seq: u64) -> CookJob {
        CookJob {
            seq,
            width: 2,
            height: 2,
            scale: 1.0,
            ..CookJob::default()
        }
    }

    fn click() -> WireEvent {
        WireEvent {
            kind: kind::BUTTON,
            code: 1,
            pressed: true,
            ..WireEvent::default()
        }
    }

    fn run_cook(r: &mut Runner, j: &CookJob, frame: &mut [u8]) -> CookReply {
        unsafe { r.cook(j, frame) }
    }

    // ---- Cook behaviour. ----

    #[test]
    fn first_cook_creates_converts_and_saves() {
        let mut r = runner::<OK>(1);
        let mut frame = vec![0u8; 64];
        let reply = run_cook(&mut r, &job(4), &mut frame);
        assert!(reply.ok, "{reply:?}");
        assert_eq!(reply.seq, 4);
        assert_eq!(reply.frame, Some((2, 2)));
        assert!(reply.stats.redrawn);
        assert_eq!(reply.stats.preparation_ms, 1.5);
        // The fake's bottom row is green; top-down it is the second row.
        assert_eq!(&frame[..8], &[0, 0, 255, 128, 0, 0, 255, 128]);
        assert_eq!(&frame[8..16], &[0, 255, 0, 255, 0, 255, 0, 255]);
        assert_eq!(
            reply.state,
            Some(StateCarry::from_values("fake", 1, &[0.0]))
        );
        assert_eq!(reply.restore, RestoreOutcome::NotAsked);
    }

    #[test]
    fn unchanged_cook_reports_no_frame() {
        let mut r = runner::<OK>(1);
        let mut frame = vec![0u8; 64];
        run_cook(&mut r, &job(1), &mut frame);
        let reply = run_cook(&mut r, &job(2), &mut frame);
        assert!(reply.ok);
        assert!(!reply.stats.redrawn);
        assert_eq!(reply.frame, None);
    }

    #[test]
    fn focus_is_prepended_to_the_events() {
        let mut r = runner::<OK>(1);
        let mut frame = vec![0u8; 64];
        let j = CookJob {
            focus: Some(true),
            events: vec![click()],
            ..job(1)
        };
        let reply = run_cook(&mut r, &j, &mut frame);
        assert!(reply.ok);
        assert_eq!(fake(&r).kinds, vec![kind::FOCUS, kind::BUTTON]);
    }

    #[test]
    fn edits_are_reported_until_acknowledged() {
        let mut r = runner::<OK>(1);
        let mut frame = vec![0u8; 64];
        let j = CookJob {
            events: vec![click(), click()],
            ..job(1)
        };
        let reply = run_cook(&mut r, &j, &mut frame);
        let serials: Vec<u64> = reply.edits.iter().map(|e| e.serial).collect();
        assert_eq!(serials, vec![1, 2]);
        assert_eq!(reply.edits[1].name, "clicks");
        assert_eq!(reply.edits[1].value, 2.0);
        let reply = run_cook(
            &mut r,
            &CookJob {
                edit_ack: 1,
                ..job(2)
            },
            &mut frame,
        );
        assert_eq!(reply.edits.len(), 1);
        assert_eq!(reply.edits[0].serial, 2);
    }

    #[test]
    fn restore_follows_the_carry_rule() {
        let mut frame = vec![0u8; 64];
        let carry = |name: &str, schema: u64| StateCarry::from_values(name, schema, &[7.0]);

        let mut r = runner::<OK>(1);
        let reply = run_cook(
            &mut r,
            &CookJob {
                restore: Some(carry("fake", 1)),
                ..job(1)
            },
            &mut frame,
        );
        assert_eq!(reply.restore, RestoreOutcome::Applied);
        assert_eq!(reply.state.unwrap().values(), vec![7.0]);

        let reply = run_cook(
            &mut r,
            &CookJob {
                restore: Some(carry("other", 1)),
                ..job(2)
            },
            &mut frame,
        );
        assert_eq!(
            reply.restore,
            RestoreOutcome::Skipped(CarrySkip::NameChanged)
        );

        let reply = run_cook(
            &mut r,
            &CookJob {
                restore: Some(carry("fake", 3)),
                ..job(3)
            },
            &mut frame,
        );
        assert_eq!(
            reply.restore,
            RestoreOutcome::Skipped(CarrySkip::SchemaChanged { from: 3, to: 1 })
        );

        let mut stateless = runner::<OK>(0);
        let reply = run_cook(
            &mut stateless,
            &CookJob {
                restore: Some(carry("fake", 0)),
                ..job(1)
            },
            &mut frame,
        );
        assert_eq!(reply.restore, RestoreOutcome::Skipped(CarrySkip::NoSchema));
    }

    #[test]
    fn a_rejected_restore_keeps_the_fresh_instance() {
        let mut r = runner::<REJECTS>(1);
        let mut frame = vec![0u8; 64];
        let reply = run_cook(
            &mut r,
            &CookJob {
                restore: Some(StateCarry::from_values("fake", 1, &[7.0])),
                ..job(1)
            },
            &mut frame,
        );
        assert!(reply.ok);
        assert_eq!(reply.restore, RestoreOutcome::Rejected);
        assert_eq!(reply.state.unwrap().values(), vec![0.0]);
    }

    #[test]
    fn a_panic_poisons_the_instance() {
        let mut r = runner::<PANICS>(1);
        let mut frame = vec![0u8; 64];
        let reply = run_cook(&mut r, &job(1), &mut frame);
        assert!(!reply.ok);
        assert!(reply.panicked);
        assert_eq!(reply.error.as_deref(), Some(PANICKED));
        assert_eq!(reply.state, None);
        let reply = run_cook(&mut r, &job(2), &mut frame);
        assert!(!reply.ok && reply.panicked);
        assert_eq!(reply.seq, 2);
        assert_eq!(
            fake(&r).cooks,
            1,
            "a poisoned instance is never cooked again"
        );
    }

    #[test]
    fn a_null_create_is_reported_and_retried() {
        let mut r = runner::<NULL_CREATE>(1);
        let mut frame = vec![0u8; 64];
        let reply = run_cook(&mut r, &job(1), &mut frame);
        assert!(!reply.ok);
        assert_eq!(reply.error.as_deref(), Some("create returned nothing"));
        assert!(r.instance.is_null());
    }

    #[test]
    fn oversized_state_is_dropped_but_the_cook_succeeds() {
        let mut r = runner::<BIG_STATE>(1);
        let mut frame = vec![0u8; 64];
        let reply = run_cook(&mut r, &job(1), &mut frame);
        assert!(reply.ok);
        assert_eq!(reply.state, None);
        assert!(r.warned_state);
    }

    #[test]
    fn non_finite_timings_become_zero() {
        let mut r = runner::<NAN_TIMING>(1);
        let mut frame = vec![0u8; 64];
        let reply = run_cook(&mut r, &job(1), &mut frame);
        assert!(reply.ok);
        assert_eq!(reply.stats.preparation_ms, 0.0);
        assert_eq!(reply.stats.render_readback_ms, 0.0);
        assert!(serde_json::to_string(&reply).is_ok());
    }

    #[test]
    fn a_non_finite_edit_fails_the_cook() {
        let mut r = runner::<BAD_EDIT>(1);
        let mut frame = vec![0u8; 64];
        let reply = run_cook(
            &mut r,
            &CookJob {
                events: vec![click()],
                ..job(1)
            },
            &mut frame,
        );
        assert!(!reply.ok);
        assert_eq!(reply.frame, None);
        assert!(reply.error.unwrap().contains("non-finite"));
    }

    #[test]
    fn a_failed_copy_fails_the_cook() {
        let mut r = runner::<NO_COPY>(1);
        let mut frame = vec![0u8; 64];
        let reply = run_cook(&mut r, &job(1), &mut frame);
        assert!(!reply.ok);
        assert_eq!(reply.frame, None);
    }

    #[test]
    fn invalid_jobs_never_reach_the_module() {
        let mut r = runner::<OK>(1);
        let mut frame = vec![0u8; 64];
        let bad = [
            CookJob { width: 0, ..job(1) },
            CookJob {
                width: 4097,
                ..job(1)
            },
            CookJob {
                width: 5,
                height: 5,
                ..job(1)
            },
            CookJob {
                scale: 0.1,
                ..job(1)
            },
            CookJob {
                scale: f32::NAN,
                ..job(1)
            },
            CookJob {
                seconds: f64::INFINITY,
                ..job(1)
            },
            CookJob {
                channels: vec![("a\0b".into(), 1.0)],
                ..job(1)
            },
            CookJob {
                driven: "\0".into(),
                ..job(1)
            },
            CookJob {
                events: vec![WireEvent::default(); MAX_EVENTS],
                focus: Some(true),
                ..job(1)
            },
        ];
        for j in &bad {
            let reply = run_cook(&mut r, j, &mut frame);
            assert!(!reply.ok, "{j:?} was accepted");
            assert!(reply.error.is_some());
        }
        assert!(r.instance.is_null(), "no invalid job created an instance");
    }

    // ---- Load checks. ----

    static PANEL: PanelApi = PanelApi {
        size: size_of::<PanelApi>() as u32,
        reserved: 0,
        state_schema: 3,
        create: Some(create::<OK>),
        free: Some(free),
        cook: Some(cook),
        copy: Some(copy),
        edit: Some(edit),
        error: Some(error),
        save: Some(save),
        restore: Some(restore),
    };
    static GOOD: Module = Module::new(c"fake", c"0.2.0", Some(&PANEL), None);
    static BAD_NAME_BYTES: [u8; 3] = [0xff, 0xfe, 0];
    static LONG_NAME_BYTES: [u8; MAX_MODULE_STRING + 1] = {
        let mut a = [b'a'; MAX_MODULE_STRING + 1];
        a[MAX_MODULE_STRING] = 0;
        a
    };

    fn check(m: &'static Module) -> Result<ModuleInfo, String> {
        unsafe { check_module(m) }.map(|(l, _)| l.info)
    }

    fn with(f: impl FnOnce(&mut Module)) -> &'static Module {
        let mut m = Module::new(c"fake", c"0.2.0", Some(&PANEL), None);
        f(&mut m);
        Box::leak(Box::new(m))
    }

    #[test]
    fn a_complete_module_loads() {
        assert_eq!(
            check(&GOOD),
            Ok(ModuleInfo {
                app_size: None,
                name: "fake".into(),
                version: "0.2.0".into(),
                schema: 3
            })
        );
    }

    #[test]
    fn load_checks_give_user_facing_copy() {
        assert_eq!(
            unsafe { check_module(null()) }.err().unwrap(),
            "The library's gedk_module returned no module."
        );
        assert_eq!(
            check(with(|m| m.abi = 1)).unwrap_err(),
            "Built for module ABI 1; the Workbench loads ABI 2."
        );
        assert!(check(with(|m| m.size = 32))
            .unwrap_err()
            .contains("32 bytes"));
        assert_eq!(
            check(with(|m| m.name = null())).unwrap_err(),
            "The module has no name."
        );
        assert_eq!(
            check(with(|m| m.version = null())).unwrap_err(),
            "The module has no version."
        );
        assert_eq!(
            check(with(|m| m.name = BAD_NAME_BYTES.as_ptr().cast())).unwrap_err(),
            "The module name is not valid UTF-8."
        );
        assert!(check(with(|m| m.name = LONG_NAME_BYTES.as_ptr().cast()))
            .unwrap_err()
            .contains("longer than"));
        assert_eq!(
            check(with(|m| m.panel = null())).unwrap_err(),
            "The module returned no panel. Its log may say why."
        );
    }

    #[test]
    fn every_panel_function_is_required() {
        let no_restore: &'static PanelApi = Box::leak(Box::new(PanelApi {
            restore: None,
            ..copy_panel()
        }));
        assert_eq!(
            check(with(|m| m.panel = no_restore)).unwrap_err(),
            "The module's panel has no restore function."
        );
        let no_free: &'static PanelApi = Box::leak(Box::new(PanelApi {
            free: None,
            ..copy_panel()
        }));
        assert_eq!(
            check(with(|m| m.panel = no_free)).unwrap_err(),
            "The module's panel has no free function."
        );
    }

    #[test]
    fn panel_size_and_reserved_are_checked() {
        let bad_size: &'static PanelApi = Box::leak(Box::new(PanelApi {
            size: 72,
            ..copy_panel()
        }));
        assert!(check(with(|m| m.panel = bad_size))
            .unwrap_err()
            .contains("72 bytes"));
        let reserved: &'static PanelApi = Box::leak(Box::new(PanelApi {
            reserved: 1,
            ..copy_panel()
        }));
        assert_eq!(
            check(with(|m| m.panel = reserved)).unwrap_err(),
            "The module's panel table sets a reserved field."
        );
    }

    fn copy_panel() -> PanelApi {
        PanelApi {
            size: PANEL.size,
            reserved: PANEL.reserved,
            state_schema: PANEL.state_schema,
            create: PANEL.create,
            free: PANEL.free,
            cook: PANEL.cook,
            copy: PANEL.copy,
            edit: PANEL.edit,
            error: PANEL.error,
            save: PANEL.save,
            restore: PANEL.restore,
        }
    }
}
