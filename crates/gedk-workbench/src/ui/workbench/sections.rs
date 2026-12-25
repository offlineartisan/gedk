//! The native shell remains authoritative for canvas state and privileged actions.
//! The UI workers have a separate Node Bus so importing a canvas project never
//! subscribes it to compiler output or lets it send Workbench commands.
use super::{
    agent,
    canvas::AppKey,
    canvas_tools, canvas_view, chat, chat_view, preview,
    protocol::{
        Action, CanvasHudModel, CanvasPanel, CanvasPlaceKind, ChatModel, ChatStep, RailTab, Run,
        SelectionModel, StripMenu, StripModel, Tools, ACTIONS, ALL_SECTIONS, CANVAS, CHAT, HOST,
        RUN, SELECTION, STRIP, TOOLS,
    },
    rail,
    section_pane::{self, local, A11yClick, KeyIntercept, PaneLens, SectionPane},
    selection_view, Menu, Workbench, SINGLE_ROW_WIDTH, STRIP_H,
};
use crate::workbench::{
    node_bus::{self, BusPacket, LocalSocketBridge, NodeBus},
    project::{Discovery, Target, Tier},
    session::Cmd,
    surface::SectionSurface,
    Core, TimingField,
};
use gedk::prelude::*;
use std::{
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_RETRIES: u8 = 32;
/// How long a hidden section keeps its worker process. Showing it again after that
/// reuses the cached build, and the native controls fill in while the worker starts.
const PARK_AFTER: Duration = Duration::from_secs(30);

struct Spec {
    dir: &'static str,
    surface_index: u32,
    a11y_name: &'static str,
    fix_file: &'static str,
    app_scoped: bool,
    floating: bool,
}

fn spec(name: &str) -> Spec {
    match name {
        RUN => Spec {
            dir: "run",
            surface_index: 0,
            a11y_name: "Run controls",
            fix_file: "src/lib.rs",
            app_scoped: true,
            floating: false,
        },
        TOOLS => Spec {
            dir: "tools",
            surface_index: 1,
            a11y_name: "Build details",
            fix_file: "src/view.rs",
            app_scoped: true,
            floating: false,
        },
        CHAT => Spec {
            dir: "chat",
            surface_index: 2,
            a11y_name: "App conversation",
            fix_file: "src/view.rs",
            app_scoped: false,
            floating: false,
        },
        STRIP => Spec {
            dir: "strip",
            surface_index: 3,
            a11y_name: "Workbench strip",
            fix_file: "src/view.rs",
            app_scoped: false,
            floating: false,
        },
        CANVAS => Spec {
            dir: "canvas",
            surface_index: 4,
            a11y_name: "Canvas controls",
            fix_file: "src/view.rs",
            app_scoped: false,
            floating: true,
        },
        SELECTION => Spec {
            dir: "selection",
            surface_index: 5,
            a11y_name: "Selection tools",
            fix_file: "src/view.rs",
            app_scoped: false,
            floating: true,
        },
        other => panic!("unknown Workbench section: {other}"),
    }
}

#[derive(PartialEq, serde::Serialize)]
#[serde(untagged)]
pub(super) enum Model {
    Run(Run),
    Tools(Rc<Tools>),
    Chat(Rc<ChatModel>),
    Strip(Rc<StripModel>),
    Canvas(Rc<CanvasHudModel>),
    Selection(SelectionModel),
}

impl Model {
    /// Only accept actions from controls that existed on the displayed revision.
    fn allows(&self, action: &Action) -> bool {
        match (self, action) {
            (Self::Run(state), Action::Pause) => state.running,
            (Self::Run(state), Action::Step) => state.running && state.paused,
            (Self::Run(_), Action::Rebuild | Action::AskPreview) => true,
            (Self::Tools(_), Action::Tab(_)) => true,
            (Self::Tools(state), Action::InspectRow(i)) => state.tab == RailTab::Inspect && *i < state.inspect.len(),
            (Self::Tools(state), Action::CopyInspect(i)) => state.tab == RailTab::Inspect &&
                matches!((state.inspect.get(*i), &state.detail), (Some((key,_)), Some((label,_))) if key == label),
            (Self::Tools(state), action) if state.tab == RailTab::Problems => match *action {
                Action::AskBuild => state.errors > 0,
                Action::Select(i) => state.problems.iter().any(|d| d.index == i),
                Action::Open(i) | Action::Ask(i) => state.problems.iter().any(|d| {
                    d.index == i
                        && d.detail.is_some()
                        && (matches!(action, Action::Ask(_)) || d.location.is_some())
                }),
                _ => false,
            },
            (Self::Chat(state), action) => match action {
                Action::ChatRelease(next) => state.step == ChatStep::Target ||
                    (state.step == ChatStep::Design && state.release.is_some_and(|r| r.same_kind(*next))),
                Action::ChatStep(ChatStep::Design) => {
                    (state.step == ChatStep::Target && state.release.is_some_and(|r| r.valid()))
                        || state.step == ChatStep::Brief
                }
                Action::ChatStep(ChatStep::Target) => state.step == ChatStep::Design,
                Action::ChatStep(ChatStep::Brief) => {
                    matches!(state.step, ChatStep::Design | ChatStep::Review)
                }
                Action::ChatDesign(i) => {
                    state.step == ChatStep::Design && chat_view::design_range(state.release).contains(i)
                }
                Action::ChatSample(i) => state.step == ChatStep::Design && *i < 3,
                Action::ChatFitAll => state.step == ChatStep::Design && !state.occupied,
                Action::ChatTogglePreview => {
                    state.has_apps
                        && matches!(
                            state.step,
                            ChatStep::Design | ChatStep::Brief | ChatStep::Review
                        )
                }
                Action::ChatDraft(_) => matches!(state.step, ChatStep::Brief | ChatStep::Thread),
                Action::ChatReview(text) => {
                    state.step == ChatStep::Brief && !text.trim().is_empty()
                }
                Action::ChatBuild => state.step == ChatStep::Review && state.supported,
                Action::ChatDetails => state.step == ChatStep::Thread,
                Action::ChatRemovePreview => state.step == ChatStep::Thread && state.preview.is_some(),
                Action::ChatNew => state.step == ChatStep::Thread && state.can_new,
                Action::ChatEditView(id) => {
                    state.step == ChatStep::Thread && state.views.iter().any(|v| v.id == *id)
                }
                Action::ChatEditApp => {
                    state.step == ChatStep::Thread
                        && state.scope.as_ref().is_some_and(|s| !s.views.is_empty())
                }
                Action::ChatChoose(q, i) => {
                    state.step == ChatStep::Thread
                        && state.questions.get(*q).is_some_and(|q| *i < q.choices.len())
                }
                Action::ChatAnswer(q) => {
                    state.step == ChatStep::Thread
                        && state.questions.get(*q).is_some_and(|q| q.submit)
                }
                Action::ChatStop => {
                    state.step == ChatStep::Thread && state.can_stop && !state.details_open
                }
                Action::ChatSend(text) => {
                    state.step == ChatStep::Thread && !state.details_open && !text.trim().is_empty()
                }
                _ => false,
            },
            (Self::Strip(state), action) => match action {
                Action::StripToggleChat | Action::StripToggleTools => true,
                Action::StripRunSlot { x, y } => {
                    state.has_selected && x.is_finite() && y.is_finite()
                }
                Action::StripMenu {
                    menu,
                    left,
                    top,
                    right,
                    bottom,
                } => {
                    left.is_finite()
                        && top.is_finite()
                        && right.is_finite()
                        && bottom.is_finite()
                        && match menu {
                            StripMenu::Preset | StripMenu::Scale => state.has_selected,
                            StripMenu::Actions
                            | StripMenu::Apps
                            | StripMenu::Import
                            | StripMenu::Zoom => true,
                        }
                }
                _ => false,
            },
            (Self::Canvas(state), action) => match action {
                Action::CanvasToggleTools
                | Action::CanvasToggleMinimap
                | Action::CanvasToggleHelp => true,
                Action::CanvasClosePanel => state.panel.is_some(),
                Action::CanvasToggleGrid | Action::CanvasToggleGuides => {
                    state.panel == Some(CanvasPanel::Places)
                }
                Action::CanvasStartPlace(kind) => {
                    state.panel == Some(CanvasPanel::Places)
                        && state.editor.is_none()
                        && (*kind == CanvasPlaceKind::View || state.has_selection)
                }
                Action::CanvasEditorDraft(_)
                | Action::CanvasSavePlace(_)
                | Action::CanvasCancelPlace => {
                    state.panel == Some(CanvasPanel::Places) && state.editor.is_some()
                }
                Action::CanvasRecallPlace(kind, i) | Action::CanvasDeletePlace(kind, i) => {
                    let len = match kind {
                        CanvasPlaceKind::Section => state.sections.len(),
                        CanvasPlaceKind::View => state.views.len(),
                    };
                    state.panel == Some(CanvasPanel::Places) && state.editor.is_none() && *i < len
                }
                Action::CanvasPanTo { x, y } => {
                    state.panel.is_none() && state.map.is_some() && x.is_finite() && y.is_finite()
                }
                _ => false,
            },
            (Self::Selection(state), action) => match action {
                Action::SelectionArrange(kind) => state.count >= kind.minimum(),
                Action::SelectionFit | Action::SelectionRemove => state.count >= 2,
                _ => false,
            },
            _ => false,
        }
    }

    fn same_action_epoch(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Strip(a), Self::Strip(b)) => a.has_selected == b.has_selected,
            (Self::Chat(a), Self::Chat(b)) => {
                a.step == b.step
                    && a.release == b.release
                    && a.design == b.design
                    && a.sample == b.sample
                    && a.has_apps == b.has_apps
                    && a.occupied == b.occupied
                    && a.supported == b.supported
                    && a.thread_active == b.thread_active
                    && a.can_stop == b.can_stop
                    && a.discovering == b.discovering
                    && a.details_open == b.details_open
                    && a.preview == b.preview
                    && a.draft_epoch == b.draft_epoch
                    && a.messages.len() == b.messages.len()
                    && a.title == b.title
                    && a.can_new == b.can_new
                    && a.questions == b.questions
                    && a.scope.as_ref().map(|s| &s.views) == b.scope.as_ref().map(|s| &s.views)
                    && a.views.iter().map(|v| &v.id).eq(b.views.iter().map(|v| &v.id))
            }
            (Self::Canvas(a), Self::Canvas(b)) => {
                a.panel == b.panel
                    && a.has_selection == b.has_selection
                    && a.sections == b.sections
                    && a.views == b.views
                    && a.editor.as_ref().map(|e| (e.kind, e.epoch))
                        == b.editor.as_ref().map(|e| (e.kind, e.epoch))
                    && a.map.is_some() == b.map.is_some()
            }
            (Self::Selection(a), Self::Selection(b)) => a.count == b.count,
            _ => false,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Run(_) => RUN,
            Self::Tools(_) => TOOLS,
            Self::Chat(_) => CHAT,
            Self::Strip(_) => STRIP,
            Self::Canvas(_) => CANVAS,
            Self::Selection(_) => SELECTION,
        }
    }

    fn size(&self, window: &Window, has_live_core: bool) -> (f32, f32) {
        let vp = window.viewport_size();
        let rows = if has_live_core && vp.width.0 < SINGLE_ROW_WIDTH {
            2.
        } else {
            1.
        };
        match self {
            Self::Run(_) => (304., 28.),
            Self::Tools(_) => (rail::RAIL_W, (vp.height.0 - rows * STRIP_H).max(1.)),
            Self::Chat(m) => (m.width, (vp.height.0 - rows * STRIP_H).max(1.)),
            Self::Strip(m) => (
                m.width.max(1.),
                if m.has_selected && !m.single_row {
                    2. * STRIP_H
                } else {
                    STRIP_H
                },
            ),
            Self::Canvas(m) => canvas_view::hud_size(m),
            Self::Selection(m) => selection_view::toolbar_size(m.narrow),
        }
    }
}

type Scope = (Option<AppKey>, Option<u64>);

struct Slot {
    pane: SectionPane,
    surface: SectionSurface,
    model: Option<Model>,
    scope: Scope,
    publish_seq: u64,
    revision: u64,
    waiting: Option<Instant>,
    retries: u8,
    pick: Option<(Entity<FixHereController>, u64)>,
    failure: Option<String>,
    hidden_at: Option<Instant>,
}

pub(super) struct Sections {
    slots: HashMap<&'static str, Slot>,
    bus: Arc<Mutex<NodeBus>>,
    bridge: LocalSocketBridge,
    _socket_dir: tempfile::TempDir,
    root: PathBuf,
    pending: Vec<(&'static str, u64, Action)>,
    park_after: Duration,
}

impl Sections {
    pub(super) fn new(root: PathBuf, wake: crate::wake::Wake) -> std::io::Result<Self> {
        let dir = tempfile::Builder::new().prefix("gedk-ui-").tempdir()?;
        let mut bus = NodeBus::new();
        bus.register_named(HOST);
        bus.join_topic(HOST, ACTIONS);
        let bus = Arc::new(Mutex::new(bus));
        let bridge = LocalSocketBridge::start_waking(dir.path().join("ui"), bus.clone(), wake)?;
        Ok(Self {
            root,
            slots: HashMap::new(),
            bus,
            bridge,
            _socket_dir: dir,
            pending: vec![],
            park_after: PARK_AFTER,
        })
    }

    pub(super) fn hide(&mut self, name: &str) {
        if let Some(s) = self
            .slots
            .get_mut(name)
            .filter(|s| s.pane.core.view().session.visible)
        {
            s.pane.core.pointer_held(false);
            s.pane.core.set_focus(false);
            s.pane.core.set_visible(false);
            s.model = None;
            s.waiting = None;
            s.hidden_at = Some(Instant::now());
        }
    }

    /// Stops the workers of sections hidden for [`PARK_AFTER`], unless a Fix Right Here
    /// request still points into one.
    fn park_idle(&mut self, now: Instant) {
        let after = self.park_after;
        let idle: Vec<&'static str> = self
            .slots
            .iter()
            .filter(|(_, s)| s.pick.is_none() && s.hidden_at.is_some_and(|t| now >= t + after))
            .map(|(name, _)| *name)
            .collect();
        for name in idle {
            self.pending.retain(|(n, ..)| *n != name);
            self.slots.remove(name);
        }
    }

    pub(super) fn hide_all(&mut self) {
        for name in ALL_SECTIONS {
            self.hide(name);
        }
    }

    pub(super) fn deadline(&self, now: Instant) -> Option<Instant> {
        self.slots
            .values()
            .flat_map(|s| {
                let visible = s.pane.core.view().session.visible;
                let cook = visible.then(|| s.pane.core.cook_deadline(now)).flatten();
                let retry = s
                    .waiting
                    .filter(|_| visible && s.pane.core.view().session.active.is_some());
                let park = s
                    .hidden_at
                    .filter(|_| s.pick.is_none())
                    .map(|t| t + self.park_after);
                [s.pane.core.rerun_deadline(), cook, retry, park]
                    .into_iter()
                    .flatten()
            })
            .min()
    }

    pub(super) fn telemetry(&self) -> serde_json::Value {
        self.slots
            .iter()
            .map(|(name, s)| {
                let v = s.pane.core.view();
                (
                    name.to_string(),
                    serde_json::json!({
                        "active":v.session.active.map(|w|w.0), "build":v.build.gen,
                        "running":v.session.gen_running, "visible":v.session.visible,
                        "revision":s.revision, "pending":s.waiting.is_some(), "error":s.failure,
                        "rss":v.rss, "source":v.target.map(|t|&t.manifest),
                        "render_p50_ms":v.timing.percentile(TimingField::Readback, 0.5),
                        "render_p95_ms":v.timing.percentile(TimingField::Readback, 0.95),
                        "round_trip_p95_ms":v.timing.percentile(TimingField::RoundTrip, 0.95),
                        "a11y_nodes":s.pane.core.a11y_tree().map(|t| t.len())
                    }),
                )
            })
            .collect()
    }

    fn drain(&mut self, now: Instant, cx: &mut Context<Workbench>) -> (bool, Option<String>) {
        self.park_idle(now);
        let mut redraw = false;
        let mut message = None;
        let packets = self.bus.lock().unwrap().drain_inbox(HOST);
        for packet in packets {
            let BusPacket::Deliver {
                from,
                topic,
                payload,
                ..
            } = packet
            else {
                continue;
            };
            if topic != ACTIONS {
                continue;
            }
            let Some((&name, slot)) = self
                .slots
                .iter_mut()
                .find(|(name, _)| node_bus::node_name(name) == from)
            else {
                continue;
            };
            let Ok((seq, action)) = serde_json::from_slice::<(u64, Action)>(&payload) else {
                continue;
            };
            if !slot.pane.core.view().session.visible {
                continue;
            }
            if action == Action::Received {
                if seq == slot.publish_seq {
                    redraw |= slot.retries == MAX_RETRIES;
                    slot.retries = 0;
                    slot.waiting = None;
                }
            } else if seq == slot.revision {
                self.pending.push((name, seq, action));
                redraw = true;
            }
        }
        for (name, s) in &mut self.slots {
            // The packet reader runs independently of the frame channel. Keep
            // requesting a cook until the worker acknowledges this publish.
            if s.waiting.is_some_and(|at| at <= now) && s.pane.core.view().session.active.is_some()
            {
                s.pane.core.poke_bus();
                s.retries += 1;
                // If the bus connection was lost, stop scheduling empty frames.
                // A fresh snapshot or a replacement worker can recover this slot.
                s.waiting = (s.retries < MAX_RETRIES).then_some(now + Duration::from_millis(32));
                redraw |= s.waiting.is_none();
            }
            let previous = s.pane.core.view().session.active;
            let poll = s.pane.core.poll(now);
            if let Some(frame) = poll.new_frame {
                s.surface.publish(frame);
                redraw = true;
            }
            if let Some((id, hit)) = s.pane.core.take_inspected() {
                if let Some((ctrl, rev)) = s.pick.as_ref().filter(|(_, rev)| *rev == id) {
                    ctrl.update(cx, |c, cx| {
                        let mut target = c.active_target().clone();
                        agent::refine_hit(&mut target, &hit);
                        c.refine_target(*rev, target, cx);
                    });
                    s.pick = None;
                    redraw = true;
                }
            }
            let v = s.pane.core.view();
            if previous != v.session.active {
                redraw = true;
                if previous.is_some() && v.session.active.is_some() {
                    message = Some(format!("{name} reloaded"));
                }
            }
            let failure = v
                .notice
                .filter(|n| super::is_failure(n))
                .map(|n| n.to_string());
            if s.failure != failure {
                if let Some(f) = &failure {
                    message = Some(format!("{name} · {f}"));
                    eprintln!(
                        "{name}: {f} {}",
                        v.diagnostics
                            .first()
                            .map(|d| d.heading())
                            .unwrap_or_else(|| v.build.stderr_tail.clone())
                    );
                }
                s.failure = failure;
                redraw = true;
            }
        }
        (redraw, message)
    }

    /// Updates the retained snapshot on the bus with fresh in-progress draft text
    /// without bumping publish_seq or revision, so a replacement worker restores
    /// typed text while the running worker keeps its caret undisturbed.
    fn sync_retained_model(&mut self, name: &'static str, model: Model) {
        let Some(slot) = self.slots.get_mut(name) else {
            return;
        };
        if let Ok(data) = serde_json::to_vec(&(slot.publish_seq, slot.revision, &model)) {
            if data.len() <= node_bus::MAX_PACKET_BYTES - 128 {
                self.bus.lock().unwrap().publish(HOST, name, data, true);
                slot.model = Some(model);
            }
        }
    }
}

impl Workbench {
    pub(in crate::ui) fn enable_sections(&mut self) {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("sections");
        if self.supported
            && std::env::var_os("GEDK_WORKBENCH_SECTIONS").as_deref() != Some("0".as_ref())
            && ALL_SECTIONS
                .iter()
                .all(|name| root.join(spec(name).dir).join("Cargo.toml").is_file())
        {
            self.sections = Sections::new(root, self.projects.wake.clone())
                .map_err(|e| eprintln!("Workbench UI sections unavailable: {e}"))
                .ok();
        }
    }

    pub(in crate::ui) fn section_telemetry(&self) -> Option<serde_json::Value> {
        self.sections.as_ref().map(Sections::telemetry)
    }

    pub(super) fn section_live(&self, name: &str) -> bool {
        self.sections
            .as_ref()
            .and_then(|s| s.slots.get(name))
            .is_some_and(Slot::live)
    }

    pub(super) fn focus_section(&self, name: &str, window: &mut Window, app: &mut App) -> bool {
        let Some(slot) = self
            .sections
            .as_ref()
            .and_then(|s| s.slots.get(name))
            .filter(|s| s.live())
        else {
            return false;
        };
        slot.pane.focus.focus(window, app);
        true
    }

    pub(crate) fn flush_sections(&self, renderer: &mut gedk::renderer::Renderer2D) {
        if let Some(sections) = &self.sections {
            for s in sections
                .slots
                .values()
                .filter(|s| s.pane.core.view().session.visible)
            {
                s.surface.flush(renderer);
            }
        }
    }

    fn section_scope(&self, name: &str) -> Scope {
        if spec(name).app_scoped {
            (
                // Nothing is selected while a view runs for its picture.
                self.canvas
                    .selected
                    .clone()
                    .or_else(|| self.opened.clone().filter(|_| self.capturing())),
                self.view().build.last.as_ref().map(|b| b.gen),
            )
        } else {
            (None, None)
        }
    }

    pub(super) fn drain_sections(&mut self, now: Instant, cx: &mut Context<Self>) -> bool {
        let Some(sections) = self.sections.as_mut() else {
            return false;
        };
        let (redraw, notice) = sections.drain(now, cx);
        if let Some(text) = notice {
            self.flash(text);
        }
        redraw
    }

    pub(super) fn apply_sections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sections) = self.sections.as_mut() else {
            return;
        };
        let pending = std::mem::take(&mut sections.pending);
        for (name, rev, action) in pending {
            let slot = &self.sections.as_ref().unwrap().slots[name];
            if slot.revision != rev
                || slot.scope != self.section_scope(name)
                || !slot.pane.core.view().session.visible
            {
                continue;
            }
            let Some(model) = &slot.model else { continue };
            let current = match model {
                Model::Run(state) => {
                    self.selected_is_live() && state.paused == self.view().session.paused
                }
                Model::Tools(state) => self.tools_open && state.tab == self.rail.tab,
                Model::Chat(state) => {
                    let scope = state.scope.as_ref().map(|s| &s.views);
                    self.chat.open
                        && state.step == self.chat.step_kind()
                        // What a message changes is what its Send button said.
                        && scope.is_none_or(|views| *views == self.edit_scope().views())
                }
                Model::Strip(state) => state.has_selected == self.selected_is_live(),
                Model::Canvas(_) => !self.chat.previewing() && !self.preview.gesture.is_layout(),
                Model::Selection(state) => {
                    !self.chat.previewing()
                        && !self.preview.gesture.is_layout()
                        && self.canvas.selection.len() == state.count
                }
            };
            if !current || !slot.live() || !model.allows(&action) {
                continue;
            }
            self.section_action(action, window, cx);
        }
    }

    pub(super) fn section_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            // Tools
            Action::Tab(tab) => {
                self.rail.tab = tab;
                self.refresh_rail();
                if tab == RailTab::Log {
                    self.rail.log_scroll.scroll_to_bottom();
                }
            }
            Action::InspectRow(i) => {
                if let Some((label,value)) = self.rail.inspect_rows.get(i) {
                    self.rail.detail = if self.rail.detail.as_ref().is_some_and(|(l,_)| l==label) {None} else {Some((label.clone(),value.clone()))};
                }
            }
            Action::CopyInspect(i) => {
                if let Some((label,value)) = self.rail.inspect_rows.get(i) {
                    let data = self.rail.detail.as_ref().filter(|(l,_)| l==label).map_or(value,|(_,v)| v);
                    cx.app().set_clipboard(data);
                    self.flash_calm("Copied value.");
                }
            }
            Action::Select(i) if i < self.view().diagnostics.len() => {
                self.rail.expanded = self.rail.selected != Some(i) || !self.rail.expanded;
                self.rail.selected = Some(i);
            }
            Action::Open(i) if i < self.view().diagnostics.len() => self.open_diagnostic(i),
            Action::Ask(i) if i < self.view().diagnostics.len() => {
                self.ask_about_diagnostic(i, window, cx)
            }
            Action::AskBuild => self.ask_about_build(window, cx),
            // Run
            Action::Pause if self.view().session.active.is_some() => self.command(Cmd::TogglePause),
            Action::Step if self.view().session.active.is_some() => self.command(Cmd::Step),
            Action::Rebuild => {
                self.build_now();
            }
            Action::AskPreview => self.ask_about_preview(window, cx),
            // Chat
            Action::ChatRelease(rel) => {
                self.chat.release = Some(chat::from_chat_release(rel));
                if self.chat.choosing_design() {
                    self.chat.gallery.change_height(chat::from_chat_release(rel));
                }
                let range = chat_view::design_range(Some(rel));
                if !range.contains(&self.chat.design) {
                    self.chat.design = range.start;
                }
            }
            Action::ChatStep(step) => {
                let target = match step {
                    ChatStep::Target => chat::Step::Target,
                    ChatStep::Design => chat::Step::Design,
                    ChatStep::Brief => chat::Step::Brief,
                    ChatStep::Review | ChatStep::Thread => return,
                };
                if step == ChatStep::Design && self.prewarm.is_none() && self.rails.target_shape == super::agent::TargetShape::Sandbox {
                    if let Some(ok) = super::projects::gedk_crate() {
                        self.prewarm = Some(crate::workbench::build::prewarm(&self.cfg, ok,self.projects.wake.clone()));
                    }
                }
                self.chat.go(target, window, cx);
                return;
            }
            Action::ChatDesign(idx) => {
                self.chat.choose(idx, self.chat.sample);
            }
            Action::ChatSample(idx) => {
                self.chat.choose(self.chat.design, idx);
            }
            Action::ChatFitAll => {
                self.fit_all();
            }
            Action::ChatTogglePreview => {
                self.chat.preview_requested = !self.chat.preview_requested;
            }
            Action::ChatDraft(text) => {
                match &self.chat.step {
                    chat::Step::Brief => {
                        self.chat.draft.update(cx, |s, _| {
                            if s.text() != text {
                                s.set_text(text.clone());
                            }
                        });
                    }
                    chat::Step::Thread(ctrl) => {
                        let composer = ctrl.read(cx).composer().clone();
                        composer.update(cx, |s, _| {
                            if s.text() != text {
                                s.set_text(text.clone());
                            }
                        });
                    }
                    _ => return,
                }
                if self.sections.is_some() {
                    let model = Model::Chat(Rc::new(chat::model(self, window, cx)));
                    if let Some(sections) = self.sections.as_mut() {
                        sections.sync_retained_model(CHAT, model);
                    }
                }
                return;
            }
            Action::ChatReview(text) => {
                self.chat.review(&text, window, cx);
                return;
            }
            Action::ChatBuild => {
                self.build_from_chat(window, cx);
            }
            Action::ChatDetails => {
                if let chat::Step::Thread(ctrl) = &self.chat.step {
                    let ctrl = ctrl.clone();
                    ctrl.update(cx, |c, cx| {
                        c.reopen(window, cx);
                        c.set_prompt_starters("App details", &[],cx);
                        c.set_tab(gedk::fix_here::FixHereTab::Settings, cx);
                    });
                }
            }
            Action::ChatRemovePreview => {
                if let chat::Step::Thread(ctrl) = &self.chat.step {
                    ctrl.update(cx,|c,cx| {
                        if let Some(i) = c.target_snapshot().and_then(|path| c.attachments().iter().position(|p|p==path)) {
                            c.remove_attachment(i,cx);
                        }
                    });
                }
            }
            Action::ChatNew => {
                self.start_new_app(window, cx);
                return;
            }
            Action::ChatEditView(id) => self.edit_view(&id),
            Action::ChatEditApp => self.clear_canvas_selection(),
            Action::ChatChoose(q, i) => self.choose(q, i, cx),
            Action::ChatAnswer(q) => self.answer(q, cx),
            Action::ChatStop => {
                if let chat::Step::Thread(ctrl) = &self.chat.step {
                    let ctrl = ctrl.clone();
                    ctrl.update(cx, |c, cx| c.stop_run(cx));
                }
            }
            Action::ChatSend(text) => {
                if let chat::Step::Thread(ctrl) = &self.chat.step {
                    let ctrl = ctrl.clone();
                    let composer = ctrl.read(cx).composer().clone();
                    composer.update(cx, |s, _| {
                        if s.text() != text {
                            s.set_text(text);
                        }
                    });
                    ctrl.update(cx, |c, cx| c.send_current_input(cx));
                    self.chat.draft_epoch = self.chat.draft_epoch.wrapping_add(1).max(1);
                }
            }
            // Strip
            Action::StripToggleChat => {
                self.menu = None;
                self.context_menu = None;
                if self.chat.open {
                    self.chat.open = false;
                    self.canvas_focus.focus(window, cx.app_mut());
                } else {
                    self.focus_chat(window, cx);
                    return;
                }
            }
            Action::StripToggleTools => {
                self.menu = None;
                self.context_menu = None;
                if self.tools_open {
                    self.tools_open = false;
                    self.canvas_focus.focus(window, cx.app_mut());
                } else {
                    self.show_tools(window);
                }
            }
            Action::StripMenu {
                menu,
                left,
                top,
                right,
                bottom,
            } => {
                let target = match menu {
                    StripMenu::Actions => Menu::Actions,
                    StripMenu::Apps => Menu::Apps,
                    StripMenu::Preset => Menu::Preset,
                    StripMenu::Scale => Menu::Scale,
                    StripMenu::Import => Menu::Import,
                    StripMenu::Zoom => Menu::Zoom,
                };
                self.menu_anchor = Some((target, [left, top, right, bottom]));
                if target == Menu::Import {
                    if self.menu == Some(Menu::Import) {
                        self.menu = None;
                        self.projects.add_error = None;
                    } else {
                        self.open_import_popover(window, cx);
                    }
                } else {
                    self.toggle_menu(target);
                }
            }
            Action::StripRunSlot { x, y } => {
                if self.run_slot != Some((x, y)) {
                    self.run_slot = Some((x, y));
                } else {
                    return;
                }
            }
            // Canvas HUD
            Action::CanvasToggleTools => {
                self.context_menu = None;
                self.empty_menu = None;
                self.focus_canvas(window, cx);
                self.run_canvas_key(preview::CanvasKey::Tools, window, cx);
            }
            Action::CanvasToggleMinimap => {
                self.context_menu = None;
                self.empty_menu = None;
                self.focus_canvas(window, cx);
                self.run_canvas_key(preview::CanvasKey::Minimap, window, cx);
            }
            Action::CanvasToggleHelp => {
                self.context_menu = None;
                self.empty_menu = None;
                self.focus_canvas(window, cx);
                self.run_canvas_key(preview::CanvasKey::Help, window, cx);
            }
            Action::CanvasClosePanel => {
                self.context_menu = None;
                self.empty_menu = None;
                self.canvas_tools = Default::default();
                self.focus_canvas(window, cx);
            }
            Action::CanvasToggleGrid => {
                self.context_menu = None;
                self.empty_menu = None;
                self.canvas.options.grid_snap = !self.canvas.options.grid_snap;
                self.focus_canvas(window, cx);
                self.save_canvas_now();
            }
            Action::CanvasToggleGuides => {
                self.context_menu = None;
                self.empty_menu = None;
                self.canvas.options.guides = !self.canvas.options.guides;
                self.focus_canvas(window, cx);
                self.save_canvas_now();
            }
            Action::CanvasStartPlace(kind) => {
                self.context_menu = None;
                self.empty_menu = None;
                self.start_place(canvas_tools::place_from_kind(kind), window, cx);
            }
            Action::CanvasEditorDraft(text) => {
                if let Some(edit) = &self.canvas_tools.editor {
                    let input = edit.input.clone();
                    input.update(cx, |s, _| {
                        if s.text() != text {
                            s.set_text(text.clone());
                        }
                    });
                    if let Some(sections) = self.sections.as_mut() {
                        if let Some(Model::Canvas(current)) =
                            sections.slots.get(CANVAS).and_then(|s| s.model.as_ref())
                        {
                            let mut next = (**current).clone();
                            if let Some(e) = &mut next.editor {
                                e.text = text;
                            }
                            sections.sync_retained_model(CANVAS, Model::Canvas(Rc::new(next)));
                        }
                    }
                }
                return;
            }
            Action::CanvasSavePlace(text) => {
                self.save_place(&text, window, cx);
            }
            Action::CanvasCancelPlace => {
                self.canvas_tools.editor = None;
                self.focus_canvas(window, cx);
            }
            Action::CanvasRecallPlace(kind, i) => {
                self.context_menu = None;
                self.empty_menu = None;
                self.recall(canvas_tools::place_from_kind(kind), i);
                self.focus_canvas(window, cx);
            }
            Action::CanvasDeletePlace(kind, i) => {
                self.context_menu = None;
                self.empty_menu = None;
                self.delete_place(canvas_tools::place_from_kind(kind), i);
                self.focus_canvas(window, cx);
            }
            Action::CanvasPanTo { x, y } => {
                self.context_menu = None;
                self.empty_menu = None;
                self.pan_canvas_to(x, y, window, cx);
            }
            // Selection toolbar
            Action::SelectionArrange(kind) => {
                self.context_menu = None;
                self.empty_menu = None;
                self.arrange(canvas_tools::arrange_from_kind(kind));
                self.focus_canvas(window, cx);
            }
            Action::SelectionFit => {
                self.context_menu = None;
                self.empty_menu = None;
                self.fit_selection();
                self.focus_canvas(window, cx);
            }
            Action::SelectionRemove => {
                self.context_menu = None;
                self.empty_menu = None;
                self.remove_selection_from_canvas();
                self.focus_canvas(window, cx);
            }
            _ => return,
        }
        cx.notify();
    }

    pub(super) fn mount(
        &mut self,
        model: Model,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let name = model.name();
        let meta = spec(name);
        let scope = self.section_scope(name);
        let (w, h) = model.size(window, self.selected_is_live());
        let scale = window.scale_factor().min(4096. / h.max(w)).max(0.25);
        let (width, height) = (
            (w * scale).round().max(1.) as u32,
            (h * scale).round().max(1.) as u32,
        );
        let focus_handle = match name {
            TOOLS => self.rail_focus.clone(),
            CHAT => self.chat.focus.clone(),
            _ => cx.focus_handle(),
        };
        let sections = self.sections.as_mut()?;
        let slot = sections.slots.entry(name).or_insert_with(|| {
            let dir = sections.root.join(meta.dir);
            let target = Target {
                package: name.into(),
                lib_name: name.replace('-', "_"),
                manifest: dir.join("Cargo.toml"),
                tier: Tier::Module,
                ok_dir: None,
                ok_has_host: true,
                view: None,
            };
            let project = Discovery {
                workspace_root: sections.root.clone(),
                watch_roots: vec![
                    dir,
                    sections.root.join("worker.rs"),
                    sections.root.join("protocol.rs"),
                ],
                ..Default::default()
            };
            let mut core = Core::new_waking(self.cfg.clone(), self.projects.wake.clone());
            core.set_offline(true);
            core.set_node_bus_sock(Some(sections.bridge.path().into()));
            core.set_a11y_mirror(true);
            core.open(&project, &target);
            Slot {
                pane: SectionPane::new(core, focus_handle),
                surface: SectionSurface::new(meta.surface_index),
                model: None,
                scope: (None, None),
                publish_seq: 0,
                revision: 0,
                waiting: None,
                retries: 0,
                pick: None,
                failure: None,
                hidden_at: None,
            }
        });
        if slot.scope != scope || slot.model.as_ref() != Some(&model) {
            let bump_epoch = slot.scope != scope
                || slot
                    .model
                    .as_ref()
                    .is_none_or(|old| !old.same_action_epoch(&model));
            let pub_seq = slot.publish_seq + 1;
            let rev = if bump_epoch {
                slot.revision + 1
            } else {
                slot.revision.max(1)
            };
            let data = serde_json::to_vec(&(pub_seq, rev, &model)).ok()?;
            // Avoid partial logs and truncated diagnostics. Keep the full native
            // list available for snapshots larger than a single packet.
            if data.len() > node_bus::MAX_PACKET_BYTES - 128 {
                sections.hide(name);
                return None;
            }
            sections.bus.lock().unwrap().publish(HOST, name, data, true);
            slot.scope = scope;
            slot.model = Some(model);
            slot.publish_seq = pub_seq;
            slot.revision = rev;
            slot.waiting = Some(Instant::now());
            slot.retries = 0;
            self.projects.wake.signal();
        }
        if !slot.pane.core.view().session.visible {
            slot.pane.core.set_visible(true);
        }
        slot.hidden_at = None;
        let vp = slot.pane.core.view().session.viewport;
        if (vp.width, vp.height, vp.scale) != (width, height, scale) {
            slot.pane.core.set_viewport(width, height, scale);
            self.projects.wake.signal();
        }
        slot.pane
            .core
            .set_appearance(true, window.theme(cx.app()).high_contrast);
        slot.pane.sync_focus(window);
        if !slot.live() {
            return None;
        }
        let source = slot.surface.image_source()?;
        let lens = |name: &'static str| -> PaneLens<Self> {
            Rc::new(move |this: &mut Self| this.slot(name).map(|s| &mut s.pane))
        };
        let intercept: KeyIntercept<Self> = Rc::new(move |this, e, win, cx| {
            preview::reserved(&e.keystroke).is_some()
                || (name == TOOLS
                    && this.rail.tab == RailTab::Problems
                    && this.rail_key(e, win, cx))
        });
        let el = div()
            .id(name)
            .w(px(w))
            .h(px(h))
            .flex_shrink_0()
            .overflow_hidden()
            .track_focus(&slot.pane.focus)
            .a11y_role(AccessibilityRole::Region)
            .a11y_name(meta.a11y_name)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev, win, cx| this.fix_section(name, ev, win, cx)),
            );
        let el = section_pane::forward_pointer(el, cx, lens(name), meta.floating);
        let mut el = section_pane::forward_keys(el, cx, lens(name), Some(intercept))
            .relative()
            .child(img(source).size_full());
        if let Some(tree) = slot.pane.core.a11y_tree() {
            let wb = cx.weak_entity();
            let click: A11yClick = Rc::new(move |app, at| {
                let _ = wb.update(app, |this, cx| {
                    if let Some(slot) = this.slot(name) {
                        slot.pane.click(at);
                    }
                    this.projects.wake.signal();
                    cx.notify();
                });
            });
            let (proxies, focused) = section_pane::a11y_proxies(name, &tree, click);
            el = el.children(proxies);
            if let Some(key) = focused {
                el = el.a11y_active_descendant(key);
            }
        }
        if meta.floating {
            el = el
                .occlude()
                .on_mouse_down(MouseButton::Middle, |_, w, _| w.stop_propagation());
        }
        Some(el)
    }

    fn slot(&mut self, name: &str) -> Option<&mut Slot> {
        self.sections.as_mut()?.slots.get_mut(name)
    }

    pub(super) fn fix_section(
        &mut self,
        name: &'static str,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.stop_propagation();
        let pos = local(window, ev.position);
        let meta = spec(name);
        let Some(s) = self.slot(name) else { return };
        let view = s.pane.core.view();
        let dir = view.target.unwrap().manifest.parent().unwrap().to_owned();
        let mut target = agent::preview_target(
            &view,
            pos,
            Bounds::new(Point::ZERO, window.current_dispatch_bounds().unwrap().size),
        );
        let file = meta.fix_file;
        target.app_context.push((
            "Workbench section".into(),
            format!(
                "Edit {file} in {}. Keep the section protocol. Workbench rebuilds just this worker on save. Leave the canvas project unchanged.",
                dir.display()
            ),
        ));
        if let Some((_, project)) = target
            .app_context
            .iter_mut()
            .find(|(key, _)| key == "Project")
        {
            *project = dir.display().to_string();
        }
        let frame = s.surface.current().filter(|_| s.live());
        // Section prompts must not inherit the selected canvas project's logs or instructions.
        let ctrl = self
            .agents
            .controllers
            .entry((dir.clone(), name.into()))
            .or_insert_with(|| {
                let config = FixHereConfig::for_t3_code(name, dir)
                    .default_use_worktree(false)
                    .transport(self.agents.transport.clone());
                cx.new_entity(|cx| FixHereController::new(config, cx))
            })
            .clone();
        let revision = ctrl.update(cx, |c, cx| {
            c.open_for_target(target, FixHereScope::App, window, cx);
            c.target_revision()
        });
        let slot = self.slot(name).unwrap();
        if let Some(frame) = frame {
            slot.pane.core.inspect_at(revision, pos);
            slot.pick = Some((ctrl.clone(), revision));
            if let Ok(job) =
                agent::spawn_shot(self.cfg.data_dir.join("shots"), frame, &self.projects.wake)
            {
                self.pending_shot = Some(agent::PendingShot {
                    job,
                    revision,
                    controller: ctrl,
                });
            }
        }
        cx.notify();
    }
}

impl Slot {
    fn live(&self) -> bool {
        let session = self.pane.core.view().session;
        self.retries < MAX_RETRIES && session.visible && session.active.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ui::workbench::{protocol, WorkbenchDeps},
        workbench::{template, WorkbenchConfig},
    };
    use gedk::{testing::TestApp, T3CodeTransport};
    use std::{fs, path::Path};

    #[test]
    fn sections_only_accept_actions_from_available_controls() {
        use super::super::protocol::{ArrangeKind, ChatRelease, Problem};
        let run = Model::Run(Run {
            running: false,
            paused: false,
        });
        assert!(run.allows(&Action::Rebuild));
        assert!(!run.allows(&Action::Pause));
        assert!(!run.allows(&Action::Step));
        assert!(!run.allows(&Action::Tab(RailTab::Log)));
        // Step only advances a paused app; a running app already ticks.
        let running = Model::Run(Run {
            running: true,
            paused: false,
        });
        assert!(running.allows(&Action::Pause));
        assert!(!running.allows(&Action::Step));
        let paused = Model::Run(Run {
            running: true,
            paused: true,
        });
        assert!(paused.allows(&Action::Pause));
        assert!(paused.allows(&Action::Step));

        let mut tools = Tools {
            detail: None,
            tab: RailTab::Problems,
            count: 2,
            errors: 1,
            last_ok: Some(false),
            selected: Some(1),
            log: Default::default(),
            inspect: Default::default(),
            problems: vec![Problem {
                index: 1,
                error: true,
                name: "error".into(),
                message: "unresolved".into(),
                location: None,
                detail: Some("details".into()),
            }],
        };
        let model = Model::Tools(Rc::new(tools.clone()));
        assert!(model.allows(&Action::Ask(1)));
        assert!(!model.allows(&Action::Ask(0)));
        assert!(!model.allows(&Action::Open(1)));
        assert!(!model.allows(&Action::Rebuild));
        tools.tab = RailTab::Log;
        let model = Model::Tools(Rc::new(tools));
        assert!(!model.allows(&Action::AskBuild));
        assert!(model.allows(&Action::Tab(RailTab::Inspect)));

        let mut chat = ChatModel {
            title: String::new(),
            subtitle: String::new(),
            scope: None,
            reach: String::new(),
            send_label: String::new(),
            placeholder: String::new(),
            views: Vec::new(),
            questions: Vec::new(),
            note: String::new(),
            can_new: false,
            target: None, preview: None,
            width: 352.,
            step: ChatStep::Target,
            release: None,
            design: 0,
            sample: 0,
            has_apps: false,
            occupied: false,
            preview_requested: false,
            supported: true,
            draft: String::new(),
            draft_epoch: 1,
            thread_status: String::new(),
            thread_active: false,
            thread_busy: false,
            can_stop: false,
            thread_failed: false,
            discovering: false,
            details_open: false,
            messages: Rc::default(),
        };
        assert!(!Model::Chat(Rc::new(chat.clone())).allows(&Action::ChatStep(ChatStep::Design)));
        assert!(Model::Chat(Rc::new(chat.clone()))
            .allows(&Action::ChatRelease(ChatRelease::DesktopApp { platform: Default::default() })));
        chat.release = Some(ChatRelease::DesktopApp { platform: Default::default() });
        assert!(Model::Chat(Rc::new(chat.clone())).allows(&Action::ChatStep(ChatStep::Design)));
        chat.step = ChatStep::Brief;
        assert!(!Model::Chat(Rc::new(chat.clone())).allows(&Action::ChatReview("   ".into())));
        assert!(Model::Chat(Rc::new(chat.clone())).allows(&Action::ChatReview("synth".into())));
        assert!(!Model::Chat(Rc::new(chat.clone())).allows(&Action::ChatBuild));
        chat.step = ChatStep::Thread;
        chat.thread_active = true;
        assert!(!Model::Chat(Rc::new(chat.clone())).allows(&Action::ChatStop));
        chat.can_stop = true;
        assert!(Model::Chat(Rc::new(chat.clone())).allows(&Action::ChatStop));

        // A view, a scope or a choice is only acted on while the chat shows it.
        let allows = |chat: &ChatModel, action| Model::Chat(Rc::new(chat.clone())).allows(&action);
        for action in [
            Action::ChatNew,
            Action::ChatEditApp,
            Action::ChatEditView("setlist".into()),
            Action::ChatChoose(0, 0),
            Action::ChatAnswer(0),
        ] {
            assert!(!allows(&chat, action.clone()), "{action:?}");
        }
        chat.can_new = true;
        chat.views = vec![protocol::ChatView {
            id: "setlist".into(),
            title: "Setlist".into(),
            purpose: String::new(),
            state: protocol::ViewState::Ready,
            map: Default::default(),
        }];
        chat.scope = Some(protocol::ChatScope { views: vec!["setlist".into()], ..Default::default() });
        chat.questions = vec![protocol::ChatQuestion {
            text: String::new(),
            choices: vec![protocol::ChatChoice { label: "Both".into(), detail: String::new(), picked: false }],
            submit: false,
        }];
        assert!(allows(&chat, Action::ChatNew));
        assert!(allows(&chat, Action::ChatEditApp));
        assert!(allows(&chat, Action::ChatEditView("setlist".into())));
        assert!(!allows(&chat, Action::ChatEditView("parts".into())));
        assert!(allows(&chat, Action::ChatChoose(0, 0)));
        assert!(!allows(&chat, Action::ChatChoose(0, 1)) && !allows(&chat, Action::ChatChoose(1, 0)));
        assert!(!allows(&chat, Action::ChatAnswer(0)), "one pick answers it");
        chat.questions[0].submit = true;
        assert!(allows(&chat, Action::ChatAnswer(0)));
        chat.scope = Some(protocol::ChatScope::default());
        assert!(!allows(&chat, Action::ChatEditApp), "the whole app is already in scope");

        let strip = Model::Strip(Rc::new(StripModel {
            app_name: None,
            editing: None,
            errors: 0,
            width: 1280.,
            single_row: true,
            chat_open: true,
            tools_open: false,
            menu: None,
            status: None,
            metrics: None,
            has_selected: false,
            preset_label: "Small".into(),
            scale_label: "1×".into(),
            zoom_pct: "100%".into(),
        }));
        assert!(strip.allows(&Action::StripToggleChat));
        assert!(!strip.allows(&Action::StripMenu {
            menu: StripMenu::Preset,
            left: 0.,
            top: 0.,
            right: 50.,
            bottom: 30.,
        }));
        assert!(strip.allows(&Action::StripMenu {
            menu: StripMenu::Apps,
            left: 0.,
            top: 0.,
            right: 50.,
            bottom: 30.,
        }));

        let hud = Model::Canvas(Rc::new(CanvasHudModel {
            vp_w: 900.,
            vp_h: 600.,
            panel: Some(CanvasPanel::Places),
            grid_snap: true,
            guides: true,
            minimap: false,
            has_selection: false,
            sections: vec!["One".into()],
            views: vec![],
            editor: None,
            map: None,
        }));
        assert!(hud.allows(&Action::CanvasStartPlace(CanvasPlaceKind::View)));
        assert!(!hud.allows(&Action::CanvasStartPlace(CanvasPlaceKind::Section)));
        assert!(hud.allows(&Action::CanvasRecallPlace(CanvasPlaceKind::Section, 0)));
        assert!(!hud.allows(&Action::CanvasRecallPlace(CanvasPlaceKind::Section, 1)));
        assert!(!hud.allows(&Action::CanvasPanTo { x: 0., y: 0. }));

        let sel = Model::Selection(SelectionModel {
            count: 2,
            narrow: false,
        });
        assert!(sel.allows(&Action::SelectionArrange(ArrangeKind::Left)));
        assert!(!sel.allows(&Action::SelectionArrange(ArrangeKind::Horizontal)));
        assert!(sel.allows(&Action::SelectionFit));
    }

    fn wait(win: &mut TestApp<Workbench>, seconds: u64, done: impl Fn(&Workbench, &App) -> bool) {
        let until = Instant::now() + Duration::from_secs(seconds);
        loop {
            win.update_root(|wb, cx| {
                if wb.drain(cx, true) {
                    cx.notify()
                }
            });
            win.force_draw();
            let wb = win.read_root();
            if done(wb, win.app()) {
                return;
            }
            assert!(
                !wb.last_build_failed(),
                "canvas failed: {:?} {:?}",
                wb.view().diagnostics,
                wb.view().build.stderr_tail
            );
            assert!(
                Instant::now() < until,
                "timeout: {} canvas: {:?} {:?} {:?}",
                wb.sections.as_ref().unwrap().telemetry(),
                wb.view().session.run,
                wb.view().notice,
                wb.view().build.stderr_tail
            );
            std::thread::sleep(Duration::from_millis(16));
        }
    }

    // Exercise real file watches and cold Cargo builds without touching a developer's sources.
    fn copy_sections(src: &Path, dest: &Path, gedk: &Path) {
        for file in [
            "worker.rs",
            "protocol.rs",
            "run/Cargo.toml",
            "run/src/lib.rs",
            "tools/Cargo.toml",
            "tools/src/lib.rs",
            "tools/src/view.rs",
            "chat/Cargo.toml",
            "chat/src/lib.rs",
            "chat/src/view.rs",
            "strip/Cargo.toml",
            "strip/src/lib.rs",
            "strip/src/view.rs",
            "canvas/Cargo.toml",
            "canvas/src/lib.rs",
            "canvas/src/view.rs",
            "selection/Cargo.toml",
            "selection/src/lib.rs",
            "selection/src/view.rs",
        ] {
            let path = dest.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::copy(src.join("sections").join(file), path).unwrap();
        }
        std::os::unix::fs::symlink(src.join("src"), dest.parent().unwrap().join("src")).unwrap();
        fs::write(
            dest.join("Cargo.toml"),
            format!(
                r#"[workspace]
members=["run","tools","chat","strip","canvas","selection"]
resolver="2"
[workspace.package]
version="0.1.0"
license="MIT"
[workspace.dependencies]
gedk={{path={gedk:?}}}
serde={{version="1",features=["derive"]}}
serde_json="1"
"#
            ),
        )
        .unwrap();
    }

    #[test]
    #[ignore = "build the gedk binary first, then run this real worker and Cargo watch test"]
    fn workbench_reloads_only_the_edited_section() {
        let temp = tempfile::tempdir().unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR"));
        let gedk = src.join("../gedk").canonicalize().unwrap();
        let root = temp.path().join("sections");
        copy_sections(src, &root, &gedk);
        let manifest =
            template::create_sandbox_app(&temp.path().join("canvas"), "canvas", &gedk).unwrap();
        let manifest2 =
            template::create_sandbox_app(&temp.path().join("canvas2"), "canvas2", &gedk).unwrap();
        let mut cfg = WorkbenchConfig::for_desk(temp.path());
        cfg.worker_exe = std::env::current_exe()
            .unwrap()
            .ancestors()
            .map(|p| p.join("gedk"))
            .find(|p| p.is_file())
            .expect("cargo build -p gedk-workbench --bin gedk");
        cfg.cache_dir = temp.path().join("cache");
        let mut win = TestApp::open_window(1400., 760., |app| {
            app.new_entity(|cx| {
                let mut wb = Workbench::new(
                    WorkbenchDeps {
                        cfg,
                        transport: Arc::new(T3CodeTransport::new("t3")),
                        default_workspace: None,
                    },
                    cx,
                );
                wb.on_enter(cx);
                wb.sections = Some(Sections::new(root.clone(), wb.projects.wake.clone()).unwrap());
                wb.open_sandbox_on_canvas(&manifest);
                wb.add_project(manifest2.parent().unwrap());
                wb.tools_open = true;
                wb
            })
        });
        let slot = |wb: &Workbench, name: &str| {
            wb.sections.as_ref().unwrap().slots[name]
                .pane
                .core
                .view()
                .session
                .active
        };
        let active_sections = [RUN, TOOLS, CHAT, STRIP, CANVAS];
        wait(&mut win, 240, |wb, _| {
            wb.view().session.active.is_some()
                && wb.visible_frame_refs().len() >= 2
                && active_sections.iter().all(|key| {
                    wb.sections
                        .as_ref()
                        .unwrap()
                        .slots
                        .get(key)
                        .is_some_and(|s| s.surface.current().is_some() && s.waiting.is_none())
                })
        });
        // Select both frames so the 6th worker (Selection toolbar) mounts on demand too.
        win.update_root(|wb, cx| {
            wb.select_all_visible();
            wb.fit_all();
            if wb.canvas.frames.len() >= 2 {
                wb.canvas.frames[1].y += 24.;
            }
            cx.notify();
        });
        wait(&mut win, 120, |wb, _| {
            wb.sections
                .as_ref()
                .unwrap()
                .slots
                .get(SELECTION)
                .is_some_and(|s| s.surface.current().is_some() && s.waiting.is_none())
        });

        let canvas = win.read_root().view().session.active;
        let canvas_build = win.read_root().view().build.gen;
        let run = slot(win.read_root(), RUN);
        let tools = slot(win.read_root(), TOOLS);
        let chat_id = slot(win.read_root(), CHAT);
        let strip_id = slot(win.read_root(), STRIP);
        let hud_id = slot(win.read_root(), CANVAS);
        let sel_id = slot(win.read_root(), SELECTION);

        // A delayed Pause from a previous revision must not affect this selection.
        win.update_root(|wb, _| {
            let sections = wb.sections.as_mut().unwrap();
            let stale = sections.slots[RUN].revision - 1;
            sections.pending.push((RUN, stale, Action::Pause));
        });
        win.force_draw();
        assert!(!win.read_root().view().session.paused);

        // 1. Run controls worker: Pause the canvas app.
        let controls = win.find_by_name("Run controls").unwrap().bounds.origin;
        win.click_at(controls.x.0 + 32., controls.y.0 + 14.);
        wait(&mut win, 5, |wb, _| wb.view().session.paused);

        // Assistive technology reads the worker's own controls inside its region, and a
        // screen reader's Click on one reaches the worker.
        let mirrored = |label: &'static str| {
            move |wb: &Workbench, _: &App| {
                wb.sections.as_ref().unwrap().slots[RUN]
                    .pane
                    .core
                    .a11y_tree()
                    .is_some_and(|t| t.iter().any(|n| n.name.as_deref() == Some(label)))
            }
        };
        wait(&mut win, 5, mirrored("Resume the module (F7)"));
        win.force_draw();
        let region = win.find_by_name("Run controls").unwrap();
        let resume = win.find_by_name("Resume the module (F7)").unwrap();
        assert_eq!(resume.role, AccessibilityRole::Button);
        assert_eq!(resume.parent_key, Some(region.key));
        let (x, y) = resume.center();
        assert!(region.bounds.contains(point(px(x), px(y))));
        assert!(win.find_by_name("Step 1/60 s (Shift+F7)").is_some());
        assert!(win.a11y_click_by_name("Resume the module (F7)"));
        wait(&mut win, 5, |wb, _| !wb.view().session.paused);
        wait(&mut win, 5, mirrored("Pause the module (F7)"));
        win.force_draw();
        assert!(win.a11y_click_by_name("Pause the module (F7)"));
        wait(&mut win, 5, |wb, _| wb.view().session.paused);

        // 2. Top strip worker: click Actions to open the host-anchored dropdown menu.
        let strip_bounds = win.find_by_name("Workbench strip").unwrap().bounds;
        win.click_at(
            strip_bounds.origin.x.0 + 105.,
            strip_bounds.origin.y.0 + 20.,
        );
        wait(&mut win, 5, |wb, _| wb.menu == Some(Menu::Actions));
        win.update_root(|wb, cx| {
            wb.menu = None;
            cx.notify();
        });
        win.force_draw();

        // 3. Selection toolbar worker: click Align top to align both selected frames.
        let sel_bounds = win.find_by_name("Selection tools").unwrap().bounds;
        // Align top is the 4th icon (index 3), right after the "2 selected" caption (~82px + 3*30 + 15).
        win.click_at(sel_bounds.origin.x.0 + 190., sel_bounds.origin.y.0 + 19.);
        wait(&mut win, 5, |wb, _| {
            wb.canvas.frames.len() >= 2 && wb.canvas.frames[0].y == wb.canvas.frames[1].y
        });

        // 4. Tools worker: switch to Log and verify Fix Right Here targets tools/Log.
        let pane = win.find_by_name("Build details").unwrap().bounds.origin;
        win.click_at(pane.x.0 + 101., pane.y.0 + 16.);
        wait(&mut win, 5, |wb, _| wb.rail.tab == RailTab::Log);
        win.right_click_at(pane.x.0 + 101., pane.y.0 + 16.);
        let ctrl = win
            .read_root()
            .fix_here_open(win.app())
            .expect("section Fix Right Here");
        assert_eq!(
            ctrl.read(win.app()).config().project_root,
            root.join("tools")
        );
        wait(&mut win, 5, |wb, _| {
            wb.sections.as_ref().unwrap().slots[TOOLS].pick.is_none()
        });
        assert_eq!(
            ctrl.read(win.app()).active_target().name.as_deref(),
            Some("Log")
        );
        ctrl.update(win.app_mut(), |c, cx| c.close(cx));

        // 5. Chat worker: type a draft in Brief step, verify live text sync, and verify Fix Right Here.
        win.update_root(|wb, cx| {
            wb.chat.release = Some(crate::workbench::canvas::ReleaseTarget::DesktopApp { platform: Default::default() });
            wb.chat.step = chat::Step::Brief;
            wb.chat.preview_requested = false;
            cx.notify();
        });
        wait(&mut win, 5, |wb, _| {
            wb.sections.as_ref().unwrap().slots[CHAT].waiting.is_none()
        });
        let chat_bounds = win.find_by_name("App conversation").unwrap().bounds;
        // Click into the multiline TextArea in the bottom composer and type text.
        win.click_at(
            chat_bounds.origin.x.0 + 120.,
            chat_bounds.origin.y.0 + chat_bounds.size.height.0 - 90.,
        );
        win.type_text("drum machine");
        wait(&mut win, 5, |wb, app| {
            wb.chat.draft.read(app).text() == "drum machine"
        });
        win.right_click_at(chat_bounds.origin.x.0 + 60., chat_bounds.origin.y.0 + 24.);
        let chat_ctrl = win
            .read_root()
            .fix_here_open(win.app())
            .expect("chat Fix Right Here");
        assert_eq!(
            chat_ctrl.read(win.app()).config().project_root,
            root.join("chat")
        );
        chat_ctrl.update(win.app_mut(), |c, cx| c.close(cx));

        // 6. Canvas HUD worker: click Canvas dock button to open Canvas options over the bus.
        let hud_bounds = win.find_by_name("Canvas controls").unwrap().bounds;
        win.click_at(
            hud_bounds.origin.x.0 + 38.,
            hud_bounds.origin.y.0 + hud_bounds.size.height.0 - 18.,
        );
        wait(&mut win, 5, |wb, _| wb.canvas_tools.panel.is_some());

        // Break Tools with a compile error; last good build must stay live.
        let path = root.join("tools/src/view.rs");
        let old = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("{old}\ncompile_error!(\"broken edit\");\n")).unwrap();
        wait(&mut win, 30, |wb, _| {
            wb.sections.as_ref().unwrap().slots[TOOLS]
                .pane
                .core
                .view()
                .build
                .last
                .as_ref()
                .is_some_and(|b| !b.ok)
        });
        assert_eq!(slot(win.read_root(), TOOLS), tools);

        // Repair Tools; ONLY Tools must swap workers, leaving the other 5 sections and canvas intact.
        fs::write(
            &path,
            old.replace("TEXT.bold(), label", r#"TEXT.bold(), format!("{label}!")"#),
        )
        .unwrap();
        wait(&mut win, 60, |wb, _| {
            slot(wb, TOOLS).is_some() && slot(wb, TOOLS) != tools
        });
        let wb = win.read_root();
        assert_eq!(slot(wb, RUN), run);
        assert_eq!(slot(wb, CHAT), chat_id);
        assert_eq!(slot(wb, STRIP), strip_id);
        assert_eq!(slot(wb, CANVAS), hud_id);
        assert_eq!(slot(wb, SELECTION), sel_id);
        assert_eq!(wb.chat.draft.read(win.app()).text(), "drum machine");
        assert_eq!(
            wb.sections.as_ref().unwrap().slots[RUN]
                .pane
                .core
                .view()
                .build
                .gen,
            1
        );
        assert_eq!(wb.view().build.gen, canvas_build);
        assert_eq!(wb.view().session.active, canvas);
        assert!(wb.view().session.paused);
        assert_eq!(wb.rail.tab, RailTab::Log);

        // Now edit Chat while a draft is in progress; only Chat must swap workers,
        // and the typed draft must survive the reload and remain submittable.
        let tools_reloaded = slot(win.read_root(), TOOLS);
        let chat_path = root.join("chat/src/view.rs");
        let chat_old = fs::read_to_string(&chat_path).unwrap();
        fs::write(
            &chat_path,
            chat_old.replace("\"What do you want to build?\"", "\"What shall we build?\""),
        )
        .unwrap();
        wait(&mut win, 60, |wb, _| {
            slot(wb, CHAT).is_some() && slot(wb, CHAT) != chat_id
        });
        let wb = win.read_root();
        assert_eq!(slot(wb, RUN), run);
        assert_eq!(slot(wb, TOOLS), tools_reloaded);
        assert_eq!(slot(wb, STRIP), strip_id);
        assert_eq!(slot(wb, CANVAS), hud_id);
        assert_eq!(slot(wb, SELECTION), sel_id);
        assert_eq!(wb.view().build.gen, canvas_build);
        assert_eq!(wb.view().session.active, canvas);
        assert_eq!(wb.chat.draft.read(win.app()).text(), "drum machine");
        // Replaying setup hides the worker panes. On return the same draft must still submit.
        win.update_root(Workbench::show_welcome);
        assert!(win.find_by_name("App conversation").is_none());
        assert!(win.click_by_name("Take the tour"));
        assert!(win.click_by_name("Skip tutorial"));
        wait(&mut win, 5, |wb, _| {
            wb.sections.as_ref().unwrap().slots[CHAT].waiting.is_none()
                && wb.sections.as_ref().unwrap().slots[RUN].waiting.is_none()
        });
        assert_eq!(win.read_root().chat.draft.read(win.app()).text(), "drum machine");
        assert_eq!(win.read_root().view().session.active, canvas);

        // Click Review on the newly reloaded Chat worker to prove the restored draft submits.
        win.click_at(
            chat_bounds.origin.x.0 + chat_bounds.size.width.0 - 48.,
            chat_bounds.origin.y.0 + chat_bounds.size.height.0 - 28.,
        );
        wait(&mut win, 5, |wb, _| wb.chat.step_kind() == ChatStep::Review);

        win.click_at(controls.x.0 + 32., controls.y.0 + 14.);
        wait(&mut win, 5, |wb, _| !wb.view().session.paused);

        // A hidden section gives back its worker process and starts again when shown.
        win.update_root(|wb, cx| {
            wb.sections.as_mut().unwrap().park_after = Duration::from_secs(1);
            wb.tools_open = false;
            cx.notify();
        });
        wait(&mut win, 10, |wb, _| {
            !wb.sections.as_ref().unwrap().slots.contains_key(TOOLS)
        });
        assert_eq!(slot(win.read_root(), STRIP), strip_id);
        win.update_root(|wb, cx| {
            wb.tools_open = true;
            cx.notify();
        });
        wait(&mut win, 60, |wb, _| {
            wb.sections
                .as_ref()
                .unwrap()
                .slots
                .get(TOOLS)
                .is_some_and(Slot::live)
        });
        win.update_root(|wb, _| wb.shutdown());
    }
}
