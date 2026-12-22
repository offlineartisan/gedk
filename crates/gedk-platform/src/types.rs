use std::ffi::c_void;
use std::path::PathBuf;

use bitflags::bitflags;

/// Known non-wheel pointer button codes emitted on [`Event::PointerButton`].
///
/// The list is not exhaustive: backends (notably X11) may forward additional non-wheel
/// button numbers unchanged.
pub const POINTER_BUTTON_LEFT: u32 = 1;
pub const POINTER_BUTTON_RIGHT: u32 = 2;
pub const POINTER_BUTTON_MIDDLE: u32 = 3;
pub const POINTER_BUTTON_XBUTTON1: u32 = 8;
pub const POINTER_BUTTON_XBUTTON2: u32 = 9;

/// Display backend selection for [`crate::PlatformConfig`].
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Backend {
    /// Automatically select the native backend for the current OS:
    /// Wayland (falling back to X11) on Linux, Wayland/X11 (falling back to bare-metal
    /// FreeBSD VT framebuffer + evdev) on FreeBSD, Cocoa (`MacOS`) on macOS, Win32 (`Windows`) on Windows.
    Auto,
    /// Require Wayland on Linux or FreeBSD (`WAYLAND_DISPLAY` must be set).
    Wayland,
    /// Require X11 on Linux or FreeBSD (`DISPLAY` must be set).
    X11,
    /// Require bare-metal FreeBSD VT framebuffer + evdev display backend (no X11 or Wayland).
    FreeBsd,
    /// Explicit headless backend for CI and non-GPU unit/integration tests on any OS.
    Headless,
    /// Require native macOS Cocoa backend.
    MacOS,
    /// Require native Windows Win32 backend.
    Windows,
    /// Require native Android (`ANativeWindow` / `EGL` / `GLES 3.0`) backend.
    Android,
    /// Require native iOS (`UIKit` / `CAMetalLayer` / `Metal`) backend.
    Ios,
}

/// Accessibility server mode.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AccessibilityMode {
    /// Activate automatically when AT-SPI / a screen reader connects (zero tree publication cost when inactive).
    Auto,
    /// Enable AccessKit + live AT-SPI AND maintain an in-process `accesskit_consumer::Tree` on every commit.
    Always,
    /// Skip assistive-technology bridge activation for zero overhead.
    Disabled,
}

/// Logical 2D rectangle `(x, y, width, height)`.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }
}

/// Identifier for a native or headless window owned by [`crate::PlatformApp`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowId(pub i32);

impl WindowId {
    /// Primary window ID (`0`).
    pub const PRIMARY: WindowId = WindowId(0);

    pub const fn raw(self) -> i32 {
        self.0
    }
}

/// Logical edge insets in density-independent pixels (used for safe areas, display cutouts,
/// and soft-keyboard occlusion).
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct WindowInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl WindowInsets {
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0
    }
}

/// Coherent snapshot of a window's physical framebuffer size, logical size, DPI scale factor,
/// safe-area insets (notch / status bar / home indicator), and soft-keyboard occlusion insets.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct WindowMetrics {
    pub physical_size: (u32, u32),
    pub logical_size: (u32, u32),
    pub scale_factor: f32,
    pub safe_area_insets: WindowInsets,
    pub keyboard_insets: WindowInsets,
}

impl WindowMetrics {
    /// Creates a `WindowMetrics` snapshot with zero safe-area and keyboard insets.
    pub const fn new(
        physical_size: (u32, u32),
        logical_size: (u32, u32),
        scale_factor: f32,
    ) -> Self {
        Self {
            physical_size,
            logical_size,
            scale_factor,
            safe_area_insets: WindowInsets::ZERO,
            keyboard_insets: WindowInsets::ZERO,
        }
    }

    /// Returns a copy of `self` with updated safe-area and keyboard insets.
    pub const fn with_insets(
        mut self,
        safe_area_insets: WindowInsets,
        keyboard_insets: WindowInsets,
    ) -> Self {
        self.safe_area_insets = safe_area_insets;
        self.keyboard_insets = keyboard_insets;
        self
    }

    /// Returns the unobstructed logical content rectangle after subtracting the union of
    /// safe-area and soft-keyboard insets.
    pub fn usable_rect(&self) -> Rect {
        let left = self
            .safe_area_insets
            .left
            .max(self.keyboard_insets.left)
            .max(0.0);
        let top = self
            .safe_area_insets
            .top
            .max(self.keyboard_insets.top)
            .max(0.0);
        let right = self
            .safe_area_insets
            .right
            .max(self.keyboard_insets.right)
            .max(0.0);
        let bottom = self
            .safe_area_insets
            .bottom
            .max(self.keyboard_insets.bottom)
            .max(0.0);
        Rect::new(
            left,
            top,
            (self.logical_size.0 as f32 - left - right).max(0.0),
            (self.logical_size.1 as f32 - top - bottom).max(0.0),
        )
    }
}

/// Phase of a touch point in a multi-touch gesture stream.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum TouchPhase {
    Start,
    Move,
    End,
    Cancel,
}

/// Mobile / embedded application lifecycle state reported by Android `Activity` and iOS
/// `UIApplicationDelegate` / `UISceneDelegate` callbacks.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub enum AppLifecycleState {
    #[default]
    Created,
    Started,
    Resumed,
    Paused,
    Stopped,
    LowMemory,
    Destroyed,
}

/// Logical input class requested for a mobile soft keyboard.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub enum SoftKeyboardType {
    #[default]
    Default,
    Ascii,
    Number,
    Decimal,
    Url,
    Email,
    Password,
    Search,
}

/// Action label shown on the mobile soft keyboard's return key.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub enum SoftKeyboardReturnKey {
    #[default]
    Default,
    Done,
    Go,
    Next,
    Search,
    Send,
}

/// Configuration for requesting the system soft keyboard on mobile platforms (Android / iOS).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct SoftKeyboardConfig {
    pub keyboard_type: SoftKeyboardType,
    pub return_key: SoftKeyboardReturnKey,
    pub multiline: bool,
    pub autocorrect: bool,
}

impl Default for SoftKeyboardConfig {
    fn default() -> Self {
        Self {
            keyboard_type: SoftKeyboardType::Default,
            return_key: SoftKeyboardReturnKey::Default,
            multiline: false,
            autocorrect: true,
        }
    }
}

bitflags! {
    /// Window creation flags controlling decorations, stacking, transparency, and popup behavior.
    ///
    /// Notes on Linux compositor behavior:
    /// - Wayland `xdg_toplevel` windows ignore client-requested screen positions and top-level
    ///   `NO_FOCUS`/`ALWAYS_ON_TOP` hints.
    /// - `POPUP` requires both `parent: Some(...)` and `anchor: Some(...)`.
    /// - `POPUP` without `NO_FOCUS` creates an interactive popup that grabs/focuses input while
    ///   open.
    /// - `POPUP | NO_FOCUS` creates an unfocused borderless popup so parent keyboard focus is
    ///   preserved.
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
    pub struct WindowFlags: u32 {
        const RESIZABLE     = 1;
        const BORDERLESS    = 2;
        const POPUP         = 4;
        const NO_FOCUS      = 8;
        const ALWAYS_ON_TOP = 16;
        const TRANSPARENT   = 32;
        const TRANSIENT     = 64;
    }
}

bitflags! {
    /// Keyboard modifier bitmask.
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
    pub struct Modifiers: u32 {
        const SHIFT = 1;
        const CTRL  = 2;
        const ALT   = 4;
        const META  = 8;
    }
}

/// Controls whether [`crate::PlatformApp`] maps a visible primary toplevel window at startup.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum PrimaryWindowMode {
    /// Default standalone mode: map and expose [`WindowId::PRIMARY`] as a normal toplevel window.
    #[default]
    Standard,
    /// Hosted/daemon mode: keep the internal primary anchor unmapped/unshown and reject
    /// caller operations targeting [`WindowId::PRIMARY`].
    Hidden,
}

/// Typed native parent handle owned by a foreign host (such as a DAW).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ForeignParent {
    /// X11 Window XID (used with [`Backend::X11`]; valid non-zero XID, in-process or cross-process).
    X11(u64),
    /// Win32 parent `HWND` (used with [`Backend::Windows`]; non-null).
    Win32(*mut c_void),
    /// macOS parent `NSView*` (used with [`Backend::MacOS`]; non-null).
    AppKit(*mut c_void),
}

impl ForeignParent {
    pub(crate) fn is_null_or_zero(self) -> bool {
        match self {
            ForeignParent::X11(xid) => xid == 0,
            ForeignParent::Win32(ptr) | ForeignParent::AppKit(ptr) => ptr.is_null(),
        }
    }
}

/// Configuration for initializing [`crate::PlatformApp`].
#[derive(Debug, Clone)]
pub struct PlatformConfig {
    pub backend: Backend,
    pub accessibility_mode: AccessibilityMode,
    pub primary_window_mode: PrimaryWindowMode,
    /// When `true`, indicates the host application (e.g., a DAW) owns the OS UI event pump and
    /// process-level app identity (Win32 message loop / `AppUserModelID` / `WH_MOUSE`, macOS `NSApp`).
    pub host_pumped: bool,
    /// Application identifier (e.g., `"org.example.myapp"`). Sets Wayland `xdg_toplevel`
    /// `app_id` and X11 `WM_CLASS`, is passed to macOS screen keep-on assertions, and is stored
    /// for [`crate::PlatformApp::app_id`] on Windows and headless backends. Defaults to
    /// `"gedk-platform"` when `None`.
    pub app_id: Option<String>,
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub resizable: bool,
}

impl Default for PlatformConfig {
    fn default() -> Self {
        Self {
            backend: Backend::Auto,
            accessibility_mode: AccessibilityMode::Auto,
            primary_window_mode: PrimaryWindowMode::Standard,
            host_pumped: false,
            app_id: None,
            title: "gedk-platform".to_string(),
            width: 800,
            height: 600,
            resizable: true,
        }
    }
}

/// Configuration for creating a secondary native or breakout popup window.
#[derive(Debug, Clone)]
pub struct WindowConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub flags: WindowFlags,
    pub parent: Option<WindowId>,
    /// Native host parent window/view handle for embedding inside a foreign host container.
    /// Mutually exclusive with `parent` and `WindowFlags::POPUP`.
    pub foreign_parent: Option<ForeignParent>,
    /// Parent-window-relative logical anchor rectangle (required when `WindowFlags::POPUP` is set).
    pub anchor: Option<Rect>,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "Window".to_string(),
            width: 320,
            height: 240,
            flags: WindowFlags::RESIZABLE,
            parent: None,
            foreign_parent: None,
            anchor: None,
        }
    }
}

/// Stable identifier for an element inside a window's [`crate::AccessibilityTree`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AccessibilityElementId(pub u64);

impl AccessibilityElementId {
    pub const fn raw(self) -> u64 {
        self.0
    }

    #[cfg(feature = "accessibility")]
    pub fn to_accesskit_node_id(self) -> accesskit::NodeId {
        accesskit::NodeId(self.0)
    }
}

/// Accessibility action requested by an assistive technology.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AccessibilityActionKind {
    Click,
    Focus,
    Blur,
    Collapse,
    Expand,
    Decrement,
    Increment,
    HideTooltip,
    ShowTooltip,
    SetTextSelection,
    ReplaceSelectedText,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
    ScrollIntoView,
    ScrollToPoint,
    SetScrollOffset,
    SetValue,
    ShowContextMenu,
    Custom,
    Unknown(i32),
}

/// Optional payload delivered with [`Event::AccessibilityAction`].
#[derive(Debug, Clone, PartialEq)]
pub enum AccessibilityActionData {
    CustomAction(i32),
    Value(String),
    NumericValue(f64),
    ScrollUnit(i32),
    ScrollHint(i32),
    ScrollToPoint {
        x: f64,
        y: f64,
    },
    SetScrollOffset {
        x: f64,
        y: f64,
    },
    SetTextSelection {
        anchor_line: AccessibilityElementId,
        anchor_offset: i32,
        focus_line: AccessibilityElementId,
        focus_offset: i32,
    },
}

/// Typed events polled from [`crate::PlatformApp::poll_events`].
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    WindowCloseRequested {
        window_id: WindowId,
    },
    /// Emitted when an externally hosted parent destroys an embedded window without a prior
    /// [`crate::PlatformApp::destroy_window`] call. Subsequent draw/query calls on `window_id`
    /// return [`crate::PlatformError::InvalidWindow`], while `destroy_window(window_id)` cleans up
    /// remaining bookkeeping idempotently.
    WindowDestroyed {
        window_id: WindowId,
    },
    WindowResized {
        window_id: WindowId,
        physical_size: (u32, u32),
        logical_size: (u32, u32),
        scale_factor: f32,
    },
    WindowScaleChanged {
        window_id: WindowId,
        physical_size: (u32, u32),
        logical_size: (u32, u32),
        scale_factor: f32,
    },
    WindowFocusChanged {
        window_id: WindowId,
        focused: bool,
    },
    PointerMoved {
        window_id: WindowId,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    PointerButton {
        window_id: WindowId,
        button: u32,
        pressed: bool,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    PointerScroll {
        window_id: WindowId,
        delta_x: f32,
        delta_y: f32,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    Key {
        window_id: WindowId,
        keycode: u32,
        physical_keycode: u32,
        pressed: bool,
        echo: bool,
        modifiers: Modifiers,
    },
    TextInput {
        window_id: WindowId,
        text: String,
    },
    /// An IME composition (preedit) update. An empty `text` ends the composition.
    ///
    /// The cursor is the same on every backend: a half-open `[cursor_start, cursor_end)` range
    /// of character (Unicode scalar) indices into `text`, with
    /// `0 <= cursor_start <= cursor_end <= text.chars().count()`. An empty range is a caret at
    /// `cursor_start`; a non-empty range is the selected clause.
    ImePreedit {
        window_id: WindowId,
        text: String,
        /// Start of the composition cursor, as a character index into `text`.
        cursor_start: i32,
        /// End (exclusive) of the composition cursor, as a character index into `text`.
        cursor_end: i32,
    },
    ImeCommit {
        window_id: WindowId,
        text: String,
    },
    AccessibilityAction {
        window_id: WindowId,
        target: AccessibilityElementId,
        action: AccessibilityActionKind,
        data: Option<AccessibilityActionData>,
    },
}

/// Physical side of a modifier or duplicate key on the keyboard.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub enum KeyLocation {
    #[default]
    Unspecified,
    Left,
    Right,
}

/// Opt-in rich platform event stream returned by [`crate::PlatformApp::poll_platform_events`].
///
/// Preserves the legacy exhaustive [`Event`] contract untouched while delivering extended input,
/// gesture, touch, key unicode/location, file drop (with native drop coordinates), file dialog,
/// and system appearance change events.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum PlatformEvent {
    WindowCloseRequested {
        window_id: WindowId,
    },
    WindowDestroyed {
        window_id: WindowId,
    },
    WindowResized {
        window_id: WindowId,
        physical_size: (u32, u32),
        logical_size: (u32, u32),
        scale_factor: f32,
    },
    WindowScaleChanged {
        window_id: WindowId,
        physical_size: (u32, u32),
        logical_size: (u32, u32),
        scale_factor: f32,
    },
    WindowFocusChanged {
        window_id: WindowId,
        focused: bool,
    },
    PointerMoved {
        window_id: WindowId,
        x: f32,
        y: f32,
        delta_x: f32,
        delta_y: f32,
        modifiers: Modifiers,
    },
    PointerButton {
        window_id: WindowId,
        button: u32,
        pressed: bool,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    PointerScroll {
        window_id: WindowId,
        delta_x: f32,
        delta_y: f32,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    Key {
        window_id: WindowId,
        keycode: u32,
        physical_keycode: u32,
        unicode: Option<char>,
        location: KeyLocation,
        pressed: bool,
        echo: bool,
        modifiers: Modifiers,
    },
    TextInput {
        window_id: WindowId,
        text: String,
    },
    /// An IME composition (preedit) update. An empty `text` ends the composition.
    ///
    /// The cursor is the same on every backend: a half-open `[cursor_start, cursor_end)` range
    /// of character (Unicode scalar) indices into `text`, with
    /// `0 <= cursor_start <= cursor_end <= text.chars().count()`. An empty range is a caret at
    /// `cursor_start`; a non-empty range is the selected clause.
    ImePreedit {
        window_id: WindowId,
        text: String,
        /// Start of the composition cursor, as a character index into `text`.
        cursor_start: i32,
        /// End (exclusive) of the composition cursor, as a character index into `text`.
        cursor_end: i32,
    },
    ImeCommit {
        window_id: WindowId,
        text: String,
    },
    AccessibilityAction {
        window_id: WindowId,
        target: AccessibilityElementId,
        action: AccessibilityActionKind,
        data: Option<AccessibilityActionData>,
    },
    PointerEntered {
        window_id: WindowId,
    },
    PointerExited {
        window_id: WindowId,
    },
    /// Smooth/pixel-precision scroll event (e.g. trackpad pan gesture).
    PointerScrollPrecise {
        window_id: WindowId,
        delta_x: f32,
        delta_y: f32,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    MagnifyGesture {
        window_id: WindowId,
        factor: f32,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    Touch {
        window_id: WindowId,
        touch_id: i32,
        pressed: bool,
        canceled: bool,
        double_tap: bool,
        x: f32,
        y: f32,
    },
    TouchDrag {
        window_id: WindowId,
        touch_id: i32,
        x: f32,
        y: f32,
        delta_x: f32,
        delta_y: f32,
        pressure: f32,
    },
    /// Mobile/multi-touch contact began.
    TouchStart {
        window_id: WindowId,
        touch_id: i32,
        x: f32,
        y: f32,
        pressure: f32,
        double_tap: bool,
    },
    /// Mobile/multi-touch contact moved.
    TouchMove {
        window_id: WindowId,
        touch_id: i32,
        x: f32,
        y: f32,
        delta_x: f32,
        delta_y: f32,
        pressure: f32,
    },
    /// Mobile/multi-touch contact ended cleanly.
    TouchEnd {
        window_id: WindowId,
        touch_id: i32,
        x: f32,
        y: f32,
    },
    /// Mobile/multi-touch contact was cancelled by the OS (e.g. gesture takeover or backgrounding).
    TouchCancel {
        window_id: WindowId,
        touch_id: i32,
        x: f32,
        y: f32,
    },
    /// Safe-area or soft-keyboard insets changed on a window.
    InsetsChanged {
        window_id: WindowId,
        safe_area_insets: WindowInsets,
        keyboard_insets: WindowInsets,
    },
    /// Mobile application lifecycle transition (foreground/background/low-memory/termination).
    AppLifecycleChanged {
        state: AppLifecycleState,
    },
    /// Native rendering surface (`ANativeWindow` / `CAMetalLayer`) became ready for drawing.
    SurfaceCreated {
        window_id: WindowId,
    },
    /// Native rendering surface was torn down; callers must stop drawing and mark GPU resources lost.
    SurfaceDestroyed {
        window_id: WindowId,
    },
    /// Soft keyboard visibility or logical height changed.
    SoftKeyboardChanged {
        window_id: WindowId,
        visible: bool,
        height: f32,
    },
    FilesDropped {
        window_id: WindowId,
        paths: Vec<PathBuf>,
        /// Window-relative logical drop position reported by the OS drag session, if available.
        position: Option<(f32, f32)>,
    },
    FileDialogResult {
        window_id: WindowId,
        request_id: u64,
        confirmed: bool,
        paths: Vec<PathBuf>,
    },
    AppearanceChanged {
        appearance: Appearance,
    },
}

impl From<Event> for PlatformEvent {
    fn from(ev: Event) -> Self {
        match ev {
            Event::WindowCloseRequested { window_id } => Self::WindowCloseRequested { window_id },
            Event::WindowDestroyed { window_id } => Self::WindowDestroyed { window_id },
            Event::WindowResized {
                window_id,
                physical_size,
                logical_size,
                scale_factor,
            } => Self::WindowResized {
                window_id,
                physical_size,
                logical_size,
                scale_factor,
            },
            Event::WindowScaleChanged {
                window_id,
                physical_size,
                logical_size,
                scale_factor,
            } => Self::WindowScaleChanged {
                window_id,
                physical_size,
                logical_size,
                scale_factor,
            },
            Event::WindowFocusChanged { window_id, focused } => {
                Self::WindowFocusChanged { window_id, focused }
            }
            Event::PointerMoved {
                window_id,
                x,
                y,
                modifiers,
            } => Self::PointerMoved {
                window_id,
                x,
                y,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers,
            },
            Event::PointerButton {
                window_id,
                button,
                pressed,
                x,
                y,
                modifiers,
            } => Self::PointerButton {
                window_id,
                button,
                pressed,
                x,
                y,
                modifiers,
            },
            Event::PointerScroll {
                window_id,
                delta_x,
                delta_y,
                x,
                y,
                modifiers,
            } => Self::PointerScroll {
                window_id,
                delta_x,
                delta_y,
                x,
                y,
                modifiers,
            },
            Event::Key {
                window_id,
                keycode,
                physical_keycode,
                pressed,
                echo,
                modifiers,
            } => Self::Key {
                window_id,
                keycode,
                physical_keycode,
                unicode: None,
                location: KeyLocation::Unspecified,
                pressed,
                echo,
                modifiers,
            },
            Event::TextInput { window_id, text } => Self::TextInput { window_id, text },
            Event::ImePreedit {
                window_id,
                text,
                cursor_start,
                cursor_end,
            } => Self::ImePreedit {
                window_id,
                text,
                cursor_start,
                cursor_end,
            },
            Event::ImeCommit { window_id, text } => Self::ImeCommit { window_id, text },
            Event::AccessibilityAction {
                window_id,
                target,
                action,
                data,
            } => Self::AccessibilityAction {
                window_id,
                target,
                action,
                data,
            },
        }
    }
}

impl PlatformEvent {
    /// Projects a legacy-compatible event back into [`Event`], returning `None` for extended-only events.
    pub fn into_legacy_event(self) -> Option<Event> {
        match self {
            Self::WindowCloseRequested { window_id } => {
                Some(Event::WindowCloseRequested { window_id })
            }
            Self::WindowDestroyed { window_id } => Some(Event::WindowDestroyed { window_id }),
            Self::WindowResized {
                window_id,
                physical_size,
                logical_size,
                scale_factor,
            } => Some(Event::WindowResized {
                window_id,
                physical_size,
                logical_size,
                scale_factor,
            }),
            Self::WindowScaleChanged {
                window_id,
                physical_size,
                logical_size,
                scale_factor,
            } => Some(Event::WindowScaleChanged {
                window_id,
                physical_size,
                logical_size,
                scale_factor,
            }),
            Self::WindowFocusChanged { window_id, focused } => {
                Some(Event::WindowFocusChanged { window_id, focused })
            }
            Self::PointerMoved {
                window_id,
                x,
                y,
                modifiers,
                ..
            } => Some(Event::PointerMoved {
                window_id,
                x,
                y,
                modifiers,
            }),
            Self::PointerButton {
                window_id,
                button,
                pressed,
                x,
                y,
                modifiers,
            } => Some(Event::PointerButton {
                window_id,
                button,
                pressed,
                x,
                y,
                modifiers,
            }),
            Self::PointerScroll {
                window_id,
                delta_x,
                delta_y,
                x,
                y,
                modifiers,
            } => Some(Event::PointerScroll {
                window_id,
                delta_x,
                delta_y,
                x,
                y,
                modifiers,
            }),
            Self::Key {
                window_id,
                keycode,
                physical_keycode,
                pressed,
                echo,
                modifiers,
                ..
            } => Some(Event::Key {
                window_id,
                keycode,
                physical_keycode,
                pressed,
                echo,
                modifiers,
            }),
            Self::TextInput { window_id, text } => Some(Event::TextInput { window_id, text }),
            Self::ImePreedit {
                window_id,
                text,
                cursor_start,
                cursor_end,
            } => Some(Event::ImePreedit {
                window_id,
                text,
                cursor_start,
                cursor_end,
            }),
            Self::ImeCommit { window_id, text } => Some(Event::ImeCommit { window_id, text }),
            Self::AccessibilityAction {
                window_id,
                target,
                action,
                data,
            } => Some(Event::AccessibilityAction {
                window_id,
                target,
                action,
                data,
            }),
            _ => None,
        }
    }
}

/// System mouse cursor shape.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub enum CursorShape {
    #[default]
    Arrow,
    IBeam,
    PointingHand,
    Cross,
    Wait,
    Busy,
    Drag,
    CanDrop,
    Forbidden,
    VSize,
    HSize,
    BDiagSize,
    FDiagSize,
    Move,
    VSplit,
    HSplit,
    Help,
}

/// Top-level window presentation mode.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub enum WindowMode {
    #[default]
    Windowed,
    Minimized,
    Maximized,
    Fullscreen,
    ExclusiveFullscreen,
}

/// Edge or corner for initiating an interactive window resize drag.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum WindowResizeEdge {
    TopLeft,
    Top,
    TopRight,
    Left,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

/// Pointer capture / confinement mode.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub enum MouseMode {
    /// Normal visible pointer.
    #[default]
    Visible,
    /// Pointer hidden but unconstrained.
    Hidden,
    /// Pointer hidden and locked for relative motion (e.g., endless-drag knobs or 3D camera).
    Captured,
    /// Pointer visible and confined to the focused window bounds.
    Confined,
    /// Pointer hidden and confined to the focused window bounds.
    ConfinedHidden,
}

/// Operating system accessibility preferences.
///
/// Each field is `Some(true)` / `Some(false)` when reported by the OS, or `None` when
/// unsupported or unavailable on the current backend.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub struct AccessibilityPreferences {
    pub high_contrast: Option<bool>,
    pub reduce_motion: Option<bool>,
    pub reduce_transparency: Option<bool>,
}

impl AccessibilityPreferences {
    pub fn prefers_high_contrast(&self) -> bool {
        self.high_contrast == Some(true)
    }

    pub fn prefers_reduced_motion(&self) -> bool {
        self.reduce_motion == Some(true)
    }

    pub fn prefers_reduced_transparency(&self) -> bool {
        self.reduce_transparency == Some(true)
    }
}

/// Operating system light/dark appearance preference.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub enum Appearance {
    #[default]
    Unknown,
    Light,
    Dark,
}

/// Native file dialog mode.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub enum FileDialogMode {
    #[default]
    OpenFile,
    OpenFiles,
    OpenDir,
    OpenAny,
    SaveFile,
}

/// Configuration for opening a native open/save file dialog.
#[derive(Debug, Clone, Default)]
pub struct FileDialogOptions {
    pub title: String,
    pub directory: Option<PathBuf>,
    pub filename: Option<String>,
    pub show_hidden: bool,
    pub mode: FileDialogMode,
    /// Optional filter specs (e.g. `"*.rs;Rust Sources"`).
    pub filters: Vec<String>,
}

/// Identifier for a physical display / monitor.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct DisplayId(pub i32);

impl DisplayId {
    pub const fn raw(self) -> i32 {
        self.0
    }
}

/// Geometry and DPI metadata for a connected display / monitor.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct DisplayInfo {
    pub id: DisplayId,
    pub is_primary: bool,
    pub bounds: Rect,
    pub usable_bounds: Rect,
    pub dpi: i32,
    pub scale: f32,
    pub refresh_rate: f32,
}

/// Translates a platform keycode (`Event::Key::keycode`) into a canonical
/// lowercase key name (e.g. `"a"`, `"enter"`, `"escape"`, `"backspace"`, `"tab"`, `"f1"`).
pub fn keycode_to_key_name(keycode: u32) -> String {
    const SPECIAL: u32 = 1 << 22;
    match keycode {
        0x20 => "space".to_string(),
        0x21..=0x7e => ((keycode as u8) as char).to_ascii_lowercase().to_string(),
        k if k == (SPECIAL | 0x01) => "escape".to_string(),
        k if k == (SPECIAL | 0x02) => "tab".to_string(),
        k if k == (SPECIAL | 0x03) => "backtab".to_string(),
        k if k == (SPECIAL | 0x04) => "backspace".to_string(),
        k if k == (SPECIAL | 0x05) || k == (SPECIAL | 0x06) => "enter".to_string(),
        k if k == (SPECIAL | 0x07) => "insert".to_string(),
        k if k == (SPECIAL | 0x08) => "delete".to_string(),
        k if k == (SPECIAL | 0x0D) => "home".to_string(),
        k if k == (SPECIAL | 0x0E) => "end".to_string(),
        k if k == (SPECIAL | 0x0F) => "left".to_string(),
        k if k == (SPECIAL | 0x10) => "up".to_string(),
        k if k == (SPECIAL | 0x11) => "right".to_string(),
        k if k == (SPECIAL | 0x12) => "down".to_string(),
        k if k == (SPECIAL | 0x13) => "pageup".to_string(),
        k if k == (SPECIAL | 0x14) => "pagedown".to_string(),
        k if k == (SPECIAL | 0x15) => "shift".to_string(),
        k if k == (SPECIAL | 0x16) => "control".to_string(),
        k if k == (SPECIAL | 0x17) => "meta".to_string(),
        k if k == (SPECIAL | 0x18) => "alt".to_string(),
        k if k == (SPECIAL | 0x42) => "menu".to_string(),
        k if (SPECIAL | 0x1C..=SPECIAL | 0x3E).contains(&k) => {
            format!("f{}", (k & 0xFF) - 0x1C + 1)
        }
        k if (SPECIAL | 0x86..=SPECIAL | 0x8F).contains(&k) => {
            format!("{}", (k & 0xFF) - 0x86)
        }
        k => char::from_u32(k)
            .map(|c| c.to_lowercase().to_string())
            .unwrap_or_else(|| format!("key-{k}")),
    }
}

/// Converts a canonical key name (e.g. `"a"`, `"enter"`, `"escape"`) back into its
/// platform keycode for testing and keybinding normalization.
pub fn key_name_to_keycode(name: &str) -> Option<u32> {
    const SPECIAL: u32 = 1 << 22;
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "space" | " " => Some(0x20),
        "escape" | "esc" => Some(SPECIAL | 0x01),
        "tab" => Some(SPECIAL | 0x02),
        "backtab" => Some(SPECIAL | 0x03),
        "backspace" => Some(SPECIAL | 0x04),
        "enter" | "return" => Some(SPECIAL | 0x05),
        "insert" => Some(SPECIAL | 0x07),
        "delete" | "del" => Some(SPECIAL | 0x08),
        "home" => Some(SPECIAL | 0x0D),
        "end" => Some(SPECIAL | 0x0E),
        "left" => Some(SPECIAL | 0x0F),
        "up" => Some(SPECIAL | 0x10),
        "right" => Some(SPECIAL | 0x11),
        "down" => Some(SPECIAL | 0x12),
        "pageup" => Some(SPECIAL | 0x13),
        "pagedown" => Some(SPECIAL | 0x14),
        "menu" | "contextmenu" => Some(SPECIAL | 0x42),
        s if s.starts_with('f') && s.len() >= 2 => {
            let n: u32 = s[1..].parse().ok()?;
            if (1..=35).contains(&n) {
                Some(SPECIAL | (0x1C + n - 1))
            } else {
                None
            }
        }
        s if s.chars().count() == 1 => {
            let c = s.chars().next()?.to_ascii_uppercase();
            Some(c as u32)
        }
        _ => None,
    }
}
