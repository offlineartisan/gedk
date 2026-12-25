//! First-class "Fix right here" right-click context menu and agent chat popup for `gedk`.
//!
//! Any `gedk` application can wrap its root element with [`FixHereExt::fix_here_host`] to
//! give users an accessible right-click context menu (`MouseButton::Right`, `Menu` key, or
//! `Shift+F10`) and an in-window agent chat dialog. Right-clicking captures the accessibility
//! target under the pointer (role, name, value, bounds, semantic ancestor trail, viewport size,
//! and optional host-app metadata) and lets the user talk directly to their local coding agent
//! (defaulting to the local **T3 Code** instance via [`T3CodeTransport`]) to inspect or fix the
//! app or its vendored `gedk` checkout in place.
//!
//! # The popup is a thread
//!
//! The chat is a relay onto a thread of the agent host, and it does what the thread does:
//!
//! | A T3 Code thread | In the popup |
//! | --- | --- |
//! | Shows every turn, wherever it was typed | The transcript mirrors the thread on each poll, Markdown rendered |
//! | Takes a message while the agent works | The message is queued as the next turn |
//! | Asks a question, waits for an answer | "Waiting for your reply"; the next message answers it |
//! | Runs for hours | Polling backs off and never gives up; closing the popup keeps the run tracked |
//! | Has a title, model, branch, permission mode | Header and **Settings** |
//! | Model and options can change mid-thread | **Settings** → Change Model |
//! | Can run in its own git worktree | **Settings** → worktree switch; **Changes** reads the worktree |
//! | Waits on subagents | "Waiting on background tasks", with their names |
//! | Has subagent threads | **View** opens one, read-only; **Back to Parent Thread** returns |
//! | Lives in a project's thread list | **Threads** lists them; picking one continues it here |
//! | Shows what the agent changed | **Changes**: files and diff since the thread started |
//! | Can be stopped | **Stop** |
//! | Takes a message into the run in progress, or restarts with it | **Steer Now**, **Restart With This** |
//! | Starts over without its earlier context | The fresh-context box above the composer |
//! | Takes uploaded images and files | Dropped or picked files are uploaded with the message |
//! | Asks a question with choices | A card with a button, radio or checkbox per choice |
//! | Holds queued messages | **Queued for later turns**: edit, reorder, steer with, cancel |
//! | Logs every tool call | **Activity**, with paging |
//! | Is renamed, pinned, snoozed, marked done or unread, archived | **Settings** → Manage thread |
//! | Starts in a permission mode or in plan mode | **Settings** → Permissions |
//! | Offers every model the server has | The model picker, with each model's options |
//! | Asks permission before an action | A card with the request and a button per answer |
//! | Changes permission mode or plan mode while it runs | **Settings** → Permissions |
//!
//! [`AgentCapabilities`] tells the popup which of these a transport supports. For T3 Code the
//! rows from **Can be stopped** down need a connection the user approves once
//! ([`FixHereController::connect_transport`]); without it, attached files travel as paths the
//! agent opens.
//!
//! The last two rows need a second grant, **Settings** → Answer Approvals Here
//! ([`FixHereController::allow_approvals`]). T3 Code takes an approval and a mode change only
//! from a signed-in client, so the transport asks the `t3` command for a client session with
//! two scopes and a set lifetime, keeps its token in memory, and revokes it when the user
//! turns the grant off or the transport is dropped. Until then the popup names the waiting
//! approval and opens the thread in T3 Code.

pub mod diagnostics;
mod host_actions;
mod hot_plan;
mod json;
mod markdown;
mod mcp;
mod project_config;
mod reload;
pub mod snapshot;
mod t3_client;
mod t3_mcp;
mod transcript;
mod transport;
mod upstream;
mod view;
mod ws;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gedk_platform::{AccessibilityRole, FileDialogMode, FileDialogOptions, Modifiers};

use crate::a11y::AccessibilityNodeSpec;
use crate::app::{App, Context};
use crate::dispatch::{DispatchPhase, KeyDownEvent, MouseButton, MouseDownEvent};
use crate::element::{AnyElement, Element, ElementId, GlobalElementId, IntoElement};
use crate::elements::{MenuItem, TextInputState, menu};
use crate::entity::{Entity, Subscription, WeakEntity};
use crate::executor::Task;
use crate::geometry::{Bounds, Pixels, Point, Size, px};
use crate::layout::LayoutId;
use crate::scroll::ScrollHandle;
use crate::window::Window;

use transcript::{Transcript, compose_opening_message};
use upstream::{collect_local_git_patch, git_head_commit};

pub use diagnostics::{BuildErrorOrigin, ParsedBuildDiagnostics, parse_cargo_json_diagnostics};
pub use project_config::{GEDK_CONFIG_FILENAME, GEDK_DOT_CONFIG_FILENAME, GedkProjectConfig};
pub use reload::{
    CargoBuildSpec, CargoFixHereReloader, FileStamp, FixHereApplyPlan, FixHereApplyResult,
    FixHereReloadContext, FixHereReloadPrepared, FixHereReloadState, FixHereReloader, HotLibrary,
    HotModuleAbiError, HotModuleAbiHeader, PLATFORM_BUILD_ID, PLATFORM_RUSTC_VERSION,
    PLATFORM_SOURCE_HASH, WorkspaceBaseline, allocate_staged_library_paths,
    capture_workspace_baseline, collect_changed_files, collect_changed_files_since_baseline,
    compute_change_fingerprint, extract_cargo_error_summary, hash_platform_source_dir,
    runtime_platform_build_id, runtime_platform_source_hash, runtime_rustc_version, stage_library,
    verify_hot_module_abi,
};
pub use snapshot::{
    GEDK_PATCH_CRATES, GedkPatchOverride, GedkSnapshot, default_hot_target_dir,
    default_snapshot_cache_dir, detect_patch_crates_io_support, prune_old_snapshots,
};
pub use transport::{
    AgentActivityItem, AgentActivityPage, AgentApprovalOption, AgentApprovalRequest,
    AgentBackgroundTask, AgentCapabilities, AgentConnection, AgentModelOffer, AgentModelOption,
    AgentModelSelection, AgentPendingRequest, AgentQuestion, AgentQuestionOption,
    AgentQueuedMessage, AgentSendMode, AgentSendOptions, AgentStartRequest, AgentStartResponse,
    AgentThreadAction, AgentThreadSnapshot, AgentThreadSummary, AgentTransport,
    AgentWorktreeRequest, FixHereMessage, FixHereMessageRole, T3CodeTransport,
    default_t3_binary_path,
};
pub use upstream::FixHerePatchPreview;

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);
const DEFAULT_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(10);
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// A run older than this is polled at twice the interval, and past the second mark at four times.
const POLL_BACKOFF_FIRST: Duration = Duration::from_secs(120);
const POLL_BACKOFF_SECOND: Duration = Duration::from_secs(600);
/// Polls that may fail in a row before the popup reports the error and stops polling.
const MAX_POLL_FAILURES: u32 = 3;
const DEFAULT_MAX_RENDERED_MESSAGES: usize = 60;
const MAX_LISTED_THREADS: usize = 40;
const ATTACHMENTS_HEADING: &str = "Attached files:";
const LOADING_THREAD_NOTICE: &str = "Loading the thread…";
const READ_ONLY_NOTICE: &str = "This thread is read-only. Go back to its parent to send a message.";

/// Which checkout the agent should inspect and modify.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FixHereScope {
    /// Target the host application's repository (e.g. BTV).
    #[default]
    App,
    /// Target the vendored or local `gedk` source checkout.
    Gedk,
}

impl FixHereScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::App => "App",
            Self::Gedk => "gedk",
        }
    }
}

/// Snapshot of the UI target captured at right-click or context-menu-key time.
#[derive(Debug, Clone, PartialEq)]
pub struct FixHereTarget {
    pub pointer: Point<Pixels>,
    pub viewport: Size<Pixels>,
    pub role: Option<AccessibilityRole>,
    pub name: Option<String>,
    pub value: Option<String>,
    pub description: Option<String>,
    pub bounds: Option<Bounds<Pixels>>,
    pub ancestors: Vec<String>,
    pub app_context: Vec<(String, String)>,
}

impl Default for FixHereTarget {
    fn default() -> Self {
        Self {
            pointer: Point::ZERO,
            viewport: Size::new(px(0.0), px(0.0)),
            role: None,
            name: None,
            value: None,
            description: None,
            bounds: None,
            ancestors: Vec::new(),
            app_context: Vec::new(),
        }
    }
}

impl FixHereTarget {
    /// Captures the deepest visible accessibility node under `pt`, along with its semantic
    /// ancestor trail and viewport metadata.
    pub fn capture_at(
        window: &Window,
        pt: Point<Pixels>,
        app_context: Vec<(String, String)>,
    ) -> Self {
        let specs = window.accessibility_specs();
        let best = find_deepest_a11y_at(specs, pt);
        Self::from_spec(window, pt, best, specs, app_context)
    }

    /// The optional Workbench panel extension returns only the requested hit, never
    /// the tree or editable field contents. Bound strings before crossing the ABI.
    #[cfg(any(feature = "renderer-gpu", feature = "renderer-software"))]
    pub(crate) fn panel_hit_json(&self) -> Option<String> {
        use json::JsonVal as J;
        let role = self.role?;
        let bounds = self.bounds?;
        let text = |s: &Option<String>| {
            s.as_ref()
                .map(|s| J::string(truncate_chars(s, 160)))
                .unwrap_or(J::Null)
        };
        Some(
            J::object([
                ("role", J::string(format!("{role:?}"))),
                ("name", text(&self.name)),
                ("description", text(&self.description)),
                (
                    "bounds",
                    J::Array(
                        [
                            bounds.origin.x,
                            bounds.origin.y,
                            bounds.size.width,
                            bounds.size.height,
                        ]
                        .map(|v| J::Number(f64::from(v.0)))
                        .into(),
                    ),
                ),
                (
                    "ancestors",
                    J::Array(self.ancestors.iter().map(J::string).collect()),
                ),
            ])
            .to_json(),
        )
    }

    /// Captures the currently focused accessibility node (used for `Menu` / `Shift+F10`).
    pub fn capture_focused(window: &Window, app_context: Vec<(String, String)>) -> Self {
        let specs = window.accessibility_specs();
        let best = window
            .focused_id()
            .and_then(|fid| specs.iter().find(|s| !s.hidden && s.focus_id == Some(fid)));
        let pt = best
            .map(|s| {
                Point::new(
                    px(s.bounds.origin.x.0 + s.bounds.size.width.0 * 0.5),
                    px(s.bounds.origin.y.0 + s.bounds.size.height.0 * 0.5),
                )
            })
            .unwrap_or_else(|| window.mouse_position());
        Self::from_spec(window, pt, best, specs, app_context)
    }

    fn from_spec(
        window: &Window,
        pointer: Point<Pixels>,
        spec: Option<&AccessibilityNodeSpec>,
        all_specs: &[AccessibilityNodeSpec],
        app_context: Vec<(String, String)>,
    ) -> Self {
        let viewport = window.viewport_size();
        let Some(spec) = spec else {
            return Self {
                pointer,
                viewport,
                app_context,
                ..Default::default()
            };
        };
        let ancestors = collect_ancestor_labels(spec, all_specs);
        Self {
            pointer,
            viewport,
            role: Some(spec.role),
            name: spec.name.clone().filter(|s| !s.trim().is_empty()),
            value: spec.value.clone().filter(|s| !s.trim().is_empty()),
            description: spec.description.clone().filter(|s| !s.trim().is_empty()),
            bounds: Some(spec.bounds),
            ancestors,
            app_context,
        }
    }

    /// Short human-readable description suitable for menu items and badge headers.
    pub fn short_label(&self) -> String {
        if let Some(name) = self.name.as_deref().or(self.value.as_deref()) {
            let trimmed = truncate_chars(name.trim(), 36);
            if let Some(role) = self.role {
                return format!("{role:?} \"{trimmed}\"");
            }
            return format!("\"{trimmed}\"");
        }
        if let Some(role) = self.role {
            return format!(
                "{role:?} @ ({:.0}, {:.0})",
                self.pointer.x.0, self.pointer.y.0
            );
        }
        format!("({:.0}, {:.0})", self.pointer.x.0, self.pointer.y.0)
    }

    /// Compact context block included in the first agent prompt and clipboard export.
    pub fn to_context_markdown(
        &self,
        app_name: &str,
        scope: FixHereScope,
        target_dir: &Path,
        gedk_dir: Option<&Path>,
    ) -> String {
        let mut out = String::new();
        out.push_str(transcript::CONTEXT_HEADING);
        out.push('\n');
        out.push_str(&format!("- App: {app_name}\n"));
        out.push_str(&format!("- Fix scope: {}\n", scope.label()));
        out.push_str(&format!("- Working checkout: {}\n", target_dir.display()));
        if let Some(ok_dir) = gedk_dir {
            out.push_str(&format!("- gedk source: {}\n", ok_dir.display()));
        }
        out.push_str(&format!(
            "- Pointer: ({:.0}, {:.0}) in viewport {:.0}x{:.0}\n",
            self.pointer.x.0, self.pointer.y.0, self.viewport.width.0, self.viewport.height.0
        ));
        if let Some(role) = self.role {
            out.push_str(&format!("- Element role: {role:?}\n"));
        }
        if let Some(ref name) = self.name {
            out.push_str(&format!(
                "- Element name: {}\n",
                truncate_chars(name.trim(), 160)
            ));
        }
        if let Some(ref value) = self.value
            && self.name.as_deref() != Some(value.as_str())
        {
            out.push_str(&format!(
                "- Element value: {}\n",
                truncate_chars(value.trim(), 160)
            ));
        }
        if let Some(ref desc) = self.description {
            out.push_str(&format!(
                "- Element description: {}\n",
                truncate_chars(desc.trim(), 160)
            ));
        }
        if let Some(b) = self.bounds {
            out.push_str(&format!(
                "- Element bounds: ({:.0}, {:.0}) {:.0}x{:.0}\n",
                b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0
            ));
        }
        if !self.ancestors.is_empty() {
            out.push_str(&format!(
                "- Ancestor chain: {}\n",
                self.ancestors.join(" > ")
            ));
        }
        for (k, v) in &self.app_context {
            if !k.trim().is_empty() && !v.trim().is_empty() {
                out.push_str(&format!("- {k}: {v}\n"));
            }
        }
        out
    }
}

fn find_deepest_a11y_at(
    specs: &[AccessibilityNodeSpec],
    pt: Point<Pixels>,
) -> Option<&AccessibilityNodeSpec> {
    let mut best: Option<(&AccessibilityNodeSpec, f32, usize)> = None;
    for (idx, spec) in specs.iter().enumerate() {
        if spec.hidden {
            continue;
        }
        let b = spec.bounds;
        if b.size.width.0 <= 0.0 || b.size.height.0 <= 0.0 {
            continue;
        }
        if !b.contains(pt) {
            continue;
        }
        let area = b.size.width.0 * b.size.height.0;
        let dominated = match best {
            None => true,
            Some((prev, prev_area, prev_idx)) => {
                let prev_named = prev.name.as_deref().is_some_and(|s| !s.trim().is_empty())
                    || prev.value.as_deref().is_some_and(|s| !s.trim().is_empty());
                let cur_named = spec.name.as_deref().is_some_and(|s| !s.trim().is_empty())
                    || spec.value.as_deref().is_some_and(|s| !s.trim().is_empty());
                if (area - prev_area).abs() < 4.0 {
                    (cur_named && !prev_named) || (cur_named == prev_named && idx > prev_idx)
                } else {
                    area < prev_area
                }
            }
        };
        if dominated {
            best = Some((spec, area, idx));
        }
    }
    best.map(|(spec, _, _)| spec)
}

fn collect_ancestor_labels(
    leaf: &AccessibilityNodeSpec,
    all_specs: &[AccessibilityNodeSpec],
) -> Vec<String> {
    let by_key: HashMap<u64, &AccessibilityNodeSpec> =
        all_specs.iter().map(|s| (s.key, s)).collect();
    let mut chain = Vec::new();
    let mut current = leaf.parent_key;
    let mut depth = 0usize;
    while let Some(parent_key) = current {
        if depth >= 8 {
            break;
        }
        depth += 1;
        let Some(parent) = by_key.get(&parent_key).copied() else {
            break;
        };
        let label = match parent.name.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(name) => format!("{:?} \"{}\"", parent.role, truncate_chars(name.trim(), 28)),
            None => format!("{:?}", parent.role),
        };
        chain.push(label);
        current = parent.parent_key;
    }
    chain.reverse();
    chain
}

/// Most nodes a panel reports to its host. Workbench chrome uses far fewer.
const PANEL_A11Y_NODES: usize = 400;

/// The visible accessibility nodes of a module panel, in tree order, for a host that
/// mirrors them for assistive technology. Keys are strings because they are 64-bit.
/// A node whose ancestor is hidden is left out with it.
pub(crate) fn panel_a11y_json(window: &Window) -> String {
    use json::JsonVal as J;
    let text = |s: &Option<String>, max: usize| {
        s.as_ref()
            .map(|s| J::string(truncate_chars(s, max)))
            .unwrap_or(J::Null)
    };
    let flag = |b: Option<bool>| b.map(J::Bool).unwrap_or(J::Null);
    let focused = window.focused_id();
    let mut skipped = std::collections::HashSet::new();
    let mut nodes = Vec::new();
    for s in window.accessibility_specs() {
        if s.hidden || s.parent_key.is_some_and(|p| skipped.contains(&p)) {
            skipped.insert(s.key);
            continue;
        }
        if nodes.len() == PANEL_A11Y_NODES {
            break;
        }
        let b = s.bounds;
        nodes.push(J::object([
            ("key", J::string(s.key.to_string())),
            (
                "parent",
                s.parent_key
                    .map(|p| J::string(p.to_string()))
                    .unwrap_or(J::Null),
            ),
            ("role", J::string(format!("{:?}", s.role))),
            ("name", text(&s.name, 160)),
            ("description", text(&s.description, 240)),
            ("value", text(&s.value, 2000)),
            (
                "bounds",
                J::Array(
                    [b.origin.x, b.origin.y, b.size.width, b.size.height]
                        .map(|v| J::Number(f64::from(v.0)))
                        .into(),
                ),
            ),
            ("disabled", J::Bool(s.disabled)),
            ("checked", flag(s.checked)),
            ("selected", flag(s.selected)),
            ("expanded", flag(s.expanded)),
            ("live", J::Bool(s.live)),
            ("read_only", J::Bool(s.read_only)),
            (
                "focused",
                J::Bool(focused.is_some() && s.focus_id == focused),
            ),
            ("clickable", J::Bool(s.on_click.is_some())),
        ]));
    }
    J::Array(nodes).to_json()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        let Some(ch) = chars.next() else {
            return out;
        };
        out.push(ch);
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Auto-detects the local or vendored `gedk` source checkout when present on disk.
///
/// Checks `GEDK_SOURCE_DIR` first, then falls back to the compile-time workspace root of
/// `gedk` (`CARGO_MANIFEST_DIR/../..`).
pub fn default_gedk_source_dir() -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os("GEDK_SOURCE_DIR").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(env_dir);
        if path.exists() {
            return Some(path);
        }
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(manifest_dir);
    if let Some(origin) = snapshot::resolve_snapshot_origin(workspace_root) {
        return Some(origin);
    }
    if workspace_root.join("Cargo.toml").exists() {
        Some(workspace_root.to_path_buf())
    } else if manifest_dir.exists() {
        Some(manifest_dir.to_path_buf())
    } else {
        None
    }
}

/// Current lifecycle status of the active Fix-Right-Here agent session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FixHereThreadState {
    #[default]
    Idle,
    /// A message typed here is on its way and no run has been seen yet.
    Sending,
    Running,
    /// The turn ended, and the thread waits on background work such as a subagent.
    WaitingOnTasks,
    /// The agent asked a question or needs an approval. The next message answers it.
    WaitingForInput,
    Completed,
    /// The run was interrupted or cancelled.
    Stopped,
    Error(String),
}

impl FixHereThreadState {
    pub fn badge_label(&self) -> &'static str {
        match self {
            Self::Idle => "Ready",
            Self::Sending => "Sending to agent…",
            Self::Running => "Agent working…",
            Self::WaitingOnTasks => "Waiting on background tasks",
            Self::WaitingForInput => "Waiting for your reply",
            Self::Completed => "Agent replied",
            Self::Stopped => "Stopped",
            Self::Error(_) => "Error",
        }
    }

    /// `true` while the agent host is doing something that will change the thread.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Sending | Self::Running | Self::WaitingOnTasks)
    }
}

/// Section of the Fix-Right-Here popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FixHereTab {
    /// Transcript and composer.
    #[default]
    Chat,
    /// The thread's activity log: tool calls, notices and messages
    /// ([`AgentCapabilities::activity`]).
    Activity,
    /// What changed in the checkout since the thread started.
    Changes,
    /// The project's threads, to resume one.
    Threads,
    /// Model, worktree and thread details.
    Settings,
}

impl FixHereTab {
    pub const ALL: [Self; 5] = [
        Self::Chat,
        Self::Activity,
        Self::Changes,
        Self::Threads,
        Self::Settings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Activity => "Activity",
            Self::Changes => "Changes",
            Self::Threads => "Threads",
            Self::Settings => "Settings",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or_default()
    }
}

/// How many activity entries the Activity tab reads.
const ACTIVITY_LIMIT: usize = 60;

/// What a poll read besides the thread itself. `None` means "not asked for".
#[derive(Default)]
struct PollExtras {
    requests: Option<Vec<AgentPendingRequest>>,
    approvals: Option<Vec<AgentApprovalRequest>>,
    queue: Option<Vec<AgentQueuedMessage>>,
    activity: Option<AgentActivityPage>,
    /// An extra read failed; the connection may be gone.
    failed: bool,
}

/// Facts about the active thread that the agent host reported on the latest poll.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FixHereThreadDetails {
    pub title: Option<String>,
    pub branch: Option<String>,
    pub worktree_path: Option<PathBuf>,
    pub runtime_mode: Option<String>,
    pub interaction_mode: Option<String>,
    pub pending_request_count: usize,
    pub background_tasks: Vec<AgentBackgroundTask>,
    pub run_count: usize,
    pub item_count: usize,
    pub pull_request: Option<String>,
    /// Thread that started this one, for a subagent's thread.
    pub parent_thread_id: Option<String>,
    /// The thread takes no messages.
    pub read_only: bool,
    pub archived: bool,
    /// The user marked the thread as done.
    pub settled: bool,
    pub pinned: bool,
    pub snoozed: bool,
    /// ISO 8601 UTC time a snoozed thread comes back.
    pub snoozed_until: Option<String>,
}

pub type ContextProvider = Rc<dyn Fn(&Window, &App) -> Vec<(String, String)>>;
pub type ExtraMenuItemsProvider =
    Rc<dyn Fn(&FixHereTarget, &mut Window, &mut App) -> Vec<MenuItem>>;
pub type HotReloadHandler =
    Rc<dyn Fn(&FixHereReloadPrepared, &mut Window, &mut App) -> FixHereApplyResult>;
pub type RestartHandler = Rc<dyn Fn(Option<&Path>, &mut Window, &mut App) -> Result<(), String>>;

/// Configuration for [`FixHereController`].
#[derive(Clone)]
pub struct FixHereConfig {
    pub app_name: String,
    pub project_root: PathBuf,
    pub vendored_gedk: Option<PathBuf>,
    pub transport: Arc<dyn AgentTransport>,
    pub context_provider: Option<ContextProvider>,
    pub extra_menu_items: Option<ExtraMenuItemsProvider>,
    /// Optional reloader that automatically applies Fix-Right-Here edits live when possible or
    /// rebuilds and prompts to restart when required.
    pub reloader: Option<Arc<dyn FixHereReloader>>,
    /// Whether completed Fix-Right-Here turns automatically run `reloader` (default `true`).
    pub auto_reload: bool,
    /// Whether new Fix-Right-Here threads default to running in an isolated git worktree when
    /// the transport supports worktrees (default `true`).
    pub default_use_worktree: bool,
    /// UI-thread callback invoked when `reloader` produces [`FixHereReloadPrepared::HotReady`].
    pub on_hot_reload: Option<HotReloadHandler>,
    /// UI-thread callback invoked after the user confirms the restart prompt.
    pub on_restart_confirmed: Option<RestartHandler>,
    /// Time between polls while the agent works. It doubles after two minutes and again after
    /// ten, so a long run costs few polls.
    pub poll_interval: Duration,
    /// Time between polls while the popup is open and the thread is idle. These polls pick up
    /// turns started from another client.
    pub idle_poll_interval: Duration,
    /// Ask the agent host to title new threads from the first message.
    pub generate_title: bool,
    /// How many of the latest messages the transcript draws before "Show earlier messages".
    pub max_rendered_messages: usize,
}

impl FixHereConfig {
    /// Creates a config targeting `project_root` with the default local [`T3CodeTransport`].
    pub fn for_t3_code(app_name: impl Into<String>, project_root: impl Into<PathBuf>) -> Self {
        Self {
            app_name: app_name.into(),
            project_root: project_root.into(),
            vendored_gedk: default_gedk_source_dir(),
            transport: Arc::new(T3CodeTransport::default()),
            context_provider: None,
            extra_menu_items: None,
            reloader: None,
            auto_reload: true,
            default_use_worktree: true,
            on_hot_reload: None,
            on_restart_confirmed: None,
            poll_interval: DEFAULT_POLL_INTERVAL,
            idle_poll_interval: DEFAULT_IDLE_POLL_INTERVAL,
            generate_title: true,
            max_rendered_messages: DEFAULT_MAX_RENDERED_MESSAGES,
        }
    }

    /// Creates a config targeting `project_root` and applies `gedk.toml` (or `.gedk.toml`) if one
    /// exists in `project_root`.
    pub fn from_project_dir(app_name: impl Into<String>, project_root: impl Into<PathBuf>) -> Self {
        let root = project_root.into();
        let fallback_name = app_name.into();
        let mut config = Self::for_t3_code(fallback_name, root.clone());
        if let Ok(Some((_, project))) = GedkProjectConfig::load_from_dir(&root) {
            config = config.apply_project_config(&project);
        }
        config
    }

    /// Applies settings from a parsed [`GedkProjectConfig`].
    pub fn apply_project_config(mut self, project: &GedkProjectConfig) -> Self {
        if !project.app_name.trim().is_empty() {
            self.app_name = project.app_name.clone();
        }
        if let Some(ref vendor) = project.vendored_gedk {
            self.vendored_gedk =
                Some(GedkProjectConfig::resolve_path(&self.project_root, vendor));
        }
        self.poll_interval = Duration::from_millis(project.poll_interval_ms).max(MIN_POLL_INTERVAL);
        self.idle_poll_interval =
            Duration::from_millis(project.idle_poll_interval_ms).max(MIN_POLL_INTERVAL);
        self.generate_title = project.generate_title;
        self.max_rendered_messages = project.max_rendered_messages.max(1);
        self.auto_reload = project.auto_reload;

        let mut transport = match project.t3_binary {
            Some(ref bin) => {
                T3CodeTransport::new(GedkProjectConfig::resolve_path(&self.project_root, bin))
            }
            None => T3CodeTransport::default(),
        }
        .with_client_name(self.app_name.clone());
        if let Some(ref home) = project.t3_home {
            transport = transport.with_t3_home(Some(GedkProjectConfig::resolve_path(
                &self.project_root,
                home,
            )));
        }
        if let Some(ref origin) = project.t3_origin {
            transport = transport.with_origin(origin.clone());
        }
        if let (Some(provider), Some(model)) = (&project.provider, &project.model) {
            transport = transport.with_model(provider.clone(), model.clone());
        }
        if let Some(ref cred) = project.credential_file {
            transport = transport
                .with_credential_file(GedkProjectConfig::resolve_path(&self.project_root, cred));
        }
        self.transport = Arc::new(transport);
        self
    }

    pub fn vendored_gedk(mut self, path: Option<PathBuf>) -> Self {
        self.vendored_gedk = path;
        self
    }

    pub fn transport(mut self, transport: Arc<dyn AgentTransport>) -> Self {
        self.transport = transport;
        self
    }

    pub fn context_provider(
        mut self,
        f: impl Fn(&Window, &App) -> Vec<(String, String)> + 'static,
    ) -> Self {
        self.context_provider = Some(Rc::new(f));
        self
    }

    pub fn extra_menu_items(
        mut self,
        f: impl Fn(&FixHereTarget, &mut Window, &mut App) -> Vec<MenuItem> + 'static,
    ) -> Self {
        self.extra_menu_items = Some(Rc::new(f));
        self
    }

    /// Attaches a [`FixHereReloader`] so Fix Right Here automatically applies completed edits
    /// live when possible, or rebuilds and prompts the user to restart when required.
    pub fn reloader(mut self, reloader: Arc<dyn FixHereReloader>) -> Self {
        self.reloader = Some(reloader);
        self
    }

    /// Enables or disables automatic reload after an agent turn finishes (default `true`).
    pub fn auto_reload(mut self, enabled: bool) -> Self {
        self.auto_reload = enabled;
        self
    }

    /// Sets whether new Fix-Right-Here threads default to running in an isolated git worktree
    /// when the transport supports worktrees (default `true`).
    pub fn default_use_worktree(mut self, enabled: bool) -> Self {
        self.default_use_worktree = enabled;
        self
    }

    /// UI-thread handler that swaps in a prepared hot-reload artifact.
    pub fn on_hot_reload(
        mut self,
        f: impl Fn(&FixHereReloadPrepared, &mut Window, &mut App) -> FixHereApplyResult + 'static,
    ) -> Self {
        self.on_hot_reload = Some(Rc::new(f));
        self
    }

    /// UI-thread handler called only when the user clicks **Restart Now** on the restart prompt.
    pub fn on_restart_confirmed(
        mut self,
        f: impl Fn(Option<&Path>, &mut Window, &mut App) -> Result<(), String> + 'static,
    ) -> Self {
        self.on_restart_confirmed = Some(Rc::new(f));
        self
    }

    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval.max(MIN_POLL_INTERVAL);
        self
    }

    pub fn idle_poll_interval(mut self, interval: Duration) -> Self {
        self.idle_poll_interval = interval.max(MIN_POLL_INTERVAL);
        self
    }

    pub fn generate_title(mut self, generate: bool) -> Self {
        self.generate_title = generate;
        self
    }

    pub fn max_rendered_messages(mut self, messages: usize) -> Self {
        self.max_rendered_messages = messages.max(1);
        self
    }

    /// Returns the working directory for `scope`, falling back to `project_root` if no vendored
    /// `gedk` checkout is configured.
    pub fn target_dir_for(&self, scope: FixHereScope) -> &Path {
        match scope {
            FixHereScope::App => &self.project_root,
            FixHereScope::Gedk => self
                .vendored_gedk
                .as_deref()
                .unwrap_or(&self.project_root),
        }
    }
}

/// One transport call the send queue makes next.
enum SendStep {
    Start {
        id: u64,
        // Boxed: the request is far larger than the other variant.
        req: Box<AgentStartRequest>,
        target: FixHereTarget,
    },
    Send {
        id: u64,
        thread_id: String,
        text: String,
        target: FixHereTarget,
        /// Files to upload with the message.
        files: Vec<PathBuf>,
        /// Steer, restart or fresh context. The default is a plain message.
        options: AgentSendOptions,
    },
}

/// What a thread was started with, kept until the agent host answers.
struct StartedWith {
    project_dir: PathBuf,
    target: FixHereTarget,
    /// `HEAD` of the checkout when the thread started, for the change preview.
    base_commit: Option<String>,
    /// Pre-existing dirty working-tree baseline so unrelated edits don't poison reload planning.
    workspace_baseline: Option<WorkspaceBaseline>,
    /// Change fingerprint at thread start, for convergent idle reconciliation.
    baseline_fingerprint: Option<u64>,
    /// Files uploaded with the opening message.
    files: Vec<PathBuf>,
}

/// Tracks a message we just handed to the transport so a stale `"completed"` poll returned before
/// the agent host starts the new run cannot prematurely finish the turn and drop polling.
#[derive(Debug, Clone, Copy)]
struct AwaitingTurn {
    baseline_run_count: usize,
    baseline_agent_messages: usize,
    sent_at: Instant,
}

/// Reload continuity state preserved across in-process hot reloads or confirmed restarts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FixHereReloadSessionState {
    /// `HEAD` commit when the Fix Right Here thread started.
    pub base_commit: Option<String>,
    /// Fingerprint of the last set of edits already applied (or built for restart).
    pub last_applied_fingerprint: Option<u64>,
    /// Last `runCount` observed on the thread before the reload/restart.
    pub last_seen_run_count: usize,
    /// Per-file dirty baseline captured right after the last applied reload.
    pub workspace_baseline: Option<WorkspaceBaseline>,
}

/// Appends the attached file paths to what the user typed. The agent runs on this machine, so
/// a path is all it needs to open the file.
fn outgoing_text(prompt: &str, attachments: &[PathBuf]) -> String {
    if attachments.is_empty() {
        return prompt.to_string();
    }
    let mut out = format!("{prompt}\n\n{ATTACHMENTS_HEADING}\n");
    for path in attachments {
        out.push_str(&format!("- {}\n", path.display()));
    }
    out.trim_end().to_string()
}

fn map_remote_status(snap: &AgentThreadSnapshot) -> FixHereThreadState {
    if snap.waiting_for_input {
        return FixHereThreadState::WaitingForInput;
    }
    let status = snap.status.trim().to_ascii_lowercase();
    match status.as_str() {
        "running" | "starting" | "queued" | "preparing" => FixHereThreadState::Running,
        "waiting" => FixHereThreadState::WaitingOnTasks,
        "completed" | "idle" | "settled" => FixHereThreadState::Completed,
        "interrupted" | "cancelled" | "canceled" | "stopped" => FixHereThreadState::Stopped,
        "failed" | "error" => FixHereThreadState::Error(
            snap.error
                .clone()
                .unwrap_or_else(|| format!("Thread ended with status: {}", snap.status)),
        ),
        _ => FixHereThreadState::Running,
    }
}

/// Reads what the snapshot only counts: the questions, the queued messages and the activity log.
fn read_poll_extras(
    transport: &dyn AgentTransport,
    snap: &AgentThreadSnapshot,
    caps: &AgentCapabilities,
    wants_activity: bool,
) -> PollExtras {
    let mut extras = PollExtras::default();
    let thread_id = snap.thread_id.as_str();
    if caps.questions {
        extras.requests = Some(if snap.pending_request_count > 0 {
            transport.pending_requests(thread_id).unwrap_or_else(|_| {
                extras.failed = true;
                Vec::new()
            })
        } else {
            Vec::new()
        });
    }
    if caps.approvals {
        extras.approvals = Some(if snap.pending_request_count > 0 {
            transport.pending_approvals(thread_id).unwrap_or_else(|_| {
                extras.failed = true;
                Vec::new()
            })
        } else {
            Vec::new()
        });
    }
    if caps.queue_control {
        let busy = snap.waiting_for_input
            || map_remote_status(snap).is_active()
            || snap.status.eq_ignore_ascii_case("queued");
        extras.queue = Some(if busy {
            transport.queued_messages(thread_id).unwrap_or_else(|_| {
                extras.failed = true;
                Vec::new()
            })
        } else {
            Vec::new()
        });
    }
    if caps.activity && wants_activity {
        match transport.thread_activity(thread_id, ACTIVITY_LIMIT, None) {
            Ok(page) => extras.activity = Some(page),
            Err(_) => extras.failed = true,
        }
    }
    extras
}

fn format_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3_599 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3_600, (secs % 3_600) / 60),
    }
}

/// Stateful controller entity driving the Fix-Right-Here context menu, the agent chat popup,
/// and its send queue and thread polling.
pub struct FixHereController {
    config: FixHereConfig,
    menu_open: bool,
    menu_anchor: Point<Pixels>,
    open: bool,
    tab: FixHereTab,
    scope: FixHereScope,
    pending_target: FixHereTarget,
    active_target: FixHereTarget,
    target_revision: u64,
    developer_scope: bool,
    target_snapshot: Option<PathBuf>,
    expanded: bool,
    dialog_title: &'static str,
    target_starters: &'static [(&'static str, &'static str)],
    /// Target whose context block the active thread has already received.
    context_target: Option<FixHereTarget>,
    composer: Entity<TextInputState>,
    options_input: Entity<TextInputState>,
    title_input: Entity<TextInputState>,
    /// The thread title last copied into `title_input`.
    synced_title: Option<String>,
    activity_scroll: ScrollHandle,
    transcript_scroll: ScrollHandle,
    changes_scroll: ScrollHandle,
    threads_scroll: ScrollHandle,
    capabilities: Option<AgentCapabilities>,
    thread_id: Option<String>,
    thread_link: Option<String>,
    details: FixHereThreadDetails,
    status: FixHereThreadState,
    run_started_at: Option<Instant>,
    transcript: Transcript,
    show_all_messages: bool,
    attachments: Vec<PathBuf>,
    /// A later click must not redirect a queued request to a different control.
    outbox_targets: HashMap<u64, FixHereTarget>,
    /// Put before every message typed here, for hosts whose messages act on a part of the app.
    message_preamble: Option<String>,
    /// Whether the host draws the conversation outside the popup.
    shown_by_host: bool,
    /// Whether a message typed during a run joins that run instead of waiting for its end.
    steers_while_busy: bool,
    /// Every preamble used so far, to give an unsent message back as it was typed.
    used_preambles: Vec<String>,
    /// Files to upload with an outgoing message, by its transcript id.
    outbox_files: HashMap<u64, Vec<PathBuf>>,
    /// How to deliver an outgoing message that is not a plain next turn, by its transcript id.
    outbox_options: HashMap<u64, AgentSendOptions>,
    /// The next message starts a fresh agent context.
    fresh_context: bool,
    /// Queued message whose text is in the composer for editing.
    editing_queued: Option<String>,
    pending_requests: Vec<AgentPendingRequest>,
    /// Picked labels per `(request id, question id)`.
    question_picks: HashMap<(String, String), Vec<String>>,
    /// Permissions the thread waits on, when the transport can answer them.
    pending_approvals: Vec<AgentApprovalRequest>,
    /// What to tell the agent with a denial.
    approval_feedback: Entity<TextInputState>,
    /// The session for approvals is being opened or closed.
    operator_busy: bool,
    /// When the open session for approvals ends, as the agent host wrote it.
    operator_expiry: Option<String>,
    host_queue: Vec<AgentQueuedMessage>,
    activity: Vec<AgentActivityItem>,
    /// Position to read the page before the oldest loaded activity entry from.
    activity_earlier: Option<u64>,
    activity_loading: bool,
    /// Whole text of the activity entries the user opened, by position.
    activity_full: HashMap<u64, String>,
    /// Models the agent host offers, with their options.
    catalog: Vec<AgentModelOffer>,
    catalog_loading: bool,
    connecting: bool,
    connect_cancelled: bool,
    connect_url: Option<String>,
    runtime_mode_choice: Option<String>,
    plan_mode: bool,
    model: Option<AgentModelSelection>,
    model_choice: Option<AgentModelSelection>,
    known_models: Vec<AgentModelSelection>,
    model_busy: bool,
    use_worktree: bool,
    threads: Vec<AgentThreadSummary>,
    threads_loading: bool,
    threads_error: Option<String>,
    base_commit: Option<String>,
    patch_preview: Option<FixHerePatchPreview>,
    patch_loading: bool,
    patch_error: Option<String>,
    notice: Option<String>,
    sending: bool,
    poll_generation: u64,
    auto_reload: bool,
    reload_state: FixHereReloadState,
    reload_generation: u64,
    reload_dismissed: bool,
    last_applied_fingerprint: Option<u64>,
    last_failed_fingerprint: Option<u64>,
    workspace_baseline: Option<WorkspaceBaseline>,
    baseline_dir: Option<PathBuf>,
    baseline_fingerprint: Option<u64>,
    restored_run_count: Option<usize>,
    awaiting_turn: Option<AwaitingTurn>,
    active_before_poll_error: bool,
    poll_failure_count: u32,
    reload_recheck_needed: bool,
    pending_hot_apply: Option<(u64, FixHereReloadPrepared)>,
    seen_poll_snapshot: bool,
    _send_task: Option<Task<()>>,
    _poll_task: Option<Task<()>>,
    _patch_task: Option<Task<()>>,
    _threads_task: Option<Task<()>>,
    _model_task: Option<Task<()>>,
    _capabilities_task: Option<Task<()>>,
    _stop_task: Option<Task<()>>,
    _connect_task: Option<Task<()>>,
    _reload_task: Option<Task<()>>,
    _reconcile_task: Option<Task<()>>,
    _reload_toast_task: Option<Subscription>,
}

impl FixHereController {
    /// Creates a new [`FixHereController`] entity using `config`.
    pub fn new(config: FixHereConfig, cx: &mut Context<Self>) -> Self {
        let weak = cx.weak_entity();
        let composer = cx.new_entity(|icx| {
            let weak_submit = weak.clone();
            TextInputState::new_multiline(icx)
                .submit_on_ctrl_enter(true)
                .placeholder("Describe what to build or change… (Ctrl+Enter to send)")
                .a11y_label("Describe what to fix right here")
                .on_submit(move |_text, _window, app| {
                    if let Some(ctrl) = weak_submit.upgrade() {
                        app.update_entity(&ctrl, |this, cx| {
                            this.send_current_input(cx);
                        });
                    }
                })
        });
        let options_input = cx.new_entity(|icx| {
            TextInputState::new(icx)
                .placeholder("effort=high")
                .a11y_label("Model options")
        });
        let title_input = cx.new_entity(|icx| {
            TextInputState::new(icx)
                .placeholder("Thread title")
                .a11y_label("Thread title")
        });
        let approval_feedback = cx.new_entity(|icx| {
            TextInputState::new(icx)
                .placeholder("What should the agent do instead? (optional)")
                .a11y_label("Note to the agent when denying")
        });
        let auto_reload = config.auto_reload;
        let use_worktree = config.default_use_worktree && config.transport.supports_worktrees();
        Self {
            config,
            menu_open: false,
            menu_anchor: Point::ZERO,
            open: false,
            tab: FixHereTab::Chat,
            scope: FixHereScope::App,
            pending_target: FixHereTarget::default(),
            active_target: FixHereTarget::default(),
            target_revision: 0,
            developer_scope: false,
            target_snapshot: None,
            expanded: false,
            dialog_title: "Fix Right Here",
            target_starters: &[],
            context_target: None,
            composer,
            options_input,
            title_input,
            synced_title: None,
            activity_scroll: ScrollHandle::new(),
            transcript_scroll: ScrollHandle::new(),
            changes_scroll: ScrollHandle::new(),
            threads_scroll: ScrollHandle::new(),
            capabilities: None,
            thread_id: None,
            thread_link: None,
            details: FixHereThreadDetails::default(),
            status: FixHereThreadState::Idle,
            run_started_at: None,
            transcript: Transcript::default(),
            show_all_messages: false,
            attachments: Vec::new(),
            outbox_files: HashMap::new(),
            outbox_targets: HashMap::new(),
            message_preamble: None,
            shown_by_host: false,
            steers_while_busy: false,
            used_preambles: Vec::new(),
            outbox_options: HashMap::new(),
            fresh_context: false,
            editing_queued: None,
            pending_requests: Vec::new(),
            question_picks: HashMap::new(),
            pending_approvals: Vec::new(),
            approval_feedback,
            operator_busy: false,
            operator_expiry: None,
            host_queue: Vec::new(),
            activity: Vec::new(),
            activity_earlier: None,
            activity_loading: false,
            activity_full: HashMap::new(),
            catalog: Vec::new(),
            catalog_loading: false,
            connecting: false,
            connect_cancelled: false,
            connect_url: None,
            runtime_mode_choice: None,
            plan_mode: false,
            model: None,
            model_choice: None,
            known_models: Vec::new(),
            model_busy: false,
            use_worktree,
            threads: Vec::new(),
            threads_loading: false,
            threads_error: None,
            base_commit: None,
            patch_preview: None,
            patch_loading: false,
            patch_error: None,
            notice: None,
            sending: false,
            poll_generation: 0,
            auto_reload,
            reload_state: FixHereReloadState::Idle,
            reload_generation: 0,
            reload_dismissed: false,
            last_applied_fingerprint: None,
            last_failed_fingerprint: None,
            workspace_baseline: None,
            baseline_dir: None,
            baseline_fingerprint: None,
            restored_run_count: None,
            awaiting_turn: None,
            active_before_poll_error: false,
            poll_failure_count: 0,
            reload_recheck_needed: false,
            pending_hot_apply: None,
            seen_poll_snapshot: false,
            _send_task: None,
            _poll_task: None,
            _patch_task: None,
            _threads_task: None,
            _model_task: None,
            _capabilities_task: None,
            _stop_task: None,
            _connect_task: None,
            _reload_task: None,
            _reconcile_task: None,
            _reload_toast_task: None,
        }
    }

    /// Convenience constructor wiring the default local [`T3CodeTransport`].
    pub fn for_t3_code(
        app_name: impl Into<String>,
        project_root: impl Into<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(FixHereConfig::for_t3_code(app_name, project_root), cx)
    }

    pub fn config(&self) -> &FixHereConfig {
        &self.config
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_menu_open(&self) -> bool {
        self.menu_open
    }

    /// Opens the Fix-Right-Here right-click menu anchored at `anchor` for `target`.
    pub fn open_menu_for_target(
        &mut self,
        target: FixHereTarget,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.pending_target = target;
        self.menu_anchor = anchor;
        self.menu_open = true;
        cx.notify();
    }

    /// Closes the Fix-Right-Here context menu if open.
    pub fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu_open {
            self.menu_open = false;
            cx.notify();
        }
    }

    /// Whether this conversation allows targeting toolkit sources.
    pub fn developer_scope_enabled(&self) -> bool {
        self.developer_scope && self.config.vendored_gedk.is_some()
    }

    pub fn scope(&self) -> FixHereScope {
        self.scope
    }

    pub fn tab(&self) -> FixHereTab {
        self.tab
    }

    pub fn active_target(&self) -> &FixHereTarget {
        &self.active_target
    }

    pub fn pending_target(&self) -> &FixHereTarget {
        &self.pending_target
    }

    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    pub fn thread_link(&self) -> Option<&str> {
        self.thread_link.as_deref()
    }

    /// Title the agent host gave the active thread.
    pub fn thread_title(&self) -> Option<&str> {
        self.details.title.as_deref()
    }

    /// Branch, worktree, modes, background tasks and counts from the latest poll.
    pub fn thread_details(&self) -> &FixHereThreadDetails {
        &self.details
    }

    pub fn status(&self) -> &FixHereThreadState {
        &self.status
    }

    /// The transcript as shown: the thread's messages, then messages still on their way.
    pub fn messages(&self) -> &[FixHereMessage] {
        self.transcript.messages()
    }

    pub fn composer(&self) -> &Entity<TextInputState> {
        &self.composer
    }

    /// What the transport can do, once it has been asked. `None` until the popup first opens or
    /// a message is sent.
    pub fn capabilities(&self) -> Option<AgentCapabilities> {
        self.capabilities
    }

    /// Model the active thread runs on, when the transport reports it.
    pub fn model(&self) -> Option<&AgentModelSelection> {
        self.model.as_ref()
    }

    /// Model picked in the popup for the next thread, or for [`Self::apply_model_choice`].
    pub fn model_choice(&self) -> Option<&AgentModelSelection> {
        self.model_choice.as_ref()
    }

    /// Models to offer: the thread's, the picked one, those the project's threads used, then
    /// the rest of the agent host's catalog ([`AgentCapabilities::model_catalog`]).
    pub fn model_choices(&self) -> Vec<AgentModelSelection> {
        let mut out: Vec<AgentModelSelection> = Vec::new();
        let offered: Vec<AgentModelSelection> = self
            .catalog
            .iter()
            .map(|offer| AgentModelSelection::new(offer.provider.clone(), offer.model.clone()))
            .collect();
        for candidate in self
            .model
            .iter()
            .chain(self.model_choice.iter())
            .chain(self.known_models.iter())
            .chain(offered.iter())
        {
            if !out.iter().any(|m| m.same_model(candidate)) {
                out.push(AgentModelSelection::new(
                    candidate.provider.clone(),
                    candidate.model.clone(),
                ));
            }
        }
        out
    }

    /// Threads of the active checkout's project, newest first, without workflow runs and
    /// subagent children.
    pub fn threads(&self) -> &[AgentThreadSummary] {
        &self.threads
    }

    /// Automatic screenshot for the current prompt, if still attached.
    pub fn target_snapshot(&self) -> Option<&PathBuf> {
        self.target_snapshot.as_ref().filter(|path| self.attachments.contains(path))
    }

    pub fn attachments(&self) -> &[PathBuf] {
        &self.attachments
    }

    pub fn use_worktree(&self) -> bool {
        self.use_worktree
    }

    pub fn patch_preview(&self) -> Option<&FixHerePatchPreview> {
        self.patch_preview.as_ref()
    }

    /// Folder the change preview reads: the thread's worktree when it has one, else the
    /// checkout for the active scope.
    pub fn changes_dir(&self) -> PathBuf {
        self.details
            .worktree_path
            .clone()
            .unwrap_or_else(|| self.config.target_dir_for(self.scope).to_path_buf())
    }

    pub fn capture_target_at(&mut self, window: &Window, pt: Point<Pixels>, app: &App) {
        let extra = self
            .config
            .context_provider
            .as_ref()
            .map(|f| f(window, app))
            .unwrap_or_default();
        self.pending_target = FixHereTarget::capture_at(window, pt, extra);
    }

    pub fn capture_focused_target(&mut self, window: &Window, app: &App) {
        let extra = self
            .config
            .context_provider
            .as_ref()
            .map(|f| f(window, app))
            .unwrap_or_default();
        self.pending_target = FixHereTarget::capture_focused(window, extra);
    }

    /// Opens the Fix-Right-Here chat popup for `target` and `scope`, focusing the composer.
    pub fn open_for_target(
        &mut self,
        target: FixHereTarget,
        scope: FixHereScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_target(target, scope, cx);
        self.show(window, cx);
    }

    /// Set up a conversation hosted by an inline composer without opening a modal
    /// or starting a transport request. The host decides when to submit the draft.
    pub fn prepare_target(
        &mut self,
        target: FixHereTarget,
        scope: FixHereScope,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.target_snapshot.take() {
            self.attachments.retain(|p| *p != path);
        }
        self.target_revision = self.target_revision.wrapping_add(1);
        self.dialog_title = "Fix Right Here";
        self.target_starters = &[];
        self.active_target = target;
        self.set_scope(scope, cx);
        cx.notify();
    }

    /// Supply editable suggestions for this target, until another one is opened.
    pub fn set_prompt_starters(
        &mut self,
        title: &'static str,
        starters: &'static [(&'static str, &'static str)],
        cx: &mut Context<Self>,
    ) {
        self.dialog_title = title;
        self.target_starters = starters;
        cx.notify();
    }

    /// Identifies one invocation, including repeated clicks on the same element.
    pub fn target_revision(&self) -> u64 {
        self.target_revision
    }

    /// Apply late inspection data only to the dialog which requested it.
    pub fn refine_target(&mut self, revision: u64, target: FixHereTarget, cx: &mut Context<Self>) {
        if self.target_revision == revision {
            self.active_target = target;
            cx.notify();
        }
    }

    /// Keep the automatic preview separate from files explicitly chosen by the user.
    pub fn attach_snapshot(&mut self, revision: u64, path: PathBuf, cx: &mut Context<Self>) {
        if self.target_revision == revision {
            self.target_snapshot = Some(path.clone());
            self.attach_files([path], cx);
        }
    }

    /// Reopens the Fix-Right-Here dialog with its current target and conversation intact.
    pub fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show(window, cx);
    }

    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = true;
        self.menu_open = false;
        self.tab = FixHereTab::Chat;
        self.notice = None;
        self.ensure_capabilities(cx);
        if self.thread_id.is_some() {
            // Catch up on whatever happened while the popup was closed.
            self.start_polling(true, cx);
        }
        let fh = self.composer.read(cx.app()).focus_handle().clone();
        window.focus(&fh, cx.app_mut());
        window.mark_dirty();
        cx.notify();
    }

    /// Closes the Fix-Right-Here dialog while preserving the active thread and history. A run
    /// in progress keeps being polled, so its status is current on reopen.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.target_revision = self.target_revision.wrapping_add(1);
            self.open = false;
            cx.notify();
        }
    }

    /// Switches the popup to `tab`, loading what it shows.
    pub fn set_tab(&mut self, tab: FixHereTab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        match tab {
            FixHereTab::Changes if self.patch_preview.is_none() && !self.patch_loading => {
                self.inspect_local_fix_diff(cx);
            }
            FixHereTab::Threads if self.threads.is_empty() && !self.threads_loading => {
                self.refresh_threads(cx);
            }
            FixHereTab::Activity => self.start_polling(true, cx),
            _ => {}
        }
        cx.notify();
    }

    /// Switches between targeting the host app checkout and the vendored `gedk` checkout.
    pub fn set_scope(&mut self, scope: FixHereScope, cx: &mut Context<Self>) {
        if self.scope == scope {
            return;
        }
        if scope == FixHereScope::Gedk && self.config.vendored_gedk.is_none() {
            return;
        }
        self.scope = scope;
        self.threads.clear();
        self.threads_error = None;
        // Switching target repo starts a fresh thread so the agent runs in the chosen checkout.
        self.reset_thread(cx);
        if self.open && self.capabilities.is_some_and(|c| c.list_threads) {
            self.refresh_threads(cx);
        }
    }

    /// Clears the current thread and transcript so the next message starts a new agent thread.
    /// The thread itself stays on the agent host and can be resumed from the thread list.
    pub fn reset_thread(&mut self, cx: &mut Context<Self>) {
        self._send_task = None;
        self._poll_task = None;
        self._model_task = None;
        self._stop_task = None;
        self._reconcile_task = None;
        self.sending = false;
        self.model_busy = false;
        self.poll_generation += 1;
        self.thread_id = None;
        self.thread_link = None;
        self.context_target = None;
        self.details = FixHereThreadDetails::default();
        self.status = FixHereThreadState::Idle;
        self.run_started_at = None;
        self.awaiting_turn = None;
        self.active_before_poll_error = false;
        self.poll_failure_count = 0;
        self.restored_run_count = None;
        self.workspace_baseline = None;
        self.baseline_dir = None;
        self.baseline_fingerprint = None;
        self.last_applied_fingerprint = None;
        self.last_failed_fingerprint = None;
        self.reload_recheck_needed = false;
        // Messages still queued for the old thread go back to the composer, not to a new one.
        let unsent = self.transcript.take_queued();
        self.transcript.clear();
        self.reclaim_outbox_files();
        self.pending_requests.clear();
        self.question_picks.clear();
        self.pending_approvals.clear();
        self.approval_feedback.update(cx, |input, _| input.clear());
        self.host_queue.clear();
        self.activity.clear();
        self.activity_earlier = None;
        self.activity_loading = false;
        self.activity_full.clear();
        self.fresh_context = false;
        self.editing_queued = None;
        self.synced_title = None;
        self.title_input.update(cx, |input, _| input.clear());
        if !unsent.is_empty() && self.composer.read(cx.app()).text().trim().is_empty() {
            let draft = self.unsent_draft(unsent);
            self.composer.update(cx, |input, _| input.set_text(draft));
        }
        self.show_all_messages = false;
        self.model = None;
        self.base_commit = None;
        self.patch_preview = None;
        self.patch_error = None;
        self.notice = None;
        self.seen_poll_snapshot = false;
        cx.notify();
    }

    /// Reads the transport's capabilities off the UI thread, once.
    fn ensure_capabilities(&mut self, cx: &mut Context<Self>) {
        if self.capabilities.is_some() || self._capabilities_task.is_some() {
            return;
        }
        let transport = Arc::clone(&self.config.transport);
        self._capabilities_task = Some(cx.spawn(
            move |weak: WeakEntity<Self>, mut async_app| async move {
                let caps = async_app
                    .background_executor()
                    .spawn(async move { transport.capabilities() })
                    .await;
                let _ = async_app.try_update_entity(&weak, |this, cx| {
                    this.set_capabilities(caps);
                    if caps.list_threads && this.threads.is_empty() && !this.threads_loading {
                        this.refresh_threads(cx);
                    }
                    this.load_model_catalog(cx);
                    cx.notify();
                });
            },
        ));
    }

    fn set_capabilities(&mut self, caps: AgentCapabilities) {
        self.capabilities = Some(caps);
        self.transcript.set_mirrors_remote(caps.full_transcript);
    }

    fn has_capability(&self, pick: impl Fn(&AgentCapabilities) -> bool) -> bool {
        self.capabilities.as_ref().is_some_and(pick)
    }

    /// Sends whatever text is currently in the composer to the configured [`AgentTransport`].
    pub fn send_current_input(&mut self, cx: &mut Context<Self>) {
        if self.editing_queued.is_some() {
            self.save_queued_edit(cx);
            return;
        }
        let prompt = self.composer.read(cx.app()).text().trim().to_string();
        if prompt.is_empty() {
            return;
        }
        self.composer.update(cx, |input, _| input.clear());
        self.send_prompt(prompt, cx);
    }

    /// Queues `prompt` for the active thread, or for a new thread enriched with the captured UI
    /// target context if none exists yet.
    ///
    /// Messages go out one at a time, in order. While the agent works, a transport with
    /// [`AgentCapabilities::queue_while_busy`] takes the message as the thread's next turn; any
    /// other transport gets it once the run settles. A thread waiting on a question takes it as
    /// the answer.
    pub fn send_prompt(&mut self, prompt: String, cx: &mut Context<Self>) {
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            return;
        }
        if self.details.read_only {
            // Keep the text: the user can send it once they are back on a thread that takes it.
            self.composer.update(cx, |input, _| input.set_text(prompt));
            self.notice = Some(READ_ONLY_NOTICE.to_string());
            cx.notify();
            return;
        }
        let steers = self.steers_while_busy
            && self.status == FixHereThreadState::Running
            && self.has_capability(|c| c.send_modes);
        let mode = if steers {
            AgentSendMode::Steer
        } else {
            AgentSendMode::NextTurn
        };
        self.enqueue_prompt(prompt, mode, cx);
    }

    /// Tells the controller that the host draws the conversation itself, so it keeps following
    /// the thread as it does while the popup is open.
    pub fn set_shown_by_host(&mut self, shown: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.shown_by_host, shown) != shown && shown {
            self.start_polling(true, cx);
        }
    }

    /// Sends messages typed during a run into that run, where the transport can
    /// ([`AgentCapabilities::send_modes`]). Off by default: they wait for the run to end.
    pub fn set_steers_while_busy(&mut self, steers: bool) {
        self.steers_while_busy = steers;
    }

    /// Sends the composer's text into the run in progress: the agent reads it between tool
    /// calls instead of after the run ([`AgentCapabilities::send_modes`]).
    pub fn steer_current_input(&mut self, cx: &mut Context<Self>) {
        self.send_current_input_as(AgentSendMode::Steer, cx);
    }

    /// Stops the run in progress and starts again with the composer's text
    /// ([`AgentCapabilities::send_modes`]).
    pub fn restart_with_current_input(&mut self, cx: &mut Context<Self>) {
        self.send_current_input_as(AgentSendMode::Restart, cx);
    }

    fn send_current_input_as(&mut self, mode: AgentSendMode, cx: &mut Context<Self>) {
        let prompt = self.composer.read(cx.app()).text().trim().to_string();
        if prompt.is_empty() || self.details.read_only || self.editing_queued.is_some() {
            return;
        }
        self.composer.update(cx, |input, _| input.clear());
        self.enqueue_prompt(prompt, mode, cx);
    }

    /// Puts `preamble` before each message sent from now on, separated by an empty line, so a
    /// host can say what the message is about. The agent and [`Self::messages`] get both; a
    /// message that could not be sent returns to the composer without it.
    pub fn set_message_preamble(&mut self, preamble: Option<String>) {
        if let Some(text) = &preamble {
            if !self.used_preambles.contains(text) {
                self.used_preambles.push(text.clone());
            }
        }
        self.message_preamble = preamble;
    }

    /// The text put before each message, if any.
    pub fn message_preamble(&self) -> Option<&str> {
        self.message_preamble.as_deref()
    }

    /// Joins messages that go back to the composer, as they were typed.
    fn unsent_draft(&self, unsent: Vec<String>) -> String {
        let typed: Vec<&str> = unsent
            .iter()
            .map(|text| {
                self.used_preambles
                    .iter()
                    .find_map(|p| text.strip_prefix(p.as_str())?.strip_prefix("\n\n"))
                    .unwrap_or(text)
            })
            .collect();
        typed.join("\n\n")
    }

    /// Whether the next message starts a fresh agent context.
    pub fn fresh_context(&self) -> bool {
        self.fresh_context
    }

    /// Makes the next message start a new agent session without the thread's earlier context
    /// ([`AgentCapabilities::send_modes`]). The transcript stays.
    pub fn set_fresh_context(&mut self, fresh: bool, cx: &mut Context<Self>) {
        self.fresh_context = fresh;
        cx.notify();
    }

    fn enqueue_prompt(&mut self, prompt: String, mode: AgentSendMode, cx: &mut Context<Self>) {
        let prompt = match &self.message_preamble {
            Some(preamble) => format!("{preamble}\n\n{prompt}"),
            None => prompt,
        };
        let attachments = std::mem::take(&mut self.attachments);
        // A fresh context applies to one message of an existing thread.
        let fresh_context = std::mem::take(&mut self.fresh_context) && self.thread_id.is_some();
        let options = AgentSendOptions {
            mode,
            fresh_context,
        };
        let id = if !attachments.is_empty() && self.has_capability(|c| c.upload_attachments) {
            let id = self.transcript.push_user(prompt);
            self.outbox_files.insert(id, attachments);
            id
        } else {
            let id = self
                .transcript
                .push_user(outgoing_text(&prompt, &attachments));
            if options != AgentSendOptions::default() {
                self.outbox_options.insert(id, options);
            }
            id
        };
        self.outbox_targets.insert(id, self.active_target.clone());
        // A screenshot still being encoded must not join a subsequent message.
        self.target_revision = self.target_revision.wrapping_add(1);
        if !self.status.is_active() {
            self.set_status(FixHereThreadState::Sending);
        }
        self.notice = None;
        self.transcript_scroll.scroll_to_bottom();
        cx.notify();
        self.start_send_pump(cx);
    }

    fn start_send_pump(&mut self, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        self.sending = true;
        let transport = Arc::clone(&self.config.transport);
        self._send_task = Some(
            cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
                loop {
                    let step = async_app
                        .try_update_entity(&weak, |this, cx| this.next_send_step(cx))
                        .flatten();
                    let Some(step) = step else {
                        return;
                    };
                    let keep_going = match step {
                        SendStep::Start { id, req, target } => {
                            let transport_start = Arc::clone(&transport);
                            let project_dir = req.project_dir.clone();
                            let files = req.attachments.clone();
                            let (caps, base_commit, workspace_baseline, baseline_fingerprint, res) =
                                async_app
                                    .background_executor()
                                    .spawn(async move {
                                        let caps = transport_start.capabilities();
                                        let base_commit = git_head_commit(&req.project_dir);
                                        let baseline = capture_workspace_baseline(&req.project_dir);
                                        let changed = collect_changed_files_since_baseline(
                                            &req.project_dir,
                                            base_commit.as_deref(),
                                            Some(&baseline),
                                        );
                                        let fp =
                                            compute_change_fingerprint(&req.project_dir, &changed);
                                        (
                                            caps,
                                            base_commit,
                                            Some(baseline),
                                            Some(fp),
                                            transport_start.start_thread(&req),
                                        )
                                    })
                                    .await;
                            async_app.try_update_entity(&weak, |this, cx| {
                                this.set_capabilities(caps);
                                let sent = StartedWith {
                                    project_dir,
                                    target,
                                    base_commit,
                                    workspace_baseline,
                                    baseline_fingerprint,
                                    files,
                                };
                                this.finish_start(id, sent, res, cx)
                            })
                        }
                        SendStep::Send {
                            id,
                            thread_id,
                            text,
                            target,
                            files,
                            options,
                        } => {
                            let transport_send = Arc::clone(&transport);
                            let tid = thread_id.clone();
                            let upload = files.clone();
                            let res = async_app
                                .background_executor()
                                .spawn(async move {
                                    if !upload.is_empty() {
                                        transport_send
                                            .send_attachments(&tid, &text, &upload)
                                            .map(|()| None)
                                    } else if options != AgentSendOptions::default() {
                                        transport_send
                                            .send_with_options(&tid, &text, options)
                                            .map(|()| None)
                                    } else {
                                        transport_send.send_message(&tid, &text)
                                    }
                                })
                                .await;
                            async_app.try_update_entity(&weak, |this, cx| {
                                this.finish_send(id, &thread_id, target, files, res, cx)
                            })
                        }
                    };
                    if keep_going != Some(true) {
                        return;
                    }
                }
            }),
        );
    }

    /// Picks the next queued message and marks it in flight. Returns `None`, and lets a later
    /// call restart the queue, when nothing can go out now.
    fn next_send_step(&mut self, cx: &mut Context<Self>) -> Option<SendStep> {
        let holds_for_busy_thread = self.thread_id.is_some()
            && matches!(
                self.status,
                FixHereThreadState::Running | FixHereThreadState::WaitingOnTasks
            )
            && self.capabilities.is_some()
            && !self.has_capability(|c| c.queue_while_busy);
        let next = if holds_for_busy_thread {
            None
        } else {
            self.transcript.next_queued()
        };
        let Some((id, text)) = next else {
            self.sending = false;
            return None;
        };

        let target = self
            .outbox_targets
            .remove(&id)
            .unwrap_or_else(|| self.active_target.clone());
        if let Some(thread_id) = self.thread_id.clone() {
            // A follow-up about another element carries that element's context.
            let text = if self.context_target.as_ref() == Some(&target) {
                text
            } else {
                let target_dir = self.config.target_dir_for(self.scope);
                let context_block = target.to_context_markdown(
                    &self.config.app_name,
                    self.scope,
                    target_dir,
                    self.config.vendored_gedk.as_deref(),
                );
                compose_opening_message(&context_block, &text)
            };
            self.transcript.mark_sending(id);
            cx.notify();
            let files = self.outbox_files.remove(&id).unwrap_or_default();
            let mut options = self.outbox_options.remove(&id).unwrap_or_default();
            if !matches!(
                self.status,
                FixHereThreadState::Running | FixHereThreadState::WaitingOnTasks
            ) {
                // Steering and restarting need a run in progress; otherwise the message
                // starts a turn.
                options.mode = AgentSendMode::NextTurn;
            }
            return Some(SendStep::Send {
                id,
                thread_id,
                text,
                target,
                options,
                files,
            });
        }

        let model = match self.start_model_selection(cx) {
            Ok(model) => model,
            Err(err) => {
                self.fail_send(id, err, cx);
                return None;
            }
        };
        let target_dir = self.config.target_dir_for(self.scope).to_path_buf();
        let context_block = target.to_context_markdown(
            &self.config.app_name,
            self.scope,
            &target_dir,
            self.config.vendored_gedk.as_deref(),
        );
        let title = format!(
            "Fix {}: {}",
            self.config.app_name,
            truncate_chars(&target.short_label(), 44)
        );
        self.transcript.mark_sending(id);
        cx.notify();
        Some(SendStep::Start {
            id,
            target,
            req: Box::new(AgentStartRequest {
                project_dir: target_dir,
                title,
                message: compose_opening_message(&context_block, &text),
                model,
                worktree: self.use_worktree.then(AgentWorktreeRequest::default),
                generate_title: self.config.generate_title,
                attachments: self.outbox_files.remove(&id).unwrap_or_default(),
                runtime_mode: self
                    .runtime_mode_choice
                    .clone()
                    .filter(|_| self.has_capability(|c| c.start_modes)),
                interaction_mode: (self.plan_mode && self.has_capability(|c| c.start_modes))
                    .then(|| "plan".to_string()),
            }),
        })
    }

    /// Model and options for a new thread: the picked model with the options typed in Settings.
    fn start_model_selection(
        &self,
        cx: &Context<Self>,
    ) -> Result<Option<AgentModelSelection>, String> {
        let Some(mut choice) = self.model_choice.clone() else {
            return Ok(None);
        };
        let options_text = self.options_input.read(cx.app()).text().to_string();
        choice.options = AgentModelSelection::parse_options(&options_text)?;
        Ok(Some(choice))
    }

    fn finish_start(
        &mut self,
        id: u64,
        sent: StartedWith,
        res: Result<AgentStartResponse, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let StartedWith {
            project_dir,
            target,
            base_commit,
            workspace_baseline,
            baseline_fingerprint,
            files,
        } = sent;
        if self.thread_id.is_some() {
            // The user attached another thread while this one was starting.
            return false;
        }
        match res {
            Ok(started) => {
                self.transcript.mark_sent(id);
                self.note_uploaded(&files);
                self.thread_id = Some(started.thread_id.clone());
                self.thread_link = started.link.clone();
                self.context_target = Some(target);
                self.base_commit = base_commit;
                self.workspace_baseline = workspace_baseline;
                self.baseline_dir = Some(project_dir.clone());
                self.baseline_fingerprint = baseline_fingerprint;
                self.last_failed_fingerprint = None;
                self.transcript.push_note(format!(
                    "Started {} thread {} in {}",
                    self.config.transport.name(),
                    truncate_chars(&started.thread_id, 14),
                    project_dir.display()
                ));
                if let Some(reply) = started.initial_reply {
                    self.transcript.push_agent(reply);
                    self.awaiting_turn = None;
                    self.set_status(FixHereThreadState::Completed);
                    self.maybe_auto_reload(cx);
                } else {
                    self.awaiting_turn = Some(AwaitingTurn {
                        baseline_run_count: 0,
                        baseline_agent_messages: self.remote_agent_message_count(),
                        sent_at: Instant::now(),
                    });
                    self.set_status(FixHereThreadState::Running);
                }
                self.transcript_scroll.scroll_to_bottom();
                self.start_polling(false, cx);
                self.load_thread_model(cx);
                cx.notify();
                true
            }
            Err(err) => {
                self.return_files(files);
                self.fail_send(id, err, cx);
                false
            }
        }
    }

    fn finish_send(
        &mut self,
        id: u64,
        thread_id: &str,
        target: FixHereTarget,
        files: Vec<PathBuf>,
        res: Result<Option<String>, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.thread_id.as_deref() != Some(thread_id) {
            return false;
        }
        if res.is_err() {
            self.return_files(files);
        } else {
            self.note_uploaded(&files);
        }
        match res {
            Ok(immediate_reply) => {
                self.transcript.mark_sent(id);
                self.context_target = Some(target);
                self.last_failed_fingerprint = None;
                match immediate_reply {
                    Some(reply) => {
                        self.transcript.push_agent(reply);
                        self.awaiting_turn = None;
                        if self.transcript.next_queued().is_none() {
                            self.set_status(FixHereThreadState::Completed);
                            self.maybe_auto_reload(cx);
                        }
                    }
                    None => {
                        self.awaiting_turn = Some(AwaitingTurn {
                            baseline_run_count: self.details.run_count,
                            baseline_agent_messages: self.remote_agent_message_count(),
                            sent_at: Instant::now(),
                        });
                        if !matches!(
                            self.status,
                            FixHereThreadState::Running | FixHereThreadState::WaitingOnTasks
                        ) {
                            self.set_status(FixHereThreadState::Running);
                        }
                    }
                }
                self.transcript_scroll.scroll_to_bottom();
                self.start_polling(false, cx);
                cx.notify();
                true
            }
            Err(err) => {
                self.fail_send(id, err, cx);
                false
            }
        }
    }

    /// Reports a failed send and hands the unsent text back to the composer.
    fn fail_send(&mut self, id: u64, err: String, cx: &mut Context<Self>) {
        let mut unsent: Vec<String> = self.transcript.take_failed(id).into_iter().collect();
        unsent.extend(self.transcript.take_queued());
        self.reclaim_outbox_files();
        self.sending = false;
        self.set_status(FixHereThreadState::Error(err.clone()));
        self.transcript.push_note(err);
        if !unsent.is_empty() && self.composer.read(cx.app()).text().trim().is_empty() {
            let draft = self.unsent_draft(unsent);
            self.composer.update(cx, |input, _| input.set_text(draft));
        }
        self.transcript_scroll.scroll_to_bottom();
        cx.notify();
    }

    /// Puts files of messages that will not go out back on the attachment row.
    fn reclaim_outbox_files(&mut self) {
        let mut ids: Vec<u64> = self.outbox_files.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let files = self.outbox_files.remove(&id).unwrap_or_default();
            self.return_files(files);
        }
        self.outbox_options.clear();
        self.outbox_targets.clear();
    }

    fn return_files(&mut self, files: Vec<PathBuf>) {
        for file in files {
            if !self.attachments.contains(&file) {
                self.attachments.push(file);
            }
        }
    }

    fn note_uploaded(&mut self, files: &[PathBuf]) {
        if files.is_empty() {
            return;
        }
        let names = files
            .iter()
            .map(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string())
            })
            .collect::<Vec<_>>()
            .join(", ");
        self.transcript.push_note(format!("Uploaded {names}"));
    }

    fn set_status(&mut self, status: FixHereThreadState) {
        if status.is_active() {
            if !self.status.is_active() {
                self.run_started_at = Some(Instant::now());
            }
        } else {
            self.run_started_at = None;
        }
        self.status = status;
    }

    /// How long the run in progress has been going, as `1m 05s`.
    pub fn run_elapsed_label(&self) -> Option<String> {
        self.run_started_at
            .map(|started| format_elapsed(started.elapsed()))
    }

    /// Polls the active thread now and keeps polling on the usual schedule.
    pub fn refresh_thread(&mut self, cx: &mut Context<Self>) {
        self.start_polling(true, cx);
    }

    /// (Re)starts the poll loop for the active thread. It polls every
    /// [`FixHereConfig::poll_interval`] (with backoff) while a run is in progress, every
    /// [`FixHereConfig::idle_poll_interval`] while the popup is open on an idle thread, and
    /// stops when the popup is closed and nothing is running.
    fn start_polling(&mut self, immediate: bool, cx: &mut Context<Self>) {
        let Some(thread_id) = self.thread_id.clone() else {
            return;
        };
        self.poll_generation += 1;
        let generation = self.poll_generation;
        let transport = Arc::clone(&self.config.transport);
        self._poll_task = Some(
            cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
                let mut skip_wait = immediate;
                let mut failures = 0u32;
                loop {
                    let delay = async_app
                        .try_update_entity(&weak, |this, _| this.poll_delay(&thread_id, generation))
                        .flatten();
                    let Some(delay) = delay else {
                        return;
                    };
                    if !skip_wait {
                        async_app.timer(delay).await;
                    }
                    skip_wait = false;
                    let still_current = async_app
                        .try_update_entity(&weak, |this, _| {
                            this.poll_generation == generation
                                && this.thread_id.as_deref() == Some(thread_id.as_str())
                        })
                        .unwrap_or(false);
                    if !still_current {
                        return;
                    }
                    let tid = thread_id.clone();
                    let transport_poll = Arc::clone(&transport);
                    let (caps, wants_activity) = async_app
                        .try_update_entity(&weak, |this, _| {
                            (
                                this.capabilities.unwrap_or_default(),
                                this.open && this.tab == FixHereTab::Activity,
                            )
                        })
                        .unwrap_or_default();
                    let (res, extras) = async_app
                        .background_executor()
                        .spawn(async move {
                            let res = transport_poll.poll_thread(&tid);
                            let extras = match &res {
                                Ok(snap) => read_poll_extras(
                                    transport_poll.as_ref(),
                                    snap,
                                    &caps,
                                    wants_activity,
                                ),
                                Err(_) => PollExtras::default(),
                            };
                            (res, extras)
                        })
                        .await;
                    let keep_polling = async_app
                        .try_update_entity(&weak, |this, cx| {
                            this.finish_poll(&thread_id, generation, res, extras, &mut failures, cx)
                        })
                        .unwrap_or(false);
                    if !keep_polling {
                        return;
                    }
                }
            }),
        );
    }

    /// Time until the next poll, or `None` when polling should stop.
    fn poll_delay(&self, thread_id: &str, generation: u64) -> Option<Duration> {
        if self.poll_generation != generation || self.thread_id.as_deref() != Some(thread_id) {
            return None;
        }
        let watched = self.open || self.shown_by_host;
        let has_auto_reloader = self.auto_reload && self.config.reloader.is_some();
        if self.poll_failure_count >= MAX_POLL_FAILURES {
            // Back off cleanly while waiting for a transient transport outage to clear.
            if watched || self.active_before_poll_error || has_auto_reloader {
                let extra = self
                    .poll_failure_count
                    .saturating_sub(MAX_POLL_FAILURES)
                    .min(3);
                let base = self
                    .config
                    .idle_poll_interval
                    .max(self.config.poll_interval * 2);
                return Some((base * (1u32 << extra)).min(Duration::from_secs(15)));
            }
            return None;
        }
        let busy = self.status.is_active()
            || self.awaiting_turn.is_some()
            || self.active_before_poll_error
            || self.transcript.has_unsent()
            || self.transcript.has_unacknowledged();
        if busy {
            let factor = match self.run_started_at.map(|t| t.elapsed()) {
                Some(elapsed) if elapsed >= POLL_BACKOFF_SECOND => 4,
                Some(elapsed) if elapsed >= POLL_BACKOFF_FIRST => 2,
                _ => 1,
            };
            Some(self.config.poll_interval * factor)
        } else if watched || has_auto_reloader {
            // Keep a slow background poll on attached threads whenever auto-reload is armed so
            // follow-up turns sent from the agent host's own window still hot-reload live.
            Some(self.config.idle_poll_interval)
        } else {
            None
        }
    }

    fn remote_agent_message_count(&self) -> usize {
        self.transcript
            .messages()
            .iter()
            .filter(|m| m.role == FixHereMessageRole::Agent)
            .count()
    }

    fn finish_poll(
        &mut self,
        thread_id: &str,
        generation: u64,
        res: Result<AgentThreadSnapshot, String>,
        extras: PollExtras,
        failures: &mut u32,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.poll_generation != generation || self.thread_id.as_deref() != Some(thread_id) {
            return false;
        }
        match res {
            Ok(snap) => {
                *failures = 0;
                self.poll_failure_count = 0;
                let was_active =
                    self.status.is_active() || std::mem::take(&mut self.active_before_poll_error);
                let prev_runs = self.details.run_count;
                let had_seen = self.seen_poll_snapshot;
                self.apply_snapshot(snap);
                self.seen_poll_snapshot = true;
                self.apply_poll_extras(extras, cx);
                let settled_turn = matches!(
                    self.status,
                    FixHereThreadState::Completed
                        | FixHereThreadState::WaitingForInput
                        | FixHereThreadState::Stopped
                );
                let restored_advanced = self
                    .restored_run_count
                    .take()
                    .is_some_and(|r| self.details.run_count > r);
                let completed_new_turn = settled_turn
                    && (was_active
                        || (had_seen && self.details.run_count > prev_runs)
                        || restored_advanced);
                if completed_new_turn {
                    self.maybe_auto_reload(cx);
                } else if settled_turn
                    && self.auto_reload
                    && self.config.reloader.is_some()
                    && !self.reload_state.is_busy()
                    && self.pending_hot_apply.is_none()
                {
                    self.maybe_reconcile_workspace_changes(cx);
                }
                if !self.sending && self.transcript.next_queued().is_some() {
                    self.start_send_pump(cx);
                }
                cx.notify();
                true
            }
            Err(err) => {
                *failures += 1;
                self.poll_failure_count = *failures;
                if self.status.is_active() || self.awaiting_turn.is_some() {
                    self.active_before_poll_error = true;
                }
                if *failures < MAX_POLL_FAILURES {
                    // A single failed poll (server restart, timeout) is retried quietly.
                    return true;
                }
                if *failures == MAX_POLL_FAILURES {
                    self.set_status(FixHereThreadState::Error(err.clone()));
                    self.transcript.push_note(err);
                    cx.notify();
                }
                // Keep retrying with backoff when a run was active or auto-reload is armed so a
                // brief agent-host hiccup during a long run never permanently drops live reload.
                self.active_before_poll_error
                    || (self.auto_reload && self.config.reloader.is_some())
            }
        }
    }

    fn apply_snapshot(&mut self, snap: AgentThreadSnapshot) {
        let mut status = map_remote_status(&snap);
        let settled = !status.is_active();
        let before = self.transcript.messages().len();
        let remote_agent_count = snap
            .messages
            .iter()
            .filter(|m| m.role == FixHereMessageRole::Agent)
            .count();
        if self.has_capability(|c| c.full_transcript) {
            self.transcript.apply_remote(snap.messages);
        } else {
            self.transcript.apply_latest_agent(&snap.messages);
        }
        // Clear `awaiting_turn` once the agent host shows the new run starting, advancing
        // `runCount`, producing a new agent reply, stopping/waiting, or after the grace window.
        if let Some(await_turn) = self.awaiting_turn {
            let turn_progressed = status.is_active()
                || snap.run_count > await_turn.baseline_run_count
                || remote_agent_count > await_turn.baseline_agent_messages
                || matches!(
                    status,
                    FixHereThreadState::WaitingForInput
                        | FixHereThreadState::Stopped
                        | FixHereThreadState::Error(_)
                )
                || await_turn.sent_at.elapsed() >= Duration::from_secs(60);
            if turn_progressed {
                self.awaiting_turn = None;
            } else if settled {
                status = FixHereThreadState::Running;
            }
        }
        // A message this popup just handed over (or is about to hand over via `send_prompt`) is
        // not in the thread yet: its run is about to start. A message still held in the queue
        // while another turn runs does not count, or it would never go out.
        if settled
            && !matches!(status, FixHereThreadState::WaitingForInput)
            && (self.sending
                || self.transcript.has_in_flight()
                || self.transcript.has_unacknowledged())
        {
            status =
                if self.status == FixHereThreadState::Sending && !self.transcript.has_in_flight() {
                    FixHereThreadState::Sending
                } else {
                    FixHereThreadState::Running
                };
        }
        self.set_status(status);
        if let Some(link) = snap.link {
            self.thread_link = Some(link);
        }
        if let Some(model) = snap.model {
            // Polls carry no options, so keep the ones read from the thread's configuration.
            match self.model.as_mut() {
                Some(current) if current.same_model(&model) => {}
                _ => self.model = Some(model),
            }
        }
        if let Some(ref wt_path) = snap.worktree_path {
            if self.baseline_dir.is_none() && self.last_applied_fingerprint.is_some() {
                // Restored session already carries a baseline from this worktree.
                self.baseline_dir = Some(wt_path.clone());
            } else if self.baseline_dir.as_deref() != Some(wt_path.as_path()) {
                // The thread moved into a fresh git worktree. Drop the primary checkout's dirty
                // baseline without absorbing any edits the agent has already made in `wt_path`.
                self.baseline_dir = Some(wt_path.clone());
                self.workspace_baseline = Some(WorkspaceBaseline {
                    head_commit: self.base_commit.clone(),
                    dirty_stamps: std::collections::BTreeMap::new(),
                });
                self.baseline_fingerprint = None;
            }
        }
        self.details = FixHereThreadDetails {
            title: snap.title.or_else(|| self.details.title.take()),
            branch: snap.branch,
            worktree_path: snap.worktree_path,
            runtime_mode: snap.runtime_mode,
            interaction_mode: snap.interaction_mode,
            pending_request_count: snap.pending_request_count,
            background_tasks: snap.background_tasks,
            run_count: snap.run_count,
            item_count: snap.item_count,
            pull_request: snap.pull_request,
            parent_thread_id: snap.parent_thread_id,
            read_only: snap.read_only,
            archived: snap.archived,
            settled: snap.settled,
            pinned: snap.pinned,
            snoozed: snap.snoozed,
            snoozed_until: snap.snoozed_until,
        };
        if self.notice.as_deref() == Some(LOADING_THREAD_NOTICE) {
            self.notice = None;
        }
        if self.transcript.messages().len() != before {
            self.transcript_scroll.scroll_to_bottom();
        }
    }

    /// Loads the project's threads for the thread list and the model picker.
    pub fn refresh_threads(&mut self, cx: &mut Context<Self>) {
        let transport = Arc::clone(&self.config.transport);
        let project_dir = self.config.target_dir_for(self.scope).to_path_buf();
        self.threads_loading = true;
        self.threads_error = None;
        cx.notify();
        self._threads_task = Some(cx.spawn(
            move |weak: WeakEntity<Self>, mut async_app| async move {
                let res = async_app
                    .background_executor()
                    .spawn(async move { transport.list_threads(&project_dir) })
                    .await;
                let _ = async_app.try_update_entity(&weak, |this, cx| {
                    this.threads_loading = false;
                    match res {
                        Ok(all) => {
                            let mut models: Vec<AgentModelSelection> = Vec::new();
                            for model in all.iter().filter_map(|t| t.model.as_ref()) {
                                if !models.iter().any(|m| m.same_model(model)) {
                                    models.push(model.clone());
                                }
                            }
                            this.known_models = models;
                            this.threads = all
                                .into_iter()
                                .filter(|t| {
                                    t.parent_thread_id.is_none()
                                        && t.created_by.as_deref() != Some("workflow")
                                })
                                .take(MAX_LISTED_THREADS)
                                .collect();
                        }
                        Err(err) => this.threads_error = Some(err),
                    }
                    cx.notify();
                });
            },
        ));
    }

    /// Makes `thread_id` the active thread and loads its transcript, so the conversation
    /// continues here. Works for any thread of the project, wherever it was started.
    pub fn attach_thread(&mut self, thread_id: impl Into<String>, cx: &mut Context<Self>) {
        let thread_id = thread_id.into();
        if self.thread_id.as_deref() == Some(thread_id.as_str()) {
            self.tab = FixHereTab::Chat;
            cx.notify();
            return;
        }
        self.reset_thread(cx);
        let summary = self.threads.iter().find(|t| t.thread_id == thread_id);
        self.thread_link = summary.and_then(|t| t.link.clone());
        self.details.title = summary.map(|t| t.title.clone());
        self.model = summary.and_then(|t| t.model.clone());
        self.thread_id = Some(thread_id);
        self.tab = FixHereTab::Chat;
        self.notice = Some(LOADING_THREAD_NOTICE.to_string());
        self.ensure_capabilities(cx);
        self.start_polling(true, cx);
        self.load_thread_model(cx);
        cx.notify();
    }

    /// Whether the active thread refuses messages, as a subagent's thread does.
    pub fn is_read_only(&self) -> bool {
        self.details.read_only
    }

    /// Switches from a subagent's thread to the thread that started it.
    pub fn open_parent_thread(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.details.parent_thread_id.clone() {
            self.attach_thread(parent, cx);
        }
    }

    /// Reads the active thread's model options, for the options field in Settings.
    fn load_thread_model(&mut self, cx: &mut Context<Self>) {
        let Some(thread_id) = self.thread_id.clone() else {
            return;
        };
        if self.capabilities.is_some() && !self.has_capability(|c| c.configure_model) {
            return;
        }
        let transport = Arc::clone(&self.config.transport);
        self._model_task = Some(cx.spawn(
            move |weak: WeakEntity<Self>, mut async_app| async move {
                let tid = thread_id.clone();
                let res = async_app
                    .background_executor()
                    .spawn(async move {
                        if !transport.capabilities().configure_model {
                            return None;
                        }
                        transport.thread_model(&tid).ok()
                    })
                    .await;
                let _ = async_app.try_update_entity(&weak, |this, cx| {
                    if this.thread_id.as_deref() != Some(thread_id.as_str()) {
                        return;
                    }
                    if let Some(selection) = res {
                        this.adopt_thread_model(selection, cx);
                    }
                });
            },
        ));
    }

    fn adopt_thread_model(&mut self, selection: AgentModelSelection, cx: &mut Context<Self>) {
        let options_text = selection.options_text();
        self.options_input
            .update(cx, |input, _| input.set_text(options_text));
        self.model = Some(selection);
        self.model_choice = None;
        cx.notify();
    }

    /// Picks the model for the next thread, or the one [`Self::apply_model_choice`] will set.
    pub fn choose_model(&mut self, selection: AgentModelSelection, cx: &mut Context<Self>) {
        self.model_choice = Some(selection);
        self.notice = None;
        cx.notify();
    }

    /// Changes the active thread to the picked model and the options typed in Settings. Before
    /// a thread exists there is nothing to change: the pick applies when the thread starts.
    pub fn apply_model_choice(&mut self, cx: &mut Context<Self>) {
        let Some(thread_id) = self.thread_id.clone() else {
            self.notice = Some("The model applies when the thread starts.".to_string());
            cx.notify();
            return;
        };
        let Some(mut selection) = self.model_choice.clone().or_else(|| self.model.clone()) else {
            self.notice = Some("Pick a model first.".to_string());
            cx.notify();
            return;
        };
        let options_text = self.options_input.read(cx.app()).text().to_string();
        selection.options = match AgentModelSelection::parse_options(&options_text) {
            Ok(options) => options,
            Err(err) => {
                self.notice = Some(err);
                cx.notify();
                return;
            }
        };
        let transport = Arc::clone(&self.config.transport);
        self.model_busy = true;
        self.notice = None;
        cx.notify();
        self._model_task = Some(cx.spawn(
            move |weak: WeakEntity<Self>, mut async_app| async move {
                let tid = thread_id.clone();
                let res = async_app
                    .background_executor()
                    .spawn(async move { transport.configure_thread(&tid, &selection) })
                    .await;
                let _ = async_app.try_update_entity(&weak, |this, cx| {
                    this.model_busy = false;
                    if this.thread_id.as_deref() != Some(thread_id.as_str()) {
                        return;
                    }
                    match res {
                        Ok(applied) => {
                            let summary = if applied.options.is_empty() {
                                applied.label()
                            } else {
                                format!("{} ({})", applied.label(), applied.options_text())
                            };
                            this.adopt_thread_model(applied, cx);
                            this.notice = Some(format!("Model set to {summary}."));
                        }
                        Err(err) => this.notice = Some(err),
                    }
                    cx.notify();
                });
            },
        ));
    }

    /// Sets whether the next new thread runs in its own git worktree.
    pub fn set_use_worktree(&mut self, use_worktree: bool, cx: &mut Context<Self>) {
        if self.use_worktree != use_worktree {
            self.use_worktree = use_worktree;
            cx.notify();
        }
    }

    /// Stops the run in progress, when the transport can ([`AgentCapabilities::interrupt`]).
    pub fn stop_run(&mut self, cx: &mut Context<Self>) {
        let Some(thread_id) = self.thread_id.clone() else {
            return;
        };
        let transport = Arc::clone(&self.config.transport);
        self._stop_task = Some(
            cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
                let tid = thread_id.clone();
                let res = async_app
                    .background_executor()
                    .spawn(async move { transport.interrupt_thread(&tid) })
                    .await;
                let _ = async_app.try_update_entity(&weak, |this, cx| {
                    if this.thread_id.as_deref() != Some(thread_id.as_str()) {
                        return;
                    }
                    match res {
                        Ok(()) => this.start_polling(true, cx),
                        Err(err) => this.notice = Some(err),
                    }
                    cx.notify();
                });
            }),
        );
    }

    /// Attaches files to the next message. They travel as paths the agent can open.
    pub fn attach_files(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
        cx: &mut Context<Self>,
    ) {
        for path in paths {
            if !self.attachments.contains(&path) {
                self.attachments.push(path);
            }
        }
        cx.notify();
    }

    pub fn remove_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            let removed = self.attachments.remove(index);
            if self.target_snapshot.as_ref() == Some(&removed) {
                self.target_snapshot = None;
            }
            cx.notify();
        }
    }

    /// Opens the native file picker and attaches what the user picks.
    pub fn pick_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let options = FileDialogOptions {
            title: "Attach files".into(),
            mode: FileDialogMode::OpenFiles,
            ..Default::default()
        };
        let shown = window.show_file_dialog(
            &options,
            move |result, _window, app| {
                if result.confirmed
                    && let Some(ctrl) = weak.upgrade()
                {
                    app.update_entity(&ctrl, |this, cx| this.attach_files(result.paths, cx));
                }
            },
            cx.app(),
        );
        if let Err(err) = shown {
            self.notice = Some(format!(
                "Can't open the file picker: {err}. Drop files on the popup instead."
            ));
            cx.notify();
        }
    }

    /// Copies one transcript message to the clipboard.
    pub fn copy_message(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(message) = self.transcript.messages().get(index) {
            cx.app().set_clipboard(&message.text);
            self.notice = Some("Copied the message.".to_string());
            cx.notify();
        }
    }

    /// The whole transcript as Markdown, one heading per speaker turn.
    pub fn transcript_markdown(&self) -> String {
        let agent = self.config.transport.name();
        let mut out = String::new();
        if let Some(title) = self.details.title.as_deref() {
            out.push_str(&format!("# {title}\n\n"));
        }
        for message in self.transcript.messages() {
            let speaker = match message.role {
                FixHereMessageRole::User => "You",
                FixHereMessageRole::Agent => agent,
                FixHereMessageRole::System => "Status",
            };
            out.push_str(&format!("## {speaker}\n\n{}\n\n", message.text.trim()));
        }
        out.trim_end().to_string()
    }

    pub fn copy_transcript(&mut self, cx: &mut Context<Self>) {
        cx.app().set_clipboard(&self.transcript_markdown());
        self.notice = Some("Copied the transcript.".to_string());
        cx.notify();
    }

    /// Draws every message instead of the latest [`FixHereConfig::max_rendered_messages`].
    pub fn show_earlier_messages(&mut self, cx: &mut Context<Self>) {
        self.show_all_messages = true;
        cx.notify();
    }

    /// Reads `git status` and the diff of [`Self::changes_dir`] since the thread started, so
    /// the user can review the agent's fix.
    pub fn inspect_local_fix_diff(&mut self, cx: &mut Context<Self>) {
        let repo_dir = self.changes_dir();
        let base_commit = self.base_commit.clone();
        self.patch_loading = true;
        self.patch_error = None;
        cx.notify();

        self._patch_task = Some(cx.spawn(
            move |weak: WeakEntity<Self>, mut async_app| async move {
                let res = async_app
                    .background_executor()
                    .spawn(
                        async move { collect_local_git_patch(&repo_dir, base_commit.as_deref()) },
                    )
                    .await;
                let _ = async_app.try_update_entity(&weak, |this, cx| {
                    this.patch_loading = false;
                    match res {
                        Ok(preview) => {
                            this.patch_preview = Some(preview);
                        }
                        Err(err) => {
                            this.patch_error = Some(err);
                        }
                    }
                    cx.notify();
                });
            },
        ));
    }

    /// Current state of the post-edit reload / restart-prompt lifecycle.
    pub fn reload_state(&self) -> &FixHereReloadState {
        &self.reload_state
    }

    /// Whether a [`FixHereReloader`] is attached to this controller.
    pub fn has_reloader(&self) -> bool {
        self.config.reloader.is_some()
    }

    /// Whether completed Fix-Right-Here turns automatically reload or rebuild the app.
    pub fn auto_reload(&self) -> bool {
        self.auto_reload
    }

    /// Toggles automatic reload on completed Fix-Right-Here turns.
    pub fn set_auto_reload(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.auto_reload != enabled {
            self.auto_reload = enabled;
            cx.notify();
        }
    }

    /// Displays a transient `"Applied live…"` confirmation toast, useful after an in-process hot
    /// swap instantiates a fresh view/controller.
    pub fn show_reloaded_toast(&mut self, summary: impl Into<String>, cx: &mut Context<Self>) {
        self.reload_dismissed = false;
        self.reload_state = FixHereReloadState::Reloaded {
            summary: summary.into(),
        };
        self.schedule_reload_toast_clear(cx);
        cx.notify();
    }

    /// Restores an active Fix-Right-Here thread after a live hot reload or restart.
    pub fn restore_thread_session(
        &mut self,
        thread_id: impl Into<String>,
        scope: FixHereScope,
        open: bool,
        cx: &mut Context<Self>,
    ) {
        self.scope = scope;
        self.open = open;
        self.attach_thread(thread_id, cx);
    }

    /// Captures reload continuity metadata (`base_commit`, last applied fingerprint, observed run
    /// count, and workspace baseline) so a hot-swapped or restarted session picks up right where
    /// the previous one left off.
    pub fn reload_session_state(&self) -> FixHereReloadSessionState {
        FixHereReloadSessionState {
            base_commit: self.base_commit.clone(),
            last_applied_fingerprint: self.last_applied_fingerprint,
            last_seen_run_count: self.details.run_count,
            workspace_baseline: self.workspace_baseline.clone(),
        }
    }

    /// Restores reload continuity metadata captured by [`Self::reload_session_state`] right after
    /// [`Self::restore_thread_session`].
    pub fn restore_reload_session_state(&mut self, state: FixHereReloadSessionState) {
        self.base_commit = state.base_commit;
        self.last_applied_fingerprint = state.last_applied_fingerprint;
        self.baseline_fingerprint = state.last_applied_fingerprint;
        self.workspace_baseline = state.workspace_baseline;
        self.restored_run_count =
            (state.last_seen_run_count > 0).then_some(state.last_seen_run_count);
    }

    /// Surfaces a host-side reload failure (such as a failed `dlopen` or ABI check after a
    /// live hot-swap attempt) in the Fix Right Here banner so failures are never silent.
    pub fn report_reload_failure(
        &mut self,
        message: impl Into<String>,
        diagnostics: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self._reload_toast_task = None;
        self.reload_dismissed = false;
        self.reload_state = FixHereReloadState::Failed {
            message: message.into(),
            diagnostics,
            origin: BuildErrorOrigin::Unknown,
        };
        cx.notify();
    }

    /// Surfaces a host-side requirement to restart (for example, when `dlopen` ABI or
    /// `gedk-platform` build-ID verification rejects a live swap) directly as a
    /// [`FixHereReloadState::RestartPrompt`] banner rather than an agent-fixable error.
    pub fn report_restart_required(
        &mut self,
        reason: impl Into<String>,
        detail: Option<String>,
        binary_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self._reload_toast_task = None;
        self.reload_dismissed = false;
        self.reload_state = FixHereReloadState::RestartPrompt {
            reason: reason.into(),
            detail,
            binary_path,
        };
        cx.notify();
    }

    /// Whether a prepared hot-reload artifact is waiting to be swapped on the UI thread.
    pub fn has_pending_hot_reload(&self) -> bool {
        self.pending_hot_apply.is_some()
    }

    /// Takes a prepared hot-reload file artifact without requiring a [`Window`], allowing a host
    /// running hidden in the system tray to swap its UI library immediately before the window
    /// reopens.
    pub fn take_pending_hot_reload_artifact(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(PathBuf, String)> {
        let (_, prepared) = self.pending_hot_apply.take()?;
        match prepared {
            FixHereReloadPrepared::HotReady {
                artifact_path: Some(path),
                summary,
            } => {
                self.reload_dismissed = false;
                self.reload_state = FixHereReloadState::Reloaded {
                    summary: summary.clone(),
                };
                self.schedule_reload_toast_clear(cx);
                cx.notify();
                Some((path, summary))
            }
            other => {
                // Non-file or unexpected artifact: put it back for the windowed handler.
                self.pending_hot_apply = Some((self.reload_generation, other));
                None
            }
        }
    }

    /// Level-triggered reconciliation check run on settled polls when auto-reload is armed.
    ///
    /// If the workspace changed since the session baseline (or since the last applied reload) and
    /// wasn't already attempted on this exact fingerprint, automatically kicks off a reload so no
    /// missed turn-completion edge can ever strand an unapplied edit.
    fn maybe_reconcile_workspace_changes(&mut self, cx: &mut Context<Self>) {
        let Some(reloader) = self.config.reloader.clone() else {
            return;
        };
        if self._reconcile_task.is_some() || self.reload_state.is_busy() {
            return;
        }
        let generation = self.reload_generation;
        let target_dir = self.changes_dir();
        let scope = self.scope;
        let base_commit = self.base_commit.clone();
        let baseline = self.workspace_baseline.clone();
        let baseline_fp = self.baseline_fingerprint;
        let last_applied_fp = self.last_applied_fingerprint;
        let last_failed_fp = self.last_failed_fingerprint;
        let force_recheck = self.reload_recheck_needed;

        let target_dir_for_state = target_dir.clone();

        self._reconcile_task = Some(cx.spawn(
            move |weak: WeakEntity<Self>, mut async_app| async move {
                let outcome = async_app
                    .background_executor()
                    .spawn(async move {
                        let changed = collect_changed_files_since_baseline(
                            &target_dir,
                            base_commit.as_deref(),
                            baseline.as_ref(),
                        );
                        let fp = compute_change_fingerprint(&target_dir, &changed);
                        // Capture an initial baseline on first settled check of an attached thread
                        // that wasn't restored from a hot swap, so untouched pre-existing dirty
                        // files never trigger a spurious build.
                        if baseline.is_none()
                            && baseline_fp.is_none()
                            && last_applied_fp.is_none()
                            && !force_recheck
                        {
                            let fresh_baseline = capture_workspace_baseline(&target_dir);
                            let fresh_fp = reload::compute_change_fingerprint_with_head(
                                &target_dir,
                                fresh_baseline.head_commit.as_deref(),
                                &[],
                            );
                            return (None, Some(fresh_baseline), Some(fresh_fp));
                        }
                        let changed_from_known = Some(fp) != baseline_fp
                            && Some(fp) != last_applied_fp
                            && Some(fp) != last_failed_fp;
                        if !changed_from_known && !force_recheck {
                            return (None, None, None);
                        }
                        if Some(fp) == last_failed_fp {
                            return (None, None, None);
                        }
                        let ctx = FixHereReloadContext {
                            scope,
                            target_dir,
                            base_commit,
                            changed_files: changed,
                        };
                        let plan = reloader.plan(&ctx);
                        let ready = (plan != FixHereApplyPlan::NoChange).then_some((plan, ctx, fp));
                        (ready, None, None)
                    })
                    .await;
                let _ = async_app.try_update_entity(&weak, |this, cx| {
                    this._reconcile_task = None;
                    let (ready_plan, init_baseline, init_fp) = outcome;
                    if let Some(b) = init_baseline
                        && this.workspace_baseline.is_none()
                    {
                        this.workspace_baseline = Some(b);
                        this.baseline_dir = Some(target_dir_for_state);
                    }
                    if let Some(fp) = init_fp
                        && this.baseline_fingerprint.is_none()
                    {
                        this.baseline_fingerprint = Some(fp);
                    }
                    if let Some((plan, ctx, fp)) = ready_plan
                        && this.reload_generation == generation
                        && this.auto_reload
                        && !this.status.is_active()
                        && this.awaiting_turn.is_none()
                        && !this.reload_state.is_busy()
                        && this.pending_hot_apply.is_none()
                        && this.last_applied_fingerprint != Some(fp)
                        && this.baseline_fingerprint != Some(fp)
                    {
                        this.reload_recheck_needed = false;
                        this.begin_reload_with_plan(plan, ctx, fp, cx);
                    }
                });
            },
        ));
    }

    /// Dismisses the floating reload toast or restart banner. If a restart is pending, it remains
    /// reachable from the context menu and Changes tab until applied or superseded.
    pub fn dismiss_reload_banner(&mut self, cx: &mut Context<Self>) {
        match self.reload_state {
            FixHereReloadState::RestartPrompt { .. } => {
                self.reload_dismissed = true;
            }
            FixHereReloadState::Reloaded { .. } | FixHereReloadState::Failed { .. } => {
                self.reload_state = FixHereReloadState::Idle;
                self.reload_dismissed = false;
                self._reload_toast_task = None;
            }
            _ => {}
        }
        cx.notify();
    }

    /// Triggers reload/rebuild immediately (for example from the Changes tab or a test).
    pub fn trigger_reload(&mut self, cx: &mut Context<Self>) {
        self.begin_reload(true, cx);
    }

    fn maybe_auto_reload(&mut self, cx: &mut Context<Self>) {
        if self.auto_reload && self.config.reloader.is_some() {
            self.begin_reload(false, cx);
        }
    }

    fn begin_reload(&mut self, manual: bool, cx: &mut Context<Self>) {
        let Some(reloader) = self.config.reloader.clone() else {
            return;
        };
        self.reload_generation += 1;
        let generation = self.reload_generation;
        self._reconcile_task = None;
        let scope = self.scope;
        let target_dir = self.changes_dir();
        let base_commit = self.base_commit.clone();
        let baseline = self.workspace_baseline.clone();
        let prev_fp = self.last_applied_fingerprint;
        let app_name = self.config.app_name.clone();
        self.reload_recheck_needed = false;
        self._reload_toast_task = None;

        self._reload_task = Some(cx.spawn(
            move |weak: WeakEntity<Self>, mut async_app| async move {
                let (plan, ctx, fp) = async_app
                    .background_executor()
                    .spawn({
                        let reloader = Arc::clone(&reloader);
                        let target_dir = target_dir.clone();
                        let base_commit = base_commit.clone();
                        let baseline = baseline.clone();
                        async move {
                            let mut changed_files = collect_changed_files_since_baseline(
                                &target_dir,
                                base_commit.as_deref(),
                                baseline.as_ref(),
                            );
                            if manual && changed_files.is_empty() {
                                changed_files =
                                    collect_changed_files(&target_dir, base_commit.as_deref());
                            }
                            let fp = compute_change_fingerprint(&target_dir, &changed_files);
                            let ctx = FixHereReloadContext {
                                scope,
                                target_dir,
                                base_commit,
                                changed_files,
                            };
                            let plan = if !manual && prev_fp == Some(fp) {
                                FixHereApplyPlan::NoChange
                            } else {
                                reloader.plan(&ctx)
                            };
                            (plan, ctx, fp)
                        }
                    })
                    .await;

                if plan == FixHereApplyPlan::NoChange {
                    let _ = async_app.try_update_entity(&weak, |this, cx| {
                        if this.reload_generation == generation && manual {
                            this.notice = Some("No code changes to apply.".to_string());
                            cx.notify();
                        }
                    });
                    return;
                }

                Self::execute_reload_plan(
                    weak, async_app, reloader, generation, app_name, baseline, plan, ctx, fp,
                )
                .await;
            },
        ));
    }

    fn begin_reload_with_plan(
        &mut self,
        plan: FixHereApplyPlan,
        ctx: FixHereReloadContext,
        fp: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(reloader) = self.config.reloader.clone() else {
            return;
        };
        if plan == FixHereApplyPlan::NoChange {
            return;
        }
        self.reload_generation += 1;
        let generation = self.reload_generation;
        self._reconcile_task = None;
        let baseline = self.workspace_baseline.clone();
        let app_name = self.config.app_name.clone();
        self.reload_recheck_needed = false;
        self._reload_toast_task = None;

        self._reload_task = Some(
            cx.spawn(move |weak: WeakEntity<Self>, async_app| async move {
                Self::execute_reload_plan(
                    weak, async_app, reloader, generation, app_name, baseline, plan, ctx, fp,
                )
                .await;
            }),
        );
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_reload_plan(
        weak: WeakEntity<Self>,
        mut async_app: crate::app::AsyncApp,
        reloader: Arc<dyn FixHereReloader>,
        generation: u64,
        app_name: String,
        baseline: Option<WorkspaceBaseline>,
        plan: FixHereApplyPlan,
        ctx: FixHereReloadContext,
        fp: u64,
    ) {
        let progress_summary = match &plan {
            FixHereApplyPlan::HotReload { summary } => summary.clone(),
            FixHereApplyPlan::RestartRequired { .. } => {
                format!("Rebuilding {app_name}…")
            }
            FixHereApplyPlan::NoChange => return,
        };

        let still_current = async_app
            .try_update_entity(&weak, |this, cx| {
                if this.reload_generation != generation {
                    return false;
                }
                this.reload_dismissed = false;
                this.reload_state = FixHereReloadState::Reloading {
                    summary: progress_summary,
                };
                cx.notify();
                true
            })
            .unwrap_or(false);
        if !still_current {
            return;
        }

        let target_dir_for_baseline = ctx.target_dir.clone();
        let (prepared, post_baseline, applied_fp, changed_during_build) = async_app
            .background_executor()
            .spawn(async move {
                let prepared = reloader.prepare(&ctx, &plan);
                if matches!(prepared, FixHereReloadPrepared::Failed { .. }) {
                    return (prepared, None, fp, false);
                }

                // Ultra-fast zero-git-spawn post-build check: verify HEAD (pure-Rust `.git/HEAD`
                // read) and stat only `ctx.changed_files`. When nothing changed mid-build and we
                // already have a baseline, update it in memory instead of spawning 8 git processes
                // on the critical path before delivering `HotReady` to the UI thread.
                let post_head = reload::current_head_commit(&ctx.target_dir);
                let post_fp_fast = reload::compute_change_fingerprint_with_head(
                    &ctx.target_dir,
                    post_head.as_deref(),
                    &ctx.changed_files,
                );
                let changed_during_build = post_fp_fast != fp;
                if changed_during_build {
                    return (prepared, None, fp, true);
                }

                let new_base = if let Some(mut base) = baseline {
                    base.head_commit = post_head.clone();
                    for rel in &ctx.changed_files {
                        match reload::read_file_stamp(&ctx.target_dir, rel) {
                            Some(stamp) => {
                                base.dirty_stamps.insert(rel.clone(), Some(stamp));
                            }
                            None => {
                                base.dirty_stamps.remove(rel);
                            }
                        }
                    }
                    base
                } else {
                    capture_workspace_baseline(&ctx.target_dir)
                };
                let new_applied_fp = reload::compute_change_fingerprint_with_head(
                    &ctx.target_dir,
                    new_base.head_commit.as_deref(),
                    &[],
                );
                (prepared, Some(new_base), new_applied_fp, false)
            })
            .await;

        let _ = async_app.try_update_entity(&weak, |this, cx| {
            if this.reload_generation != generation {
                return;
            }
            match prepared {
                FixHereReloadPrepared::NoChange => {
                    this.reload_state = FixHereReloadState::Idle;
                }
                FixHereReloadPrepared::HotReady { .. } => {
                    this.last_applied_fingerprint = Some(applied_fp);
                    this.baseline_fingerprint = Some(applied_fp);
                    this.last_failed_fingerprint = None;
                    if let Some(b) = post_baseline {
                        this.workspace_baseline = Some(b);
                        this.baseline_dir = Some(target_dir_for_baseline);
                    }
                    this.reload_recheck_needed = changed_during_build;
                    this.pending_hot_apply = Some((generation, prepared));
                }
                FixHereReloadPrepared::RestartReady {
                    reason,
                    detail,
                    binary_path,
                } => {
                    this.last_applied_fingerprint = Some(applied_fp);
                    this.baseline_fingerprint = Some(applied_fp);
                    this.last_failed_fingerprint = None;
                    if let Some(b) = post_baseline {
                        this.workspace_baseline = Some(b);
                        this.baseline_dir = Some(target_dir_for_baseline);
                    }
                    this.reload_recheck_needed = changed_during_build;
                    this.reload_dismissed = false;
                    this.reload_state = FixHereReloadState::RestartPrompt {
                        reason,
                        detail,
                        binary_path,
                    };
                }
                FixHereReloadPrepared::Failed {
                    message,
                    diagnostics,
                    origin,
                } => {
                    this.last_failed_fingerprint = Some(fp);
                    this.reload_dismissed = false;
                    this.reload_state = FixHereReloadState::Failed {
                        message,
                        diagnostics,
                        origin,
                    };
                }
            }
            cx.notify();
        });
    }

    /// Runs any pending UI-thread hot reload prepared by [`Self::begin_reload`]. Called
    /// automatically by [`FixHereHost`] before laying out the host view.
    pub fn apply_pending_hot_reload(controller: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let pending = cx.update_entity(controller, |this, _| this.pending_hot_apply.take());
        let Some((generation, prepared)) = pending else {
            return;
        };
        let handler = controller.read(cx).config.on_hot_reload.clone();
        let result = match handler {
            Some(f) => f(&prepared, window, cx),
            None => match &prepared {
                FixHereReloadPrepared::HotReady { summary, .. } => {
                    FixHereApplyResult::Applied(summary.clone())
                }
                _ => FixHereApplyResult::Failed(
                    "Hot reload handler is not configured on this app.".to_string(),
                ),
            },
        };
        cx.update_entity(controller, |this, fcx| {
            if this.reload_generation != generation {
                return;
            }
            match result {
                FixHereApplyResult::Applied(summary) => {
                    this.reload_dismissed = false;
                    this.reload_state = FixHereReloadState::Reloaded { summary };
                    this.schedule_reload_toast_clear(fcx);
                }
                FixHereApplyResult::RestartRequired {
                    reason,
                    detail,
                    binary_path,
                } => {
                    this.reload_dismissed = false;
                    this.reload_state = FixHereReloadState::RestartPrompt {
                        reason,
                        detail,
                        binary_path,
                    };
                }
                FixHereApplyResult::Failed(message) => {
                    this.reload_dismissed = false;
                    this.reload_state = FixHereReloadState::Failed {
                        message,
                        diagnostics: None,
                        origin: BuildErrorOrigin::Unknown,
                    };
                }
            }
            fcx.notify();
        });
        window.mark_dirty();
    }

    /// Confirms the pending restart prompt and invokes `FixHereConfig::on_restart_confirmed`.
    pub fn confirm_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let binary = match &self.reload_state {
            FixHereReloadState::RestartPrompt { binary_path, .. } => binary_path.clone(),
            _ => return,
        };
        let Some(handler) = self.config.on_restart_confirmed.clone() else {
            self.reload_state = FixHereReloadState::Failed {
                message: "Restart handler is not configured; restart the app manually.".to_string(),
                diagnostics: None,
                origin: BuildErrorOrigin::Unknown,
            };
            cx.notify();
            return;
        };
        self.reload_state = FixHereReloadState::Restarting;
        cx.notify();
        if let Err(err) = handler(binary.as_deref(), window, cx.app_mut()) {
            self.reload_state = FixHereReloadState::Failed {
                message: err,
                diagnostics: None,
                origin: BuildErrorOrigin::Unknown,
            };
            cx.notify();
        }
        window.mark_dirty();
    }

    /// Hands build diagnostics from a failed reload back into the active Fix Right Here thread so
    /// the agent can fix the build error immediately.
    pub fn send_reload_error_to_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (message, diagnostics, origin) = match &self.reload_state {
            FixHereReloadState::Failed {
                message,
                diagnostics,
                origin,
            } => (message.clone(), diagnostics.clone(), origin.clone()),
            _ => return,
        };
        if let BuildErrorOrigin::ExternalDependency { sample_file, .. } = origin {
            self.notice = Some(format!(
                "Build failed in an external dependency outside this thread's checkout ({}); not sent to the agent.",
                sample_file.display()
            ));
            cx.notify();
            window.mark_dirty();
            return;
        }
        let mut detail = diagnostics.unwrap_or(message);
        if detail.len() > 8 * 1024 {
            let mut end = 8 * 1024;
            while !detail.is_char_boundary(end) {
                end -= 1;
            }
            detail.truncate(end);
            detail.push_str("\n…(truncated)");
        }
        let prompt = format!(
            "The automatic reload build failed after your edit. Please fix the build error:\n\n```\n{detail}\n```"
        );
        self.reload_state = FixHereReloadState::Idle;
        self.reload_dismissed = false;
        self.open = true;
        self.tab = FixHereTab::Chat;
        self.composer.update(cx, |input, _| input.set_text(prompt));
        self.send_current_input(cx);
        window.mark_dirty();
    }

    fn schedule_reload_toast_clear(&mut self, cx: &mut Context<Self>) {
        let generation = self.reload_generation;
        self._reload_toast_task = Some(cx.after(Duration::from_secs(4), move |this, cx| {
            if this.reload_generation == generation
                && matches!(this.reload_state, FixHereReloadState::Reloaded { .. })
            {
                this.reload_state = FixHereReloadState::Idle;
                cx.notify();
            }
        }));
    }

    /// Builds the standard right-click menu items for `controller`.
    ///
    /// Applications with their own custom `.context_menu(...)` can splice these items into any
    /// element-level menu so `"Fix right here…"` appears alongside domain-specific actions.
    pub fn context_menu_items(
        controller: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<MenuItem> {
        let (target, app_name, has_ok_source, resume_label, has_restart_prompt, extra_provider) = {
            let ctrl = controller.read(cx);
            let resume_label = ctrl.thread_id.as_ref().map(|_| match ctrl.status {
                FixHereThreadState::Sending
                | FixHereThreadState::Running
                | FixHereThreadState::WaitingOnTasks => "Resume agent chat… (working)",
                FixHereThreadState::WaitingForInput => "Resume agent chat… (needs your reply)",
                FixHereThreadState::Completed => "Resume agent chat… (replied)",
                FixHereThreadState::Error(_) => "Resume agent chat… (error)",
                FixHereThreadState::Idle | FixHereThreadState::Stopped => "Resume agent chat…",
            });
            (
                ctrl.pending_target.clone(),
                ctrl.config.app_name.clone(),
                ctrl.config.vendored_gedk.is_some(),
                resume_label,
                matches!(ctrl.reload_state, FixHereReloadState::RestartPrompt { .. }),
                ctrl.config.extra_menu_items.clone(),
            )
        };

        let fix_label = if target.name.is_some() || target.role.is_some() {
            format!(
                "Fix {} right here…",
                truncate_chars(&target.short_label(), 34)
            )
        } else {
            format!("Fix {app_name} right here…")
        };

        let mut items = Vec::new();
        {
            let ctrl = controller.clone();
            let target_app = target.clone();
            items.push(MenuItem::action(fix_label, move |win, app| {
                app.update_entity(&ctrl, |this, cx| {
                    this.open_for_target(target_app.clone(), FixHereScope::App, win, cx);
                });
            }));
        }

        if has_ok_source {
            let ctrl = controller.clone();
            let target_ok = target.clone();
            items.push(MenuItem::action(
                "Fix gedk UI here…",
                move |win, app| {
                    app.update_entity(&ctrl, |this, cx| {
                        this.open_for_target(target_ok.clone(), FixHereScope::Gedk, win, cx);
                    });
                },
            ));
        }

        if let Some(label) = resume_label {
            let ctrl = controller.clone();
            items.push(MenuItem::action(label, move |win, app| {
                app.update_entity(&ctrl, |this, cx| {
                    this.reopen(win, cx);
                });
            }));
        }

        if has_restart_prompt {
            let ctrl = controller.clone();
            items.push(MenuItem::action(
                "Restart to apply fix…",
                move |win, app| {
                    app.update_entity(&ctrl, |this, cx| {
                        this.confirm_restart(win, cx);
                    });
                },
            ));
        }

        items.push(MenuItem::separator());

        {
            let ctrl = controller.clone();
            let target_copy = target.clone();
            items.push(MenuItem::action("Copy UI context", move |win, app| {
                let text = {
                    let c = ctrl.read(app);
                    target_copy.to_context_markdown(
                        &c.config.app_name,
                        c.scope,
                        c.config.target_dir_for(c.scope),
                        c.config.vendored_gedk.as_deref(),
                    )
                };
                app.set_clipboard(&text);
                app.update_entity(&ctrl, |this, cx| {
                    this.notice = Some("Copied UI context to clipboard.".to_string());
                    cx.notify();
                });
                win.mark_dirty();
            }));
        }

        if let Some(provider) = extra_provider {
            let extra = provider(&target, window, cx);
            if !extra.is_empty() {
                items.push(MenuItem::separator());
                items.extend(extra);
            }
        }

        items
    }
}

/// Extension trait attaching the first-class Fix-Right-Here right-click menu and agent chat popup
/// to any root element.
pub trait FixHereExt: IntoElement + Sized {
    /// Wraps `self` with right-click/`Shift+F10` target inspection, the Fix-Right-Here context
    /// menu, and the accessible agent chat modal dialog driven by `controller`.
    fn fix_here_host(self, controller: &Entity<FixHereController>) -> FixHereHost {
        FixHereHost {
            child: Some(self.into_any_element()),
            controller: controller.clone(),
        }
    }
}

impl<E: IntoElement> FixHereExt for E {}

/// Root element wrapper created by [`FixHereExt::fix_here_host`].
///
/// Prepainting delegates directly to the wrapped root element first so the app's own root element
/// keeps `DispatchNodeId(0)` (preserving unfocused keyboard shortcuts, `key_context`, and layout
/// constraints). Right-click and `Menu`/`Shift+F10` listeners attach in bubble phase to root-level
/// dispatch nodes plus a behind-everything fallback hitbox for empty canvas clicks.
pub struct FixHereHost {
    child: Option<AnyElement>,
    controller: Entity<FixHereController>,
}

pub struct FixHereHostLayoutState {
    child: AnyElement,
    menu_el: AnyElement,
    dialog_el: AnyElement,
    reload_el: AnyElement,
    reload_lid: LayoutId,
}

impl Element for FixHereHost {
    type RequestLayoutState = FixHereHostLayoutState;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        FixHereController::apply_pending_hot_reload(&self.controller, window, cx);

        let mut child = self.child.take().unwrap_or_else(AnyElement::empty);
        let child_lid = child.request_layout(window, cx);

        let (menu_open, menu_anchor) = {
            let c = self.controller.read(cx);
            (c.menu_open, c.menu_anchor)
        };
        let mut menu_el = if menu_open {
            let items = FixHereController::context_menu_items(&self.controller, window, cx);
            let ctrl_close = self.controller.clone();
            menu("gedk-fix-here-menu")
                .label("Fix right here menu")
                .open(true)
                .anchor(menu_anchor)
                .items(items)
                .on_close(move |win, app| {
                    app.update_entity(&ctrl_close, |this, cx| this.close_menu(cx));
                    win.mark_dirty();
                })
                .into_any_element()
        } else {
            menu("gedk-fix-here-menu")
                .label("Fix right here menu")
                .open(false)
                .into_any_element()
        };
        let _ = menu_el.request_layout(window, cx);

        let mut dialog_el = FixHereController::render_dialog(&self.controller, window, cx);
        let _ = dialog_el.request_layout(window, cx);

        let mut reload_el = FixHereController::render_reload_overlay(&self.controller, window, cx);
        let reload_lid = reload_el.request_layout(window, cx);

        (
            child_lid,
            FixHereHostLayoutState {
                child,
                menu_el,
                dialog_el,
                reload_el,
                reload_lid,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // 1. Prepaint the app's root element first so it stays DispatchNodeId(0) with zero
        //    layout or unfocused key-routing perturbation.
        req.child.prepaint_at(bounds, window, cx);

        // 2. Attach Bubble right-click and Menu/Shift+F10 listeners to every root-level dispatch
        //    node created by the child tree, plus a behind-everything fallback hitbox for clicks
        //    landing on non-interactive canvas space.
        if !window.is_inert() {
            let ctrl_rmb = self.controller.clone();
            let rmb_listener: Rc<dyn Fn(&MouseDownEvent, DispatchPhase, &mut Window, &mut App)> =
                Rc::new(move |ev: &MouseDownEvent, phase, win, app| {
                    if phase != DispatchPhase::Bubble || ev.button != MouseButton::Right {
                        return;
                    }
                    if ctrl_rmb.read(app).is_open() {
                        return;
                    }
                    let pos = ev.position;
                    let extra = ctrl_rmb
                        .read(app)
                        .config
                        .context_provider
                        .as_ref()
                        .map(|f| f(win, app))
                        .unwrap_or_default();
                    let captured = FixHereTarget::capture_at(win, pos, extra);
                    app.update_entity(&ctrl_rmb, |this, cx| {
                        this.open_menu_for_target(captured, pos, cx);
                    });
                    win.mark_dirty();
                    win.stop_propagation();
                });

            let ctrl_key = self.controller.clone();
            let key_listener: Rc<dyn Fn(&KeyDownEvent, DispatchPhase, &mut Window, &mut App)> =
                Rc::new(move |ev: &KeyDownEvent, phase, win, app| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let is_ctx_key = ev.keystroke.key == "menu"
                        || (ev.keystroke.key == "f10"
                            && ev.keystroke.modifiers.contains(Modifiers::SHIFT));
                    if !is_ctx_key || ctrl_key.read(app).is_open() {
                        return;
                    }
                    let extra = ctrl_key
                        .read(app)
                        .config
                        .context_provider
                        .as_ref()
                        .map(|f| f(win, app))
                        .unwrap_or_default();
                    let captured = FixHereTarget::capture_focused(win, extra);
                    let anchor = captured.pointer;
                    app.update_entity(&ctrl_key, |this, cx| {
                        this.open_menu_for_target(captured, anchor, cx);
                    });
                    win.mark_dirty();
                    win.stop_propagation();
                });

            let root_nodes = window.root_dispatch_nodes();
            for node_id in root_nodes {
                let node = window.dispatch_node_mut(node_id);
                node.mouse_down.push(Rc::clone(&rmb_listener));
                node.key_down.push(Rc::clone(&key_listener));
            }

            let bg_node = window.push_dispatch_node();
            let bg_hb = window.insert_background_hitbox(bounds, bg_node, None);
            {
                let node = window.dispatch_node_mut(bg_node);
                node.bounds = bounds;
                node.hitbox_id = Some(bg_hb);
                node.mouse_down.push(rmb_listener);
                node.key_down.push(key_listener);
            }
            window.pop_dispatch_node();
        }

        // 3. Prepaint the controlled context menu, reload overlay, and Fix-Right-Here modal dialog overlays.
        window.compute_sublayout(req.reload_lid, window.viewport_size());
        req.reload_el.prepaint_with_origin(Point::ZERO, window, cx);
        req.menu_el.prepaint_at(bounds, window, cx);
        req.dialog_el.prepaint_at(bounds, window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        req.child.paint_at(bounds, window, cx);
        req.reload_el.paint_at(bounds, window, cx);
        req.menu_el.paint_at(bounds, window, cx);
        req.dialog_el.paint_at(bounds, window, cx);
    }
}
