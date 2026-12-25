//! One canvas per app: placing its views, following the agent that builds them, and taking a
//! picture of each view while nobody is using one.
//!
//! Only one view runs at a time. While a view is selected that is the one. While none is, the
//! app as a whole is being edited, so the Workbench runs each view that has no current picture
//! in turn, holds its picture, and moves on. Selecting a view always wins over that queue.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use gedk::prelude::*;

use super::protocol::{MapCells, ViewState};
use super::scope::{self, Scope};
use super::{agent, chat, GhostPhase, PendingBuild, Workbench, NEW_APP_POLL};
use crate::workbench::canvas::{self, AppKey, CanvasRect};
use crate::workbench::project::{readable_name, AppPlan, Preset, ViewSpec};
use crate::workbench::session::RunState;
use crate::workbench::surface;

/// How long a view may draw at another size before its picture is taken as it is.
const UNSIZED: Duration = Duration::from_secs(4);
/// How long a view runs before its picture is taken, so fonts and first animations settle.
const SETTLE: Duration = Duration::from_millis(300);
/// The most files compared to tell what a run changed. An app past this reports nothing.
const MAX_FILES: usize = 2_000;

type Files = HashMap<PathBuf, (u64, Option<SystemTime>)>;

/// An agent run on one app canvas.
struct Run {
    last_discover: Instant,
    /// The app's source files when the run started, or `None` when it did not exist yet.
    before: Option<Files>,
}

/// What a run about some of the views did to the rest of the app.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Aftermath {
    pub scope: Scope,
    /// Views outside the scope whose own files changed, by id.
    pub views: Vec<String>,
    /// Changed files no single view owns, relative to the crate.
    pub shared: Vec<PathBuf>,
}

/// The view being run for its picture.
struct Capture {
    key: AppKey,
    /// When its newest build first drew.
    drew: Option<Instant>,
    /// When it first drew at the size its frame asks for.
    settled: Option<Instant>,
}

/// What the Workbench knows about its app canvases that is not worth saving.
#[derive(Default)]
pub(super) struct AppState {
    /// Runs in progress, by canvas id.
    runs: HashMap<String, Run>,
    /// What the last scoped run did, by canvas id.
    aftermath: HashMap<String, Aftermath>,
    /// Views whose picture is older than their code.
    stale: HashSet<AppKey>,
    /// Views that could not be built or run for a picture. Cleared when a run ends.
    failed: HashSet<AppKey>,
    /// Scopes that an answer widened, by canvas id, with the count of scoped messages then. A
    /// later message has a scope of its own.
    widened: HashMap<String, (usize, Scope)>,
    capture: Option<Capture>,
    /// Set on a canvas from an earlier session until a view is selected or an agent starts work.
    /// Reopening the Workbench must not start a worker, so an app of one view waits for a click.
    pub resting: bool,
    /// The camera last set to fit an app, so growing plans refit until someone moves it.
    fitted: Option<canvas::Camera>,
}

/// Whether a file under crate directory `dir` was written after `picture` was. A picture that
/// cannot be compared counts as old, since taking it again costs less than showing a wrong one.
pub(super) fn predates_source(picture: &Path, dir: &Path) -> bool {
    let taken = std::fs::metadata(picture).and_then(|m| m.modified()).ok();
    source_files(dir)
        .and_then(|files| files.into_values().map(|(_, time)| time).max().flatten())
        .is_none_or(|changed| taken.is_none_or(|taken| taken < changed))
}

/// Reads the size and time of every source file under crate directory `dir`.
fn source_files(dir: &Path) -> Option<Files> {
    let mut files = Files::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(next) = dirs.pop() {
        for entry in std::fs::read_dir(&next).ok()?.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                if name != "target" && !name.to_string_lossy().starts_with('.') {
                    dirs.push(path);
                }
            } else if let Ok(relative) = path.strip_prefix(dir) {
                files.insert(relative.to_path_buf(), (meta.len(), meta.modified().ok()));
            }
            if files.len() > MAX_FILES {
                return None;
            }
        }
    }
    Some(files)
}

fn changed_files(before: &Files, after: &Files) -> Vec<PathBuf> {
    let mut changed: Vec<PathBuf> = after
        .iter()
        .filter(|(path, stamp)| before.get(*path) != Some(stamp))
        .map(|(path, _)| path.clone())
        .chain(before.keys().filter(|p| !after.contains_key(*p)).cloned())
        .collect();
    changed.sort();
    changed
}

/// Returns whether `file` holds the code of `view`: `src/views/setlist.rs` or anything in
/// `src/views/setlist/` for `crate::views::setlist::Setlist`.
fn owns(view: &ViewSpec, file: &Path) -> bool {
    let Some(panel) = &view.panel else {
        return false;
    };
    let mut parts: Vec<&str> = panel.split("::").map(str::trim).collect();
    parts.pop();
    if parts.len() < 2 {
        return false;
    }
    let module: PathBuf = std::iter::once("src")
        .chain(parts[1..].iter().copied())
        .collect();
    file == module.with_extension("rs") || file.starts_with(&module)
}

/// Sorts what a run changed into views and shared code. Wiring that no view draws, such as the
/// module list and the standalone window, counts as neither.
fn aftermath(plan: &AppPlan, scope: Scope, changed: &[PathBuf]) -> Aftermath {
    const WIRING: [&str; 5] = [
        "src/lib.rs",
        "src/views.rs",
        "src/views/mod.rs",
        "src/app.rs",
        "src/main.rs",
    ];
    let views = plan
        .views
        .iter()
        .filter(|v| !scope.covers(&v.id) && changed.iter().any(|f| owns(v, f)))
        .map(|v| v.id.clone())
        .collect();
    let shared = changed
        .iter()
        .filter(|f| f.starts_with("src") && !WIRING.iter().any(|w| f.as_path() == Path::new(w)))
        .filter(|f| !plan.views.iter().any(|v| owns(v, f)))
        .cloned()
        .collect();
    Aftermath {
        scope,
        views,
        shared,
    }
}

impl Workbench {
    /// Returns the id of the app canvas being shown.
    pub(super) fn current_canvas(&self) -> Option<&str> {
        self.canvas.current_app().map(|a| a.id.as_str())
    }

    /// Returns the declared views of the app being shown, or `None` on the shared canvas and
    /// for an app that is one whole view.
    pub(super) fn current_plan(&self) -> Option<&AppPlan> {
        self.plan_of(self.canvas.current_app()?)
    }

    pub(super) fn plan_of(&self, app: &canvas::AppCanvas) -> Option<&AppPlan> {
        self.projects
            .discovery_for_workspace(app.workspace.as_deref()?)?
            .app(app.package.as_deref()?)
    }

    /// Returns the declared view `key` names.
    pub(super) fn view_spec(&self, key: &AppKey) -> Option<&ViewSpec> {
        self.projects
            .discovery_for_workspace(&key.workspace)?
            .app(&key.package)?
            .view(key.view.as_deref()?)
    }

    /// Returns the name people see for `key`: the view's title, or the package.
    pub(super) fn title_of(&self, key: &AppKey) -> String {
        match (&key.view, self.view_spec(key)) {
            (_, Some(view)) => view.title.clone(),
            (Some(view), None) => readable_name(view),
            (None, None) => key.package.clone(),
        }
    }

    /// Returns what the next chat message is about.
    pub(super) fn edit_scope(&self) -> Scope {
        let Some(plan) = self.current_plan().filter(|p| p.views.len() > 1) else {
            return Scope::App;
        };
        let selected = self.canvas.selection_keys();
        let views: Vec<String> = plan
            .views
            .iter()
            .filter(|v| selected.iter().any(|k| k.view.as_ref() == Some(&v.id)))
            .map(|v| v.id.clone())
            .collect();
        if views.is_empty() {
            Scope::App
        } else {
            Scope::Views(views)
        }
    }

    /// Whether the canvas shows an app that is one view, which stays the one being edited:
    /// there is no whole to go back to.
    pub(super) fn is_one_view(&self) -> bool {
        self.canvas.current_app().is_some_and(|a| a.package.is_some())
            && self.current_plan().is_none_or(|p| p.views.len() < 2)
    }

    /// Selects declared view `id` of the app being shown and brings it into view.
    pub(super) fn edit_view(&mut self, id: &str) {
        let Some((app, plan)) = self.canvas.current_app().zip(self.current_plan()) else {
            return;
        };
        let (Some(ws), Some(_)) = (&app.workspace, plan.view(id)) else {
            return;
        };
        let key = AppKey::of_view(ws, &plan.package, id);
        self.canvas.restore_to_canvas(&key);
        self.select_app(key, true);
    }

    /// Returns what the run of app canvas `id` may change: the scope of the message it works on,
    /// and any views an answer added to it since.
    pub(super) fn run_scope(&self, id: Option<&str>, c: &FixHereController) -> Scope {
        id.and_then(|id| self.apps.widened.get(id))
            .filter(|(count, _)| *count == chat::scoped_messages(c))
            .map_or_else(|| chat::running_scope(c), |(_, scope)| scope.clone())
    }

    /// Adds the views that `answer` names to what the run may change. An agent that asks with
    /// its own question tool gets the answer as is, so no message says that they were approved.
    pub(super) fn widen_scope(&mut self, answer: &str, cx: &App) {
        let (Some(app), Some(plan)) = (self.canvas.current_app(), self.current_plan()) else {
            return;
        };
        let Some(controller) = self.chat.controller() else {
            return;
        };
        let c = controller.read(cx);
        let Scope::Views(mut views) = self.run_scope(Some(&app.id), c) else {
            return;
        };
        for view in scope::named_views(answer, plan) {
            if !views.contains(&view) {
                views.push(view);
            }
        }
        let widened = (chat::scoped_messages(c), Scope::Views(views));
        let id = app.id.clone();
        self.apps.widened.insert(id, widened);
        self.slow_dirty = true;
    }

    /// Whether the picture of `key` is known to be older than its code.
    pub(super) fn is_stale(&self, key: &AppKey) -> bool {
        self.apps.stale.contains(key)
    }

    /// Shows app canvas `id`, or the shared canvas for `None`.
    pub(super) fn show_canvas(&mut self, id: Option<&str>) {
        if self.current_canvas() == id {
            return;
        }
        self.capture_open_frame_for_hold();
        self.release_all_buttons();
        self.preview.gesture = Default::default();
        self.resize_zoom = None;
        self.apps.fitted = None;
        self.apps.resting = false;
        // A layout can only be undone on the canvas it was changed on.
        self.canvas_undo.clear();
        self.canvas_redo.clear();
        self.canvas_tools = Default::default();
        self.context_menu = None;
        self.empty_menu = None;
        self.canvas.show(id);
        self.canvas_dirty = true;
        self.slow_dirty = true;
        if self.canvas.camera == canvas::Camera::default() {
            self.fit_views();
        }
    }

    /// Shows the canvas `key` sits on.
    pub(super) fn show_canvas_of(&mut self, key: &AppKey) {
        if !self.canvas.shows(&key.workspace, &key.package) {
            let id = self
                .canvas
                .app_of(&key.workspace, &key.package)
                .map(|a| a.id.clone());
            self.show_canvas(id.as_deref());
        }
    }

    /// Opens an empty canvas for an app that does not exist yet.
    pub(super) fn new_app_canvas(&mut self) {
        let building = self.shown_ghost().is_some();
        if !building && self.canvas.current_app().is_some_and(|a| a.is_blank()) {
            return;
        }
        let id = self.canvas.add_app("Untitled app");
        self.show_canvas(Some(&id));
    }

    /// Starts the setup of a new app. It covers the apps of the shared canvas, which stay a click
    /// away, but an app's own canvas is left for an empty one.
    pub(super) fn start_new_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.planning_an_app() {
            self.discard_build();
        }
        if self.current_canvas().is_some() {
            self.new_app_canvas();
        }
        self.sync_chat(cx);
        if self.current_canvas().is_none() {
            self.chat.start_over(true, cx);
            // The selected app keeps its chat from taking the setup's place.
            self.chat.bound = self.canvas.selected.clone();
        }
        self.focus_chat(window, cx);
    }

    /// Gives up on an app that was asked for but never appeared, and on its canvas.
    pub(super) fn discard_build(&mut self) {
        if let Some(ghost) = self.ghost.take() {
            if self.current_canvas() == Some(ghost.canvas.as_str()) {
                self.show_canvas(None);
            }
            self.canvas.drop_app(&ghost.canvas);
            self.canvas_dirty = true;
            self.slow_dirty = true;
        }
    }

    /// Fits everything on the canvas being shown, and remembers the camera so a growing plan
    /// can fit again until someone moves it.
    pub(super) fn fit_views(&mut self) {
        let mut rects: Vec<CanvasRect> = self
            .visible_frames()
            .iter()
            .map(canvas::FrameRecord::canvas_rect)
            .collect();
        rects.extend(self.shown_ghost().map(|g| {
            canvas::frame_canvas_rect(g.pos.0, g.pos.1, self.placeholder_preset())
        }));
        if rects.is_empty() {
            return;
        }
        let vp = self.canvas_viewport();
        self.needs_initial_fit = false;
        self.canvas.camera.fit_all(&rects, vp, canvas::FIT_MARGIN);
        self.apps.fitted = Some(self.canvas.camera);
        self.canvas_dirty = true;
    }

    /// Fits again after the pane changed size, unless someone moved the camera since.
    pub(super) fn refit_views(&mut self) -> bool {
        let untouched = self.canvas.selected.is_none()
            && self.current_canvas().is_some()
            && self.apps.fitted == Some(self.canvas.camera);
        if untouched {
            self.fit_views();
        }
        untouched
    }

    /// Returns the placeholder of the app being built, while its canvas is shown.
    pub(super) fn shown_ghost(&self) -> Option<&PendingBuild> {
        self.ghost
            .as_ref()
            .filter(|g| self.current_canvas() == Some(g.canvas.as_str()))
    }

    /// Returns the size new views of the app being shown take on its canvas.
    pub(super) fn placeholder_preset(&self) -> Preset {
        Preset::for_target(self.canvas.current_app().and_then(|a| a.release_target))
    }

    /// Whether an app that was asked for has not shown its first view yet.
    pub(super) fn planning_an_app(&self) -> bool {
        self.ghost
            .as_ref()
            .is_some_and(|g| g.phase == GhostPhase::Building)
    }

    /// Whether such an app sits on another canvas. Only one can be asked for at a time.
    pub(super) fn building_elsewhere(&self) -> bool {
        self.planning_an_app() && self.shown_ghost().is_none()
    }

    /// Gives the frame of `key` the size its app reported. The views of one app open at the same
    /// size, so those still as they were placed follow it and keep their slots.
    pub(super) fn resize_views(&mut self, key: &AppKey, from: Preset, to: Preset) {
        if let Some(frame) = self.canvas.frame_mut(key) {
            frame.preset = to;
        }
        let Some(plan) = key.view.as_ref().and_then(|_| {
            self.projects
                .discovery_for_workspace(&key.workspace)?
                .app(&key.package)
        }) else {
            return;
        };
        let count = plan.views.len();
        let views: Vec<AppKey> = plan
            .views
            .iter()
            .map(|v| AppKey::of_view(&key.workspace, &key.package, &v.id))
            .collect();
        for (index, view) in views.iter().enumerate() {
            let Some(frame) = self.canvas.frame_mut(view) else {
                continue;
            };
            if frame.preset == from {
                frame.preset = to;
            }
            if frame.preset == to && (frame.x, frame.y) == canvas::view_slot(index, count, from) {
                (frame.x, frame.y) = canvas::view_slot(index, count, to);
            }
        }
        self.refit_views();
    }

    /// Ties the app that was asked for on canvas `id` to its new `package`.
    pub(super) fn bind_app(&mut self, id: &str, workspace: &Path, package: &str) {
        let name = self
            .projects
            .discovery_for_workspace(workspace)
            .and_then(|d| d.app(package))
            .map_or_else(|| readable_name(package), |plan| plan.title.clone());
        if let Some(app) = self.canvas.app_mut(id) {
            app.name = name;
            app.workspace = Some(workspace.to_path_buf());
            app.package = Some(package.to_owned());
            app.existing = Vec::new();
        }
        self.canvas_dirty = true;
    }

    /// Gives every app that declares its views a canvas, and every declared view a place on it.
    /// Returns whether anything changed.
    pub(super) fn sync_app_canvases(&mut self) -> bool {
        let plans: Vec<(PathBuf, AppPlan)> = self
            .projects
            .slots
            .iter()
            .filter_map(|s| s.current.as_ref())
            .flat_map(|d| {
                d.apps
                    .iter()
                    .map(|plan| (d.workspace_root.clone(), plan.clone()))
            })
            .collect();
        let mut changed = false;
        for (workspace, plan) in plans {
            let id = match self.canvas.app_of(&workspace, &plan.package) {
                Some(app) => app.id.clone(),
                None => {
                    let id = self.canvas.add_app(plan.title.clone());
                    self.bind_app(&id, &workspace, &plan.package);
                    changed = true;
                    id
                }
            };
            let Some(app) = self.canvas.app_mut(&id) else {
                continue;
            };
            if app.name != plan.title {
                app.name.clone_from(&plan.title);
                changed = true;
            }
            let (design, release) = (app.design_system.clone(), app.release_target);
            let key = |view: &str| AppKey::of_view(&workspace, &plan.package, view);
            let count = plan.views.len();
            // A view placed before says how large this app's window is.
            let preset = plan
                .views
                .iter()
                .filter_map(|v| self.canvas.frame(&key(&v.id)))
                .map(|f| f.preset)
                .find(|p| matches!(p, Preset::App(..) | Preset::Live(_)))
                .unwrap_or_else(|| Preset::for_target(release));
            let mut taken: Vec<CanvasRect> = plan
                .views
                .iter()
                .filter_map(|v| self.canvas.frame(&key(&v.id)))
                .map(canvas::FrameRecord::canvas_rect)
                .collect();
            let mut grew = false;
            for (index, view) in plan.views.iter().enumerate() {
                let key = key(&view.id);
                if self.canvas.frame(&key).is_some() {
                    continue;
                }
                // The first slot from its own that nothing was moved into.
                let spot = (index..index + 4 * count + 4)
                    .map(|slot| canvas::view_slot(slot, count, preset))
                    .map(|(x, y)| canvas::frame_canvas_rect(x, y, preset))
                    .find(|rect| !taken.iter().any(|t| rect.overlaps_with_gap(*t, 0.)));
                let (x, y) = spot.map_or_else(
                    || canvas::view_slot(index, count, preset),
                    |rect| (rect.x, rect.y),
                );
                self.canvas.place_frame_at(&key, x, y, preset, 1.0);
                if let Some(frame) = self.canvas.frame_mut(&key) {
                    frame.design_system.clone_from(&design);
                    frame.release_target = release;
                    taken.push(frame.canvas_rect());
                }
                grew = true;
            }
            changed |= grew;
            let shown = self.current_canvas() == Some(id.as_str());
            if grew && shown {
                let camera = self.canvas.camera;
                if self.apps.fitted.is_none_or(|fitted| fitted == camera) {
                    self.fit_views();
                }
            }
            // An app of one view has no whole to edit apart from it, so that view is live.
            if shown && !self.apps.resting && self.canvas.selected.is_none() {
                if let [only] = plan.views.as_slice() {
                    let key = key(&only.id);
                    if only.panel.is_some() && !self.canvas.is_removed(&key) {
                        self.canvas.select_only(key);
                        changed = true;
                    }
                }
            }
            // A view that left the plan can no longer be the one being edited.
            if shown {
                let selection = self.canvas.selection_keys();
                let planned = |k: &AppKey| k.view.as_deref().is_some_and(|v| plan.view(v).is_some());
                if !selection.iter().all(planned) {
                    let primary = self.canvas.selected.clone().filter(planned);
                    let left = selection.into_iter().filter(planned).collect();
                    self.canvas.replace_selection(left, primary);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Restores the placeholder of an app that was still being planned when the Workbench
    /// closed, so its first view lands on the canvas it was asked for on.
    pub(super) fn resume_build(&mut self, cx: &mut Context<Self>) {
        if self.ghost.is_some() || !self.supported {
            return;
        }
        let Some((id, workspace, thread, existing, preset)) =
            self.canvas.apps.iter().find_map(|a| {
                let waiting = a.package.is_none();
                let (ws, thread) = (a.workspace.clone()?, a.thread.clone()?);
                let preset = Preset::for_target(a.release_target);
                waiting.then(|| (a.id.clone(), ws, thread, a.existing.clone(), preset))
            })
        else {
            return;
        };
        let controller = self.canvas_controller(&id, &workspace, cx);
        if controller.read(cx).thread_id().is_none() {
            controller.update(cx, |c, cx| {
                c.restore_thread_session(thread, FixHereScope::App, false, cx);
            });
        }
        self.ghost = Some(PendingBuild {
            canvas: id,
            workspace,
            pos: canvas::view_slot(0, 1, preset),
            existing_packages: existing.into_iter().collect(),
            phase: GhostPhase::Building,
            last_discover: Instant::now(),
            final_check_done: false,
            phase_locked_for_test: false,
            controller,
        });
    }

    /// Returns the conversation of app canvas `id`.
    pub(super) fn canvas_controller(
        &mut self,
        id: &str,
        workspace: &Path,
        cx: &mut Context<Self>,
    ) -> Entity<FixHereController> {
        let ok_dir = self
            .projects
            .discovery_for_workspace(workspace)
            .and_then(|d| d.ok_dir.clone())
            .or_else(gedk::default_gedk_source_dir);
        self.agents
            .controller_for_canvas(workspace.to_path_buf(), id, ok_dir, cx.app_mut())
    }

    /// Points the chat at the canvas being shown: the app's conversation, or the new-app setup
    /// on an empty canvas and on the shared one.
    pub(super) fn sync_chat(&mut self, cx: &mut Context<Self>) {
        let shown = self.current_canvas().map(str::to_owned);
        if self.chat.canvas != shown {
            // An empty canvas nobody built on goes away once it is left.
            let building = self.ghost.as_ref().map(|g| g.canvas.clone());
            let blank: Vec<String> = self
                .canvas
                .apps
                .iter()
                .filter(|a| a.is_blank() && shown.as_ref() != Some(&a.id))
                .filter(|a| building.as_ref() != Some(&a.id))
                .map(|a| a.id.clone())
                .collect();
            for id in blank {
                self.canvas.drop_app(&id);
                self.canvas_dirty = true;
            }
            let app = self
                .canvas
                .current_app()
                .filter(|a| !a.is_blank() || building.as_ref() == Some(&a.id))
                .cloned();
            match app.and_then(|a| Some((a.workspace.clone()?, a))) {
                Some((workspace, app)) => {
                    let controller = self.canvas_controller(&app.id, &workspace, cx);
                    let fresh = controller.read(cx).thread_id().is_none();
                    if fresh {
                        let target = app.package.is_some().then(|| self.app_target(&app));
                        controller.update(cx, |c, cx| {
                            if let Some(thread) = app.thread.clone() {
                                c.restore_thread_session(thread, FixHereScope::App, false, cx);
                            }
                            if let Some(target) = target {
                                c.prepare_target(target, FixHereScope::App, cx);
                            }
                        });
                    }
                    self.chat.attach(controller, cx);
                }
                None => {
                    let empty = self.visible_frame_refs().is_empty();
                    self.chat.start_over(empty, cx);
                }
            }
            self.chat.bound = None;
            self.chat.canvas = shown;
        }
        let showing = self.chat.controller();
        if self.chat.followed != showing {
            if let Some(left) = self.chat.followed.take() {
                left.update(cx, |c, cx| c.set_shown_by_host(false, cx));
            }
            if let Some(shown) = &showing {
                shown.update(cx, |c, cx| c.set_shown_by_host(true, cx));
            }
            self.chat.followed = showing;
        }
        // A frame on the shared canvas has no views to choose from, so its composer stays as it is.
        if self.current_canvas().is_none() {
            return;
        }
        // What the next message is about, whichever way it is sent.
        let Some(controller) = self.chat.controller() else {
            return;
        };
        let scope = self.edit_scope();
        let (preamble, hint) = match self.current_plan().filter(|p| p.views.len() > 1) {
            Some(plan) => (
                Some(scope.preamble(plan)),
                match &scope {
                    Scope::App => "Describe a change to the whole app…".to_owned(),
                    Scope::Views(_) => {
                        format!("Describe a change to {}…", scope.label(Some(plan)))
                    }
                },
            ),
            None => (None, "Describe a change to the app…".to_owned()),
        };
        // A correction to the plan is worth less once the views are built, so it goes into the run.
        let steer = self
            .current_plan()
            .is_some_and(|p| p.views.iter().any(|v| v.panel.is_none()));
        let next = (preamble, hint, steer);
        if self.chat.hint.as_ref() != Some(&next) {
            let (preamble, hint, _) = &next;
            controller.update(cx, |c, cx| {
                c.set_message_preamble(preamble.clone());
                c.set_steers_while_busy(steer);
                c.composer().clone().update(cx, |input, cx| {
                    input.set_placeholder(hint.clone());
                    input.set_a11y_label(hint.trim_end_matches('…'));
                    cx.notify();
                });
            });
            self.chat.hint = Some(next);
        }
    }

    /// Returns the context a first message about `app` carries.
    fn app_target(&self, app: &canvas::AppCanvas) -> FixHereTarget {
        let mut rows = vec![("Active view".to_owned(), "Workbench".to_owned())];
        if let Some(ws) = &app.workspace {
            rows.push(("Project".to_owned(), ws.display().to_string()));
        }
        if let Some(plan) = self.plan_of(app) {
            rows.push((
                "Crate".to_owned(),
                format!("{} ({})", plan.package, plan.manifest.display()),
            ));
            let views: Vec<String> = plan
                .views
                .iter()
                .map(|v| format!("{} ({}): {}", v.title, v.id, v.purpose))
                .collect();
            rows.push(("Views".to_owned(), views.join("\n")));
        }
        agent::append_rails_context_rows(&self.rails, &mut rows, &[]);
        let mut target = FixHereTarget {
            name: Some(app.name.clone()),
            description: Some("An app on its own Workbench canvas.".to_owned()),
            ancestors: vec!["Workbench".to_owned()],
            app_context: rows,
            ..FixHereTarget::default()
        };
        if let Some(design) = &app.design_system {
            chat::apply_design(&mut target, design);
        }
        chat::apply_release(&mut target, app.release_target);
        target
    }

    /// Follows the agent on every app canvas: remembers its thread, looks for new views while
    /// it works, and works out what changed once it stops. Returns whether to redraw.
    pub(super) fn follow_runs(&mut self, now: Instant, cx: &App) -> bool {
        let mut redraw = false;
        let apps: Vec<canvas::AppCanvas> = self
            .canvas
            .apps
            .iter()
            .filter(|a| a.workspace.is_some())
            .cloned()
            .collect();
        for app in apps {
            let Some(workspace) = app.workspace.clone() else {
                continue;
            };
            let Some(controller) = self.agents.canvas_controller(&workspace, &app.id) else {
                continue;
            };
            let c = controller.read(cx);
            let active =
                c.status().is_active() || *c.status() == FixHereThreadState::WaitingForInput;
            let thread = c.thread_id().map(str::to_owned);
            let scope = self.run_scope(Some(&app.id), c);
            if thread.is_some() && thread != app.thread {
                if let Some(app) = self.canvas.app_mut(&app.id) {
                    app.thread = thread;
                }
                self.canvas_dirty = true;
            }
            let plan = self.plan_of(&app).cloned();
            let dir = plan
                .as_ref()
                .and_then(|p| p.manifest.parent())
                .map(Path::to_path_buf);
            if active {
                if !self.apps.runs.contains_key(&app.id) {
                    self.apps.resting = false;
                    self.apps.aftermath.remove(&app.id);
                    self.apps.runs.insert(
                        app.id.clone(),
                        Run {
                            last_discover: now,
                            before: dir.as_deref().and_then(source_files),
                        },
                    );
                    redraw = true;
                }
                // The placeholder polls for the package itself.
                let placed = app.package.is_some();
                if let Some(run) = self.apps.runs.get_mut(&app.id) {
                    if placed && now.duration_since(run.last_discover) >= NEW_APP_POLL {
                        run.last_discover = now;
                        self.projects
                            .discover_workspace(&workspace, &self.cfg.cargo);
                    }
                }
                continue;
            }
            let Some(run) = self.apps.runs.remove(&app.id) else {
                continue;
            };
            redraw = true;
            self.projects
                .discover_workspace(&workspace, &self.cfg.cargo);
            let Some(plan) = plan else {
                continue;
            };
            let key = |view: &ViewSpec| AppKey::of_view(&workspace, &plan.package, &view.id);
            self.apps
                .failed
                .retain(|k| k.workspace != workspace || k.package != plan.package);
            let after = dir.as_deref().and_then(source_files);
            let known = run.before.zip(after);
            let changed = known.as_ref().map(|(before, after)| changed_files(before, after));
            let result = changed
                .as_deref()
                .map(|changed| aftermath(&plan, scope.clone(), changed));
            for view in &plan.views {
                let touched = match (&changed, &result) {
                    (Some(changed), Some(result)) => {
                        !result.shared.is_empty() || changed.iter().any(|f| owns(view, f))
                    }
                    _ => true,
                };
                if touched {
                    self.apps.stale.insert(key(view));
                }
            }
            if let Some(result) = result.filter(|r| r.scope != Scope::App) {
                if changed.is_some_and(|c| !c.is_empty()) {
                    self.apps.aftermath.insert(app.id.clone(), result);
                }
            }
        }
        redraw
    }

    /// Returns whether an agent is working on the app being shown.
    pub(super) fn app_run_active(&self) -> bool {
        self.current_canvas()
            .is_some_and(|id| self.apps.runs.contains_key(id))
    }

    /// Returns what the last scoped run did to the rest of the app being shown.
    pub(super) fn current_aftermath(&self) -> Option<&Aftermath> {
        self.apps.aftermath.get(self.current_canvas()?)
    }

    pub(super) fn runs_pending(&self) -> bool {
        !self.apps.runs.is_empty() || self.apps.capture.is_some()
    }

    pub(super) fn runs_deadline(&self) -> Option<Instant> {
        self.apps
            .runs
            .values()
            .map(|r| r.last_discover + NEW_APP_POLL)
            .chain(
                self.apps
                    .capture
                    .as_ref()
                    .and_then(|c| c.settled)
                    .map(|at| at + SETTLE),
            )
            .min()
    }

    /// Returns how `view` of the app being shown stands.
    pub(super) fn view_state(&self, view: &ViewSpec, cx: &App) -> ViewState {
        let Some(app) = self.canvas.current_app() else {
            return ViewState::Ready;
        };
        let (Some(ws), Some(package)) = (&app.workspace, &app.package) else {
            return ViewState::Queued;
        };
        let key = AppKey::of_view(ws, package, &view.id);
        let running = self.app_run_active();
        if view.panel.is_none() {
            let first = self
                .current_plan()
                .and_then(|p| p.views.iter().find(|v| v.panel.is_none()));
            let next = first.is_some_and(|v| v.id == view.id);
            return if running && next {
                ViewState::Building
            } else {
                ViewState::Queued
            };
        }
        if let Some(controller) = self.chat.controller() {
            let c = controller.read(cx);
            let waiting = chat::affected_views(c, self.current_plan());
            if waiting.contains(&view.id) {
                return ViewState::Affected;
            }
            if running {
                if let scope @ Scope::Views(_) = self.run_scope(Some(&app.id), c) {
                    return if scope.covers(&view.id) {
                        ViewState::Building
                    } else {
                        ViewState::Unchanged
                    };
                }
            }
        }
        if self
            .current_aftermath()
            .is_some_and(|a| a.views.contains(&view.id))
        {
            ViewState::AlsoChanged
        } else if self.apps.failed.contains(&key) {
            ViewState::Failed
        } else if self.apps.stale.contains(&key) || !self.has_held_picture(&key) {
            // Pictures wait while a view is selected, because only one view runs at a time.
            let waits = self.canvas.selected.as_ref().is_some_and(|sel| *sel != key);
            match (waits, self.has_held_picture(&key)) {
                (false, _) => ViewState::Updating,
                (true, true) => ViewState::Ready,
                (true, false) => ViewState::Queued,
            }
        } else {
            ViewState::Ready
        }
    }

    /// Returns where the views sit, with the ones `scope` covers lit.
    pub(super) fn mini_map(&self, scope: &Scope) -> MapCells {
        let views: Vec<_> = self
            .visible_frame_refs()
            .into_iter()
            .map(|f| {
                let lit = f.view.as_deref().is_none_or(|v| scope.covers(v));
                ((f.x, f.y), lit)
            })
            .collect();
        scope::mini_map(&views)
    }

    /// How many views of the current app show an up-to-date picture.
    #[doc(hidden)]
    pub fn pictured_views(&self) -> usize {
        let (Some(app), Some(plan)) = (self.canvas.current_app(), self.current_plan()) else {
            return 0;
        };
        let Some(ws) = app.workspace.as_deref() else {
            return 0;
        };
        plan.views
            .iter()
            .map(|v| AppKey::of_view(ws, &plan.package, &v.id))
            .filter(|k| !self.apps.stale.contains(k) && self.has_held_picture(k))
            .count()
    }

    /// Returns the frame the core should run: the selected one, else the next view of the app
    /// being shown that has no current picture.
    pub(super) fn wanted_frame(&mut self) -> Option<AppKey> {
        if let Some(selected) = self.canvas.selected.clone() {
            self.apps.resting = false;
            // A picture cut short is not worth keeping, whatever the view had drawn by then.
            if let Some(cut) = self.apps.capture.take().filter(|c| c.key != selected) {
                self.apps.stale.insert(cut.key);
            }
            let runnable =
                !self.canvas.is_removed(&selected) && self.projects.find_target(&selected).is_some();
            return runnable.then_some(selected);
        }
        if !self.visible || self.apps.resting {
            return None;
        }
        let keys: Vec<AppKey> = match (self.canvas.current_app(), self.current_plan()) {
            (Some(app), Some(plan)) => plan
                .views
                .iter()
                .filter_map(|v| {
                    Some(AppKey::of_view(
                        app.workspace.as_deref()?,
                        &plan.package,
                        &v.id,
                    ))
                })
                .collect(),
            _ => Vec::new(),
        };
        let due = |key: &AppKey| {
            !self.canvas.is_removed(key)
                && !self.apps.failed.contains(key)
                && !self.cached_loads_pending.contains(key)
                && (self.apps.stale.contains(key) || !self.has_held_picture(key))
                && self.projects.find_target(key).is_some()
        };
        if let Some(capture) = &self.apps.capture {
            if keys.contains(&capture.key) && self.projects.find_target(&capture.key).is_some() {
                return Some(capture.key.clone());
            }
        }
        let next = keys.iter().find(|k| due(k)).cloned();
        self.apps.capture = next.clone().map(|key| Capture {
            key,
            drew: None,
            settled: None,
        });
        if next.is_some() && next == self.opened {
            // It is open already, so its build may predate the change.
            if let Some(core) = self.core.as_mut() {
                core.build_now();
            }
        }
        next
    }

    /// Returns whether the core runs a view only for its picture.
    pub(super) fn capturing(&self) -> bool {
        self.apps.capture.is_some()
    }

    /// Finishes the picture being taken once the view has settled, or gives up on a view that
    /// does not build. Returns whether to redraw.
    pub(super) fn poll_capture(&mut self, now: Instant) -> bool {
        let Some(key) = self.apps.capture.as_ref().map(|c| c.key.clone()) else {
            return false;
        };
        if self.opened.as_ref() != Some(&key) || !self.has_live_core() {
            return false;
        }
        let view = self.view();
        let building = view.build.running;
        let failed = !building
            && (view.build.last.as_ref().is_some_and(|b| !b.ok)
                || matches!(view.session.run, RunState::Stopped { .. }));
        // The first frame of a view can come before the worker heard which size to draw.
        let sized = self.open_viewport().is_some_and(|(w, h, _)| {
            surface::current().is_some_and(|f| (f.width, f.height) == (w, h))
        });
        let current = !building
            && matches!(view.session.run, RunState::Running)
            && view.build.last.as_ref().is_some_and(|b| view.session.gen_running == Some(b.gen))
            && surface::current().is_some();
        if failed {
            self.apps.failed.insert(key.clone());
            self.apps.stale.remove(&key);
            self.apps.capture = None;
            return true;
        }
        let Some(capture) = self.apps.capture.as_mut() else {
            return false;
        };
        if !current {
            (capture.drew, capture.settled) = (None, None);
            return false;
        }
        // One view that never draws at its size must not keep the others from their turn.
        let drew = *capture.drew.get_or_insert(now);
        if !sized && now.duration_since(drew) < UNSIZED {
            capture.settled = None;
            return false;
        }
        let settled = *capture.settled.get_or_insert(now);
        if now.duration_since(settled) < SETTLE {
            return false;
        }
        self.apps.stale.remove(&key);
        self.capture_open_frame_for_hold();
        self.apps.capture = None;
        true
    }

    /// Keeps a selected view's picture current: once it runs, it no longer needs one taken.
    pub(super) fn note_live_frame(&mut self, key: &AppKey) {
        if self.canvas.selected.as_ref() == Some(key) && !self.app_run_active() {
            let view = self.view();
            if !view.build.running && view.build.last.as_ref().is_some_and(|b| b.ok) {
                self.apps.stale.remove(key);
                self.apps.failed.remove(key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> AppPlan {
        let view = |id: &str, panel: Option<&str>| ViewSpec {
            id: id.into(),
            title: readable_name(id),
            panel: panel.map(str::to_owned),
            ..Default::default()
        };
        AppPlan {
            package: "rehearsal".into(),
            manifest: "/ws/rehearsal/Cargo.toml".into(),
            title: "Rehearsal player".into(),
            views: vec![
                view("setlist", Some("crate::views::setlist::Setlist")),
                view("rehearse", Some("crate::views::rehearse::Rehearse")),
                view("parts", None),
            ],
        }
    }

    #[test]
    fn a_picture_older_than_the_code_is_not_shown() {
        let dir = std::env::temp_dir().join(format!("btv-wb-old-picture-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("app/src")).expect("dir");
        let (code, picture) = (dir.join("app/src/lib.rs"), dir.join("picture"));
        let write = |path: &Path, age: u64| {
            let file = std::fs::File::create(path).expect("file");
            file.set_modified(SystemTime::now() - Duration::from_secs(age))
                .expect("time");
        };
        write(&code, 60);
        assert!(predates_source(&picture, &dir.join("app")), "no picture");
        write(&picture, 90);
        assert!(predates_source(&picture, &dir.join("app")));
        write(&picture, 30);
        assert!(!predates_source(&picture, &dir.join("app")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_scoped_run_reports_what_it_did_outside_its_view() {
        let plan = plan();
        let files = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let quiet = aftermath(
            &plan,
            Scope::view("rehearse"),
            &files(&["src/views/rehearse.rs", "src/lib.rs", "Cargo.toml"]),
        );
        assert!(quiet.views.is_empty() && quiet.shared.is_empty());

        let loud = aftermath(
            &plan,
            Scope::view("rehearse"),
            &files(&["src/model.rs", "src/views/setlist/row.rs"]),
        );
        assert_eq!(loud.views, ["setlist"]);
        assert_eq!(loud.shared, files(&["src/model.rs"]));
    }

    #[test]
    fn changed_files_include_new_edited_and_deleted_ones() {
        let dir = std::env::temp_dir().join(format!("btv-wb-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "a").unwrap();
        std::fs::write(dir.join("src/b.rs"), "b").unwrap();
        std::fs::write(dir.join("target/x"), "x").unwrap();
        let before = source_files(&dir).unwrap();
        assert_eq!(before.len(), 2);
        std::fs::write(dir.join("src/a.rs"), "longer").unwrap();
        std::fs::remove_file(dir.join("src/b.rs")).unwrap();
        std::fs::write(dir.join("src/c.rs"), "c").unwrap();
        let after = source_files(&dir).unwrap();
        assert_eq!(
            changed_files(&before, &after),
            ["src/a.rs", "src/b.rs", "src/c.rs"].map(PathBuf::from)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
