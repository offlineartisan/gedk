//! The reload state machine. It does no I/O: `Core` feeds it events and carries out the
//! actions it returns, so every rule here is testable against a fake `Launcher`.
//!
//! Lifecycle:
//!
//! ```text
//! Staged(gen) ─► Spawn(cand) ─Loaded─► Warming: Cook(cand, restore=snapshot, events=[], edit_ack=0, focus)
//! Warming ─ok+frame─► Ready ─[no pointer held ∧ active idle]─► Handoff: freeze active; queue input
//! Handoff ─ state changed since snapshot ─► Cook(cand, restore=latest, events=queued) ; else skip
//! Handoff ─cand ok+frame─► Promote: Kill(old), active=cand, edit_ack=0, Publish, history+=1, Notice::Reloaded
//! cand fails (Exited / !ok / Hung) ─► Kill(cand); if it carried state and not yet retried: respawn fresh once;
//!                                    else Notice::CandidateFailed, unfreeze active, replay queue to it
//! active fails ─► keep last frame; if a candidate exists it promotes without gates;
//!                else restart once from the same staged .so with the last state; a 2nd failure within 10 s ─► Stopped
//! ```
//!
//! Invariants, checked by table tests and a seeded xorshift random walk:
//! 1. At most two workers are alive.
//! 2. At most one cook is in flight per worker.
//! 3. Every input reaches exactly one worker, in order. Only coalesced moves are dropped.
//! 4. Restore follows `wire::carry_allowed`.
//! 5. The old worker is killed only after the candidate produces a ready frame.
//! 6. Frames are published only from the active worker.
//! 7. A generation older than the newest started build never spawns a candidate, except
//!    when Shift+F5 restarts the build that is running or loading.
//! 8. No handoff starts while a pointer button is held.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::host::{WorkerExit, WorkerId};
use super::wire::{
    carry_allowed, kind, CarrySkip, CookJob, CookReply, ModuleInfo, RestoreOutcome, StateCarry,
    WireEvent,
};

/// The module frame size the session cooks at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// Physical pixels, 1..=4096.
    pub width: u32,
    /// Physical pixels, 1..=4096.
    pub height: u32,
    /// Physical pixels per module-logical pixel.
    pub scale: f32,
}

impl Default for Viewport {
    /// Returns 480×280 at scale 1, the panel's own default.
    fn default() -> Self {
        Self {
            width: 480,
            height: 280,
            scale: 1.0,
        }
    }
}

/// Tunables for a [`Session`]. `Default` gives the design's values.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionConfig {
    /// The most inputs queued during a handoff; moves are coalesced first. 4096.
    pub max_queue: usize,
    /// Reload records kept. 20.
    pub history: usize,
    /// Edit records kept. 200.
    pub edit_log: usize,
    /// A second active failure within this window stops the session. 10 s.
    pub restart_window: Duration,
    /// The least time between paced cooks of an animating module. 16 ms.
    pub cook_interval: Duration,
    /// What Step adds to the clock, in seconds. 1/60.
    pub step: f64,
    /// The viewport before the UI reports one.
    pub viewport: Viewport,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            max_queue: 4096,
            history: 20,
            edit_log: 200,
            restart_window: Duration::from_secs(10),
            cook_interval: Duration::from_millis(16),
            step: 1.0 / 60.0,
            viewport: Viewport::default(),
        }
    }
}

/// Something that happened, fed to [`Session::handle`].
#[derive(Clone, Debug)]
pub enum SessionEvent {
    /// `Core` started build `gen`. Any candidate from an older generation becomes stale.
    BuildStarted { gen: u64 },
    /// Build `gen` was staged at `path`. `trigger` is when the save or rebuild request that
    /// led to it happened; "Reloaded in … s" measures from it.
    Staged {
        gen: u64,
        path: PathBuf,
        trigger: Instant,
    },
    /// Worker `w` loaded its module.
    Loaded { w: WorkerId, info: ModuleInfo },
    /// Worker `w` answered its cook. `has_frame` is true when the link delivered a frame.
    Cooked {
        w: WorkerId,
        reply: CookReply,
        has_frame: bool,
    },
    /// Worker `w` is gone. Never sent for a worker the session killed.
    Exited { w: WorkerId, exit: WorkerExit },
    /// One input event for the module, already in module-logical coordinates.
    Input(WireEvent),
    /// A pointer button went down (true) or every button is up (false).
    PointerHeld(bool),
    /// The UI's module frame size changed.
    Viewport { width: u32, height: u32, scale: f32 },
    /// The preview gained or lost keyboard focus.
    Focus(bool),
    /// The tab became visible or hidden.
    Visible(bool),
    /// A user command.
    Command(Cmd),
    /// External BEAM/Nerves Node Bus activity arrived.
    BusActivity,
    /// Schedule one cook for inspection, even while paused.
    RequestCook,
    /// Time passed; the session paces cooks and advances its clock.
    Tick,
}

/// A user command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// Pause or resume the clock and paced cooks. Input still cooks while paused.
    TogglePause,
    /// Add one step to the clock and cook once.
    Step,
    /// Restart the active module from its staged build, with or without its last state.
    /// While a newer build is loading, that build starts again instead.
    Restart { carry: bool },
}

/// Something `Core` must do, returned by [`Session::handle`] in order.
#[derive(Clone, Debug)]
pub enum SessionAction {
    /// Start worker `w` on the staged build at `path`.
    Spawn { w: WorkerId, path: PathBuf },
    /// Send `job` to worker `w`.
    Cook { w: WorkerId, job: CookJob },
    /// Kill worker `w` and forget it; no `Exited` follows.
    Kill { w: WorkerId },
    /// Show the newest frame worker `w` delivered. Emitted after every cook of the active
    /// worker that delivered a frame, and on promotion.
    Publish { w: WorkerId },
    /// Show this on the status line.
    Notice(Notice),
}

/// What happened to state across one reload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarryNote {
    /// The new build restored the state.
    Carried,
    /// The state was not offered, for this reason.
    Reset(CarrySkip),
    /// The new build's `restore` refused the state; it started fresh.
    Refused,
    /// There was no state to carry.
    NoState,
}

/// A status-line message. `Display` produces the exact copy, so tests can assert on it.
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    /// "Building counter…"
    Building { name: String },
    /// "Compiling gedk…", naming the latest unit.
    Compiling { unit: String },
    /// "The first build compiles gedk. Later builds take seconds."
    FirstBuild,
    /// "Reloaded in 1.8 s · state carried", and the other carry outcomes.
    Reloaded { secs: f64, carry: CarryNote },
    /// "Reload waits for the pointer to lift"
    ReloadWaitsForPointer,
    /// "Build failed · 2 errors · still running build 13"
    BuildFailed { errors: usize, running: Option<u64> },
    /// "Build 14 stopped on start: signal 11 · still running build 13"
    CandidateFailed {
        gen: u64,
        exit: WorkerExit,
        running: Option<u64>,
    },
    /// "counter stopped: signal 11 · restarted with its last state"
    ActiveRestarted { name: String, exit: WorkerExit },
    /// "counter stopped again · Shift+F5 restarts it"
    ActiveStoppedAgain { name: String },
    /// "Not responding after 5 s · stopped", "Used more than 4 GB · stopped"
    Stopped { exit: WorkerExit },
    /// "Paused at 12.40 s"
    Paused { seconds: f64 },
}

/// Returns a lowercase phrase for an exit, used inside notices: "signal 11", "exit code 101",
/// "not responding after 5 s", "used more than 4 GB", or the load failure's own copy.
pub fn exit_phrase(exit: &WorkerExit) -> String {
    match exit {
        WorkerExit::SpawnFailed(e) => format!("could not start: {e}"),
        WorkerExit::LoadFailed(text) => text.trim_end_matches('.').to_owned(),
        WorkerExit::Crashed {
            signal: Some(s), ..
        } => format!("signal {s}"),
        WorkerExit::Crashed { code: Some(c), .. } => format!("exit code {c}"),
        WorkerExit::Crashed { .. } => "it exited".to_owned(),
        WorkerExit::Hung(d) => format!("not responding after {} s", d.as_secs()),
        WorkerExit::Protocol(why) => format!("protocol error: {why}"),
        WorkerExit::OverMemory(cap) => format!("used more than {} GB", cap >> 30),
        WorkerExit::Killed => "stopped".to_owned(),
        WorkerExit::CookFailed(text) => text.trim_end_matches('.').to_owned(),
    }
}

fn still_running(f: &mut fmt::Formatter<'_>, running: Option<u64>) -> fmt::Result {
    match running {
        Some(gen) => write!(f, " · still running build {gen}"),
        None => Ok(()),
    }
}

fn capitalised(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

impl fmt::Display for Notice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Notice::Building { name } => write!(f, "Building {name}…"),
            Notice::Compiling { unit } => write!(f, "Compiling {unit}…"),
            Notice::FirstBuild => {
                f.write_str("The first build compiles gedk. Later builds take seconds.")
            }
            Notice::Reloaded { secs, carry } => {
                write!(f, "Reloaded in {secs:.1} s · ")?;
                match carry {
                    CarryNote::Carried => f.write_str("state carried"),
                    CarryNote::Reset(CarrySkip::SchemaChanged { from, to }) => {
                        write!(f, "state reset: schema {from} → {to}")
                    }
                    CarryNote::Reset(CarrySkip::NameChanged) => {
                        f.write_str("state reset: the module's name changed")
                    }
                    CarryNote::Reset(CarrySkip::NoSchema) | CarryNote::NoState => {
                        f.write_str("this module keeps no state")
                    }
                    CarryNote::Refused => f.write_str("the new build refused the saved state"),
                }
            }
            Notice::ReloadWaitsForPointer => f.write_str("Reload waits for the pointer to lift"),
            Notice::BuildFailed { errors, running } => {
                let noun = if *errors == 1 { "error" } else { "errors" };
                write!(f, "Build failed · {errors} {noun}")?;
                still_running(f, *running)
            }
            Notice::CandidateFailed { gen, exit, running } => {
                write!(f, "Build {gen} stopped on start: {}", exit_phrase(exit))?;
                still_running(f, *running)
            }
            Notice::ActiveRestarted { name, exit } => {
                write!(
                    f,
                    "{name} stopped: {} · restarted with its last state",
                    exit_phrase(exit)
                )
            }
            Notice::ActiveStoppedAgain { name } => {
                write!(f, "{name} stopped again · Shift+F5 restarts it")
            }
            Notice::Stopped { exit } => write!(f, "{} · stopped", capitalised(&exit_phrase(exit))),
            Notice::Paused { seconds } => write!(f, "Paused at {seconds:.2} s"),
        }
    }
}

/// The session's overall state.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum RunState {
    /// Nothing has been staged yet.
    #[default]
    Empty,
    /// The first worker is loading or warming.
    Starting,
    /// An active worker is running.
    Running,
    /// The active worker failed and was not restarted; the last frame stays up, dimmed.
    Stopped { reason: Notice },
}

/// Where a candidate is in the lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateStage {
    /// Spawned, waiting for `Loaded`.
    Loading,
    /// Loaded, warm-up cook sent or waiting for the tab to be visible.
    Warming,
    /// Produced a ready frame, waiting for the handoff gates.
    Ready,
    /// The active worker is frozen and the candidate's handoff cook is in flight.
    Handoff,
}

/// The candidate as the UI sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct CandidateView {
    /// The candidate's worker.
    pub w: WorkerId,
    /// The build generation it runs.
    pub gen: u64,
    /// Its stage.
    pub stage: CandidateStage,
}

/// One edit the active module pushed and the session applied.
#[derive(Clone, Debug, PartialEq)]
pub struct EditRecord {
    /// The edit's serial.
    pub serial: u64,
    /// The channel name.
    pub name: String,
    /// The value applied.
    pub value: f64,
}

/// How one reload ended.
#[derive(Clone, Debug, PartialEq)]
pub enum ReloadOutcome {
    /// The candidate was promoted.
    Reloaded(CarryNote),
    /// The candidate failed and the old build kept running.
    Failed(WorkerExit),
}

/// One entry of the reload history.
#[derive(Clone, Debug, PartialEq)]
pub struct ReloadRecord {
    /// The build generation.
    pub gen: u64,
    /// How it ended.
    pub outcome: ReloadOutcome,
    /// Milliseconds from the trigger to promotion or failure.
    pub ms: u64,
}

/// Everything the UI reads from the session.
#[derive(Clone, Debug, Default)]
pub struct SessionView {
    /// Overall state.
    pub run: RunState,
    /// The active worker, if any.
    pub active: Option<WorkerId>,
    /// The candidate, if any.
    pub candidate: Option<CandidateView>,
    /// The active module's identity.
    pub module: Option<ModuleInfo>,
    /// The build generation the active worker runs.
    pub gen_running: Option<u64>,
    /// The active worker's last saved state.
    pub state: Option<StateCarry>,
    /// Host channel values, set by edits.
    pub channels: BTreeMap<String, f32>,
    /// The last `edit_log` edits, oldest first.
    pub edits: VecDeque<EditRecord>,
    /// The virtual clock in seconds.
    pub clock: f64,
    /// Whether the clock is paused.
    pub paused: bool,
    /// The last `history` reloads, oldest first.
    pub history: VecDeque<ReloadRecord>,
    /// The viewport cooks use.
    pub viewport: Viewport,
    /// Whether the tab is visible.
    pub visible: bool,
}

/// The most frameless answers a candidate may give before it counts as failed.
const MAX_FRAMELESS: u32 = 30;
/// The cap the ABI puts on events per cook.
const MAX_EVENTS_PER_COOK: usize = gedk::host::MAX_EVENTS;

/// Why a candidate exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// A newly staged build.
    Build,
    /// A build whose carried state made it fail, started again with fresh state.
    Retry,
    /// The active build restarted after it failed on its own.
    AutoRestart,
    /// The active build restarted by the user.
    UserRestart,
}

/// What a cook in flight is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CookKind {
    /// A paced cook of the active worker.
    Paced,
    /// A candidate's warm-up cook.
    Warm,
    /// A candidate's handoff cook, sent while the active worker is frozen.
    Handoff,
}

/// One cook in flight.
#[derive(Clone, Debug)]
struct InFlight {
    seq: u64,
    kind: CookKind,
}

/// One live worker as the session tracks it.
#[derive(Clone, Debug)]
struct Worker {
    id: WorkerId,
    gen: u64,
    path: PathBuf,
    info: Option<ModuleInfo>,
    /// The last `seq` sent.
    seq: u64,
    in_flight: Option<InFlight>,
    /// Whether any cook was answered.
    cooked: bool,
    /// The highest edit serial applied from this instance.
    applied: u64,
    /// The viewport of the last cook.
    viewport: Option<Viewport>,
    /// The focus the module was last told.
    focus: Option<bool>,
    wants_cook: bool,
    last_cook: Option<Instant>,
    /// The state the last answered cook saved.
    state: Option<StateCarry>,
}

impl Worker {
    fn new(id: WorkerId, gen: u64, path: PathBuf) -> Self {
        Self {
            id,
            gen,
            path,
            info: None,
            seq: 0,
            in_flight: None,
            cooked: false,
            applied: 0,
            viewport: None,
            focus: None,
            wants_cook: false,
            last_cook: None,
            state: None,
        }
    }
}

/// The worker that may replace the active one.
#[derive(Clone, Debug)]
struct Candidate {
    w: Worker,
    role: Role,
    stage: CandidateStage,
    /// When the save or request that led to it happened.
    trigger: Instant,
    /// The state to offer in the warm-up cook, if `carry_allowed` lets it through.
    restore: Option<StateCarry>,
    /// The state the warm-up cook actually carried.
    offered: Option<StateCarry>,
    /// Whether any cook carried state, which makes a failure worth one fresh retry.
    carried: bool,
    carry: CarryNote,
    /// Whether the warm-up cook was answered, so later warm cooks carry nothing.
    warmed: bool,
    frameless: u32,
    /// Inputs delivered during the handoff, replayed to the active worker if it fails.
    handoff_events: Vec<WireEvent>,
    /// Whether "Reload waits for the pointer to lift" was already shown.
    told_pointer: bool,
}

/// The reload state machine.
pub struct Session {
    cfg: SessionConfig,
    view: SessionView,
    next_id: u64,
    newest_started: u64,
    newest_staged: Option<u64>,
    active: Option<Worker>,
    cand: Option<Candidate>,
    /// Inputs waiting for a cook, oldest first.
    queue: VecDeque<WireEvent>,
    pointer_held: bool,
    focused: bool,
    step_pending: bool,
    last_tick: Option<Instant>,
    /// When the active build last failed on its own, for the restart window.
    last_failure: Option<Instant>,
    /// The build the active worker runs or last ran, for restarts.
    last_build: Option<(u64, PathBuf)>,
    /// Whether any build has been promoted, so the first one is not called a reload.
    ever_ran: bool,
    /// Reload records ever written, so `Core` can tell a new one from the capped history.
    reloads: u64,
    /// Inputs dropped because the queue was full of non-move events.
    dropped: u64,
}

impl Session {
    /// Returns an empty session.
    pub fn new(cfg: SessionConfig) -> Self {
        let view = SessionView {
            viewport: clamp_viewport(cfg.viewport),
            ..SessionView::default()
        };
        Self {
            cfg,
            view,
            next_id: 0,
            newest_started: 0,
            newest_staged: None,
            active: None,
            cand: None,
            queue: VecDeque::new(),
            pointer_held: false,
            focused: false,
            step_pending: false,
            last_tick: None,
            last_failure: None,
            last_build: None,
            ever_ran: false,
            reloads: 0,
            dropped: 0,
        }
    }

    /// Applies one event at `now` and returns the actions `Core` must carry out, in order.
    ///
    /// Rules beyond the lifecycle: candidate edits are ignored until promotion; each active
    /// edit with a serial above the applied one sets `channels[name] = value as f32`, is
    /// logged, and is acknowledged on the next cook. The clock advances by real time on
    /// `Tick` while visible and not paused, and carries across swaps. `Tick` cooks the active
    /// worker when nothing is in flight and input is queued, the viewport or focus changed, a
    /// step is pending, it never cooked, or it wants a cook, is not paused and the last cook
    /// was at least `cook_interval` ago. While hidden nothing cooks; candidates still spawn
    /// and load, and warming waits. A newer `Staged` replaces the candidate.
    pub fn handle(&mut self, ev: SessionEvent, now: Instant) -> Vec<SessionAction> {
        let mut out = Vec::new();
        match ev {
            SessionEvent::BuildStarted { gen } => {
                self.newest_started = self.newest_started.max(gen);
            }
            SessionEvent::Staged { gen, path, trigger } => {
                self.staged(gen, path, trigger, &mut out)
            }
            SessionEvent::Loaded { w, info } => self.loaded(w, info, now, &mut out),
            SessionEvent::Cooked {
                w,
                reply,
                has_frame,
            } => self.cooked(w, reply, has_frame, now, &mut out),
            SessionEvent::Exited { w, exit } => {
                if self.active.as_ref().is_some_and(|a| a.id == w) {
                    self.active_failed(exit, false, now, &mut out);
                } else if self.cand.as_ref().is_some_and(|c| c.w.id == w) {
                    self.candidate_failed(exit, false, now, &mut out);
                }
            }
            SessionEvent::Input(e) => self.enqueue(e),
            SessionEvent::PointerHeld(held) => {
                self.pointer_held = held;
                if !held {
                    self.try_handoff(now, &mut out);
                }
            }
            SessionEvent::Viewport {
                width,
                height,
                scale,
            } => {
                self.view.viewport = clamp_viewport(Viewport {
                    width,
                    height,
                    scale,
                });
            }
            SessionEvent::Focus(f) => self.focused = f,
            SessionEvent::Visible(v) => {
                self.view.visible = v;
                // Hidden time never reaches the clock.
                self.last_tick = Some(now);
                if v {
                    self.drive_candidate(now, &mut out);
                    self.try_handoff(now, &mut out);
                }
            }
            SessionEvent::Command(cmd) => self.command(cmd, now, &mut out),
            SessionEvent::BusActivity | SessionEvent::RequestCook => {
                if self.active.is_some() {
                    self.step_pending = true;
                }
            }
            SessionEvent::Tick => self.tick(now, &mut out),
        }
        self.sync_view();
        out
    }

    /// Returns what the UI shows.
    pub fn view(&self) -> &SessionView {
        &self.view
    }

    /// Returns how many reload records were ever written. The history keeps only the last
    /// few, so this tells `Core` when a new one arrived.
    pub fn reload_count(&self) -> u64 {
        self.reloads
    }

    /// Returns how many inputs were dropped because the queue was full of non-move events.
    pub fn dropped_inputs(&self) -> u64 {
        self.dropped
    }

    /// Returns the inputs waiting for a cook, oldest first.
    pub fn queued_inputs(&self) -> impl Iterator<Item = &WireEvent> {
        self.queue.iter()
    }

    // ---- events -------------------------------------------------------------------------

    fn staged(&mut self, gen: u64, path: PathBuf, trigger: Instant, out: &mut Vec<SessionAction>) {
        // Invariant 7: a build older than the newest started one never runs.
        if gen < self.newest_started || self.newest_staged.is_some_and(|g| gen <= g) {
            return;
        }
        self.newest_started = self.newest_started.max(gen);
        self.newest_staged = Some(gen);
        self.drop_candidate(out);
        let restore = self.view.state.clone();
        self.spawn_candidate(Role::Build, gen, path, trigger, restore, out);
    }

    fn loaded(
        &mut self,
        w: WorkerId,
        info: ModuleInfo,
        now: Instant,
        out: &mut Vec<SessionAction>,
    ) {
        let Some(c) = self.cand.as_mut() else {
            return;
        };
        if c.w.id != w || c.stage != CandidateStage::Loading {
            return;
        }
        c.w.info = Some(info);
        c.stage = CandidateStage::Warming;
        self.drive_candidate(now, out);
    }

    fn cooked(
        &mut self,
        w: WorkerId,
        reply: CookReply,
        has_frame: bool,
        now: Instant,
        out: &mut Vec<SessionAction>,
    ) {
        if self.active.as_ref().is_some_and(|a| a.id == w) {
            self.active_cooked(reply, has_frame, now, out);
        } else if self.cand.as_ref().is_some_and(|c| c.w.id == w) {
            self.candidate_cooked(reply, has_frame, now, out);
        }
    }

    fn active_cooked(
        &mut self,
        reply: CookReply,
        has_frame: bool,
        now: Instant,
        out: &mut Vec<SessionAction>,
    ) {
        let Some(a) = self.active.as_mut() else {
            return;
        };
        if a.in_flight.as_ref().map(|f| f.seq) != Some(reply.seq) {
            return;
        }
        a.in_flight = None;
        a.cooked = true;
        a.wants_cook = reply.stats.wants_cook;
        let id = a.id;
        if !reply.ok && reply.panicked {
            // A panic poisons the instance; nothing it does from here on means anything.
            let text = reply.error.unwrap_or_else(|| "panel panicked".to_owned());
            self.active_failed(WorkerExit::CookFailed(text), true, now, out);
            return;
        }
        for e in &reply.edits {
            if e.serial <= a.applied {
                continue;
            }
            a.applied = e.serial;
            self.view.channels.insert(e.name.clone(), e.value as f32);
            if self.view.edits.len() >= self.cfg.edit_log.max(1) {
                self.view.edits.pop_front();
            }
            self.view.edits.push_back(EditRecord {
                serial: e.serial,
                name: e.name.clone(),
                value: e.value,
            });
        }
        if let Some(state) = reply.state {
            a.state = Some(state.clone());
            self.view.state = Some(state);
        }
        // Invariant 6: only the active worker's frames are published.
        if reply.ok && has_frame {
            out.push(SessionAction::Publish { w: id });
        }
        self.try_handoff(now, out);
    }

    fn candidate_cooked(
        &mut self,
        reply: CookReply,
        has_frame: bool,
        now: Instant,
        out: &mut Vec<SessionAction>,
    ) {
        let Some(c) = self.cand.as_mut() else {
            return;
        };
        let Some(flight) = c.w.in_flight.take_if(|f| f.seq == reply.seq) else {
            return;
        };
        if !reply.ok {
            let text = reply
                .error
                .unwrap_or_else(|| "its first cook failed".to_owned());
            self.candidate_failed(WorkerExit::CookFailed(text), true, now, out);
            return;
        }
        c.w.cooked = true;
        c.w.wants_cook = reply.stats.wants_cook;
        if let Some(state) = reply.state {
            c.w.state = Some(state);
        }
        // Candidate edits wait: after promotion the ack restarts at 0 and they come back.
        match reply.restore {
            RestoreOutcome::NotAsked => {}
            RestoreOutcome::Applied => c.carry = CarryNote::Carried,
            RestoreOutcome::Skipped(skip) => c.carry = CarryNote::Reset(skip),
            RestoreOutcome::Rejected => c.carry = CarryNote::Refused,
        }
        if flight.kind == CookKind::Warm {
            c.warmed = true;
        }
        if !has_frame {
            c.frameless += 1;
            if c.frameless > MAX_FRAMELESS {
                self.candidate_failed(
                    WorkerExit::CookFailed("it drew no frame".to_owned()),
                    true,
                    now,
                    out,
                );
            } else {
                self.drive_candidate(now, out);
            }
            return;
        }
        match c.stage {
            CandidateStage::Warming => {
                c.stage = CandidateStage::Ready;
                self.try_handoff(now, out);
            }
            CandidateStage::Handoff => self.promote(now, out),
            CandidateStage::Loading | CandidateStage::Ready => {}
        }
    }

    fn enqueue(&mut self, e: WireEvent) {
        if !e.is_valid() {
            self.dropped += 1;
            return;
        }
        if e.kind == kind::MOVE {
            if let Some(last) = self.queue.back_mut() {
                if last.kind == kind::MOVE {
                    *last = e;
                    return;
                }
            }
        }
        if self.queue.len() >= self.cfg.max_queue.max(1) {
            // Make room by coalescing the oldest move; never drop a press, key or text.
            match self.queue.iter().position(|q| q.kind == kind::MOVE) {
                Some(i) => {
                    self.queue.remove(i);
                }
                None => {
                    self.dropped += 1;
                    return;
                }
            }
        }
        self.queue.push_back(e);
    }

    fn command(&mut self, cmd: Cmd, now: Instant, out: &mut Vec<SessionAction>) {
        match cmd {
            Cmd::TogglePause => {
                self.view.paused = !self.view.paused;
                // There may have been no ticks at all during the pause.
                self.last_tick = Some(now);
                if self.view.paused {
                    out.push(SessionAction::Notice(Notice::Paused {
                        seconds: self.view.clock,
                    }));
                }
            }
            Cmd::Step => {
                self.view.clock += self.cfg.step;
                self.step_pending = true;
            }
            Cmd::Restart { carry } => {
                let restore = if carry { self.view.state.clone() } else { None };
                // A newer build on its way is the one the user means to run. Restarting the
                // build it replaces would throw it away, and Core would not stage the same
                // artifact again, so restart the newer build instead. That holds even while
                // a still newer build compiles: that one may fail, and if it lands, staged()
                // replaces this candidate anyway.
                let active_gen = self.active.as_ref().map(|a| a.gen);
                let newer = self.cand.as_ref().filter(|c| {
                    matches!(c.role, Role::Build | Role::Retry)
                        && active_gen.is_none_or(|g| c.w.gen > g)
                });
                if let Some(c) = newer {
                    let (gen, path) = (c.w.gen, c.w.path.clone());
                    self.drop_candidate(out);
                    // The reload now starts here; timing it from the save would count the
                    // aborted load and overstate it.
                    self.spawn_candidate(Role::Build, gen, path, now, restore, out);
                    return;
                }
                let build = self
                    .active
                    .as_ref()
                    .map(|a| (a.gen, a.path.clone()))
                    .or_else(|| self.last_build.clone());
                let Some((gen, path)) = build else {
                    return;
                };
                self.drop_candidate(out);
                self.last_failure = None;
                self.spawn_candidate(Role::UserRestart, gen, path, now, restore, out);
            }
        }
    }

    fn tick(&mut self, now: Instant, out: &mut Vec<SessionAction>) {
        if let Some(last) = self.last_tick {
            if self.view.visible && !self.view.paused {
                self.view.clock += now.saturating_duration_since(last).as_secs_f64();
            }
        }
        self.last_tick = Some(now);
        if !self.view.visible {
            return;
        }
        self.drive_candidate(now, out);
        self.try_handoff(now, out);
        self.pace_active(now, out);
    }

    // ---- candidate lifecycle ------------------------------------------------------------

    fn alloc_id(&mut self) -> WorkerId {
        self.next_id += 1;
        WorkerId(self.next_id)
    }

    fn spawn_candidate(
        &mut self,
        role: Role,
        gen: u64,
        path: PathBuf,
        trigger: Instant,
        restore: Option<StateCarry>,
        out: &mut Vec<SessionAction>,
    ) {
        let id = self.alloc_id();
        out.push(SessionAction::Spawn {
            w: id,
            path: path.clone(),
        });
        self.cand = Some(Candidate {
            w: Worker::new(id, gen, path),
            role,
            stage: CandidateStage::Loading,
            trigger,
            restore,
            offered: None,
            carried: false,
            carry: CarryNote::NoState,
            warmed: false,
            frameless: 0,
            handoff_events: Vec::new(),
            told_pointer: false,
        });
        if self.active.is_none() {
            self.view.run = RunState::Starting;
        }
    }

    /// Kills the candidate, if any, and gives inputs it took during a handoff back to the
    /// queue, in order, for the active worker.
    fn drop_candidate(&mut self, out: &mut Vec<SessionAction>) {
        if let Some(c) = self.cand.take() {
            out.push(SessionAction::Kill { w: c.w.id });
            self.requeue(c.handoff_events);
        }
    }

    fn requeue(&mut self, events: Vec<WireEvent>) {
        for e in events.into_iter().rev() {
            self.queue.push_front(e);
        }
    }

    /// Sends the candidate its next warm-up or handoff cook when it needs one.
    fn drive_candidate(&mut self, now: Instant, out: &mut Vec<SessionAction>) {
        if !self.view.visible {
            return;
        }
        let Some(c) = self.cand.as_mut() else {
            return;
        };
        if c.w.in_flight.is_some() {
            return;
        }
        let Some(info) = c.w.info.clone() else {
            return;
        };
        match c.stage {
            CandidateStage::Warming => {
                let restore = if c.warmed {
                    None
                } else {
                    match &c.restore {
                        None => {
                            c.carry = if c.role == Role::Retry {
                                CarryNote::Refused
                            } else {
                                CarryNote::NoState
                            };
                            None
                        }
                        // Invariant 4: state is offered only when carry_allowed says so.
                        Some(s) => match carry_allowed(s, &info.name, info.schema) {
                            Ok(()) => {
                                c.carry = CarryNote::Carried;
                                Some(s.clone())
                            }
                            Err(skip) => {
                                c.carry = CarryNote::Reset(skip);
                                None
                            }
                        },
                    }
                };
                if !c.warmed {
                    c.offered = restore.clone();
                }
                c.carried |= restore.is_some();
                let focus = Some(self.focused);
                let action = cook(
                    &self.view,
                    &mut c.w,
                    now,
                    CookKind::Warm,
                    Vec::new(),
                    0,
                    focus,
                    restore,
                );
                out.push(action);
            }
            CandidateStage::Handoff => {
                // A handoff cook drew nothing; keep cooking the frozen handoff until it does.
                let focus = (c.w.focus != Some(self.focused)).then_some(self.focused);
                let events = take_events(&mut self.queue, focus);
                c.handoff_events.extend(events.iter().cloned());
                let action = cook(
                    &self.view,
                    &mut c.w,
                    now,
                    CookKind::Handoff,
                    events,
                    0,
                    focus,
                    None,
                );
                out.push(action);
            }
            CandidateStage::Loading | CandidateStage::Ready => {}
        }
    }

    /// Starts the handoff once the candidate is ready, no pointer button is held and the
    /// active worker is idle. With no active worker the candidate promotes at once.
    fn try_handoff(&mut self, now: Instant, out: &mut Vec<SessionAction>) {
        if !self.view.visible {
            return;
        }
        let Some(c) = self.cand.as_mut() else {
            return;
        };
        if c.stage != CandidateStage::Ready {
            return;
        }
        let Some(a) = self.active.as_ref() else {
            self.promote(now, out);
            return;
        };
        if a.in_flight.is_some() {
            return;
        }
        // Invariant 8: a drag in progress belongs to the build that saw it start.
        if self.pointer_held {
            if !c.told_pointer {
                c.told_pointer = true;
                out.push(SessionAction::Notice(Notice::ReloadWaitsForPointer));
            }
            return;
        }
        let info = c.w.info.clone().unwrap_or_default();
        let latest = self.view.state.clone();
        let resend = c.restore.is_some()
            && latest != c.offered
            && latest
                .as_ref()
                .is_some_and(|s| carry_allowed(s, &info.name, info.schema).is_ok());
        if !resend {
            // The warm-up frame already shows the latest state; promote on it.
            self.promote(now, out);
            return;
        }
        // Freeze the active worker: from here its input queues for the candidate.
        c.stage = CandidateStage::Handoff;
        c.carried = true;
        let focus = (c.w.focus != Some(self.focused)).then_some(self.focused);
        let events = take_events(&mut self.queue, focus);
        c.handoff_events.extend(events.iter().cloned());
        let action = cook(
            &self.view,
            &mut c.w,
            now,
            CookKind::Handoff,
            events,
            0,
            focus,
            latest,
        );
        out.push(action);
    }

    /// Makes the candidate the active worker. Invariant 5: this runs only on a candidate
    /// frame, so the old worker is killed only after its replacement has drawn.
    fn promote(&mut self, now: Instant, out: &mut Vec<SessionAction>) {
        let Some(c) = self.cand.take() else {
            return;
        };
        if let Some(old) = self.active.take() {
            out.push(SessionAction::Kill { w: old.id });
        }
        let mut w = c.w;
        // A new instance numbers its edits from 1 again.
        w.applied = 0;
        let id = w.id;
        let gen = w.gen;
        self.view.module = w.info.clone();
        self.view.gen_running = Some(w.gen);
        // A carried instance whose save came back empty still holds the state it restored.
        if w.state.is_some() || c.carry != CarryNote::Carried {
            self.view.state = w.state.clone();
        }
        self.view.run = RunState::Running;
        self.last_build = Some((w.gen, w.path.clone()));
        self.active = Some(w);
        out.push(SessionAction::Publish { w: id });
        match c.role {
            Role::Build | Role::Retry => {
                let ms = now.saturating_duration_since(c.trigger).as_millis() as u64;
                self.record(gen, ReloadOutcome::Reloaded(c.carry), ms);
                if self.ever_ran {
                    out.push(SessionAction::Notice(Notice::Reloaded {
                        secs: ms as f64 / 1000.0,
                        carry: c.carry,
                    }));
                }
                self.last_failure = None;
            }
            // A restart is the same build again; its notice was shown when it began.
            Role::AutoRestart | Role::UserRestart => {}
        }
        self.ever_ran = true;
    }

    fn record(&mut self, gen: u64, outcome: ReloadOutcome, ms: u64) {
        if self.view.history.len() >= self.cfg.history.max(1) {
            self.view.history.pop_front();
        }
        self.view
            .history
            .push_back(ReloadRecord { gen, outcome, ms });
        self.reloads += 1;
    }

    fn module_name(&self) -> String {
        self.view
            .module
            .as_ref()
            .map(|m| m.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "The module".to_owned())
    }

    fn candidate_failed(
        &mut self,
        exit: WorkerExit,
        alive: bool,
        now: Instant,
        out: &mut Vec<SessionAction>,
    ) {
        let Some(c) = self.cand.take() else {
            return;
        };
        if alive {
            out.push(SessionAction::Kill { w: c.w.id });
        }
        self.requeue(c.handoff_events);
        match c.role {
            Role::Build if c.carried && c.w.gen >= self.newest_started => {
                // The carried state may be what broke it: try once more without it.
                self.spawn_candidate(Role::Retry, c.w.gen, c.w.path, c.trigger, None, out);
            }
            Role::Build | Role::Retry => {
                let ms = now.saturating_duration_since(c.trigger).as_millis() as u64;
                self.record(c.w.gen, ReloadOutcome::Failed(exit.clone()), ms);
                let notice = Notice::CandidateFailed {
                    gen: c.w.gen,
                    exit,
                    running: self.active.as_ref().map(|a| a.gen),
                };
                if self.active.is_none() {
                    self.view.run = RunState::Stopped {
                        reason: notice.clone(),
                    };
                }
                out.push(SessionAction::Notice(notice));
            }
            Role::AutoRestart => {
                self.stop(self.stop_reason(&exit), out);
            }
            Role::UserRestart => {
                if self.active.is_some() {
                    out.push(SessionAction::Notice(Notice::CandidateFailed {
                        gen: c.w.gen,
                        exit,
                        running: self.active.as_ref().map(|a| a.gen),
                    }));
                } else {
                    self.stop(self.stop_reason(&exit), out);
                }
            }
        }
    }

    fn stop_reason(&self, exit: &WorkerExit) -> Notice {
        match exit {
            WorkerExit::Hung(_) | WorkerExit::OverMemory(_) => {
                Notice::Stopped { exit: exit.clone() }
            }
            _ => Notice::ActiveStoppedAgain {
                name: self.module_name(),
            },
        }
    }

    fn active_failed(
        &mut self,
        exit: WorkerExit,
        alive: bool,
        now: Instant,
        out: &mut Vec<SessionAction>,
    ) {
        let Some(a) = self.active.take() else {
            return;
        };
        if alive {
            out.push(SessionAction::Kill { w: a.id });
        }
        if self.cand.is_some() {
            // A build is already on its way; it promotes without gates when ready.
            self.view.run = RunState::Starting;
            self.try_handoff(now, out);
            return;
        }
        if matches!(exit, WorkerExit::Hung(_) | WorkerExit::OverMemory(_)) {
            // Restarting a hang or a leak only repeats it.
            self.stop(Notice::Stopped { exit }, out);
            return;
        }
        let window = self.cfg.restart_window;
        if self
            .last_failure
            .is_some_and(|t| now.saturating_duration_since(t) < window)
        {
            let name = self.module_name();
            self.stop(Notice::ActiveStoppedAgain { name }, out);
            return;
        }
        self.last_failure = Some(now);
        let name = self.module_name();
        let restore = self.view.state.clone();
        self.spawn_candidate(Role::AutoRestart, a.gen, a.path, now, restore, out);
        out.push(SessionAction::Notice(Notice::ActiveRestarted {
            name,
            exit,
        }));
    }

    fn stop(&mut self, reason: Notice, out: &mut Vec<SessionAction>) {
        self.view.run = RunState::Stopped {
            reason: reason.clone(),
        };
        out.push(SessionAction::Notice(reason));
    }

    // ---- pacing -------------------------------------------------------------------------

    fn ready_worker(&self) -> Option<&Worker> {
        // The active worker is frozen during handoff and while a reply is in flight.
        if !self.view.visible
            || self
                .cand
                .as_ref()
                .is_some_and(|c| c.stage == CandidateStage::Handoff)
        {
            return None;
        }
        self.active.as_ref().filter(|a| a.in_flight.is_none())
    }

    /// Both the scheduler and the dispatch check use the last actual cook.
    pub(super) fn cook_deadline(&self, now: Instant) -> Option<Instant> {
        let worker = self.ready_worker()?;
        (!self.view.paused && worker.wants_cook).then(|| {
            worker.last_cook.map_or(now, |at| at + self.cfg.cook_interval)
        })
    }

    pub(super) fn pending(&self) -> bool {
        self.cand.is_some() || self.active.as_ref().is_some_and(|a| a.in_flight.is_some())
    }

    pub(super) fn input_due(&self) -> bool {
        self.ready_worker().is_some_and(|a| self.has_input(a))
    }

    fn has_input(&self, worker: &Worker) -> bool {
        !self.queue.is_empty()
            || worker.viewport != Some(self.view.viewport)
            || worker.focus != Some(self.focused)
            || self.step_pending
            || !worker.cooked
    }

    fn pace_active(&mut self, now: Instant, out: &mut Vec<SessionAction>) {
        if !self.input_due() && !self.cook_deadline(now).is_some_and(|at| at <= now) {
            return;
        }
        let Some(a) = self.active.as_mut() else {
            return;
        };
        let focus = (a.focus != Some(self.focused)).then_some(self.focused);
        let events = take_events(&mut self.queue, focus);
        let ack = a.applied;
        self.step_pending = false;
        let action = cook(
            &self.view,
            a,
            now,
            CookKind::Paced,
            events,
            ack,
            focus,
            None,
        );
        out.push(action);
    }

    fn sync_view(&mut self) {
        self.view.active = self.active.as_ref().map(|a| a.id);
        self.view.candidate = self.cand.as_ref().map(|c| CandidateView {
            w: c.w.id,
            gen: c.w.gen,
            stage: c.stage,
        });
    }
}

/// Takes up to one cook's worth of queued inputs. The worker puts a focus change in front of
/// the events and counts it against the ABI's cap, so a cook that carries `focus` takes one
/// event fewer; a full queue would otherwise make a job the worker refuses whole.
fn take_events(queue: &mut VecDeque<WireEvent>, focus: Option<bool>) -> Vec<WireEvent> {
    let cap = MAX_EVENTS_PER_COOK - usize::from(focus.is_some());
    let n = queue.len().min(cap);
    queue.drain(..n).collect()
}

/// Clamps a viewport to what a cook accepts: 1..=4096 pixels a side, scale 0.25..=16.
fn clamp_viewport(v: Viewport) -> Viewport {
    let max = gedk::host::MAX_DIMENSION;
    let scale = if v.scale.is_finite() {
        v.scale.clamp(0.25, 16.0)
    } else {
        1.0
    };
    Viewport {
        width: v.width.clamp(1, max),
        height: v.height.clamp(1, max),
        scale,
    }
}

/// Builds the cook for `w`, marks it in flight, and returns the action that sends it.
/// Invariant 2: callers check that nothing is in flight first.
#[allow(clippy::too_many_arguments)]
fn cook(
    view: &SessionView,
    w: &mut Worker,
    now: Instant,
    kind: CookKind,
    events: Vec<WireEvent>,
    edit_ack: u64,
    focus: Option<bool>,
    restore: Option<StateCarry>,
) -> SessionAction {
    debug_assert!(w.in_flight.is_none(), "a second cook for {:?}", w.id);
    w.seq += 1;
    w.in_flight = Some(InFlight { seq: w.seq, kind });
    w.viewport = Some(view.viewport);
    if focus.is_some() {
        w.focus = focus;
    }
    w.last_cook = Some(now);
    let job = CookJob {
        seq: w.seq,
        width: view.viewport.width,
        height: view.viewport.height,
        scale: view.viewport.scale,
        seconds: view.clock,
        inspect: None,
        channels: view.channels.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        driven: String::new(),
        events,
        edit_ack,
        focus,
        restore,
        a11y: false,
    };
    SessionAction::Cook { w: w.id, job }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::wire::{RestoreOutcome, WireEdit, WireStats};
    use std::collections::{BTreeMap, HashMap, HashSet};

    fn path(gen: u64) -> PathBuf {
        PathBuf::from(format!("/stage/m-{gen}.so"))
    }

    fn gen_of(p: &std::path::Path) -> u64 {
        let s = p.to_string_lossy();
        s.trim_start_matches("/stage/m-")
            .trim_end_matches(".so")
            .parse()
            .expect("test paths carry their generation")
    }

    fn info(name: &str, schema: u64) -> ModuleInfo {
        ModuleInfo {
            app_size: None,
            name: name.to_owned(),
            version: "1".to_owned(),
            schema,
        }
    }

    fn state(name: &str, schema: u64, v: f64) -> StateCarry {
        StateCarry::from_values(name, schema, &[v])
    }

    fn reply(seq: u64, frame: bool) -> CookReply {
        CookReply {
            seq,
            ok: true,
            frame: frame.then_some((480, 280)),
            ..CookReply::default()
        }
    }

    fn input(kind: u32, id: u32) -> WireEvent {
        WireEvent {
            kind,
            x: id as f32,
            pressed: true,
            code: 1,
            ..WireEvent::default()
        }
    }

    /// A session under test with a hand-driven clock.
    struct H {
        s: Session,
        now: Instant,
        start: Instant,
    }

    impl H {
        fn new() -> Self {
            let now = Instant::now();
            let mut s = Session::new(SessionConfig::default());
            s.handle(SessionEvent::Visible(true), now);
            Self { s, now, start: now }
        }

        fn ev(&mut self, ev: SessionEvent) -> Vec<SessionAction> {
            self.s.handle(ev, self.now)
        }

        fn tick(&mut self, ms: u64) -> Vec<SessionAction> {
            self.now += Duration::from_millis(ms);
            self.ev(SessionEvent::Tick)
        }

        fn stage(&mut self, gen: u64) -> WorkerId {
            self.ev(SessionEvent::BuildStarted { gen });
            let a = self.ev(SessionEvent::Staged {
                gen,
                path: path(gen),
                trigger: self.now,
            });
            spawned(&a).expect("a staged build spawns a candidate")
        }

        /// Loads `w` and returns its warm-up cook.
        fn load(&mut self, w: WorkerId, i: ModuleInfo) -> CookJob {
            let a = self.ev(SessionEvent::Loaded { w, info: i });
            cook_for(&a, w).expect("a loaded candidate is warmed")
        }

        fn answer(&mut self, w: WorkerId, r: CookReply) -> Vec<SessionAction> {
            self.ev(SessionEvent::Cooked {
                w,
                has_frame: r.frame.is_some(),
                reply: r,
            })
        }

        /// Runs build `gen` from staging to promotion with a module that saves `v`.
        fn run_build(&mut self, gen: u64, i: ModuleInfo, v: f64) -> (WorkerId, Vec<SessionAction>) {
            let w = self.stage(gen);
            let job = self.load(w, i.clone());
            let mut r = reply(job.seq, true);
            r.state = Some(state(&i.name, i.schema, v));
            if job.restore.is_some() {
                r.restore = RestoreOutcome::Applied;
            }
            let a = self.answer(w, r);
            (w, a)
        }
    }

    fn spawned(a: &[SessionAction]) -> Option<WorkerId> {
        a.iter().find_map(|x| match x {
            SessionAction::Spawn { w, .. } => Some(*w),
            _ => None,
        })
    }

    fn cook_for(a: &[SessionAction], who: WorkerId) -> Option<CookJob> {
        a.iter().find_map(|x| match x {
            SessionAction::Cook { w, job } if *w == who => Some(job.clone()),
            _ => None,
        })
    }

    fn killed(a: &[SessionAction]) -> Vec<WorkerId> {
        a.iter()
            .filter_map(|x| match x {
                SessionAction::Kill { w } => Some(*w),
                _ => None,
            })
            .collect()
    }

    fn published(a: &[SessionAction]) -> Vec<WorkerId> {
        a.iter()
            .filter_map(|x| match x {
                SessionAction::Publish { w } => Some(*w),
                _ => None,
            })
            .collect()
    }

    fn notices(a: &[SessionAction]) -> Vec<Notice> {
        a.iter()
            .filter_map(|x| match x {
                SessionAction::Notice(n) => Some(n.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn first_build_loads_warms_and_promotes_without_a_reload_notice() {
        let mut h = H::new();
        let w = h.stage(1);
        assert_eq!(h.s.view().run, RunState::Starting);
        let job = h.load(w, info("counter", 1));
        assert_eq!(job.seq, 1);
        assert_eq!(job.edit_ack, 0);
        assert_eq!(job.focus, Some(false));
        assert!(job.events.is_empty());
        assert_eq!(job.restore, None);
        let a = h.answer(w, reply(1, true));
        assert_eq!(published(&a), vec![w]);
        assert!(killed(&a).is_empty());
        assert!(notices(&a).is_empty());
        let v = h.s.view();
        assert_eq!(v.run, RunState::Running);
        assert_eq!(v.active, Some(w));
        assert_eq!(v.gen_running, Some(1));
        assert_eq!(v.module.as_ref().map(|m| m.name.as_str()), Some("counter"));
        assert_eq!(v.history.len(), 1);
        assert_eq!(h.s.reload_count(), 1);
    }

    #[test]
    fn reload_carries_state_and_kills_the_old_worker_after_the_new_frame() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 7.0);
        h.now += Duration::from_millis(1800);
        let w2 = h.stage(2);
        h.now += Duration::from_millis(300);
        let job = h.load(w2, info("counter", 1));
        assert_eq!(job.restore, Some(state("counter", 1, 7.0)));
        let mut r = reply(job.seq, true);
        r.restore = RestoreOutcome::Applied;
        r.state = Some(state("counter", 1, 7.0));
        let a = h.answer(w2, r);
        assert_eq!(killed(&a), vec![w1]);
        assert_eq!(published(&a), vec![w2]);
        let n = notices(&a);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].to_string(), "Reloaded in 0.3 s · state carried");
        assert_eq!(h.s.view().active, Some(w2));
        assert_eq!(h.s.view().gen_running, Some(2));
        assert!(matches!(
            h.s.view().history.back().map(|r| &r.outcome),
            Some(ReloadOutcome::Reloaded(CarryNote::Carried))
        ));
    }

    #[test]
    fn a_schema_change_resets_state_instead_of_offering_it() {
        let mut h = H::new();
        h.run_build(1, info("counter", 3), 1.0);
        let w2 = h.stage(2);
        let job = h.load(w2, info("counter", 4));
        assert_eq!(job.restore, None);
        let a = h.answer(w2, reply(job.seq, true));
        assert_eq!(
            notices(&a)[0].to_string(),
            "Reloaded in 0.0 s · state reset: schema 3 → 4"
        );
    }

    #[test]
    fn a_refused_restore_reloads_with_fresh_state() {
        let mut h = H::new();
        h.run_build(1, info("counter", 1), 1.0);
        let w2 = h.stage(2);
        let job = h.load(w2, info("counter", 1));
        let mut r = reply(job.seq, true);
        r.restore = RestoreOutcome::Rejected;
        let a = h.answer(w2, r);
        assert_eq!(
            notices(&a)[0].to_string(),
            "Reloaded in 0.0 s · the new build refused the saved state"
        );
        assert_eq!(h.s.view().active, Some(w2));
    }

    #[test]
    fn a_stateless_module_says_so() {
        let mut h = H::new();
        h.run_build(1, info("counter", 0), 0.0);
        let w2 = h.stage(2);
        let job = h.load(w2, info("counter", 0));
        let a = h.answer(w2, reply(job.seq, true));
        assert_eq!(
            notices(&a)[0].to_string(),
            "Reloaded in 0.0 s · this module keeps no state"
        );
    }

    #[test]
    fn state_that_changed_during_warming_is_resent_with_queued_input() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        let w2 = h.stage(2);
        let warm = h.load(w2, info("counter", 1));
        // The active module keeps running and changes its state while the candidate warms.
        h.ev(SessionEvent::Input(input(kind::BUTTON, 1)));
        let a = h.tick(16);
        let job = cook_for(&a, w1).expect("input cooks the active worker");
        assert_eq!(job.events.len(), 1);
        let mut r = reply(job.seq, true);
        r.state = Some(state("counter", 1, 2.0));
        h.answer(w1, r);
        // The candidate's warm frame arrives while the active worker is idle: handoff.
        let mut r = reply(warm.seq, true);
        r.restore = RestoreOutcome::Applied;
        let a = h.answer(w2, r);
        let handoff = cook_for(&a, w2).expect("changed state is sent again");
        assert_eq!(handoff.restore, Some(state("counter", 1, 2.0)));
        assert!(
            killed(&a).is_empty(),
            "the old worker lives until the handoff frame"
        );
        assert_eq!(
            h.s.view().candidate.as_ref().map(|c| c.stage),
            Some(CandidateStage::Handoff)
        );
        // Input during the handoff waits, and the frozen active worker is not cooked.
        h.ev(SessionEvent::Input(input(kind::KEY, 2)));
        let a = h.tick(16);
        assert!(cook_for(&a, w1).is_none());
        let mut r = reply(handoff.seq, true);
        r.restore = RestoreOutcome::Applied;
        let a = h.answer(w2, r);
        assert_eq!(killed(&a), vec![w1]);
        assert_eq!(published(&a), vec![w2]);
        // The queued key reaches the new active worker on its next cook.
        let a = h.tick(16);
        let next = cook_for(&a, w2).expect("the new active worker cooks queued input");
        assert_eq!(next.events, vec![input(kind::KEY, 2)]);
    }

    #[test]
    fn a_held_pointer_delays_the_handoff_and_says_why_once() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        h.ev(SessionEvent::PointerHeld(true));
        let w2 = h.stage(2);
        let job = h.load(w2, info("counter", 1));
        let a = h.answer(w2, reply(job.seq, true));
        assert!(killed(&a).is_empty());
        assert_eq!(notices(&a), vec![Notice::ReloadWaitsForPointer]);
        assert_eq!(
            notices(&a)[0].to_string(),
            "Reload waits for the pointer to lift"
        );
        let a = h.tick(16);
        assert!(notices(&a).is_empty(), "the notice is shown once");
        assert!(killed(&a).is_empty());
        let a = h.ev(SessionEvent::PointerHeld(false));
        assert_eq!(killed(&a), vec![w1]);
        assert_eq!(published(&a), vec![w2]);
    }

    #[test]
    fn a_candidate_that_crashes_with_state_is_retried_fresh_once_then_reported() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 5.0);
        let w2 = h.stage(2);
        let job = h.load(w2, info("counter", 1));
        assert!(job.restore.is_some());
        let crash = WorkerExit::Crashed {
            signal: Some(11),
            code: None,
        };
        let a = h.ev(SessionEvent::Exited {
            w: w2,
            exit: crash.clone(),
        });
        let w3 = spawned(&a).expect("one fresh retry");
        assert!(killed(&a).is_empty(), "an exited worker needs no kill");
        let job = h.load(w3, info("counter", 1));
        assert_eq!(job.restore, None);
        let a = h.ev(SessionEvent::Exited { w: w3, exit: crash });
        assert!(spawned(&a).is_none(), "only one retry");
        assert_eq!(
            notices(&a)[0].to_string(),
            "Build 2 stopped on start: signal 11 · still running build 1"
        );
        assert_eq!(h.s.view().active, Some(w1));
        assert_eq!(h.s.view().run, RunState::Running);
        assert!(matches!(
            h.s.view().history.back().map(|r| &r.outcome),
            Some(ReloadOutcome::Failed(_))
        ));
    }

    #[test]
    fn a_retried_build_that_then_works_reports_the_refused_state() {
        let mut h = H::new();
        h.run_build(1, info("counter", 1), 5.0);
        let w2 = h.stage(2);
        let job = h.load(w2, info("counter", 1));
        let mut r = reply(job.seq, false);
        r.ok = false;
        r.error = Some("panel panicked".into());
        r.panicked = true;
        let a = h.answer(w2, r);
        assert_eq!(killed(&a), vec![w2], "a live failed candidate is killed");
        let w3 = spawned(&a).expect("a fresh retry");
        let job = h.load(w3, info("counter", 1));
        let a = h.answer(w3, reply(job.seq, true));
        assert_eq!(
            notices(&a)[0].to_string(),
            "Reloaded in 0.0 s · the new build refused the saved state"
        );
    }

    #[test]
    fn a_stateless_candidate_failure_is_not_retried() {
        let mut h = H::new();
        h.run_build(1, info("counter", 0), 0.0);
        let w2 = h.stage(2);
        let job = h.load(w2, info("counter", 0));
        let mut r = reply(job.seq, false);
        r.ok = false;
        r.error = Some("create returned nothing".into());
        let a = h.answer(w2, r);
        assert!(spawned(&a).is_none());
        assert_eq!(
            notices(&a)[0].to_string(),
            "Build 2 stopped on start: create returned nothing · still running build 1"
        );
    }

    #[test]
    fn a_first_build_that_fails_to_load_stops_the_session() {
        let mut h = H::new();
        let w = h.stage(1);
        let a = h.ev(SessionEvent::Exited {
            w,
            exit: WorkerExit::LoadFailed("This library has no gedk_module export.".into()),
        });
        assert_eq!(
            notices(&a)[0].to_string(),
            "Build 1 stopped on start: This library has no gedk_module export"
        );
        assert!(matches!(h.s.view().run, RunState::Stopped { .. }));
    }

    #[test]
    fn an_active_crash_restarts_once_with_its_state_and_stops_on_the_second() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 9.0);
        let crash = WorkerExit::Crashed {
            signal: Some(11),
            code: None,
        };
        let a = h.ev(SessionEvent::Exited {
            w: w1,
            exit: crash.clone(),
        });
        assert_eq!(
            notices(&a)[0].to_string(),
            "counter stopped: signal 11 · restarted with its last state"
        );
        let w2 = spawned(&a).expect("a restart");
        assert_eq!(h.s.view().run, RunState::Starting);
        let job = h.load(w2, info("counter", 1));
        assert_eq!(job.restore, Some(state("counter", 1, 9.0)));
        let a = h.answer(w2, reply(job.seq, true));
        assert_eq!(published(&a), vec![w2]);
        assert!(notices(&a).is_empty(), "a restart is not a reload");
        assert_eq!(h.s.view().gen_running, Some(1));
        h.now += Duration::from_secs(3);
        let a = h.ev(SessionEvent::Exited { w: w2, exit: crash });
        assert!(spawned(&a).is_none());
        assert_eq!(
            notices(&a)[0].to_string(),
            "counter stopped again · Shift+F5 restarts it"
        );
        assert!(matches!(h.s.view().run, RunState::Stopped { .. }));
        assert_eq!(h.s.view().state, Some(state("counter", 1, 9.0)));
        // Shift+F5 restarts the stopped build with its last state.
        let a = h.ev(SessionEvent::Command(Cmd::Restart { carry: true }));
        let w3 = spawned(&a).expect("restart from stopped");
        let job = h.load(w3, info("counter", 1));
        assert_eq!(job.restore, Some(state("counter", 1, 9.0)));
    }

    #[test]
    fn crashes_further_apart_than_the_window_each_restart() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        let crash = WorkerExit::Crashed {
            signal: None,
            code: Some(101),
        };
        let a = h.ev(SessionEvent::Exited {
            w: w1,
            exit: crash.clone(),
        });
        let w2 = spawned(&a).unwrap();
        let job = h.load(w2, info("counter", 1));
        h.answer(w2, reply(job.seq, true));
        h.now += Duration::from_secs(11);
        let a = h.ev(SessionEvent::Exited { w: w2, exit: crash });
        assert!(spawned(&a).is_some());
        assert_eq!(
            notices(&a)[0].to_string(),
            "counter stopped: exit code 101 · restarted with its last state"
        );
    }

    #[test]
    fn a_hung_or_bloated_active_worker_is_stopped_not_restarted() {
        for (exit, copy) in [
            (
                WorkerExit::Hung(Duration::from_secs(5)),
                "Not responding after 5 s · stopped",
            ),
            (
                WorkerExit::OverMemory(4 << 30),
                "Used more than 4 GB · stopped",
            ),
        ] {
            let mut h = H::new();
            let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
            let a = h.ev(SessionEvent::Exited { w: w1, exit });
            assert!(spawned(&a).is_none());
            assert_eq!(notices(&a)[0].to_string(), copy);
            assert!(matches!(h.s.view().run, RunState::Stopped { .. }));
        }
    }

    #[test]
    fn a_panicked_active_worker_is_killed_and_restarted() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        let a = h.tick(16);
        let job = cook_for(&a, w1);
        // The promoted worker already cooked at this viewport and focus, so nothing is due.
        assert!(job.is_none());
        h.ev(SessionEvent::Input(input(kind::BUTTON, 1)));
        let a = h.tick(16);
        let job = cook_for(&a, w1).unwrap();
        let mut r = reply(job.seq, false);
        r.ok = false;
        r.panicked = true;
        r.error = Some("panel panicked".into());
        let a = h.answer(w1, r);
        assert_eq!(killed(&a), vec![w1]);
        assert!(spawned(&a).is_some());
        assert_eq!(
            notices(&a)[0].to_string(),
            "counter stopped: panel panicked · restarted with its last state"
        );
    }

    #[test]
    fn an_active_failure_with_a_candidate_waiting_promotes_it_without_gates() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        h.ev(SessionEvent::PointerHeld(true));
        let w2 = h.stage(2);
        let job = h.load(w2, info("counter", 1));
        h.answer(w2, reply(job.seq, true));
        assert_eq!(h.s.view().active, Some(w1), "the pointer holds the handoff");
        let a = h.ev(SessionEvent::Exited {
            w: w1,
            exit: WorkerExit::Crashed {
                signal: Some(6),
                code: None,
            },
        });
        assert_eq!(published(&a), vec![w2]);
        assert!(spawned(&a).is_none());
        assert_eq!(h.s.view().active, Some(w2));
    }

    #[test]
    fn stale_generations_never_spawn() {
        let mut h = H::new();
        h.ev(SessionEvent::BuildStarted { gen: 3 });
        let a = h.ev(SessionEvent::Staged {
            gen: 2,
            path: path(2),
            trigger: h.now,
        });
        assert!(spawned(&a).is_none());
        let w = h.stage(3);
        let a = h.ev(SessionEvent::Staged {
            gen: 3,
            path: path(3),
            trigger: h.now,
        });
        assert!(spawned(&a).is_none(), "a generation is staged once");
        assert_eq!(h.s.view().candidate.as_ref().map(|c| c.w), Some(w));
    }

    #[test]
    fn a_newer_build_replaces_the_candidate() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        let w2 = h.stage(2);
        h.load(w2, info("counter", 1));
        h.ev(SessionEvent::BuildStarted { gen: 3 });
        let a = h.ev(SessionEvent::Staged {
            gen: 3,
            path: path(3),
            trigger: h.now,
        });
        assert_eq!(killed(&a), vec![w2]);
        let w3 = spawned(&a).unwrap();
        assert_ne!(w3, w2);
        assert_eq!(h.s.view().active, Some(w1));
        // A late answer from the replaced candidate is ignored.
        let a = h.answer(w2, reply(1, true));
        assert!(a.is_empty());
    }

    #[test]
    fn a_hidden_tab_loads_candidates_but_does_not_cook() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        h.ev(SessionEvent::Visible(false));
        h.ev(SessionEvent::Input(input(kind::KEY, 1)));
        let a = h.tick(100);
        assert!(a.is_empty());
        let w2 = h.stage(2);
        let a = h.ev(SessionEvent::Loaded {
            w: w2,
            info: info("counter", 1),
        });
        assert!(cook_for(&a, w2).is_none(), "warming waits for the tab");
        let a = h.ev(SessionEvent::Visible(true));
        assert!(cook_for(&a, w2).is_some());
        let a = h.tick(16);
        assert!(
            cook_for(&a, w1).is_some(),
            "queued input cooks once visible"
        );
    }

    #[test]
    fn active_edits_are_applied_logged_and_acknowledged() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        h.ev(SessionEvent::Input(input(kind::BUTTON, 1)));
        let a = h.tick(16);
        let job = cook_for(&a, w1).unwrap();
        assert_eq!(job.edit_ack, 0);
        let mut r = reply(job.seq, true);
        r.edits = vec![
            WireEdit {
                serial: 1,
                name: "gain".into(),
                value: 0.5,
            },
            WireEdit {
                serial: 2,
                name: "mix".into(),
                value: 2.0,
            },
        ];
        h.answer(w1, r);
        let v = h.s.view();
        assert_eq!(v.channels.get("gain"), Some(&0.5));
        assert_eq!(v.channels.get("mix"), Some(&2.0));
        assert_eq!(v.edits.len(), 2);
        h.ev(SessionEvent::Input(input(kind::BUTTON, 2)));
        let a = h.tick(16);
        let job = cook_for(&a, w1).unwrap();
        assert_eq!(job.edit_ack, 2);
        assert_eq!(
            job.channels,
            vec![("gain".to_owned(), 0.5), ("mix".to_owned(), 2.0)]
        );
        // A repeated serial is not applied twice.
        let mut r = reply(job.seq, true);
        r.edits = vec![WireEdit {
            serial: 2,
            name: "mix".into(),
            value: 9.0,
        }];
        h.answer(w1, r);
        assert_eq!(h.s.view().channels.get("mix"), Some(&2.0));
    }

    #[test]
    fn candidate_edits_wait_for_promotion_and_the_ack_restarts() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        let w2 = h.stage(2);
        let job = h.load(w2, info("counter", 1));
        let mut r = reply(job.seq, true);
        r.edits = vec![WireEdit {
            serial: 1,
            name: "gain".into(),
            value: 0.25,
        }];
        h.answer(w2, r);
        assert_eq!(h.s.view().active, Some(w2));
        assert!(
            h.s.view().channels.is_empty(),
            "candidate edits are ignored"
        );
        let _ = w1;
        h.ev(SessionEvent::Input(input(kind::KEY, 1)));
        let a = h.tick(16);
        assert_eq!(cook_for(&a, w2).unwrap().edit_ack, 0);
    }

    #[test]
    fn pacing_follows_wants_cook_the_interval_pause_and_step() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        // Make the module ask for more cooks.
        h.ev(SessionEvent::Input(input(kind::KEY, 1)));
        let a = h.tick(16);
        let job = cook_for(&a, w1).unwrap();
        let mut r = reply(job.seq, true);
        r.stats = WireStats {
            wants_cook: true,
            ..WireStats::default()
        };
        let seq = job.seq;
        let a = h.answer(w1, r.clone());
        assert_eq!(published(&a), vec![w1]);
        let a = h.tick(5);
        assert!(
            cook_for(&a, w1).is_none(),
            "16 ms have not passed since the cook"
        );
        let a = h.tick(12);
        let job = cook_for(&a, w1).expect("an animating module cooks again");
        assert!(job.seq > seq);
        r.seq = job.seq;
        h.answer(w1, r.clone());
        // Paused: no paced cooks, but the clock stands still and input still cooks.
        let a = h.ev(SessionEvent::Command(Cmd::TogglePause));
        let paused_at = h.s.view().clock;
        assert_eq!(
            notices(&a)[0].to_string(),
            format!("Paused at {paused_at:.2} s")
        );
        let a = h.tick(100);
        assert!(cook_for(&a, w1).is_none());
        assert_eq!(h.s.view().clock, paused_at);
        h.ev(SessionEvent::Input(input(kind::KEY, 2)));
        let a = h.tick(1);
        let job = cook_for(&a, w1).expect("input cooks while paused");
        r.seq = job.seq;
        h.answer(w1, r.clone());
        // Step adds 1/60 s and cooks once.
        h.ev(SessionEvent::Command(Cmd::Step));
        let a = h.tick(1);
        let job = cook_for(&a, w1).expect("a step cooks once");
        assert!((job.seconds - (paused_at + 1.0 / 60.0)).abs() < 1e-9);
        r.seq = job.seq;
        h.answer(w1, r);
        let a = h.tick(50);
        assert!(cook_for(&a, w1).is_none(), "one cook per step");
        h.ev(SessionEvent::Command(Cmd::TogglePause));
        assert!(!h.s.view().paused);
    }

    #[test]
    fn the_clock_runs_only_while_visible_and_carries_across_reloads() {
        let mut h = H::new();
        h.run_build(1, info("counter", 1), 1.0);
        h.tick(0);
        h.tick(500);
        let c = h.s.view().clock;
        assert!((c - 0.5).abs() < 1e-6, "{c}");
        h.ev(SessionEvent::Visible(false));
        h.tick(1000);
        h.ev(SessionEvent::Visible(true));
        h.tick(250);
        let c = h.s.view().clock;
        assert!((c - 0.75).abs() < 1e-6, "{c}");
        let w2 = h.stage(2);
        let job = h.load(w2, info("counter", 1));
        assert!((job.seconds - 0.75).abs() < 1e-6);
        let _ = h.start;
    }

    #[test]
    fn viewport_and_focus_changes_cook_the_active_worker() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        h.ev(SessionEvent::Viewport {
            width: 9000,
            height: 0,
            scale: f32::NAN,
        });
        let a = h.tick(16);
        let job = cook_for(&a, w1).unwrap();
        assert_eq!((job.width, job.height, job.scale), (4096, 1, 1.0));
        assert_eq!(job.focus, None);
        h.answer(w1, reply(job.seq, false));
        h.ev(SessionEvent::Focus(true));
        let a = h.tick(16);
        let job = cook_for(&a, w1).unwrap();
        assert_eq!(job.focus, Some(true));
    }

    #[test]
    fn moves_coalesce_and_other_input_keeps_its_order() {
        let mut s = Session::new(SessionConfig {
            max_queue: 3,
            ..SessionConfig::default()
        });
        let now = Instant::now();
        s.handle(SessionEvent::Input(input(kind::MOVE, 1)), now);
        s.handle(SessionEvent::Input(input(kind::MOVE, 2)), now);
        s.handle(SessionEvent::Input(input(kind::BUTTON, 3)), now);
        s.handle(SessionEvent::Input(input(kind::MOVE, 4)), now);
        let ids: Vec<u32> = s.queued_inputs().map(|e| e.x as u32).collect();
        assert_eq!(ids, vec![2, 3, 4]);
        // Full: the oldest move makes room.
        s.handle(SessionEvent::Input(input(kind::KEY, 5)), now);
        let ids: Vec<u32> = s.queued_inputs().map(|e| e.x as u32).collect();
        assert_eq!(ids, vec![3, 4, 5]);
        s.handle(SessionEvent::Input(input(kind::KEY, 6)), now);
        let ids: Vec<u32> = s.queued_inputs().map(|e| e.x as u32).collect();
        assert_eq!(ids, vec![3, 5, 6]);
        s.handle(SessionEvent::Input(input(kind::KEY, 7)), now);
        assert_eq!(s.dropped_inputs(), 1);
        // An invalid event is refused.
        let mut bad = input(kind::KEY, 8);
        bad.x = f32::NAN;
        s.handle(SessionEvent::Input(bad), now);
        assert_eq!(s.dropped_inputs(), 2);
    }

    #[test]
    fn a_failed_handoff_replays_its_input_to_the_old_worker_in_order() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        let w2 = h.stage(2);
        let warm = h.load(w2, info("counter", 1));
        // Change the active state so the handoff resends it.
        h.ev(SessionEvent::Input(input(kind::BUTTON, 1)));
        let a = h.tick(16);
        let job = cook_for(&a, w1).unwrap();
        let mut r = reply(job.seq, true);
        r.state = Some(state("counter", 1, 2.0));
        h.answer(w1, r);
        h.ev(SessionEvent::Input(input(kind::KEY, 2)));
        h.ev(SessionEvent::Input(input(kind::KEY, 3)));
        let a = h.answer(w2, reply(warm.seq, true));
        let handoff = cook_for(&a, w2).unwrap();
        let ids: Vec<u32> = handoff.events.iter().map(|e| e.x as u32).collect();
        assert_eq!(ids, vec![2, 3]);
        h.ev(SessionEvent::Input(input(kind::KEY, 4)));
        let a = h.ev(SessionEvent::Exited {
            w: w2,
            exit: WorkerExit::Crashed {
                signal: Some(11),
                code: None,
            },
        });
        // It carried state, so one fresh retry starts; the old worker gets the input back.
        assert!(spawned(&a).is_some());
        let a = h.tick(16);
        let job = cook_for(&a, w1).expect("the unfrozen active worker cooks");
        let ids: Vec<u32> = job.events.iter().map(|e| e.x as u32).collect();
        assert_eq!(ids, vec![2, 3, 4]);
    }

    #[test]
    fn restart_fresh_swaps_in_a_new_instance_of_the_same_build() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 4.0);
        let a = h.ev(SessionEvent::Command(Cmd::Restart { carry: false }));
        let w2 = spawned(&a).unwrap();
        assert!(
            killed(&a).is_empty(),
            "the old instance runs until the new one draws"
        );
        let job = h.load(w2, info("counter", 1));
        assert_eq!(job.restore, None);
        let a = h.answer(w2, reply(job.seq, true));
        assert_eq!(killed(&a), vec![w1]);
        assert_eq!(published(&a), vec![w2]);
        assert!(notices(&a).is_empty());
        assert_eq!(h.s.view().gen_running, Some(1));
    }

    #[test]
    fn restart_during_a_reload_restarts_the_newer_build() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 4.0);
        let w2 = h.stage(2);
        h.load(w2, info("counter", 1));
        let a = h.ev(SessionEvent::Command(Cmd::Restart { carry: false }));
        assert_eq!(killed(&a), vec![w2]);
        let restarted = a.iter().find_map(|x| match x {
            SessionAction::Spawn { w, path } => Some((*w, path.clone())),
            _ => None,
        });
        let (w3, p) = restarted.expect("the newer build starts again");
        assert_eq!(p, path(2), "build 2 is not thrown away for build 1");
        let job = h.load(w3, info("counter", 1));
        assert_eq!(job.restore, None, "a fresh restart carries no state");
        let a = h.answer(w3, reply(job.seq, true));
        assert_eq!(killed(&a), vec![w1]);
        assert_eq!(h.s.view().gen_running, Some(2));
    }

    #[test]
    fn restart_while_a_newer_build_compiles_keeps_the_loading_build() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 4.0);
        let w2 = h.stage(2);
        h.load(w2, info("counter", 1));
        h.ev(SessionEvent::BuildStarted { gen: 3 });
        h.now += Duration::from_millis(900);
        let a = h.ev(SessionEvent::Command(Cmd::Restart { carry: true }));
        assert_eq!(killed(&a), vec![w2], "build 1 keeps running");
        let restarted = a.iter().find_map(|x| match x {
            SessionAction::Spawn { w, path } => Some((*w, path.clone())),
            _ => None,
        });
        let (w3, p) = restarted.expect("the loading build starts again");
        assert_eq!(p, path(2), "build 2 is not thrown away for build 1");
        assert_eq!(h.s.view().active, Some(w1));
        assert_eq!(h.s.view().gen_running, Some(1));
        let job = h.load(w3, info("counter", 1));
        assert_eq!(job.restore, Some(state("counter", 1, 4.0)));
        h.now += Duration::from_millis(100);
        let mut r = reply(job.seq, true);
        r.restore = RestoreOutcome::Applied;
        let a = h.answer(w3, r);
        assert_eq!(killed(&a), vec![w1]);
        assert_eq!(h.s.view().gen_running, Some(2));
        let rec = h.s.view().history.back().cloned().expect("a reload record");
        assert_eq!(rec.gen, 2);
        assert_eq!(
            rec.ms, 100,
            "the reload is timed from the restart, not the save"
        );
    }

    #[test]
    fn a_full_queue_and_a_focus_change_fit_one_cook() {
        let mut h = H::new();
        let (w1, _) = h.run_build(1, info("counter", 1), 1.0);
        let cap = MAX_EVENTS_PER_COOK;
        for i in 0..cap {
            h.ev(SessionEvent::Input(input(kind::KEY, i as u32)));
        }
        assert_eq!(h.s.queued_inputs().count(), cap);
        h.ev(SessionEvent::Focus(true));
        let a = h.tick(16);
        let job = cook_for(&a, w1).expect("queued input cooks");
        assert_eq!(job.focus, Some(true));
        // The worker counts the focus event against the same cap and refuses a job over it.
        assert_eq!(job.events.len() + 1, cap);
        assert_eq!(h.s.queued_inputs().count(), 1, "the last key waits");
        h.answer(w1, reply(job.seq, true));
        let a = h.tick(16);
        let job = cook_for(&a, w1).expect("the rest cooks next");
        assert_eq!(job.focus, None);
        let ids: Vec<u32> = job.events.iter().map(|e| e.x as u32).collect();
        assert_eq!(ids, vec![cap as u32 - 1]);
    }

    #[test]
    fn a_candidate_that_never_draws_fails_after_its_allowance() {
        let mut h = H::new();
        h.run_build(1, info("counter", 0), 0.0);
        let w2 = h.stage(2);
        let mut job = h.load(w2, info("counter", 0));
        let mut last = Vec::new();
        for _ in 0..=MAX_FRAMELESS {
            last = h.answer(w2, reply(job.seq, false));
            if let Some(j) = cook_for(&last, w2) {
                job = j;
            }
        }
        assert_eq!(
            notices(&last)[0].to_string(),
            "Build 2 stopped on start: it drew no frame · still running build 1"
        );
    }

    #[test]
    fn exit_phrases_and_notice_copy() {
        let cases = [
            (
                Notice::Building {
                    name: "counter".into(),
                },
                "Building counter…",
            ),
            (
                Notice::BuildFailed {
                    errors: 1,
                    running: None,
                },
                "Build failed · 1 error",
            ),
            (
                Notice::BuildFailed {
                    errors: 2,
                    running: Some(13),
                },
                "Build failed · 2 errors · still running build 13",
            ),
            (
                Notice::CandidateFailed {
                    gen: 14,
                    exit: WorkerExit::Protocol("reply seq 3 does not match job seq 2".into()),
                    running: Some(13),
                },
                "Build 14 stopped on start: protocol error: reply seq 3 does not match job seq 2 · still running build 13",
            ),
            (
                Notice::CandidateFailed {
                    gen: 2,
                    exit: WorkerExit::SpawnFailed("No such file or directory".into()),
                    running: None,
                },
                "Build 2 stopped on start: could not start: No such file or directory",
            ),
        ];
        for (n, copy) in cases {
            assert_eq!(n.to_string(), copy);
        }
    }

    // ---- the seeded random walk ---------------------------------------------------------

    /// A 64-bit xorshift generator: small, seedable and the same everywhere.
    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        fn chance(&mut self, percent: u64) -> bool {
            self.below(100) < percent
        }
    }

    /// One fake worker: what a launcher-backed worker would answer.
    struct FakeWorker {
        gen: u64,
        info: Option<ModuleInfo>,
        job: Option<CookJob>,
        counter: f64,
        serial: u64,
        framed: bool,
        last_input: Option<u32>,
    }

    /// The fake launcher's world plus the invariant bookkeeping.
    struct World {
        rng: XorShift,
        s: Session,
        now: Instant,
        alive: BTreeMap<WorkerId, FakeWorker>,
        dead: HashSet<WorkerId>,
        newest_started: u64,
        unstaged: Vec<u64>,
        last_running: Option<u64>,
        pointer_held: bool,
        next_input: u32,
        sent: Vec<WireEvent>,
        delivered: HashMap<u32, Vec<WorkerId>>,
        framed: HashSet<WorkerId>,
        /// How often each interesting path ran, so the walk provably reaches them.
        seen: BTreeMap<&'static str, u64>,
    }

    fn module_for(gen: u64) -> ModuleInfo {
        let schema = if gen.is_multiple_of(7) {
            0
        } else if gen.is_multiple_of(5) {
            2
        } else {
            1
        };
        let name = if gen.is_multiple_of(11) { "other" } else { "m" };
        info(name, schema)
    }

    impl World {
        fn new(seed: u64) -> Self {
            Self {
                rng: XorShift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
                s: Session::new(SessionConfig::default()),
                now: Instant::now(),
                alive: BTreeMap::new(),
                dead: HashSet::new(),
                newest_started: 0,
                unstaged: Vec::new(),
                last_running: None,
                pointer_held: false,
                next_input: 0,
                sent: Vec::new(),
                delivered: HashMap::new(),
                framed: HashSet::new(),
                seen: BTreeMap::new(),
            }
        }

        /// Feeds one event and checks every invariant against the actions it produced.
        fn feed(&mut self, ev: SessionEvent) {
            let before = self.s.view().clone();
            let panicked_active = match &ev {
                SessionEvent::Cooked { w, reply, .. } => {
                    Some(*w) == before.active && reply.panicked && !reply.ok
                }
                SessionEvent::Exited { w, .. } => Some(*w) == before.active,
                _ => false,
            };
            let releasing = matches!(ev, SessionEvent::PointerHeld(false));
            let restarting = matches!(ev, SessionEvent::Command(Cmd::Restart { .. }));
            let loading = before.candidate.as_ref().map(|c| c.gen);
            let actions = self.s.handle(ev, self.now);
            let after = self.s.view().clone();
            let mut active_now = before.active;
            let mut publishes = Vec::new();
            for a in &actions {
                match a {
                    SessionAction::Spawn { w, path } => {
                        let gen = gen_of(path);
                        // Invariant 7: only a restart of the running or loading build may
                        // be older.
                        assert!(
                            gen >= self.newest_started
                                || Some(gen) == self.last_running
                                || (restarting && Some(gen) == loading),
                            "stale gen {gen} spawned; newest started {}",
                            self.newest_started
                        );
                        assert!(!self.alive.contains_key(w) && !self.dead.contains(w));
                        self.alive.insert(
                            *w,
                            FakeWorker {
                                gen,
                                info: None,
                                job: None,
                                counter: 0.0,
                                serial: 0,
                                framed: false,
                                last_input: None,
                            },
                        );
                        // Invariant 1.
                        assert!(self.alive.len() <= 2, "{} workers alive", self.alive.len());
                    }
                    SessionAction::Cook { w, job } => {
                        let fw = self.alive.get_mut(w).expect("cook for a live worker");
                        // Invariant 2.
                        assert!(fw.job.is_none(), "second cook in flight for {w:?}");
                        let i = fw.info.clone().expect("cook after load");
                        // Invariant 4.
                        if let Some(r) = &job.restore {
                            assert!(carry_allowed(r, &i.name, i.schema).is_ok());
                        }
                        for e in &job.events {
                            let id = e.x as u32;
                            // Invariant 3, order within a worker.
                            assert!(
                                fw.last_input.is_none_or(|l| id > l),
                                "input {id} out of order on {w:?}"
                            );
                            fw.last_input = Some(id);
                            // Invariant 3, one live recipient.
                            let to = self.delivered.entry(id).or_default();
                            for prev in to.iter() {
                                assert!(
                                    self.dead.contains(prev),
                                    "input {id} reached {prev:?} and {w:?}"
                                );
                            }
                            to.push(*w);
                        }
                        fw.job = Some(job.clone());
                    }
                    SessionAction::Kill { w } => {
                        assert!(self.alive.remove(w).is_some(), "kill of a dead worker");
                        self.dead.insert(*w);
                        if Some(*w) == before.active && !panicked_active {
                            // Invariant 5: the replacement drew first.
                            let promoted = actions.iter().any(|x| {
                                matches!(x,
                                SessionAction::Publish { w: p } if *p != *w
                                    && self.framed.contains(p))
                            });
                            assert!(promoted, "active {w:?} killed before a ready frame");
                            // Invariant 8: promoting straight from Ready starts and ends
                            // a handoff at once. One already under way may finish.
                            let from_ready = before
                                .candidate
                                .as_ref()
                                .is_some_and(|c| c.stage == CandidateStage::Ready);
                            if from_ready && !releasing {
                                assert!(!self.pointer_held, "handoff while the pointer is held");
                            }
                        }
                        if active_now == Some(*w) {
                            active_now = None;
                        }
                    }
                    SessionAction::Publish { w } => publishes.push(*w),
                    SessionAction::Notice(n) => {
                        let what = match n {
                            Notice::Reloaded { .. } => "reloaded",
                            Notice::ReloadWaitsForPointer => "pointer wait",
                            Notice::CandidateFailed { .. } => "candidate failed",
                            Notice::ActiveRestarted { .. } => "active restarted",
                            Notice::ActiveStoppedAgain { .. } => "stopped again",
                            Notice::Stopped { .. } => "stopped",
                            Notice::Paused { .. } => "paused",
                            _ => "other",
                        };
                        *self.seen.entry(what).or_default() += 1;
                    }
                }
            }
            // Invariant 6.
            for w in &publishes {
                assert!(
                    Some(*w) == after.active || Some(*w) == before.active,
                    "published {w:?}, not the active worker"
                );
                assert!(self.framed.contains(w), "published {w:?} before it drew");
            }
            if let Some(last) = publishes.last() {
                if before.active != after.active {
                    assert_eq!(Some(*last), after.active);
                }
            }
            // Invariant 8: a handoff never starts under a held pointer.
            let started_handoff = after
                .candidate
                .as_ref()
                .is_some_and(|c| c.stage == CandidateStage::Handoff)
                && before.candidate.as_ref().is_some_and(|c| {
                    c.stage == CandidateStage::Ready
                        && Some(c.w) == after.candidate.as_ref().map(|a| a.w)
                });
            if started_handoff {
                assert!(!self.pointer_held);
                *self.seen.entry("handoff cook").or_default() += 1;
            }
            assert!(self.alive.len() <= 2);
            if let Some(g) = after.gen_running {
                self.last_running = Some(g);
            }
            let _ = active_now;
        }

        fn step(&mut self) {
            let r = self.rng.below(100);
            match r {
                0..=3 => {
                    self.newest_started += 1;
                    let gen = self.newest_started;
                    self.feed(SessionEvent::BuildStarted { gen });
                    if self.rng.chance(75) {
                        self.stage(gen);
                    } else {
                        self.unstaged.push(gen);
                    }
                }
                4..=5 => {
                    if !self.unstaged.is_empty() {
                        let i = self.rng.below(self.unstaged.len() as u64) as usize;
                        let gen = self.unstaged.remove(i);
                        self.stage(gen);
                    }
                }
                6..=29 => {
                    self.next_input += 1;
                    let k = match self.rng.below(4) {
                        0 | 1 => kind::MOVE,
                        2 => kind::BUTTON,
                        _ => kind::KEY,
                    };
                    let e = input(k, self.next_input);
                    self.sent.push(e.clone());
                    self.feed(SessionEvent::Input(e));
                }
                30..=33 => {
                    self.pointer_held = !self.pointer_held;
                    let held = self.pointer_held;
                    self.feed(SessionEvent::PointerHeld(held));
                }
                34..=35 => {
                    let w = 1 + self.rng.below(2000) as u32;
                    let h = 1 + self.rng.below(2000) as u32;
                    self.feed(SessionEvent::Viewport {
                        width: w,
                        height: h,
                        scale: 1.0,
                    });
                }
                36..=37 => {
                    let f = self.rng.chance(50);
                    self.feed(SessionEvent::Focus(f));
                }
                38..=39 => {
                    let v = if self.s.view().visible {
                        self.rng.chance(20)
                    } else {
                        self.rng.chance(90)
                    };
                    self.feed(SessionEvent::Visible(v));
                }
                40..=42 => {
                    let cmd = match self.rng.below(4) {
                        0 => Cmd::TogglePause,
                        1 => Cmd::Step,
                        2 => Cmd::Restart { carry: true },
                        _ => Cmd::Restart { carry: false },
                    };
                    self.feed(SessionEvent::Command(cmd));
                }
                43..=59 => {
                    self.now += Duration::from_millis(1 + self.rng.below(40));
                    self.feed(SessionEvent::Tick);
                }
                _ => self.progress(false),
            }
        }

        fn stage(&mut self, gen: u64) {
            let trigger = self.now;
            self.feed(SessionEvent::Staged {
                gen,
                path: path(gen),
                trigger,
            });
        }

        /// Lets one random live worker do something. `calm` keeps every answer a success.
        fn progress(&mut self, calm: bool) {
            if self.alive.is_empty() {
                return;
            }
            let ids: Vec<WorkerId> = self.alive.keys().copied().collect();
            let w = ids[self.rng.below(ids.len() as u64) as usize];
            let roll = if calm { 0 } else { self.rng.below(100) };
            let fw = self.alive.get(&w).expect("picked from the live set");
            if fw.info.is_none() {
                match roll {
                    0..=84 => {
                        let i = module_for(fw.gen);
                        self.alive.get_mut(&w).unwrap().info = Some(i.clone());
                        self.feed(SessionEvent::Loaded { w, info: i });
                    }
                    85..=91 => self.exit(
                        w,
                        WorkerExit::LoadFailed("This library has no gedk_module export.".into()),
                    ),
                    _ => self.exit(
                        w,
                        WorkerExit::Crashed {
                            signal: Some(11),
                            code: None,
                        },
                    ),
                }
                return;
            }
            if fw.job.is_none() {
                if roll >= 97 {
                    self.exit(
                        w,
                        WorkerExit::Crashed {
                            signal: Some(6),
                            code: None,
                        },
                    );
                }
                return;
            }
            match roll {
                0..=69 => self.answer(w, true, true, false),
                70..=77 => self.answer(w, true, false, false),
                78..=83 => self.answer(w, false, false, false),
                84..=87 => self.answer(w, false, false, true),
                88..=93 => self.exit(
                    w,
                    WorkerExit::Crashed {
                        signal: Some(11),
                        code: None,
                    },
                ),
                94..=96 => self.exit(w, WorkerExit::Hung(Duration::from_secs(5))),
                _ => {}
            }
        }

        fn exit(&mut self, w: WorkerId, exit: WorkerExit) {
            self.alive.remove(&w);
            self.dead.insert(w);
            self.feed(SessionEvent::Exited { w, exit });
        }

        fn answer(&mut self, w: WorkerId, ok: bool, frame: bool, panicked: bool) {
            let reject = self.rng.chance(10);
            let edit = self.rng.chance(20);
            let fw = self.alive.get_mut(&w).unwrap();
            let job = fw.job.take().unwrap();
            let i = fw.info.clone().unwrap();
            let mut r = CookReply {
                seq: job.seq,
                ok,
                panicked,
                error: (!ok).then(|| {
                    if panicked {
                        "panel panicked"
                    } else {
                        "cook failed"
                    }
                    .into()
                }),
                ..CookReply::default()
            };
            if ok {
                if let Some(s) = &job.restore {
                    if reject {
                        fw.counter = 0.0;
                        r.restore = RestoreOutcome::Rejected;
                    } else {
                        fw.counter = s.values()[0];
                        r.restore = RestoreOutcome::Applied;
                    }
                }
                fw.counter += job.events.iter().filter(|e| e.kind == kind::BUTTON).count() as f64;
                r.state = Some(state(&i.name, i.schema, fw.counter));
                if frame {
                    r.frame = Some((job.width, job.height));
                    fw.framed = true;
                    self.framed.insert(w);
                }
                if edit {
                    fw.serial += 1;
                    r.edits.push(WireEdit {
                        serial: fw.serial,
                        name: "gain".into(),
                        value: fw.serial as f64,
                    });
                }
            }
            self.feed(SessionEvent::Cooked {
                w,
                has_frame: frame && ok,
                reply: r,
            });
        }

        /// Lets everything settle: visible, pointer up, only successful answers.
        fn settle(&mut self) {
            self.feed(SessionEvent::Visible(true));
            self.pointer_held = false;
            self.feed(SessionEvent::PointerHeld(false));
            for _ in 0..400 {
                self.now += Duration::from_millis(17);
                self.feed(SessionEvent::Tick);
                self.progress(true);
                self.progress(true);
            }
        }

        /// Checks that no press, key or text input was lost.
        fn check_nothing_lost(&self) {
            let queued: HashSet<u32> = self.s.queued_inputs().map(|e| e.x as u32).collect();
            for e in &self.sent {
                if e.kind == kind::MOVE {
                    continue;
                }
                let id = e.x as u32;
                assert!(
                    self.delivered.contains_key(&id) || queued.contains(&id),
                    "input {id} was lost"
                );
            }
            assert_eq!(self.s.dropped_inputs(), 0);
        }
    }

    #[test]
    fn random_walks_keep_every_invariant() {
        let mut seen: BTreeMap<&'static str, u64> = BTreeMap::new();
        for seed in 1..=40u64 {
            let mut world = World::new(seed);
            world.feed(SessionEvent::Visible(true));
            for _ in 0..2500 {
                world.step();
            }
            world.settle();
            world.check_nothing_lost();
            for (k, v) in world.seen {
                *seen.entry(k).or_default() += v;
            }
        }
        for path in [
            "reloaded",
            "pointer wait",
            "candidate failed",
            "active restarted",
            "stopped again",
            "stopped",
            "paused",
            "handoff cook",
        ] {
            let n = seen.get(path).copied().unwrap_or(0);
            assert!(n > 0, "the walk never reached {path}: {seen:?}");
        }
    }

    #[test]
    fn a_settled_walk_ends_running_the_newest_build() {
        let mut world = World::new(7);
        world.feed(SessionEvent::Visible(true));
        for gen in 1..=5 {
            world.newest_started = gen;
            world.feed(SessionEvent::BuildStarted { gen });
            world.stage(gen);
            world.settle();
        }
        let v = world.s.view();
        assert_eq!(v.gen_running, Some(5));
        assert_eq!(v.run, RunState::Running);
        assert!(v.candidate.is_none());
    }
}
