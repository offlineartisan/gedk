//! gedk: an accessible, native desktop UI toolkit for Rust.
//!
//! Views are structs that implement [`Render`]. They build element trees with [`div()`] and the
//! [`Styled`] builder methods, which gedk lays out with Taffy (flexbox and grid), paints on
//! the GPU, routes input through, and publishes to the OS accessibility API. The platform layer
//! (windows, events, text shaping, accessibility bridges, the 2D renderer) is re-exported as
//! [`platform`].
//!
//! ```no_run
//! use gedk::prelude::*;
//!
//! struct Hello;
//!
//! impl Render for Hello {
//!     fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
//!         div()
//!             .size_full()
//!             .flex()
//!             .items_center()
//!             .justify_center()
//!             .bg(rgb(0x16181d))
//!             .text_color(white())
//!             .child("Hello, gedk")
//!     }
//! }
//!
//! fn main() -> gedk::platform::Result<()> {
//!     gedk::run(WindowOptions::default(), |cx| cx.app.new_entity(|_| Hello))
//! }
//! ```
//!
//! The developer guide lives in `docs/guide/` in the repository:
//! <https://github.com/offlineartisan/gedk/tree/master/docs/guide>.
//!
#![allow(clippy::type_complexity)]

pub use gedk_platform;
/// The platform layer (windows, events, text shaping, accessibility, scene IR, and renderer traits).
pub use gedk_platform as platform;
#[cfg(any(feature = "renderer-gpu", feature = "renderer-software"))]
pub use gedk_renderer;
/// The unified renderer layer (OpenGL/GLES pull, Metal pull, offscreen FBO, and CPU software).
#[cfg(any(feature = "renderer-gpu", feature = "renderer-software"))]
pub use gedk_renderer as renderer;

pub mod a11y;
pub mod action;
pub mod animation;
pub mod app;
pub mod assets;
#[cfg(feature = "bundled-fonts")]
pub mod bundled_fonts;
pub mod color;
pub mod dispatch;
pub mod element;
pub mod elements;
pub mod entity;
pub mod executor;
pub mod fix_here;
pub mod focus;
pub mod geometry;
pub mod hitbox;
#[cfg(all(
    any(feature = "renderer-gpu", feature = "renderer-software"),
    any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "windows",
        target_os = "macos"
    )
))]
pub mod host;
pub mod keymap;
pub mod layout;
pub(crate) mod logging;
#[cfg(all(
    feature = "renderer-gpu",
    any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "windows",
        target_os = "macos"
    )
))]
pub mod offscreen;
pub mod path;
pub mod platform_services;
pub mod run;
pub mod runner;
pub mod scroll;
#[cfg(feature = "renderer-software")]
pub mod software;
pub mod spring;
pub mod style;
pub mod testing;
pub mod theme;
pub mod window;

pub use gedk_platform::TransformationMatrix;

pub use a11y::AccessibilityNodeSpec;
pub use action::Action;
pub use animation::{
    Animation, AnimationElement, AnimationExt, ChainedAnimationElement, EasingFn, bounce,
    ease_in_out, ease_in_out_cubic, ease_out_quint, linear, pulsating_between, quadratic,
};
pub use app::{App, AppContext, AsyncApp, ChildWindowOptions, Context, PopupOptions, WindowToken};
pub use assets::{AssetSource, EmptyAssetSource, MemoryAssetSource};
#[cfg(feature = "bundled-fonts")]
pub use bundled_fonts::BundledFontIds;
pub use color::{Hsla, Rgba, black, hsla, opaque_grey, rgb, rgba, transparent_black, white};
pub use dispatch::{
    ActiveDrag, ClickEvent, DispatchNodeId, DispatchPhase, DropFilesEvent, ImePreeditEvent,
    KeyDownEvent, KeyUpEvent, MagnifyGestureEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ScrollDelta, ScrollWheelEvent, TextInputEvent, TouchEvent, TouchPhase,
};
pub use element::{
    AnyElement, Component, Element, ElementId, Empty, GlobalElementId, IntoElement, Render,
    RenderOnce,
};
pub use elements::{
    ActivityIndicator, ActivityPattern, Shimmer, activity_indicator, skeleton,
    AnchorCorner, Anchored, Button, ButtonVariant, Canvas, CanvasWithPrepaint, Checkbox,
    ContextMenuElement, ContextMenuExt, Deferred, Dialog, Div, IconElement, ImageElement,
    ImageSource, Menu, MenuButton, MenuItem, MenuItemKind, ProgressIndicator, Radio, RadioGroup,
    Select, SelectOption, Slider, Svg, Switch, Tabs, TextArea, TextColorSpan, TextElement,
    TextHighlight, TextInput, TextInputState, TooltipElement, TooltipExt, TooltipPlacement,
    ImpulseResponse, ImpulseResponseView, impulse_response,
    UniformList, Wavetable, WavetableCase, WavetableStyle, WavetableTrace, WavetableView, anchored,
    button, canvas, canvas_with_prepaint, checkbox, deferred, dialog, div, icon, img, menu,
    menu_button, progress_indicator, radio, radio_group, select, slider, svg, switch, tabs,
    text_area, text_input, uniform_list, wavetable,
};
pub use entity::{AnyEntity, Entity, EntityId, EventEmitter, Global, Subscription, WeakEntity};
pub use executor::{BackgroundExecutor, ForegroundExecutor, Task, block_on};
pub use fix_here::{
    AgentActivityItem, AgentActivityPage, AgentBackgroundTask, AgentCapabilities, AgentConnection,
    AgentModelOffer, AgentModelOption, AgentModelSelection, AgentPendingRequest, AgentQuestion,
    AgentQuestionOption, AgentQueuedMessage, AgentSendMode, AgentSendOptions, AgentStartRequest,
    AgentStartResponse, AgentThreadAction, AgentThreadSnapshot, AgentThreadSummary, AgentTransport,
    AgentWorktreeRequest, BuildErrorOrigin, CargoBuildSpec, CargoFixHereReloader, FileStamp,
    FixHereApplyPlan, FixHereApplyResult, FixHereConfig, FixHereController, FixHereExt,
    FixHereHost, FixHereMessage, FixHereMessageRole, FixHerePatchPreview, FixHereReloadContext,
    FixHereReloadPrepared, FixHereReloadSessionState, FixHereReloadState, FixHereReloader,
    FixHereScope, FixHereTab, FixHereTarget, FixHereThreadDetails, FixHereThreadState,
    GEDK_CONFIG_FILENAME, GEDK_DOT_CONFIG_FILENAME, GEDK_PATCH_CRATES, GedkPatchOverride,
    GedkProjectConfig, GedkSnapshot, HotLibrary, HotModuleAbiError, HotModuleAbiHeader,
    PLATFORM_BUILD_ID, PLATFORM_RUSTC_VERSION, PLATFORM_SOURCE_HASH, ParsedBuildDiagnostics,
    T3CodeTransport, WorkspaceBaseline, allocate_staged_library_paths, capture_workspace_baseline,
    collect_changed_files, collect_changed_files_since_baseline, compute_change_fingerprint,
    default_gedk_source_dir, default_hot_target_dir, default_snapshot_cache_dir,
    default_t3_binary_path, detect_patch_crates_io_support, extract_cargo_error_summary,
    hash_platform_source_dir, parse_cargo_json_diagnostics, prune_old_snapshots,
    runtime_platform_build_id, runtime_platform_source_hash, runtime_rustc_version, stage_library,
    verify_hot_module_abi,
};

/// Builds a `const`-compatible [`HotModuleAbiHeader`] embedding the caller's compile-time
/// `gedk-platform` build ID and `rustc` version alongside `abi_version`.
///
/// Embed the returned header inside a hot-reloadable module's `#[repr(C)]` API table and call
/// [`HotModuleAbiHeader::verify`] in the host process before invoking any Rust-ABI entrypoints
/// across the dynamic library boundary.
///
/// ```no_run
/// use gedk::{HotModuleAbiHeader, hot_module_abi_header};
///
/// #[repr(C)]
/// pub struct MyUiModuleApi {
///     pub header: HotModuleAbiHeader,
/// }
///
/// #[unsafe(no_mangle)]
/// pub extern "C" fn my_ui_module_api() -> MyUiModuleApi {
///     MyUiModuleApi {
///         header: hot_module_abi_header!(1),
///     }
/// }
/// ```
#[macro_export]
macro_rules! hot_module_abi_header {
    ($abi_version:expr) => {
        $crate::HotModuleAbiHeader::new(
            $abi_version,
            $crate::PLATFORM_RUSTC_VERSION,
            $crate::PLATFORM_BUILD_ID,
        )
    };
}
pub use focus::{FocusHandle, FocusHierarchy, FocusId};
pub use geometry::{
    Bounds, Corners, Edges, Length, Pixels, Point, Size, point, px, relative, rems, size,
};
pub use hitbox::{HitTest, HitTestEntry, Hitbox, HitboxBehavior, HitboxId};
pub use keymap::{KeyBinding, KeyContext, KeyContextPredicate, KeyMatchResult, Keymap, Keystroke};
pub use layout::{LayoutId, TaffyLayoutEngine};
pub use path::{
    FillOptions, FillRule, LineCap, LineJoin, Path, PathBuilder, PathStyle, PathTransform,
    StrokeOptions,
};
pub use platform_services::{
    FileDialogResult, LivePlatformHost, MemoryPlatformHost, PlatformServiceHost, PlatformServices,
};
#[cfg(feature = "renderer-gpu")]
pub use run::{RunContext, run};
pub use run::{CustomRunContext, WindowOptions, run_with_renderer};
pub use runner::{SceneFrameStats, SceneRunner};
pub use scroll::ScrollHandle;
pub use spring::{Spring, SpringPhysics};
pub use style::{
    AlignContent, AlignItems, Background, BorderStyle, BoxShadow, ColorSpace, Display,
    FlexDirection, FlexWrap, Font, FontFeatures, FontWeight, JustifyContent, LinearColorStop,
    Overflow, PaintQuad, ParentElement, Position, SharedString, Style, StyleRefinement, Styled,
    UnderlineStyle, WhiteSpace, fill, linear_color_stop, linear_gradient, outline, quad,
};
pub use theme::{Theme, ThemeFamily};
pub use window::{ImeState, TextStyle, Window};

/// Convenient prelude importing the core types, builders, and traits.
pub mod prelude {
    pub use crate::{
        ActivityIndicator, ActivityPattern, Shimmer, activity_indicator, skeleton,
        Action, AnchorCorner, Anchored, Animation, AnimationExt, App, AppContext, AssetSource,
        AsyncApp, Background, BackgroundExecutor, BorderStyle, Bounds, BoxShadow, Button,
        ButtonVariant, Canvas, CanvasWithPrepaint, Checkbox, ClickEvent, ColorSpace, Component,
        Context, ContextMenuElement, ContextMenuExt, Deferred, Dialog, Div, DropFilesEvent,
        Element, ElementId, Entity, EventEmitter, FileDialogResult, FillOptions, FillRule,
        FixHereApplyPlan, FixHereApplyResult, FixHereConfig, FixHereController, FixHereExt,
        FixHereHost, FixHereMessage, FixHereMessageRole, FixHerePatchPreview, FixHereReloadContext,
        FixHereReloadPrepared, FixHereReloadState, FixHereReloader, FixHereScope, FixHereTarget,
        FixHereThreadState, FocusHandle, Font, FontFeatures,
        FontWeight, ForegroundExecutor, Global, HitboxBehavior, Hsla, ImageSource, ImePreeditEvent,
        IntoElement, KeyBinding, KeyContext, KeyDownEvent, KeyUpEvent, Keystroke, Length, LineCap,
        LineJoin, LinearColorStop, MagnifyGestureEvent, Menu, MenuButton, MenuItem, MenuItemKind,
        MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, ParentElement, Path,
        PathBuilder, PathStyle, PathTransform, Pixels, PlatformServices, Point, ProgressIndicator,
        Radio, RadioGroup, Render, RenderOnce, Rgba, ScrollHandle, ScrollWheelEvent, Select,
        SelectOption, SharedString, Size, Slider, Spring, SpringPhysics, StrokeOptions, Styled,
        Subscription, Svg, Switch, T3CodeTransport, Tabs, Task, TextArea, TextColorSpan,
        TextElement, TextHighlight, TextInput, TextInputEvent, TextInputState, Theme, ThemeFamily,
        TooltipElement, TooltipExt, TooltipPlacement, TouchEvent, TouchPhase, TransformationMatrix,
        ImpulseResponse, ImpulseResponseView, impulse_response,
        UniformList, Wavetable, WavetableStyle, WavetableView, WeakEntity, WhiteSpace, Window, actions, anchored, black, bounce, button,
        canvas, canvas_with_prepaint, checkbox, deferred, dialog, div, ease_in_out,
        ease_in_out_cubic, ease_out_quint, fill, hsla, icon, img, linear, linear_color_stop,
        linear_gradient, menu, menu_button, outline, point, progress_indicator, pulsating_between,
        px, quad, quadratic, radio, radio_group, relative, rems, rgb, rgba, select, size, slider,
        svg, switch, tabs, text_area, text_input, transparent_black, uniform_list, wavetable,
        white,
    };
    #[cfg(feature = "renderer-gpu")]
    pub use crate::RunContext;
    pub use crate::{
        ChildWindowOptions, CustomRunContext, PopupOptions, SceneFrameStats, SceneRunner,
        WindowOptions, WindowToken,
    };
    pub use gedk_platform::AccessibilityRole;
    pub use gedk_platform::WindowInsets;
}
