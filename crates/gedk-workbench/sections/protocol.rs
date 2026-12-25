//! Workbench sends display state, never project handles, filesystem commands or prompts.
//! A worker can request only the actions below, scoped to the displayed app and build.
use gedk::prelude::*;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

pub const HOST: &str = "desk@workbench";
pub const ACTIONS: &str = "desk/actions";
pub const RUN: &str = "gedk-section-run";
pub const TOOLS: &str = "gedk-section-tools";
pub const CHAT: &str = "gedk-section-chat";
pub const STRIP: &str = "gedk-section-strip";
pub const CANVAS: &str = "gedk-section-canvas";
pub const SELECTION: &str = "gedk-section-selection";

pub const ALL_SECTIONS: [&str; 6] = [RUN, TOOLS, CHAT, STRIP, CANVAS, SELECTION];

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum RailTab {
    #[default]
    Problems,
    Log,
    Inspect,
}

impl RailTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Problems => "Problems",
            Self::Log => "Log",
            Self::Inspect => "Inspect",
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Problem {
    pub index: usize,
    pub error: bool,
    pub name: String,
    pub message: String,
    pub location: Option<String>,
    pub detail: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Tools {
    pub tab: RailTab,
    pub count: usize,
    pub errors: usize,
    pub selected: Option<usize>,
    pub last_ok: Option<bool>,
    pub problems: Vec<Problem>,
    pub log: Rc<Vec<(bool, String)>>,
    #[serde(default)]
    pub detail: Option<(String,String)>,
    pub inspect: Rc<Vec<(String, String)>>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Run {
    pub running: bool,
    pub paused: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum ChatStep {
    #[default]
    Target,
    Design,
    Brief,
    Review,
    Thread,
}

/// Window conventions a desktop app follows: chrome, controls and menu placement.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum DesktopPlatform {
    #[default]
    Linux,
    MacOs,
    Windows,
}

impl DesktopPlatform {
    pub const ALL: [Self; 3] = [Self::Linux, Self::MacOs, Self::Windows];

    pub fn label(self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::MacOs => "macOS",
            Self::Windows => "Windows",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ChatRelease {
    DesktopApp { platform: DesktopPlatform },
    AudioPlugin { live_height: bool },
}

impl ChatRelease {
    pub fn valid(self) -> bool {
        true
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::DesktopApp { platform: DesktopPlatform::Linux } => "Desktop app · Linux",
            Self::DesktopApp { platform: DesktopPlatform::MacOs } => "Desktop app · macOS",
            Self::DesktopApp { platform: DesktopPlatform::Windows } => "Desktop app · Windows",
            Self::AudioPlugin { live_height: false } => "Audio plugin",
            Self::AudioPlugin { live_height: true } => "Audio plugin · Live height",
        }
    }

    /// Whether two releases share a design catalog, so switching keeps the gallery open.
    pub fn same_kind(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::DesktopApp { .. }, Self::DesktopApp { .. })
                | (Self::AudioPlugin { .. }, Self::AudioPlugin { .. })
        )
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ChatRole {
    Agent,
    User,
    System,
}

/// Where each view sits on its canvas, as `(column, row)`, with the ones that may change lit.
pub type MapCells = Vec<(usize, usize, bool)>;

/// The part of an app a message is about.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatScope {
    /// The views that may change, by id. Empty means the whole app.
    pub views: Vec<String>,
    /// "Rehearse", "Setlist and Parts" or "Whole app".
    pub label: String,
    pub map: MapCells,
}

/// How a view stands while the agent works, as the chat and its frame show it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ViewState {
    /// Planned, after the one being built.
    Queued,
    /// Being built or changed.
    Building,
    /// Outside what the running change may touch.
    Unchanged,
    /// Its code did not build or run.
    Failed,
    /// Outside the last change's scope, but its code changed anyway.
    AlsoChanged,
    /// Named by the agent as a view a change would reach.
    Affected,
    /// Its picture is being taken again.
    Updating,
    Ready,
}

impl ViewState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Building => "building",
            Self::Unchanged => "unchanged",
            Self::Failed => "build failed",
            Self::AlsoChanged => "also changed",
            Self::Affected => "would change too",
            Self::Updating => "updating",
            Self::Ready => "ready",
        }
    }
}

/// One view in the chat's list.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatView {
    pub id: String,
    pub title: String,
    pub purpose: String,
    pub state: ViewState,
    pub map: MapCells,
}

/// One way to go on that the agent offers.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatChoice {
    pub label: String,
    pub detail: String,
    pub picked: bool,
}

/// A question the agent waits on.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatQuestion {
    pub text: String,
    pub choices: Vec<ChatChoice>,
    /// Picks wait for an Answer button under this question.
    pub submit: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub text: String,
    /// The part of the app this message was about, when it named one.
    #[serde(default)]
    pub scope: Option<ChatScope>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ChatModel {
    /// The app this conversation belongs to, or empty for a frame on the shared canvas.
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    /// What the next message changes, for an app with more than one view.
    #[serde(default)]
    pub scope: Option<ChatScope>,
    /// What the composer promises about the rest of the app.
    #[serde(default)]
    pub reach: String,
    #[serde(default)]
    pub send_label: String,
    #[serde(default)]
    pub placeholder: String,
    /// The app's views, listed while the whole app is being edited.
    #[serde(default)]
    pub views: Vec<ChatView>,
    #[serde(default)]
    pub questions: Vec<ChatQuestion>,
    /// What the last change did to the rest of the app, or why the next one has to wait.
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub can_new: bool,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub preview: Option<std::path::PathBuf>,
    pub width: f32,
    pub step: ChatStep,
    pub release: Option<ChatRelease>,
    pub design: usize,
    pub sample: usize,
    pub has_apps: bool,
    pub occupied: bool,
    pub preview_requested: bool,
    pub supported: bool,
    pub draft: String,
    pub draft_epoch: u64,
    pub thread_status: String,
    pub thread_active: bool,
    /// Unlike thread_active, excludes questions and approval waits.
    #[serde(default)]
    pub thread_busy: bool,
    pub can_stop: bool,
    pub thread_failed: bool,
    pub discovering: bool,
    pub details_open: bool,
    pub messages: Rc<Vec<ChatMessage>>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum StripMenu {
    Actions,
    Apps,
    Preset,
    Scale,
    Import,
    Zoom,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum StripTone {
    Calm,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MetricsSnapshot {
    pub cpu: Option<u32>,
    pub gpu: Option<u32>,
    pub ram: Option<u32>,
    pub fps: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StripModel {
    /// The app whose canvas is shown, or `None` for the shared canvas.
    #[serde(default)]
    pub app_name: Option<String>,
    /// The view being edited.
    #[serde(default)]
    pub editing: Option<String>,
    #[serde(default)]
    pub errors: usize,
    pub width: f32,
    pub single_row: bool,
    pub chat_open: bool,
    pub tools_open: bool,
    pub menu: Option<StripMenu>,
    pub status: Option<(String, StripTone)>,
    pub metrics: Option<MetricsSnapshot>,
    pub has_selected: bool,
    pub preset_label: String,
    pub scale_label: String,
    pub zoom_pct: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum CanvasPanel {
    Places,
    Help,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum CanvasPlaceKind {
    Section,
    View,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CanvasEditorModel {
    pub kind: CanvasPlaceKind,
    pub text: String,
    pub epoch: u64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MinimapModel {
    pub viewport: [f32; 4],
    pub frames: Vec<([f32; 4], bool)>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CanvasHudModel {
    pub vp_w: f32,
    pub vp_h: f32,
    pub panel: Option<CanvasPanel>,
    pub grid_snap: bool,
    pub guides: bool,
    pub minimap: bool,
    pub has_selection: bool,
    pub sections: Vec<String>,
    pub views: Vec<String>,
    pub editor: Option<CanvasEditorModel>,
    pub map: Option<MinimapModel>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ArrangeKind {
    Left,
    Center,
    Right,
    Top,
    Middle,
    Bottom,
    Horizontal,
    Vertical,
    Grid,
}

impl ArrangeKind {
    pub fn minimum(self) -> usize {
        match self {
            Self::Horizontal | Self::Vertical => 3,
            _ => 2,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SelectionModel {
    pub count: usize,
    pub narrow: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Action {
    // Tools
    Tab(RailTab),
    Select(usize),
    Open(usize),
    Ask(usize),
    AskBuild,
    InspectRow(usize),
    CopyInspect(usize),
    // Run
    Pause,
    Step,
    Rebuild,
    AskPreview,
    // Chat
    ChatRelease(ChatRelease),
    ChatStep(ChatStep),
    ChatDesign(usize),
    ChatSample(usize),
    ChatFitAll,
    ChatTogglePreview,
    ChatDraft(String),
    ChatReview(String),
    ChatBuild,
    ChatDetails,
    ChatRemovePreview,
    ChatNew,
    ChatStop,
    ChatSend(String),
    /// Aims the chat at one view, by id.
    ChatEditView(String),
    ChatEditApp,
    /// Picks choice `.1` of question `.0`.
    ChatChoose(usize, usize),
    /// Sends the picks of the request question `.0` belongs to.
    ChatAnswer(usize),
    // Strip
    StripToggleChat,
    StripToggleTools,
    StripMenu {
        menu: StripMenu,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
    },
    StripRunSlot {
        x: f32,
        y: f32,
    },
    // Canvas HUD
    CanvasToggleTools,
    CanvasToggleMinimap,
    CanvasToggleHelp,
    CanvasClosePanel,
    CanvasToggleGrid,
    CanvasToggleGuides,
    CanvasStartPlace(CanvasPlaceKind),
    CanvasEditorDraft(String),
    CanvasSavePlace(String),
    CanvasCancelPlace,
    CanvasRecallPlace(CanvasPlaceKind, usize),
    CanvasDeletePlace(CanvasPlaceKind, usize),
    CanvasPanTo {
        x: f32,
        y: f32,
    },
    // Selection toolbar
    SelectionArrange(ArrangeKind),
    SelectionFit,
    SelectionRemove,
    // Protocol ack (carries publish_seq)
    Received,
}

pub type Emit = Rc<dyn Fn(Action, &mut Window, &mut App)>;

pub fn click(emit: &Emit, action: Action) -> impl Fn(&ClickEvent, &mut Window, &mut App) {
    let emit = emit.clone();
    move |_, window, app| emit(action.clone(), window, app)
}
