//! Platform layer of [gedk](https://github.com/offlineartisan/gedk): windows, input,
//! text shaping, accessibility, the [`Scene`] IR, and unified renderer traits.
//!
//! Pure-Rust, MIT-licensed platform layer providing direct Wayland, X11, Windows, macOS,
//! FreeBSD, Android, iOS, and headless display management with breakout multi-windowing,
//! OpenGL 3.3 Core / WGL / NSOpenGL / Metal surface context management, HarfRust/Skrifa/ICU4X
//! text shaping and analytic glyph rasterization, per-window inline IME, and native AccessKit
//! accessibility bridges (AT-SPI via `zbus`, UIA, and `NSAccessibility`) with zero C, C++, or
//! Objective-C compilation.
//!
//! Concrete rendering backends live in the separate `gedk-renderer` crate (or any custom
//! third-party implementation of [`render::ImageStore`], [`render::SceneRenderer`], and
//! [`render::WindowRenderer`]).

#[cfg(target_os = "macos")]
mod cgl_offscreen;

pub mod accessibility;
#[cfg(any(target_os = "android", test))]
pub mod android_backend;
pub mod app;
mod bounds_tree;
pub mod error;
#[cfg(any(target_os = "freebsd", all(target_os = "linux", feature = "wayland")))]
#[path = "wayland_backend/keys.rs"]
mod evdev_keys;
#[cfg(target_os = "freebsd")]
mod freebsd_backend;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub mod gl_linux;
mod headless;
pub mod hot_reload;
mod implementation;
#[cfg(any(target_os = "ios", test))]
pub mod ios_backend;
#[cfg(all(
    any(target_os = "linux", target_os = "freebsd"),
    any(feature = "wayland", feature = "x11", feature = "accessibility")
))]
mod linux_desktop;
#[cfg(any(target_os = "macos", test))]
mod macos_backend;
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod metal_layer;
#[cfg(feature = "accessibility")]
mod native_accessibility;
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
pub mod offscreen_context;
mod png_codec;
pub mod render;
#[cfg(feature = "accessibility")]
mod rust_accessibility;
pub mod scene;
pub mod testing;
pub mod text;
pub mod types;
#[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
mod wayland_backend;
#[cfg(target_os = "windows")]
mod windows_backend;
#[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
mod x11_backend;
#[cfg(all(
    any(target_os = "linux", target_os = "freebsd"),
    any(feature = "wayland", feature = "x11", feature = "rust-xkb")
))]
pub mod xkb;

pub use accessibility::{
    AccessibilityFlag, AccessibilityRole, AccessibilityTree, TextEditElements,
};
pub use app::mobile;
pub use app::{EventWaker, PlatformApp, Window};
pub use error::{PlatformError, Result};
pub use hot_reload::{
    HotLibrary, HotModuleAbiError, PLATFORM_BUILD_ID, PLATFORM_RUSTC_VERSION, PLATFORM_SOURCE_HASH,
    allocate_staged_library_paths, runtime_platform_build_id, runtime_platform_source_hash,
    runtime_rustc_version, stage_library, verify_hot_module_abi,
};
pub use mobile::{MobileAppHandler, MobileCallbackHost, MobileTouchTracker};
pub use png_codec::{decode_png_rgba, encode_rgba_png};
pub use render::{
    CompletedGpuFrameStats, FbInfo, FbPixelFormat, FrameRenderStats, ImageStore,
    PendingRegionPixels, PixelOrigin, PlatformLifecycleGuard, RenderBackendKind, RenderMode,
    SceneRenderer, SoftwareRenderStats, WindowRenderer, bgra_premul_to_rgba_straight,
};
pub use scene::{
    AtlasTile, BorderStyle, ContentMask, Corners, DrawOrder, Edges, GlyphFastRun, GlyphSoa,
    GradientColorSpace, GradientStop, ImageId, MonochromeSource, MonochromeSprite, PathCurve,
    PathMesh, PathPaint, PathTile, PathVertex, PolychromeSource, PolychromeSprite, PrimitiveBatch,
    Quad, QuadBackground, QuadFastPayload, QuadFastRun, QuadSoa, Scene, SceneBatchIter, Shadow,
    SpriteId, TransformationMatrix, Underline,
};
pub use testing::{HeadlessWindowState, Testing};
pub use text::{
    CaretInfo, FontId, GlyphBitmap, GlyphFormat, SelectionSpan, ShapedGlyph, ShapedText,
    TextDirection, TextEngine, decompress_font_bytes,
};
pub use types::{
    AccessibilityActionData, AccessibilityActionKind, AccessibilityElementId, AccessibilityMode,
    AccessibilityPreferences, AppLifecycleState, Appearance, Backend, CursorShape, DisplayId,
    DisplayInfo, Event, FileDialogMode, FileDialogOptions, ForeignParent, KeyLocation, Modifiers,
    MouseMode, POINTER_BUTTON_LEFT, POINTER_BUTTON_MIDDLE, POINTER_BUTTON_RIGHT,
    POINTER_BUTTON_XBUTTON1, POINTER_BUTTON_XBUTTON2, PlatformConfig, PlatformEvent,
    PrimaryWindowMode, Rect, SoftKeyboardConfig, SoftKeyboardReturnKey, SoftKeyboardType,
    TouchPhase, WindowConfig, WindowFlags, WindowId, WindowInsets, WindowMetrics, WindowMode,
    WindowResizeEdge, key_name_to_keycode, keycode_to_key_name,
};

#[cfg(feature = "accessibility")]
pub use accesskit;
#[cfg(feature = "accessibility")]
pub use accesskit_consumer;
