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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ChatModel {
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
