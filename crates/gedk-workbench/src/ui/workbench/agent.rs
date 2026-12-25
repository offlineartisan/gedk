//! Hand-off to a T3 agent through Fix Here: one controller per app, created lazily and
//! sharing the desk's transport.
//!
//! From the preview it attaches a PNG of the current frame and targets the pointer in module
//! coordinates. The PNG is shrunk to at most 1568 px a side and written on its own thread, so
//! the dialog opens at once and the picture follows a moment later. From a diagnostic it
//! targets the error, prefills "Fix this build error." and lets the user send. Every
//! controller's context provider reads one shared snapshot that the Workbench refreshes at
//! 4 Hz.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{SystemTime, UNIX_EPOCH};

use gedk::prelude::*;
use gedk::AgentTransport;

use super::rail::cut;
use crate::workbench::canvas::{self, AppKey};
use crate::workbench::cargo_json::Diagnostic;
use crate::workbench::host::RgbaFrame;
use crate::workbench::png;
use crate::workbench::project::{Discovery, Target};
use crate::workbench::session::RunState;
use crate::workbench::{CoreView, LogLine};

/// The cap on a diagnostic's rendered text in an agent target, in bytes.
pub(super) const DIAGNOSTIC_CAP: usize = 16 * 1024;
/// Log lines included in the snapshot.
pub(super) const SNAPSHOT_LOG_LINES: usize = 20;
/// Snapshots kept in the shots directory; older ones are removed when a new one is written.
pub(super) const SHOTS_KEPT: usize = 12;
/// The longest side of a snapshot, in pixels; larger frames are shrunk to it. An agent reads
/// no finer detail than this, and the stored PNG stays under the 10 MiB T3 Code accepts for
/// an image (a 1568×1568 RGBA frame is 9.4 MiB).
pub(super) const SHOT_MAX_SIDE: u32 = 1568;
/// The prompt prefilled when asking about a diagnostic.
pub(super) const FIX_ONE: &str = "Fix this build error.";
/// The prompt prefilled when asking about every build error.
pub(super) const FIX_ALL: &str = "Fix these build errors.";

pub(super) use crate::workbench::canvas::{RailsConfig, TargetShape};

/// Appends active rail rows (and any current compiler diagnostics) to Fix/Build context rows.
pub(super) fn append_rails_context_rows(
    rails: &RailsConfig,
    rows: &mut Vec<(String, String)>,
    diagnostics: &[Diagnostic],
) {
    rows.push(("Rails active".to_owned(), rails.summary()));
    rows.push((
        "Target shape".to_owned(),
        rails.target_shape.label().to_owned(),
    ));
    if rails.strict_gedk {
        rows.push((
            "Stack rail".to_owned(),
            "Generate ONLY Rust + gedk (`gedk::prelude::*`). Never use React, JSX, HTML, CSS, Tailwind, or JS. Reinterpret any web/app request as a native gedk desktop UI. No emojis. Make the initial frame rich, structured, and populated with real domain content (no lorem ipsum)."
                .to_owned(),
        ));
    }
    if rails.minimal_text_style {
        rows.push((
            "Style rail (hard)".to_owned(),
            "Keep panel text minimal: short legends (8.5 px, uppercase or one mono; 8 px at Live height) and no titles, taglines or prose (the host title bar names the plugin). Work at plugin scale, as Vital, Surge XT and Live devices do: an editor as wide as its row of sections (about 440×220 to 610×300) with a preset bar along the top, never a large panel with big controls floating in it. Draw a software instrument by default: solid panels, arc knobs, flat buttons with a hairline edge that fill with the one accent when engaged, red only for stop and clipping, and no wood, screws, gloss or glow. Draw hardware only when the brief names a piece of hardware, and then with restraint: one top-left light, a few materials, shallow caps and little gloss. Run the signal left to right in sections (a flat panel with its title inside, or a ruled title; never cards inside cards); sections sit 6 px apart (4 px in Live), inside a 10 px edge (6 px in Live). Size by importance with three knob sizes at most: hero 36 px, main 28 px, trim 22 px (Live 32/26/21); buttons 28×18 px (Live 24×16), pads 40×26 px (Live 34×22), faders with a hairline slot, a value fill and a thin cap. Controls keep their size and never spread out to fill space: an editor puts the display across the top and its sections in one row under it, and a Live device stacks controls two or three deep to fill 169 px. Print each name once, on the panel or inside the button, without icons; under a knob print its name and then its value in small tabular mono, as a Live device does. Show every switched state: a filled button, or a lamp on hardware; glow belongs to lamps and emissive displays only. Never use a uniform grid of identical keys unless they are grouped by function with spacing and colour, and never put −/+ buttons beside a knob or fader. Draw dragging, active, clipping, disabled and keyboard-focus states."
                .to_owned(),
        ));
    }
    if rails.activity_feedback {
        rows.push((
            "Activity feedback roles".to_owned(),
            crate::workbench::template::ACTIVITY_RAIL.to_owned(),
        ));
    }
    if rails.offline_only {
        rows.push((
            "Crate rail (hard)".to_owned(),
            "Workbench builds run with `cargo build --offline`. Do NOT add new crates.io dependencies — use `gedk` and Rust `std` only so builds stay fast and offline."
                .to_owned(),
        ));
    }
    if rails.pin_local_gedk {
        rows.push((
            "Manifest rail (hard)".to_owned(),
            "Keep `gedk` pinned to the local workspace/path dependency in Cargo.toml; never replace it with a registry version."
                .to_owned(),
        ));
    }
    if rails.beam_node_bus {
        rows.push((
            "BEAM/Nerves Node Bus rail".to_owned(),
            crate::workbench::node_bus::NODE_BUS_RAIL_CONTRACT.to_owned(),
        ));
    }
    if rails.api_cheat_sheet {
        rows.push((
            "gedk API reference".to_owned(),
            crate::workbench::template::GEDK_API_CHEAT_SHEET.to_owned(),
        ));
    }
    if rails.attach_build_errors {
        let errors: Vec<String> = diagnostics
            .iter()
            .filter(|d| d.level == crate::workbench::cargo_json::Level::Error)
            .take(5)
            .map(|d| cut(&d.rendered, 2048).to_owned())
            .collect();
        if !errors.is_empty() {
            rows.push((
                "Current Cargo compiler errors (fix these)".to_owned(),
                errors.join("\n\n"),
            ));
        }
        if rails.offline_only {
            let missing = crate::workbench::cargo_json::extract_missing_crates(diagnostics);
            if !missing.is_empty() {
                rows.push((
                    "Offline crate rail violation".to_owned(),
                    format!(
                        "Unresolved external crates ({}) are unavailable under `--offline`; replace them with `gedk` and Rust `std`.",
                        missing.join(", ")
                    ),
                ));
            }
        }
    }
}

/// The context rows every Workbench controller reports.
pub(super) type Snapshot = Rc<RefCell<Vec<(String, String)>>>;

/// The Workbench's Fix Here controllers.
pub(super) struct Agents {
    /// The desk's transport.
    pub transport: Arc<dyn AgentTransport>,
    /// Keep each app's drafts, attachments and conversation separate from its
    /// siblings and the workspace's new app conversation.
    pub controllers: HashMap<(PathBuf, String), Entity<FixHereController>>,
    /// The shared context snapshot.
    pub snapshot: Snapshot,
}

impl Agents {
    /// Returns an empty set using `transport`.
    pub(super) fn new(transport: Arc<dyn AgentTransport>) -> Self {
        Self {
            transport,
            controllers: HashMap::new(),
            snapshot: Rc::default(),
        }
    }

    /// Returns the controller for `d`, creating it with `FixHereConfig::for_t3_code("<pkg>
    /// (Workbench)", workspace_root)`, the project's vendored gedk, the shared
    /// transport and a context provider reading the snapshot.
    pub(super) fn controller_for(
        &mut self,
        d: &Discovery,
        t: &Target,
        cx: &mut App,
    ) -> Entity<FixHereController> {
        self.controller_for_workspace(
            d.workspace_root.clone(),
            format!("{} (Workbench)", t.package),
            t.ok_dir.clone().or_else(|| d.ok_dir.clone()),
            cx,
        )
    }

    /// Returns the controller rooted at `workspace_root`, creating one when missing.
    pub(super) fn controller_for_workspace(
        &mut self,
        workspace_root: PathBuf,
        app_name: String,
        ok_dir: Option<PathBuf>,
        cx: &mut App,
    ) -> Entity<FixHereController> {
        let key = (workspace_root, app_name.clone());
        self.controller(key, app_name, ok_dir, cx)
    }

    /// Returns the conversation of app canvas `id`, creating it when missing.
    pub(super) fn controller_for_canvas(
        &mut self,
        workspace_root: PathBuf,
        id: &str,
        ok_dir: Option<PathBuf>,
        cx: &mut App,
    ) -> Entity<FixHereController> {
        let key = (workspace_root, canvas_key(id));
        self.controller(key, "Workbench".to_owned(), ok_dir, cx)
    }

    /// Returns the conversation of app canvas `id`, if it was opened.
    pub(super) fn canvas_controller(
        &self,
        workspace_root: &Path,
        id: &str,
    ) -> Option<Entity<FixHereController>> {
        let key = (workspace_root.to_path_buf(), canvas_key(id));
        self.controllers.get(&key).cloned()
    }

    fn controller(
        &mut self,
        key: (PathBuf, String),
        app_name: String,
        ok_dir: Option<PathBuf>,
        cx: &mut App,
    ) -> Entity<FixHereController> {
        if let Some(c) = self.controllers.get(&key) {
            return c.clone();
        }
        let snapshot = Rc::clone(&self.snapshot);
        let cfg = FixHereConfig::for_t3_code(app_name, key.0.clone())
            .vendored_gedk(ok_dir)
            .default_use_worktree(false)
            .transport(Arc::clone(&self.transport))
            .context_provider(move |_, _| snapshot.borrow().clone());
        let controller = cx.new_entity(|fcx| FixHereController::new(cfg, fcx));
        self.controllers.insert(key, controller.clone());
        controller
    }

    /// Replaces the snapshot with [`context_rows`] of `view` plus active `rails`.
    pub(super) fn refresh_with_rails(&self, view: &CoreView<'_>, rails: &RailsConfig) {
        let mut rows = context_rows(view);
        append_rails_context_rows(rails, &mut rows, view.diagnostics);
        *self.snapshot.borrow_mut() = rows;
    }
}

/// The key of an app canvas's conversation. A package name cannot hold a space.
fn canvas_key(id: &str) -> String {
    format!("canvas {id}")
}

/// Returns the last path component of `p`, or the whole path when it has none.
pub(super) fn dir_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// Returns the context rows an agent sees: Project, Crate, Module and version, Build number
/// and result, Viewport, Clock, State summary, Last error, and the last 20 log lines.
pub(super) fn context_rows(view: &CoreView<'_>) -> Vec<(String, String)> {
    let s = view.session;
    let mut rows = vec![("Active view".to_owned(), "Workbench".to_owned())];
    let mut row = |k: &str, v: String| rows.push((k.to_owned(), v));
    if let Some(d) = view.discovery {
        row("Project", d.workspace_root.display().to_string());
    }
    if let Some(t) = view.target {
        row("Crate", format!("{} ({})", t.package, t.manifest.display()));
        if let Some(view) = &t.view {
            row("View", view.clone());
        }
    }
    if let Some(m) = &s.module {
        row("Module", format!("{} {}", m.name, m.version));
    }
    if let Some(last) = &view.build.last {
        let result = if last.ok {
            format!("built in {:.1} s", last.ms as f64 / 1000.0)
        } else {
            format!(
                "failed with {} {}",
                last.errors,
                if last.errors == 1 { "error" } else { "errors" }
            )
        };
        row("Build", format!("{} {result}", last.gen));
    }
    if let Some(gen) = s.gen_running {
        row("Running build", gen.to_string());
    }
    row(
        "Viewport",
        format!(
            "{}×{} physical px at scale {}",
            s.viewport.width, s.viewport.height, s.viewport.scale
        ),
    );
    row(
        "Clock",
        format!("{:.2} s{}", s.clock, if s.paused { ", paused" } else { "" }),
    );
    let state = match &s.state {
        Some(st) if !st.bits.is_empty() => {
            let values = st.values();
            let shown: Vec<String> = values.iter().take(8).map(|v| v.to_string()).collect();
            let more = if values.len() > 8 { ", …" } else { "" };
            format!(
                "{} values, schema {}: [{}{more}]",
                values.len(),
                st.schema,
                shown.join(", ")
            )
        }
        _ => "none saved".to_owned(),
    };
    row("State", state);
    let last_error = match (&s.run, view.notice) {
        (RunState::Stopped { reason }, _) => Some(reason.to_string()),
        (_, Some(n)) if super::is_failure(n) => Some(n.to_string()),
        _ => view
            .diagnostics
            .iter()
            .find(|d| d.level == crate::workbench::cargo_json::Level::Error)
            .map(|d| format!("{} at {}", d.heading(), d.location())),
    };
    if let Some(e) = last_error {
        row("Last error", e);
    }
    let lines = view.log.lines();
    let tail: Vec<String> = lines
        .iter()
        .skip(lines.len().saturating_sub(SNAPSHOT_LOG_LINES))
        .map(|l| match l {
            LogLine::Module(t) => t.clone(),
            LogLine::Separator { gen } => format!("— build {gen} —"),
        })
        .collect();
    if !tail.is_empty() {
        row("Recent log", tail.join("\n"));
    }
    rows
}

/// Counts snapshots taken by this process, so names within one millisecond never repeat.
static SHOT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns snapshot file name `n` for `now`; names sort in the order they were taken.
fn shot_name(now: SystemTime, n: u64) -> String {
    let ms = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    format!("shot-{ms:015}-{n:06}.png")
}

/// Removes all but the newest `keep` snapshots in `dir`. Failures are ignored: a stale
/// snapshot costs disk, not correctness.
fn prune_shots(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut shots: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("shot-") && n.ends_with(".png"))
        })
        .collect();
    if shots.len() <= keep {
        return;
    }
    shots.sort();
    for old in &shots[..shots.len() - keep] {
        let _ = fs::remove_file(old);
    }
}

/// Returns `frame` shrunk so neither side passes `max_side`, aspect kept, as width, height and
/// pixels. Each output pixel averages the source pixels it covers. A frame that already fits
/// comes back as is.
pub(super) fn shrink(frame: &RgbaFrame, max_side: u32) -> (u32, u32, Cow<'_, [u8]>) {
    canvas::shrink_rgba(frame.width, frame.height, &frame.pixels, max_side)
}

/// Encodes `frame`, shrunk to [`SHOT_MAX_SIDE`], as a PNG in `dir` (created when missing)
/// named by a timestamp, and returns its path. Several threads may write at once.
pub(super) fn write_shot(dir: &Path, frame: &RgbaFrame) -> io::Result<PathBuf> {
    let expected = frame.width as usize * frame.height as usize * 4;
    if frame.pixels.len() != expected || frame.width == 0 || frame.height == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the frame's size does not match its pixels",
        ));
    }
    fs::create_dir_all(dir)?;
    let (w, h, pixels) = shrink(frame, SHOT_MAX_SIDE);
    let bytes = png::encode_rgba(w, h, &pixels);
    let now = SystemTime::now();
    // The process-wide count keeps names within one millisecond in order. Restarting it at 0
    // would reuse a name already pruned, which sorts first and is pruned again at once.
    // Creating the file claims the name against another desk writing to the same folder.
    let mut tries = 0;
    let path = loop {
        let n = SHOT_SEQ.fetch_add(1, Ordering::Relaxed) % 1_000_000;
        let path = dir.join(shot_name(now, n));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => break path,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 999 => tries += 1,
            Err(e) => return Err(e),
        }
    };
    let tmp = path.with_extension("png.tmp");
    if let Err(e) = fs::write(&tmp, &bytes).and_then(|()| fs::rename(&tmp, &path)) {
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    prune_shots(dir, SHOTS_KEPT);
    Ok(path)
}

/// A snapshot being written on its own thread, and the controller it is for.
pub(super) struct PendingShot {
    /// The writing thread's result.
    pub job: ShotJob,
    pub revision: u64,
    /// The controller whose dialog asked for the picture.
    pub controller: Entity<FixHereController>,
}

/// A [`write_shot`] running on its own thread.
pub(super) struct ShotJob {
    rx: mpsc::Receiver<io::Result<PathBuf>>,
}

impl ShotJob {
    /// Returns the result once the thread has finished, `None` while it runs.
    pub(super) fn try_take(&self) -> Option<io::Result<PathBuf>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(io::Error::other(
                "the snapshot thread stopped before it wrote the file",
            ))),
        }
    }
}

/// Starts [`write_shot`] of `frame` into `dir` on a new thread. Encoding a large frame takes
/// long enough to drop desk frames, so it never runs on the UI thread; the frame's pixels are
/// shared, not copied.
pub(super) fn spawn_shot(
    dir: PathBuf,
    frame: Arc<RgbaFrame>,
    wake: &crate::wake::Wake,
) -> io::Result<ShotJob> {
    let (tx, rx) = wake.channel();
    std::thread::Builder::new()
        .name("btv-wb-shot".into())
        .spawn(move || {
            let _ = tx.send(write_shot(&dir, &frame));
        })?;
    Ok(ShotJob { rx })
}

/// Persists `frame` (shrunk to [`SHOT_MAX_SIDE`]) under `<cache_dir>/frames/` on a background
/// thread so frames keep their picture across restarts without blocking the UI thread.
pub(super) fn spawn_cache_frame(cache_dir: PathBuf, key: AppKey, frame: Arc<RgbaFrame>) {
    let _ = std::thread::Builder::new()
        .name("btv-wb-thumb".into())
        .spawn(move || {
            save_cache_frame_sync(&cache_dir, &key, &frame);
        });
}

/// Synchronously shrinks and saves `frame` as 2-tier QOI (`.qoi` + `.thumb.qoi`) under
/// `<cache_dir>/frames/`. Used by the background writer and on clean shutdown.
pub(super) fn save_cache_frame_sync(cache_dir: &Path, key: &AppKey, frame: &RgbaFrame) {
    let expected = frame.width as usize * frame.height as usize * 4;
    if frame.width == 0 || frame.height == 0 || frame.pixels.len() != expected {
        return;
    }
    let (w, h, pixels) = shrink(frame, SHOT_MAX_SIDE);
    if let Err(e) = canvas::save_cached_qoi_tiers(cache_dir, key, w, h, &pixels) {
        eprintln!(
            "btv-app: could not cache workbench frame for {}: {e}",
            key.slug()
        );
    }
}

/// What the Fix Right Here dialog names as the target of a new app request. The
/// canvas position goes to the agent in the context, not into the label a person reads.
pub(super) const NEW_APP_LABEL: &str = "New app on the canvas";

/// Builds the Fix Right Here target for new app at canvas position `pos` using
/// default rails.
#[cfg(test)]
pub(super) fn new_app_target(ws: &Path, pos: (f32, f32)) -> FixHereTarget {
    new_app_target_with_rails(ws, pos, &RailsConfig::default())
}

/// Builds the Fix Right Here target for new app at canvas position `pos` with active
/// Lovable-style `gedk` `rails` injected into `app_context`.
pub(super) fn new_app_target_with_rails(
    ws: &Path,
    pos: (f32, f32),
    rails: &RailsConfig,
) -> FixHereTarget {
    let label = NEW_APP_LABEL.to_owned();
    let (desc, goal, discovery) = match rails.target_shape {
        TargetShape::Module => (
            "Add a new gedk app to this workspace as its AGENTS.md describes.".to_owned(),
            "Create a new gedk app in this workspace as its AGENTS.md describes. First decide how many views it needs and how they connect (`Plan the views`), declare them in the member's Cargo.toml, then build one view at a time."
                .to_owned(),
            "The app has an empty canvas of its own. Once the new member is in [workspace] members, the Workbench draws every declared view on it, and runs a view as soon as its `panel` is set."
                .to_owned(),
        ),
        TargetShape::Sandbox => (
            "Add a new gedk Cargo sandbox crate (`create_app(app: &mut App)`) to this workspace as its AGENTS.md describes."
                .to_owned(),
            "Create a new gedk app in this workspace following AGENTS.md. First decide how many views it needs and how they connect (`Plan the views`), declare them in the member's Cargo.toml, then build one view at a time. Last, join them into the app people run outside the Workbench (`src/lib.rs` exporting `window_options()` and `create_app(app: &mut App) -> Entity<app::AppView>`, `src/app.rs`, `src/main.rs`)."
                .to_owned(),
            "The app has an empty canvas of its own. Once the new member is in [workspace] members, the Workbench draws every declared view on it, and runs a view as soon as its `panel` is set."
                .to_owned(),
        ),
    };
    let mut app_context = vec![
        ("Active view".to_owned(), "Workbench".to_owned()),
        ("Goal".to_owned(), goal),
        ("App design".to_owned(), "Use the Workbench app theme by default. For standalone sandboxes set `app.set_theme_family(ThemeFamily::Workbench)` in create_app. Use `window.theme(cx.app())` for surfaces, borders, text, focus and accents. Give custom controls accessible roles and names so Fix Right Here can identify them.".to_owned()),
        ("Workspace".to_owned(), ws.display().to_string()),
        (
            "Naming".to_owned(),
            "Choose a short kebab-case package name from the request (lowercase ASCII letters, digits, - and _, starting with a letter)."
                .to_owned(),
        ),
        (
            "Canvas position".to_owned(),
            format!("({:.0}, {:.0}), use the chosen panel layout", pos.0, pos.1),
        ),
        ("Discovery".to_owned(), discovery),
    ];
    append_rails_context_rows(rails, &mut app_context, &[]);
    FixHereTarget {
        pointer: point(px(pos.0), px(pos.1)),
        viewport: Size::new(px(800.0), px(600.0)),
        role: None,
        name: Some(label),
        value: None,
        description: Some(desc),
        bounds: None,
        ancestors: vec!["Workbench".to_owned(), "Canvas".to_owned()],
        app_context,
    }
}

/// Builds the target for asking about the preview, including active `rails` and current compiler errors.
pub(super) fn preview_target_with_rails(
    view: &CoreView<'_>,
    pointer: (f32, f32),
    pane: Bounds<Pixels>,
    rails: &RailsConfig,
) -> FixHereTarget {
    let mut target = preview_target(view, pointer, pane);
    append_rails_context_rows(rails, &mut target.app_context, view.diagnostics);
    target
}

/// Builds the target for asking about the preview: the pointer and viewport in module-logical
/// pixels, name "<module> preview", description "Pointer at (x, y) in a W×H frame at scale s",
/// the pane bounds, and ancestors `["Workbench", project, crate]`.
pub fn preview_target(
    view: &CoreView<'_>,
    pointer: (f32, f32),
    pane: Bounds<Pixels>,
) -> FixHereTarget {
    let vp = view.session.viewport;
    let scale = if vp.scale.is_finite() && vp.scale > 0.0 {
        vp.scale
    } else {
        1.0
    };
    let (lw, lh) = (vp.width as f32 / scale, vp.height as f32 / scale);
    let module = view
        .session
        .module
        .as_ref()
        .map(|m| m.name.clone())
        .or_else(|| view.target.map(|t| t.package.clone()))
        .unwrap_or_else(|| "Module".to_owned());
    let mut ancestors = vec!["Workbench".to_owned()];
    if let Some(d) = view.discovery {
        ancestors.push(dir_name(&d.workspace_root));
    }
    if let Some(t) = view.target {
        ancestors.push(t.package.clone());
    }
    FixHereTarget {
        pointer: point(px(pointer.0), px(pointer.1)),
        viewport: Size::new(px(lw), px(lh)),
        role: None,
        name: Some(format!("{module} preview")),
        value: None,
        description: Some(format!(
            "Pointer at ({:.0}, {:.0}) in a {}×{} frame at scale {}",
            pointer.0, pointer.1, vp.width, vp.height, scale
        )),
        bounds: Some(pane),
        ancestors,
        app_context: context_rows(view),
    }
}

/// Merge the module hit without losing the project, rails or compiler diagnostics.
/// The role a module reported by name. Match names, never transmute a discriminant
/// supplied by a module.
pub(crate) fn role_named(name: &str) -> gedk::platform::AccessibilityRole {
    use gedk::platform::AccessibilityRole;
    macro_rules! roles {
        ($($role:ident),*) => {
            match name {
                $(stringify!($role) => AccessibilityRole::$role,)*
                _ => AccessibilityRole::Unknown,
            }
        }
    }
    roles!(
        Unknown,
        DefaultButton,
        Audio,
        Video,
        StaticText,
        Container,
        Panel,
        Button,
        Link,
        CheckBox,
        RadioButton,
        CheckButton,
        ScrollBar,
        ScrollView,
        Splitter,
        Slider,
        SpinButton,
        ProgressIndicator,
        TextField,
        MultilineTextField,
        ColorPicker,
        Table,
        Cell,
        Row,
        RowGroup,
        RowHeader,
        ColumnHeader,
        Tree,
        TreeItem,
        List,
        ListItem,
        ListBox,
        ListBoxOption,
        TabBar,
        Tab,
        TabPanel,
        MenuBar,
        Menu,
        MenuItem,
        MenuItemCheckBox,
        MenuItemRadio,
        Image,
        Window,
        TitleBar,
        Dialog,
        Tooltip,
        Region,
        TextRun,
        RadioGroup,
        ComboBox
    )
}

pub fn refine_hit(target: &mut FixHereTarget, hit: &crate::workbench::wire::PanelHit) {
    target.role = Some(role_named(&hit.role));
    target.name = hit.name.clone();
    target.description = hit.description.clone();
    let [x, y, w, h] = hit.bounds;
    target.bounds = Some(Bounds::new(point(px(x), px(y)), Size::new(px(w), px(h))));
    target.ancestors.extend_from_slice(&hit.ancestors);
}

/// Builds the target for asking about a diagnostic: name `diag.heading()`, value
/// `diag.location()`, description the rendered text cut to [`DIAGNOSTIC_CAP`]. The scope is
/// `Gedk` when the file is under `ok_dir`, otherwise `App`.
pub(super) fn diagnostic_target(
    diag: &Diagnostic,
    ok_dir: Option<&Path>,
) -> (FixHereTarget, FixHereScope) {
    let in_ok = matches!((&diag.file, ok_dir), (Some(f), Some(ok)) if f.starts_with(ok));
    let scope = if in_ok {
        FixHereScope::Gedk
    } else {
        FixHereScope::App
    };
    let target = FixHereTarget {
        name: Some(diag.heading()),
        value: Some(diag.location()),
        description: Some(cut(&diag.rendered, DIAGNOSTIC_CAP).to_owned()),
        ancestors: vec!["Workbench".to_owned(), "Problems".to_owned()],
        ..FixHereTarget::default()
    };
    (target, scope)
}

/// Builds the target for asking about every build error at once.
pub(super) fn build_target(view: &CoreView<'_>, text: String) -> FixHereTarget {
    let errors = view
        .diagnostics
        .iter()
        .filter(|d| d.level == crate::workbench::cargo_json::Level::Error)
        .count();
    FixHereTarget {
        name: Some(format!(
            "Build failed with {errors} {}",
            if errors == 1 { "error" } else { "errors" }
        )),
        value: view.target.map(|t| t.package.clone()),
        description: Some(text),
        ancestors: vec!["Workbench".to_owned(), "Problems".to_owned()],
        app_context: context_rows(view),
        ..FixHereTarget::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::cargo_json::Level;
    use crate::workbench::project::Tier;
    use crate::workbench::session::{SessionView, Viewport};
    use crate::workbench::wire::{ModuleInfo, StateCarry};
    use crate::workbench::{BuildStatus, BuildSummary, LogRing, Timing};

    struct Fixture {
        session: SessionView,
        discovery: Discovery,
        target: Target,
        build: BuildStatus,
        log: LogRing,
        timing: Timing,
        diags: Vec<Diagnostic>,
    }

    impl Fixture {
        fn new() -> Self {
            let mut session = SessionView::default();
            session.module = Some(ModuleInfo {
                app_size: None,
                name: "counter".into(),
                version: "0.2.0".into(),
                schema: 1,
            });
            session.viewport = Viewport {
                width: 960,
                height: 560,
                scale: 2.0,
            };
            session.clock = 3.5;
            session.state = Some(StateCarry::from_values("counter", 1, &[4.0]));
            let mut log = LogRing::default();
            for i in 0..30 {
                log.push(LogLine::Module(format!("line {i}")));
            }
            Self {
                session,
                discovery: Discovery {
                    workspace_root: PathBuf::from("/code/ok-modules"),
                    ok_dir: Some(PathBuf::from("/src/godot-platform-rs")),
                    ok_has_host: true,
                    ..Discovery::default()
                },
                target: Target {
                    package: "counter".into(),
                    manifest: PathBuf::from("/code/ok-modules/counter/Cargo.toml"),
                    lib_name: "counter".into(),
                    tier: Tier::Module,
                    ok_dir: Some(PathBuf::from("/src/godot-platform-rs")),
                    ok_has_host: true,
                    view: None,
                },
                build: BuildStatus {
                    last: Some(BuildSummary {
                        gen: 7,
                        ok: true,
                        errors: 0,
                        warnings: 1,
                        ms: 1800,
                    }),
                    ..BuildStatus::default()
                },
                log,
                timing: Timing::default(),
                diags: Vec::new(),
            }
        }

        fn view(&self) -> CoreView<'_> {
            CoreView {
                session: &self.session,
                discovery: Some(&self.discovery),
                target: Some(&self.target),
                build: &self.build,
                diagnostics: &self.diags,
                log: &self.log,
                timing: &self.timing,
                rss: None,
                notice: None,
            }
        }
    }

    #[test]
    fn sibling_apps_and_new_builds_have_separate_conversations() {
        let mut app = App::new();
        let mut agents = Agents::new(Arc::new(gedk::T3CodeTransport::new(PathBuf::from("t3"))));
        let mut f = Fixture::new();
        let first = agents.controller_for(&f.discovery, &f.target, &mut app);
        let reopened = agents.controller_for(&f.discovery, &f.target, &mut app);
        assert_eq!(first.entity_id(), reopened.entity_id());
        f.target.package = "sibling".into();
        let sibling = agents.controller_for(&f.discovery, &f.target, &mut app);
        let build = agents.controller_for_workspace(
            f.discovery.workspace_root,
            "Workbench".into(),
            None,
            &mut app,
        );
        assert_ne!(first.entity_id(), sibling.entity_id());
        assert_ne!(first.entity_id(), build.entity_id());
        assert_ne!(sibling.entity_id(), build.entity_id());
    }

    fn diag_at(file: &str) -> Diagnostic {
        Diagnostic {
            level: Level::Error,
            code: Some("E0308".into()),
            message: "mismatched types".into(),
            file: Some(PathBuf::from(file)),
            line: 3,
            column: 9,
            label: None,
            rendered: "é".repeat(DIAGNOSTIC_CAP),
        }
    }

    #[test]
    fn context_rows_name_the_project_module_build_and_recent_log() {
        let f = Fixture::new();
        let rows = context_rows(&f.view());
        let get = |k: &str| rows.iter().find(|(l, _)| l == k).map(|(_, v)| v.clone());
        assert_eq!(get("Project").as_deref(), Some("/code/ok-modules"));
        assert_eq!(get("Module").as_deref(), Some("counter 0.2.0"));
        assert_eq!(get("Build").as_deref(), Some("7 built in 1.8 s"));
        assert_eq!(get("Clock").as_deref(), Some("3.50 s"));
        assert_eq!(get("State").as_deref(), Some("1 values, schema 1: [4]"));
        let log = get("Recent log").unwrap();
        assert_eq!(log.lines().count(), SNAPSHOT_LOG_LINES);
        assert!(log.starts_with("line 10") && log.ends_with("line 29"));
        assert!(get("Last error").is_none());
    }

    #[test]
    fn preview_target_reports_module_logical_coordinates() {
        let f = Fixture::new();
        let pane = Bounds::new(point(px(10.0), px(60.0)), Size::new(px(600.0), px(400.0)));
        let t = preview_target(&f.view(), (120.0, 40.0), pane);
        assert_eq!(t.pointer, point(px(120.0), px(40.0)));
        assert_eq!(t.viewport, Size::new(px(480.0), px(280.0)));
        assert_eq!(t.name.as_deref(), Some("counter preview"));
        assert_eq!(
            t.description.as_deref(),
            Some("Pointer at (120, 40) in a 960×560 frame at scale 2")
        );
        assert_eq!(t.bounds, Some(pane));
        assert_eq!(t.ancestors, vec!["Workbench", "ok-modules", "counter"]);
        assert!(!t.app_context.is_empty());
    }

    #[test]
    fn diagnostic_target_scopes_gedk_files_and_caps_the_text() {
        let ok = Path::new("/src/godot-platform-rs");
        let (t, scope) =
            diagnostic_target(&diag_at("/src/godot-platform-rs/crates/a.rs"), Some(ok));
        assert_eq!(scope, FixHereScope::Gedk);
        assert_eq!(t.name.as_deref(), Some("error[E0308]: mismatched types"));
        assert_eq!(
            t.value.as_deref(),
            Some("/src/godot-platform-rs/crates/a.rs:3:9")
        );
        let text = t.description.unwrap();
        assert!(text.len() <= DIAGNOSTIC_CAP && text.len() > DIAGNOSTIC_CAP - 2);
        let (_, scope) =
            diagnostic_target(&diag_at("/code/ok-modules/counter/src/lib.rs"), Some(ok));
        assert_eq!(scope, FixHereScope::App);
        let (_, scope) = diagnostic_target(&diag_at("/src/godot-platform-rs/a.rs"), None);
        assert_eq!(scope, FixHereScope::App);
    }

    #[test]
    fn write_shot_writes_a_png_and_keeps_the_newest() {
        let dir = std::env::temp_dir().join(format!("btv-wb-shots-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let frame = RgbaFrame {
            width: 2,
            height: 2,
            scale: 1.0,
            pixels: vec![255u8; 16].into(),
            seq: 1,
        };
        let mut paths = Vec::new();
        for _ in 0..SHOTS_KEPT + 3 {
            paths.push(write_shot(&dir, &frame).unwrap());
        }
        let first = fs::read(paths.last().unwrap()).unwrap();
        assert_eq!(&first[..8], &png::SIGNATURE);
        let kept = fs::read_dir(&dir).unwrap().count();
        assert_eq!(kept, SHOTS_KEPT);
        assert!(paths.last().unwrap().exists());
        assert!(!paths[0].exists());
        let bad = RgbaFrame {
            pixels: vec![0u8; 3].into(),
            ..frame
        };
        assert!(write_shot(&dir, &bad).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Returns the width and height a PNG's IHDR declares.
    fn png_size(bytes: &[u8]) -> (u32, u32) {
        let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        (w, h)
    }

    #[test]
    fn a_hidpi_frame_is_shrunk_under_the_image_upload_cap() {
        // Fit in a 1550×940 pane at window scale 2 renders 3100×1880, which stored whole is a
        // 23 MB PNG that T3 Code refuses (its cap is 10 MiB).
        let dir = std::env::temp_dir().join(format!("btv-wb-shots-big-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let frame = RgbaFrame {
            width: 3100,
            height: 1880,
            scale: 2.0,
            pixels: vec![200u8; 3100 * 1880 * 4].into(),
            seq: 1,
        };
        let path = write_shot(&dir, &frame).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(png_size(&bytes), (1568, 951));
        assert!(bytes.len() < 10 * 1024 * 1024, "{} bytes", bytes.len());
        // The largest snapshot possible, square at the cap, still fits: signature, IHDR,
        // IDAT's zlib header, stored blocks and checksum, and IEND.
        let side = SHOT_MAX_SIDE as usize;
        let raw = (side * 4 + 1) * side;
        let largest = 8 + 25 + 12 + 2 + raw + raw.div_ceil(65_535) * 5 + 4 + 12;
        assert!(largest < 10 * 1024 * 1024, "{largest} bytes");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shrink_averages_the_pixels_each_output_pixel_covers() {
        // 4×2 to 2×1: each output pixel averages a 2×2 block.
        #[rustfmt::skip]
        let pixels: Vec<u8> = vec![
            0, 0, 0, 255,     100, 0, 0, 255,   10, 10, 10, 0,   10, 10, 10, 0,
            0, 0, 0, 255,     100, 0, 0, 255,   10, 10, 10, 0,   30, 30, 30, 0,
        ];
        let frame = RgbaFrame {
            width: 4,
            height: 2,
            scale: 1.0,
            pixels: pixels.into(),
            seq: 1,
        };
        let (w, h, out) = shrink(&frame, 2);
        assert_eq!((w, h), (2, 1));
        assert_eq!(&out[..], &[50, 0, 0, 255, 15, 15, 15, 0]);
        // A frame that fits is not copied.
        let (w, h, out) = shrink(&frame, 4);
        assert_eq!((w, h), (4, 2));
        assert!(matches!(out, Cow::Borrowed(_)));
        // A thin frame keeps at least one pixel across.
        let thin = RgbaFrame {
            width: 4000,
            height: 1,
            scale: 1.0,
            pixels: vec![7u8; 16_000].into(),
            seq: 1,
        };
        let (w, h, out) = shrink(&thin, SHOT_MAX_SIDE);
        assert_eq!((w, h), (SHOT_MAX_SIDE, 1));
        assert!(out.iter().all(|&b| b == 7));
    }

    #[test]
    fn spawn_shot_writes_on_its_own_thread_and_reports_the_path() {
        let dir = std::env::temp_dir().join(format!("btv-wb-shots-bg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let frame = Arc::new(RgbaFrame {
            width: 3,
            height: 3,
            scale: 1.0,
            pixels: vec![9u8; 36].into(),
            seq: 4,
        });
        let jobs: Vec<ShotJob> = (0..3)
            .map(|_| spawn_shot(dir.clone(), Arc::clone(&frame), &Default::default()).unwrap())
            .collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut paths = Vec::new();
        for job in &jobs {
            let path = loop {
                if let Some(result) = job.try_take() {
                    break result.unwrap();
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the shot never finished"
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            };
            assert_eq!(png_size(&fs::read(&path).unwrap()), (3, 3));
            paths.push(path);
        }
        // Three threads in one millisecond still get three files.
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn activity_roles_follow_the_same_rail_for_build_fix_and_workspace() {
        let fixture = Fixture::new();
        let contract = crate::workbench::template::ACTIVITY_RAIL;
        let legacy: RailsConfig = serde_json::from_str(r#"{"api_cheat_sheet":false}"#).unwrap();
        assert!(legacy.activity_feedback);
        for enabled in [true, false] {
            let rails = RailsConfig { activity_feedback: enabled, ..legacy };
            let build = new_app_target_with_rails(Path::new("/code"), (0., 0.), &rails);
            let fix = preview_target_with_rails(
                &fixture.view(), (0., 0.), Bounds::from_xywh(0., 0., 800., 600.), &rails,
            );
            for target in [build, fix] {
                assert_eq!(target.app_context.iter().any(|(_, v)| v == contract), enabled);
            }
            assert_eq!(rails.agents_md_block().contains(contract), enabled);
            assert_eq!(rails.summary().contains("activity-feedback"), enabled);
        }
    }

    #[test]
    fn new_app_target_names_the_new_app_and_carries_coords_and_instructions() {
        let t = new_app_target(Path::new("/code/ok-modules"), (120.0, 240.0));
        assert_eq!(t.name.as_deref(), Some("New app on the canvas"));
        assert_eq!(t.short_label(), "\"New app on the canvas\"");
        let get = |k: &str| {
            t.app_context
                .iter()
                .find(|(l, _)| l == k)
                .map(|(_, v)| v.as_str())
        };
        assert!(get("Canvas position").unwrap().starts_with("(120, 240)"));
        assert_eq!(get("Workspace"), Some("/code/ok-modules"));
        assert!(get("Goal").unwrap().contains("AGENTS.md"));
        assert!(get("Naming").unwrap().contains("kebab-case"));
        assert!(get("BEAM/Nerves Node Bus rail")
            .unwrap()
            .contains("{:packet, 4}"));
        assert!(get("Style rail (hard)")
            .unwrap()
            .contains("Keep panel text minimal"));
        assert_eq!(get("Target shape"), Some("Sandbox (create_app binary)"));

        let mut sb_rails = RailsConfig::default();
        sb_rails.target_shape = TargetShape::Sandbox;
        sb_rails.beam_node_bus = false;
        let t2 = new_app_target_with_rails(Path::new("/code/ok-modules"), (10.0, 20.0), &sb_rails);
        let get2 = |k: &str| {
            t2.app_context
                .iter()
                .find(|(l, _)| l == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get2("Target shape"), Some("Sandbox (create_app binary)"));
        assert!(get2("BEAM/Nerves Node Bus rail").is_none());
    }
}
