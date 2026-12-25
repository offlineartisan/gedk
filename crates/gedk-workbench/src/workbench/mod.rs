//! The Workbench: builds gedk module cdylibs, stages them, and hot-reloads them in
//! disposable worker processes. No module ever loads into the desk. This module holds the
//! domain logic; `ui/workbench.rs` and `ui/workbench/` draw the tab.
//!
//! [`Core`] is the driver the UI owns. It turns watch batches into builds, builds into staged
//! copies, and staged copies into `Session` events, and carries out the session's actions
//! against a [`host::Launcher`].
//!
//! # NOTES
//!
//! Decisions that freeze the cross-module contracts `design-final.md` leaves open.
//!
//! 1. **Frames.** Core never touches [`surface`]. [`Core::poll`] returns
//!    [`CorePoll::new_frame`] when the session emitted `Publish { w }`; the frame is the newest
//!    `Arc<RgbaFrame>` worker `w` delivered. The UI calls `surface::publish` with it and then
//!    `cx.notify()`; `main.rs` calls `surface::flush` before rendering. The session emits
//!    `Publish` after every active-worker cook that delivered a frame and on promotion, so
//!    invariant 6 lives in one place.
//! 2. **Worker links.** The supervisor copies the shared frame into an `Arc<[u8]>` and delivers it in
//!    `WorkerEvent::Cooked { frame }`, present exactly when `reply.frame` is. Log lines arrive
//!    as `WorkerEvent::Log` (cut to 2 KiB); Core keeps the 2000-line [`LogRing`], not the
//!    supervisor. RSS arrives as `WorkerEvent::Rss`, added so Inspect can show it. `Exited` is
//!    always a link's last event. After `kill()` a link yields nothing and Core drops it, so
//!    the session never receives `Exited` for a worker it killed. A failed spawn becomes
//!    `WorkerExit::SpawnFailed`, added, and is fed back as `SessionEvent::Exited`.
//! 3. **Discovery is owned by the UI.** `ui/workbench/projects.rs` owns the `ProjectStore`
//!    and one discovery slot per project, filled by `project::discover_in_background`, added
//!    (thread `btv-wb-discover`). [`Core::open`] clones the `Discovery` and `Target`; opening
//!    again first shuts down the previous target's build, watch and workers. For an Adapter
//!    target Core calls `adapter::write_adapter` into `<cache_dir>/adapters` and builds the
//!    Module-tier target it returns.
//! 4. **Builds.** Core owns one `mpsc::channel::<BuildEvent>()` for its lifetime and hands a
//!    clone of the sender to each `build::start_build`. `poll` drains it and drops events
//!    whose `gen` is not the newest started generation (epoch tickets). Core sends
//!    `SessionEvent::BuildStarted { gen }`, added, when it starts a build; invariant 7 checks
//!    against it. Target dirs come from `build::target_dir_for(cache_dir, workspace_root)`.
//! 5. **Reload timing.** `SessionEvent::Staged` gains `trigger: Instant`, the time of the
//!    watch batch or `build_now` that started the build. "Reloaded in … s" and save→pixels in
//!    [`Timing`] both measure from it.
//! 6. **Status copy.** `session::Notice` is the one status-line enum, including the
//!    build-side notices Core raises (`Building`, `Compiling`, `FirstBuild`, `BuildFailed`).
//!    Its `Display` is the §9 copy and is implemented in the skeleton. Load-failure copy comes
//!    from the worker in `FromWorker::LoadFailed` and is shown as written.
//! 7. **Agent snapshot.** `ui/workbench/agent.rs::context_rows(&CoreView)` is pure. The
//!    Workbench refreshes one shared `Rc<RefCell<Vec<(String, String)>>>` with it at 4 Hz, and
//!    every project controller's `context_provider` reads that cell.
//! 8. **Platforms.** Linux and macOS share the worker protocol and supervisor. Linux uses
//!    sealed memfds and inotify, macOS uses POSIX shared memory and FSEvents.
//! 9. **Sizes.** `project::Preset` holds module-logical sizes and is persisted in
//!    `projects.json`. `Viewport`, `CookJob` and `RgbaFrame` dimensions are physical pixels;
//!    `ui/workbench/preview.rs::fit` converts and clamps each side to 4096, keeping aspect.
//! 10. **Reply checks.** `wire::validate_reply`, added, is the supervisor's whole reply check.
//!     It is pure and tested in `wire.rs`; NaN is allowed in state bits and refused in edits.
//! 11. **Cargo.** `updates::cargo_binary` is now `pub(crate)`, so [`WorkbenchConfig::for_desk`]
//!     uses the same cargo the self-update uses.
//! 12. **Staging.** Copying a debug library of 100 MB or more takes tens of milliseconds where the
//!     filesystem has no reflinks, so `stage::stage` runs on a short-lived `btv-wb-stage`
//!     thread. Its result comes back over a channel that `poll` drains; only the copy of the
//!     newest build of the open target is staged, and a late one is pruned.

pub mod adapter;
pub mod beam;
pub mod build;
pub mod canvas;
pub mod cargo_json;
pub mod editor;
pub mod fieldbook;
pub mod host;
pub mod node_bus;
pub mod pixels;
pub mod png;
pub mod project;
pub mod qoi;
pub mod session;
pub mod stage;
pub mod surface;
pub mod template;
pub mod watch;
pub mod wire;
pub mod worker;

use std::any::Any;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use self::build::{BuildEvent, BuildOutcome, BuildRequest};
use self::cargo_json::{Diagnostic, Level};
use self::host::{
    Deadlines, Launcher, ProcessLauncher, RgbaFrame, WorkerEvent, WorkerExit, WorkerId, WorkerLink,
    WorkerSpec,
};
use self::project::{Discovery, Target, Tier};
use self::session::{
    Cmd, Notice, ReloadOutcome, ReloadRecord, Session, SessionAction, SessionConfig, SessionEvent,
    SessionView, Viewport,
};
use self::stage::FileStamp;
use self::watch::Watcher;
use self::wire::WireEvent;

/// Where the Workbench keeps things and how it starts workers.
#[derive(Clone)]
pub struct WorkbenchConfig {
    /// The desk executable, launched with the worker flag.
    pub worker_exe: PathBuf,
    /// The cargo binary.
    pub cargo: PathBuf,
    /// `$BTV_DATA/workbench`: `projects.json` and `shots/`.
    pub data_dir: PathBuf,
    /// `$XDG_CACHE_HOME/btv/workbench`: `target/`, `stage/` and `adapters/`.
    pub cache_dir: PathBuf,
    /// Worker answer deadlines.
    pub deadlines: Deadlines,
    /// Worker resident-memory cap in bytes.
    pub rss_cap: u64,
    /// Starts workers; a fake in tests.
    pub launcher: Rc<dyn Launcher>,
}

impl WorkbenchConfig {
    /// Returns the desk's configuration for BTV data directory `btv_data`, with real workers.
    pub fn for_desk(btv_data: &Path) -> Self {
        let cache_root = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_default();
                home.join(".cache")
            });
        Self {
            #[cfg(target_os = "macos")]
            worker_exe: std::env::current_exe().expect("locate the Workbench executable"),
            #[cfg(not(target_os = "macos"))]
            worker_exe: PathBuf::from("/proc/self/exe"),
            cargo: cargo_binary(),
            data_dir: btv_data.join("workbench"),
            cache_dir: cache_root.join("btv").join("workbench"),
            deadlines: Deadlines::default(),
            rss_cap: host::DEFAULT_RSS_CAP,
            launcher: Rc::new(ProcessLauncher),
        }
    }
}

/// `cargo` from PATH, or rustup's default location when the session's PATH lacks it.
pub(crate) fn cargo_binary() -> PathBuf {
    if let Some(dir) = std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).find(|dir| dir.join("cargo").is_file()))
    {
        return dir.join("cargo");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join(".cargo/bin/cargo")
}

/// Returns the cargo binary the desk builds with: `cargo` on `PATH`, else `~/.cargo/bin/cargo`.
pub fn default_cargo() -> PathBuf {
    cargo_binary()
}

/// What one [`Core::poll`] produced.
#[derive(Clone, Debug, Default)]
pub struct CorePoll {
    /// The frame to publish, when the active worker produced one since the last poll.
    pub new_frame: Option<Arc<RgbaFrame>>,
    /// Whether anything the UI reads changed: build status, diagnostics, notices, session.
    pub changed: bool,
}

/// The newest build's progress and the last finished build's result.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildStatus {
    /// The newest started generation; 0 before any build.
    pub gen: u64,
    /// Whether a build is running.
    pub running: bool,
    /// The latest unit cargo finished, for "Compiling gedk…".
    pub unit: Option<String>,
    /// Completed Cargo artifact events, including reused dependencies.
    pub completed_units: usize,
    /// Whether the running build is the first in its target dir, which compiles gedk.
    pub first: bool,
    /// When the running build started.
    pub started_at: Option<Instant>,
    /// The last finished build.
    pub last: Option<BuildSummary>,
    /// The last failed build's cargo stderr, shown when it produced no diagnostics.
    pub stderr_tail: String,
}

/// The result of one finished build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildSummary {
    /// The generation.
    pub gen: u64,
    /// Whether it produced an artifact.
    pub ok: bool,
    /// Error diagnostics.
    pub errors: usize,
    /// Warning diagnostics.
    pub warnings: usize,
    /// Wall time in milliseconds.
    pub ms: u64,
}

/// The most log lines kept.
pub const LOG_LINES: usize = 2000;

/// One line of the Log tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogLine {
    /// A line the module wrote.
    Module(String),
    /// "— build 14 —", written when build 14 becomes active.
    Separator { gen: u64 },
}

/// The module log: the last [`LOG_LINES`] lines across every worker.
#[derive(Clone, Debug, Default)]
pub struct LogRing {
    lines: VecDeque<LogLine>,
    total: u64,
}

impl LogRing {
    /// Appends a line, dropping the oldest past [`LOG_LINES`].
    pub fn push(&mut self, line: LogLine) {
        if self.lines.len() == LOG_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
        self.total += 1;
    }

    /// Returns the kept lines, oldest first.
    pub fn lines(&self) -> &VecDeque<LogLine> {
        &self.lines
    }

    /// Returns how many lines were ever pushed.
    pub fn total(&self) -> u64 {
        self.total
    }
}

/// The most cook samples [`Timing`] keeps.
pub const TIMING_SAMPLES: usize = 120;

/// One cook's timings.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CookSample {
    /// Module preparation.
    pub preparation_ms: f64,
    /// Render and readback.
    pub render_readback_ms: f64,
    /// Pixel conversion in the worker.
    pub convert_ms: f64,
    /// Send to reply, as the supervisor measured it.
    pub round_trip_ms: f64,
}

/// Which [`CookSample`] field a percentile reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimingField {
    /// `preparation_ms`.
    Preparation,
    /// `render_readback_ms`.
    Readback,
    /// `convert_ms`.
    Convert,
    /// `round_trip_ms`.
    RoundTrip,
}

/// Cook timings for Inspect and the status line.
#[derive(Clone, Debug, Default)]
pub struct Timing {
    samples: VecDeque<CookSample>,
    frames: VecDeque<Instant>,
    /// The last finished build's wall time.
    pub last_build_ms: Option<u64>,
    /// Trigger to first published frame of the last reload.
    pub save_to_pixels_ms: Option<u64>,
}

/// The most publish instants [`Timing`] keeps for the frame rate.
const FRAME_TIMES: usize = 240;

impl Timing {
    /// Records one cook, keeping the last [`TIMING_SAMPLES`]. `frame_at` is when a frame was
    /// published from it, if one was.
    pub fn record(&mut self, s: CookSample, frame_at: Option<Instant>) {
        if self.samples.len() >= TIMING_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
        if let Some(t) = frame_at {
            if self.frames.len() >= FRAME_TIMES {
                self.frames.pop_front();
            }
            self.frames.push_back(t);
        }
    }

    /// Returns the `p`th percentile (0.0..=1.0, nearest rank) of `f`, or `None` with no
    /// samples.
    pub fn percentile(&self, f: TimingField, p: f64) -> Option<f64> {
        let mut v: Vec<f64> = self
            .samples
            .iter()
            .map(|s| match f {
                TimingField::Preparation => s.preparation_ms,
                TimingField::Readback => s.render_readback_ms,
                TimingField::Convert => s.convert_ms,
                TimingField::RoundTrip => s.round_trip_ms,
            })
            .filter(|x| x.is_finite())
            .collect();
        if v.is_empty() {
            return None;
        }
        v.sort_by(f64::total_cmp);
        let p = if p.is_nan() { 0.0 } else { p.clamp(0.0, 1.0) };
        let rank = ((p * v.len() as f64).ceil() as usize).clamp(1, v.len());
        Some(v[rank - 1])
    }

    /// Returns frames published in the second before `now`.
    pub fn fps(&self, now: Instant) -> f64 {
        self.frames
            .iter()
            .filter(|t| {
                now.checked_duration_since(**t)
                    .is_some_and(|d| d < Duration::from_secs(1))
            })
            .count() as f64
    }

    /// Returns how many cooks are kept.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Returns true before the first cook is recorded.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

/// Everything the UI reads from [`Core`], borrowed.
#[derive(Clone, Copy)]
pub struct CoreView<'a> {
    /// The session's view.
    pub session: &'a SessionView,
    /// The open project, if any.
    pub discovery: Option<&'a Discovery>,
    /// The open target as the user chose it (an Adapter stays an Adapter here).
    pub target: Option<&'a Target>,
    /// Build progress and result.
    pub build: &'a BuildStatus,
    /// The newest finished build's diagnostics, at most 500, errors and warnings mixed.
    pub diagnostics: &'a [Diagnostic],
    /// The module log.
    pub log: &'a LogRing,
    /// Cook and reload timings.
    pub timing: &'a Timing,
    /// The active worker's last RSS sample in bytes.
    pub rss: Option<u64>,
    /// The status line's notice, if any.
    pub notice: Option<&'a Notice>,
}

/// How long a cancelled build may take to report before its rerun starts anyway.
const RERUN_GRACE: Duration = Duration::from_secs(5);
/// The longest [`Core::shutdown`] waits for killed workers to be reaped.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(1);
/// The most events taken from one worker per poll, so a flood cannot stall the UI thread.
const EVENTS_PER_POLL: usize = 8192;

/// The build, watch and staging operations [`Core`] runs. The real one calls cargo, inotify
/// and the filesystem; tests substitute a fake so Core runs without any of them.
pub(crate) trait Toolchain {
    /// Starts `req`, sending its events to `tx`, and returns a function that cancels it.
    fn start_build(&self, req: BuildRequest, tx: mpsc::Sender<BuildEvent>) -> Box<dyn Fn()>;
    /// Starts watching `roots` and returns a guard that stops the watch when dropped, and the
    /// receiver of debounced change batches.
    fn watch(&self, roots: Vec<PathBuf>) -> (Box<dyn Any>, mpsc::Receiver<()>);
    /// Returns the stamp of a built artifact.
    fn stamp(&self, artifact: &Path) -> io::Result<FileStamp>;
    /// Copies `job.artifact` into `job.dir` as build `job.gen` of `job.pkg` without blocking
    /// the caller, and sends the staged path or the error to `tx`. Sends exactly once.
    fn start_stage(&self, job: StageJob, tx: mpsc::Sender<StageDone>);
    /// Removes every staged file in `dir` that is not in `keep`.
    fn prune(&self, dir: &Path, keep: &[PathBuf]);
    /// Removes stage directories left by desks that are no longer running.
    fn sweep_stale(&self, cache_dir: &Path);
    /// Writes the adapter crate for an Adapter target and returns its Module-tier target.
    fn write_adapter(&self, d: &Discovery, t: &Target, dir: &Path) -> io::Result<Target>;
    /// Removes this desk's stage directory.
    fn remove_stage(&self, dir: &Path);
    /// Returns true when `target_dir` has never been built into, so gedk compiles.
    fn is_first_build(&self, target_dir: &Path) -> bool;
}

/// The real [`Toolchain`].
#[derive(Default)]
struct CargoToolchain(crate::wake::Wake);

impl Toolchain for CargoToolchain {
    fn start_build(&self, req: BuildRequest, tx: mpsc::Sender<BuildEvent>) -> Box<dyn Fn()> {
        let handle = build::start_waking(req, self.0.wrap(tx));
        Box::new(move || handle.cancel())
    }

    fn watch(&self, roots: Vec<PathBuf>) -> (Box<dyn Any>, mpsc::Receiver<()>) {
        let (watcher, rx) = Watcher::start_waking(roots, watch::DEBOUNCE, self.0.clone());
        (Box::new(watcher), rx)
    }

    fn stamp(&self, artifact: &Path) -> io::Result<FileStamp> {
        stage::stamp(artifact)
    }

    fn start_stage(&self, job: StageJob, tx: mpsc::Sender<StageDone>) {
        let gen = job.gen;
        let tx = self.0.wrap(tx);
        let fallback = tx.clone();
        let spawned = std::thread::Builder::new()
            .name("btv-wb-stage".into())
            .spawn(move || {
                let result = stage::stage(&job.artifact, &job.dir, &job.pkg, job.gen);
                // A dropped Core no longer wants the copy; its stage directory goes with it.
                let _ = tx.send(StageDone { gen, result });
            });
        if let Err(e) = spawned {
            let _ = fallback.send(StageDone {
                gen,
                result: Err(e),
            });
        }
    }

    fn prune(&self, dir: &Path, keep: &[PathBuf]) {
        stage::prune(dir, keep);
    }

    fn sweep_stale(&self, cache_dir: &Path) {
        stage::sweep_stale(cache_dir);
    }

    fn write_adapter(&self, d: &Discovery, t: &Target, dir: &Path) -> io::Result<Target> {
        adapter::write_adapter(d, t, dir)
    }

    fn remove_stage(&self, dir: &Path) {
        if let Err(e) = std::fs::remove_dir_all(dir) {
            if e.kind() != io::ErrorKind::NotFound {
                eprintln!(
                    "btv-app: workbench: could not remove {}: {e}",
                    dir.display()
                );
            }
        }
    }

    fn is_first_build(&self, target_dir: &Path) -> bool {
        !target_dir.exists()
    }
}

/// One staging copy for [`Toolchain::start_stage`].
pub(crate) struct StageJob {
    artifact: PathBuf,
    dir: PathBuf,
    pkg: String,
    gen: u64,
}

/// A finished staging copy: the staged path of build `gen`, or why it could not be staged.
pub(crate) struct StageDone {
    gen: u64,
    result: io::Result<PathBuf>,
}

/// The staging copy whose result Core still wants.
struct PendingStage {
    gen: u64,
    stamp: Option<FileStamp>,
    trigger: Instant,
}

/// The build in progress.
struct RunningBuild {
    gen: u64,
    cancel: Box<dyn Fn()>,
}

/// A build requested while another was running: it starts once the cancelled one reports.
#[derive(Clone, Copy)]
struct Rerun {
    trigger: Instant,
    since: Instant,
}

/// The Workbench driver. Lives on the UI thread; every method returns quickly.
pub struct Core {
    cfg: WorkbenchConfig,
    tools: Box<dyn Toolchain>,
    session: Session,
    links: HashMap<WorkerId, Box<dyn WorkerLink>>,
    frames: HashMap<WorkerId, Arc<RgbaFrame>>,
    rss_by: HashMap<WorkerId, u64>,
    /// Each worker's accessibility tree, while [`Core::set_a11y_mirror`] is on.
    a11y_by: HashMap<WorkerId, Rc<[wire::A11yNode]>>,
    mirror_a11y: bool,
    wake: crate::wake::Wake,
    build_tx: mpsc::Sender<BuildEvent>,
    build_rx: mpsc::Receiver<BuildEvent>,
    build: Option<RunningBuild>,
    rerun: Option<Rerun>,
    /// When the save or request behind the running build happened.
    build_trigger: Option<Instant>,
    watcher: Option<(Box<dyn Any>, mpsc::Receiver<()>)>,
    discovery: Option<Discovery>,
    target: Option<Target>,
    /// What actually builds: the target itself, or its adapter.
    built: Option<Target>,
    status: BuildStatus,
    diagnostics: Vec<Diagnostic>,
    /// The running build's diagnostics, shown once it finishes.
    pending_diags: Vec<Diagnostic>,
    log: LogRing,
    timing: Timing,
    rss: Option<u64>,
    notice: Option<Notice>,
    stage_dir: PathBuf,
    staged: BTreeMap<u64, PathBuf>,
    /// The artifact stamp of each staged build, so a fresh build is skipped only when its
    /// artifact is the one already running or loading.
    stamps: BTreeMap<u64, FileStamp>,
    stage_tx: mpsc::Sender<StageDone>,
    stage_rx: mpsc::Receiver<StageDone>,
    /// Staging copies started and not yet reported, wanted or not.
    stages_out: usize,
    /// The copy of the newest build of the open target, while it runs.
    pending_stage: Option<PendingStage>,
    /// Staged files wait to be removed until no copy is in flight, since a prune deletes a
    /// copy's temporary file too.
    prune_due: bool,
    /// The newest published frame the UI has not taken yet.
    pending_frame: Option<Arc<RgbaFrame>>,
    appearance: Option<WireEvent>,
    inspect: Option<(WorkerId, u64, f32, f32)>,
    inspected: Option<(u64, wire::PanelHit)>,
    publishes: u64,
    changed: bool,
    seen_gen_running: Option<u64>,
    seen_reloads: u64,
    last_cook_error: Option<String>,
    visible: bool,
    focused: bool,
    viewport: Option<Viewport>,
    shut: bool,
    offline: bool,
    node_bus_sock: Option<PathBuf>,
}

impl Core {
    /// Returns an idle Core. Sweeps stale stage directories of dead desks.
    pub fn new(cfg: WorkbenchConfig) -> Self {
        Self::new_waking(cfg, Default::default())
    }

    pub(crate) fn new_waking(cfg: WorkbenchConfig, wake: crate::wake::Wake) -> Self {
        let mut core = Self::with_toolchain(cfg, Box::new(CargoToolchain(wake.clone())));
        core.wake = wake;
        core
    }

    /// Returns an idle Core that builds, watches and stages through `tools`.
    pub(crate) fn with_toolchain(cfg: WorkbenchConfig, tools: Box<dyn Toolchain>) -> Self {
        tools.sweep_stale(&cfg.cache_dir);
        // Each Core prunes and removes its entire directory. Sibling sections in one
        // process can share Cargo artifacts but must never remove each other's modules.
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_STAGE: AtomicU64 = AtomicU64::new(1);
        let stage_dir = stage::stage_dir(&cfg.cache_dir)
            .join(NEXT_STAGE.fetch_add(1, Ordering::Relaxed).to_string());
        let (build_tx, build_rx) = mpsc::channel();
        let (stage_tx, stage_rx) = mpsc::channel();
        Self {
            cfg,
            tools,
            session: Session::new(SessionConfig::default()),
            links: HashMap::new(),
            frames: HashMap::new(),
            rss_by: HashMap::new(),
            a11y_by: HashMap::new(),
            mirror_a11y: false,
            wake: Default::default(),
            build_tx,
            build_rx,
            build: None,
            rerun: None,
            build_trigger: None,
            watcher: None,
            discovery: None,
            target: None,
            built: None,
            status: BuildStatus::default(),
            diagnostics: Vec::new(),
            pending_diags: Vec::new(),
            log: LogRing::default(),
            timing: Timing::default(),
            rss: None,
            notice: None,
            stage_dir,
            staged: BTreeMap::new(),
            stamps: BTreeMap::new(),
            stage_tx,
            stage_rx,
            stages_out: 0,
            pending_stage: None,
            prune_due: false,
            pending_frame: None,
            appearance: None,
            inspect: None,
            inspected: None,
            publishes: 0,
            changed: false,
            seen_gen_running: None,
            seen_reloads: 0,
            last_cook_error: None,
            visible: false,
            focused: false,
            viewport: None,
            shut: false,
            offline: false,
            node_bus_sock: None,
        }
    }

    /// Enables or disables `--offline` on Cargo builds (enforces the offline-only crate rail).
    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
    }

    /// Sets the Workbench Node Bus Unix socket path propagated as `BTV_NODE_BUS_SOCK` to workers.
    pub fn set_node_bus_sock(&mut self, path: Option<PathBuf>) {
        self.node_bus_sock = path;
    }

    /// Returns the configuration.
    pub fn config(&self) -> &WorkbenchConfig {
        &self.cfg
    }

    /// Opens `target` of `project`: shuts down whatever was open, starts watching
    /// `project.watch_roots`, and starts the first build.
    pub fn open(&mut self, project: &Discovery, target: &Target) {
        self.close_target(Instant::now());
        self.shut = false;
        self.discovery = Some(project.clone());
        self.target = Some(target.clone());
        self.changed = true;
        let built = match &target.tier {
            Tier::Module => Ok(target.clone()),
            Tier::Adapter { .. } | Tier::Sandbox { .. } | Tier::View { .. } => {
                self.tools
                    .write_adapter(project, target, &self.cfg.cache_dir.join("adapters"))
            }
        };
        match built {
            Ok(t) => self.built = Some(t),
            Err(e) => {
                eprintln!(
                    "btv-app: workbench: could not write the adapter for {}: {e}",
                    target.package
                );
                self.status.stderr_tail = format!("The adapter crate could not be written: {e}");
                self.status.last = Some(BuildSummary {
                    gen: 0,
                    ok: false,
                    errors: 0,
                    warnings: 0,
                    ms: 0,
                });
                self.notice = Some(Notice::BuildFailed {
                    errors: 0,
                    running: None,
                });
                return;
            }
        }
        self.watcher = Some(self.tools.watch(project.watch_roots.clone()));
        self.start_build(Instant::now());
    }

    /// Starts a build now, cancelling a running one. Does nothing when nothing is open.
    pub fn build_now(&mut self) {
        self.request_build(Instant::now());
    }

    /// Forwards one input event, in module-logical coordinates.
    pub fn input(&mut self, e: WireEvent) {
        self.feed(SessionEvent::Input(e), Instant::now());
    }

    /// The same appearance goes to new workers on their first cook and to the
    /// active panel when the desktop changes. An app's own theme still wins.
    pub(crate) fn set_appearance(&mut self, dark: bool, high_contrast: bool) {
        let event = WireEvent {
            kind: wire::kind::APPEARANCE,
            code: u32::from(dark) | (u32::from(high_contrast) << 1),
            ..Default::default()
        };
        if self.appearance.as_ref() != Some(&event) {
            self.appearance = Some(event.clone());
            if self.session.view().active.is_some() {
                self.input(event);
            }
        }
    }

    /// Request a single hit on the active instance. No mouse event reaches the app.
    pub fn inspect_at(&mut self, id: u64, (x, y): (f32, f32)) {
        if let Some(worker) = self.session.view().active {
            self.inspect = Some((worker, id, x, y));
            self.feed(SessionEvent::RequestCook, Instant::now());
        }
    }

    /// Asks every worker of this target for its accessibility tree whenever it changes,
    /// so the desk can mirror the module's controls for assistive technology.
    pub fn set_a11y_mirror(&mut self, on: bool) {
        self.mirror_a11y = on;
        if !on {
            self.a11y_by.clear();
        }
    }

    /// The running module's accessibility tree, in module coordinates, when mirrored.
    pub fn a11y_tree(&self) -> Option<Rc<[wire::A11yNode]>> {
        let active = self.session.view().active?;
        self.a11y_by.get(&active).cloned()
    }

    /// Take the latest completed inspection and its request id.
    pub fn take_inspected(&mut self) -> Option<(u64, wire::PanelHit)> {
        self.inspected.take()
    }

    /// Reports whether a pointer button is held over the preview.
    pub fn pointer_held(&mut self, b: bool) {
        self.feed(SessionEvent::PointerHeld(b), Instant::now());
    }

    /// Sets the module frame size in physical pixels and its scale.
    pub fn set_viewport(&mut self, w: u32, h: u32, scale: f32) {
        self.viewport = Some(Viewport {
            width: w,
            height: h,
            scale,
        });
        self.feed(
            SessionEvent::Viewport {
                width: w,
                height: h,
                scale,
            },
            Instant::now(),
        );
    }

    /// Reports preview keyboard focus.
    pub fn set_focus(&mut self, f: bool) {
        self.focused = f;
        self.feed(SessionEvent::Focus(f), Instant::now());
    }

    /// Reports whether the tab is visible.
    pub fn set_visible(&mut self, v: bool) {
        self.visible = v;
        self.feed(SessionEvent::Visible(v), Instant::now());
    }

    /// Runs a user command.
    pub fn command(&mut self, c: Cmd) {
        self.feed(SessionEvent::Command(c), Instant::now());
    }

    /// Requests one immediate cook on the active worker after BEAM Node Bus activity so
    /// incoming pub/sub deliveries and RPC replies render live without waiting for pointer input.
    pub fn poke_bus(&mut self) {
        self.feed(SessionEvent::BusActivity, Instant::now());
    }

    pub(crate) fn rerun_deadline(&self) -> Option<Instant> {
        self.rerun.map(|r| r.since + RERUN_GRACE)
    }

    pub(crate) fn needs_poll(&self) -> bool {
        self.changed || self.session.input_due()
    }

    pub(crate) fn cook_deadline(&self, now: Instant) -> Option<Instant> {
        self.session.cook_deadline(now)
    }

    pub(crate) fn pending(&self) -> bool {
        self.build.is_some() || self.stages_out != 0 || self.session.pending()
    }

    /// Drains watch batches, build events and worker events, runs the session with a `Tick`,
    /// and carries out its actions.
    pub fn poll(&mut self, now: Instant) -> CorePoll {
        self.drain(now, true)
    }

    pub(crate) fn drain(&mut self, now: Instant, tick: bool) -> CorePoll {
        self.poll_watch(now);
        if let Some(r) = self.rerun {
            // A cancelled cargo that never reports must not hold the next build back.
            if now.saturating_duration_since(r.since) >= RERUN_GRACE {
                self.start_build(r.trigger);
            }
        }
        self.poll_builds(now);
        self.poll_stages(now);
        self.poll_workers(now);
        if self.visible && (tick || self.session.input_due()) {
            self.feed(SessionEvent::Tick, now);
        }
        CorePoll {
            // A reply can race with hide. Keep its frame until a sink returns.
            new_frame: self.pending_frame.take_if(|_| self.visible),
            changed: std::mem::take(&mut self.changed),
        }
    }

    /// Returns everything the UI reads.
    pub fn view(&self) -> CoreView<'_> {
        CoreView {
            session: self.session.view(),
            discovery: self.discovery.as_ref(),
            target: self.target.as_ref(),
            build: &self.status,
            diagnostics: &self.diagnostics,
            log: &self.log,
            timing: &self.timing,
            rss: self.rss,
            notice: self.notice.as_ref(),
        }
    }

    /// Cancels the build, stops the watch, kills every worker and lets staging copies finish
    /// (waiting at most 1 s in total), removes this desk's stage directory, and closes the
    /// target, so building, restarting and input do nothing until the next [`Core::open`].
    /// Safe to call twice.
    pub fn shutdown(&mut self) {
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        // Closing also drops the session; a kept one would cook a killed worker forever and
        // let F5 rebuild a project the user removed.
        self.close_target(deadline);
        self.wait_for_stages(deadline);
        if !self.shut {
            self.tools.remove_stage(&self.stage_dir);
            self.shut = true;
        }
    }

    /// Waits until `deadline` for staging copies in flight, so none writes into the stage
    /// directory after it is removed. Their results are stale by now.
    fn wait_for_stages(&mut self, deadline: Instant) {
        while self.stages_out > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.stage_rx.recv_timeout(left) {
                Ok(_) => self.stages_out -= 1,
                Err(_) => break,
            }
        }
    }

    // ---- building -----------------------------------------------------------------------

    /// Shuts down the open target's build, watch and workers, waiting until `deadline` for
    /// the workers to be reaped, and starts a fresh session that keeps what the UI last
    /// reported.
    fn close_target(&mut self, deadline: Instant) {
        if let Some(b) = self.build.take() {
            (b.cancel)();
        }
        self.rerun = None;
        self.watcher = None;
        self.kill_all(deadline);
        self.session = Session::new(SessionConfig::default());
        let now = Instant::now();
        if let Some(v) = self.viewport {
            self.feed(
                SessionEvent::Viewport {
                    width: v.width,
                    height: v.height,
                    scale: v.scale,
                },
                now,
            );
        }
        self.feed(SessionEvent::Focus(self.focused), now);
        self.feed(SessionEvent::Visible(self.visible), now);
        // The build counter keeps rising, so a late event of the old target never matches.
        self.status = BuildStatus {
            gen: self.status.gen,
            ..BuildStatus::default()
        };
        self.diagnostics.clear();
        self.pending_diags.clear();
        self.timing = Timing::default();
        self.rss = None;
        self.notice = None;
        self.pending_frame = None;
        self.inspect = None;
        self.inspected = None;
        self.pending_stage = None;
        self.stamps.clear();
        self.seen_gen_running = None;
        self.seen_reloads = 0;
        self.last_cook_error = None;
        if !self.staged.is_empty() {
            self.staged.clear();
            self.tools.prune(&self.stage_dir, &[]);
        }
        self.discovery = None;
        self.target = None;
        self.built = None;
    }

    /// Kills every worker and waits until `deadline` for all of them to be reaped. A deadline
    /// already past does not wait: the supervisors reap them.
    fn kill_all(&mut self, deadline: Instant) {
        let mut links: Vec<Box<dyn WorkerLink>> = self.links.drain().map(|(_, l)| l).collect();
        for link in &mut links {
            link.kill();
        }
        while links.iter().any(|l| !l.is_gone()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.frames.clear();
        self.rss_by.clear();
        self.a11y_by.clear();
    }

    /// Starts a build for a save or request at `trigger`, or queues it behind the running one.
    fn request_build(&mut self, trigger: Instant) {
        if self.built.is_none() {
            return;
        }
        match &self.build {
            Some(b) => {
                // Cargo holds the target dir lock until the cancelled build exits, so the
                // next build starts once it has reported.
                (b.cancel)();
                let since = self.rerun.map_or_else(Instant::now, |r| r.since);
                self.rerun = Some(Rerun { trigger, since });
            }
            None => self.start_build(trigger),
        }
    }

    fn start_build(&mut self, trigger: Instant) {
        let (Some(d), Some(t)) = (self.discovery.as_ref(), self.built.as_ref()) else {
            return;
        };
        if let Some(b) = self.build.take() {
            (b.cancel)();
        }
        let gen = self.status.gen + 1;
        // Sandboxes share a target dir keyed by their gedk checkout so new sandboxes
        // reuse the warm gedk build instead of recompiling from scratch.
        let target_key = match self.target.as_ref().map(|t| &t.tier) {
            Some(Tier::Sandbox { .. }) => t.ok_dir.as_deref().or(d.ok_dir.as_deref()).unwrap_or(&d.workspace_root),
            _ => &d.workspace_root,
        };
        let target_dir = build::target_dir_for(&self.cfg.cache_dir, target_key);
        // An adapter is its own workspace; its relative paths are relative to it.
        let workspace_root = match self.target.as_ref().map(|t| &t.tier) {
            Some(Tier::Adapter { .. } | Tier::Sandbox { .. } | Tier::View { .. }) => t
                .manifest
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| d.workspace_root.clone()),
            _ => d.workspace_root.clone(),
        };
        let first = self.tools.is_first_build(&target_dir);
        let req = BuildRequest {
            gen,
            manifest: t.manifest.clone(),
            package: t.package.clone(),
            lib_name: t.lib_name.clone(),
            target_dir,
            workspace_root,
            cargo: self.cfg.cargo.clone(),
            offline: self.offline,
        };
        let name = self
            .session
            .view()
            .module
            .as_ref()
            .map(|m| m.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| self.target.as_ref().map(Target::slug))
            .unwrap_or_default();
        let cancel = self.tools.start_build(req, self.build_tx.clone());
        let now = Instant::now();
        self.build = Some(RunningBuild { gen, cancel });
        self.rerun = None;
        // A copy of an older build still in flight is stale now; the session would refuse it.
        self.pending_stage = None;
        self.build_trigger = Some(trigger);
        self.pending_diags.clear();
        self.status.gen = gen;
        self.status.running = true;
        self.status.unit = None;
        self.status.completed_units = 0;
        self.status.first = first;
        self.status.started_at = Some(now);
        self.notice = Some(if first {
            Notice::FirstBuild
        } else {
            Notice::Building { name }
        });
        self.changed = true;
        self.feed(SessionEvent::BuildStarted { gen }, now);
    }

    fn poll_watch(&mut self, now: Instant) {
        let mut batch = false;
        if let Some((_, rx)) = &self.watcher {
            while rx.try_recv().is_ok() {
                batch = true;
            }
        }
        if batch {
            self.request_build(now);
        }
    }

    fn poll_builds(&mut self, now: Instant) {
        while let Ok(ev) = self.build_rx.try_recv() {
            let gen = match &ev {
                BuildEvent::Started { gen }
                | BuildEvent::Unit { gen, .. }
                | BuildEvent::Diagnostic { gen, .. }
                | BuildEvent::Finished { gen, .. } => *gen,
            };
            // Epoch tickets: only the newest started build is listened to.
            if gen != self.status.gen || self.build.as_ref().map(|b| b.gen) != Some(gen) {
                continue;
            }
            self.changed = true;
            match ev {
                BuildEvent::Started { .. } => {}
                BuildEvent::Unit { name, .. } => {
                    if !self.status.first {
                        self.notice = Some(Notice::Compiling { unit: name.clone() });
                    }
                    self.status.completed_units += 1;
                    self.status.unit = Some(name);
                }
                BuildEvent::Diagnostic { diag, .. } => {
                    cargo_json::push_unique(&mut self.pending_diags, diag);
                }
                BuildEvent::Finished { outcome, ms, .. } => {
                    self.finish_build(gen, outcome, ms, now)
                }
            }
        }
    }

    fn finish_build(&mut self, gen: u64, outcome: BuildOutcome, ms: u64, now: Instant) {
        self.build = None;
        self.status.running = false;
        self.status.started_at = None;
        self.timing.last_build_ms = Some(ms);
        let result = match &outcome {
            BuildOutcome::Built { fresh: true, .. } => "up to date",
            BuildOutcome::Built { .. } => "built",
            BuildOutcome::Failed { .. } => "failed",
            BuildOutcome::Cancelled => "cancelled",
            BuildOutcome::SpawnError(_) => "could not start",
        };
        let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() % 86400;
        self.log.push(LogLine::Module(format!("{:02}:{:02}:{:02} UTC · #{gen} {result} · {ms} ms",seconds/3600,seconds/60%60,seconds%60)));
        if let Some(r) = self.rerun.take() {
            // The sources changed after this build started; its result is already stale.
            self.start_build(r.trigger);
            return;
        }
        let count =
            |diags: &[Diagnostic], level: Level| diags.iter().filter(|d| d.level == level).count();
        let warnings = count(&self.pending_diags, Level::Warning);
        let diag_errors = count(&self.pending_diags, Level::Error);
        let running = self.session.view().gen_running;
        match outcome {
            BuildOutcome::Built { artifact, fresh } => {
                self.diagnostics = std::mem::take(&mut self.pending_diags);
                self.status.stderr_tail.clear();
                self.status.last = Some(BuildSummary {
                    gen,
                    ok: true,
                    errors: 0,
                    warnings,
                    ms,
                });
                self.clear_build_notice();
                self.stage_build(gen, &artifact, fresh, now);
            }
            BuildOutcome::Failed {
                errors,
                stderr_tail,
            } => {
                self.diagnostics = std::mem::take(&mut self.pending_diags);
                self.status.stderr_tail = stderr_tail;
                let errors = errors.max(diag_errors);
                self.status.last = Some(BuildSummary {
                    gen,
                    ok: false,
                    errors,
                    warnings,
                    ms,
                });
                self.notice = Some(Notice::BuildFailed { errors, running });
            }
            BuildOutcome::Cancelled => {
                self.pending_diags.clear();
                self.clear_build_notice();
            }
            BuildOutcome::SpawnError(e) => {
                eprintln!("btv-app: workbench: cargo could not start: {e}");
                self.pending_diags.clear();
                self.status.stderr_tail = format!("Cargo could not start: {e}");
                self.status.last = Some(BuildSummary {
                    gen,
                    ok: false,
                    errors: 0,
                    warnings: 0,
                    ms,
                });
                self.notice = Some(Notice::BuildFailed { errors: 0, running });
            }
        }
    }

    fn clear_build_notice(&mut self) {
        if matches!(
            self.notice,
            Some(Notice::Building { .. } | Notice::Compiling { .. } | Notice::FirstBuild)
        ) {
            self.notice = None;
        }
    }

    /// Starts staging a finished build off the UI thread; [`Core::poll`] hands it to the
    /// session once the copy lands. Skipped when cargo relinked nothing and the same
    /// artifact already runs or loads.
    fn stage_build(&mut self, gen: u64, artifact: &Path, fresh: bool, now: Instant) {
        let stamp = self.tools.stamp(artifact).ok();
        if fresh && stamp.is_some_and(|s| self.runs_stamp(s)) {
            return;
        }
        let Some(pkg) = self.built.as_ref().map(|t| t.package.clone()) else {
            return;
        };
        self.pending_stage = Some(PendingStage {
            gen,
            stamp,
            trigger: self.build_trigger.unwrap_or(now),
        });
        self.stages_out += 1;
        let job = StageJob {
            artifact: artifact.to_path_buf(),
            dir: self.stage_dir.clone(),
            pkg,
            gen,
        };
        self.tools.start_stage(job, self.stage_tx.clone());
    }

    /// Returns true when the artifact with `stamp` is the build the active worker runs or
    /// the candidate loads. Comparing with the last staged stamp instead would skip a build
    /// whose candidate was dropped or failed, so its code would never run.
    fn runs_stamp(&self, stamp: FileStamp) -> bool {
        let v = self.session.view();
        v.active
            .and(v.gen_running)
            .into_iter()
            .chain(v.candidate.as_ref().map(|c| c.gen))
            .any(|g| self.stamps.get(&g) == Some(&stamp))
    }

    /// Takes finished staging copies and hands the wanted one to the session.
    fn poll_stages(&mut self, now: Instant) {
        while let Ok(done) = self.stage_rx.try_recv() {
            self.stages_out = self.stages_out.saturating_sub(1);
            let gen = done.gen;
            let Some(p) = self.pending_stage.take_if(|p| p.gen == gen) else {
                // A newer build started or the target closed: the copy is stale.
                self.prune_due |= done.result.is_ok();
                continue;
            };
            self.changed = true;
            match done.result {
                Ok(path) => {
                    if let Some(s) = p.stamp {
                        self.stamps.insert(gen, s);
                    }
                    self.staged.insert(gen, path.clone());
                    let trigger = p.trigger;
                    self.feed(SessionEvent::Staged { gen, path, trigger }, now);
                }
                Err(e) => {
                    eprintln!("btv-app: workbench: could not stage build {gen}: {e}");
                    self.status.stderr_tail = format!("The build could not be staged: {e}");
                    if let Some(last) = self.status.last.as_mut() {
                        last.ok = false;
                    }
                    self.notice = Some(Notice::BuildFailed {
                        errors: 0,
                        running: self.session.view().gen_running,
                    });
                }
            }
        }
        self.prune_stage();
    }

    /// Keeps the staged copies of the running build and the candidate, and removes the rest
    /// once no copy is in flight.
    fn prune_stage(&mut self) {
        let v = self.session.view();
        let keep_gens: Vec<u64> = v
            .gen_running
            .into_iter()
            .chain(v.candidate.as_ref().map(|c| c.gen))
            .collect();
        let before = self.staged.len();
        self.staged.retain(|g, _| keep_gens.contains(g));
        self.stamps.retain(|g, _| keep_gens.contains(g));
        self.prune_due |= self.staged.len() != before;
        if self.prune_due && self.stages_out == 0 {
            self.prune_due = false;
            let keep: Vec<PathBuf> = self.staged.values().cloned().collect();
            self.tools.prune(&self.stage_dir, &keep);
        }
    }

    // ---- workers ------------------------------------------------------------------------

    fn poll_workers(&mut self, now: Instant) {
        let mut events = Vec::new();
        for (id, link) in self.links.iter_mut() {
            for i in 0..EVENTS_PER_POLL {
                let Some(ev) = link.try_recv() else { break };
                events.push((*id, ev));
                if i + 1 == EVENTS_PER_POLL {
                    self.wake.signal();
                }
            }
        }
        for (id, ev) in events {
            // An earlier event in this batch may have killed the worker.
            if !self.links.contains_key(&id) {
                continue;
            }
            match ev {
                WorkerEvent::Loaded(info) => {
                    self.changed = true;
                    self.feed(SessionEvent::Loaded { w: id, info }, now);
                }
                WorkerEvent::Cooked {
                    reply,
                    frame,
                    round_trip_ms,
                } => {
                    self.changed = true;
                    self.worker_cooked(id, reply, frame, round_trip_ms, now);
                }
                WorkerEvent::Log(line) => {
                    self.changed = true;
                    self.log.push(LogLine::Module(line));
                }
                WorkerEvent::Rss(bytes) => {
                    if self.rss_by.insert(id, bytes) != Some(bytes) {
                        self.changed = true;
                    }
                }
                WorkerEvent::Exited(exit) => {
                    self.changed = true;
                    self.links.remove(&id);
                    self.frames.remove(&id);
                    self.rss_by.remove(&id);
                    self.a11y_by.remove(&id);
                    self.feed(SessionEvent::Exited { w: id, exit }, now);
                }
            }
        }
        let active = self.session.view().active;
        self.rss = active.and_then(|w| self.rss_by.get(&w).copied());
    }

    fn worker_cooked(
        &mut self,
        id: WorkerId,
        reply: wire::CookReply,
        frame: Option<Arc<RgbaFrame>>,
        round_trip_ms: f64,
        now: Instant,
    ) {
        if !reply.ok {
            if let Some(err) = &reply.error {
                // A module that fails every cook would otherwise fill the log with one line.
                if self.last_cook_error.as_deref() != Some(err.as_str()) {
                    self.log
                        .push(LogLine::Module(format!("Cook failed: {err}")));
                    self.last_cook_error = Some(err.clone());
                }
            }
        } else {
            self.last_cook_error = None;
        }
        // Warm-up cooks pay for GL and font setup; only the running module's cooks count.
        let was_active = self.session.view().active == Some(id);
        if let (true, Some((request, Some(hit)))) = (was_active, &reply.inspected) {
            self.inspected = Some((*request, hit.clone()));
            self.changed = true;
        }
        if let Some(nodes) = reply
            .a11y
            .as_deref()
            .filter(|_| self.mirror_a11y)
            .and_then(|json| serde_json::from_str::<Vec<wire::A11yNode>>(json).ok())
        {
            self.a11y_by.insert(id, nodes.into());
            self.changed |= was_active;
        }
        let sample = CookSample {
            preparation_ms: reply.stats.preparation_ms,
            render_readback_ms: reply.stats.render_readback_ms,
            convert_ms: reply.stats.convert_ms,
            round_trip_ms,
        };
        let has_frame = frame.is_some();
        if let Some(f) = frame {
            self.frames.insert(id, f);
        }
        let before = self.publishes;
        self.feed(
            SessionEvent::Cooked {
                w: id,
                reply,
                has_frame,
            },
            now,
        );
        if was_active {
            let published = (self.publishes != before).then_some(now);
            self.timing.record(sample, published);
        }
    }

    // ---- the session --------------------------------------------------------------------

    /// Runs `ev` through the session and carries out every action, feeding spawn failures
    /// back as exits.
    fn feed(&mut self, ev: SessionEvent, now: Instant) {
        let mut queue = VecDeque::from([ev]);
        while let Some(ev) = queue.pop_front() {
            for action in self.session.handle(ev, now) {
                match action {
                    SessionAction::Spawn { w, path } => {
                        self.changed = true;
                        let mut env = Vec::new();
                        if let Some(ref sock) = self.node_bus_sock {
                            env.push((
                                "BTV_NODE_BUS_SOCK".to_owned(),
                                sock.to_string_lossy().into_owned(),
                            ));
                        }
                        if let Some(ref target) = self.target {
                            env.push((
                                "BTV_NODE_NAME".to_owned(),
                                node_bus::node_name(&target.slug()),
                            ));
                            env.push(("BTV_NODE_PACKAGE".to_owned(), target.slug()));
                        }
                        let spec = WorkerSpec {
                            exe: self.cfg.worker_exe.clone(),
                            module: path,
                            deadlines: self.cfg.deadlines,
                            rss_cap: self.cfg.rss_cap,
                            env,
                        };
                        match self.cfg.launcher.spawn(w, &spec) {
                            Ok(mut link) => {
                                let wake = self.wake.clone();
                                link.on_event(Box::new(move || wake.signal()));
                                self.links.insert(w, link);
                            }
                            Err(e) => {
                                eprintln!("btv-app: workbench: worker {} did not start: {e}", w.0);
                                queue.push_back(SessionEvent::Exited {
                                    w,
                                    exit: WorkerExit::SpawnFailed(e.to_string()),
                                });
                            }
                        }
                    }
                    SessionAction::Cook { w, mut job } => {
                        if job.seq == 1 {
                            job.events.extend(self.appearance.iter().cloned());
                        }
                        job.a11y = self.mirror_a11y;
                        if let Some((_, id, x, y)) =
                            self.inspect.filter(|(worker, ..)| *worker == w)
                        {
                            job.inspect = Some((id, x, y));
                            self.inspect = None;
                        }
                        if let Some(link) = self.links.get_mut(&w) {
                            link.send(job);
                        }
                    }
                    SessionAction::Kill { w } => {
                        self.changed = true;
                        if let Some(mut link) = self.links.remove(&w) {
                            link.kill();
                        }
                        self.frames.remove(&w);
                        self.rss_by.remove(&w);
                        self.a11y_by.remove(&w);
                    }
                    SessionAction::Publish { w } => {
                        if let Some(f) = self.frames.get(&w) {
                            self.pending_frame = Some(f.clone());
                            self.publishes += 1;
                            self.changed = true;
                        }
                    }
                    SessionAction::Notice(n) => {
                        self.notice = Some(n);
                        self.changed = true;
                    }
                }
            }
        }
        self.after_session();
    }

    /// Follows session changes Core reacts to: a new running build, a new reload record,
    /// and a resume that retires the paused notice.
    fn after_session(&mut self) {
        let v = self.session.view();
        let gen_running = v.gen_running;
        let reloads = self.session.reload_count();
        let paused = v.paused;
        let last_reload = v.history.back().cloned();
        if gen_running != self.seen_gen_running {
            self.seen_gen_running = gen_running;
            if let Some(gen) = gen_running {
                self.log.push(LogLine::Separator { gen });
            }
            self.changed = true;
            self.prune_stage();
        }
        if reloads != self.seen_reloads {
            self.seen_reloads = reloads;
            if let Some(ReloadRecord {
                outcome: ReloadOutcome::Reloaded(_),
                ms,
                ..
            }) = last_reload
            {
                self.timing.save_to_pixels_ms = Some(ms);
            }
            self.changed = true;
        }
        if !paused && matches!(self.notice, Some(Notice::Paused { .. })) {
            self.notice = None;
            self.changed = true;
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::host::WorkerEvent;
    use crate::workbench::wire::{CookJob, CookReply, ModuleInfo, StateCarry, WireStats};
    use std::cell::RefCell;

    // ---- fakes --------------------------------------------------------------------------

    /// What one fake worker was sent and has to say.
    #[derive(Default)]
    struct FakeLinkState {
        sent: Vec<CookJob>,
        events: VecDeque<WorkerEvent>,
        killed: bool,
    }

    struct FakeLink(Rc<RefCell<FakeLinkState>>);

    impl WorkerLink for FakeLink {
        fn send(&mut self, job: CookJob) {
            self.0.borrow_mut().sent.push(job);
        }

        fn try_recv(&mut self) -> Option<WorkerEvent> {
            let mut s = self.0.borrow_mut();
            if s.killed {
                return None;
            }
            s.events.pop_front()
        }

        fn kill(&mut self) {
            self.0.borrow_mut().killed = true;
        }
    }

    #[derive(Default)]
    struct FakeLaunch {
        spawned: Vec<(WorkerId, WorkerSpec)>,
        links: HashMap<WorkerId, Rc<RefCell<FakeLinkState>>>,
        fail: bool,
    }

    #[derive(Clone, Default)]
    struct FakeLauncher(Rc<RefCell<FakeLaunch>>);

    impl Launcher for FakeLauncher {
        fn spawn(&self, id: WorkerId, spec: &WorkerSpec) -> io::Result<Box<dyn WorkerLink>> {
            let mut l = self.0.borrow_mut();
            if l.fail {
                return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
            }
            let st = Rc::new(RefCell::new(FakeLinkState::default()));
            l.spawned.push((id, spec.clone()));
            l.links.insert(id, st.clone());
            Ok(Box::new(FakeLink(st)))
        }
    }

    impl FakeLauncher {
        fn link(&self, id: WorkerId) -> Rc<RefCell<FakeLinkState>> {
            self.0.borrow().links[&id].clone()
        }

        fn last(&self) -> WorkerId {
            self.0
                .borrow()
                .spawned
                .last()
                .expect("a worker was spawned")
                .0
        }

        fn count(&self) -> usize {
            self.0.borrow().spawned.len()
        }

        fn push(&self, id: WorkerId, ev: WorkerEvent) {
            self.link(id).borrow_mut().events.push_back(ev);
        }

        fn last_job(&self, id: WorkerId) -> CookJob {
            self.link(id)
                .borrow()
                .sent
                .last()
                .cloned()
                .expect("a cook was sent")
        }
    }

    #[derive(Default)]
    struct ToolLog {
        builds: Vec<(BuildRequest, mpsc::Sender<BuildEvent>)>,
        cancelled: Vec<u64>,
        watch_tx: Option<mpsc::Sender<()>>,
        watch_roots: Vec<PathBuf>,
        stamp: Option<FileStamp>,
        staged: Vec<(PathBuf, PathBuf, String, u64)>,
        pruned: Vec<Vec<PathBuf>>,
        removed: Vec<PathBuf>,
        swept: Vec<PathBuf>,
        adapters: Vec<PathBuf>,
        first: bool,
        stage_fails: bool,
        /// Keeps staging copies in `held` until the test finishes them, as a slow copy would.
        hold_stages: bool,
        held: Vec<(StageJob, mpsc::Sender<StageDone>)>,
    }

    #[derive(Clone, Default)]
    struct FakeTools(Rc<RefCell<ToolLog>>);

    impl Toolchain for FakeTools {
        fn start_build(&self, req: BuildRequest, tx: mpsc::Sender<BuildEvent>) -> Box<dyn Fn()> {
            let gen = req.gen;
            self.0.borrow_mut().builds.push((req, tx));
            let log = self.0.clone();
            Box::new(move || log.borrow_mut().cancelled.push(gen))
        }

        fn watch(&self, roots: Vec<PathBuf>) -> (Box<dyn Any>, mpsc::Receiver<()>) {
            let (tx, rx) = mpsc::channel();
            let mut l = self.0.borrow_mut();
            l.watch_tx = Some(tx);
            l.watch_roots = roots;
            (Box::new(()), rx)
        }

        fn stamp(&self, _artifact: &Path) -> io::Result<FileStamp> {
            self.0
                .borrow()
                .stamp
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "gone"))
        }

        fn start_stage(&self, job: StageJob, tx: mpsc::Sender<StageDone>) {
            let mut l = self.0.borrow_mut();
            if l.hold_stages {
                l.held.push((job, tx));
                return;
            }
            drop(l);
            self.finish_stage(job, tx);
        }

        fn prune(&self, _dir: &Path, keep: &[PathBuf]) {
            self.0.borrow_mut().pruned.push(keep.to_vec());
        }

        fn sweep_stale(&self, cache_dir: &Path) {
            self.0.borrow_mut().swept.push(cache_dir.to_path_buf());
        }

        fn write_adapter(&self, _d: &Discovery, t: &Target, dir: &Path) -> io::Result<Target> {
            self.0.borrow_mut().adapters.push(dir.to_path_buf());
            let pkg = format!("{}-workbench-adapter", t.package);
            Ok(Target {
                manifest: dir.join("hash").join(&t.package).join("Cargo.toml"),
                lib_name: pkg.replace('-', "_"),
                package: pkg,
                tier: Tier::Module,
                ok_dir: t.ok_dir.clone(),
                ok_has_host: t.ok_has_host,
                view: None,
            })
        }

        fn remove_stage(&self, dir: &Path) {
            self.0.borrow_mut().removed.push(dir.to_path_buf());
        }

        fn is_first_build(&self, _target_dir: &Path) -> bool {
            self.0.borrow().first
        }
    }

    impl FakeTools {
        /// Records the copy and reports it, or reports "disk full" when staging fails.
        fn finish_stage(&self, job: StageJob, tx: mpsc::Sender<StageDone>) {
            let mut l = self.0.borrow_mut();
            let result = if l.stage_fails {
                Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"))
            } else {
                l.staged
                    .push((job.artifact, job.dir.clone(), job.pkg.clone(), job.gen));
                Ok(job.dir.join(format!("{}-{}.so", job.pkg, job.gen)))
            };
            tx.send(StageDone {
                gen: job.gen,
                result,
            })
            .expect("core holds the receiver");
        }

        /// Finishes every held staging copy, oldest first.
        fn release_stages(&self) {
            let held = std::mem::take(&mut self.0.borrow_mut().held);
            for (job, tx) in held {
                self.finish_stage(job, tx);
            }
        }

        fn send(&self, ev: BuildEvent) {
            let l = self.0.borrow();
            let (_, tx) = l.builds.last().expect("a build was started");
            tx.send(ev).expect("core holds the receiver");
        }

        fn gen(&self) -> u64 {
            self.0.borrow().builds.last().expect("a build").0.gen
        }

        fn finish_built(&self, gen: u64, fresh: bool) {
            self.send(BuildEvent::Finished {
                gen,
                outcome: BuildOutcome::Built {
                    artifact: PathBuf::from("/ws/target/debug/libcounter.so"),
                    fresh,
                },
                ms: 1200,
            });
        }
    }

    struct Rig {
        core: Core,
        tools: FakeTools,
        launch: FakeLauncher,
        now: Instant,
    }

    fn project() -> (Discovery, Target) {
        let target = Target {
            package: "counter".into(),
            manifest: PathBuf::from("/ws/counter/Cargo.toml"),
            lib_name: "counter".into(),
            tier: Tier::Module,
            ok_dir: Some(PathBuf::from("/ok")),
            ok_has_host: true,
            view: None,
        };
        let d = Discovery {
            apps: Vec::new(),
            workspace_root: PathBuf::from("/ws"),
            ok_dir: Some(PathBuf::from("/ok")),
            ok_has_host: true,
            targets: vec![target.clone()],
            unhostable: Vec::new(),
            watch_roots: vec![
                PathBuf::from("/ws/counter"),
                PathBuf::from("/ws/Cargo.lock"),
            ],
        };
        (d, target)
    }

    fn rig() -> Rig {
        let tools = FakeTools::default();
        let launch = FakeLauncher::default();
        let cfg = WorkbenchConfig {
            worker_exe: PathBuf::from("/proc/self/exe"),
            cargo: PathBuf::from("/usr/bin/cargo"),
            data_dir: PathBuf::from("/data/workbench"),
            cache_dir: PathBuf::from("/cache"),
            deadlines: Deadlines::default(),
            rss_cap: host::DEFAULT_RSS_CAP,
            launcher: Rc::new(launch.clone()),
        };
        let mut core = Core::with_toolchain(cfg, Box::new(tools.clone()));
        core.set_visible(true);
        Rig {
            core,
            tools,
            launch,
            now: Instant::now(),
        }
    }

    impl Rig {
        fn poll(&mut self) -> CorePoll {
            self.now += Duration::from_millis(16);
            self.core.poll(self.now)
        }

        fn open(&mut self) {
            let (d, t) = project();
            self.core.open(&d, &t);
        }

        fn frame(seq: u64) -> Arc<RgbaFrame> {
            Arc::new(RgbaFrame {
                width: 480,
                height: 280,
                scale: 1.0,
                pixels: Arc::from(vec![seq as u8; 480 * 280 * 4]),
                seq,
            })
        }

        fn cooked(&self, w: WorkerId, seq: u64, frame: bool, st: Option<StateCarry>) {
            self.launch.push(
                w,
                WorkerEvent::Cooked {
                    reply: CookReply {
                        seq,
                        ok: true,
                        frame: frame.then_some((480, 280)),
                        state: st,
                        stats: WireStats {
                            preparation_ms: 2.0,
                            render_readback_ms: 3.0,
                            convert_ms: 1.0,
                            ..WireStats::default()
                        },
                        ..CookReply::default()
                    },
                    frame: frame.then(|| Self::frame(seq)),
                    round_trip_ms: 7.0,
                },
            );
        }

        /// Builds, stages, loads and warms one build to a running worker.
        fn run_first(&mut self) -> WorkerId {
            self.open();
            let gen = self.tools.gen();
            self.tools.finish_built(gen, false);
            self.poll();
            let w = self.launch.last();
            self.launch.push(
                w,
                WorkerEvent::Loaded(ModuleInfo {
                    app_size: None,
                    name: "counter".into(),
                    version: "0.1.0".into(),
                    schema: 1,
                }),
            );
            self.poll();
            let job = self.launch.last_job(w);
            self.cooked(
                w,
                job.seq,
                true,
                Some(StateCarry::from_values("counter", 1, &[3.0])),
            );
            let p = self.poll();
            assert!(p.new_frame.is_some());
            w
        }
    }

    // ---- tests --------------------------------------------------------------------------

    #[test]
    fn inspection_reaches_the_running_worker_without_clicking_the_app() {
        let mut r = rig();
        r.core.set_appearance(false, true);
        let w = r.run_first();
        let first = r.launch.last_job(w);
        assert_eq!(first.events[0].kind, wire::kind::APPEARANCE);
        assert_eq!(first.events[0].code, 2);
        r.core.inspect_at(7, (30., 20.));
        r.poll();
        let job = r.launch.last_job(w);
        assert_eq!(job.inspect, Some((7, 30., 20.)));
        assert!(job.events.is_empty());
        let hit = wire::PanelHit {
            role: "Button".into(),
            name: Some("Publish".into()),
            description: None,
            bounds: [10., 10., 80., 32.],
            ancestors: vec!["Controls".into()],
        };
        let reply = CookReply {
            seq: job.seq,
            ok: true,
            inspected: Some((7, Some(hit.clone()))),
            ..Default::default()
        };
        assert!(wire::validate_reply(&reply, &job).is_ok());
        assert!(wire::validate_reply(
            &reply,
            &CookJob {
                inspect: Some((8, 30., 20.)),
                ..job.clone()
            }
        )
        .is_err());
        assert!(wire::validate_reply(
            &reply,
            &CookJob {
                inspect: Some((7, 99., 99.)),
                ..job
            }
        )
        .is_err());
        r.launch.push(
            w,
            WorkerEvent::Cooked {
                reply,
                frame: None,
                round_trip_ms: 2.,
            },
        );
        r.poll();
        assert_eq!(r.core.take_inspected(), Some((7, hit)));
        assert!(r.core.take_inspected().is_none());
    }

    #[test]
    fn new_sweeps_stale_stage_dirs() {
        let r = rig();
        assert_eq!(r.tools.0.borrow().swept, vec![PathBuf::from("/cache")]);
    }

    #[test]
    fn open_watches_the_roots_and_starts_the_first_build() {
        let mut r = rig();
        r.tools.0.borrow_mut().first = true;
        r.open();
        let l = r.tools.0.borrow();
        assert_eq!(l.watch_roots, project().0.watch_roots);
        let (req, _) = &l.builds[0];
        assert_eq!(req.gen, 1);
        assert_eq!(req.manifest, PathBuf::from("/ws/counter/Cargo.toml"));
        assert_eq!(req.package, "counter");
        assert_eq!(req.lib_name, "counter");
        assert_eq!(req.workspace_root, PathBuf::from("/ws"));
        assert_eq!(req.cargo, PathBuf::from("/usr/bin/cargo"));
        assert_eq!(
            req.target_dir,
            build::target_dir_for(Path::new("/cache"), Path::new("/ws"))
        );
        drop(l);
        let v = r.core.view();
        assert!(v.build.running && v.build.first);
        assert_eq!(v.build.gen, 1);
        assert_eq!(
            v.notice.map(|n| n.to_string()).as_deref(),
            Some("The first build compiles gedk. Later builds take seconds.")
        );
    }

    #[test]
    fn sibling_cores_never_prune_each_others_staged_modules() {
        let left = rig();
        let right = rig();
        let parent = stage::stage_dir(Path::new("/cache"));
        assert_eq!(left.core.stage_dir.parent(), Some(parent.as_path()));
        assert_eq!(right.core.stage_dir.parent(), Some(parent.as_path()));
        assert_ne!(left.core.stage_dir, right.core.stage_dir);
    }

    #[test]
    fn a_build_is_staged_spawned_warmed_and_published() {
        let mut r = rig();
        r.open();
        assert_eq!(
            r.core.view().notice.map(|n| n.to_string()).as_deref(),
            Some("Building counter…")
        );
        r.tools.send(BuildEvent::Started { gen: 1 });
        r.tools.send(BuildEvent::Unit {
            gen: 1,
            name: "gedk".into(),
        });
        r.poll();
        assert_eq!(
            r.core.view().notice.map(|n| n.to_string()).as_deref(),
            Some("Compiling gedk…")
        );
        assert_eq!(r.core.view().build.unit.as_deref(), Some("gedk"));
        r.tools.finish_built(1, false);
        let p = r.poll();
        assert!(p.changed);
        {
            let l = r.tools.0.borrow();
            let (artifact, dir, pkg, gen) = &l.staged[0];
            assert_eq!(artifact, &PathBuf::from("/ws/target/debug/libcounter.so"));
            assert_eq!(dir, &r.core.stage_dir);
            assert_eq!((pkg.as_str(), *gen), ("counter", 1));
        }
        let (w, spec) = r.launch.0.borrow().spawned[0].clone();
        assert_eq!(spec.exe, PathBuf::from("/proc/self/exe"));
        assert_eq!(spec.module, r.core.stage_dir.join("counter-1.so"));
        assert_eq!(spec.rss_cap, host::DEFAULT_RSS_CAP);
        let v = r.core.view();
        assert!(!v.build.running);
        assert_eq!(
            v.build.last.as_ref().map(|b| (b.gen, b.ok)),
            Some((1, true))
        );
        assert!(v.notice.is_none(), "the build notice clears once built");
        assert_eq!(r.core.view().timing.last_build_ms, Some(1200));

        r.launch.push(
            w,
            WorkerEvent::Loaded(ModuleInfo {
                app_size: None,
                name: "counter".into(),
                version: "0.1.0".into(),
                schema: 1,
            }),
        );
        r.poll();
        let job = r.launch.last_job(w);
        assert_eq!(job.seq, 1);
        r.cooked(w, 1, true, None);
        let p = r.poll();
        let f = p.new_frame.expect("the first frame is published");
        assert_eq!(f.seq, 1);
        let v = r.core.view();
        assert_eq!(v.session.active, Some(w));
        assert_eq!(v.session.gen_running, Some(1));
        assert!(v
            .log
            .lines()
            .iter()
            .any(|l| *l == LogLine::Separator { gen: 1 }));
        assert!(v.timing.save_to_pixels_ms.is_some());
        // Nothing new: the next poll publishes nothing.
        assert!(r.poll().new_frame.is_none());
    }

    #[test]
    fn a_save_during_a_build_cancels_it_and_reruns_once_it_reports() {
        let mut r = rig();
        r.open();
        let tx = r.tools.0.borrow().watch_tx.clone().unwrap();
        tx.send(()).unwrap();
        tx.send(()).unwrap();
        r.poll();
        assert_eq!(r.tools.0.borrow().cancelled, vec![1]);
        assert_eq!(
            r.tools.0.borrow().builds.len(),
            1,
            "the rerun waits for the cancel"
        );
        // The cancelled build still reports; its diagnostic is dropped, its finish starts gen 2.
        r.tools.finish_built(1, false);
        r.poll();
        assert_eq!(r.tools.gen(), 2);
        assert!(
            r.tools.0.borrow().staged.is_empty(),
            "a stale result is not staged"
        );
        assert_eq!(r.core.view().build.gen, 2);
        // A late event of build 1 arrives on build 2's channel and is ignored.
        r.tools.send(BuildEvent::Unit {
            gen: 1,
            name: "late".into(),
        });
        r.poll();
        assert_eq!(r.core.view().build.unit, None);
        r.tools.finish_built(2, false);
        r.poll();
        assert_eq!(r.tools.0.borrow().staged[0].3, 2);
    }

    #[test]
    fn a_cancelled_build_that_never_reports_does_not_block_the_rerun() {
        let mut r = rig();
        r.open();
        r.core.build_now();
        assert_eq!(r.tools.0.borrow().builds.len(), 1);
        r.now += RERUN_GRACE;
        r.poll();
        assert_eq!(r.tools.gen(), 2);
    }

    #[test]
    fn an_unchanged_fresh_artifact_is_not_reloaded() {
        let mut r = rig();
        let stamp = FileStamp {
            dev: 1,
            ino: 2,
            mtime_ns: 3,
        };
        r.tools.0.borrow_mut().stamp = Some(stamp);
        r.run_first();
        assert_eq!(r.launch.count(), 1);
        r.core.build_now();
        r.tools.finish_built(2, true);
        r.poll();
        assert_eq!(r.launch.count(), 1, "nothing changed, nothing spawned");
        // A relinked artifact reloads even with the same stamp source.
        r.core.build_now();
        r.tools.0.borrow_mut().stamp = Some(FileStamp {
            mtime_ns: 4,
            ..stamp
        });
        r.tools.finish_built(3, true);
        r.poll();
        assert_eq!(r.launch.count(), 2);
    }

    #[test]
    fn a_failed_build_keeps_the_old_build_running_and_shows_its_diagnostics() {
        let mut r = rig();
        let w = r.run_first();
        r.core.build_now();
        let diag = Diagnostic {
            level: Level::Error,
            code: Some("E0308".into()),
            message: "mismatched types".into(),
            file: Some(PathBuf::from("/ws/counter/src/lib.rs")),
            line: 4,
            column: 9,
            label: None,
            rendered: "error[E0308]: mismatched types".into(),
        };
        r.tools.send(BuildEvent::Diagnostic {
            gen: 2,
            diag: diag.clone(),
        });
        r.tools.send(BuildEvent::Diagnostic {
            gen: 2,
            diag: diag.clone(),
        });
        r.poll();
        assert!(
            r.core.view().diagnostics.is_empty(),
            "shown once the build finishes"
        );
        r.tools.send(BuildEvent::Finished {
            gen: 2,
            outcome: BuildOutcome::Failed {
                errors: 1,
                stderr_tail: "error: could not compile `counter`".into(),
            },
            ms: 900,
        });
        r.poll();
        let v = r.core.view();
        assert_eq!(v.diagnostics, &[diag]);
        assert_eq!(
            v.notice.map(|n| n.to_string()).as_deref(),
            Some("Build failed · 1 error · still running build 1")
        );
        assert_eq!(v.session.active, Some(w));
        assert_eq!(v.build.last.as_ref().map(|b| b.ok), Some(false));
        assert!(v.build.stderr_tail.contains("could not compile"));
    }

    #[test]
    fn a_worker_that_cannot_start_is_reported() {
        let mut r = rig();
        r.launch.0.borrow_mut().fail = true;
        r.open();
        r.tools.finish_built(1, false);
        r.poll();
        let v = r.core.view();
        assert_eq!(
            v.notice.map(|n| n.to_string()).as_deref(),
            Some("Build 1 stopped on start: could not start: no such file")
        );
        assert!(matches!(v.session.run, session::RunState::Stopped { .. }));
    }

    #[test]
    fn a_staging_failure_is_reported() {
        let mut r = rig();
        r.tools.0.borrow_mut().stage_fails = true;
        r.open();
        r.tools.finish_built(1, false);
        r.poll();
        let v = r.core.view();
        assert_eq!(r.launch.count(), 0);
        assert!(v.build.stderr_tail.contains("disk full"));
        assert_eq!(v.build.last.as_ref().map(|b| b.ok), Some(false));
    }

    #[test]
    fn worker_logs_rss_timing_and_exits_reach_the_view() {
        let mut r = rig();
        let w = r.run_first();
        r.launch.push(w, WorkerEvent::Log("hello".into()));
        r.launch.push(w, WorkerEvent::Rss(123 << 20));
        r.poll();
        assert!(r
            .core
            .view()
            .log
            .lines()
            .iter()
            .any(|l| *l == LogLine::Module("hello".into())));
        assert_eq!(r.core.view().rss, Some(123 << 20));
        // An input cooks the active worker; its timing is recorded with a frame.
        r.core.input(WireEvent {
            kind: wire::kind::BUTTON,
            pressed: true,
            code: 1,
            ..WireEvent::default()
        });
        r.poll();
        let job = r.launch.last_job(w);
        assert_eq!(job.events.len(), 1);
        r.cooked(w, job.seq, true, None);
        let p = r.poll();
        assert_eq!(p.new_frame.map(|f| f.seq), Some(job.seq));
        let t = r.core.view().timing;
        assert_eq!(t.len(), 1, "warm-up cooks are not timed");
        assert_eq!(t.percentile(TimingField::RoundTrip, 0.5), Some(7.0));
        assert_eq!(t.fps(r.now), 1.0);
        // The worker dies: Core drops the link and the session restarts it.
        r.launch.push(
            w,
            WorkerEvent::Exited(WorkerExit::Crashed {
                signal: Some(11),
                code: None,
            }),
        );
        r.poll();
        assert_eq!(r.launch.count(), 2);
        assert_eq!(
            r.core.view().notice.map(|n| n.to_string()).as_deref(),
            Some("counter stopped: signal 11 · restarted with its last state")
        );
        assert_eq!(r.core.view().rss, None);
    }

    #[test]
    fn a_failing_cook_is_logged_once() {
        let mut r = rig();
        let w = r.run_first();
        for _ in 0..3 {
            r.core.set_focus(!r.core.focused);
            r.poll();
            let job = r.launch.last_job(w);
            r.launch.push(
                w,
                WorkerEvent::Cooked {
                    reply: CookReply {
                        seq: job.seq,
                        ok: false,
                        error: Some("font atlas missing".into()),
                        ..CookReply::default()
                    },
                    frame: None,
                    round_trip_ms: 1.0,
                },
            );
            r.poll();
        }
        let n = r
            .core
            .view()
            .log
            .lines()
            .iter()
            .filter(|l| **l == LogLine::Module("Cook failed: font atlas missing".into()))
            .count();
        assert_eq!(n, 1);
    }

    #[test]
    fn resuming_clears_the_paused_notice() {
        let mut r = rig();
        r.run_first();
        r.core.command(Cmd::TogglePause);
        assert!(matches!(r.core.view().notice, Some(Notice::Paused { .. })));
        r.core.command(Cmd::TogglePause);
        assert!(r.core.view().notice.is_none());
    }

    #[test]
    fn an_adapter_target_builds_its_generated_crate() {
        let mut r = rig();
        let (d, mut t) = project();
        t.tier = Tier::Adapter {
            root: "counter::workbench_root".into(),
        };
        r.core.open(&d, &t);
        let l = r.tools.0.borrow();
        assert_eq!(l.adapters, vec![PathBuf::from("/cache/adapters")]);
        let (req, _) = &l.builds[0];
        assert_eq!(req.package, "counter-workbench-adapter");
        assert_eq!(
            req.workspace_root,
            PathBuf::from("/cache/adapters/hash/counter")
        );
        assert_eq!(
            req.target_dir,
            build::target_dir_for(Path::new("/cache"), Path::new("/ws"))
        );
        drop(l);
        assert!(matches!(
            r.core.view().target.map(|t| &t.tier),
            Some(Tier::Adapter { .. })
        ));
    }

    #[test]
    fn opening_again_shuts_the_old_target_down() {
        let mut r = rig();
        let w = r.run_first();
        r.core.build_now();
        let (d, t) = project();
        r.core.open(&d, &t);
        assert!(r.launch.link(w).borrow().killed);
        assert_eq!(r.tools.0.borrow().cancelled, vec![2]);
        let v = r.core.view();
        assert_eq!(v.session.active, None);
        assert!(
            v.session.visible,
            "the new session keeps the tab's visibility"
        );
        assert_eq!(v.build.gen, 3, "generations keep rising across opens");
        assert!(r.tools.0.borrow().pruned.iter().any(|k| k.is_empty()));
    }

    #[test]
    fn shutdown_kills_everything_removes_the_stage_and_is_idempotent() {
        let mut r = rig();
        let w = r.run_first();
        r.core.build_now();
        let started = Instant::now();
        r.core.shutdown();
        assert!(started.elapsed() < SHUTDOWN_WAIT + Duration::from_millis(200));
        assert!(r.launch.link(w).borrow().killed);
        assert_eq!(r.tools.0.borrow().cancelled, vec![2]);
        assert_eq!(r.tools.0.borrow().removed, vec![r.core.stage_dir.clone()]);
        r.core.shutdown();
        assert_eq!(r.tools.0.borrow().removed.len(), 1);
        assert!(!r.core.view().build.running);
    }

    #[test]
    fn shutdown_closes_the_target_so_nothing_rebuilds_or_respawns() {
        let mut r = rig();
        let w = r.run_first();
        r.core.input(WireEvent {
            kind: wire::kind::KEY,
            pressed: true,
            code: 1,
            ..WireEvent::default()
        });
        r.core.shutdown();
        let sent = r.launch.link(w).borrow().sent.len();
        r.poll();
        // F5, the desk's Refresh and Shift+F5 after removing the open project.
        r.core.build_now();
        r.core.command(Cmd::Restart { carry: true });
        r.poll();
        assert_eq!(
            r.tools.0.borrow().builds.len(),
            1,
            "the removed project never builds"
        );
        assert_eq!(
            r.launch.count(),
            1,
            "no worker starts from the removed stage"
        );
        assert_eq!(
            r.launch.link(w).borrow().sent.len(),
            sent,
            "nothing cooks the killed worker"
        );
        let v = r.core.view();
        assert!(v.discovery.is_none() && v.target.is_none());
        assert_eq!(v.session.active, None);
        assert!(
            v.session.visible,
            "the closed session keeps the tab's visibility"
        );
        r.core.shutdown();
        assert_eq!(r.tools.0.borrow().removed.len(), 1);
    }

    #[test]
    fn a_fresh_build_is_staged_again_after_its_candidate_failed() {
        let mut r = rig();
        let stamp = FileStamp {
            dev: 1,
            ino: 2,
            mtime_ns: 3,
        };
        r.tools.0.borrow_mut().stamp = Some(stamp);
        r.run_first();
        r.core.build_now();
        let relinked = FileStamp {
            mtime_ns: 4,
            ..stamp
        };
        r.tools.0.borrow_mut().stamp = Some(relinked);
        r.tools.finish_built(2, false);
        r.poll();
        let w2 = r.launch.last();
        assert_eq!(r.launch.count(), 2);
        // The candidate fails for a passing reason before it loads.
        r.launch.push(
            w2,
            WorkerEvent::Exited(WorkerExit::Hung(Duration::from_secs(5))),
        );
        r.poll();
        assert_eq!(r.core.view().session.candidate, None);
        // F5: cargo relinks nothing, but build 2 never ran, so its artifact is staged again.
        r.core.build_now();
        r.tools.finish_built(3, true);
        r.poll();
        assert_eq!(r.launch.count(), 3);
        assert_eq!(
            r.launch.0.borrow().spawned[2].1.module,
            r.core.stage_dir.join("counter-3.so")
        );
        // Its candidate now loads that artifact, so another fresh F5 is skipped.
        r.core.build_now();
        r.tools.finish_built(4, true);
        r.poll();
        assert_eq!(r.launch.count(), 3);
    }

    #[test]
    fn restart_during_a_reload_keeps_the_newer_build() {
        let mut r = rig();
        let stamp = FileStamp {
            dev: 1,
            ino: 2,
            mtime_ns: 3,
        };
        r.tools.0.borrow_mut().stamp = Some(stamp);
        r.run_first();
        r.core.build_now();
        r.tools.0.borrow_mut().stamp = Some(FileStamp {
            mtime_ns: 4,
            ..stamp
        });
        r.tools.finish_built(2, false);
        r.poll();
        assert_eq!(r.launch.count(), 2);
        // Shift+F5 while build 2 loads restarts build 2, not build 1.
        r.core.command(Cmd::Restart { carry: true });
        assert_eq!(r.launch.count(), 3);
        let module = r.launch.0.borrow().spawned[2].1.module.clone();
        assert_eq!(module, r.core.stage_dir.join("counter-2.so"));
        assert_eq!(
            r.core.view().session.candidate.as_ref().map(|c| c.gen),
            Some(2)
        );
    }

    #[test]
    fn staging_finishes_off_the_poll_and_only_the_newest_copy_is_used() {
        let mut r = rig();
        r.tools.0.borrow_mut().hold_stages = true;
        r.open();
        r.tools.finish_built(1, false);
        r.poll();
        assert_eq!(r.tools.0.borrow().held.len(), 1, "the copy is under way");
        assert_eq!(r.launch.count(), 0, "nothing loads before the copy lands");
        assert!(r.core.view().build.last.as_ref().is_some_and(|b| b.ok));
        r.tools.release_stages();
        r.poll();
        assert_eq!(r.launch.count(), 1);
        assert_eq!(
            r.launch.0.borrow().spawned[0].1.module,
            r.core.stage_dir.join("counter-1.so")
        );

        // A save while build 2's copy runs makes that copy stale; build 3 is the one staged.
        r.core.build_now();
        r.tools.finish_built(2, false);
        r.poll();
        r.core.build_now();
        let pruned = r.tools.0.borrow().pruned.len();
        r.tools.release_stages();
        r.poll();
        assert_eq!(r.launch.count(), 1, "a stale copy never spawns");
        let l = r.tools.0.borrow();
        assert_eq!(l.pruned.len(), pruned + 1, "the stale copy is removed");
        let keep = l.pruned.last().cloned().unwrap_or_default();
        drop(l);
        assert!(keep.iter().all(|k| !k.ends_with("counter-2.so")));
        r.tools.finish_built(3, false);
        r.poll();
        r.tools.release_stages();
        r.poll();
        assert_eq!(r.launch.count(), 2);
        assert_eq!(
            r.core.view().session.candidate.as_ref().map(|c| c.gen),
            Some(3)
        );

        // A copy that lands after the target closed belongs to nothing.
        r.core.build_now();
        r.tools.finish_built(4, false);
        r.poll();
        r.open();
        r.tools.release_stages();
        r.poll();
        assert_eq!(r.launch.count(), 2);
        assert_eq!(r.core.view().session.candidate, None);
    }

    #[test]
    fn the_real_stage_copies_on_its_own_thread() {
        let dir = std::env::temp_dir().join(format!("btv-wb-core-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let artifact = dir.join("libm.so");
        std::fs::write(&artifact, b"module").expect("artifact");
        let (tx, rx) = mpsc::channel();
        CargoToolchain::default().start_stage(
            StageJob {
                artifact,
                dir: dir.join("stage"),
                pkg: "m".into(),
                gen: 7,
            },
            tx,
        );
        let done = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the copy reports");
        assert_eq!(done.gen, 7);
        let path = done.result.expect("the copy lands");
        assert_eq!(path, dir.join("stage").join("m-7.so"));
        assert_eq!(std::fs::read(&path).expect("staged"), b"module");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn timing_percentiles_use_nearest_rank_and_fps_counts_the_last_second() {
        let mut t = Timing::default();
        assert_eq!(t.percentile(TimingField::Preparation, 0.5), None);
        let base = Instant::now();
        for i in 1..=10 {
            t.record(
                CookSample {
                    preparation_ms: i as f64,
                    render_readback_ms: f64::NAN,
                    convert_ms: 0.5,
                    round_trip_ms: 10.0 * i as f64,
                },
                Some(base + Duration::from_millis(100 * i)),
            );
        }
        assert_eq!(t.percentile(TimingField::Preparation, 0.5), Some(5.0));
        assert_eq!(t.percentile(TimingField::Preparation, 0.95), Some(10.0));
        assert_eq!(t.percentile(TimingField::Preparation, 0.0), Some(1.0));
        assert_eq!(t.percentile(TimingField::RoundTrip, 1.0), Some(100.0));
        assert_eq!(
            t.percentile(TimingField::Readback, 0.5),
            None,
            "NaN is skipped"
        );
        assert_eq!(t.fps(base + Duration::from_millis(1000)), 10.0);
        assert_eq!(t.fps(base + Duration::from_millis(1550)), 5.0);
        for _ in 0..200 {
            t.record(CookSample::default(), None);
        }
        assert_eq!(t.len(), TIMING_SAMPLES);
    }

    #[test]
    fn the_log_ring_keeps_the_newest_lines() {
        let mut log = LogRing::default();
        for i in 0..(LOG_LINES + 5) {
            log.push(LogLine::Module(i.to_string()));
        }
        assert_eq!(log.lines().len(), LOG_LINES);
        assert_eq!(log.lines()[0], LogLine::Module("5".into()));
        assert_eq!(log.total(), (LOG_LINES + 5) as u64);
    }

    #[test]
    fn spawned_worker_spec_carries_node_bus_socket_and_node_name_env() {
        let mut r = rig();
        let sock = PathBuf::from("/tmp/btv-test-node-bus.sock");
        r.core.set_node_bus_sock(Some(sock.clone()));
        r.open();
        r.tools.finish_built(1, false);
        r.poll();
        let spawned = r.launch.0.borrow().spawned.clone();
        assert_eq!(spawned.len(), 1);
        let env = &spawned[0].1.env;
        assert!(
            env.contains(&(
                "BTV_NODE_BUS_SOCK".to_owned(),
                sock.to_string_lossy().into_owned()
            )),
            "expected BTV_NODE_BUS_SOCK in {env:?}"
        );
        assert!(
            env.contains(&("BTV_NODE_NAME".to_owned(), "counter@workbench".to_owned())),
            "expected BTV_NODE_NAME in {env:?}"
        );
        assert!(
            env.contains(&("BTV_NODE_PACKAGE".to_owned(), "counter".to_owned())),
            "expected BTV_NODE_PACKAGE in {env:?}"
        );
    }
}
