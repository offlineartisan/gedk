//! The Workbench tab: a top strip with Chat, Actions, Apps, status line,
//! selected-app run controls, Import folder, and Zoom; an infinite pannable/zoomable canvas
//! holding every app's frame as a supervised BEAM/Nerves-compatible node; and the Problems,
//! Log and Inspect rail on the right.
//!
//! The desk drains replies even off screen. Only a visible, running module that
//! asks for another cook drives frames. Rail text, canvas camera flushes, and the
//! agent snapshot refresh at 4 Hz on change.

mod agent;
mod apps;
mod canvas_tools;
#[path = "../../sections/canvas/src/view.rs"]
mod canvas_view;
mod chat;
#[path = "../../sections/chat/src/view.rs"]
mod chat_view;
mod links;
mod metrics;
mod preview;
mod projects;
#[path = "../../sections/protocol.rs"]
mod protocol;
mod rail;
mod scope;
pub mod section_pane;
mod sections;
#[path = "../../sections/selection/src/view.rs"]
mod selection_view;
#[path = "../../sections/strip/src/view.rs"]
mod strip_view;
#[path = "../../sections/tools/src/view.rs"]
mod tools_view;
mod welcome;

// Shared by the canvas and native shells hosting multiple live sections.
pub use agent::{preview_target, refine_hit};
pub use preview::{map_key, map_modifiers};

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use gedk::prelude::*;
use gedk::{AgentTransport, AnyElement};

use self::preview::{CanvasKey, FrameContextMenu, WbKey};
use self::projects::RefreshState;
use self::rail::RailTab;
use super::css::{self, Ty};
use super::theme::{self, DeskPalette};
use crate::workbench::beam::{self, BeamNodeLaunchSpec, BeamNodeManager, BeamNodeSnapshot};
use crate::workbench::canvas::{self, AppKey, CanvasStore};
use crate::workbench::cargo_json::Diagnostic;
use crate::workbench::host::RgbaFrame;
use crate::workbench::node_bus::{self, NodeBus, NodeBusSnapshot, NodeStatus};
use crate::workbench::project::Preset;
use crate::workbench::session::RunState;
use crate::workbench::session::{Cmd, Notice, SessionView};
use crate::workbench::{
    editor, surface, template, BuildStatus, BuildSummary, Core, CoreView, LogRing, Timing,
    WorkbenchConfig,
};

/// The least time between rail, camera-save, and agent-snapshot refreshes.
const SLOW_REFRESH: Duration = Duration::from_millis(250);
/// How long a one-off message stays on the status line.
const FLASH_FOR: Duration = Duration::from_secs(6);
/// How often a pending new app request re-reads workspace discovery.
const NEW_APP_POLL: Duration = Duration::from_secs(2);
/// The strip's height in logical pixels.
const STRIP_H: f32 = 40.0;
const SINGLE_ROW_WIDTH: f32 = 1040.0;

/// What the canvas of every app without one of its own is called.
const SHARED_CANVAS: &str = "Shared canvas";

const LABEL: Ty = Ty::mono_ui(12.0, 1.5);
const SMALL: Ty = Ty::mono_ui(11.0, 1.5);

/// What the desk hands the Workbench when it first opens it.
pub(super) struct WorkbenchDeps {
    /// Paths, deadlines and the worker launcher.
    pub cfg: WorkbenchConfig,
    /// The desk's Fix Here transport, shared by every project controller.
    pub transport: Arc<dyn AgentTransport>,
    /// Optional override for `template::default_workspace()` (used in tests).
    pub default_workspace: Option<PathBuf>,
}

/// A strip menu or popover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Menu {
    /// Sandbox, BEAM/Nerves, and export actions menu (rails stay hidden and always enforced).
    Actions,
    /// The Apps list and "Off the canvas" restore section.
    Apps,
    /// The selected frame's fixed size preset.
    Preset,
    /// The selected frame's scale.
    Scale,
    /// The anchored "Import folder" popover.
    Import,
    /// The canvas zoom presets (50%, 100%, Fit all).
    Zoom,
}

type MenuAction = Rc<dyn Fn(&mut Workbench, &mut Window, &mut Context<Workbench>)>;

/// One row of a strip menu.
pub(super) struct MenuRow {
    id: String,
    label: String,
    detail: Option<String>,
    section_before: Option<String>,
    selected: bool,
    disabled: bool,
    action: MenuAction,
}

impl MenuRow {
    /// Returns a row that runs `action` and closes its menu when chosen.
    pub(super) fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        action: impl Fn(&mut Workbench, &mut Window, &mut Context<Workbench>) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            detail: None,
            section_before: None,
            selected: false,
            disabled: false,
            action: Rc::new(action),
        }
    }

    /// Returns a non-interactive note row.
    fn note(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            detail: None,
            section_before: None,
            selected: false,
            disabled: true,
            action: Rc::new(|_, _, _| {}),
        }
    }

    /// Marks the row as the current choice.
    pub(super) fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Adds a quiet second line or shortcut hint under/beside the label.
    pub(super) fn detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail;
        self
    }

    /// Draws a section heading directly above this row.
    fn section_before(mut self, title: impl Into<String>) -> Self {
        self.section_before = Some(title.into());
        self
    }
}

/// Lifecycle phase of an active new app ghost frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GhostPhase {
    /// User sent a message; polling workspace discovery for a new package.
    Building,
    /// Thread ended and no new module appeared in the workspace.
    FinishedEmpty,
}

/// State of a pending new app request on the canvas.
pub(super) struct PendingBuild {
    /// The app canvas it is on.
    pub canvas: String,
    /// Canonicalized workspace root the agent is adding a module to.
    pub workspace: PathBuf,
    /// Snapped canvas position of the ghost frame.
    pub pos: (f32, f32),
    /// Package names present in `workspace` when the request started.
    pub existing_packages: HashSet<String>,
    /// Current phase.
    pub phase: GhostPhase,
    /// Last time we triggered discovery for `workspace`.
    pub last_discover: Instant,
    /// Whether we triggered a final discovery after the thread stopped.
    pub final_check_done: bool,
    /// When set by test hooks, keeps `poll_ghost` from advancing the phase without a live T3 run.
    pub phase_locked_for_test: bool,
    /// The Fix Here controller rooted at `workspace`.
    pub controller: Entity<FixHereController>,
}

/// Visual tone for the strip's one-line status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatusTone {
    Calm,
    Warn,
    Error,
}

/// Returns the shell's dark palette, which the Workbench draws in like the header.
pub(super) fn palette(window: &Window, cx: &App) -> DeskPalette {
    DeskPalette::dark(window.theme(cx).high_contrast)
}

/// Returns whether `n` reports a failure.
pub(super) fn is_failure(n: &Notice) -> bool {
    matches!(
        n,
        Notice::BuildFailed { .. }
            | Notice::CandidateFailed { .. }
            | Notice::ActiveRestarted { .. }
            | Notice::ActiveStoppedAgain { .. }
            | Notice::Stopped { .. }
    )
}

/// Points the rail at build results it has not followed yet. A failed build turns the rail to
/// its first problem, expanded, since that is what the user needs next; any other new result
/// drops the old selection, whose index named a diagnostic of an earlier build.
fn follow_build(
    rail: &mut rail::RailState,
    last_gen: &mut u64,
    last: Option<&BuildSummary>,
    diagnostics: &[Diagnostic],
) {
    let Some(b) = last.filter(|b| b.gen > *last_gen) else {
        return;
    };
    *last_gen = b.gen;
    if b.ok {
        rail.selected = None;
        rail.expanded = false;
    } else {
        rail.tab = RailTab::Problems;
        rail.selected = rail::step_problem(diagnostics, None, false);
        rail.expanded = rail.selected.is_some();
    }
}

/// Returns the strip's one-line status and its tone: a fresh flash, else any notice
/// (including failures), else the paused clock, else a project discovery failure or read.
pub(super) fn status_line(
    view: &CoreView<'_>,
    flash: Option<(&str, StatusTone)>,
    pending_project: Option<&str>,
    failed_project: Option<(&str, &str)>,
) -> Option<(String, StatusTone)> {
    if let Some((f, tone)) = flash {
        return Some((f.to_owned(), tone));
    }
    if view.build.running && view.build.completed_units > 0 {
        return Some((format!("{} crates ready · {}s", view.build.completed_units,view.build.started_at.map_or(0,|t|t.elapsed().as_secs())), StatusTone::Calm));
    }
    if let Some(n) = view.notice {
        let tone = if is_failure(n) {
            StatusTone::Error
        } else {
            StatusTone::Calm
        };
        return Some((n.to_string(), tone));
    }
    if view.session.paused {
        return Some((
            Notice::Paused {
                seconds: view.session.clock,
            }
            .to_string(),
            StatusTone::Calm,
        ));
    }
    if let Some((name, err)) = failed_project {
        return Some((format!("Could not read {name}: {err}"), StatusTone::Error));
    }
    if let Some(name) = pending_project {
        return Some((format!("Reading {name}…"), StatusTone::Calm));
    }
    None
}

/// Draws a strip menu under its picker: a backdrop that closes it and the list itself, both
/// deferred so they paint over the canvas and rail.
pub(super) fn render_menu(
    id: &'static str,
    rows: Vec<MenuRow>,
    footer: Option<(String, String)>,
    align_right: bool,
    p: DeskPalette,
    window: &Window,
    cx: &mut Context<Workbench>,
) -> Vec<AnyElement> {
    render_menu_with_field(None,id,rows,footer,align_right,p,window,cx)
}

fn render_menu_with_field(field: Option<Div>, id: &'static str, rows: Vec<MenuRow>, footer: Option<(String,String)>, align_right: bool, p: DeskPalette, window: &Window, cx: &mut Context<Workbench>) -> Vec<AnyElement> {
    let viewport = window.viewport_size();
    let strip_height = if viewport.width.0 < SINGLE_ROW_WIDTH {
        2.0 * STRIP_H
    } else {
        STRIP_H
    };
    let list = div()
        .id(id)
        .min_w(px(210.0))
        .max_w(px(420.0))
        .max_h(px((viewport.height.0 - strip_height - 8.0).max(1.0)))
        .overflow_y_scroll()
        .py(px(4.0))
        .flex()
        .flex_col()
        .bg(p.surface)
        .border_1()
        .border_color(p.border_strong)
        .occlude()
        .a11y_role(AccessibilityRole::Menu);
    let mut list = list;
    for row in rows {
        if let Some(section) = row.section_before {
            list = list.child(
                div()
                    .mt(px(4.0))
                    .pt(px(6.0))
                    .pb(px(3.0))
                    .px(px(10.0))
                    .border_t_1()
                    .border_color(p.border)
                    .child(css::line(SMALL.bold(), p.ink_muted, section)),
            );
        }
        if row.disabled {
            list = list.child(
                div()
                    .id(row.id)
                    .px(px(10.0))
                    .py(px(5.0))
                    .child(css::ellipsized(LABEL, p.ink_muted, row.label)),
            );
            continue;
        }
        let action = Rc::clone(&row.action);
        let selected = row.selected;
        list = list.child(
            css::press(
                row.id.clone(),
                row.label.clone(),
                cx.listener(move |this: &mut Workbench, _, window, cx| {
                    this.menu = None;
                    action(this, window, cx);
                    cx.notify();
                }),
            )
            .a11y_role(AccessibilityRole::MenuItem)
            .flex_shrink_0()
            .a11y_selected(selected)
            .flex()
            .flex_col()
            .px(px(10.0))
            .py(px(5.0))
            .when(selected, |d| d.bg(p.surface_selected))
            .hover(move |s| s.bg(p.surface_hover))
            .focus(move |s| s.bg(p.surface_hover))
            .child(css::ellipsized(
                LABEL,
                if selected { p.accent } else { p.ink },
                row.label,
            ))
            .when_some(row.detail, |d, detail| {
                d.child(css::text(SMALL, p.ink_muted, detail))
            }),
        );
    }
    if let Some((line, tip)) = footer {
        let key = format!("{id}-footer");
        list = list.child(crate::ui::adw::tooltip(
            div()
                .id(key.clone())
                .px(px(10.0))
                .py(px(5.0))
                .border_t_1()
                .border_color(p.border)
                .a11y_tooltip(tip.clone())
                .child(css::text(SMALL, p.ink_muted, line)),
            key,
            tip,
        ));
    }
    strip_menu_overlay(id, list.children(field), align_right, viewport, cx)
}

fn strip_menu_overlay(
    id: &'static str,
    panel: Div,
    align_right: bool,
    viewport: Size<Pixels>,
    cx: &mut Context<Workbench>,
) -> Vec<AnyElement> {
    let backdrop = div()
        .id(format!("{id}-backdrop"))
        .w(viewport.width)
        .h(viewport.height)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this: &mut Workbench, _, win, cx| {
                this.menu = None;
                this.projects.add_error = None;
                win.stop_propagation();
                cx.notify();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this: &mut Workbench, _, win, cx| {
                this.menu = None;
                this.projects.add_error = None;
                win.stop_propagation();
                cx.notify();
            }),
        )
        .on_click(|_, win, _| {
            win.stop_propagation();
        });
    let positioned = div()
        .absolute()
        .top(px(34.0))
        .when(align_right, |d| d.right(px(0.0)))
        .when(!align_right, |d| d.left(px(0.0)))
        .child(deferred(panel).with_priority(2));
    vec![
        deferred(anchored().position(point(px(0.0), px(0.0))).child(backdrop))
            .with_priority(1)
            .into_any_element(),
        positioned.into_any_element(),
    ]
}

/// What the core reads as when no app is open yet.
#[derive(Default)]
struct EmptyView {
    session: SessionView,
    build: BuildStatus,
    log: LogRing,
    timing: Timing,
}

/// Maximum Tier 2 full-res held frames kept in CPU RAM at once (~10 × 1.92 MB ≈ 19 MB).
const MAX_HIGH_RES_FRAMES: usize = 10;
/// Bounded GPU texture budget for `gedk`'s lazy image cache (256 entries, 32 MiB):
/// holds 100+ tiny 160×120 overview thumbs (~9 MiB) alongside zoomed-in full-res frames.
pub(super) const LAZY_IMAGE_MAX_ENTRIES: usize = 1024;
pub(super) const LAZY_IMAGE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// The Workbench view.
pub struct Workbench {
    pub(super) metrics: metrics::Metrics,
    /// The tab's focus handle; the desk focuses it on navigation.
    pub focus: FocusHandle,
    cfg: WorkbenchConfig,
    welcome: Option<welcome::Welcome>,
    default_workspace: PathBuf,
    // Created when the first app opens, so an empty tab starts no threads.
    core: Option<Core>,
    sections: Option<sections::Sections>,
    projects: projects::Projects,
    canvas: CanvasStore,
    canvas_tools: canvas_tools::Tools,
    canvas_dirty: bool,
    /// Fit the opening overview once, unless the user has already navigated.
    needs_initial_fit: bool,
    display_scale: f32,
    last_pane: Option<(f32, f32)>,
    /// Camera after an automatic reduction, and the zoom to restore if left untouched.
    resize_zoom: Option<(canvas::Camera, f32)>,
    /// Tier 1 overview thumbnails (`<= THUMB_MAX_SIDE`, ~76.8 KB RGBA8 each), resident for all
    /// discovered frames so `Fit all` across 100+ apps uses ~9 MB instead of ~225 MB.
    overview_thumbs: HashMap<AppKey, Arc<RgbaFrame>>,
    /// Tier 2 full-res held frames loaded on demand from `.qoi` when zoomed past
    /// [`canvas::HIGH_RES_MIN_SCREEN_W`], capped at [`MAX_HIGH_RES_FRAMES`] in LRU order.
    high_res_frames: HashMap<AppKey, (u64, Arc<RgbaFrame>)>,
    high_res_tick: u64,
    high_res_inflight: HashSet<AppKey>,
    high_res_missing: HashSet<AppKey>,
    high_res_pending: Vec<AppKey>,
    high_res_tx: mpsc::Sender<(AppKey, Option<Arc<RgbaFrame>>)>,
    high_res_rx: mpsc::Receiver<(AppKey, Option<Arc<RgbaFrame>>)>,
    cached_loads_started: HashSet<AppKey>,
    /// Pictures still being read from disk.
    cached_loads_pending: HashSet<AppKey>,
    frame_saved_once: HashSet<AppKey>,
    thumb_tx: mpsc::Sender<(AppKey, Option<Arc<RgbaFrame>>)>,
    thumb_rx: mpsc::Receiver<(AppKey, Option<Arc<RgbaFrame>>)>,
    lazy_limits_configured: bool,
    rail: rail::RailState,
    agents: agent::Agents,
    /// Active gedk guardrails persisted in `canvas.json` and enforced silently behind the
    /// scenes for Build / Fix Right Here and Cargo builds.
    pub(self) rails: agent::RailsConfig,
    /// Supervised BEAM/Nerves-compatible `{:packet, 4}` Node Bus shared across canvas frames.
    node_bus: Arc<Mutex<NodeBus>>,
    /// Optional local Unix socket bridge allowing external BEAM/Nerves nodes to join the bus.
    #[cfg(unix)]
    _node_bus_bridge: Option<node_bus::LocalSocketBridge>,
    /// Manages one-click BEAM/Nerves OTP nodes launched from canvas frames.
    beam: BeamNodeManager,
    /// Last node supervision status published to `node_bus` for the open app.
    last_bus_run: Option<(String, NodeStatus)>,
    /// Last observed `NodeBus::revision()` so external socket peers wake the Inspect rail live.
    last_bus_revision: u64,
    /// Workspace waiting to be selected and brought into view as soon as async discovery lands.
    pending_select_workspace: Option<(PathBuf, Option<String>)>,
    /// Monotonic counter for freshly scaffolded sandbox apps created from the canvas menu.
    sandbox_seq: u32,
    chat: chat::Chat,
    apps: apps::AppState,
    tools_open: bool,
    preview: preview::PreviewState,
    /// Active new app ghost frame, if any.
    ghost: Option<PendingBuild>,
    /// Open frame right-click context menu, if any.
    context_menu: Option<FrameContextMenu>,
    /// Empty-canvas right-click menu position, if open.
    empty_menu: Option<Point<Pixels>>,
    /// Undo stack of canvas layout snapshots.
    canvas_undo: Vec<canvas::CanvasLayoutSnap>,
    /// Redo stack of canvas layout snapshots.
    canvas_redo: Vec<canvas::CanvasLayoutSnap>,
    pick_id: u64,
    pending_pick: Option<(u64, Entity<FixHereController>, u64)>,
    visible: bool,
    last_slow_refresh: Option<Instant>,
    slow_dirty: bool,
    menu: Option<Menu>,
    menu_anchor: Option<(Menu, [f32; 4])>,
    run_slot: Option<(f32, f32)>,
    /// The app the core currently has open.
    opened: Option<AppKey>,
    /// Whether the open target is parked because nothing runnable is selected.
    parked: bool,
    viewport_sent: Option<(u32, u32, u32)>,
    flash: Option<(String, Instant, StatusTone)>,
    /// Set while canvas saving keeps failing, so the warning shows once per streak.
    canvas_save_warned: bool,
    /// Focus handle for the canvas background (`N`, `I`, `0`, `1` work here).
    canvas_focus: FocusHandle,
    /// Focus handle for the selected app frame (all non-reserved keys go to the module here).
    frame_focus: FocusHandle,
    rail_focus: FocusHandle,
    empty: EmptyView,
    /// The newest build generation the rail has followed.
    last_build_gen: u64,
    supported: bool,
    // Set when a project was added from the entry, which the next render clears.
    duplicate: Option<mpsc::Receiver<Result<(PathBuf,String,canvas::FrameRecord),String>>>,
    prewarm: Option<crate::workbench::build::Preparation>,
    custom_size: Option<Entity<TextInputState>>,
    clear_path_input: Option<Entity<TextInputState>>,
    /// The preview snapshot being encoded off the UI thread, and the controller it goes to.
    pending_shot: Option<agent::PendingShot>,
    /// Watches project root `Cargo.toml` files so adding/removing workspace members is picked up
    /// live without restarting the app.
    manifest_watcher: Option<(crate::workbench::watch::Watcher, mpsc::Receiver<()>)>,
    /// The manifests `manifest_watcher` watches.
    watched_manifests: Vec<PathBuf>,
}

impl Workbench {
    /// Builds the view, loads the project and canvas stores, and starts discovery for every
    /// added project.
    pub(super) fn new(deps: WorkbenchDeps, cx: &mut Context<Self>) -> Self {
        let supported = cfg!(any(target_os = "linux", target_os = "macos"));
        let mut projects = projects::Projects::load(&deps.cfg.data_dir);
        projects.wake.listen(cx.app().event_waker());
        let mut canvas = CanvasStore::load(&deps.cfg.data_dir);
        // Keep the layout and named views. A previous session's selection must not
        // start a worker or leave the new session zoomed into an arbitrary frame.
        canvas.forget_selections();
        if supported {
            projects.discover_all(&deps.cfg.cargo);
        }
        let (thumb_tx, thumb_rx) = mpsc::channel();
        let (high_res_tx, high_res_rx) = mpsc::channel();
        let default_workspace = deps
            .default_workspace
            .unwrap_or_else(template::default_workspace);
        let rails = canvas.rails;
        let node_bus = Arc::new(Mutex::new(NodeBus::new()));
        #[cfg(unix)]
        let _node_bus_bridge = {
            let primary = deps.cfg.cache_dir.join("node-bus.sock");
            node_bus::LocalSocketBridge::start_waking(
                primary,
                Arc::clone(&node_bus),
                projects.wake.clone(),
            )
            .or_else(|_| {
                let fallback_dir = std::env::var_os("XDG_RUNTIME_DIR")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir);
                node_bus::LocalSocketBridge::start_waking(
                    fallback_dir.join(format!("gedk-node-bus-{}.sock", std::process::id())),
                    Arc::clone(&node_bus),
                    projects.wake.clone(),
                )
            })
            .ok()
        };
        let beam = BeamNodeManager::new(projects.wake.clone());
        let mut wb = Self {
            focus: cx.focus_handle(),
            metrics: metrics::Metrics::default(),
            cfg: deps.cfg,
            welcome: None,
            default_workspace,
            core: None,
            sections: None,
            projects,
            canvas,
            canvas_tools: Default::default(),
            canvas_dirty: false,
            needs_initial_fit: true,
            display_scale: 1.0,
            last_pane: None,
            resize_zoom: None,
            overview_thumbs: HashMap::new(),
            high_res_frames: HashMap::new(),
            high_res_tick: 0,
            high_res_inflight: HashSet::new(),
            high_res_missing: HashSet::new(),
            high_res_pending: Vec::new(),
            high_res_tx,
            high_res_rx,
            cached_loads_started: HashSet::new(),
            cached_loads_pending: HashSet::new(),
            frame_saved_once: HashSet::new(),
            thumb_tx,
            thumb_rx,
            lazy_limits_configured: false,
            rail: rail::RailState::default(),
            agents: agent::Agents::new(deps.transport),
            rails,
            node_bus,
            #[cfg(unix)]
            _node_bus_bridge,
            beam,
            last_bus_run: None,
            last_bus_revision: 0,
            pending_select_workspace: None,
            sandbox_seq: 0,
            chat: chat::Chat::new(cx),
            apps: apps::AppState::default(),
            tools_open: false,
            preview: preview::PreviewState::default(),
            ghost: None,
            context_menu: None,
            empty_menu: None,
            canvas_undo: Vec::new(),
            canvas_redo: Vec::new(),
            pick_id: 0,
            pending_pick: None,
            visible: false,
            last_slow_refresh: None,
            slow_dirty: true,
            menu: None,
            menu_anchor: None,
            run_slot: None,
            opened: None,
            parked: false,
            viewport_sent: None,
            flash: None,
            canvas_save_warned: false,
            canvas_focus: cx.focus_handle(),
            frame_focus: cx.focus_handle(),
            rail_focus: cx.focus_handle(),
            empty: EmptyView::default(),
            last_build_gen: 0,
            supported,
            duplicate: None,
            prewarm: None,
            custom_size: None,
            clear_path_input: None,
            pending_shot: None,
            manifest_watcher: None,
            watched_manifests: Vec::new(),
        };
        // An app canvas comes back with its conversation beside it.
        wb.chat.open = wb.current_canvas().is_some() || wb.visible_frame_refs().is_empty();
        wb.apps.resting = wb.canvas.loaded_from_disk;
        wb.watch_manifests();
        wb
    }

    /// Watches every project's `Cargo.toml`, and that of each app that declares its views, so a
    /// new member or a changed plan shows without an agent running.
    fn watch_manifests(&mut self) {
        if !self.supported {
            return;
        }
        let mut roots: Vec<PathBuf> = self
            .projects
            .store
            .records
            .iter()
            .map(|r| r.manifest.clone())
            .collect();
        for d in self.projects.slots.iter().filter_map(|s| s.current.as_ref()) {
            roots.extend(d.apps.iter().map(|a| a.manifest.clone()));
        }
        roots.sort();
        roots.dedup();
        if roots == self.watched_manifests {
            return;
        }
        match &self.manifest_watcher {
            Some((watcher, _)) => watcher.set_roots(roots.clone()),
            None => {
                self.manifest_watcher = Some(crate::workbench::watch::Watcher::start_waking(
                    roots.clone(),
                    crate::workbench::watch::DEBOUNCE,
                    self.projects.wake.clone(),
                ));
            }
        }
        self.watched_manifests = roots;
    }

    /// Returns the core while it runs the selected app, which is what the strip, rail and keys
    /// act on.
    fn live_core(&mut self) -> Option<&mut Core> {
        // A view that only runs for its picture is not the user's to pause or rebuild.
        if self.opened.is_none() || self.parked || self.canvas.selected.is_none() {
            return None;
        }
        self.core.as_mut()
    }

    /// Returns whether the core runs the selected app.
    pub(super) fn has_live_core(&self) -> bool {
        self.core.is_some() && self.opened.is_some() && !self.parked
    }

    /// Returns whether what runs is the selected app, rather than a view run for its picture.
    pub(super) fn selected_is_live(&self) -> bool {
        self.has_live_core() && self.canvas.selected.is_some()
    }

    /// Returns everything the UI reads from the core, or an idle view while no app is active.
    pub(super) fn view(&self) -> CoreView<'_> {
        match &self.core {
            Some(core) if self.has_live_core() => core.view(),
            _ => CoreView {
                session: &self.empty.session,
                discovery: None,
                target: None,
                build: &self.empty.build,
                diagnostics: &[],
                log: &self.empty.log,
                timing: &self.empty.timing,
                rss: None,
                notice: None,
            },
        }
    }

    /// Saves `canvas.json` immediately and clears `canvas_dirty`.
    pub(super) fn save_canvas_now(&mut self) {
        // A drag is tentative until release. Never persist its intermediate layout.
        if self.preview.gesture.is_layout() {
            self.canvas_dirty = true;
            return;
        }
        match self.canvas.save() {
            Ok(()) => {
                self.canvas_dirty = false;
                self.canvas_save_warned = false;
            }
            Err(e) => {
                // Keep the layout dirty so a later change retries, and tell the user
                // once per failure streak instead of only logging to stderr.
                self.canvas_dirty = true;
                eprintln!("btv-app: could not save workbench canvas: {e}");
                if !self.canvas_save_warned {
                    self.canvas_save_warned = true;
                    self.flash(format!(
                        "Could not save your canvas layout: {e}. Changes will keep retrying."
                    ));
                }
            }
        }
    }

    /// Returns the currently laid-out canvas size (falling back to a sensible default before
    /// first paint).
    fn canvas_viewport(&self) -> (f32, f32) {
        let s = self.preview.pane.get();
        if s.width.0 > 0.0 && s.height.0 > 0.0 {
            (s.width.0, s.height.0)
        } else {
            (940.0, 740.0)
        }
    }

    /// Returns true if `key` has either a Tier 1 overview thumbnail or a Tier 2 full-res frame.
    pub(super) fn has_held_picture(&self, key: &AppKey) -> bool {
        self.high_res_frames.contains_key(key) || self.overview_thumbs.contains_key(key)
    }

    /// Inserts `frame` into the bounded Tier 2 full-res LRU, evicting the oldest non-opened entry
    /// past [`MAX_HIGH_RES_FRAMES`].
    fn insert_high_res(&mut self, key: AppKey, frame: Arc<RgbaFrame>) {
        self.high_res_tick = self.high_res_tick.wrapping_add(1);
        let tick = self.high_res_tick;
        self.high_res_missing.remove(&key);
        self.high_res_frames.insert(key, (tick, frame));
        while self.high_res_frames.len() > MAX_HIGH_RES_FRAMES {
            let victim = self
                .high_res_frames
                .iter()
                .filter(|(k, _)| self.opened.as_ref() != Some(*k))
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone());
            let Some(victim) = victim else {
                break;
            };
            self.high_res_frames.remove(&victim);
        }
    }

    /// Downscales `frame` to a Tier 1 `THUMB_MAX_SIDE` overview thumbnail and stores it.
    fn update_overview_thumb(&mut self, key: AppKey, frame: &RgbaFrame) {
        let (tw, th, pixels) = canvas::shrink_rgba(
            frame.width,
            frame.height,
            &frame.pixels,
            canvas::THUMB_MAX_SIDE,
        );
        let thumb = Arc::new(RgbaFrame {
            width: tw,
            height: th,
            scale: 1.0,
            pixels: pixels.into_owned().into(),
            seq: 0,
        });
        self.overview_thumbs.insert(key, thumb);
    }

    /// Resolves the best held picture for `key` under PullRender zoom demand:
    /// - When `need_high_res` is true (`rects.content.w > HIGH_RES_MIN_SCREEN_W`), returns the
    ///   Tier 2 full-res frame if resident, otherwise queues an async QOI load and returns the
    ///   Tier 1 overview thumbnail immediately with no blank flash.
    /// - When zoomed out (`!need_high_res`), returns the Tier 1 overview thumbnail so full-res
    ///   textures are never decoded or uploaded for tiny overview tiles.
    pub(super) fn pull_held_picture(
        &mut self,
        key: &AppKey,
        need_high_res: bool,
    ) -> Option<Arc<RgbaFrame>> {
        if need_high_res {
            if let Some((tick, frame)) = self.high_res_frames.get_mut(key) {
                self.high_res_tick = self.high_res_tick.wrapping_add(1);
                *tick = self.high_res_tick;
                return Some(Arc::clone(frame));
            }
            if self.overview_thumbs.contains_key(key)
                && !self.high_res_inflight.contains(key)
                && !self.high_res_missing.contains(key)
            {
                self.high_res_inflight.insert(key.clone());
                self.high_res_pending.push(key.clone());
            }
            return self.overview_thumbs.get(key).cloned();
        }
        self.overview_thumbs
            .get(key)
            .cloned()
            .or_else(|| self.high_res_frames.get(key).map(|(_, f)| Arc::clone(f)))
    }

    /// Spawns one batched background QOI decode thread for any newly demanded Tier 2 frames, and
    /// prunes non-opened Tier 2 frames when the entire viewport is in overview zoom.
    pub(super) fn finish_picture_pull(&mut self, any_high_res_demanded: bool) {
        if !any_high_res_demanded && self.high_res_frames.len() > 1 {
            let keep = self.opened.clone();
            self.high_res_frames.retain(|k, _| keep.as_ref() == Some(k));
        }
        if self.high_res_pending.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.high_res_pending);
        let cache_dir = self.cfg.cache_dir.clone();
        let tx = self.high_res_tx.clone();
        let wake = self.projects.wake.clone();
        let _ = std::thread::Builder::new()
            .name("btv-wb-hires".into())
            .spawn(move || {
                for key in batch {
                    let loaded = canvas::load_cached_frame(&cache_dir, &key).map(Arc::new);
                    if tx.send((key, loaded)).is_err() {
                        break;
                    }
                    wake.signal();
                }
            });
    }

    /// Returns a full-resolution frame for agent screenshots or shutdown caching, falling back to
    /// disk `.qoi` or the Tier 1 overview thumbnail if not currently resident.
    fn full_frame_for_key(&self, key: &AppKey) -> Option<Arc<RgbaFrame>> {
        if let Some((_, frame)) = self.high_res_frames.get(key) {
            return Some(Arc::clone(frame));
        }
        canvas::load_cached_frame(&self.cfg.cache_dir, key)
            .map(Arc::new)
            .or_else(|| self.overview_thumbs.get(key).cloned())
    }

    /// Persists the currently open app's last picture to memory and disk before switching away.
    fn capture_open_frame_for_hold(&mut self) {
        let Some(old_key) = self.opened.clone() else {
            return;
        };
        // The picture of a view stands for it while it is not running, so keep only one that is
        // drawn at its size, and save only one that shows its present code.
        let sized = |f: &Arc<RgbaFrame>| {
            old_key.view.is_none()
                || !self.has_held_picture(&old_key)
                || self.open_viewport().is_none_or(|(w, h, _)| (f.width, f.height) == (w, h))
        };
        let frame = surface::current()
            .filter(|f| self.has_live_core() && sized(f))
            .or_else(|| {
                self.high_res_frames
                    .get(&old_key)
                    .map(|(_, f)| Arc::clone(f))
            });
        if let Some(frame) = frame {
            self.update_overview_thumb(old_key.clone(), &frame);
            self.insert_high_res(old_key.clone(), Arc::clone(&frame));
            if !self.is_stale(&old_key) {
                agent::spawn_cache_frame(self.cfg.cache_dir.clone(), old_key, frame);
            }
        }
    }

    /// Selects `key` as the only selected app, optionally bringing its frame into view.
    pub(super) fn select_app(&mut self, key: AppKey, bring_into_view: bool) {
        self.chat.preview_requested = false;
        self.show_canvas_of(&key);
        let already_only = self.canvas.selected.as_ref() == Some(&key)
            && self.canvas.selection_keys() == [key.clone()];
        if !already_only {
            if self.canvas.selected.as_ref() != Some(&key) {
                self.capture_open_frame_for_hold();
            }
            self.canvas.select_only(key.clone());
            self.canvas_dirty = true;
            self.slow_dirty = true;
        }
        if bring_into_view {
            if let Some(frame) = self.canvas.frame(&key).cloned() {
                let vp = self.canvas_viewport();
                self.canvas
                    .camera
                    .bring_into_view(frame.canvas_rect(), vp, canvas::FIT_MARGIN);
                self.canvas_dirty = true;
            }
        }
    }

    /// Click-selects a frame. Additive toggles membership. A click on an already selected
    /// frame keeps the rest of the set and makes that frame primary.
    pub(super) fn click_select_frame(&mut self, key: AppKey, additive: bool) {
        self.canvas.normalize_selection();
        let previous = self.canvas.selected.clone();
        if additive && !self.is_one_view() {
            self.canvas.toggle_selection(key);
        } else if self.canvas.is_in_selection(&key) {
            self.canvas.set_primary(key);
        } else {
            self.canvas.select_only(key);
        }
        if self.canvas.selected != previous {
            self.capture_open_frame_for_hold();
            self.slow_dirty = true;
        }
        self.canvas_dirty = true;
    }

    /// Clears the canvas selection and parks the live frame on the next poll.
    pub(super) fn clear_canvas_selection(&mut self) {
        if self.is_one_view()
            || (self.canvas.selected.is_none() && self.canvas.selection.is_empty())
        {
            return;
        }
        self.capture_open_frame_for_hold();
        self.canvas.clear_selection();
        self.canvas_dirty = true;
        self.slow_dirty = true;
    }

    pub(super) fn push_canvas_undo(&mut self) {
        self.record_layout(self.canvas.layout_snapshot());
    }

    fn record_layout(&mut self, before: canvas::CanvasLayoutSnap) {
        self.canvas_undo.push(before);
        if self.canvas_undo.len() > 50 {
            self.canvas_undo.remove(0);
        }
        self.canvas_redo.clear();
    }

    fn undo_canvas_layout(&mut self) {
        let Some(prev) = self.canvas_undo.pop() else {
            return;
        };
        self.flash_calm("Canvas change undone.");
        self.canvas_redo.push(self.canvas.layout_snapshot());
        self.canvas.restore_layout(&prev);
        self.canvas_dirty = true;
        self.slow_dirty = true;
        self.save_canvas_now();
    }

    fn redo_canvas_layout(&mut self) {
        let Some(next) = self.canvas_redo.pop() else {
            return;
        };
        self.flash_calm("Canvas change redone.");
        self.canvas_undo.push(self.canvas.layout_snapshot());
        self.canvas.restore_layout(&next);
        self.canvas_dirty = true;
        self.slow_dirty = true;
        self.save_canvas_now();
    }

    /// Hides `key` from the canvas without touching files on disk.
    pub(super) fn remove_frame_from_canvas(&mut self, key: &AppKey) {
        self.push_canvas_undo();
        self.remove_frame_from_canvas_now(key);
        self.save_canvas_now();
        self.slow_dirty = true;
        self.flash_calm(format!(
            "Took {} off the canvas. Apps brings it back.",
            key.package
        ));
    }

    /// Puts a removed app back onto the canvas, selects it, and brings it into view.
    fn restore_frame_to_canvas(&mut self, key: AppKey) {
        self.push_canvas_undo();
        self.canvas.restore_to_canvas(&key);
        self.select_app(key, true);
        self.save_canvas_now();
    }

    /// Syncs discovered hostable targets onto the canvas, pairing any pending ghost build,
    /// auto-placing new targets in free slots, scheduling thumbnail loads, and auto-selecting
    /// on first discovery when nothing is selected yet.
    fn sync_discovered_frames(&mut self, allow_autoselect: bool) {
        // 1. Check if a pending new app request can pair a new package.
        if let Some(ws) = self.ghost.as_ref().map(|g| g.workspace.clone()) {
            let paired = self.projects.discovery_for_workspace(&ws).and_then(|d| {
                let ghost = self.ghost.as_ref()?;
                let package = canvas::pair_new_package(d, &ghost.existing_packages)?;
                Some((
                    ghost.canvas.clone(),
                    ghost.pos,
                    AppKey::new(&d.workspace_root, package),
                    d.app(package).is_some(),
                ))
            });
            if let Some((id, pos, key, declares_views)) = paired {
                self.ghost = None;
                self.bind_app(&id, &key.workspace, &key.package);
                if !declares_views {
                    let preset = Preset::for_target(self.canvas.app(&id).and_then(|a| a.release_target));
                    // One whole view: it takes the placeholder's place and runs at once.
                    self.canvas
                        .place_frame_at(&key, pos.0, pos.1, preset, 1.0);
                    let setup = self
                        .canvas
                        .app(&id)
                        .map(|a| (a.design_system.clone(), a.release_target));
                    if let (Some(frame), Some((design, release))) =
                        (self.canvas.frame_mut(&key), setup)
                    {
                        frame.design_system = design;
                        frame.release_target = release;
                    }
                    if self.current_canvas() == Some(id.as_str()) {
                        self.select_app(key, true);
                    } else if let Some(app) = self.canvas.app_mut(&id) {
                        app.scene.selected = Some(key);
                    }
                }
                self.save_canvas_now();
            }
        }
        let mut added_any = self.sync_app_canvases();

        // 2. Ensure every hostable target has a persisted canvas position and load cached thumbs.
        let targets: Vec<(usize, AppKey, bool)> = self
            .projects
            .all_hostable_targets()
            .into_iter()
            .map(|(i, d, t)| {
                (
                    i,
                    AppKey::of(&d.workspace_root, t),
                    matches!(t.tier, crate::workbench::project::Tier::Sandbox { .. }),
                )
            })
            .collect();

        let studio = self.projects.studio.as_deref().and_then(Path::parent);
        let atlas = self.projects.atlas.as_deref();
        let batches: std::collections::BTreeSet<_> = targets
            .iter()
            .map(|(_, key, _)| key.workspace.as_path())
            .filter(|ws| Some(*ws) == studio || atlas.is_some_and(|root| ws.parent() == Some(root)))
            .collect();
        // Append new example batches below existing work. Never rearrange a
        // previously imported frame, including those hidden via the Apps menu.
        for &ws in &batches {
            let incoming: Vec<_> = targets
                .iter()
                .map(|(_, key, _)| key)
                .filter(|key| {
                    key.workspace == ws
                        && self.canvas.frame(key).is_none()
                        && !self.canvas.is_removed(key)
                })
                .collect();
            if !incoming.is_empty() {
                let columns = if incoming.len() > 25 { 10 } else { 5 };
                let start_y = self
                    .canvas
                    .frames
                    .iter()
                    .map(|frame| frame.canvas_rect().bottom())
                    .fold(0.0_f32, f32::max)
                    + canvas::SLOT_GAP;
                let (w, h) = canvas::frame_canvas_size(Preset::Medium);
                for (i, key) in incoming.into_iter().enumerate() {
                    let x = canvas::SLOT_ORIGIN_X + (i % columns) as f32 * (w + canvas::SLOT_GAP);
                    let y = start_y + (i / columns) as f32 * (h + canvas::SLOT_GAP);
                    self.canvas.place_frame_at(key, x, y, Preset::Medium, 1.0);
                }
                added_any = true;
            }
        }
        let mut to_load: Vec<AppKey> = Vec::new();
        for (proj_idx, key, is_sandbox) in &targets {
            if let Ok(mut bus) = self.node_bus.lock() {
                let node = bus.register_node(&key.slug());
                bus.join_topic(&node, "workbench/canvas");
            }
            if self.canvas.frame(key).is_none() {
                let (preset, scale) = self
                    .projects
                    .store
                    .records
                    .get(*proj_idx)
                    .map(|r| {
                        let p = match (r.preset, *is_sandbox) {
                            // Reserve desktop space until the adapter reports window_options.
                            (Preset::Fit, true) => Preset::App(800,600),
                            (other, _) => other.normalized_fixed(),
                        };
                        (p, r.scale)
                    })
                    .unwrap_or((
                        if *is_sandbox {
                            Preset::App(800,600)
                        } else {
                            Preset::Small
                        },
                        1.0,
                    ));
                if self.canvas.ensure_frame(key, preset, scale) {
                    added_any = true;
                }
            }
            if !self.overview_thumbs.contains_key(key)
                && self.cached_loads_started.insert(key.clone())
            {
                self.cached_loads_pending.insert(key.clone());
                to_load.push(key.clone());
            }
        }

        if !to_load.is_empty() {
            let cache_dir = self.cfg.cache_dir.clone();
            let fieldbook = self.cfg.data_dir.join("fieldbook");
            let batches: Vec<_> = batches.into_iter().map(Path::to_owned).collect();
            let sources: Vec<(AppKey, PathBuf)> = to_load
                .iter()
                .filter(|key| key.view.is_some())
                .filter_map(|key| {
                    let (_, _, target) = self.projects.find_target(key)?;
                    Some((key.clone(), target.manifest.parent()?.to_owned()))
                })
                .collect();
            let tx = self.thumb_tx.clone();
            let wake = self.projects.wake.clone();
            let _ = std::thread::Builder::new()
                .name("btv-wb-thumb-load".into())
                .spawn(move || {
                    for key in to_load {
                        // The code of a view may have changed while the Workbench was closed.
                        let picture = canvas::frame_thumb_qoi_path(&cache_dir, &key);
                        let source = sources.iter().find(|(k, _)| *k == key);
                        if source.is_some_and(|(_, dir)| apps::predates_source(&picture, dir)) {
                            if tx.send((key, None)).is_err() {
                                break;
                            }
                            wake.signal();
                            continue;
                        }
                        let picture = canvas::load_cached_thumb(&cache_dir, &key).or_else(|| {
                            // A real snapshot takes precedence once the app has run.
                            if key.workspace.parent() == Some(fieldbook.as_path()) {
                                return canvas::read_png_frame(&key.workspace.join("preview.png"));
                            }
                            let root = batches.iter().find(|ws| **ws == key.workspace)?;
                            canvas::read_png_frame(&root.join(&key.package).join("preview.png"))
                        });
                        if tx.send((key, picture.map(Arc::new))).is_err() {
                            break;
                        }
                        wake.signal();
                    }
                });
        }

        // 3. Auto-select and frame any freshly opened sandbox or imported project once discovered.
        if let Some((pending_ws, package)) = self.pending_select_workspace.clone() {
            if let Some(d) = self.projects.discovery_for_workspace(&pending_ws) {
                if let Some(t) = d
                    .targets
                    .iter()
                    .find(|t| package.as_deref() == Some(t.package.as_str()))
                    .or_else(|| d.targets.first())
                {
                    let key = AppKey::of(&d.workspace_root, t);
                    self.pending_select_workspace = None;
                    self.show_canvas_of(&key);
                    self.canvas.restore_to_canvas(&key);
                    // A search result should open at a readable size even on a busy canvas.
                    if package.is_some() {
                        if let Some(frame) = self.canvas.frame(&key) {
                            let rect = frame.canvas_rect();
                            let viewport = self.canvas_viewport();
                            self.needs_initial_fit = false;
                            self.canvas
                                .camera
                                .fit_all(&[rect], viewport, canvas::FIT_MARGIN);
                        }
                    }
                    if key.view.is_none() {
                        self.select_app(key, true);
                    } else {
                        // An app with views opens as a whole, not on whichever comes first.
                        self.fit_views();
                    }
                    added_any = true;
                } else if let Some(app) = d
                    .apps
                    .first()
                    .and_then(|a| self.canvas.app_of(&d.workspace_root, &a.package))
                {
                    let id = app.id.clone();
                    self.pending_select_workspace = None;
                    self.show_canvas(Some(&id));
                }
            }
        }

        // 4. A newly registered workspace can start its first app. Saved canvases
        // stay in overview, including during later background manifest refreshes.
        let selected_valid = self.canvas.selected.as_ref().is_some_and(|sel| {
            // Other projects may finish discovery before the selected one.
            !self.canvas.is_removed(sel)
                && (self.projects.find_target(sel).is_some()
                    || self.projects.pending_name().is_some())
        });
        // An app that declares its views starts, and stays, on the whole app until one is picked.
        let whole_app = self.current_plan().is_some() || self.shown_ghost().is_some();
        let first_open = !self.canvas.loaded_from_disk && self.needs_initial_fit;
        if !selected_valid
            && allow_autoselect
            && !whole_app
            && (first_open || self.canvas.selected.is_some())
        {
            let first_visible = targets
                .iter()
                .find(|(_, k, _)| {
                    !self.canvas.is_removed(k) && self.canvas.shows(&k.workspace, &k.package)
                })
                .map(|(_, k, _)| k.clone());
            if let Some(first) = first_visible {
                self.canvas.select_only(first);
                added_any = true;
            }
        }

        if added_any {
            self.canvas_dirty = true;
        }
        self.maybe_run_initial_fit();
    }

    /// Wait for all initial reads so the fastest project doesn't determine the overview.
    fn maybe_run_initial_fit(&mut self) -> bool {
        if !self.needs_initial_fit || self.projects.pending_name().is_some() {
            return false;
        }
        let s = self.preview.pane.get();
        if s.width.0 <= 0.0 || s.height.0 <= 0.0 {
            return false;
        }
        let frames = self.visible_frames();
        if frames.is_empty() {
            return false;
        }
        self.needs_initial_fit = false;
        let rects: Vec<_> = frames
            .iter()
            .map(canvas::FrameRecord::canvas_rect)
            .collect();
        self.canvas
            .camera
            .fit_all(&rects, (s.width.0, s.height.0), canvas::FIT_MARGIN);
        self.canvas_dirty = true;
        true
    }

    /// Opens the selected app in the core when it differs from what is open, creating the core
    /// on first use. Returns whether what the core runs changed.
    fn sync_open(&mut self) -> bool {
        if !self.supported {
            return false;
        }
        let wanted = self.wanted_frame();
        let runnable = wanted
            .and_then(|k| self.projects.find_target(&k).map(|(_, d, t)| (k.clone(), d, t)));
        let Some((key, d, t)) = runnable else {
            return self.set_parked(true);
        };
        if self.opened.as_ref() == Some(&key) {
            return self.set_parked(false);
        }
        let (d, t) = (d.clone(), t.clone());
        let switching = self.opened.is_some();
        if switching {
            self.capture_open_frame_for_hold();
            self.release_all_buttons();
        }
        self.parked = false;
        if self.rails.pin_local_gedk
            && matches!(t.tier, crate::workbench::project::Tier::Sandbox { .. })
        {
            if let Some(ok_crate) = projects::gedk_crate() {
                if let Err(e) = template::pin_local_gedk(&t.manifest, &ok_crate) {
                    eprintln!("btv-app: pin_local_gedk failed: {e}");
                }
            }
        }
        let cfg = &self.cfg;
        let offline = self.rails.offline_only;
        let bus_sock = self
            .node_bus
            .lock()
            .ok()
            .and_then(|bus| bus.socket_path().map(Path::to_path_buf));
        let core = self
            .core
            .get_or_insert_with(|| Core::new_waking(cfg.clone(), self.projects.wake.clone()));
        core.set_offline(offline);
        core.set_node_bus_sock(bus_sock);
        core.set_visible(self.visible);
        core.open(&d, &t);
        self.opened = Some(key);
        self.viewport_sent = None;
        self.rail.detail = None;
        self.rail.selected = None;
        self.rail.expanded = false;
        if switching {
            surface::clear();
        }
        true
    }

    /// Parks or resumes the open target and returns whether that changed anything.
    fn set_parked(&mut self, parked: bool) -> bool {
        if self.opened.is_none() || self.parked == parked {
            return false;
        }
        if let Some(core) = self.core.as_mut() {
            core.set_visible(self.visible && !parked);
        }
        if parked {
            self.release_all_buttons();
            if matches!(self.menu, Some(Menu::Preset | Menu::Scale)) {
                self.menu = None;
            }
        }
        self.parked = parked;
        true
    }

    /// Polls a pending new app request against its Fix Here controller and
    /// workspace discovery.
    fn poll_ghost(&mut self, now: Instant, cx: &App) -> bool {
        let Some(ghost) = self.ghost.as_mut() else {
            return false;
        };
        if ghost.phase_locked_for_test {
            return false;
        }
        let controller = ghost.controller.read(cx);
        let status = controller.status().clone();
        if controller.thread_id().is_none() && matches!(status, FixHereThreadState::Error(_)) {
            // No run to discover. Keep the pending slot for a retry from Chat.
            let changed = ghost.phase != GhostPhase::FinishedEmpty;
            ghost.phase = GhostPhase::FinishedEmpty;
            return changed;
        }
        match ghost.phase {
            GhostPhase::Building => {
                let ws = ghost.workspace.clone();
                let running = status.is_active() || status == FixHereThreadState::WaitingForInput;
                if running {
                    if now.duration_since(ghost.last_discover) >= NEW_APP_POLL {
                        ghost.last_discover = now;
                        self.projects.discover_workspace(&ws, &self.cfg.cargo);
                    }
                    return false;
                }
                // Thread ended: ensure a discovery that STARTED after the thread ended runs and
                // completes before declaring FinishedEmpty.
                if !ghost.final_check_done {
                    if self.projects.is_workspace_pending(&ws) {
                        // A periodic read started while the agent was still running; wait for
                        // it to finish so the final check starts after the agent ended.
                        return false;
                    }
                    ghost.final_check_done = true;
                    ghost.last_discover = now;
                    self.projects.discover_workspace(&ws, &self.cfg.cargo);
                    return false;
                }
                if !self.projects.is_workspace_pending(&ws) {
                    if let Some(g) = self.ghost.as_mut() {
                        g.phase = GhostPhase::FinishedEmpty;
                    }
                    return true;
                }
                false
            }
            GhostPhase::FinishedEmpty => {
                if status.is_active() {
                    ghost.phase = GhostPhase::Building;
                    ghost.final_check_done = false;
                    ghost.last_discover = now;
                    return true;
                }
                false
            }
        }
    }

    /// Polls discovery, cached thumbnail loads, pending ghost builds, and the core. Publishes
    /// new frames to `workbench::surface`, refreshes the rail, camera persistence, and agent
    /// snapshot at most every 250 ms, and returns whether the view must redraw.
    pub(super) fn poll(&mut self, cx: &mut Context<Self>) -> bool {
        self.drain(cx, true)
    }

    pub(super) fn drain(&mut self, cx: &mut Context<Self>, tick: bool) -> bool {
        let now = Instant::now();
        self.projects.wake.take_ready();
        let mut redraw = self.drain_sections(now, cx);
        if let Some(prep) = &mut self.prewarm { redraw |= prep.poll(); }

        if let Some((_, rx)) = &self.manifest_watcher {
            let mut manifest_changed = false;
            while rx.try_recv().is_ok() {
                manifest_changed = true;
            }
            if manifest_changed {
                for i in 0..self.projects.store.records.len() {
                    self.projects.discover(i, &self.cfg.cargo);
                }
            }
        }

        if let Some(result) = self.duplicate.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.duplicate = None;
            match result {
                Ok((manifest,package,source)) => {
                    let ws = manifest.parent().unwrap();
                    let key = AppKey::new(ws.canonicalize().unwrap_or_else(|_|ws.to_path_buf()),package);
                    self.canvas.ensure_frame(&key,source.preset,source.scale);
                    if let Some(frame)=self.canvas.frame_mut(&key) {
                        frame.design_system=source.design_system;
                        frame.release_target=source.release_target;
                        frame.scale_locked=source.scale_locked;
                    }
                    self.open_sandbox_on_canvas(&manifest);
                }
                Err(err) => self.flash(err),
            }
            redraw = true;
        }
        let finished = self.projects.poll();
        if !finished.is_empty() {
            for &idx in &finished {
                if let Some(slot) = self.projects.slots.get(idx) {
                    if matches!(slot.refresh, RefreshState::Idle) {
                        if let Some(d) = &slot.current {
                            let name = self.projects.name(idx);
                            if !d.targets.is_empty() && !d.ok_has_host {
                                self.flash(format!("{name}'s gedk copy predates module hosting."));
                            } else if d.targets.is_empty()
                                && d.apps.is_empty()
                                && self
                                    .ghost
                                    .as_ref()
                                    .is_none_or(|g| g.workspace != d.workspace_root)
                            {
                                self.flash(format!("{name} has no gedk app to run."));
                            }
                        }
                    }
                }
            }
            self.sync_discovered_frames(true);
            self.watch_manifests();
            self.slow_dirty = true;
        }

        // Drain loaded Tier 1 overview thumbnails.
        while let Ok((key, frame)) = self.thumb_rx.try_recv() {
            self.cached_loads_pending.remove(&key);
            if let Some(frame) = frame {
                self.overview_thumbs.entry(key).or_insert(frame);
                redraw = true;
            }
        }
        // Drain demand-loaded Tier 2 full-res frames.
        while let Ok((key, loaded)) = self.high_res_rx.try_recv() {
            self.high_res_inflight.remove(&key);
            if let Some(frame) = loaded {
                self.insert_high_res(key, frame);
                redraw = true;
            } else {
                self.high_res_missing.insert(key);
            }
        }

        self.resume_build(cx);
        if self.poll_ghost(now, cx.app()) {
            self.slow_dirty = true;
            redraw = true;
        }
        if self.follow_runs(now, cx.app()) {
            self.slow_dirty = true;
            redraw = true;
        }
        self.sync_chat(cx);

        // If a test or synchronous mutation populated projects without going through poll(),
        // ensure frames are materialized.
        if !self.projects.all_hostable_targets().is_empty()
            && self.visible_frames().is_empty()
            && self.canvas.current_app().is_none()
            && self.canvas.apps.is_empty()
            && self.canvas.removed.is_empty()
        {
            self.sync_discovered_frames(true);
        }

        if self.sync_open() {
            self.slow_dirty = true;
        }

        if self.maybe_run_initial_fit() {
            self.slow_dirty = true;
            redraw = true;
        }

        if let Some((_, at, _)) = &self.flash {
            if now.duration_since(*at) >= FLASH_FOR {
                self.flash = None;
                self.slow_dirty = true;
            }
        }
        self.poll_shot(cx);
        if self.beam.poll() {
            self.slow_dirty = true;
            redraw = true;
        }
        let (bus_rev, nav_request) = self
            .node_bus
            .lock()
            .map(|mut bus| (bus.revision(), bus.take_navigation()))
            .unwrap_or((self.last_bus_revision, None));
        if bus_rev != self.last_bus_revision {
            self.last_bus_revision = bus_rev;
            if let Some(core) = self.core.as_mut() {
                core.poke_bus();
            }
            self.slow_dirty = true;
            redraw = true;
        }
        if let Some((from_node, target_pkg)) = nav_request {
            if let Some(target_key) = self.resolve_beam_nav_target(&target_pkg) {
                self.canvas.restore_to_canvas(&target_key);
                self.select_app(target_key.clone(), true);
                let _ = self.sync_open();
                self.flash_calm(format!("BEAM nav: {from_node} -> {}", target_key.slug()));
                redraw = true;
            }
        }

        let parked = self.parked;
        let selected_vp = self.open_viewport();

        let mut published_frame: Option<Arc<RgbaFrame>> = None;
        if let Some(core) = self.core.as_mut() {
            if let Some((w, h, s)) = selected_vp.filter(|_| self.visible && !parked) {
                let want = (w, h, s.to_bits());
                if self.viewport_sent != Some(want) {
                    core.set_viewport(w, h, s);
                    self.viewport_sent = Some(want);
                }
            }
            let theme = cx.app().theme();
            core.set_appearance(theme.is_dark, theme.high_contrast);
            let polled = core.drain(now, tick);
            if let Some((id, hit)) = core.take_inspected() {
                if let Some(pick) = self
                    .context_menu
                    .as_mut()
                    .and_then(|m| m.pick.as_mut())
                    .filter(|p| p.id == id)
                {
                    pick.hit = Some(hit);
                    redraw = true;
                } else if let Some((_, controller, revision)) = self
                    .pending_pick
                    .as_ref()
                    .filter(|(request, ..)| *request == id)
                {
                    controller.update(cx, |c, cx| {
                        let mut target = c.active_target().clone();
                        agent::refine_hit(&mut target, &hit);
                        c.refine_target(*revision, target, cx);
                    });
                    self.pending_pick = None;
                    redraw = true;
                }
            }
            if let Some(frame) = polled.new_frame {
                surface::publish(Arc::clone(&frame));
                published_frame = Some(frame);
                redraw |= !parked;
            }
            if polled.changed {
                self.slow_dirty = true;
            }
            if self.visible && !parked {
                let view = core.view();
                follow_build(
                    &mut self.rail,
                    &mut self.last_build_gen,
                    view.build.last.as_ref(),
                    view.diagnostics,
                );
                if let Some(key) = self.opened.as_ref() {
                    let status = match &view.session.run {
                        RunState::Running => NodeStatus::Online,
                        RunState::Starting => NodeStatus::Reloading,
                        RunState::Stopped { .. } => NodeStatus::Crashed,
                        RunState::Empty => NodeStatus::Reloading,
                    };
                    let node = node_bus::node_name(&key.slug());
                    if self.last_bus_run.as_ref() != Some(&(node.clone(), status)) {
                        self.last_bus_run = Some((node.clone(), status));
                        if let Ok(mut bus) = self.node_bus.lock() {
                            match status {
                                NodeStatus::Online => {
                                    bus.register_node(&key.slug());
                                    bus.join_topic(&node, "workbench/canvas");
                                    let payload = format!(
                                        "status=running build={}",
                                        view.session.gen_running.unwrap_or(0)
                                    );
                                    bus.publish(
                                        &node,
                                        "workbench/canvas",
                                        payload.into_bytes(),
                                        true,
                                    );
                                }
                                NodeStatus::Crashed => {
                                    bus.set_node_status(
                                        &node,
                                        NodeStatus::Crashed,
                                        "worker stopped",
                                    );
                                }
                                NodeStatus::Reloading => {
                                    bus.set_node_status(&node, NodeStatus::Reloading, "building");
                                }
                                NodeStatus::Offline => {
                                    bus.set_node_status(&node, NodeStatus::Offline, "closed");
                                }
                            }
                        }
                        self.slow_dirty = true;
                    }
                }
            }
        }

        if let (Some(key), Some(dims)) = (self.opened.clone(), self.view().session.module.as_ref().and_then(|m| m.app_size)) {
            if let Some(preset) = self.canvas.frame(&key).map(|f| f.preset) {
                let resolved = preset.resolve(dims);
                if preset != resolved {
                    self.resize_views(&key, preset, resolved);
                    self.save_canvas_now();
                    self.slow_dirty = true;
                    redraw = true;
                }
            }
        }
        // While a picture is taken, `poll_capture` keeps the one frame that is worth showing.
        if let Some(frame) = published_frame.filter(|_| !self.capturing()) {
            if let Some(key) = self.opened.clone() {
                let first_save = self.frame_saved_once.insert(key.clone());
                let size_changed = self.high_res_frames.get(&key).is_some_and(|(_, prev)| {
                    (prev.width, prev.height) != (frame.width, frame.height)
                });
                let save_now = first_save || (size_changed && !self.preview.gesture.is_layout());
                if save_now || !self.overview_thumbs.contains_key(&key) {
                    self.update_overview_thumb(key.clone(), &frame);
                }
                self.insert_high_res(key.clone(), Arc::clone(&frame));
                self.note_live_frame(&key);
                if save_now {
                    agent::spawn_cache_frame(self.cfg.cache_dir.clone(), key, frame);
                }
            }
        }

        if self.poll_capture(now) {
            self.slow_dirty = true;
            redraw = true;
        }

        let due = self
            .last_slow_refresh
            .is_none_or(|t| now.duration_since(t) >= SLOW_REFRESH);
        if (self.canvas_dirty || (self.visible && self.slow_dirty)) && due {
            if self.canvas_dirty {
                self.save_canvas_now();
            }
            if self.visible && self.slow_dirty {
                self.slow_dirty = false;
                self.agents.refresh_with_rails(&self.view(), &self.rails);
                if self.tools_open {
                    self.refresh_rail();
                }
                redraw = true;
            }
            self.last_slow_refresh = Some(now);
        }
        redraw && self.visible
    }

    pub(super) fn needs_poll(&mut self, now: Instant) -> bool {
        if self.projects.wake.take_ready() || self.deadline().is_some_and(|at| at <= now) {
            return true;
        }
        if !self.visible {
            return false;
        }
        if self.ghost.is_some() || self.runs_pending() {
            return true;
        }
        // Project selection, the frame viewport and module input can all change
        // during dispatch or layout without an asynchronous producer.
        if self.sync_open() {
            self.slow_dirty = true;
            return true;
        }
        let selected_vp = self.open_viewport();
        self.core.as_ref().is_some_and(|core| {
            core.needs_poll()
                || (!self.parked
                    && selected_vp
                        .is_some_and(|(w, h, s)| self.viewport_sent != Some((w, h, s.to_bits()))))
        })
    }

    pub(super) fn preview_focused(&self, window: &Window) -> bool {
        self.frame_focus.is_focused(window)
    }

    pub(super) fn pending(&self) -> bool {
        self.pending_shot.is_some()
            || self.ghost.is_some()
            || self.runs_pending()
            || self.beam.active_count() > 0
            || self.projects.slots.iter().any(|s| s.is_pending())
            || self.core.as_ref().is_some_and(Core::pending)
    }

    pub(super) fn cook_deadline(&self, now: Instant) -> Option<Instant> {
        self.core.as_ref().and_then(|core| core.cook_deadline(now))
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        let sections = self
            .sections
            .as_ref()
            .and_then(|s| s.deadline(Instant::now()));
        let rerun = self.core.as_ref().and_then(Core::rerun_deadline);
        let canvas = self
            .last_slow_refresh
            .filter(|_| self.canvas_dirty)
            .map(|at| at + SLOW_REFRESH);
        let ghost = self
            .ghost
            .as_ref()
            .filter(|g| g.phase == GhostPhase::Building)
            .map(|g| g.last_discover + NEW_APP_POLL);
        let runs = self.runs_deadline();
        if !self.visible {
            return [sections, rerun, canvas, ghost, runs].into_iter().flatten().min();
        }
        let flash = self.flash.as_ref().map(|(_, at, _)| *at + FLASH_FOR);
        let rail = self
            .last_slow_refresh
            .filter(|_| self.slow_dirty)
            .map(|at| at + SLOW_REFRESH);
        [sections, rerun, canvas, ghost, runs, flash, rail]
            .into_iter()
            .flatten()
            .min()
    }

    pub(super) fn on_enter(&mut self, _cx: &mut Context<Self>) {
        self.visible = true;
        self.last_slow_refresh = None;
        self.slow_dirty = true;
        if let Some(core) = self.core.as_mut() {
            core.set_visible(!self.parked);
        }
    }

    /// Whether a sink has enabled preview ticks. An idle preview needs no timer.
    pub(super) fn is_ticking(&self) -> bool {
        self.visible
    }

    /// The tab was left: disables cooks before draining any racing replies, and flushes canvas persistence.
    pub(super) fn on_leave(&mut self) {
        if let Some(sections) = &mut self.sections {
            sections.hide_all();
        }
        self.cancel_active_gesture();
        self.preview.space_held = false;
        self.capture_open_frame_for_hold();
        if self.canvas_dirty {
            self.save_canvas_now();
        }
        self.visible = false;
        self.menu = None;
        self.context_menu = None;
        self.empty_menu = None;
        self.canvas_tools = Default::default();
        if let Some(core) = self.core.as_mut() {
            core.set_visible(false);
            core.set_focus(false);
        }
        self.release_all_buttons();
    }

    /// Rebuilds now; the desk's Refresh button and F5 land here. A project that could not be
    /// read is read again instead. Returns `true` when a rebuild or rediscovery started.
    pub(super) fn build_now(&mut self) -> bool {
        if let Some(core) = self.live_core() {
            core.build_now();
            return true;
        }
        self.projects.rediscover_failed(&self.cfg.cargo)
    }

    /// Whether a build, or a first read of a project, is currently running. Re-reads of a
    /// project already on the canvas stay quiet, as they do in the strip.
    pub(super) fn is_building(&self) -> bool {
        self.view().build.running || self.projects.pending_name().is_some()
    }

    /// Whether the most recent build/run notice reports a failure.
    pub(super) fn last_build_failed(&self) -> bool {
        self.view().notice.is_some_and(is_failure)
    }

    pub(super) fn any_input_focused(&self, window: &Window, app: &App) -> bool {
        self.projects
            .path_input
            .iter()
            .chain(self.custom_size.iter())
            .chain(self.projects.atlas_search.iter())
            .chain(self.projects.fieldbook.iter().map(|b| &b.search))
            .any(|input| input.read(app).focus_handle().is_focused(window))
    }

    pub(super) fn frame_focused(&self, window: &Window) -> bool {
        self.frame_focus.is_focused(window)
    }

    /// Closes the topmost Workbench overlay (context menu, open strip menu/popover, or
    /// expanded problem) and returns whether something closed. Escape reaches the module
    /// otherwise.
    pub(super) fn dismiss_overlay(&mut self) -> bool {
        if self.welcome.is_some() {
            // The welcome screen handles Escape, including cancelling browser approval.
            return false;
        }
        // Let the canvas cancel its active gesture before Escape leaves a preview.
        if self.preview.gesture.is_layout() {
            return false;
        }
        let shown = self.tools_open
            && self.rail.tab == RailTab::Problems
            && self
                .rail
                .selected
                .is_some_and(|i| i < self.view().diagnostics.len());
        if !shown {
            self.rail.expanded = false;
        }
        if self.context_menu.take().is_some() {
            return true;
        }
        if self.empty_menu.take().is_some() {
            return true;
        }
        if self.canvas_tools.dismiss() {
            return true;
        }
        if self.menu.take().is_some() {
            self.projects.add_error = None;
            return true;
        }
        if self.rail.expanded {
            self.rail.expanded = false;
            return true;
        }
        if self.chat.previewing() && self.shown_ghost().is_none() && !self.visible_frame_refs().is_empty() {
            self.chat.preview_requested = false;
            return true;
        }
        false
    }

    /// Returns an open Workbench Fix Here controller so the desk hosts exactly one
    /// `FixHereHost`.
    pub(super) fn fix_here_open(&self, cx: &App) -> Option<Entity<FixHereController>> {
        self.agents
            .controllers
            .values()
            .find(|c| c.read(cx).is_open())
            .cloned()
    }

    /// Returns the manifest path of the currently selected hostable app, if any.
    #[doc(hidden)]
    pub fn selected_manifest(&self) -> Option<PathBuf> {
        self.selected_discovery_and_target()
            .map(|(_, t)| t.manifest)
    }

    /// Triggers a workspace re-discovery for `ws` unless one is already in flight.
    #[doc(hidden)]
    pub fn rediscover_workspace(&mut self, ws: &Path) -> bool {
        self.projects.discover_workspace(ws, &self.cfg.cargo)
    }

    /// Returns whether workspace `ws` currently has a discovery in flight.
    #[doc(hidden)]
    pub fn is_workspace_pending(&self, ws: &Path) -> bool {
        self.projects.is_workspace_pending(ws)
    }

    /// Returns whether the open app is currently parked.
    #[doc(hidden)]
    pub fn is_parked(&self) -> bool {
        self.parked
    }

    /// Transitions an active ghost frame to the building phase without a live T3 Code session.
    #[doc(hidden)]
    pub fn set_ghost_building_for_test(&mut self, cx: &mut Context<Self>) {
        if self.ghost.is_none() {
            if let Some(controller) = self.prepare_build(cx) {
                self.chat.attach(controller, cx);
            }
        }
        if let Some(ghost) = self.ghost.as_mut() {
            ghost.phase = GhostPhase::Building;
            ghost.final_check_done = false;
            ghost.phase_locked_for_test = true;
            ghost.controller.update(cx, |c, cx| c.close(cx));
            self.slow_dirty = true;
            cx.notify();
        }
    }

    /// Transitions an active ghost frame to the finished-empty phase without a live T3 Code session.
    #[doc(hidden)]
    pub fn set_ghost_finished_empty_for_test(&mut self, cx: &mut Context<Self>) {
        if let Some(ghost) = self.ghost.as_mut() {
            ghost.phase = GhostPhase::FinishedEmpty;
            ghost.final_check_done = true;
            ghost.phase_locked_for_test = true;
            ghost.controller.update(cx, |c, cx| c.close(cx));
            self.slow_dirty = true;
            cx.notify();
        }
    }

    /// Returns live screen-space rectangles and metadata for every visible canvas frame.
    #[doc(hidden)]
    pub fn visible_frame_screen_info(&self, _window: &Window) -> Vec<serde_json::Value> {
        let origin = self
            .preview
            .bounds
            .get()
            .map(|b| b.origin)
            .unwrap_or(Point::ZERO);
        let camera = self.canvas.camera;
        self.visible_frame_refs()
            .into_iter()
            .map(|f| {
                let rects = canvas::frame_screen_rects(f.x, f.y, f.preset, camera);
                let (lw, lh) = f.preset.fixed_dims();
                serde_json::json!({
                    "package": f.package,
                    "view": f.view,
                    "selected": self.canvas.is_in_selection(&f.key()),
                    "primary": self.canvas.selected.as_ref() == Some(&f.key()),
                    "preset": f.preset.label(),
                    "scale": f.preview_scale(self.display_scale),
                    "logical_w": lw,
                    "logical_h": lh,
                    "canvas_x": f.x,
                    "canvas_y": f.y,
                    "title_rect": [
                        origin.x.0 + rects.title_bar.x,
                        origin.y.0 + rects.title_bar.y,
                        rects.title_bar.w,
                        rects.title_bar.h,
                    ],
                    "content_rect": [
                        origin.x.0 + rects.content.x,
                        origin.y.0 + rects.content.y,
                        rects.content.w,
                        rects.content.h,
                    ],
                })
            })
            .collect()
    }

    /// Returns a compact status snapshot for live Workbench automation and recording.
    #[doc(hidden)]
    pub fn live_status_json(&self, window: &Window, cx: &App) -> serde_json::Value {
        let view = self.view();
        let error_count = view
            .diagnostics
            .iter()
            .filter(|d| d.level == crate::workbench::cargo_json::Level::Error)
            .count();
        let warn_count = view
            .diagnostics
            .iter()
            .filter(|d| d.level == crate::workbench::cargo_json::Level::Warning)
            .count();
        let fix_here_open = self.fix_here_open(cx).is_some();
        let ghost_phase = self.ghost.as_ref().map(|g| format!("{:?}", g.phase));
        let rail_tab = format!("{:?}", self.rail.tab);
        serde_json::json!({
            "sections": self.section_telemetry(),
            "selected": self.canvas.selected.as_ref().map(|k| k.package.clone()),
            "selection": self
                .canvas
                .selection_keys()
                .into_iter()
                .map(|k| k.package)
                .collect::<Vec<_>>(),
            "selected_view": self.canvas.selected.as_ref().and_then(|k| k.view.clone()),
            "canvas": self.current_canvas(),
            "capturing": self.capturing(),
            "opened": self.opened.as_ref().map(|k| k.package.clone()),
            "notice": view.notice.map(|n| n.to_string()),
            "build_running": view.build.running,
            "build_unit": view.build.unit,
            "build_last_ok": view.build.last.as_ref().map(|l| l.ok),
            "build_last_ms": view.build.last.as_ref().map(|l| l.ms),
            "error_count": error_count,
            "warn_count": warn_count,
            "reloads": view.session.history.len(),
            "run_state": format!("{:?}", view.session.run),
            "paused": view.session.paused,
            "zoom": self.view_camera().zoom,
            "pan": [self.view_camera().pan_x, self.view_camera().pan_y],
            "menu_open": self.menu.map(|m| format!("{m:?}")),
            "context_menu_open": self.context_menu.is_some(),
            "fix_here_open": fix_here_open,
            "ghost_phase": ghost_phase,
            "rail_tab": rail_tab,
            "tools_open": self.tools_open,
            "chat_open": self.chat.open,
            "surface_published": crate::workbench::surface::published_count(),
            "surface_has_frame": crate::workbench::surface::current().is_some(),
            "frames": self.visible_frame_screen_info(window),
            "diagnostics": view.diagnostics.iter().take(8).map(|d| serde_json::json!({
                "level": format!("{:?}", d.level),
                "message": d.message,
                "location": d.location(),
            })).collect::<Vec<_>>(),
        })
    }

    /// Stops builds, watches and workers, and persists pending canvas and frame state.
    pub(super) fn shutdown(&mut self) {
        self.prewarm = None;
        self.sections = None;
        self.cancel_active_gesture();
        if self.canvas_dirty {
            self.save_canvas_now();
        }
        if let Some(key) = self.opened.clone() {
            if let Some((_, frame)) = self.high_res_frames.get(&key) {
                agent::save_cache_frame_sync(&self.cfg.cache_dir, &key, frame);
            }
        }
        if let Some(core) = self.core.as_mut() {
            core.shutdown();
        }
        self.beam.stop_all();
        if let Ok(mut bus) = self.node_bus.lock() {
            bus.mark_all_offline("workbench shutdown");
        }
        #[cfg(unix)]
        {
            self._node_bus_bridge = None;
        }
    }

    fn toggle_menu(&mut self, menu: Menu) {
        self.context_menu = None;
        self.menu = if self.menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
        if self.menu != Some(Menu::Import) {
            self.projects.add_error = None;
        }
    }

    fn open_import_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.menu = Some(Menu::Import);
        self.projects.atlas_search = None;
        self.projects.fieldbook = None;
        self.projects.add_error = None;
        let input = projects::ensure_path_input(&mut self.projects.path_input, cx);
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx.app_mut());
    }

    fn flash(&mut self, text: impl Into<String>) {
        self.flash = Some((text.into(), Instant::now(), StatusTone::Warn));
    }

    /// Shows a success or progress note in the calm tone, not the warning colour
    /// that `flash` uses for problems the user should act on.
    fn flash_calm(&mut self, text: impl Into<String>) {
        self.flash = Some((text.into(), Instant::now(), StatusTone::Calm));
    }

    /// Adds a project from a folder or manifest, starts its discovery, and closes the Import
    /// popover on success.
    fn add_project(&mut self, path: &Path) {
        self.add_project_at(path, None);
    }

    fn add_project_at(&mut self, path: &Path, package: Option<String>) {
        match self.projects.add(path, &self.cfg.cargo) {
            Ok(_) => {
                self.menu = None;
                self.projects.add_error = None;
                if let Some(input) = &self.projects.path_input {
                    self.clear_path_input = Some(input.clone());
                }
                let ws = path.canonicalize().ok().map(|p| {
                    if p.is_file() {
                        p.parent().unwrap_or(&p).to_path_buf()
                    } else {
                        p
                    }
                });
                if let Some(ws) = ws {
                    self.pending_select_workspace = Some((ws, package));
                }
                self.sync_discovered_frames(true);
            }
            Err(e) if self.menu == Some(Menu::Import) => self.projects.add_error = Some(e),
            Err(e) => self.flash(e),
        }
    }

    fn add_typed_path(&mut self, text: &str) {
        match projects::expand_path(text, projects::home().as_deref()) {
            Some(path) => self.add_project(&path),
            None => {
                self.projects.add_error =
                    Some("Type a project folder or its Cargo.toml, then add it.".to_owned());
            }
        }
    }

    /// Prepare a pending frame only after the chat's explicit build action.
    fn prepare_build(&mut self, cx: &mut Context<Self>) -> Option<Entity<FixHereController>> {
        if !self.supported || self.planning_an_app() {
            return None;
        }
        self.discard_build();
        // A new app always starts on an empty canvas, so its first view has the first slot.
        let pos = canvas::view_slot(0, 1, Preset::for_target(self.chat.release));
        self.menu = None;
        self.context_menu = None;

        let ok_crate = projects::gedk_crate();
        let manifest =
            match template::ensure_workspace(&self.default_workspace, ok_crate.as_deref()) {
                Ok(m) => m,
                Err(e) => {
                    self.flash(e);
                    return None;
                }
            };
        let ws = manifest
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .unwrap_or_else(|| self.default_workspace.clone());

        if let Err(e) = template::sync_agents_rails(&ws, &self.rails.agents_md_block()) {
            eprintln!("btv-app: could not sync AGENTS.md rails: {e}");
        }

        if let Err(e) = self.projects.add(&manifest, &self.cfg.cargo) {
            self.flash(e);
            return None;
        }

        let mut existing_packages: HashSet<String> =
            template::existing_member_dirs(&ws).into_iter().collect();
        if let Some(d) = self.projects.discovery_for_workspace(&ws) {
            existing_packages.extend(d.targets.iter().map(|t| t.package.clone()));
            existing_packages.extend(d.apps.iter().map(|a| a.package.clone()));
        }

        self.new_app_canvas();
        let id = self.current_canvas()?.to_owned();
        let (design, release) = (self.chat.design_id().to_owned(), self.chat.release);
        if let Some(app) = self.canvas.app_mut(&id) {
            app.workspace = Some(ws.clone());
            app.design_system = Some(design);
            app.release_target = release;
            app.existing = existing_packages.iter().cloned().collect();
            app.existing.sort();
        }
        let controller = self.canvas_controller(&id, &ws, cx);

        let mut target = agent::new_app_target_with_rails(&ws, pos, &self.rails);
        chat::apply_design(&mut target, self.chat.design_id());
        chat::apply_release(&mut target, self.chat.release);
        controller.update(cx, |c, cx| {
            c.reset_thread(cx);
            c.prepare_target(target, FixHereScope::App, cx);
        });
        self.chat.canvas = Some(id.clone());
        self.ghost = Some(PendingBuild {
            canvas: id,
            workspace: ws,
            pos,
            existing_packages,
            phase: GhostPhase::Building,
            last_discover: Instant::now(),
            final_check_done: false,
            phase_locked_for_test: false,
            controller: controller.clone(),
        });
        self.fit_views();
        self.slow_dirty = true;
        Some(controller)
    }

    /// The canvas reports its actual size after layout, including any dock or strip changes.
    /// Only react to changes so normal panning and zooming remain under the user's control.
    fn adapt_canvas_to_pane(&mut self) {
        let size = self.preview.pane.get();
        let pane = (size.width.0, size.height.0);
        if pane.0 <= 0.0 || pane.1 <= 0.0 || self.last_pane == Some(pane) {
            return;
        }
        let Some(old) = self.last_pane.replace(pane) else {
            return; // First layout belongs to initial fit.
        };
        if self.refit_views() {
            return;
        }
        let Some(frame) = self
            .canvas
            .selected
            .as_ref()
            .and_then(|k| self.canvas.frame(k))
        else {
            self.resize_zoom = None;
            return;
        };
        let mut camera = self.canvas.camera;
        let preferred = self
            .resize_zoom
            .take()
            .filter(|(applied, _)| *applied == camera)
            .map_or(camera.zoom, |(_, zoom)| zoom);
        let outer = |cam| canvas::frame_screen_rects(frame.x, frame.y, frame.preset, cam).outer;
        let before = outer(camera);
        let centered = (before.x + before.w * 0.5 - old.0 * 0.5).abs() <= 1.0
            && (before.y + before.h * 0.5 - old.1 * 0.5).abs() <= 1.0;
        let rect = frame.canvas_rect();
        const PAD: f32 = 12.0;
        let height = pane.1 - 2.0 * PAD;
        camera.zoom = preferred
            .min((pane.0 - 2.0 * PAD) / rect.w)
            .min(height / rect.h)
            .min((height - canvas::TITLE_BAR_MIN_H) / (rect.h - canvas::TITLE_BAR_H))
            .max(canvas::MIN_ZOOM);
        let after = outer(camera);
        if centered
            || camera.zoom != self.canvas.camera.zoom
            || after.x < 0.0
            || after.y < 0.0
            || after.right() > pane.0
            || after.bottom() > pane.1
        {
            camera.pan_x = (camera.pan_x + (pane.0 - after.w) * 0.5 - after.x).round();
            camera.pan_y = (camera.pan_y + (pane.1 - after.h) * 0.5 - after.y).round();
        }
        self.resize_zoom = (camera.zoom < preferred).then_some((camera, preferred));
        if camera != self.canvas.camera {
            self.canvas.camera = camera;
            self.canvas_dirty = true;
        }
    }

    /// Returns the size the core renders at: that of the frame it has open.
    fn open_viewport(&self) -> Option<(u32, u32, f32)> {
        let frame = self.canvas.frame(self.opened.as_ref()?)?;
        Some(preview::frame_viewport(
            frame.preset,
            frame.preview_scale(self.display_scale),
        ))
    }

    // Exploring the temporary gallery must not move the user's saved project camera.
    fn view_camera(&self) -> canvas::Camera {
        if self.chat.gallery.active {
            self.chat.gallery.camera
        } else {
            self.canvas.camera
        }
    }

    fn control_camera(&mut self) -> &mut canvas::Camera {
        if self.chat.gallery.active {
            self.chat.gallery.take_control()
        } else {
            self.needs_initial_fit = false;
            &mut self.canvas.camera
        }
    }

    fn zoom_to(&mut self, target_zoom: f32) {
        let vp = self.canvas_viewport();
        self.control_camera().set_zoom_about((vp.0 * 0.5, vp.1 * 0.5), target_zoom);
        if !self.chat.gallery.active {
            self.save_canvas_now();
        }
    }

    pub(super) fn fit_all(&mut self) {
        if self.chat.gallery.active {
            self.chat.gallery.fit_all();
            return;
        }
        self.needs_initial_fit = false;
        let vp = self.canvas_viewport();
        if self.current_canvas().is_some() {
            self.fit_views();
        } else {
            let rects: Vec<_> = self
                .visible_frames()
                .iter()
                .map(canvas::FrameRecord::canvas_rect)
                .collect();
            self.canvas.camera.fit_all(&rects, vp, canvas::FIT_MARGIN);
        }
        self.save_canvas_now();
    }

    pub(super) fn fit_selection(&mut self) {
        let keys = self.canvas.selection_keys();
        if keys.is_empty() {
            self.fit_all();
            return;
        }
        self.needs_initial_fit = false;
        let vp = self.canvas_viewport();
        let rects: Vec<_> = keys
            .iter()
            .filter_map(|k| self.canvas.frame(k).map(canvas::FrameRecord::canvas_rect))
            .collect();
        self.canvas.camera.fit_all(&rects, vp, canvas::FIT_MARGIN);
        self.save_canvas_now();
    }

    pub(super) fn select_all_visible(&mut self) {
        let keys: Vec<_> = self
            .visible_frame_refs()
            .into_iter()
            .map(|f| f.key())
            .collect();
        if keys.is_empty() {
            return;
        }
        let primary = self
            .canvas
            .selected
            .clone()
            .filter(|k| keys.iter().any(|v| v == k))
            .or_else(|| keys.first().cloned());
        self.canvas.replace_selection(keys, primary);
        self.canvas_dirty = true;
        self.save_canvas_now();
    }

    fn nudge_selection(&mut self, dx: f32, dy: f32, repeat: bool) {
        let keys = self.canvas.selection_keys();
        if keys.is_empty() {
            return;
        }
        if !repeat {
            self.push_canvas_undo();
        }
        for key in keys {
            if let Some(frame) = self.canvas.frame_mut(&key) {
                frame.x += dx;
                frame.y += dy;
            }
        }
        self.canvas_dirty = true;
        self.save_canvas_now();
    }

    pub(super) fn remove_selection_from_canvas(&mut self) {
        let keys = self.canvas.selection_keys();
        if keys.is_empty() {
            return;
        }
        let count = keys.len();
        self.push_canvas_undo();
        for key in keys {
            self.remove_frame_from_canvas_now(&key);
        }
        self.save_canvas_now();
        self.flash_calm(format!(
            "Took {count} {} off the canvas. Apps brings them back.",
            if count == 1 { "frame" } else { "frames" }
        ));
    }

    fn remove_frame_from_canvas_now(&mut self, key: &AppKey) {
        if self.opened.as_ref() == Some(key) {
            self.capture_open_frame_for_hold();
            self.release_all_buttons();
            if let Some(core) = self.core.as_mut() {
                core.shutdown();
            }
            self.opened = None;
            self.parked = false;
            self.viewport_sent = None;
            surface::clear();
        }
        self.canvas.remove_from_canvas(key);
        self.slow_dirty = true;
    }

    fn update_selected_frame(&mut self, update: impl FnOnce(&mut canvas::FrameRecord)) {
        let Some(key) = self.canvas.selected.clone() else {
            return;
        };
        let Some(frame) = self.canvas.frame_mut(&key) else {
            return;
        };
        update(frame);
        self.save_canvas_now();
        self.slow_dirty = true;
    }

    fn run_key(&mut self, k: WbKey, window: &mut Window, cx: &mut Context<Self>) {
        match k {
            WbKey::Rebuild => {
                self.build_now();
            }
            WbKey::RestartCarry => self.command(Cmd::Restart { carry: true }),
            WbKey::RestartFresh => self.command(Cmd::Restart { carry: false }),
            WbKey::TogglePause => self.command(Cmd::TogglePause),
            // Stepping only advances a paused app; while it runs, ticks already do.
            WbKey::Step if self.view().session.paused => self.command(Cmd::Step),
            WbKey::Step => {}
            WbKey::Problem { back } => {
                self.show_tools(window);
                self.select_problem(back);
            }
            WbKey::CycleFocus { back } => self.cycle_focus(back, window, cx),
            WbKey::AskAgent => {
                let in_rail = self.rail_focus.contains_focused(window);
                match self.rail.selected {
                    Some(i) if in_rail && self.rail.tab == RailTab::Problems => {
                        self.ask_about_diagnostic(i, window, cx)
                    }
                    _ => self.ask_about_preview(window, cx),
                }
            }
        }
        cx.notify();
    }

    fn run_canvas_key(&mut self, k: CanvasKey, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat.previewing()
            && !matches!(k, CanvasKey::Chat | CanvasKey::ImportFolder)
            && !(self.chat.gallery.active && matches!(k, CanvasKey::FitAll | CanvasKey::Zoom100))
        {
            return;
        }
        match k {
            CanvasKey::Tools => self.canvas_tools.toggle_panel(),
            CanvasKey::Help => self.canvas_tools.toggle_help(),
            CanvasKey::Minimap => {
                self.canvas.options.minimap = !self.canvas.options.minimap;
                self.save_canvas_now();
            }
            CanvasKey::Chat => self.focus_chat(window, cx),
            CanvasKey::ImportFolder => self.open_import_popover(window, cx),
            CanvasKey::FitAll => self.fit_all(),
            CanvasKey::Zoom100 => self.zoom_to(1.0),
            CanvasKey::FitSelection => self.fit_selection(),
            CanvasKey::SelectAll => self.select_all_visible(),
            CanvasKey::Undo => self.undo_canvas_layout(),
            CanvasKey::Redo => self.redo_canvas_layout(),
            CanvasKey::ClearSelection => self.clear_canvas_selection(),
            CanvasKey::RemoveSelection => self.remove_selection_from_canvas(),
            CanvasKey::Nudge { dx, dy } => self.nudge_selection(dx, dy, false),
        }
        cx.notify();
    }

    fn command(&mut self, c: Cmd) {
        if let Some(core) = self.live_core() {
            core.command(c);
        }
    }

    fn cycle_focus(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut order = vec![css::focus_for("workbench-chat-toggle")];
        if self.chat.open {
            order.push(self.chat.focus.clone());
        }
        order.push(self.canvas_focus.clone());
        if self.tools_open {
            order.push(self.rail_focus.clone());
        }
        let current = order
            .iter()
            .position(|f| f.contains_focused(window))
            .or_else(|| {
                self.frame_focus
                    .is_focused(window)
                    .then_some(1 + self.chat.open as usize)
            })
            .unwrap_or(0);
        let next = (current + if back { order.len() - 1 } else { 1 }) % order.len();
        order[next].focus(window, cx.app_mut());
    }

    fn selected_discovery_and_target(
        &self,
    ) -> Option<(
        crate::workbench::project::Discovery,
        crate::workbench::project::Target,
    )> {
        let key = self.canvas.selected.as_ref()?;
        let (_, d, t) = self.projects.find_target(key)?;
        Some((d.clone(), t.clone()))
    }

    /// Returns the conversation about `key`: its app's own when it has a canvas, so a question
    /// about a view joins the rest, else one for the package.
    fn controller_for_key(
        &mut self,
        key: &AppKey,
        cx: &mut Context<Self>,
    ) -> Option<Entity<FixHereController>> {
        let app = self
            .canvas
            .app_of(&key.workspace, &key.package)
            .map(|a| a.id.clone());
        if let Some(id) = app {
            return Some(self.canvas_controller(&id, &key.workspace, cx));
        }
        let (_, d, t) = self.projects.find_target(key)?;
        Some(self.agents.controller_for(d, t, cx.app_mut()))
    }

    /// Shows the conversation of the frame selected on the shared canvas. An app canvas has one
    /// conversation, which [`Self::sync_chat`] shows.
    fn sync_app_chat(&mut self, cx: &mut Context<Self>) {
        if self.current_canvas().is_some() || !self.chat.open ||
            matches!(self.chat.step, chat::Step::Design | chat::Step::Brief | chat::Step::Review) { return; }
        let Some(key) = self.canvas.selected.clone() else {return};
        if self.chat.bound.as_ref() == Some(&key) { return; }
        let Some(manifest) = self.projects.find_target(&key).map(|(_,_,t)| t.manifest.clone()) else {return};
        let Some(controller) = self.controller_for_key(&key,cx) else {return};
        let current = controller.read(cx).active_target();
        if current.name.is_none() || current.name.as_deref() == Some(agent::NEW_APP_LABEL) {
            let mut target = FixHereTarget {
                name: Some(key.package.clone()),
                ancestors: vec!["Workbench".into(),key.package.clone()],
                app_context: vec![("Crate".into(),format!("{} ({})",key.package,manifest.display()))],
                ..Default::default()
            };
            if let Some(frame) = self.canvas.frame(&key) {
                chat::apply_frame_setup(&mut target,frame);
            }
            controller.update(cx, |c,cx| c.prepare_target(target, FixHereScope::App,cx));
        }
        self.chat.bound = Some(key);
        self.chat.attach(controller,cx);
    }

    fn ask_about_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.canvas.selected.clone() {
            let pick = self.preview.pointer.and_then(|at| {
                let size = self.canvas.frame(&key)?.preset.fixed_dims();
                self.pick_id = self.pick_id.wrapping_add(1);
                let id = self.pick_id;
                self.live_core()?.inspect_at(id, at);
                Some(preview::FramePick {
                    id,
                    at,
                    size,
                    frame: surface::current(),
                    hit: None,
                })
            });
            self.ask_about_frame(&key, pick, window, cx);
        }
    }

    fn ask_about_frame(
        &mut self,
        key: &AppKey,
        pick: Option<preview::FramePick>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, d, t)) = self.projects.find_target(key) else {
            self.flash(format!(
                "{} is not ready yet. Wait for its project to load, then ask again.",
                key.package
            ));
            return;
        };
        let (d, t) = (d.clone(), t.clone());
        let live = self.opened.as_ref() == Some(key) && self.has_live_core();
        let (w, h) = pick
            .as_ref()
            .map(|p| p.size)
            .or_else(|| self.canvas.frame(key).map(|f| f.preset.fixed_dims()))
            .unwrap_or((800, 600));
        let viewport = Size::new(px(w as f32), px(h as f32));
        let at = pick
            .as_ref()
            .map(|p| p.at)
            .unwrap_or((w as f32 / 2., h as f32 / 2.));
        let bounds = Bounds::new(Point::ZERO, viewport);
        let mut target = if live {
            agent::preview_target_with_rails(&self.view(), at, bounds, &self.rails)
        } else {
            let mut app_context = vec![
                ("Active view".to_owned(), "Workbench".to_owned()),
                ("Project".to_owned(), d.workspace_root.display().to_string()),
                (
                    "Crate".to_owned(),
                    format!("{} ({})", t.package, t.manifest.display()),
                ),
            ];
            agent::append_rails_context_rows(&self.rails, &mut app_context, &[]);
            FixHereTarget {
                name: Some(format!("{} preview", self.title_of(key))),
                description: Some("Held frame on the Workbench canvas.".to_owned()),
                pointer: point(px(at.0), px(at.1)),
                viewport,
                bounds: Some(bounds),
                ancestors: vec![
                    "Workbench".to_owned(),
                    agent::dir_name(&d.workspace_root),
                    t.package.clone(),
                ],
                app_context,
                ..FixHereTarget::default()
            }
        };
        if let Some(frame) = self.canvas.frame(key) {
            chat::apply_frame_setup(&mut target, frame);
        }
        if let Some(hit) = pick.as_ref().and_then(|p| p.hit.as_ref()) {
            agent::refine_hit(&mut target, hit);
        }
        if self.canvas.app_of(&key.workspace, &key.package).is_some() {
            // The answer to a question about a view is about that view.
            self.select_app(key.clone(), false);
            self.sync_chat(cx);
        }
        let Some(controller) = self.controller_for_key(key, cx) else {
            return;
        };
        let revision = controller.update(cx, |c, cx| {
            c.prepare_target(target, FixHereScope::App, cx);
            c.target_revision()
        });
        self.chat.bound = Some(key.clone());
        self.chat.attach(controller.clone(),cx);
        self.focus_chat(window,cx);
        self.pending_pick = pick
            .as_ref()
            .filter(|p| live && p.hit.is_none())
            .map(|p| (p.id, controller.clone(), revision));
        let frame = pick
            .and_then(|p| p.frame)
            .or_else(|| surface::current().filter(|_| live))
            .or_else(|| self.full_frame_for_key(key));
        if let Some(frame) = frame {
            match agent::spawn_shot(self.cfg.data_dir.join("shots"), frame, &self.projects.wake) {
                Ok(job) => {
                    self.pending_shot = Some(agent::PendingShot {
                        job,
                        revision,
                        controller,
                    })
                }
                Err(e) => self.shot_failed(e),
            }
        }
    }

    /// Attaches the preview snapshot to its dialog once its thread has written it.
    fn poll_shot(&mut self, cx: &mut Context<Self>) {
        let Some(result) = self.pending_shot.as_ref().and_then(|p| p.job.try_take()) else {
            return;
        };
        let Some(pending) = self.pending_shot.take() else {
            return;
        };
        match result {
            Ok(path) => pending
                .controller
                .update(cx, |c, cx| c.attach_snapshot(pending.revision, path, cx)),
            Err(e) => self.shot_failed(e),
        }
    }

    fn shot_failed(&mut self, e: std::io::Error) {
        eprintln!("btv-app: could not save a workbench snapshot: {e}");
        self.flash_calm("The agent gets the context without a picture of the frame.");
        self.slow_dirty = true;
    }

    fn apply_selected_setup(&self, target: &mut FixHereTarget) {
        if let Some(frame) = self
            .canvas
            .selected
            .as_ref()
            .and_then(|key| self.canvas.frame(key))
        {
            chat::apply_frame_setup(target, frame);
        }
    }

    fn open_with_prompt(
        &mut self,
        controller: Entity<FixHereController>,
        target: FixHereTarget,
        scope: FixHereScope,
        prompt: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        controller.update(cx, |c, cx| {
            if scope == FixHereScope::Gedk {
                c.open_for_target(target, scope, window, cx);
            } else {
                c.prepare_target(target, scope, cx);
            }
            let composer = c.composer().clone();
            if composer.read(cx).text().trim().is_empty() {
                composer.update(cx, |state, _| state.set_text(prompt));
            }
        });
        if scope == FixHereScope::App {
            self.chat.bound = self.canvas.selected.clone();
            self.chat.attach(controller, cx);
            self.focus_chat(window,cx);
        }
    }

    fn ask_about_diagnostic(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((d, t)) = self.selected_discovery_and_target() else {
            self.flash("Select an app whose project has loaded, then ask again.");
            return;
        };
        let Some(diag) = self.view().diagnostics.get(i).cloned() else {
            return;
        };
        let Some(controller) = self
            .canvas
            .selected
            .clone()
            .and_then(|key| self.controller_for_key(&key, cx))
        else {
            return;
        };
        let ok_dir = t.ok_dir.as_deref().or(d.ok_dir.as_deref()).filter(|_| controller.read(cx).developer_scope_enabled());
        let (mut target, scope) = agent::diagnostic_target(&diag, ok_dir);
        if scope == FixHereScope::App {
            self.apply_selected_setup(&mut target);
        }
        self.open_with_prompt(controller, target, scope, agent::FIX_ONE, window, cx);
    }

    pub(super) fn ask_about_build(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_discovery_and_target().is_none() {
            self.flash("Select an app whose project has loaded, then ask again.");
            return;
        }
        let view = self.view();
        let mut target = agent::build_target(&view, rail::ask_all_text(view.diagnostics));
        self.apply_selected_setup(&mut target);
        agent::append_rails_context_rows(&self.rails, &mut target.app_context, view.diagnostics);
        let Some(controller) = self
            .canvas
            .selected
            .clone()
            .and_then(|key| self.controller_for_key(&key, cx))
        else {
            return;
        };
        self.open_with_prompt(
            controller,
            target,
            FixHereScope::App,
            agent::FIX_ALL,
            window,
            cx,
        );
    }

    /// Returns a lightweight UI snapshot of the Workbench Node Bus.
    pub(super) fn node_bus_snapshot(&self) -> NodeBusSnapshot {
        let active = self
            .canvas
            .selected
            .as_ref()
            .map(|k| node_bus::node_name(&k.slug()));
        self.node_bus
            .lock()
            .map(|bus| bus.snapshot(active.as_deref()))
            .unwrap_or_default()
    }

    /// Returns the managed BEAM node snapshot for `key`, if one has been launched.
    pub(super) fn beam_snapshot_for(&self, key: &AppKey) -> Option<BeamNodeSnapshot> {
        self.beam.snapshot(key)
    }

    /// Returns the managed BEAM node snapshot for the currently selected canvas frame, if any.
    pub(super) fn selected_beam_snapshot(&self) -> Option<BeamNodeSnapshot> {
        let key = self.canvas.selected.as_ref()?;
        self.beam.snapshot(key)
    }

    fn resolve_nerves_export_plan(
        &self,
        key: &AppKey,
    ) -> Result<(String, PathBuf, PathBuf, PathBuf, template::ExportEntry), String> {
        let Some((_, d, t)) = self.projects.find_target(key) else {
            return Err(
                "Select a sandbox or module frame to export as a BEAM/Nerves OTP app.".to_owned(),
            );
        };
        let sandbox_dir = t
            .manifest
            .parent()
            .unwrap_or(&d.workspace_root)
            .to_path_buf();
        let entry = match &t.tier {
            crate::workbench::project::Tier::Sandbox { .. } => {
                template::ExportEntry::SandboxCreateApp
            }
            crate::workbench::project::Tier::Adapter { root } => {
                template::ExportEntry::AdapterRoot(root.clone())
            }
            crate::workbench::project::Tier::Module
            | crate::workbench::project::Tier::View { .. } => {
                if crate::workbench::project::has_sandbox_entry(&sandbox_dir.join("src/lib.rs")) {
                    template::ExportEntry::SandboxCreateApp
                } else {
                    return Err(format!(
                        "{} is a HostView module; export pub fn create_app(app: &mut App) or [package.metadata.workbench] root to build a standalone BEAM/Nerves Port.",
                        t.package
                    ));
                }
            }
        };
        let Some(ok_crate) = t
            .ok_dir
            .as_deref()
            .or(d.ok_dir.as_deref())
            .map(|dir| {
                let nested = dir.join("crates").join("gedk");
                if nested.join("Cargo.toml").is_file() {
                    nested
                } else {
                    dir.to_path_buf()
                }
            })
            .or_else(projects::gedk_software_crate)
            .or_else(projects::gedk_crate)
        else {
            return Err("Could not locate local gedk crate for BEAM/Nerves export.".to_owned());
        };
        if !ok_crate.join("src/software.rs").is_file() {
            return Err(format!(
                "gedk at {} lacks software.rs (CPU SoftwareRunner); point the sandbox at an gedk with prototype/nerves-port support to compile the BEAM/Nerves Port.",
                ok_crate.display()
            ));
        }
        let out_dir = d
            .workspace_root
            .join("nerves-export")
            .join(t.package.replace('-', "_"));
        Ok((t.package.clone(), sandbox_dir, ok_crate, out_dir, entry))
    }

    /// Exports the given canvas frame as a standalone BEAM/Nerves OTP application.
    pub(super) fn export_nerves_otp_for(&mut self, key: &AppKey) {
        let (package, sandbox_dir, ok_crate, out_dir, entry) =
            match self.resolve_nerves_export_plan(key) {
                Ok(plan) => plan,
                Err(msg) => {
                    self.flash(msg);
                    return;
                }
            };
        match template::export_nerves_otp_app_with_entry(
            &out_dir,
            &package,
            &sandbox_dir,
            &ok_crate,
            entry,
        ) {
            Ok(mix_exs) => {
                self.flash_calm(format!(
                    "Exported BEAM/Nerves OTP app to {}",
                    mix_exs.display()
                ));
            }
            Err(e) => self.flash(format!("BEAM/Nerves export failed: {e}")),
        }
    }

    /// Exports the currently selected canvas frame as a BEAM/Nerves OTP application.
    pub(super) fn export_selected_nerves_otp(&mut self) {
        if let Some(key) = self.canvas.selected.clone() {
            self.export_nerves_otp_for(&key);
        } else {
            self.flash("Select a sandbox or module frame to export as a BEAM/Nerves OTP app.");
        }
    }

    /// Launches (or stops if already active) a live BEAM/Nerves OTP node for `key`, bridged
    /// directly onto the Workbench's `{:packet, 4}` `node-bus.sock`.
    pub(super) fn toggle_beam_node_for(&mut self, key: &AppKey) {
        if self.beam.is_active(key) {
            self.beam.stop(key);
            self.slow_dirty = true;
            self.flash_calm(format!("Stopped BEAM node for {}.", key.package));
            return;
        }
        let (package, sandbox_dir, ok_crate, out_dir, entry) =
            match self.resolve_nerves_export_plan(key) {
                Ok(plan) => plan,
                Err(msg) => {
                    self.flash(msg);
                    return;
                }
            };
        let node_bus_sock = self
            .node_bus
            .lock()
            .ok()
            .and_then(|bus| bus.socket_path().map(Path::to_path_buf));
        let cargo_target_dir = self.cfg.cache_dir.join("beam-target");
        self.beam.launch(BeamNodeLaunchSpec {
            key: key.clone(),
            package: package.clone(),
            sandbox_dir,
            ok_crate,
            out_dir,
            entry,
            cargo_target_dir,
            node_bus_sock,
            mix_bin: BeamNodeLaunchSpec::default_mix_bin(),
            allow_crash_cmd: false,
        });
        self.slow_dirty = true;
        self.flash_calm(format!(
            "Compiling and launching BEAM/Nerves node for {package}…"
        ));
    }

    /// Launches or stops the BEAM/Nerves OTP node for the currently selected frame.
    pub(super) fn toggle_selected_beam_node(&mut self) {
        if let Some(key) = self.canvas.selected.clone() {
            self.toggle_beam_node_for(&key);
        } else {
            self.flash("Select a sandbox or module frame to launch as a BEAM/Nerves node.");
        }
    }

    /// Publishes a retained mesh ping onto `workbench/canvas` so all canvas frames and
    /// attached BEAM nodes receive it immediately.
    pub(super) fn broadcast_mesh_ping(&mut self, key: Option<&AppKey>) {
        let sender = key
            .or(self.canvas.selected.as_ref())
            .map(|k| node_bus::node_name(&k.slug()))
            .unwrap_or_else(|| "desk@workbench".to_owned());
        let payload = format!("ping from {sender}");
        let delivered = if let Ok(mut bus) = self.node_bus.lock() {
            bus.register_named(&sender);
            bus.join_topic(&sender, "workbench/canvas");
            bus.publish(
                &sender,
                "workbench/canvas",
                payload.clone().into_bytes(),
                true,
            )
        } else {
            0
        };
        self.slow_dirty = true;
        self.flash_calm(format!(
            "Broadcast `{payload}` on workbench/canvas ({delivered} peer delivery{})",
            if delivered == 1 { "" } else { "ies" }
        ));
    }

    /// Resolves a BEAM `workbench/navigate` package target to a discovered [`AppKey`],
    /// preferring the currently selected frame's workspace when multiple workspaces share a name.
    fn resolve_beam_nav_target(&self, target_pkg: &str) -> Option<AppKey> {
        let current_ws = self.canvas.selected.as_ref().map(|k| k.workspace.clone());
        let mut fallback = None;
        for slot in &self.projects.slots {
            let Some(d) = slot.current.as_ref() else {
                continue;
            };
            for t in &d.targets {
                if t.slug() == target_pkg {
                    let key = AppKey::of(&d.workspace_root, t);
                    if current_ws.as_deref() == Some(d.workspace_root.as_path()) {
                        return Some(key);
                    }
                    if fallback.is_none() {
                        fallback = Some(key);
                    }
                }
            }
        }
        fallback
    }

    /// Exports the given canvas frame's crate as a clean single-binary ZIP archive.
    pub(super) fn export_sandbox_zip_for(&mut self, key: &AppKey) {
        let Some((_, d, t)) = self.projects.find_target(key) else {
            self.flash("Could not locate selected crate to export ZIP.");
            return;
        };
        let Some(crate_dir) = t.manifest.parent() else {
            self.flash("Selected crate manifest has no parent directory.");
            return;
        };
        let out_zip = d
            .workspace_root
            .join("exports")
            .join(format!("{}.zip", t.package));
        match template::export_sandbox_zip(crate_dir, &out_zip) {
            Ok(path) => self.flash_calm(format!("Exported ZIP archive to {}", path.display())),
            Err(e) => self.flash(format!("ZIP export failed: {e}")),
        }
    }

    /// Exports the currently selected frame as a clean ZIP archive.
    pub(super) fn export_selected_sandbox_zip(&mut self) {
        if let Some(key) = self.canvas.selected.clone() {
            self.export_sandbox_zip_for(&key);
        } else {
            self.flash("Select a sandbox or module frame to export as a ZIP archive.");
        }
    }

    fn duplicate_frame(&mut self, key:&AppKey) {
        if self.duplicate.is_some() {self.flash_calm("Still copying the previous sandbox.");return;}
        let Some((_,_,target)) = self.projects.find_target(key) else {return};
        let Some(source) = self.canvas.frame(key).cloned() else {return};
        let Some(ok) = projects::gedk_crate() else {self.flash("Cannot locate the GEDK crate.");return};
        let target = target.clone();
        let (tx,rx) = self.projects.wake.channel();
        self.duplicate = Some(rx);
        std::thread::spawn(move || {
            let result = template::duplicate_sandbox(&template::workbench_sandboxes_dir(),&target,&ok);
            let _ = tx.send(result.map(|(path,package)|(path,package,source)));
        });
    }

    /// Opens an existing Workbench Cargo sandbox directory onto the Workbench canvas.
    pub(super) fn open_sandbox_on_canvas(&mut self, manifest: &Path) {
        if self.rails.pin_local_gedk {
            if let Some(ok_crate) = projects::gedk_crate() {
                let _ = template::pin_local_gedk(manifest, &ok_crate);
            }
        }
        match self.projects.add(manifest, &self.cfg.cargo) {
            Ok(_) => {
                self.menu = None;
                let ws = manifest
                    .parent()
                    .and_then(|p| p.canonicalize().ok())
                    .or_else(|| manifest.parent().map(Path::to_path_buf));
                if let Some(ws) = ws {
                    if let Some(d) = self.projects.discovery_for_workspace(&ws) {
                        if let Some(t) = d.targets.first() {
                            let key = AppKey::of(&d.workspace_root, t);
                            self.canvas.restore_to_canvas(&key);
                            self.select_app(key, true);
                        }
                    } else {
                        self.pending_select_workspace = Some((ws, None));
                    }
                }
                self.sync_discovered_frames(true);
                self.flash_calm(format!(
                    "Loading sandbox {} onto canvas…",
                    manifest
                        .parent()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| manifest.display().to_string())
                ));
            }
            Err(e) => self.flash(e),
        }
    }

    /// Scaffolds a fresh single-binary Cargo sandbox crate and mounts it on the canvas.
    pub(super) fn create_sandbox_on_canvas(&mut self) {
        let Some(ok_crate) = projects::gedk_software_crate().or_else(projects::gedk_crate) else {
            self.flash("Could not locate local gedk crate to scaffold a sandbox.");
            return;
        };
        let root = template::workbench_sandboxes_dir();
        let mut dir;
        let mut name;
        loop {
            self.sandbox_seq = self.sandbox_seq.saturating_add(1);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() % 100_000)
                .unwrap_or(0);
            name = format!("wb-sandbox-{ts}-{}", self.sandbox_seq);
            dir = root.join(format!("sandbox-{name}"));
            if !dir.exists() {
                break;
            }
        }
        match template::create_sandbox_app(&dir, &name, &ok_crate) {
            Ok(manifest) => self.open_sandbox_on_canvas(&manifest),
            Err(e) => self.flash(e),
        }
    }

    /// Renders the hidden-rails Actions dropdown menu (sandbox, BEAM/Nerves, and export actions).
    fn render_actions_menu(
        &self,
        p: DeskPalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let beam_snap = self.selected_beam_snapshot();
        let beam_label = match beam_snap.as_ref().map(|s| &s.state) {
            Some(beam::BeamNodeState::Running { pid, .. }) => format!("Stop BEAM node (pid {pid})"),
            Some(beam::BeamNodeState::Compiling { .. }) => "Stop BEAM node (compiling…)".to_owned(),
            Some(beam::BeamNodeState::Exporting) => "Stop BEAM node (exporting…)".to_owned(),
            _ => "Launch BEAM/Nerves node".to_owned(),
        };
        let beam_detail = match beam_snap.as_ref().map(|s| &s.state) {
            Some(st) if st.is_active() => format!("Active: {}", st.short_label()),
            _ => "Export, mix compile, and bridge live to node-bus.sock".to_owned(),
        };

        let mut rows: Vec<MenuRow> = vec![
            MenuRow::new(
                "workbench-welcome",
                "Welcome & T3 Code",
                |this, window, cx| {
                    this.show_welcome(cx);
                    this.focus.focus(window, cx.app_mut());
                },
            )
            .detail(Some("Connect T3 Code or replay the tutorial".to_owned())),
            MenuRow::new(
                "workbench-actions-new-sandbox",
                "New Cargo sandbox on canvas",
                |this, _, _| {
                    this.create_sandbox_on_canvas();
                },
            )
            .detail(Some(
                "Scaffold a single-binary app on the canvas".to_owned(),
            )),
        ];
        if self
            .canvas
            .selected
            .as_ref()
            .is_some_and(|key| self.projects.find_target(key).is_some())
        {
            rows.extend([
                MenuRow::new("workbench-actions-toggle-beam", beam_label, |this, _, _| {
                    this.toggle_selected_beam_node();
                })
                .detail(Some(beam_detail)),
                MenuRow::new(
                    "workbench-actions-export-nerves",
                    "Export BEAM/Nerves OTP app",
                    |this, _, _| {
                        this.export_selected_nerves_otp();
                    },
                )
                .detail(Some(
                    "Emit mix.exs, Supervisor, and {:packet, 4} Port".to_owned(),
                )),
                MenuRow::new(
                    "workbench-actions-export-zip",
                    "Export sandbox ZIP",
                    |this, _, _| {
                        this.export_selected_sandbox_zip();
                    },
                )
                .detail(Some(
                    "Clean single-binary Rust archive excluding target/".to_owned(),
                )),
            ]);
        }
        rows.push(
            MenuRow::new(
                "workbench-actions-mesh-ping",
                "Broadcast mesh ping",
                |this, _, _| {
                    this.broadcast_mesh_ping(None);
                },
            )
            .detail(Some(
                "Publish retained ping on workbench/canvas to all peers".to_owned(),
            )),
        );

        if !self.canvas.places.sections.is_empty() {
            rows.push(MenuRow::new("arrange-sections","Arrange sections",|wb,_,_| {
                wb.push_canvas_undo();
                wb.canvas.arrange_sections();
                wb.fit_all();
                wb.save_canvas_now();
            }).detail(Some("Group frames by section and fit the canvas".into())));
        }

        // Discovered Workbench Cargo sandboxes on this machine.
        let sandboxes = template::discover_workbench_sandboxes();
        for (i, sb) in sandboxes.iter().take(3).enumerate() {
            let manifest = sb.manifest.clone();
            let mut row = MenuRow::new(
                format!("workbench-actions-sandbox-{i}"),
                format!("Run sandbox: {}", sb.id),
                move |this, _, _| {
                    this.open_sandbox_on_canvas(&manifest);
                },
            );
            if i == 0 {
                row = row.section_before("Workbench sandboxes");
            }
            rows.push(row);
        }

        render_menu("workbench-actions-menu", rows, None, false, p, window, cx)
    }

    fn open_diagnostic(&mut self, i: usize) {
        let Some(diag) = self.view().diagnostics.get(i).cloned() else {
            return;
        };
        let Some(file) = diag.file else {
            return;
        };
        if let Err(e) = editor::open_at(&file, diag.line.max(1), diag.column.max(1)) {
            self.flash(e);
        }
    }

    fn render_apps_menu(
        &self,
        p: DeskPalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let targets = self.projects.all_hostable_targets();

        let mut on_canvas = Vec::new();
        let mut off_canvas = Vec::new();
        for (_, d, t) in targets {
            let key = AppKey::of(&d.workspace_root, t);
            if !self.canvas.shows(&key.workspace, &key.package) {
                continue;
            }
            let adapter = matches!(
                t.tier,
                crate::workbench::project::Tier::Adapter { .. }
                    | crate::workbench::project::Tier::Sandbox { .. }
            );
            if self.canvas.is_removed(&key) {
                off_canvas.push((key, adapter));
            } else {
                on_canvas.push((key, adapter));
            }
        }

        let footer = self
            .projects
            .unhostable_summary()
            .map(|line| (line, projects::UNHOSTABLE_TIP.to_owned()));

        // Each app that has a canvas, and the shared one once there is another to switch from.
        let mut canvases: Vec<(Option<String>, String, String)> = self
            .canvas
            .apps
            .iter()
            .filter(|a| !a.is_blank())
            .map(|a| {
                let detail = match (self.plan_of(a), &a.package) {
                    (Some(plan), _) if plan.views.len() != 1 => {
                        format!("{} views", plan.views.len())
                    }
                    (_, Some(_)) => "1 view".to_owned(),
                    (_, None) => "Planning".to_owned(),
                };
                (Some(a.id.clone()), a.name.clone(), detail)
            })
            .collect();
        if self.canvas.current_app().is_some() || !canvases.is_empty() {
            canvases.push((
                None,
                SHARED_CANVAS.to_owned(),
                "Imported and earlier apps".to_owned(),
            ));
        }
        let current = self.current_canvas();
        let views = self.current_plan().is_some();

        // Large app lists (>24 apps, e.g. Studio + Atlas + Fieldbook) use a virtualized
        // uniform_list so opening the Apps menu stays O(visible rows) instead of O(N).
        if on_canvas.len() + off_canvas.len() > 24 {
            enum AppEntry {
                Canvas {
                    id: Option<String>,
                    name: String,
                    selected: bool,
                },
                NewApp,
                OnCanvas {
                    key: AppKey,
                    name: String,
                    selected: bool,
                    id: String,
                },
                OffCanvasHeader,
                OffCanvas {
                    key: AppKey,
                    id: String,
                },
                Failed {
                    name: String,
                    id: String,
                },
            }
            let mut entries = Vec::with_capacity(on_canvas.len() + off_canvas.len() + 1);
            for (id, name, _) in canvases {
                entries.push(AppEntry::Canvas {
                    selected: id.as_deref() == current,
                    id,
                    name,
                });
            }
            entries.push(AppEntry::NewApp);
            for (i, (key, _)) in on_canvas.into_iter().enumerate() {
                let is_sel = self.canvas.is_in_selection(&key);
                entries.push(AppEntry::OnCanvas {
                    name: self.title_of(&key),
                    key,
                    selected: is_sel,
                    id: format!("workbench-app-{i}"),
                });
            }
            if !off_canvas.is_empty() {
                entries.push(AppEntry::OffCanvasHeader);
                for (i, (key, _)) in off_canvas.into_iter().enumerate() {
                    entries.push(AppEntry::OffCanvas {
                        key,
                        id: format!("workbench-app-off-{i}"),
                    });
                }
            }
            for (i, (name, _)) in self.projects.failures().into_iter().enumerate() {
                entries.push(AppEntry::Failed {
                    name,
                    id: format!("workbench-app-failed-{i}"),
                });
            }
            let entries = Rc::new(entries);
            let viewport = window.viewport_size();
            let row_h = 30.0f32;
            let list_h =
                ((entries.len() as f32) * row_h).min((viewport.height.0 - 96.0).max(200.0));
            let weak_wb = cx.weak_entity();
            let ulist =
                uniform_list(
                    "workbench-apps-menu-list",
                    entries.len(),
                    move |range, _, _| {
                        range
                            .map(|idx| match &entries[idx] {
                                AppEntry::Canvas { id, name, selected } => {
                                    let (canvas, weak, sel) =
                                        (id.clone(), weak_wb.clone(), *selected);
                                    menu_line(
                                        format!(
                                            "workbench-canvas-{}",
                                            id.as_deref().unwrap_or("shared")
                                        ),
                                        name.clone(),
                                        sel,
                                        row_h,
                                        p,
                                        move |_, app| {
                                            if let Some(wb) = weak.upgrade() {
                                                app.update_entity(&wb, |this, cx| {
                                                    this.menu = None;
                                                    this.show_canvas(canvas.as_deref());
                                                    cx.notify();
                                                });
                                            }
                                        },
                                    )
                                }
                                AppEntry::NewApp => {
                                    let weak = weak_wb.clone();
                                    menu_line(
                                        "workbench-new-app".to_owned(),
                                        "New app".to_owned(),
                                        false,
                                        row_h,
                                        p,
                                        move |win, app| {
                                            if let Some(wb) = weak.upgrade() {
                                                app.update_entity(&wb, |this, cx| {
                                                    this.menu = None;
                                                    this.start_new_app(win, cx);
                                                    cx.notify();
                                                });
                                            }
                                        },
                                    )
                                }
                                AppEntry::OffCanvasHeader => div()
                                    .h(px(row_h))
                                    .w_full()
                                    .px(px(10.0))
                                    .flex()
                                    .items_center()
                                    .border_t_1()
                                    .border_color(p.border)
                                    .child(css::line(SMALL.bold(), p.ink_muted, "Off the canvas")),
                                AppEntry::OnCanvas { key, name, selected, id } => {
                                    let key_click = key.clone();
                                    let weak = weak_wb.clone();
                                    let sel = *selected;
                                    css::press(id.clone(), name.clone(), move |_, _, app| {
                                        if let Some(wb) = weak.upgrade() {
                                            app.update_entity(&wb, |this, cx| {
                                                this.menu = None;
                                                this.select_app(key_click.clone(), true);
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .a11y_role(AccessibilityRole::MenuItem)
                                    .a11y_selected(sel)
                                    .h(px(row_h))
                                    .w_full()
                                    .px(px(10.0))
                                    .flex()
                                    .items_center()
                                    .when(sel, |d| d.bg(p.surface_selected))
                                    .hover(move |s| s.bg(p.surface_hover))
                                    .focus(move |s| s.bg(p.surface_hover))
                                    .child(css::ellipsized(
                                        LABEL,
                                        if sel { p.accent } else { p.ink },
                                        name.clone(),
                                    ))
                                }
                                AppEntry::Failed { name, id } => {
                                    let name_click = name.clone();
                                    let weak = weak_wb.clone();
                                    css::press(
                                        id.clone(),
                                        format!("Retry {name}"),
                                        move |_, _, app| {
                                            if let Some(wb) = weak.upgrade() {
                                                app.update_entity(&wb, |this, cx| {
                                                    this.menu = None;
                                                    if this
                                                        .projects
                                                        .rediscover_failed(&this.cfg.cargo)
                                                    {
                                                        this.flash_calm(format!(
                                                            "Reading {name_click} again…"
                                                        ));
                                                    }
                                                    cx.notify();
                                                });
                                            }
                                        },
                                    )
                                    .a11y_role(AccessibilityRole::MenuItem)
                                    .h(px(row_h))
                                    .w_full()
                                    .px(px(10.0))
                                    .flex()
                                    .items_center()
                                    .hover(move |s| s.bg(p.surface_hover))
                                    .focus(move |s| s.bg(p.surface_hover))
                                    .child(css::ellipsized(
                                        LABEL,
                                        p.error,
                                        format!("Retry {name}"),
                                    ))
                                }
                                AppEntry::OffCanvas { key, id } => {
                                    let key_click = key.clone();
                                    let weak = weak_wb.clone();
                                    css::press(id.clone(), key.package.clone(), move |_, _, app| {
                                        if let Some(wb) = weak.upgrade() {
                                            app.update_entity(&wb, |this, cx| {
                                                this.menu = None;
                                                this.restore_frame_to_canvas(key_click.clone());
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .a11y_role(AccessibilityRole::MenuItem)
                                    .h(px(row_h))
                                    .w_full()
                                    .px(px(10.0))
                                    .flex()
                                    .items_center()
                                    .hover(move |s| s.bg(p.surface_hover))
                                    .focus(move |s| s.bg(p.surface_hover))
                                    .child(css::ellipsized(LABEL, p.ink, key.package.clone()))
                                }
                            })
                            .collect()
                    },
                )
                .item_height(px(row_h))
                .w(px(300.0))
                .h(px(list_h));

            let mut panel = div()
                .id("workbench-apps-menu")
                .min_w(px(300.0))
                .max_w(px(420.0))
                .py(px(4.0))
                .flex()
                .flex_col()
                .bg(p.surface)
                .border_1()
                .border_color(p.border_strong)
                .occlude()
                .a11y_role(AccessibilityRole::Menu)
                .child(ulist);
            if let Some((line, tip)) = footer {
                let key = "workbench-apps-menu-footer".to_owned();
                panel = panel.child(crate::ui::adw::tooltip(
                    div()
                        .id(key.clone())
                        .px(px(10.0))
                        .py(px(5.0))
                        .border_t_1()
                        .border_color(p.border)
                        .a11y_tooltip(tip.clone())
                        .child(css::text(SMALL, p.ink_muted, line)),
                    key,
                    tip,
                ));
            }
            return strip_menu_overlay("workbench-apps-menu", panel, false, viewport, cx);
        }

        let mut rows: Vec<MenuRow> = Vec::new();
        let nothing_yet = canvases.is_empty() && on_canvas.is_empty() && off_canvas.is_empty();
        for (id, name, detail) in canvases {
            let on = id.as_deref() == current;
            rows.push(
                MenuRow::new(
                    format!("workbench-canvas-{}", id.as_deref().unwrap_or("shared")),
                    name,
                    move |this, _, _| this.show_canvas(id.as_deref()),
                )
                .selected(on)
                .detail(Some(detail)),
            );
        }
        rows.push(
            MenuRow::new("workbench-new-app", "New app", |this, win, cx| {
                this.start_new_app(win, cx)
            })
            .detail(Some("On a canvas of its own".to_owned())),
        );
        for (i, (key, adapter)) in on_canvas.into_iter().enumerate() {
            let name = self.title_of(&key);
            let is_sel = self.canvas.is_in_selection(&key);
            let detail = adapter.then(|| projects::ADAPTER_COPY.to_owned());
            let mut row = MenuRow::new(format!("workbench-app-{i}"), name, move |this, _, _| {
                this.select_app(key.clone(), true);
            })
            .selected(is_sel)
            .detail(detail);
            if i == 0 {
                row = row.section_before(if views { "Views" } else { "On this canvas" });
            }
            rows.push(row);
        }

        for (i, (key, _)) in off_canvas.into_iter().enumerate() {
            let name = self.title_of(&key);
            let mut row = MenuRow::new(format!("workbench-app-off-{i}"), name, move |this, _, _| {
                this.restore_frame_to_canvas(key.clone());
            });
            if i == 0 {
                row = row.section_before("Off the canvas");
            }
            rows.push(row);
        }

        for (i, (name, err)) in self.projects.failures().into_iter().enumerate() {
            let retry_name = name.clone();
            let mut row = MenuRow::new(
                format!("workbench-app-failed-{i}"),
                format!("Retry {name}"),
                move |this: &mut Workbench, _, _| {
                    if this.projects.rediscover_failed(&this.cfg.cargo) {
                        this.flash_calm(format!("Reading {retry_name} again…"));
                    }
                },
            )
            .detail(Some(err));
            if i == 0 {
                row = row.section_before("Could not load");
            }
            rows.push(row);
        }

        if nothing_yet {
            let label = self.projects.pending_name().map_or_else(
                || "No apps yet".to_owned(),
                |name| format!("Reading {name}…"),
            );
            rows.push(MenuRow::note("workbench-apps-empty", label));
            rows.push(MenuRow::new(
                "workbench-apps-chat",
                "Open Chat",
                Workbench::focus_chat,
            ));
            rows.push(MenuRow::new(
                "workbench-apps-import",
                "Import folder",
                Workbench::open_import_popover,
            ));
        }

        render_menu("workbench-apps-menu", rows, footer, false, p, window, cx)
    }

    fn render_strip(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = palette(window, cx);
        let view = self.view();
        let pending_name = self.projects.pending_name();
        let failed_proj = self.projects.first_failure();
        let status = status_line(
            &view,
            self.flash
                .as_ref()
                .map(|(f, _, tone)| (f.as_str(), *tone)),
            pending_name.as_deref(),
            failed_proj.as_ref().map(|(n, e)| (n.as_str(), e.as_str())),
        );
        let status = if status.is_none() || (view.build.running && view.build.completed_units == 0) {
            self.prewarm.as_ref().and_then(|job| job.label()).map(|s|(s,StatusTone::Calm)).or(status)
        } else {status};
        let paused = view.session.paused;
        let running = view.session.active.is_some();
        let has_selected = self.selected_is_live();
        let (preset, scale, auto_scale) = self
            .canvas
            .selected
            .as_ref()
            .and_then(|k| self.canvas.frame(k))
            .map(|f| {
                (
                    f.preset.normalized_fixed(),
                    f.preview_scale(self.display_scale),
                    !f.scale_locked,
                )
            })
            .unwrap_or((Preset::Small, self.display_scale, true));
        let menu = self.menu;
        let zoom_pct = format!("{}%", (self.view_camera().zoom * 100.0).round() as i32);
        let vp_w = window.viewport_size().width.0;
        // The app whose canvas this is, then the view being edited.
        let app_name = self.canvas.current_app().map(|a| a.name.clone());
        let editing = self
            .canvas
            .selected
            .as_ref()
            .filter(|k| k.view.is_some())
            .map(|k| self.title_of(k));
        let single_row = vp_w >= SINGLE_ROW_WIDTH;
        let strip_h = if has_selected && !single_row {
            2. * STRIP_H
        } else {
            STRIP_H
        };
        let errors = view.build.last.as_ref().filter(|b| !b.ok).map_or(0, |b| b.errors.max(1));
        let mut strip_model = protocol::StripModel {
            app_name,
            editing,
            width: vp_w,
            errors,
            single_row,
            chat_open: self.chat.open,
            tools_open: self.tools_open,
            menu: menu.map(|m| match m {
                Menu::Actions => protocol::StripMenu::Actions,
                Menu::Apps => protocol::StripMenu::Apps,
                Menu::Preset => protocol::StripMenu::Preset,
                Menu::Scale => protocol::StripMenu::Scale,
                Menu::Import => protocol::StripMenu::Import,
                Menu::Zoom => protocol::StripMenu::Zoom,
            }),
            status: status.map(|(s, tone)| {
                (
                    s,
                    match tone {
                        StatusTone::Calm => protocol::StripTone::Calm,
                        StatusTone::Warn => protocol::StripTone::Warn,
                        StatusTone::Error => protocol::StripTone::Error,
                    },
                )
            }),
            metrics: None,
            has_selected,
            preset_label: preset.label().to_owned(),
            scale_label: scale_label(scale),
            zoom_pct,
        };
        let room = vp_w - strip_view::names_width(&strip_model);
        strip_model.metrics = self.metrics.snapshot(room, running, strip_model.status.is_some());
        let strip_model = Rc::new(strip_model);

        let run_el = has_selected.then(|| {
            if let Some(run) = self.mount(
                sections::Model::Run(protocol::Run { running, paused }),
                window,
                cx,
            ) {
                run.into_any_element()
            } else {
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .when(self.sections.is_some(), |d| {
                        d.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, ev, win, cx| {
                                this.fix_section(protocol::RUN, ev, win, cx)
                            }),
                        )
                    })
                    .child(crate::ui::adw::tooltip(
                        strip_button(
                            "workbench-pause",
                            if paused {
                                "Resume the module (F7)"
                            } else {
                                "Pause the module (F7)"
                            },
                            if paused { "Resume" } else { "Pause" },
                            running,
                            p,
                            cx.listener(|this: &mut Workbench, _, _, cx| {
                                this.command(Cmd::TogglePause);
                                cx.notify();
                            }),
                        )
                        .a11y_tooltip(if paused {
                            "Resume the module (F7)"
                        } else {
                            "Pause the module (F7)"
                        }),
                        "workbench-pause",
                        if paused {
                            "Resume the module (F7)"
                        } else {
                            "Pause the module (F7)"
                        },
                    ))
                    .child(crate::ui::adw::tooltip(
                        strip_button(
                            "workbench-step",
                            if paused {
                                "Step 1/60 s (Shift+F7)"
                            } else {
                                "Pause first, then step (Shift+F7)"
                            },
                            "Step",
                            running && paused,
                            p,
                            cx.listener(|this: &mut Workbench, _, _, cx| {
                                if this.view().session.paused {
                                    this.command(Cmd::Step);
                                }
                                cx.notify();
                            }),
                        )
                        .a11y_tooltip(if paused {
                            "Step 1/60 s (Shift+F7)"
                        } else {
                            "Pause first, then step (Shift+F7)"
                        }),
                        "workbench-step",
                        if paused {
                            "Step 1/60 s (Shift+F7)"
                        } else {
                            "Pause first, then step (Shift+F7)"
                        },
                    ))
                    .child(crate::ui::adw::tooltip(
                        strip_button(
                            "workbench-rebuild",
                            "Rebuild now (F5)",
                            "Rebuild",
                            true,
                            p,
                            cx.listener(|this: &mut Workbench, _, _, cx| {
                                this.build_now();
                                cx.notify();
                            }),
                        )
                        .a11y_tooltip("Rebuild now (F5)"),
                        "workbench-rebuild",
                        "Rebuild now (F5)",
                    ))
                    .child(crate::ui::adw::tooltip(
                        strip_button(
                            "workbench-ask-agent",
                            "Ask an agent about the preview (Shift+F10)",
                            "Ask agent",
                            true,
                            p,
                            cx.listener(|this: &mut Workbench, _, window, cx| {
                                this.ask_about_preview(window, cx);
                                cx.notify();
                            }),
                        )
                        .a11y_tooltip("Ask an agent about the preview (Shift+F10)"),
                        "workbench-ask-agent",
                        "Ask an agent about the preview (Shift+F10)",
                    ))
                    .into_any_element()
            }
        });

        if menu != Some(Menu::Preset) {
            self.custom_size = None;
        }
        let menu_overlay = menu.map(|open_menu| {
            let anchor = self
                .menu_anchor
                .filter(|(m, _)| *m == open_menu)
                .map(|(_, rect)| rect)
                .unwrap_or_else(|| match open_menu {
                    Menu::Actions => [72., 6., 154., 34.],
                    Menu::Apps => [160., 6., 224., 34.],
                    Menu::Preset if single_row => {
                        [(vp_w - 750.).max(8.), 6., (vp_w - 630.).max(120.), 34.]
                    }
                    Menu::Preset => [8., STRIP_H + 6., 124., STRIP_H + 34.],
                    Menu::Scale if single_row => {
                        [(vp_w - 624.).max(8.), 6., (vp_w - 570.).max(64.), 34.]
                    }
                    Menu::Scale => [130., STRIP_H + 6., 186., STRIP_H + 34.],
                    Menu::Import => [(vp_w - 268.).max(8.), 6., (vp_w - 156.).max(120.), 34.],
                    Menu::Zoom => [(vp_w - 150.).max(8.), 6., (vp_w - 84.).max(74.), 34.],
                });
            let elements = match open_menu {
                Menu::Actions => self.render_actions_menu(p, window, cx),
                Menu::Apps => self.render_apps_menu(p, window, cx),
                Menu::Preset => {
                    let (w,h) = self.view().session.module.as_ref().and_then(|m| m.app_size).unwrap_or_else(|| preset.fixed_dims());
                    let mut preset_rows = vec![
                        MenuRow::new("workbench-app-size", format!("App size · {w}×{h}"), move |this,_,_| {
                            this.update_selected_frame(|f| f.preset = Preset::App(w,h).normalized_fixed());
                        }).selected(matches!(preset, Preset::App(..))),
                        MenuRow::new("workbench-live-size",format!("Live height · {w}×169"),move |this,_,_| {
                            this.update_selected_frame(|f| f.preset = Preset::Live(w).normalized_fixed());
                        }).selected(matches!(preset, Preset::Live(_))),
                    ];
                    preset_rows.extend(Preset::FIXED
                        .iter()
                        .enumerate()
                        .map(|(i, &choice)| {
                            MenuRow::new(
                                format!("workbench-preset-{i}"),
                                choice.label(),
                                move |this, _, _| {
                                    this.update_selected_frame(|f| {
                                        f.preset = choice.normalized_fixed()
                                    });
                                },
                            )
                            .selected(choice == preset)
                        })
                        );
                    let input = self.custom_size.get_or_insert_with(|| {
                        let weak = cx.weak_entity();
                        cx.new_entity(|icx| TextInputState::new(icx)
                            .a11y_label("Custom size")
                            .with_text(preset.label())
                            .on_submit(move |text, win, app| {
                                if let Some(wb) = weak.upgrade() {
                                    app.update_entity(&wb, |this,cx| {
                                        if let Some(size) = Preset::custom(text) {
                                            this.update_selected_frame(|f| f.preset = size);
                                            this.menu = None;
                                            this.canvas_focus.focus(win,cx.app_mut());
                                        } else {
                                            this.flash("Enter width × height, each from 1 to 4096.");
                                        }
                                        cx.notify();
                                    });
                                }
                            }))
                    });
                    let field = div().flex().flex_col().p(px(10.)).gap(px(6.))
                        .child(css::line(SMALL,p.ink_dim,"Custom W × H · Enter to apply"))
                        .child(text_input(input).w_full().h(px(32.)).bg(p.ground).text_color(p.ink).caret_color(p.accent));
                    render_menu_with_field(Some(field),
                        "workbench-preset-menu",
                        preset_rows,
                        None,
                        false,
                        p,
                        window,
                        cx,
                    )
                }
                Menu::Scale => {
                    let mut scale_rows = vec![MenuRow::new(
                        "workbench-scale-auto",
                        format!("Auto ({})", scale_label(self.display_scale)),
                        |this, _, _| {
                            this.update_selected_frame(|f| {
                                f.scale_locked = false;
                                f.scale = 1.0;
                            });
                        },
                    )
                    .selected(auto_scale)];
                    for (i, &s) in Preset::SCALES.iter().enumerate() {
                        scale_rows.push(
                            MenuRow::new(
                                format!("workbench-scale-{i}"),
                                scale_label(s),
                                move |this, _, _| {
                                    this.update_selected_frame(|f| {
                                        f.scale_locked = true;
                                        f.scale = s;
                                    });
                                },
                            )
                            .selected(!auto_scale && (s - scale).abs() < 1e-3),
                        );
                    }
                    render_menu(
                        "workbench-scale-menu",
                        scale_rows,
                        None,
                        false,
                        p,
                        window,
                        cx,
                    )
                }
                Menu::Import => projects::render_import_popover(self, window, cx),
                Menu::Zoom => {
                    let zoom_rows = vec![
                        MenuRow::new("workbench-zoom-50", "50%", |this, _, _| {
                            this.zoom_to(0.5);
                        })
                        .selected((self.view_camera().zoom - 0.5).abs() < 0.01),
                        MenuRow::new("workbench-zoom-100", "100%", |this, _, _| {
                            this.zoom_to(1.0);
                        })
                        .selected((self.view_camera().zoom - 1.0).abs() < 0.01)
                        .detail(Some("Key 1".to_owned())),
                        MenuRow::new(
                            "workbench-zoom-fit-selection",
                            "Fit selection",
                            |this, _, _| {
                                this.fit_selection();
                            },
                        )
                        .detail(Some("Key 2".to_owned())),
                        MenuRow::new("workbench-zoom-fit", "Fit all", |this, _, _| {
                            this.fit_all();
                        })
                        .detail(Some("Key 0".to_owned())),
                    ];
                    render_menu("workbench-zoom-menu", zoom_rows, None, true, p, window, cx)
                }
            };
            div()
                .absolute()
                .left(px(anchor[0]))
                .top(px(anchor[1]))
                .w(px((anchor[2] - anchor[0]).max(1.)))
                .h(px((anchor[3] - anchor[1]).max(1.)))
                .children(elements)
        });

        let mut container = div().relative().w_full().h(px(strip_h)).flex_shrink_0();
        if let Some(strip_pane) =
            self.mount(sections::Model::Strip(strip_model.clone()), window, cx)
        {
            container = container.child(strip_pane);
            if let Some(run_el) = run_el {
                let (rx, ry) = self.run_slot.unwrap_or_else(|| {
                    if single_row {
                        ((vp_w - 270. - strip_view::RUN_W).max(8.), 6.)
                    } else {
                        (192., STRIP_H + 6.)
                    }
                });
                container =
                    container.child(div().absolute().left(px(rx)).top(px(ry)).child(run_el));
            }
        } else {
            let emit: protocol::Emit = Rc::new(cx.value_listener(|this, action, win, cx| {
                this.section_action(action, win, cx);
            }));
            container = container.child(
                strip_view::render(&strip_model, p, &emit, run_el, None).when(
                    self.sections.is_some(),
                    |d| {
                        d.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, ev, win, cx| {
                                this.fix_section(protocol::STRIP, ev, win, cx)
                            }),
                        )
                    },
                ),
            );
        }
        container.children(menu_overlay)
    }
}

/// One fixed-height row of the virtualized Apps menu.
fn menu_line(
    id: String,
    label: String,
    selected: bool,
    height: f32,
    p: DeskPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    css::press(id, label.clone(), move |_, win, app| on_click(win, app))
        .a11y_role(AccessibilityRole::MenuItem)
        .a11y_selected(selected)
        .h(px(height))
        .w_full()
        .px(px(10.0))
        .flex()
        .items_center()
        .when(selected, |d| d.bg(p.surface_selected))
        .hover(move |s| s.bg(p.surface_hover))
        .focus(move |s| s.bg(p.surface_hover))
        .child(css::ellipsized(
            LABEL,
            if selected { p.accent } else { p.ink },
            label,
        ))
}

/// A strip control: a bordered label in the accent, dimmed while it has nothing to act on.
fn strip_button(
    id: &'static str,
    name: &'static str,
    label: &'static str,
    enabled: bool,
    p: DeskPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    css::press(id, name, on_click)
        .a11y_disabled(!enabled)
        .flex_shrink_0()
        .h(px(28.0))
        .px(px(10.0))
        .pt(px(4.0))
        .border_1()
        .border_color(p.border_strong)
        .hover(move |s| s.bg(p.surface_hover))
        .focus(move |s| s.border_color(p.accent))
        .child(css::line(
            LABEL,
            if enabled { p.accent } else { p.ink_muted },
            label,
        ))
}

fn scale_label(s: f32) -> String {
    let text = format!("{s:.1}");
    format!("{}×", text.trim_end_matches(".0"))
}

impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(window, cx);
        if let Some(welcome) = &self.welcome {
            return welcome.render(self, p, window, cx);
        }
        self.sync_chat(cx);
        self.sync_app_chat(cx);
        self.apply_sections(window, cx);
        if let Some(input) = self.clear_path_input.take() {
            input.update(cx, |state, _| state.set_text(""));
        }
        // When the window shrinks, keep the focused dock and make room for the canvas.
        if self.tools_open && self.chat.open && chat::single_dock(window) {
            if self.rail_focus.contains_focused(window) {
                self.chat.open = false;
            } else {
                self.tools_open = false;
            }
        }
        let live = self.selected_is_live();
        if let Some(sections) = &mut self.sections {
            if !live {
                sections.hide(protocol::RUN);
            }
            if !self.tools_open {
                sections.hide(protocol::TOOLS);
            }
            if !self.chat.open {
                sections.hide(protocol::CHAT);
            }
            if self.chat.previewing() {
                sections.hide(protocol::CANVAS);
                sections.hide(protocol::SELECTION);
            }
        }
        if self.display_scale != window.scale_factor() {
            self.display_scale = window.scale_factor();
            // A display move may be the last event before the worker goes idle.
            window.request_animation_frame();
        }
        self.sync_chat(cx);
        self.maybe_run_initial_fit();
        self.adapt_canvas_to_pane();
        let gallery = self.chat.choosing_design()
            && self.shown_ghost().is_none()
            && (self.chat.preview_requested || self.visible_frame_refs().is_empty());
        self.chat.gallery.update(gallery, self.canvas_viewport(), window);
        let strip = self.render_strip(window, cx);
        let canvas_el = preview::render(self, window, cx);
        let chat = self.chat.open.then(|| chat::render(self, window, cx));
        let rail = self.tools_open.then(|| rail::render(self, window, cx));
        div()
            .id("workbench")
            .size_full()
            .flex()
            .flex_col()
            .bg(p.ground)
            .text_color(p.ink)
            .track_focus(&self.focus)
            // Capture before the desk's Escape binding consumes the key. A live app
            // with keyboard focus still receives its own Escape events.
            .capture_key_down(
                cx.listener(|this: &mut Workbench, ev: &KeyDownEvent, window, cx| {
                    let escape = ev.keystroke.key == "escape" && ev.keystroke.modifiers.is_empty();
                    if this.preview.gesture.is_layout() {
                        if escape {
                            this.cancel_active_gesture();
                            window.release_pointer_capture();
                            cx.notify();
                        }
                        window.stop_propagation();
                    } else if escape && !ev.is_held {
                        if this.dismiss_overlay() {
                            this.focus_canvas(window, cx);
                        } else if !this.chat.previewing()
                            && (this.canvas_focus.is_focused(window)
                                || this.focus.is_focused(window))
                        {
                            this.clear_canvas_selection();
                        } else {
                            return;
                        }
                        window.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .on_key_down(
                cx.listener(|this: &mut Workbench, ev: &KeyDownEvent, window, cx| {
                    if let Some(k) = preview::reserved(&ev.keystroke) {
                        if k == WbKey::AskAgent && this.selected_discovery_and_target().is_none() {
                            return;
                        }
                        if !ev.is_held {
                            this.run_key(k, window, cx);
                        }
                        window.stop_propagation();
                        return;
                    }
                    // Canvas shortcuts work only while the canvas background itself has focus
                    // (never while a module frame or text entry has focus).
                    let canvas_bg_focused =
                        this.canvas_focus.is_focused(window) || this.focus.is_focused(window);
                    if canvas_bg_focused {
                        if ev.keystroke.key == "space" {
                            this.preview.space_held = true;
                            window.stop_propagation();
                            return;
                        }
                        if let Some(ck) = preview::canvas_shortcut(&ev.keystroke) {
                            if !ev.is_held {
                                this.run_canvas_key(ck, window, cx);
                            } else if let CanvasKey::Nudge { dx, dy } = ck {
                                if this.chat.previewing() {
                                    return;
                                }
                                this.nudge_selection(dx, dy, true);
                                cx.notify();
                            }
                            window.stop_propagation();
                        }
                    }
                }),
            )
            .on_key_up(cx.listener(|this: &mut Workbench, ev: &KeyUpEvent, _, _| {
                if ev.keystroke.key == "space" {
                    this.preview.space_held = false;
                }
            }))
            .on_drop_files(
                cx.listener(|this: &mut Workbench, ev: &DropFilesEvent, _, cx| {
                    for path in &ev.paths {
                        this.add_project(path);
                    }
                    cx.notify();
                }),
            )
            .child(strip)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .children(chat)
                    .child(canvas_el)
                    .children(rail),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::projects::DiscoverySlot;
    use super::*;
    use crate::workbench::host::WorkerExit;
    use gedk::platform::Modifiers;

    fn view_with<'a>(
        session: &'a SessionView,
        build: &'a BuildStatus,
        log: &'a LogRing,
        timing: &'a Timing,
        notice: Option<&'a Notice>,
    ) -> CoreView<'a> {
        CoreView {
            session,
            discovery: None,
            target: None,
            build,
            diagnostics: &[],
            log,
            timing,
            rss: None,
            notice,
        }
    }

    #[test]
    fn the_status_line_shows_flash_notices_including_failures_pause_and_discovery() {
        let mut session = SessionView::default();
        let build = BuildStatus::default();
        let log = LogRing::default();
        let timing = Timing::default();
        let reloaded = Notice::Reloaded {
            secs: 1.84,
            carry: crate::workbench::session::CarryNote::Carried,
        };
        let failed = Notice::BuildFailed {
            errors: 2,
            running: Some(13),
        };
        assert_eq!(
            status_line(
                &view_with(&session, &build, &log, &timing, None),
                None,
                None,
                None
            ),
            None
        );
        assert_eq!(
            status_line(
                &view_with(&session, &build, &log, &timing, Some(&reloaded)),
                None,
                None,
                None,
            ),
            Some((
                "Reloaded in 1.8 s · state carried".to_owned(),
                StatusTone::Calm
            ))
        );
        // Failures go on the strip's status line in one line.
        assert_eq!(
            status_line(
                &view_with(&session, &build, &log, &timing, Some(&failed)),
                None,
                None,
                None,
            ),
            Some((
                "Build failed · 2 errors · still running build 13".to_owned(),
                StatusTone::Error
            ))
        );
        session.paused = true;
        session.clock = 12.4;
        assert_eq!(
            status_line(
                &view_with(&session, &build, &log, &timing, None),
                None,
                None,
                None,
            ),
            Some(("Paused at 12.40 s".to_owned(), StatusTone::Calm))
        );
        assert_eq!(
            status_line(
                &view_with(&session, &build, &log, &timing, None),
                Some(("Could not start nvim.", StatusTone::Warn)),
                None,
                None,
            ),
            Some(("Could not start nvim.".to_owned(), StatusTone::Warn))
        );
        // A success flash keeps its calm tone instead of reading as a warning.
        assert_eq!(
            status_line(
                &view_with(&session, &build, &log, &timing, None),
                Some(("Exported ZIP archive to /tmp/a.zip", StatusTone::Calm)),
                None,
                None,
            ),
            Some((
                "Exported ZIP archive to /tmp/a.zip".to_owned(),
                StatusTone::Calm
            ))
        );
        session.paused = false;
        assert_eq!(
            status_line(
                &view_with(&session, &build, &log, &timing, None),
                None,
                Some("ok-modules"),
                Some(("beta", "error: no Cargo.toml")),
            ),
            Some((
                "Could not read beta: error: no Cargo.toml".to_owned(),
                StatusTone::Error
            ))
        );
        assert_eq!(
            status_line(
                &view_with(&session, &build, &log, &timing, None),
                None,
                Some("ok-modules"),
                None,
            ),
            Some(("Reading ok-modules…".to_owned(), StatusTone::Calm))
        );
    }

    #[test]
    fn failures_are_told_apart_from_progress() {
        assert!(is_failure(&Notice::Stopped {
            exit: WorkerExit::Hung(Duration::from_secs(5))
        }));
        assert!(is_failure(&Notice::ActiveStoppedAgain {
            name: "counter".into()
        }));
        assert!(!is_failure(&Notice::FirstBuild));
        assert!(!is_failure(&Notice::ReloadWaitsForPointer));
    }

    pub(super) fn open(tag: &str) -> (gedk::testing::TestApp<Workbench>, PathBuf) {
        let data = std::env::temp_dir().join(format!("btv-wb-ui-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        (open_in(&data), data)
    }

    /// Opens a Workbench on what an earlier one left in `data`.
    fn open_in(data: &Path) -> gedk::testing::TestApp<Workbench> {
        let mut cfg = WorkbenchConfig::for_desk(data);
        cfg.cargo = data.join("no-cargo");
        cfg.cache_dir = data.join("cache");
        let default_ws = data.join("ok-modules");
        gedk::testing::TestApp::open_window(1100., 700., move |cx| {
            cx.new_entity(move |wcx| {
                let transport: Arc<dyn AgentTransport> =
                    Arc::new(T3CodeTransport::new(PathBuf::from("t3")));
                let mut wb = Workbench::new(
                    WorkbenchDeps {
                        cfg,
                        transport,
                        default_workspace: Some(default_ws),
                    },
                    wcx,
                );
                wb.on_enter(wcx);
                wb
            })
        })
    }

    fn with_project(win: &mut gedk::testing::TestApp<Workbench>, slot: DiscoverySlot) {
        win.update_root(|wb, cx| {
            wb.projects
                .store
                .records
                .push(crate::workbench::project::ProjectRecord {
                    manifest: PathBuf::from("/code/ok-modules/Cargo.toml"),
                    last_target: None,
                    preset: Preset::Small,
                    scale: 1.0,
                });
            wb.projects.slots.push(slot);
            wb.sync_discovered_frames(true);
            wb.sync_open();
            cx.notify();
        });
        win.force_draw();
    }

    #[test]
    fn an_empty_workbench_shows_the_canvas_invitation_and_import_popover() {
        let (mut win, data) = open("empty");
        win.force_draw();
        win.assert_has_text("Choose a panel layout");
        assert!(win.find_by_name("App brief").is_none());
        assert!(win.find_by_name("Studio Heritage").is_none());
        assert!(win.click_by_name("Chat"));
        win.assert_has_text(preview::EMPTY_CANVAS_COPY);
        // The invitation itself offers the way in, not just the strip toggle.
        assert!(win.click_by_name("Open Chat"));
        win.assert_has_text("Choose a panel layout");
        assert!(win.click_by_name("Chat"));
        win.assert_has_text(preview::EMPTY_CANVAS_COPY);
        assert!(win.click_by_name("Chat"));
        win.assert_has_node(AccessibilityRole::Button, "Chat");
        win.assert_has_node(AccessibilityRole::Region, "App conversation");
        assert!(win.find_by_name("Problems").is_none());
        win.assert_has_node(AccessibilityRole::Button, "Actions");
        assert!(win.click_by_name("Actions"));
        assert!(win.find_by_name("Export sandbox ZIP").is_none());
        assert!(win.find_by_name("Launch BEAM/Nerves node").is_none());
        win.press_key("escape", Modifiers::empty());
        assert!(win.click_by_name("Apps"));
        win.assert_has_node(AccessibilityRole::MenuItem, "Import folder");
        assert!(win.click_by_name("Open Chat"));
        win.assert_has_node(AccessibilityRole::Button, "Apps");
        win.assert_has_node(AccessibilityRole::Button, "Import folder");
        win.assert_has_node(AccessibilityRole::Button, "Zoom");
        // No project or target pickers, and no run controls until an app is selected.
        assert!(win.find_by_name("Choose project").is_none());
        assert!(win.find_by_name("Rebuild now (F5)").is_none());

        assert!(win.click_by_name("Tools"));
        win.force_draw();
        win.assert_has_text("Problems from the next build show here.");
        assert!(win.click_by_name("Log"));
        win.force_draw();
        win.assert_has_text("The module's output shows here.");
        assert!(win.click_by_name("Inspect"));
        win.force_draw();
        win.assert_has_text("Not running");
        let narrow = win
            .find_by_name("Workbench canvas")
            .unwrap()
            .bounds
            .size
            .width;
        assert!(win.click_by_name("Tools"));
        win.force_draw();
        assert!(win.find_by_name("Inspect").is_none());
        assert!(
            win.find_by_name("Workbench canvas")
                .unwrap()
                .bounds
                .size
                .width
                > narrow
        );
        assert!(win.click_by_name("Tools"));
        win.force_draw();
        win.assert_has_text("Not running");

        let redraw = win.update_root(|wb, cx| {
            wb.poll(cx);
            wb.poll(cx)
        });
        assert!(!redraw);
        assert_eq!(surface::published_count(), 0);
        let (dismissed, open_dialog) =
            win.update_root(|wb, cx| (wb.dismiss_overlay(), wb.fix_here_open(cx).is_some()));
        assert!(!dismissed && !open_dialog);

        // Imports remain available without offering the archived example collections.
        assert!(win.click_by_name("Import folder"));
        win.force_draw();
        win.assert_has_node(AccessibilityRole::Button, "Add project");
        for label in [
            "Add the gedk examples",
            "Add 50 Studio apps",
            "Browse 1,000 Atlas apps",
            "Browse 10,000 Fieldbook examples",
        ] {
            assert!(win.find_by_name(label).is_none(), "{label}");
        }
        // With no path typed, Add project is disabled and clicking it adds no error.
        assert!(win.click_by_name("Add project"));
        win.force_draw();
        assert!(win.read_root().projects.add_error.is_none());
        // Typing a path enables it, and a missing folder reports the error in place.
        win.update_root(|wb, cx| {
            let input = wb.projects.path_input.clone().unwrap();
            input.update(cx, |s, _| s.set_text("~/definitely-missing-wb-test".to_owned()));
            cx.notify();
        });
        win.force_draw();
        assert!(win.click_by_name("Add project"));
        win.force_draw();
        assert!(win.read_root().projects.add_error.is_some());

        // Escape dismisses the Import popover.
        assert!(win.update_root(|wb, _| wb.dismiss_overlay()));
        win.force_draw();
        assert!(win.find_by_name("Add project").is_none());

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_project_discovery_failure_shows_on_the_status_line_without_starting_core() {
        let (mut win, data) = open("explain");
        let (_tx, rx) = std::sync::mpsc::channel();
        with_project(&mut win, DiscoverySlot::pending(rx));
        win.assert_has_text("Reading ok-modules…");
        win.update_root(|wb, cx| {
            wb.projects.slots[0] = DiscoverySlot::failed("error: could not find `Cargo.toml`");
            cx.notify();
        });
        win.force_draw();
        win.assert_has_text("Could not read ok-modules: error: could not find `Cargo.toml`");
        assert!(win.read_root().core.is_none());
        // The Apps menu offers a retry for the failed project, not just the status line.
        assert!(win.click_by_name("Apps"));
        assert!(win.click_by_name("Retry ok-modules"));
        win.force_draw();
        win.assert_has_text("Reading ok-modules again…");
        assert!(win.read_root().projects.first_failure().is_none());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn scale_labels_drop_a_trailing_zero() {
        assert_eq!(scale_label(1.0), "1×");
        assert_eq!(scale_label(1.5), "1.5×");
        assert_eq!(scale_label(2.0), "2×");
    }

    /// A project at `/code/<name>` whose gedk hosts modules, with one module target.
    fn runnable(name: &str) -> crate::workbench::project::Discovery {
        let root = PathBuf::from("/code").join(name);
        crate::workbench::project::Discovery {
            workspace_root: root.clone(),
            ok_has_host: true,
            targets: vec![crate::workbench::project::Target {
                package: name.to_owned(),
                manifest: root.join("Cargo.toml"),
                lib_name: name.replace('-', "_"),
                tier: crate::workbench::project::Tier::Module,
                ok_dir: Some(PathBuf::from("/ok")),
                ok_has_host: true,
                view: None,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn saved_selection_survives_out_of_order_discovery() {
        let (mut win, data) = open("fieldbook-resume");
        let selected = AppKey::new(data.join("fieldbook/stamp"), "stamp");
        let (_tx, rx) = mpsc::channel();
        win.update_root(|wb, _| wb.canvas.selected = Some(selected.clone()));
        with_project(
            &mut win,
            DiscoverySlot {
                current: None,
                refresh: RefreshState::Pending(rx),
            },
        );
        with_project(&mut win, DiscoverySlot::ready(runnable("ok-modules")));
        assert_eq!(win.read_root().canvas.selected.as_ref(), Some(&selected));
        // A genuinely missing project should still fall back once discovery completes.
        win.update_root(|wb, _| {
            wb.projects.slots[0].refresh = RefreshState::Failed("missing".into());
            wb.sync_discovered_frames(true);
            assert_eq!(wb.canvas.selected.as_ref().unwrap().package, "ok-modules");
            wb.shutdown();
        });
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn fieldbook_opens_only_the_requested_example() {
        let fieldbook_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/fieldbook");
        if !fieldbook_root.is_dir() {
            return;
        }
        let (mut win, data) = open("fieldbook");
        // Exercise the archived browser in isolation without registering a public catalog.
        win.update_root(|wb, _| {
            wb.projects.fieldbook_root = Some(fieldbook_root);
        });
        win.force_draw();
        assert!(win.click_by_name("Import folder"));
        assert!(win.click_by_name("Browse 10,000 Fieldbook examples"));
        assert!(win.click_by_name("Next"));
        assert!(win.click_by_name("Previous"));
        assert!(win.click_by_name("Browse abacus"));
        win.assert_has_node(AccessibilityRole::Button, "Open Print shop / Unpack");
        assert!(win.click_by_name("All families"));
        win.type_text("die cut birch");
        assert!(win.click_by_name("Open Birch / Die cut"));
        let (workspace, package) = win.read_root().pending_select_workspace.clone().unwrap();
        assert_eq!(package.as_deref(), Some("field-emblems-birch-die-cut"));
        assert!(workspace.join("src/app.rs").is_file());
        assert_eq!(workspace.parent().unwrap().read_dir().unwrap().count(), 1);
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn atlas_search_opens_the_matching_package_and_preserves_the_path_field() {
        let (mut win, data) = open("atlas");
        let root = data.join("families");
        let group = root.join("motifs");
        for dir in [&group, &group.join("first"), &group.join("rose-engraver")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("Cargo.toml"), "").unwrap();
        }
        win.update_root(|wb, _| wb.projects.atlas = Some(root));
        win.force_draw();
        assert!(win.click_by_name("Import folder"));
        win.type_text("unfinished path");
        assert!(win.click_by_name("Browse 1,000 Atlas apps"));
        win.assert_has_node(AccessibilityRole::Button, "Open motifs");
        win.type_text("no match");
        win.assert_has_text("No matching examples.");
        assert!(win.click_by_name("Back to import"));
        assert_eq!(
            win.read_root()
                .projects
                .path_input
                .as_ref()
                .unwrap()
                .read(win.app())
                .text(),
            "unfinished path"
        );
        assert!(win.click_by_name("Browse 1,000 Atlas apps"));
        win.type_text("Rose Engraver");
        assert!(win.click_by_name("Open rose engraver"));
        let (workspace, package) = win.read_root().pending_select_workspace.clone().unwrap();
        assert_eq!(workspace, group.canonicalize().unwrap());
        assert_eq!(package.as_deref(), Some("rose-engraver"));
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn studio_import_appends_new_batches_and_preserves_later_edits() {
        let (mut win, data) = open("studio");
        let mut d = runnable("ok-modules");
        let root = d.workspace_root.clone();
        let first = d.targets.pop().unwrap();
        for i in 0..6 {
            let mut target = first.clone();
            target.package = format!("app-{i}");
            target.manifest = root.join(&target.package).join("Cargo.toml");
            d.targets.push(target);
        }
        win.update_root(|wb, _| {
            wb.projects.studio = Some(root.join("Cargo.toml"));
        });
        with_project(&mut win, DiscoverySlot::ready(d.clone()));
        win.update_root(|wb, _| {
            let frames = &wb.canvas.frames;
            assert_eq!(frames.len(), 6);
            assert_eq!(frames[0].y, frames[4].y);
            assert!(frames[4].x > frames[0].x);
            assert_eq!(frames[0].x, frames[5].x);
            assert!(frames[5].y > frames[0].y);

            let moved = frames[0].key();
            let removed = frames[5].key();
            wb.canvas.place_frame_at(&moved, 0., 0., Preset::Small, 1.);
            wb.canvas.remove_from_canvas(&removed);
            let mut next = first.clone();
            next.package = "next".into();
            next.manifest = root.join("next/Cargo.toml");
            d.targets.push(next);
            wb.projects.slots[0] = DiscoverySlot::ready(d);
            wb.sync_discovered_frames(true);
            assert_eq!(wb.canvas.frames.len(), 7);
            assert!(wb.canvas.frames[6].y > wb.canvas.frames[5].canvas_rect().bottom());
            let frame = wb.canvas.frame(&moved).unwrap();
            assert_eq!((frame.x, frame.y, frame.preset), (0., 0., Preset::Small));
            assert!(wb.canvas.is_removed(&removed));
        });
        let _ = std::fs::remove_dir_all(&data);
    }

    fn diag(message: &str) -> Diagnostic {
        Diagnostic {
            level: crate::workbench::cargo_json::Level::Error,
            code: None,
            message: message.to_owned(),
            file: None,
            line: 0,
            column: 0,
            label: None,
            rendered: message.to_owned(),
        }
    }

    #[test]
    fn escape_reaches_the_module_once_the_expanded_problem_is_gone() {
        let (mut win, data) = open("escape");
        let dismissed = win.update_root(|wb, _| {
            wb.rail.tab = RailTab::Problems;
            wb.rail.selected = Some(0);
            wb.rail.expanded = true;
            wb.dismiss_overlay()
        });
        assert!(!dismissed, "Escape must go on to the module");
        let dismissed = win.update_root(|wb, _| {
            wb.rail.tab = RailTab::Log;
            wb.rail.selected = Some(0);
            wb.rail.expanded = true;
            wb.dismiss_overlay()
        });
        assert!(!dismissed);
        assert!(!win.read_root().rail.expanded);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_rail_follows_each_new_build_and_drops_a_stale_selection() {
        let mut rail = rail::RailState::default();
        let mut seen = 0;
        let summary = |gen, ok| BuildSummary {
            gen,
            ok,
            errors: usize::from(!ok),
            warnings: 0,
            ms: 1,
        };
        rail.tab = RailTab::Log;
        let errors = [diag("first"), diag("second")];
        follow_build(&mut rail, &mut seen, Some(&summary(1, false)), &errors);
        assert_eq!(seen, 1);
        assert_eq!(rail.tab, RailTab::Problems);
        assert_eq!((rail.selected, rail.expanded), (Some(0), true));
        rail.selected = Some(1);
        follow_build(&mut rail, &mut seen, Some(&summary(1, false)), &errors);
        assert_eq!(rail.selected, Some(1));
        let warnings = [diag("unused"), diag("dead"), diag("shadowed")];
        follow_build(&mut rail, &mut seen, Some(&summary(2, true)), &warnings);
        assert_eq!((rail.selected, rail.expanded), (None, false));
        follow_build(&mut rail, &mut seen, None, &[]);
        assert_eq!(seen, 2);
    }

    #[test]
    fn a_second_button_joins_the_first_buttons_drag() {
        let (mut win, data) = open("chord");
        with_project(&mut win, DiscoverySlot::ready(runnable("ok-modules")));
        win.force_draw();
        let frame_node = win.find_by_name("ok-modules frame").unwrap();
        // Aim inside the content area (below the 28 px title bar).
        let x = frame_node.bounds.origin.x.0 + frame_node.bounds.size.width.0 * 0.5;
        let y = frame_node.bounds.origin.y.0 + 100.0;
        win.press_mouse_at(x, y);
        assert_eq!(win.read_root().preview.held, 1 << 1);
        win.right_click_at(x, y);
        assert_eq!(
            win.read_root().preview.held,
            1 << 1,
            "the left button is still held"
        );
        win.release_mouse_at(x, y);
        let preview = &win.read_root().preview;
        assert_eq!(
            (preview.held, preview.captured, preview.capture),
            (0, false, None)
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn frames_can_be_selected_removed_from_canvas_and_restored_via_apps_menu() {
        let (mut win, data) = open("frames");
        let mut d = runnable("alpha");
        d.targets.push(crate::workbench::project::Target {
            package: "beta".to_owned(),
            manifest: PathBuf::from("/code/alpha/beta/Cargo.toml"),
            lib_name: "beta".to_owned(),
            tier: crate::workbench::project::Tier::Module,
            ok_dir: Some(PathBuf::from("/ok")),
            ok_has_host: true,
            view: None,
        });
        with_project(&mut win, DiscoverySlot::ready(d));
        win.force_draw();
        win.assert_has_node(AccessibilityRole::Region, "alpha frame");
        win.assert_has_node(AccessibilityRole::Region, "beta frame");
        win.assert_has_text("held");
        win.assert_has_text("Click to run.");
        assert_eq!(
            win.read_root()
                .canvas
                .selected
                .as_ref()
                .map(|k| k.package.as_str()),
            Some("alpha")
        );

        // First click on unselected beta selects it without forwarding a press to the module.
        let beta = win.find_by_name("beta frame").unwrap();
        let bx = beta.bounds.origin.x.0 + 40.0;
        let by = beta.bounds.origin.y.0 + 100.0;
        win.click_at(bx, by);
        win.force_draw();
        assert_eq!(
            win.read_root()
                .canvas
                .selected
                .as_ref()
                .map(|k| k.package.as_str()),
            Some("beta")
        );

        // Custom dimensions and a fixed override both update the selected frame.
        assert!(win.click_by_name("Choose preview size"));
        assert!(win.click_by_name("Custom size"));
        win.press_key("a",Modifiers::CTRL);
        win.type_text("721x314");
        win.press_key("enter",Modifiers::empty());
        assert_eq!(win.read_root().canvas.frame(&AppKey::new("/code/alpha","beta")).unwrap().preset, Preset::Custom(721,314));
        assert!(win.click_by_name("Choose preview size"));
        win.force_draw();
        assert!(win.find_by_name("Fit").is_none());
        win.assert_has_node(AccessibilityRole::MenuItem, "480×280");
        win.assert_has_node(AccessibilityRole::MenuItem, "800×600");
        assert!(win.click_by_name("800×600"));
        win.force_draw();
        assert_eq!(
            win.read_root()
                .canvas
                .frame(&AppKey::new("/code/alpha", "beta"))
                .unwrap()
                .preset,
            Preset::Medium
        );

        // Remove beta from canvas; it disappears from canvas and appears under "Off the canvas".
        win.update_root(|wb, cx| {
            wb.remove_frame_from_canvas(&AppKey::new("/code/alpha", "beta"));
            cx.notify();
        });
        win.force_draw();
        assert!(win.find_by_name("beta frame").is_none());
        assert!(win.click_by_name("Apps"));
        win.force_draw();
        win.assert_has_text("Off the canvas");
        assert!(win.click_by_name("beta"));
        win.force_draw();
        win.assert_has_node(AccessibilityRole::Region, "beta frame");

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn release_target_survives_redraws_during_pointer_clicks() {
        let (mut win, data) = open("chat-target");
        win.window_mut().set_viewport_size(Size::new(px(1896.), px(1030.)), 1.);
        win.force_draw();
        for name in ["Desktop app", "Audio plugin"] {
            assert!(win.click_by_name("Panel layout"));
            let (x, y) = win.find_by_name(name).unwrap().center();
            // Native windows can redraw between mouse-down and mouse-up.
            win.press_mouse_at(x, y);
            win.force_draw();
            let focused = win.focused_node().unwrap();
            assert_eq!(focused.name.as_deref(), Some("Panel layout"));
            assert_eq!(focused.expanded, Some(true));
            win.release_mouse_at(x, y);
            let picker = win.find_by_name("Panel layout").unwrap();
            assert_eq!(picker.expanded, Some(false));
            assert_eq!(picker.value.as_deref(), Some(name));
            assert!(!win.find_by_name("Choose design").unwrap().disabled);
        }
        assert!(win.click_by_name("Choose design"));
        win.assert_has_text("Audio plugin");
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn preview_tracks_display_density_until_a_scale_is_chosen() {
        let (mut win, data) = open("auto-scale");
        let size = Size::new(px(898.), px(620.));
        win.window_mut().set_viewport_size(size, 2.);
        win.force_draw();
        with_project(&mut win, DiscoverySlot::ready(runnable("alpha")));
        assert_eq!(win.read_root().open_viewport(), Some((960, 560, 2.)));
        assert!(win.click_by_name("Choose preview scale"));
        assert!(win.click_by_name("1×"));
        assert_eq!(win.read_root().open_viewport(), Some((480, 280, 1.)));
        let saved = CanvasStore::load(&data.join("workbench"));
        assert_eq!(saved.frames[0].preview_scale(2.), 1.);
        assert!(win.click_by_name("Choose preview scale"));
        assert!(win.click_by_name("Auto (2×)"));
        assert_eq!(win.read_root().open_viewport(), Some((960, 560, 2.)));
        win.window_mut().set_viewport_size(size, 1.);
        win.force_draw();
        assert_eq!(win.read_root().open_viewport(), Some((480, 280, 1.)));
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn selected_frame_and_controls_stay_visible_across_dock_and_window_changes() {
        let (mut win, data) = open("responsive-strip");
        win.window_mut()
            .set_viewport_size(Size::new(px(1280.), px(700.)), 2.);
        win.force_draw();
        with_project(&mut win, DiscoverySlot::ready(runnable("alpha")));
        assert!(win.click_by_name("Tools"));
        for width in [1280., 1040., 1039., 898., 704., 668., 1100., 1280.] {
            win.window_mut()
                .set_viewport_size(Size::new(px(width), px(520.)), 2.);
            win.force_draw();
            win.force_draw();
            let pane = win.find_by_name("Workbench canvas").unwrap().bounds;
            for name in [
                "Chat",
                "Actions",
                "Apps",
                "Choose preview size",
                "Choose preview scale",
                "Pause the module (F7)",
                // The app runs unpaused here, so Step explains that Pause comes first.
                "Pause first, then step (Shift+F7)",
                "Rebuild now (F5)",
                "Ask an agent about the preview (Shift+F10)",
                "Import folder",
                "Zoom",
                "Tools",
            ] {
                let b = win.find_by_name(name).unwrap().bounds;
                assert!(
                    b.origin.x.0 >= 0.
                        && b.origin.x.0 + b.size.width.0 <= width
                        && b.origin.y.0 + b.size.height.0 <= pane.origin.y.0,
                    "{name} at {width}: {b:?}"
                );
            }
            let frame = win.find_by_name("alpha frame").unwrap().bounds;
            assert!(
                frame.origin.x >= pane.origin.x
                    && frame.origin.y >= pane.origin.y
                    && frame.origin.x + frame.size.width <= pane.origin.x + pane.size.width
                    && frame.origin.y + frame.size.height <= pane.origin.y + pane.size.height,
                "at {width}: {frame:?} outside {pane:?}"
            );
        }
        assert_eq!(win.read_root().canvas.camera.zoom, 1.);
        win.window_mut()
            .set_viewport_size(Size::new(px(668.), px(200.)), 2.);
        win.force_draw();
        win.force_draw();
        let pane = win.find_by_name("Workbench canvas").unwrap().bounds;
        let frame = win.find_by_name("alpha frame").unwrap().bounds;
        assert!(frame.origin.y >= pane.origin.y);
        assert!(frame.origin.y + frame.size.height <= pane.origin.y + pane.size.height);
        win.update_root(|wb, _| wb.zoom_to(0.5));
        win.window_mut()
            .set_viewport_size(Size::new(px(1280.), px(700.)), 2.);
        win.force_draw();
        win.force_draw();
        assert_eq!(win.read_root().canvas.camera.zoom, 0.5);
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn gallery_clicks_pan_zoom_and_retarget_without_moving_the_project() {
        let (mut win, data) = open("gallery");
        let project = win.read_root().canvas.camera;
        for name in ["Panel layout", "Audio plugin", "Choose design"] {
            assert!(win.click_by_name(name), "{name}");
        }
        win.assert_has_node(AccessibilityRole::Region, "Design gallery");
        let audio = Some(protocol::ChatRelease::AudioPlugin { live_height: false });
        for design in chat_view::designs(audio) {
            for sample in chat_view::SAMPLES {
                let label = format!("{} · {sample}", design.name);
                win.assert_has_node(AccessibilityRole::Region, &label);
            }
        }
        let overview = win.read_root().view_camera();
        assert!(win.click_by_name("Studio Digital · Voicing"));
        assert_eq!(win.find_by_name("Studio Digital").unwrap().selected, Some(true));
        assert_eq!(win.find_by_name("Voicing").unwrap().selected, Some(true));
        win.window_mut().advance_animation_clock(Duration::from_millis(180));
        win.force_draw();
        let mid = win.read_root().view_camera();
        assert!(mid.zoom > overview.zoom && mid.zoom < 1.);
        assert!(win.click_by_name("Studio Heritage"));
        assert_eq!(win.read_root().view_camera(), mid);
        win.window_mut().advance_animation_clock(Duration::from_millis(100));
        win.force_draw();
        let before = win.read_root().view_camera();
        let (x, y) = win.find_by_name("Workbench canvas").unwrap().center();
        win.press_mouse_at(x, y);
        win.move_mouse(x + 68., y + 39.);
        win.release_mouse_at(x + 68., y + 39.);
        win.window_mut().advance_animation_clock(Duration::from_secs(1));
        win.force_draw();
        let dragged = win.read_root().view_camera();
        assert!((dragged.pan_x - before.pan_x - 68.).abs() < 0.1);
        assert!((dragged.pan_y - before.pan_y - 39.).abs() < 0.1);
        assert_eq!(win.read_root().chat.design_id(), "studio-heritage-v1");
        win.scroll_at(x, y, 0., -1.);
        assert!(win.read_root().view_camera().pan_y < dragged.pan_y);
        win.press_key("1", Modifiers::empty());
        assert_eq!(win.read_root().view_camera().zoom, 1.);
        win.press_key("0", Modifiers::empty());
        assert_eq!(win.read_root().view_camera(), overview);
        win.set_accessibility_preferences(gedk::platform::AccessibilityPreferences {
            reduce_motion: Some(true),
            ..Default::default()
        });
        assert!(win.click_by_name("West Coast Modular"));
        let board = win.find_by_name("West Coast Modular · Voicing").unwrap();
        assert!((board.center().0 - x).abs() <= 1.);
        assert!((board.center().1 - y).abs() <= 1.);
        assert!(win.click_by_name("Write brief"));
        assert!(win.find_by_name("Design gallery").is_none());
        assert_eq!(win.read_root().view_camera(), project);
        assert!(win.read_root().canvas.frames.is_empty());
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn audio_gallery_wraps_and_resets_an_audio_only_choice_on_desktop() {
        let (mut win, data) = open("audio-gallery");
        for name in ["Panel layout", "Audio plugin", "Choose design", "Studio Heritage"] {
            assert!(win.click_by_name(name), "{name}");
        }
        win.press_key("up", Modifiers::empty());
        assert_eq!(win.read_root().chat.design_id(), "flight-deck-v1");
        assert_eq!(win.find_by_name("Flight Deck").unwrap().selected, Some(true));
        assert!(win.click_by_name("Flight Deck"));
        assert!(win.click_by_name("Calltime"));
        assert!(win.click_by_name("Write brief"));
        win.assert_has_text("Flight Deck");
        win.assert_has_node(AccessibilityRole::Region, "Flight Deck · Calltime");
        assert!(win.click_by_name("Change design"));
        assert!(win.click_by_name("Flight Deck"));
        win.press_key("down", Modifiers::empty());
        assert_eq!(win.read_root().chat.design_id(), "studio-heritage-v1");
        win.press_key("up", Modifiers::empty());
        for name in ["Change layout", "Panel layout", "Desktop app", "Choose design"] {
            assert!(win.click_by_name(name), "{name}");
        }
        assert_eq!(win.read_root().chat.design_id(), "plex-mainframe-v1");
        assert!(win.find_by_name("Flight Deck").is_none());
        assert!(win.find_by_name("Studio Heritage").is_none());
        assert!(win.find_by_name("Flight Deck · Calltime").is_none());
        assert_eq!(win.find_by_name("Calltime").unwrap().selected, Some(true));
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn desktop_apps_choose_a_platform_and_one_of_the_desktop_systems() {
        use crate::workbench::canvas::DesktopPlatform;
        let (mut win, data) = open("desktop-gallery");
        for name in ["Panel layout", "Desktop app", "macOS", "Choose design"] {
            assert!(win.click_by_name(name), "{name}");
        }
        assert_eq!(
            win.read_root().chat.release,
            Some(canvas::ReleaseTarget::DesktopApp { platform: DesktopPlatform::MacOs })
        );
        let desktop = chat_view::designs(Some(protocol::ChatRelease::DesktopApp {
            platform: protocol::DesktopPlatform::MacOs,
        }));
        assert_eq!(desktop.len(), 10);
        for design in desktop {
            assert!(!design.after.is_empty());
            for sample in chat_view::SAMPLES {
                win.assert_has_node(AccessibilityRole::Region, &format!("{} · {sample}", design.name));
            }
        }
        assert!(win.find_by_name("Studio Heritage").is_none());
        assert_eq!(win.read_root().chat.design_id(), "plex-mainframe-v1");
        win.press_key("up", Modifiers::empty());
        assert_eq!(win.read_root().chat.design_id(), "paper-block-v1");
        assert!(win.click_by_name("Terminal Amber"));
        // The window style switches in place and keeps the chosen system.
        assert!(win.click_by_name("Windows"));
        assert_eq!(win.read_root().chat.design_id(), "terminal-amber-v1");
        assert_eq!(
            win.read_root().chat.release,
            Some(canvas::ReleaseTarget::DesktopApp { platform: DesktopPlatform::Windows })
        );
        win.assert_has_node(AccessibilityRole::Region, "Terminal Amber · Spool");
        assert!(win.click_by_name("Write brief"));
        win.assert_has_text("Desktop app · Windows");
        win.assert_has_text("Terminal Amber");
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn gallery_opens_only_the_matching_installed_instrument() {
        let (mut win, data) = open("gallery-live-instrument");
        let name = "broadcast-desk-spool";
        with_project(&mut win, DiscoverySlot::ready(runnable(name)));
        win.assert_has_text("App chat");
        assert!(win.click_by_name("New app"));
        for action in ["Panel layout", "Audio plugin", "Choose design", "Broadcast Desk"] {
            assert!(win.click_by_name(action), "{action}");
        }
        assert!(win.find_by_name("Open Spool").is_none());
        win.update_root(|wb, cx| {
            let frame = wb.canvas.frames.iter_mut().find(|f| f.package == name).unwrap();
            frame.design_system = Some(wb.chat.design_id().to_owned());
            frame.release_target = wb.chat.release;
            cx.notify();
        });
        assert!(win.click_by_name("Voicing"));
        assert!(win.find_by_name("Open Spool").is_none());
        assert!(win.find_by_name("Open Voicing").is_none());
        assert!(win.click_by_name("Spool"));
        assert!(win.click_by_name("Open Spool"));
        assert!(!win.read_root().chat.previewing());
        assert_eq!(win.read_root().canvas.selected.as_ref().unwrap().package, name);
        assert!(win.find_by_name("broadcast-desk-spool frame").is_some());
        assert!(win.click_by_name("Show preview"));
        assert_eq!(win.read_root().chat.design_id(), "broadcast-desk-v1");
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn cycling_designs_over_apps_preserves_the_project_and_camera() {
        let (mut win, data) = open("gallery-occupied");
        with_project(&mut win, DiscoverySlot::ready(runnable("alpha")));
        assert!(win.find_by_name("alpha frame").is_some());
        let camera = win.read_root().canvas.camera;
        let frames = win.read_root().canvas.frames.clone();
        assert!(win.click_by_name("New app"));
        for name in ["Panel layout", "Audio plugin", "Choose design", "Voicing", "Japanese Industrial"] {
            assert!(win.click_by_name(name), "{name}");
        }
        win.assert_has_node(AccessibilityRole::Region, "Design gallery");
        assert!(win.find_by_name("Canvas options").is_none());
        assert!(win.find_by_name("alpha frame").is_none());
        win.press_key("down", Modifiers::empty());
        assert_eq!(win.read_root().chat.design_id(), "studio-digital-v1");
        win.press_key("up", Modifiers::empty());
        assert_eq!(win.read_root().chat.design_id(), "japanese-industrial-v1");
        assert_eq!(win.find_by_name("Voicing").unwrap().selected, Some(true));
        assert!(win.click_by_name("Show apps"));
        assert!(win.find_by_name("alpha frame").is_some());
        assert!(win.find_by_name("Design gallery").is_none());
        assert!(win.click_by_name("Show preview"));
        win.assert_has_node(AccessibilityRole::Region, "Design gallery");
        assert!(win.click_by_name("Write brief"));
        win.assert_has_node(AccessibilityRole::Region, "Style reference");
        assert!(win.update_root(|wb, _| wb.dismiss_overlay()));
        win.force_draw();
        assert!(win.find_by_name("alpha frame").is_some());
        assert_eq!(win.read_root().canvas.camera, camera);
        assert_eq!(win.read_root().canvas.frames, frames);
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn narrow_workbench_keeps_the_canvas_and_draft_when_switching_docks() {
        let (mut win, data) = open("narrow-chat");
        win.force_draw();
        for name in [
            "Panel layout",
            "Desktop app",
            "Choose design",
            "Graphite Pro",
            "Write brief",
        ] {
            assert!(win.click_by_name(name), "{name}");
        }
        for label in [
            "Start with an example",
            "Tape echo",
            "Chord explorer",
            "Rehearsal player",
        ] {
            assert!(win.find_by_name(label).is_none(), "{label}");
        }
        assert!(win.find_by_name("Review").unwrap().disabled);
        win.type_text("Build a tape echo for guitarists");
        assert!(win.click_by_name("Tools"));
        win.window_mut()
            .set_viewport_size(Size::new(px(850.), px(600.)), 1.);
        win.force_draw();
        assert!(!(win.read_root().tools_open && win.read_root().chat.open));
        if !win.read_root().tools_open {
            assert!(win.click_by_name("Tools"));
        }
        win.assert_has_node(AccessibilityRole::Region, "Build details");
        assert!(win.find_by_name("App conversation").is_none());
        assert!(win.click_by_name("Chat"));
        assert!(win.find_by_name("Build details").is_none());
        assert!(win.click_by_name("Review"));
        win.assert_has_text("Desktop app");
        assert!(win
            .find_by_name_contains("tape echo for guitarists")
            .is_some());
        win.assert_has_node(AccessibilityRole::Region, "Style reference");
        let canvas = win.find_by_name("Workbench canvas").unwrap();
        let sample = win.find_by_name("Style reference").unwrap();
        assert!(sample.bounds.size.width <= canvas.bounds.size.width);
        win.press_key("f8", Modifiers::empty());
        win.assert_has_node(AccessibilityRole::Region, "Build details");
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[derive(Default)]
    struct ChatTransport(Mutex<Vec<String>>);

    impl AgentTransport for ChatTransport {
        fn name(&self) -> &str {
            "Test agent"
        }

        fn start_thread(
            &self,
            req: &gedk::fix_here::AgentStartRequest,
        ) -> Result<gedk::fix_here::AgentStartResponse, String> {
            self.0.lock().unwrap().push(req.message.clone());
            Ok(gedk::fix_here::AgentStartResponse {
                thread_id: "local-chat".into(),
                link: None,
                initial_reply: Some("Ready to refine.".into()),
                status: Some("completed".into()),
            })
        }

        fn send_message(&self, thread: &str, message: &str) -> Result<Option<String>, String> {
            assert_eq!(thread, "local-chat");
            self.0.lock().unwrap().push(message.into());
            Ok(None)
        }

        fn poll_thread(&self, id: &str) -> Result<gedk::fix_here::AgentThreadSnapshot, String> {
            Ok(gedk::fix_here::AgentThreadSnapshot {
                thread_id: id.into(),
                status: "completed".into(),
                messages: vec![FixHereMessage::agent("Ready to refine.")],
                run_count: 1,
                ..Default::default()
            })
        }
    }

    #[test]
    fn native_chat_dispatches_only_on_build_and_keeps_followups_in_the_thread() {
        let (mut win, data) = open("chat-send");
        let ws = data.join("ok-modules");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(
            ws.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = []\n",
        )
        .unwrap();
        let transport = Arc::new(ChatTransport::default());
        win.update_root(|wb, _| wb.agents.transport = transport.clone());
        win.force_draw();
        assert!(win.click_by_name("Chat"));
        assert!(win.find_by_name("App conversation").is_none());
        win.press_key("n", Modifiers::empty());
        assert!(win.find_by_name("App brief").is_none());
        assert!(win.find_by_name("Choose design").unwrap().disabled);
        assert!(win.click_by_name("Panel layout"));
        assert!(win.click_by_name("Audio plugin"));
        assert!(win.find_by_name("Standard").is_none());
        assert_eq!(win.find_by_name("Live height").unwrap().checked, Some(false));
        assert!(!win.find_by_name("Choose design").unwrap().disabled);
        assert!(win.click_by_name("Live height"));
        assert_eq!(win.find_by_name("Live height").unwrap().checked, Some(true));
        assert!(win.click_by_name("Choose design"));
        assert!(win.click_by_name("Japanese Industrial"));
        win.assert_has_text("Design system");
        assert!(win.click_by_name("Write brief"));
        assert!(win.find_by_name("New app").is_none());
        win.type_text("Build a chord explorer");
        win.press_key("enter", Modifiers::CTRL);
        win.assert_has_text("Build a chord explorer");
        win.assert_has_text("Review brief");
        assert!(win.find_by_name("New app").is_none());
        win.assert_has_text("Audio plugin · Live height");
        assert!(win.click_by_name("Edit brief"));
        assert!(win.click_by_name("Change design"));
        assert!(win.click_by_name("Change layout"));
        assert!(win.find_by_name("Standard").is_none());
        assert_eq!(win.find_by_name("Live height").unwrap().checked, Some(true));
        assert!(win.click_by_name("Choose design"));
        assert!(win.click_by_name("Write brief"));
        assert!(win.click_by_name("Review"));
        win.assert_has_text("Build a chord explorer");
        assert!(transport.0.lock().unwrap().is_empty());
        assert!(win.click_by_name("Build app"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while win.find_by_name_contains("Ready to refine.").is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            win.draw();
        }
        win.assert_has_text("Ready to refine.");
        let initial = transport.0.lock().unwrap()[0].clone();
        assert!(initial.contains("Build a chord explorer"));
        assert!(initial.contains("Japanese Industrial"));
        assert!(initial.contains("Audio plugin · Live height"));
        assert!(initial.contains("169 logical pixels"));
        assert!(!initial.contains("Standard floating editor"));
        assert!(!initial.contains("800 × 500"));
        assert!(initial.contains("Stack rail"));
        assert!(win.update_root(|wb, cx| wb.fix_here_open(cx).is_none()));
        win.type_text("Add a fifth voice");
        assert!(win.click_by_name("Send"));
        while transport.0.lock().unwrap().len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            win.draw();
        }
        assert_eq!(&transport.0.lock().unwrap()[1..], &["Add a fifth voice"]);
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    /// Records what is sent, and shows the messages and status a test gives it.
    #[derive(Default)]
    struct ScopedTransport {
        sent: Mutex<Vec<String>>,
        thread: Mutex<gedk::fix_here::AgentThreadSnapshot>,
        /// Questions put with the agent's own tool, and the labels that answered them.
        asks: Mutex<Vec<gedk::fix_here::AgentPendingRequest>>,
        answers: Mutex<Vec<String>>,
    }

    impl ScopedTransport {
        fn reply(&self, status: &str, text: &str) {
            let mut t = self.thread.lock().unwrap();
            t.status = status.into();
            t.messages.push(FixHereMessage::agent(text));
        }

        fn hear(&self, text: &str) {
            self.sent.lock().unwrap().push(text.to_owned());
            let mut t = self.thread.lock().unwrap();
            t.status = "running".into();
            t.run_count += 1;
            t.messages.push(FixHereMessage::new(
                gedk::fix_here::FixHereMessageRole::User,
                text,
            ));
        }
    }

    impl AgentTransport for ScopedTransport {
        fn name(&self) -> &str { "Test agent" }

        fn capabilities(&self) -> gedk::fix_here::AgentCapabilities {
            gedk::fix_here::AgentCapabilities { questions: true, full_transcript: true, ..Default::default() }
        }

        fn pending_requests(&self, _thread: &str) -> Result<Vec<gedk::fix_here::AgentPendingRequest>, String> {
            Ok(self.asks.lock().unwrap().clone())
        }

        fn answer_request(&self, _thread: &str, request: &str, answers: &[(String, Vec<String>)]) -> Result<(), String> {
            self.asks.lock().unwrap().retain(|r| r.request_id != request);
            self.answers.lock().unwrap().extend(answers.iter().flat_map(|(_, picks)| picks.clone()));
            let mut t = self.thread.lock().unwrap();
            (t.pending_request_count, t.waiting_for_input) = (0, false);
            Ok(())
        }

        fn start_thread(&self, req: &gedk::fix_here::AgentStartRequest) -> Result<gedk::fix_here::AgentStartResponse, String> {
            self.hear(&req.message);
            Ok(gedk::fix_here::AgentStartResponse {
                thread_id: "views-thread".into(),
                status: Some("running".into()),
                ..Default::default()
            })
        }

        fn send_message(&self, thread: &str, message: &str) -> Result<Option<String>, String> {
            assert_eq!(thread, "views-thread");
            self.hear(message);
            Ok(None)
        }

        fn poll_thread(&self, id: &str) -> Result<gedk::fix_here::AgentThreadSnapshot, String> {
            let mut t = self.thread.lock().unwrap().clone();
            t.thread_id = id.into();
            Ok(t)
        }
    }

    /// An app of three views under `ws`, of which the first `built` run.
    fn three_views(ws: &Path, built: usize) -> crate::workbench::project::Discovery {
        app_of(ws, 3, built)
    }

    fn app_of(ws: &Path, count: usize, built: usize) -> crate::workbench::project::Discovery {
        use crate::workbench::project::{AppPlan, Discovery, Target, Tier, ViewLink, ViewSpec};
        let dir = ws.join("rehearsal");
        let views: Vec<ViewSpec> = [("setlist", "Setlist"), ("rehearse", "Rehearse"), ("parts", "Parts")]
            .iter()
            .take(count)
            .enumerate()
            .map(|(i, (id, title))| ViewSpec {
                id: (*id).into(),
                title: (*title).into(),
                purpose: format!("What {title} is for"),
                when: "While playing".into(),
                opens: vec![ViewLink { view: "rehearse".into(), label: "Play".into() }]
                    .into_iter()
                    .filter(|_| *id == "setlist")
                    .collect(),
                panel: (i < built).then(|| format!("crate::views::{id}::{title}")),
                ..Default::default()
            })
            .collect();
        Discovery {
            workspace_root: ws.to_owned(),
            ok_has_host: true,
            targets: views
                .iter()
                .filter_map(|v| {
                    Some(Target {
                        package: "rehearsal".into(),
                        manifest: dir.join("Cargo.toml"),
                        lib_name: "rehearsal".into(),
                        tier: Tier::View { panel: v.panel.clone()? },
                        ok_dir: Some("/ok".into()),
                        ok_has_host: true,
                        view: Some(v.id.clone()),
                    })
                })
                .collect(),
            apps: vec![AppPlan {
                package: "rehearsal".into(),
                manifest: dir.join("Cargo.toml"),
                title: "Rehearsal player".into(),
                views,
            }],
            ..Default::default()
        }
    }

    /// Puts what discovery found in `ws` in place of what was there, as a refresh does.
    fn discovered(win: &mut gedk::testing::TestApp<Workbench>, d: crate::workbench::project::Discovery) {
        win.update_root(|wb, cx| {
            let i = wb.projects.project_index_for_workspace(&d.workspace_root).expect("known project");
            wb.projects.slots[i] = DiscoverySlot::ready(d);
            wb.sync_discovered_frames(true);
            wb.sync_open();
            cx.notify();
        });
        win.force_draw();
    }

    #[track_caller]
    fn wait(win: &mut gedk::testing::TestApp<Workbench>, what: &str, done: impl Fn(&gedk::testing::TestApp<Workbench>) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(win) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
            win.draw();
        }
    }

    #[test]
    fn a_new_app_gets_its_own_canvas_and_selecting_a_view_aims_the_chat() {
        let (mut win, data) = open("app-views");
        let ws = data.join("ok-modules");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("Cargo.toml"), "[workspace]\nresolver = \"2\"\nmembers = []\n").unwrap();
        let transport = Arc::new(ScopedTransport::default());
        win.update_root(|wb, _| wb.agents.transport = transport.clone());
        with_project(&mut win, DiscoverySlot::ready(runnable("alpha")));
        win.assert_has_node(AccessibilityRole::Region, "alpha frame");

        // Building opens an empty canvas; the app that was there stays on the shared one.
        for label in ["New app", "Panel layout", "Desktop app", "Choose design", "Write brief"] {
            assert!(win.click_by_name(label), "{label}");
            win.force_draw();
        }
        win.type_text("Build a rehearsal player");
        for label in ["Review", "Build app"] {
            assert!(win.click_by_name(label), "{label}");
            win.force_draw();
        }
        assert!(win.read_root().canvas.current_app().is_some());
        assert!(win.find_by_name("alpha frame").is_none());
        win.assert_has_text("Untitled app");
        wait(&mut win, "the brief", |_| !transport.sent.lock().unwrap().is_empty());
        assert!(!transport.sent.lock().unwrap()[0].contains("[Editing"), "a brief has no scope");

        // The plan replaces the placeholder with every view before any is built.
        let ws = ws.canonicalize().unwrap();
        discovered(&mut win, three_views(&ws, 0));
        assert!(win.read_root().ghost.is_none());
        for view in ["Setlist", "Rehearse", "Parts"] {
            win.assert_has_node(AccessibilityRole::Region, format!("{view} view, planned").as_str());
        }
        win.assert_has_text("What Rehearse is for");
        let place = |win: &gedk::testing::TestApp<Workbench>, view: &str| {
            let f = win.read_root().canvas.frame(&AppKey::of_view(&ws, "rehearsal", view)).unwrap();
            (f.x, f.y)
        };
        let planned = place(&win, "rehearse");
        discovered(&mut win, three_views(&ws, 3));
        assert_eq!(place(&win, "rehearse"), planned, "a view is built where it was planned");
        let id = win.read_root().canvas.current_app().unwrap().id.clone();
        assert_eq!(win.read_root().canvas.apps.len(), 1);
        assert_eq!(win.read_root().canvas.selected, None, "a finished app is not one view");
        win.assert_has_node(AccessibilityRole::Region, "Editing the whole app");
        win.assert_has_node(AccessibilityRole::Button, "Change app");
        assert!(win.find_by_name("Pause the module (F7)").is_none());
        transport.reply("completed", "Three views are on the canvas.");
        wait(&mut win, "the reply", |w| w.find_by_name_contains("Three views are").is_some());

        // Clicking a view says so in the chat, and in what is sent.
        assert!(win.click_by_name("Rehearse view"));
        win.force_draw();
        let rehearse = AppKey::of_view(&ws, "rehearsal", "rehearse");
        assert_eq!(win.read_root().canvas.selected, Some(rehearse.clone()));
        win.assert_has_node(AccessibilityRole::Region, "Editing Rehearse");
        win.assert_has_text("Setlist and Parts won’t change.");
        assert!(win.find_by_name("Describe a change to Rehearse").is_some());
        discovered(&mut win, three_views(&ws, 3));
        assert_eq!(win.read_root().canvas.selected, Some(rehearse), "a refresh keeps it");
        assert!(win.click_by_name("Describe a change to Rehearse"));
        win.type_text("Make the section larger");
        assert!(win.click_by_name("Change Rehearse"));
        wait(&mut win, "the scoped message", |_| transport.sent.lock().unwrap().len() == 2);
        let sent = transport.sent.lock().unwrap()[1].clone();
        assert!(sent.starts_with("[Editing view rehearse: Rehearse]\n"), "{sent}");
        assert!(sent.ends_with("\n\nMake the section larger"), "{sent}");
        win.assert_has_text("Make the section larger");
        assert!(win.find_by_name_contains("[Editing view").is_none(), "the tag stands for it");

        // An unmoved click on the empty canvas, or the bar's button, lets go of the view.
        let canvas = win.find_by_name("Workbench canvas").unwrap().bounds;
        win.click_at(canvas.origin.x.0 + 6.0, canvas.origin.y.0 + 6.0);
        win.force_draw();
        assert_eq!(win.read_root().canvas.selected, None);
        win.assert_has_node(AccessibilityRole::Region, "Editing the whole app");
        discovered(&mut win, three_views(&ws, 3));
        assert_eq!(win.read_root().canvas.selected, None, "a refresh selects nothing");
        assert!(win.click_by_name("Setlist view"));
        win.force_draw();
        assert!(win.click_by_name("Edit the whole app instead"));
        win.force_draw();
        assert_eq!(win.read_root().canvas.selected, None);

        // The keyboard sends the same scope as the button.
        assert!(win.click_by_name("Setlist view"));
        win.force_draw();
        assert!(win.click_by_name("Describe a change to Setlist"));
        win.type_text("Use a warmer accent");
        win.press_key("enter", Modifiers::CTRL);
        // It waits for the busy agent, and keeps its scope whatever is selected meanwhile.
        assert!(win.click_by_name("Edit the whole app instead"));
        win.force_draw();
        assert_eq!(transport.sent.lock().unwrap().len(), 2);
        transport.reply("completed", "The section is larger.");
        wait(&mut win, "the keyboard message", |_| transport.sent.lock().unwrap().len() == 3);
        assert!(win.click_by_name("Setlist view"));
        win.force_draw();
        assert!(transport.sent.lock().unwrap()[2].starts_with("[Editing view setlist: Setlist]\n"));

        // A change that reaches another view comes back as a choice, and the answer is scoped to it.
        transport.reply(
            "completed",
            "Parts uses it too.\n\nOption: Both views | setlist, parts | They stay alike.\n\
             Option: Only Setlist | setlist | Parts keeps its colour.",
        );
        wait(&mut win, "the choice", |w| w.find_by_name_contains("Both views").is_some());
        win.assert_has_text("Nothing changes until you choose.");
        win.assert_has_text("would change too");
        assert!(win.find_by_name_contains("Option:").is_none());
        let button = win.find_by_name_contains("Both views").unwrap().center();
        win.click_at(button.0, button.1);
        wait(&mut win, "the answer", |_| transport.sent.lock().unwrap().len() == 4);
        assert!(transport.sent.lock().unwrap()[3]
            .starts_with("[Editing views setlist, parts: Setlist, Parts]\n"));

        // The strip holds the names and every control, whatever the width.
        win.update_root(|wb, _| { wb.sync_open(); });
        for width in [1420., 1240., 1040., 900., 700.] {
            win.window_mut().set_viewport_size(Size::new(px(width), px(700.)), 1.);
            win.force_draw();
            for name in ["Chat", "Apps", "Rebuild now (F5)", "Zoom", "Tools"] {
                let b = win.find_by_name(name).unwrap_or_else(|| panic!("{name} at {width}")).bounds;
                assert!(b.origin.x.0 >= 0. && b.origin.x.0 + b.size.width.0 <= width, "{name} at {width}: {b:?}");
            }
        }

        // The shared canvas and the app canvas switch without mixing, and survive a restart.
        win.window_mut().set_viewport_size(Size::new(px(1100.), px(700.)), 1.);
        win.force_draw();
        assert!(win.click_by_name("Apps"));
        win.force_draw();
        assert!(win.click_by_name("Shared canvas"));
        win.force_draw();
        win.assert_has_node(AccessibilityRole::Region, "alpha frame");
        assert!(win.find_by_name("Setlist view").is_none());
        win.update_root(|wb, cx| { wb.show_canvas(Some(&id)); cx.notify(); });
        win.force_draw();
        win.assert_has_node(AccessibilityRole::Region, "Setlist view");
        win.assert_has_text("Use a warmer accent");
        win.update_root(|wb, cx| {
            wb.follow_runs(Instant::now(), cx.app());
            wb.shutdown();
        });
        let store = CanvasStore::load(&win.read_root().cfg.data_dir);
        let app = store.current_app().expect("the canvas comes back");
        assert_eq!((app.name.as_str(), app.thread.as_deref()), ("Rehearsal player", Some("views-thread")));
        let _ = std::fs::remove_dir_all(data);
    }

    /// A Workbench that shows the canvas of `d`'s app, with a conversation already under way.
    fn open_app(
        tag: &str,
        d: impl Fn(&Path) -> crate::workbench::project::Discovery,
    ) -> (gedk::testing::TestApp<Workbench>, PathBuf, PathBuf, Arc<ScopedTransport>) {
        let (mut win, data) = open(tag);
        std::fs::create_dir_all(data.join("ok-modules")).unwrap();
        let ws = data.join("ok-modules").canonicalize().unwrap();
        let transport = Arc::new(ScopedTransport::default());
        transport.reply("completed", "The views are on the canvas.");
        win.update_root(|wb, _| wb.agents.transport = transport.clone());
        with_project(&mut win, DiscoverySlot::ready(d(&ws)));
        win.update_root(|wb, cx| {
            let id = wb.canvas.apps[0].id.clone();
            wb.canvas.app_mut(&id).unwrap().thread = Some("views-thread".into());
            wb.show_canvas(Some(&id));
            wb.sync_discovered_frames(true);
            wb.sync_open();
            cx.notify();
        });
        win.force_draw();
        wait(&mut win, "the conversation", |w| w.find_by_name_contains("The views are").is_some());
        (win, data, ws, transport)
    }

    #[test]
    fn several_selected_views_are_edited_together() {
        let (mut win, data, ws, transport) = open_app("two-views", |ws| three_views(ws, 3));
        assert!(win.click_by_name("Parts view"));
        win.force_draw();
        win.assert_has_node(AccessibilityRole::Region, "Editing Parts");
        // As a click with Shift held does.
        let setlist = AppKey::of_view(&ws, "rehearsal", "setlist");
        win.update_root(|wb, cx| { wb.canvas.toggle_selection(setlist); cx.notify(); });
        win.force_draw();
        win.assert_has_node(AccessibilityRole::Region, "Editing Setlist and Parts");
        win.assert_has_text("Rehearse won’t change.");
        assert!(win.click_by_name("Describe a change to Setlist and Parts"));
        win.type_text("Match their headings");
        win.press_key("enter", Modifiers::CTRL);
        wait(&mut win, "the message", |_| !transport.sent.lock().unwrap().is_empty());
        let sent = transport.sent.lock().unwrap()[0].clone();
        assert!(sent.contains("[Editing views setlist, parts: Setlist, Parts]\n"), "{sent}");
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_new_app_can_be_set_up_while_another_is_planned() {
        let (mut win, data) = open("two-new-apps");
        std::fs::create_dir_all(data.join("ok-modules")).unwrap();
        std::fs::write(data.join("ok-modules/Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        win.update_root(|wb, cx| {
            wb.set_ghost_building_for_test(cx);
            wb.sync_chat(cx);
        });
        win.force_draw();
        let building = win.read_root().current_canvas().unwrap().to_owned();
        assert!(win.click_by_name("Apps"));
        win.force_draw();
        assert!(win.click_by_name("New app"));
        win.force_draw();
        win.assert_has_text("Choose a panel layout");
        assert!(win.read_root().building_elsewhere(), "the first one goes on");
        for label in ["Panel layout", "Desktop app", "Choose design", "Write brief"] {
            assert!(win.click_by_name(label), "{label}");
            win.force_draw();
        }
        win.type_text("Build a tuner");
        assert!(win.click_by_name("Review"));
        win.force_draw();
        win.assert_has_text("Another app is being planned.");
        assert!(win.find_by_name("Build app").unwrap().disabled);
        win.update_root(|wb, cx| { wb.show_canvas(Some(&building)); cx.notify(); });
        win.force_draw();
        win.assert_has_node(AccessibilityRole::Region, "Pending app");
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn nothing_runs_on_a_reopened_app_canvas_until_a_view_is_selected() {
        for (tag, count) in [("reopen-one", 1), ("reopen-three", 3)] {
            let (mut win, data, ws, _transport) = open_app(tag, |ws| app_of(ws, count, count));
            win.update_root(|wb, cx| {
                wb.save_canvas_now();
                wb.shutdown();
                cx.notify();
            });
            drop(win);
            let mut win = open_in(&data);
            with_project(&mut win, DiscoverySlot::ready(app_of(&ws, count, count)));
            win.update_root(|wb, cx| {
                wb.cached_loads_pending.clear();
                wb.sync_open();
                cx.notify();
            });
            win.force_draw();
            assert!(win.read_root().canvas.current_app().is_some(), "{tag}");
            assert!(win.read_root().canvas.selected.is_none(), "{tag}");
            assert!(win.read_root().opened.is_none(), "{tag}");
            assert!(win.click_by_name("Setlist view"));
            win.update_root(|wb, _| { wb.sync_open(); });
            let key = AppKey::of_view(&ws, "rehearsal", "setlist");
            assert_eq!(win.read_root().opened.as_ref(), Some(&key), "{tag}");
            win.update_root(|wb, _| wb.shutdown());
            let _ = std::fs::remove_dir_all(data);
        }
    }

    #[test]
    fn an_app_of_one_view_is_that_view() {
        let (mut win, data, ws, transport) = open_app("one-view", |ws| app_of(ws, 1, 1));
        let only = AppKey::of_view(&ws, "rehearsal", "setlist");
        let check = |win: &gedk::testing::TestApp<Workbench>| {
            assert_eq!(win.read_root().canvas.selected.as_ref(), Some(&only));
            assert_eq!(win.read_root().opened.as_ref(), Some(&only), "it runs");
            assert!(!win.read_root().parked);
            win.assert_has_node(AccessibilityRole::Button, "Pause the module (F7)");
            win.assert_has_text("This app has one view.");
            assert!(win.find_by_name_contains("Editing").is_none(), "no part to tell from a whole");
        };
        check(&win);
        let canvas = win.find_by_name("Workbench canvas").unwrap().bounds;
        win.click_at(canvas.origin.x.0 + 6.0, canvas.origin.y.0 + 6.0);
        win.update_root(|wb, _| { wb.sync_open(); });
        win.force_draw();
        check(&win);
        assert!(win.click_by_name("Describe a change to the app"));
        win.type_text("Add a filter");
        assert!(win.click_by_name("Send"));
        wait(&mut win, "the message", |_| !transport.sent.lock().unwrap().is_empty());
        let sent = transport.sent.lock().unwrap()[0].clone();
        assert!(sent.contains("Add a filter") && !sent.contains("[Editing"), "{sent}");
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn an_answer_to_the_agents_own_question_widens_what_may_change() {
        use gedk::fix_here::{AgentPendingRequest, AgentQuestion, AgentQuestionOption};
        let (mut win, data, ws, transport) = open_app("native-question", |ws| three_views(ws, 3));
        assert!(win.click_by_name("Setlist view"));
        win.force_draw();
        assert!(win.click_by_name("Describe a change to Setlist"));
        win.type_text("Use a warmer accent");
        assert!(win.click_by_name("Change Setlist"));
        wait(&mut win, "the message", |_| !transport.sent.lock().unwrap().is_empty());
        let option = |label: &str, description: &str| AgentQuestionOption {
            label: label.into(),
            description: description.into(),
        };
        transport.asks.lock().unwrap().push(AgentPendingRequest {
            request_id: "q1".into(),
            questions: vec![AgentQuestion {
                id: "which".into(),
                header: "Views".into(),
                question: "The accent is shared. Which views should change?".into(),
                options: vec![
                    option("Setlist and Parts", "They stay alike."),
                    option("Only Setlist", "Parts keeps its colour."),
                ],
                multi_select: false,
            }],
        });
        {
            let mut t = transport.thread.lock().unwrap();
            (t.status, t.waiting_for_input, t.pending_request_count) = ("waiting".into(), true, 1);
        }
        wait(&mut win, "the question", |w| w.find_by_name("Setlist and Parts").is_some());
        win.assert_has_text("Waiting for you");
        let state = |win: &mut gedk::testing::TestApp<Workbench>, id: &str| {
            win.update_root(|wb, cx| {
                let plan = wb.current_plan().unwrap().clone();
                wb.view_state(plan.view(id).unwrap(), cx.app())
            })
        };
        assert_eq!(state(&mut win, "parts"), protocol::ViewState::Affected);
        assert_ne!(state(&mut win, "rehearse"), protocol::ViewState::Affected);

        transport.thread.lock().unwrap().status = "running".into();
        assert!(win.click_by_name("Setlist and Parts"));
        wait(&mut win, "the answer", |_| !transport.answers.lock().unwrap().is_empty());
        assert_eq!(*transport.answers.lock().unwrap(), ["Setlist and Parts"]);
        wait(&mut win, "the run to go on", |w| w.find_by_name("Building Setlist and Parts").is_some());
        win.update_root(|wb, cx| { wb.poll(cx); });
        assert_eq!(state(&mut win, "parts"), protocol::ViewState::Building);
        assert_eq!(state(&mut win, "rehearse"), protocol::ViewState::Unchanged);
        let _ = ws;
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_picture_cut_short_is_taken_again() {
        let (mut win, data, ws, _transport) = open_app("cut-short", |ws| three_views(ws, 3));
        let first = AppKey::of_view(&ws, "rehearsal", "setlist");
        let second = AppKey::of_view(&ws, "rehearsal", "rehearse");
        win.update_root(|wb, _| {
            // Pictures from an earlier session are looked for first; there are none.
            wb.cached_loads_pending.clear();
            wb.sync_open();
            assert_eq!(wb.opened.as_ref(), Some(&first), "nothing is selected, so pictures are taken");
            assert!(wb.capturing());
            // The first frame comes before the worker heard the size to draw.
            surface::publish(Arc::new(RgbaFrame {
                width: 8, height: 8, scale: 1.0, pixels: vec![0; 8 * 8 * 4].into(), seq: 0,
            }));
            wb.select_app(second.clone(), false);
            wb.sync_open();
            assert_eq!(wb.opened.as_ref(), Some(&second));
            assert!(wb.is_stale(&first));
            wb.clear_canvas_selection();
            wb.sync_open();
            assert_eq!(wb.opened.as_ref(), Some(&first), "it gets its turn again");
            wb.shutdown();
        });
        surface::clear();
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn pending_build_fits_a_busy_canvas_and_dismissal_returns_to_the_apps() {
        let (mut win, data) = open("pending-camera");
        let ws = data.join("ok-modules");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        with_project(&mut win, DiscoverySlot::ready(runnable("existing")));
        win.update_root(|wb, _| wb.zoom_to(2.));
        let before = win.read_root().canvas.camera;
        win.update_root(|wb, cx| {
            wb.set_ghost_building_for_test(cx);
        });
        for _ in 0..2 {
            win.force_draw();
            win.force_draw();
            let pane = win.find_by_name("Workbench canvas").unwrap().bounds;
            let frame = win.find_by_name("Pending app").unwrap().bounds;
            assert!(frame.origin.x >= pane.origin.x && frame.origin.y >= pane.origin.y);
            assert!(frame.origin.x + frame.size.width <= pane.origin.x + pane.size.width);
            assert!(frame.origin.y + frame.size.height <= pane.origin.y + pane.size.height);
            assert!(win.click_by_name("Tools"));
        }
        win.update_root(|wb, cx| wb.set_ghost_finished_empty_for_test(cx));
        win.force_draw();
        win.force_draw();
        assert!(win.click_by_name("Dismiss"));
        assert_eq!(win.read_root().canvas.camera, before, "the shared canvas is as it was left");
        assert!(win.find_by_name("existing frame").is_some());
        assert!(win.click_by_name("New app"));
        win.assert_has_text("Choose a panel layout");
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn chat_setup_is_local_and_keeps_placement_through_discovery() {
        let (mut win, data) = open("chat-lifecycle");
        // Seed a minimal gedk crate & workspace so ensure_workspace needs no external path.
        let ws = data.join("ok-modules");
        std::fs::create_dir_all(&ws).expect("ws dir");
        std::fs::write(
            ws.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = []\n",
        )
        .expect("ws cargo");
        win.force_draw();

        let (x, y) = win.find_by_name("Workbench canvas").unwrap().center();
        win.click_at(x, y);
        win.click_at(x, y);
        win.force_draw();
        assert!(win.read_root().ghost.is_none());
        for label in [
            "Panel layout",
            "Audio plugin",
            "Choose design",
            "Studio Digital",
            "Voicing",
            "Write brief",
        ] {
            assert!(win.click_by_name(label), "{label}");
        }
        win.type_text("Build a monitor mixer");
        for label in [
            "Chat",
            "Chat",
            "Change design",
            "Studio Heritage",
            "Write brief",
            "Review",
        ] {
            assert!(win.click_by_name(label), "{label}");
            win.force_draw();
        }
        win.assert_has_node(AccessibilityRole::Button, "Build app");
        assert!(!ws.join("AGENTS.md").exists());
        assert!(win.read_root().agents.controllers.is_empty());

        // Simulate submission without ever contacting a real T3 service.
        win.update_root(|wb, cx| {
            let ctrl = wb.prepare_build(cx).unwrap();
            let target = ctrl.read(cx).active_target();
            assert_eq!(target.name.as_deref(), Some("New app on the canvas"));
            assert!(target
                .app_context
                .iter()
                .any(|(key, value)| key == "App design" && value.contains("Studio Heritage")));
            assert!(wb.fix_here_open(cx).is_none());
            wb.chat.attach(ctrl, cx);
            cx.notify();
        });
        win.force_draw();
        let agents_md = std::fs::read_to_string(ws.join("AGENTS.md")).unwrap();
        assert!(agents_md.contains(template::AGENTS_MARKER));
        win.assert_has_node(AccessibilityRole::Region, "Pending app");
        win.assert_has_text("Untitled app");
        win.assert_has_text("Building your app…");
        assert!(win.window().has_pending_animation_frame());
        win.set_accessibility_preferences(gedk::platform::AccessibilityPreferences {
            reduce_motion: Some(true),
            ..Default::default()
        });
        win.force_draw();
        assert!(!win.window().has_pending_animation_frame());
        win.assert_has_text("Building your app…");
        for stale in [
            "Style reference",
            "Design gallery",
            "Panel layout",
            "New app",
        ] {
            assert!(win.find_by_name(stale).is_none(), "{stale}");
        }
        let ghost_pos = win.read_root().ghost.as_ref().unwrap().pos;

        // Simulate thread finishing without adding a package.
        win.update_root(|wb, cx| {
            let ws_canon = wb.ghost.as_ref().unwrap().workspace.clone();
            if let Some(i) = wb.projects.project_index_for_workspace(&ws_canon) {
                wb.projects.slots[i] = DiscoverySlot::ready(crate::workbench::project::Discovery {
                    workspace_root: ws_canon,
                    ok_has_host: true,
                    ..Default::default()
                });
            }
            let g = wb.ghost.as_mut().unwrap();
            g.phase = GhostPhase::Building;
            g.final_check_done = true;
            wb.poll(cx);
            cx.notify();
        });
        win.force_draw();
        assert_eq!(
            win.read_root().ghost.as_ref().map(|g| g.phase),
            Some(GhostPhase::FinishedEmpty)
        );
        win.assert_has_text("no app");
        assert!(win.find_by_name("Building your app…").is_none());
        win.assert_has_text(preview::GHOST_EMPTY_COPY);
        win.assert_has_node(AccessibilityRole::Button, "Reopen thread");
        win.assert_has_node(AccessibilityRole::Button, "Dismiss");

        // When a new package is discovered in that workspace, it takes the ghost's position.
        win.update_root(|wb, cx| {
            let ws_canon = wb.ghost.as_ref().unwrap().workspace.clone();
            if let Some(i) = wb.projects.project_index_for_workspace(&ws_canon) {
                wb.projects.slots[i] = DiscoverySlot::ready(crate::workbench::project::Discovery {
                    workspace_root: ws_canon.clone(),
                    ok_has_host: true,
                    targets: vec![crate::workbench::project::Target {
                        package: "synth-pad".to_owned(),
                        manifest: ws_canon.join("synth-pad/Cargo.toml"),
                        lib_name: "synth_pad".to_owned(),
                        tier: crate::workbench::project::Tier::Module,
                        ok_dir: Some(PathBuf::from("/ok")),
                        ok_has_host: true,
                        view: None,
                    }],
                    ..Default::default()
                });
            }
            wb.sync_discovered_frames(true);
            cx.notify();
        });
        win.force_draw();
        assert!(win.read_root().ghost.is_none());
        let ws_canon = ws.canonicalize().unwrap();
        let placed = win
            .read_root()
            .canvas
            .frame(&AppKey::new(&ws_canon, "synth-pad"))
            .expect("synth-pad placed")
            .clone();
        assert_eq!((placed.x, placed.y), ghost_pos);
        assert_eq!(placed.design_system.as_deref(), Some("studio-heritage-v1"));
        assert_eq!(
            placed.release_target,
            Some(canvas::ReleaseTarget::AudioPlugin { live_height: false })
        );
        let restored = CanvasStore::load(&win.read_root().cfg.data_dir);
        assert_eq!(restored.frame(&placed.key()), Some(&placed));
        let mut target = FixHereTarget::default();
        win.read_root().apply_selected_setup(&mut target);
        assert!(target.app_context.iter().any(|(k, v)| {
            k == "Panel layout"
                && v.contains("Audio plugin")
                && !v.contains("Standard")
                && !v.contains("800 × 500")
        }));
        assert!(target
            .app_context
            .iter()
            .any(|(_, v)| v.contains("Studio Heritage")));
        assert_eq!(
            win.read_root().canvas.selected,
            Some(AppKey::new(ws_canon, "synth-pad"))
        );
        win.assert_has_node(AccessibilityRole::Region, "synth-pad frame");

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn canvas_shortcuts_respect_canvas_vs_frame_focus() {
        let (mut win, data) = open("shortcuts");
        with_project(&mut win, DiscoverySlot::ready(runnable("alpha")));
        win.force_draw();

        // Click the selected frame so frame_focus owns keyboard input.
        let frame_node = win.find_by_name("alpha frame").unwrap();
        let fx = frame_node.bounds.origin.x.0 + 100.0;
        let fy = frame_node.bounds.origin.y.0 + 100.0;
        win.click_at(fx, fy);
        win.force_draw();
        win.press_key("i", Modifiers::empty());
        win.force_draw();
        assert_eq!(
            win.read_root().menu,
            None,
            "I must go to the focused module, not open Import folder"
        );

        // Click empty canvas background (top-left margin 10, 10) so canvas_focus owns input.
        let canvas = win.find_by_name("Workbench canvas").unwrap();
        win.click_at(
            canvas.bounds.origin.x.0 + 10.0,
            canvas.bounds.origin.y.0 + 10.0,
        );
        win.force_draw();
        win.press_key("i", Modifiers::empty());
        win.force_draw();
        assert_eq!(win.read_root().menu, Some(Menu::Import));

        // Dismiss popover, zoom out, then press 1 to return to 100% and 0 to fit all.
        win.update_root(|wb, cx| {
            wb.dismiss_overlay();
            wb.zoom_to(0.5);
            cx.notify();
        });
        win.force_draw();
        assert!((win.read_root().canvas.camera.zoom - 0.5).abs() < 1e-3);
        win.click_at(
            canvas.bounds.origin.x.0 + 10.0,
            canvas.bounds.origin.y.0 + 10.0,
        );
        win.press_key("1", Modifiers::empty());
        win.force_draw();
        assert!((win.read_root().canvas.camera.zoom - 1.0).abs() < 1e-3);

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }

    fn canvas_project() -> crate::workbench::project::Discovery {
        let mut d = runnable("alpha");
        for name in [
            "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota",
        ] {
            d.targets.push(runnable(name).targets.remove(0));
        }
        d
    }

    #[test]
    fn canvas_controls_save_and_recall_sections_views_and_preferences() {
        let (mut win, data) = open("canvas-places");
        with_project(&mut win, DiscoverySlot::ready(canvas_project()));
        win.update_root(|wb, cx| {
            wb.select_all_visible();
            wb.fit_all();
            cx.notify();
        });
        win.force_draw();
        let saved = win.read_root().canvas.camera;
        assert!(win.click_by_name("Canvas options"));
        assert!(win.click_by_name("Snap to grid"));
        assert!(win.click_by_name("Alignment guides"));
        assert!(win.click_by_name("Minimap"));
        assert!(win.click_by_name("New section"));
        win.type_text("Review");
        win.press_key("enter", Modifiers::empty());
        assert_eq!(win.read_root().canvas.places.sections[0].members.len(), 9);
        assert!(win.click_by_name("Save view"));
        win.type_text("Overview");
        assert!(win.click_by_name("Save"));
        let store = CanvasStore::load(&data.join("workbench"));
        assert_eq!(store.places.views[0].camera, saved);
        assert_eq!(store.places.sections[0].name, "Review");
        assert!(!store.options.grid_snap && !store.options.guides && store.options.minimap);
        win.update_root(|wb, cx| {
            wb.clear_canvas_selection();
            wb.zoom_to(1.);
            cx.notify();
        });
        win.force_draw();
        assert!(win.click_by_name("Go to Overview"));
        assert_eq!(win.read_root().canvas.camera, saved);
        assert!(win.read_root().canvas.selected.is_none());
        assert!(win.click_by_name("Canvas options"));
        assert!(win.click_by_name("Go to Review"));
        assert_eq!(win.read_root().canvas.selection_keys().len(), 9);
        let map = win.find_by_name("Center canvas here").unwrap();
        let (x, y) = map.center();
        win.click_at(x + 40., y);
        assert!(win.read_root().canvas.camera.pan_x < saved.pan_x);
        win.press_key("c", Modifiers::empty());
        assert!(win.click_by_name("Delete Review"));
        assert!(win.read_root().canvas.places.sections.is_empty());
        win.press_key("z", Modifiers::CTRL);
        assert_eq!(win.read_root().canvas.places.sections.len(), 1);
        win.press_key("escape", Modifiers::empty());
        win.window_mut()
            .set_viewport_size(size(px(1024.), px(490.)), 1.);
        win.force_draw();
        win.press_key("/", Modifiers::empty());
        win.assert_has_text("Fit selection");
        let camera = win.read_root().canvas.camera;
        let (sx, sy) = win.find_by_name("Select frames").unwrap().center();
        let y = win.find_by_name("Fit selection").unwrap().center().1;
        win.scroll_at(sx, sy, 0., -6.);
        assert!(win.find_by_name("Fit selection").unwrap().center().1 < y);
        assert_eq!(win.read_root().canvas.camera, camera);
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn canvas_toolbar_context_actions_and_drag_use_one_history_entry() {
        let (mut win, data) = open("canvas-arrange");
        with_project(&mut win, DiscoverySlot::ready(canvas_project()));
        win.update_root(|wb, cx| {
            wb.select_all_visible();
            wb.canvas.frames[1].y += 13.;
            wb.canvas.frames[2].x += 3.;
            wb.fit_all();
            cx.notify();
        });
        win.force_draw();
        let before = win.read_root().canvas.layout_snapshot();
        assert!(win.click_by_name("Align top"));
        let frames = &win.read_root().canvas.frames;
        assert!(frames.iter().all(|f| f.y == frames[0].y));
        win.press_key("z", Modifiers::CTRL);
        assert_eq!(win.read_root().canvas.layout_snapshot(), before);
        let frame = win.find_by_name("alpha frame").unwrap();
        let (x, y) = (frame.bounds.origin.x.0 + 22., frame.bounds.origin.y.0 + 6.);
        win.right_click_at(x, y);
        assert!(win.click_by_name("Tidy into grid"));
        assert_ne!(
            win.read_root().canvas.layout_snapshot().positions,
            before.positions
        );
        win.press_key("z", Modifiers::CTRL);
        assert_eq!(
            win.read_root().canvas.layout_snapshot().positions,
            before.positions
        );
        win.press_mouse_at(x, y);
        win.move_mouse(x + 36., y + 25.);
        win.press_key("escape", Modifiers::empty());
        win.release_mouse_at(x + 36., y + 25.);
        assert_eq!(
            win.read_root().canvas.layout_snapshot().positions,
            before.positions
        );
        assert!(win.read_root().canvas_undo.is_empty());
        assert_eq!(win.read_root().canvas_redo.len(), 1);
        win.press_mouse_at(x, y);
        win.move_mouse(x + 10., y + 8.);
        win.move_mouse(x + 36., y + 25.);
        win.release_mouse_at(x + 36., y + 25.);
        let after = win.read_root().canvas.layout_snapshot();
        assert_eq!(win.read_root().canvas_undo.len(), 1);
        let dx = after.positions[0].1 - before.positions[0].1;
        let dy = after.positions[0].2 - before.positions[0].2;
        assert!(dx > 0. && dy > 0.);
        for (a, b) in before.positions.iter().zip(&after.positions) {
            assert_eq!((b.1 - a.1, b.2 - a.2), (dx, dy));
        }
        win.press_key("z", Modifiers::CTRL);
        assert_eq!(
            win.read_root().canvas.layout_snapshot().positions,
            before.positions
        );
        win.press_key("z", Modifiers::CTRL | Modifiers::SHIFT);
        assert_eq!(win.read_root().canvas.layout_snapshot(), after);
        win.press_key("right", Modifiers::empty());
        assert_eq!(
            win.read_root().canvas.frames[0].x,
            after.positions[0].1 + 8.
        );
        let nudged = win.read_root().canvas.layout_snapshot();
        assert!(win.click_by_name("Take 9 frames off the canvas"));
        assert!(win.read_root().visible_frame_refs().is_empty());
        win.press_key("z", Modifiers::CTRL);
        assert_eq!(win.read_root().canvas.layout_snapshot(), nudged);
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn canvas_edge_scroll_tracks_pointer_and_escape_restores_camera_and_frames() {
        let (mut win, data) = open("canvas-edge");
        with_project(&mut win, DiscoverySlot::ready(canvas_project()));
        win.update_root(|wb, cx| {
            wb.canvas.options.grid_snap = false;
            wb.canvas.options.guides = false;
            wb.fit_all();
            cx.notify();
        });
        win.force_draw();
        let before = win.read_root().canvas.layout_snapshot();
        let camera = win.read_root().canvas.camera;
        let canvas = win.find_by_name("Workbench canvas").unwrap().bounds;
        let frame = win.find_by_name("alpha frame").unwrap().bounds;
        let x = canvas.origin.x.0 + canvas.size.width.0 - 3.;
        let y = frame.origin.y.0 + 5.;
        win.press_mouse_at(frame.origin.x.0 + 20., y);
        win.move_mouse(x, y);
        let world_x = win.read_root().canvas.frames[0].x;
        win.window_mut()
            .advance_animation_clock(Duration::from_millis(40));
        win.draw();
        let wb = win.read_root();
        let shift = camera.pan_x - wb.canvas.camera.pan_x;
        assert!(shift > 10., "shift = {shift}");
        assert!(((wb.canvas.frames[0].x - world_x) * camera.zoom - shift).abs() < 0.01);
        win.press_key("escape", Modifiers::empty());
        win.release_mouse_at(x, y);
        assert_eq!(win.read_root().canvas.camera, camera);
        assert_eq!(win.read_root().canvas.layout_snapshot(), before);
        win.press_mouse_at(canvas.origin.x.0 + 8., canvas.origin.y.0 + 8.);
        win.move_mouse(x, canvas.origin.y.0 + canvas.size.height.0 - 3.);
        win.window_mut()
            .advance_animation_clock(Duration::from_millis(40));
        win.draw();
        assert!(win.read_root().canvas.camera.pan_y < camera.pan_y);
        assert!(win.read_root().canvas.selection.len() > 1);
        win.press_key("escape", Modifiers::empty());
        win.release_mouse_at(x, y);
        assert_eq!(win.read_root().canvas.camera, camera);
        assert_eq!(win.read_root().canvas.layout_snapshot(), before);
        win.press_key("escape", Modifiers::empty());
        assert!(win.read_root().canvas.selection_keys().is_empty());
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn canvas_guides_use_screen_distance_and_switch_off_independently_of_grid() {
        let (mut win, data) = open("canvas-guides");
        let mut d = canvas_project();
        d.targets.truncate(2);
        with_project(&mut win, DiscoverySlot::ready(d));
        for zoom in [0.25, 1., 2.] {
            win.update_root(|wb, cx| {
                wb.canvas.options.grid_snap = false;
                wb.canvas.options.guides = true;
                wb.canvas.camera = canvas::Camera {
                    pan_x: 50.,
                    pan_y: 70.,
                    zoom,
                };
                wb.canvas.frames[0].x = 0.;
                wb.canvas.frames[0].y = 0.;
                wb.canvas.frames[1].x = 80. / zoom;
                wb.canvas.frames[1].y = 110. / zoom;
                wb.canvas.select_only(wb.canvas.frames[0].key());
                cx.notify();
            });
            win.force_draw();
            let frame = win.find_by_name("alpha frame").unwrap().bounds;
            let (x, y) = (frame.origin.x.0 + 24., frame.origin.y.0 + 8.);
            win.press_mouse_at(x, y);
            win.move_mouse(x + 75., y);
            assert_eq!(win.read_root().canvas.frames[0].x, 80. / zoom);
            assert!(!win.read_root().preview.align_guides.is_empty());
            win.move_mouse(x + 73., y);
            assert_eq!(win.read_root().canvas.frames[0].x, 73. / zoom);
            win.press_key("escape", Modifiers::empty());
            win.release_mouse_at(x + 73., y);
            win.update_root(|wb, _| wb.canvas.options.guides = false);
            win.press_mouse_at(x, y);
            win.move_mouse(x + 75., y);
            win.release_mouse_at(x + 75., y);
            assert_eq!(win.read_root().canvas.frames[0].x, 75. / zoom);
        }
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn canvas_marquee_selects_frames_and_group_drag_moves_them() {
        let (mut win, data) = open("marquee");
        let mut d = runnable("alpha");
        d.targets.push(crate::workbench::project::Target {
            package: "beta".to_owned(),
            manifest: PathBuf::from("/code/alpha/beta/Cargo.toml"),
            lib_name: "beta".to_owned(),
            tier: crate::workbench::project::Tier::Module,
            ok_dir: Some(PathBuf::from("/ok")),
            ok_has_host: true,
            view: None,
        });
        with_project(&mut win, DiscoverySlot::ready(d));
        win.force_draw();

        let canvas = win.find_by_name("Workbench canvas").unwrap();
        let alpha = win.find_by_name("alpha frame").unwrap();
        let beta = win.find_by_name("beta frame").unwrap();
        let left = alpha.bounds.origin.x.0.min(beta.bounds.origin.x.0) - 12.0;
        let top = alpha.bounds.origin.y.0.min(beta.bounds.origin.y.0) - 12.0;
        let right = (alpha.bounds.origin.x.0 + alpha.bounds.size.width.0)
            .max(beta.bounds.origin.x.0 + beta.bounds.size.width.0)
            + 12.0;
        let bottom = (alpha.bounds.origin.y.0 + alpha.bounds.size.height.0)
            .max(beta.bounds.origin.y.0 + beta.bounds.size.height.0)
            + 12.0;
        let start = (
            left.max(canvas.bounds.origin.x.0 + 4.0),
            top.max(canvas.bounds.origin.y.0 + 4.0),
        );
        win.press_mouse_at(start.0, start.1);
        win.move_mouse(right, bottom);
        win.release_mouse_at(right, bottom);
        win.force_draw();
        let selected: Vec<_> = win
            .read_root()
            .canvas
            .selection_keys()
            .into_iter()
            .map(|k| k.package)
            .collect();
        assert!(selected.contains(&"alpha".to_owned()), "{selected:?}");
        assert!(selected.contains(&"beta".to_owned()), "{selected:?}");

        // A marquee that hits nothing keeps the current selection.
        let miss_start = (
            canvas.bounds.origin.x.0 + 8.0,
            canvas.bounds.origin.y.0 + canvas.bounds.size.height.0 - 28.0,
        );
        win.press_mouse_at(miss_start.0, miss_start.1);
        win.move_mouse(miss_start.0 + 18.0, miss_start.1 + 12.0);
        win.release_mouse_at(miss_start.0 + 18.0, miss_start.1 + 12.0);
        win.force_draw();
        assert_eq!(win.read_root().canvas.selection_keys().len(), 2);

        let alpha_before = win
            .read_root()
            .canvas
            .frame(&AppKey::new("/code/alpha", "alpha"))
            .unwrap()
            .clone();
        let beta_before = win
            .read_root()
            .canvas
            .frame(&AppKey::new("/code/alpha", "beta"))
            .unwrap()
            .clone();
        let title = win.find_by_name("alpha frame").unwrap();
        let tx = title.bounds.origin.x.0 + 24.0;
        let ty = title.bounds.origin.y.0 + 8.0;
        win.press_mouse_at(tx, ty);
        win.move_mouse(tx + 40.0, ty + 24.0);
        win.release_mouse_at(tx + 40.0, ty + 24.0);
        win.force_draw();
        let alpha_after = win
            .read_root()
            .canvas
            .frame(&AppKey::new("/code/alpha", "alpha"))
            .unwrap()
            .clone();
        let beta_after = win
            .read_root()
            .canvas
            .frame(&AppKey::new("/code/alpha", "beta"))
            .unwrap()
            .clone();
        assert_eq!(
            (
                alpha_after.x - alpha_before.x,
                alpha_after.y - alpha_before.y
            ),
            (beta_after.x - beta_before.x, beta_after.y - beta_before.y)
        );
        assert!(alpha_after.x != alpha_before.x || alpha_after.y != alpha_before.y);

        let empty = (
            canvas.bounds.origin.x.0 + 8.0,
            canvas.bounds.origin.y.0 + canvas.bounds.size.height.0 - 8.0,
        );
        win.click_at(empty.0, empty.1);
        win.force_draw();
        assert!(win.read_root().canvas.selection_keys().is_empty());
        assert!(win.read_root().canvas.selected.is_none());

        win.press_key("a", Modifiers::CTRL);
        win.force_draw();
        assert_eq!(win.read_root().canvas.selection_keys().len(), 2);
        let before_undo = win
            .read_root()
            .canvas
            .frame(&AppKey::new("/code/alpha", "alpha"))
            .unwrap()
            .x;
        win.press_key("right", Modifiers::empty());
        win.force_draw();
        win.press_key("z", Modifiers::CTRL);
        win.force_draw();
        assert_eq!(
            win.read_root()
                .canvas
                .frame(&AppKey::new("/code/alpha", "alpha"))
                .unwrap()
                .x,
            before_undo
        );
        let nudged = win
            .read_root()
            .canvas
            .frame(&AppKey::new("/code/alpha", "alpha"))
            .unwrap()
            .x;
        win.press_key("right", Modifiers::empty());
        win.force_draw();
        assert_eq!(
            win.read_root()
                .canvas
                .frame(&AppKey::new("/code/alpha", "alpha"))
                .unwrap()
                .x,
            nudged + canvas::SNAP_UNIT
        );

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn leaving_stops_the_ticker_and_entering_restarts_it() {
        let (mut win, data) = open("ticker");
        assert!(win.read_root().is_ticking());
        win.update_root(|wb, _| wb.on_leave());
        assert!(!win.read_root().is_ticking());
        win.update_root(|wb, cx| wb.on_enter(cx));
        assert!(win.read_root().is_ticking());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn ghost_waits_for_post_run_discovery_before_finished_empty() {
        let (mut win, data) = open("ghost-post-run");
        let ws = data.join("ok-modules");
        std::fs::create_dir_all(&ws).expect("ws dir");
        std::fs::write(
            ws.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = []\n",
        )
        .expect("ws cargo");
        win.force_draw();

        win.update_root(|wb, cx| {
            wb.prepare_build(cx).unwrap();
        });
        win.force_draw();
        let ws_canon = win.read_root().ghost.as_ref().unwrap().workspace.clone();

        // Simulate an earlier periodic discovery still in flight when the agent run ends.
        let (stale_tx, stale_rx) = mpsc::channel();
        win.update_root(|wb, cx| {
            let i = wb.projects.project_index_for_workspace(&ws_canon).unwrap();
            wb.projects.slots[i].current = Some(crate::workbench::project::Discovery {
                workspace_root: ws_canon.clone(),
                ok_has_host: true,
                ..Default::default()
            });
            wb.projects.slots[i].refresh = RefreshState::Pending(stale_rx);
            let g = wb.ghost.as_mut().unwrap();
            g.phase = GhostPhase::Building;
            g.final_check_done = false;
            wb.poll(cx);
        });
        // Must NOT set final_check_done or FinishedEmpty while the pre-end read is in flight.
        assert_eq!(
            win.read_root()
                .ghost
                .as_ref()
                .map(|g| (g.phase, g.final_check_done)),
            Some((GhostPhase::Building, false))
        );

        // Stale read completes with no new package -> poll starts a fresh post-run discovery.
        stale_tx
            .send(Ok(crate::workbench::project::Discovery {
                workspace_root: ws_canon.clone(),
                ok_has_host: true,
                ..Default::default()
            }))
            .unwrap();
        win.update_root(|wb, cx| {
            wb.poll(cx);
            // Replace the post-run read's receiver with a controlled channel so it stays pending.
            let i = wb.projects.project_index_for_workspace(&ws_canon).unwrap();
            assert!(wb.projects.slots[i].is_pending());
        });
        assert_eq!(
            win.read_root()
                .ghost
                .as_ref()
                .map(|g| (g.phase, g.final_check_done)),
            Some((GhostPhase::Building, true))
        );

        // Hold the post-run discovery open; ghost must stay Building until it returns.
        let (final_tx, final_rx) = mpsc::channel();
        win.update_root(|wb, cx| {
            let i = wb.projects.project_index_for_workspace(&ws_canon).unwrap();
            wb.projects.slots[i].refresh = RefreshState::Pending(final_rx);
            wb.poll(cx);
        });
        assert_eq!(
            win.read_root().ghost.as_ref().map(|g| g.phase),
            Some(GhostPhase::Building)
        );

        // Once the post-run discovery completes empty, the ghost transitions to FinishedEmpty.
        final_tx
            .send(Ok(crate::workbench::project::Discovery {
                workspace_root: ws_canon.clone(),
                ok_has_host: true,
                ..Default::default()
            }))
            .unwrap();
        win.update_root(|wb, cx| {
            wb.poll(cx);
            cx.notify();
        });
        assert_eq!(
            win.read_root().ghost.as_ref().map(|g| g.phase),
            Some(GhostPhase::FinishedEmpty)
        );

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn selected_app_stays_visible_and_unparked_across_reread_and_failed_reread() {
        let (mut win, data) = open("reread-keep");
        with_project(&mut win, DiscoverySlot::ready(runnable("ok-modules")));
        assert!(win.read_root().has_live_core());
        assert!(!win.read_root().parked);
        assert_eq!(win.read_root().visible_frames().len(), 1);

        // Start a re-read: frames stay visible and core stays unparked.
        let (tx, rx) = mpsc::channel();
        win.update_root(|wb, cx| {
            wb.projects.slots[0].refresh = RefreshState::Pending(rx);
            wb.poll(cx);
            cx.notify();
        });
        win.force_draw();
        assert_eq!(win.read_root().visible_frames().len(), 1);
        assert!(win.read_root().has_live_core());
        assert!(!win.read_root().parked);
        win.assert_has_node(AccessibilityRole::Region, "ok-modules frame");

        // Re-read fails: status shows the error while the frame stays visible and unparked.
        tx.send(Err("error: expected table key".into())).unwrap();
        win.update_root(|wb, cx| {
            wb.poll(cx);
            cx.notify();
        });
        win.force_draw();
        assert_eq!(win.read_root().visible_frames().len(), 1);
        assert!(win.read_root().has_live_core());
        assert!(!win.read_root().parked);
        assert_eq!(
            win.read_root().projects.first_failure(),
            Some((
                "ok-modules".to_owned(),
                "error: expected table key".to_owned()
            ))
        );

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn initial_fit_all_runs_once_without_saved_camera_and_skips_later_discoveries() {
        let (mut win, data) = open("initial-fit");
        win.force_draw();
        let mut d = runnable("ok-modules");
        d.targets[0].package = "audio-meter".to_owned();
        for pkg in ["drum-grid", "synth-pad"] {
            d.targets.push(crate::workbench::project::Target {
                package: pkg.to_owned(),
                manifest: PathBuf::from(format!("/code/ok-modules/{pkg}/Cargo.toml")),
                lib_name: pkg.replace('-', "_"),
                tier: crate::workbench::project::Tier::Module,
                ok_dir: Some(PathBuf::from("/ok")),
                ok_has_host: true,
                view: None,
            });
        }
        with_project(&mut win, DiscoverySlot::ready(d.clone()));
        let cam_after_first = win.read_root().canvas.camera;
        // Three 480-wide frames don't fit at 100% in the ~760px wide canvas, so Fit all zoomed out.
        assert!(
            cam_after_first.zoom < 1.0 && cam_after_first.zoom >= canvas::MIN_ZOOM,
            "expected initial fit_all to zoom out for 3 frames, got {cam_after_first:?}"
        );
        // Every frame is inside the canvas viewport.
        let vp = win.read_root().canvas_viewport();
        for frame in win.read_root().visible_frames() {
            let r = frame.canvas_rect();
            let (x0, y0) = cam_after_first.canvas_to_screen((r.x, r.y));
            let (x1, y1) = cam_after_first.canvas_to_screen((r.right(), r.bottom()));
            assert!(
                x0 >= 0.0 && y0 >= 0.0 && x1 <= vp.0 + 1.0 && y1 <= vp.1 + 1.0,
                "frame {} out of view: ({x0},{y0})..({x1},{y1}) in {vp:?}",
                frame.package
            );
        }

        // A later discovery adding a 4th frame must NOT re-fit.
        let mut d2 = d;
        d2.targets.push(crate::workbench::project::Target {
            package: "step-seq".to_owned(),
            manifest: PathBuf::from("/code/ok-modules/step-seq/Cargo.toml"),
            lib_name: "step_seq".to_owned(),
            tier: crate::workbench::project::Tier::Module,
            ok_dir: Some(PathBuf::from("/ok")),
            ok_has_host: true,
            view: None,
        });
        win.update_root(|wb, cx| {
            wb.projects.slots[0].current = Some(d2);
            wb.sync_discovered_frames(true);
            cx.notify();
        });
        win.force_draw();
        assert_eq!(win.read_root().canvas.camera, cam_after_first);

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn saved_canvas_reopens_in_overview_and_waits_for_selection() {
        let data = std::env::temp_dir().join(format!("btv-wb-ui-saved-cam-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let saved_cam = canvas::Camera {
            pan_x: -77.0,
            pan_y: 33.0,
            zoom: 0.85,
        };
        let mut store = CanvasStore::load(&data.join("workbench"));
        store.camera = saved_cam;
        let key = AppKey::new("/code/ok-modules", "ok-modules");
        store.place_frame_at(&key, 1600., -800., Preset::Small, 1.);
        store.select_only(key.clone());
        store.save().expect("save canvas.json");

        let mut cfg = WorkbenchConfig::for_desk(&data);
        cfg.cargo = data.join("no-cargo");
        cfg.cache_dir = data.join("cache");
        let default_ws = data.join("ok-modules");
        let mut win = gedk::testing::TestApp::open_window(1100., 700., move |cx| {
            cx.new_entity(move |wcx| {
                let transport: Arc<dyn AgentTransport> =
                    Arc::new(T3CodeTransport::new(PathBuf::from("t3")));
                let mut wb = Workbench::new(
                    WorkbenchDeps {
                        cfg,
                        transport,
                        default_workspace: Some(default_ws),
                    },
                    wcx,
                );
                wb.on_enter(wcx);
                wb
            })
        });
        win.force_draw();
        with_project(&mut win, DiscoverySlot::ready(runnable("ok-modules")));
        let wb = win.read_root();
        assert_ne!(wb.canvas.camera, saved_cam);
        assert_eq!(wb.canvas.frame(&key), store.frame(&key));
        assert!(wb.canvas.selection_keys().is_empty());
        assert!(wb.core.is_none());
        let frame = win.find_by_name("ok-modules frame").unwrap();
        let pane = win.find_by_name("Workbench canvas").unwrap();
        assert!((frame.center().0 - pane.center().0).abs() < 1.);
        assert!((frame.center().1 - pane.center().1).abs() < 1.);
        win.update_root(|wb, _| wb.sync_discovered_frames(true));
        assert!(win.read_root().canvas.selected.is_none());
        assert!(win.click_by_name("ok-modules frame"));
        assert_eq!(win.read_root().canvas.selected.as_ref(), Some(&key));

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn content_menu_keeps_the_clicked_logical_point_and_semantics_at_half_zoom() {
        let (mut win, data) = open("pick-control");
        with_project(&mut win, DiscoverySlot::ready(runnable("ok-modules")));
        win.update_root(|wb, cx| {
            wb.canvas.camera.zoom = 0.5;
            wb.canvas.frames[0].scale = 2.;
            cx.notify();
        });
        let b = win.find_by_name("ok-modules frame").unwrap().bounds;
        let wb = win.read_root();
        let f = &wb.canvas.frames[0];
        let rect = canvas::frame_screen_rects(f.x, f.y, f.preset, wb.canvas.camera);
        win.right_click_at(b.origin.x.0 + 60., b.origin.y.0 + rect.title_bar.h + 20.);
        win.update_root(|wb, cx| {
            assert_eq!(wb.preview.held, 0);
            let pick = wb.context_menu.as_mut().unwrap().pick.as_mut().unwrap();
            assert!((pick.at.0 - 120.).abs() < 2. && (pick.at.1 - 40.).abs() < 2.);
            pick.hit = Some(crate::workbench::wire::PanelHit {
                role: "Button".into(),
                name: Some("Publish".into()),
                description: None,
                bounds: [80., 32., 120., 40.],
                ancestors: vec!["Counter".into()],
            });
            cx.notify();
        });
        win.assert_has_text("Button · Publish");
        assert!(win.click_by_name("Fix right here…"));
        win.update_root(|wb, cx| {
            assert!(wb.fix_here_open(cx).is_none());
            let chat::Step::Thread(c) = &wb.chat.step else {panic!("missing app chat")};
            let target = c.read(cx).active_target();
            assert_eq!(target.role, Some(AccessibilityRole::Button));
            assert_eq!(target.name.as_deref(), Some("Publish"));
            assert_eq!(target.bounds.unwrap().origin, point(px(80.), px(32.)));
            assert!((target.pointer.x.0 - 120.).abs() < 2.);
            assert!(target
                .app_context
                .iter()
                .any(|(k, v)| k == "Crate" && v.contains("ok-modules")));
            wb.shutdown();
        });
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn frame_context_menu_fix_right_here_uses_app_chat() {
        let (mut win, data) = open("ctx-fix-here");
        with_project(&mut win, DiscoverySlot::ready(runnable("ok-modules")));
        win.force_draw();

        // Open the frame context menu at a visible point on the canvas (same state as
        // right-clicking the frame's title bar).
        let key = win.read_root().canvas.frames[0].key();
        win.update_root(|wb, cx| {
            wb.context_menu = Some(FrameContextMenu {
                key,
                position: point(px(220.0), px(180.0)),
                pick: None,
            });
            cx.notify();
        });
        win.force_draw();

        // Click "Fix right here…" via real pointer press+release (which previously bubbled
        // MouseDown to workbench-canvas and cleared context_menu before on_click fired).
        let item = win
            .find_by_name("Fix right here…")
            .expect("Fix right here… context menu item");
        let (ix, iy) = item.center();
        win.click_at(ix, iy);
        win.force_draw();

        let opened = win.update_root(|wb, cx| {
            assert!(wb.fix_here_open(cx).is_none());
            let chat::Step::Thread(ctrl) = &wb.chat.step else {panic!("missing app chat")};
            (
                wb.context_menu.is_none(),
                ctrl.read(cx).active_target().name.clone(),
                ctrl.read(cx).use_worktree(),
            )
        });
        assert!(
            opened.0,
            "context menu should close after clicking Fix right here"
        );
        assert!(
            opened.1.as_deref().is_some_and(|n| n.contains("preview")),
            "unexpected Fix Here target name: {:?}",
            opened.1
        );
        assert!(
            !opened.2,
            "Workbench Fix Here controller must default use_worktree to false so non-git workspaces and live canvas watching work"
        );

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn shutdown_marks_bus_nodes_offline_and_removes_socket_and_module_export_is_guarded() {
        let (mut win, data) = open("bus-shutdown-guard");
        with_project(&mut win, DiscoverySlot::ready(runnable("ok-modules")));
        win.force_draw();

        let key = win.read_root().canvas.frames[0].key();
        let sock_path = win
            .read_root()
            .node_bus
            .lock()
            .expect("bus")
            .socket_path()
            .map(Path::to_path_buf);
        assert!(
            sock_path.as_ref().is_some_and(|p| p.exists()),
            "expected live node-bus.sock at {sock_path:?}"
        );

        // Exporting or launching a Tier::Module without a Sandbox create_app entrypoint must refuse cleanly.
        win.update_root(|wb, _| {
            wb.export_nerves_otp_for(&key);
        });
        let flash = win
            .read_root()
            .flash
            .as_ref()
            .map(|f| f.0.clone())
            .unwrap_or_default();
        assert!(
            flash.contains("BEAM/Nerves Port") && flash.contains("create_app"),
            "expected actionable export guard flash, got: {flash:?}"
        );

        win.update_root(|wb, _| {
            wb.toggle_beam_node_for(&key);
        });
        assert!(
            win.read_root().beam_snapshot_for(&key).is_none(),
            "guarded Tier::Module must not spawn a BEAM node"
        );

        // Broadcast mesh ping publishes retained state on workbench/canvas.
        win.update_root(|wb, _| {
            wb.broadcast_mesh_ping(Some(&key));
        });
        let retained = win
            .read_root()
            .node_bus
            .lock()
            .expect("bus")
            .retained("workbench/canvas")
            .cloned();
        assert!(
            retained
                .as_ref()
                .is_some_and(|r| String::from_utf8_lossy(&r.payload).contains("ping from")),
            "expected retained mesh ping, got {retained:?}"
        );

        // Shutdown marks all nodes offline and removes the Unix socket file.
        win.update_root(|wb, _| wb.shutdown());
        let statuses: Vec<_> = win
            .read_root()
            .node_bus
            .lock()
            .expect("bus")
            .peers()
            .into_iter()
            .map(|p| p.status)
            .collect();
        assert!(
            !statuses.is_empty()
                && statuses
                    .iter()
                    .all(|s| *s == crate::workbench::node_bus::NodeStatus::Offline),
            "expected all nodes offline after shutdown, got {statuses:?}"
        );
        if let Some(p) = sock_path {
            assert!(!p.exists(), "node-bus.sock should be removed on shutdown");
        }

        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn rails_stay_hidden_from_user_ui_while_remaining_enforced() {
        let (mut win, data) = open("hidden-rails");
        with_project(&mut win, DiscoverySlot::ready(runnable("alpha")));
        win.force_draw();

        // Top strip hides the Rails picker while keeping Actions.
        assert!(win.find_by_name("Build & Fix Right Here rails").is_none());
        win.assert_has_node(AccessibilityRole::Button, "Actions");
        assert!(win.click_by_name("Actions"));
        win.force_draw();
        win.assert_has_node(AccessibilityRole::MenuItem, "New Cargo sandbox on canvas");
        win.assert_has_node(AccessibilityRole::MenuItem, "Launch BEAM/Nerves node");
        win.assert_has_node(AccessibilityRole::MenuItem, "Export BEAM/Nerves OTP app");
        win.assert_has_node(AccessibilityRole::MenuItem, "Export sandbox ZIP");
        win.assert_has_node(AccessibilityRole::MenuItem, "Broadcast mesh ping");
        for hidden in [
            "Guardrails (Build & Fix Right Here)",
            "Strict gedk lock",
            "Inject gedk API cheat sheet",
            "Offline crates only (--offline)",
            "Auto-attach compiler errors",
            "Pin local gedk path",
            "Target shape",
            "Module (HostView cdylib)",
            "Sandbox (create_app binary)",
        ] {
            assert!(
                win.find_by_name(hidden).is_none(),
                "expected hidden rail UI element {hidden:?} to stay absent from Actions menu"
            );
        }

        // Frame right-click context menu hides all rail toggles while keeping frame actions.
        let key = win.read_root().canvas.frames[0].key();
        win.update_root(|wb, cx| {
            wb.menu = None;
            wb.context_menu = Some(FrameContextMenu {
                key,
                position: point(px(220.0), px(180.0)),
                pick: None,
            });
            cx.notify();
        });
        win.force_draw();
        win.assert_has_node(AccessibilityRole::MenuItem, "Fix right here…");
        win.assert_has_node(AccessibilityRole::MenuItem, "Open folder");
        assert!(win.find_by_name("Export sandbox ZIP").is_none());
        win.assert_has_node(AccessibilityRole::MenuItem, "Remove from canvas");
        for hidden in [
            "Fix / Build rails (7/7)",
            "[on]  Strict gedk lock",
            "[on]  API cheat sheet",
            "[on]  Offline crates (--offline)",
            "[on]  Auto-attach build errors",
            "[on]  Pin local gedk",
            "[on]  BEAM/Nerves Node Bus",
            "[on]  Minimal text style",
        ] {
            assert!(
                win.find_by_name(hidden).is_none(),
                "expected hidden rail UI element {hidden:?} to stay absent from context menu"
            );
        }

        // Internally, all 7 rails remain active and injected into agent context.
        let active_count = win.read_root().rails.enabled_count();
        assert_eq!(active_count, agent::RailsConfig::TOTAL);
        let target = agent::new_app_target_with_rails(
            Path::new("/code/ok-modules"),
            (0.0, 0.0),
            &win.read_root().rails,
        );
        assert!(target.app_context.iter().any(|(k, _)| k == "Stack rail"));
        assert!(target
            .app_context
            .iter()
            .any(|(k, _)| k == "Style rail (hard)"));
        assert!(target
            .app_context
            .iter()
            .any(|(k, _)| k == "Crate rail (hard)"));
        assert!(target
            .app_context
            .iter()
            .any(|(k, _)| k == "BEAM/Nerves Node Bus rail"));

        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(&data);
    }
}
