//! Testing utilities, font discovery helpers, and grouped test hooks.

use std::env;
use std::ffi::OsString;
use std::io;
use std::marker::PhantomData;
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "macos"))]
use std::path::Path;
use std::path::PathBuf;

use crate::error::Result;
use crate::types::{ForeignParent, Rect, WindowId};

/// Internal implementation identity. All subsystems are pure Rust.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Implementation {
    Cpp,
    Rust,
}

/// Implementations of the live subsystems, including the resolved display backend.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeamImplementations {
    pub text: Implementation,
    pub display: (crate::Backend, Implementation),
    pub accessibility: Option<Implementation>,
}

/// Plan the current defaults without initializing process-global servers.
/// `backend` must be a concrete protocol; live identity reports any actual fallback.
#[doc(hidden)]
pub fn default_seam_implementations(
    backend: crate::Backend,
    accessibility_enabled: bool,
) -> SeamImplementations {
    SeamImplementations {
        text: Implementation::Rust,
        display: (backend, Implementation::Rust),
        accessibility: (cfg!(feature = "accessibility") && accessibility_enabled)
            .then_some(Implementation::Rust),
    }
}

/// Window flag bit indicating non-resizable state for headless inspection assertions.
pub const WINDOW_FLAG_RESIZE_DISABLED_BIT: u32 = 1;
/// Window flag bit indicating borderless state for headless inspection assertions.
pub const WINDOW_FLAG_BORDERLESS_BIT: u32 = 2;
/// Window flag bit indicating always-on-top state for headless inspection assertions.
pub const WINDOW_FLAG_ALWAYS_ON_TOP_BIT: u32 = 4;
/// Window flag bit indicating transparent framebuffer for headless inspection assertions.
pub const WINDOW_FLAG_TRANSPARENT_BIT: u32 = 8;
/// Window flag bit indicating no-focus state for headless inspection assertions.
pub const WINDOW_FLAG_NO_FOCUS_BIT: u32 = 16;
/// Window flag bit indicating focus-capturing popup state for headless inspection assertions.
pub const WINDOW_FLAG_POPUP_BIT: u32 = 32;
/// Window flag bit indicating popup window-manager hint for headless inspection assertions.
pub const WINDOW_FLAG_POPUP_WM_HINT_BIT: u32 = 1024;

/// Observable state recorded for a live window by the headless window backend.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadlessWindowState {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub ds_flags: u32,
    pub parent: Option<WindowId>,
    pub foreign_parent: Option<ForeignParent>,
    pub anchor: Option<Rect>,
    pub focused: bool,
    pub ime_active: bool,
    pub ime_rect: (i32, i32, i32, i32),
    pub vsync_enabled: bool,
}

/// Observable Wayland decoration state reported for a live window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaylandDecorationState {
    pub ever_ready: bool,
    pub ready: bool,
    pub has_xdg_toplevel: bool,
    pub has_libdecor_frame: bool,
    pub pending_libdecor_fallback: bool,
    pub libdecor_context_loaded: bool,
}

/// Grouped handle for offline and backend-specific test hooks on a live [`crate::PlatformApp`].
///
/// Obtain via [`crate::PlatformApp::testing`]. Stateless test hooks that do not require a
/// `PlatformApp` (such as [`Testing::x11_xim_classify_sequence`]) are available as associated
/// functions on `Testing`.
pub struct Testing<'a> {
    app: &'a crate::PlatformApp,
    implementations: SeamImplementations,
    text_engine: crate::TextEngine,
    _marker: PhantomData<&'a mut crate::PlatformApp>,
}

impl<'a> Testing<'a> {
    pub(crate) fn new(
        app: &'a crate::PlatformApp,
        backend: crate::Backend,
        a11y: bool,
        text_engine: crate::TextEngine,
    ) -> Self {
        Self {
            app,
            text_engine,
            implementations: SeamImplementations {
                text: Implementation::Rust,
                display: (backend, Implementation::Rust),
                accessibility: (cfg!(feature = "accessibility") && a11y)
                    .then_some(Implementation::Rust),
            },
            _marker: PhantomData,
        }
    }

    /// Reports the implementations owned by the successfully constructed app.
    #[doc(hidden)]
    pub fn seam_implementations(&self) -> SeamImplementations {
        self.implementations
    }

    /// Disables hinting on the text engine to isolate outline coverage from the hinter.
    #[doc(hidden)]
    pub fn font_hinting_none(&mut self, font: crate::FontId) -> Result<()> {
        self.text_engine.test_hinting_none(font)
    }

    /// Overrides the DPI scale factor on headless windows to test scale-only events
    /// and HiDPI accessibility scaling without a physical HiDPI monitor.
    pub fn set_headless_scale_factor(&mut self, id: WindowId, scale: f32) -> Result<()> {
        let Some(headless) = &self.app.headless else {
            return Err(crate::PlatformError::InvalidArgument(
                "headless hook requires Headless".into(),
            ));
        };
        if !scale.is_finite() || scale <= 0. {
            return Err(crate::PlatformError::InvalidArgument(
                "scale must be finite and positive".into(),
            ));
        }
        headless.borrow_mut().window_mut(id)?.state.scale = scale;
        Ok(())
    }

    /// Returns the observable state recorded for `id` on `Backend::Headless`.
    /// Returns `Err(PlatformError::InvalidArgument(_))` on native backends.
    pub fn headless_window_state(&self, id: WindowId) -> Result<HeadlessWindowState> {
        let Some(headless) = &self.app.headless else {
            return Err(crate::PlatformError::InvalidArgument(
                "headless hook requires Headless".into(),
            ));
        };
        Ok(headless.borrow().window(id)?.state.clone())
    }

    /// Simulates an external host abruptly destroying the foreign parent of `window_id` on
    /// `Backend::Headless`, verifying `Event::WindowDestroyed`, `InvalidWindow` on subsequent
    /// operations, and idempotent `destroy_window(window_id)` without a display server.
    pub fn simulate_foreign_parent_destroyed(&mut self, window_id: WindowId) -> Result<()> {
        let Some(headless) = &self.app.headless else {
            return Err(crate::PlatformError::InvalidArgument(
                "headless hook requires Headless".into(),
            ));
        };
        headless.borrow_mut().destroy(window_id, true)?;
        self.app.cleanup_window_state(window_id);
        Ok(())
    }

    /// Simulates Unix adapter deactivation on `window_id`.
    pub fn simulate_accessibility_deactivation(&mut self, window_id: WindowId) -> Result<()> {
        self.app.validate_a11y(window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app.a11y_window(window_id)?.activate(false);
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            Err(crate::PlatformError::AccessibilityUnavailable)
        }
    }

    /// Simulates Unix adapter activation on `window_id`.
    pub fn simulate_accessibility_activation(&mut self, window_id: WindowId) -> Result<()> {
        self.app.validate_a11y(window_id, false)?;
        #[cfg(feature = "accessibility")]
        {
            self.app.a11y_window(window_id)?.activate(true);
            self.app.waker()?.wake();
            Ok(())
        }
        #[cfg(not(feature = "accessibility"))]
        {
            Err(crate::PlatformError::AccessibilityUnavailable)
        }
    }

    /// Takes the pending simulated adapter update. Activation yields a full tree,
    /// subsequent mutations yield incremental updates, and clean reads yield `None`.
    #[cfg(feature = "accessibility")]
    pub fn take_simulated_adapter_update(
        &mut self,
        window_id: WindowId,
    ) -> Result<Option<accesskit::TreeUpdate>> {
        Ok(self.app.a11y_window(window_id)?.adapter_update())
    }

    /// Feeds an owned action request through the accessibility bridge's UI-thread queue.
    #[cfg(feature = "accessibility")]
    pub fn inject_accessibility_action_request(
        &mut self,
        window_id: WindowId,
        request: accesskit::ActionRequest,
        simulate_closed: bool,
    ) -> Result<()> {
        self.app
            .a11y_window(window_id)?
            .inject(window_id, request, simulate_closed);
        if !simulate_closed {
            self.app.waker()?.wake();
        }
        Ok(())
    }

    /// Injects a key event stamped with `source_window_id` through Wayland's popup dispatch
    /// path to verify post-routing destination window stamping.
    pub fn wayland_dispatch_key_to_popup(
        &mut self,
        source_window_id: WindowId,
        keycode: u32,
        unicode: char,
    ) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.app.wayland {
            return wayland.test_dispatch_key_to_popup(source_window_id, keycode, unicode);
        }
        #[cfg(not(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland")))]
        let _ = (keycode, unicode);
        self.app.window_metrics(source_window_id)?;
        Err(crate::PlatformError::InvalidArgument(
            "Wayland hook requires Wayland".into(),
        ))
    }

    /// Reports whether any live Wayland window currently has frame-callback VSync emulation
    /// (`emulate_vsync`) enabled.
    pub fn wayland_emulate_vsync_active(&self) -> Result<bool> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.app.wayland {
            return Ok(wayland.test_emulate_vsync_active());
        }
        Err(crate::PlatformError::InvalidArgument(
            "Wayland hook requires Wayland".into(),
        ))
    }

    /// Reports whether the live Wayland backend is currently presenting via zero-copy DMA-BUF
    /// (either direct `Flags::YInvert` or GPU-flipped top-down `Flags::empty()`).
    pub fn wayland_dmabuf_active(&self) -> Result<bool> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.app.wayland {
            return Ok(wayland.test_dmabuf_active());
        }
        Err(crate::PlatformError::InvalidArgument(
            "Wayland hook requires Wayland".into(),
        ))
    }

    /// Overrides a Wayland window's `suspended` flag to test suspended-surface frame-wait
    /// skipping deterministically.
    pub fn wayland_set_window_suspended(
        &mut self,
        window_id: WindowId,
        suspended: bool,
    ) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.app.wayland {
            return wayland.test_set_window_suspended(window_id, suspended);
        }
        #[cfg(not(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland")))]
        let _ = suspended;
        self.app.window_metrics(window_id)?;
        Err(crate::PlatformError::InvalidArgument(
            "Wayland hook requires Wayland".into(),
        ))
    }

    /// Reads a Wayland window's highest completed `wl_surface_frame` callback generation.
    pub fn wayland_completed_frame_gen(&self, window_id: WindowId) -> Result<u64> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.app.wayland {
            return wayland.test_completed_frame_gen(window_id);
        }
        self.app.window_metrics(window_id)?;
        Err(crate::PlatformError::InvalidArgument(
            "Wayland hook requires Wayland".into(),
        ))
    }

    /// Arms a Wayland window's pending frame wait for `target_gen`.
    pub fn wayland_arm_frame_wait(&mut self, window_id: WindowId, target_gen: u64) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.app.wayland {
            return wayland.test_arm_frame_wait(window_id, target_gen);
        }
        #[cfg(not(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland")))]
        let _ = target_gen;
        self.app.window_metrics(window_id)?;
        Err(crate::PlatformError::InvalidArgument(
            "Wayland hook requires Wayland".into(),
        ))
    }

    /// Delivers a simulated `wl_surface_frame` callback completion for `frame_gen` on `window_id`.
    pub fn wayland_deliver_frame_gen(&mut self, window_id: WindowId, frame_gen: u64) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.app.wayland {
            return wayland.test_deliver_frame_gen(window_id, frame_gen);
        }
        #[cfg(not(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland")))]
        let _ = frame_gen;
        self.app.window_metrics(window_id)?;
        Err(crate::PlatformError::InvalidArgument(
            "Wayland hook requires Wayland".into(),
        ))
    }

    /// Reports whether `window_id` still has an unsatisfied pending frame wait.
    pub fn wayland_is_frame_wait_pending(&self, window_id: WindowId) -> Result<bool> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.app.wayland {
            return wayland.test_is_frame_wait_pending(window_id);
        }
        self.app.window_metrics(window_id)?;
        Err(crate::PlatformError::InvalidArgument(
            "Wayland hook requires Wayland".into(),
        ))
    }

    /// Inspects Wayland decoration state for `window_id` and optionally injects a simulated
    /// late mid-session `ZXDG_TOPLEVEL_DECORATION_V1_MODE_CLIENT_SIDE` configure event.
    pub fn wayland_decoration_state(
        &mut self,
        window_id: WindowId,
        inject_late_csd: bool,
    ) -> Result<WaylandDecorationState> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.app.wayland {
            return wayland.test_decoration_state(window_id, inject_late_csd);
        }
        #[cfg(not(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland")))]
        let _ = inject_late_csd;
        self.app.window_metrics(window_id)?;
        Err(crate::PlatformError::InvalidArgument(
            "Wayland hook requires Wayland".into(),
        ))
    }

    /// Exercises Wayland's `wl_data_device` enter/motion/drop path while setting pointer position
    /// to a distinct `pointer_pos` so stale pointer coordinates are distinguished from drop
    /// coordinates.
    pub fn wayland_simulate_dnd_drop(
        &mut self,
        window_id: WindowId,
        pointer_pos: (f32, f32),
        enter_pos: (f32, f32),
        motion_pos: Option<(f32, f32)>,
        paths: &[&str],
    ) -> Result<()> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
        if let Some(wayland) = &self.app.wayland {
            return wayland.test_simulate_dnd_drop(
                window_id,
                pointer_pos,
                enter_pos,
                motion_pos,
                paths,
            );
        }
        #[cfg(not(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland")))]
        let _ = (pointer_pos, enter_pos, motion_pos, paths);
        self.app.window_metrics(window_id)?;
        Err(crate::PlatformError::InvalidArgument(
            "Wayland hook requires Wayland".into(),
        ))
    }

    /// Sets the simulated light/dark appearance on `Backend::Headless` and triggers
    /// `Event::AppearanceChanged`.
    pub fn headless_set_appearance(&mut self, appearance: crate::types::Appearance) -> Result<()> {
        let Some(headless) = &self.app.headless else {
            return Err(crate::PlatformError::InvalidArgument(
                "headless hook requires Headless".into(),
            ));
        };
        let mut h = headless.borrow_mut();
        h.appearance = appearance;
        h.extended = true;
        h.events
            .push(crate::PlatformEvent::AppearanceChanged { appearance });
        Ok(())
    }

    /// Configures the simulated response returned by `PlatformApp::show_file_dialog` on
    /// `Backend::Headless`.
    pub fn headless_set_file_dialog_response(
        &mut self,
        confirmed: bool,
        paths: &[&str],
    ) -> Result<()> {
        let Some(headless) = &self.app.headless else {
            return Err(crate::PlatformError::InvalidArgument(
                "headless hook requires Headless".into(),
            ));
        };
        headless.borrow_mut().dialog = (
            confirmed,
            paths.iter().map(std::path::PathBuf::from).collect(),
        );
        Ok(())
    }

    /// Injects a `FilesDropped` event on `Backend::Headless`.
    pub fn headless_inject_drop_files(
        &mut self,
        window_id: WindowId,
        paths: &[&str],
    ) -> Result<()> {
        self.headless_inject_drop_files_at(window_id, paths, None)
    }

    /// Injects a synthetic file-drop event with optional window-relative coordinates on
    /// `Backend::Headless`.
    pub fn headless_inject_drop_files_at<P: AsRef<std::path::Path>>(
        &mut self,
        window_id: WindowId,
        paths: &[P],
        position: Option<(f32, f32)>,
    ) -> Result<()> {
        let Some(headless) = &self.app.headless else {
            return Err(crate::PlatformError::InvalidArgument(
                "headless hook requires Headless".into(),
            ));
        };
        let mut h = headless.borrow_mut();
        h.window(window_id)?;
        h.extended = true;
        let normalized_paths: Vec<PathBuf> = paths
            .iter()
            .filter_map(|p| {
                let s = p.as_ref().to_string_lossy();
                (!s.is_empty()).then(|| PathBuf::from(s.into_owned()))
            })
            .collect();
        h.events.push(crate::PlatformEvent::FilesDropped {
            window_id,
            paths: normalized_paths,
            position,
        });
        Ok(())
    }

    /// Returns the last URI passed to `PlatformApp::open_url` on `Backend::Headless`.
    pub fn headless_last_opened_url(&self) -> Result<String> {
        let Some(headless) = &self.app.headless else {
            return Err(crate::PlatformError::InvalidArgument(
                "headless hook requires Headless".into(),
            ));
        };
        Ok(headless.borrow().last_url.clone())
    }

    /// Sets simulated OS accessibility preferences on `Backend::Headless`.
    pub fn headless_set_accessibility_preferences(
        &mut self,
        prefs: crate::types::AccessibilityPreferences,
    ) -> Result<()> {
        let Some(headless) = &self.app.headless else {
            return Err(crate::PlatformError::InvalidArgument(
                "headless hook requires Headless".into(),
            ));
        };
        headless.borrow_mut().preferences = prefs;
        Ok(())
    }

    /// Returns the configured application identifier on `Backend::Headless`.
    pub fn headless_project_app_id(&self) -> Result<String> {
        let Some(headless) = &self.app.headless else {
            return Err(crate::PlatformError::InvalidArgument(
                "headless hook requires Headless".into(),
            ));
        };
        Ok(headless.borrow().app_id.clone())
    }

    /// Injects a synthetic [`crate::PlatformEvent`] into the `Backend::Headless` event queue for
    /// deterministic end-to-end UI testing.
    pub fn headless_inject_platform_event(
        &mut self,
        event: &crate::types::PlatformEvent,
    ) -> Result<()> {
        let Some(headless) = &self.app.headless else {
            return Err(crate::PlatformError::InvalidArgument(
                "headless hook requires Headless".into(),
            ));
        };
        let normalized = match event {
            crate::types::PlatformEvent::PointerMoved { .. }
            | crate::types::PlatformEvent::PointerButton { .. }
            | crate::types::PlatformEvent::PointerScroll { .. }
            | crate::types::PlatformEvent::PointerScrollPrecise { .. }
            | crate::types::PlatformEvent::PointerEntered { .. }
            | crate::types::PlatformEvent::PointerExited { .. }
            | crate::types::PlatformEvent::Key { .. }
            | crate::types::PlatformEvent::TextInput { .. }
            | crate::types::PlatformEvent::ImePreedit { .. }
            | crate::types::PlatformEvent::ImeCommit { .. }
            | crate::types::PlatformEvent::Touch { .. }
            | crate::types::PlatformEvent::TouchDrag { .. }
            | crate::types::PlatformEvent::MagnifyGesture { .. } => event.clone(),
            crate::types::PlatformEvent::FilesDropped {
                window_id,
                paths,
                position,
            } => crate::types::PlatformEvent::FilesDropped {
                window_id: *window_id,
                paths: paths
                    .iter()
                    .filter(|p| !p.as_os_str().is_empty())
                    .cloned()
                    .collect(),
                position: *position,
            },
            _ => {
                return Err(crate::error::PlatformError::InvalidArgument(
                    "unsupported event variant for headless_inject_platform_event".to_string(),
                ));
            }
        };
        let mut h = headless.borrow_mut();
        h.extended = true;
        h.events.push(normalized);
        Ok(())
    }

    /// Convenience wrapper injecting a legacy [`crate::Event`] into the `Backend::Headless` queue.
    pub fn headless_inject_event(&mut self, event: &crate::types::Event) -> Result<()> {
        self.headless_inject_platform_event(&crate::types::PlatformEvent::from(event.clone()))
    }
}

fn clamp_ime_range(start: i32, end: i32, text_len: i32) -> (i32, i32) {
    let len = text_len.max(0);
    let s = start.clamp(0, len);
    let e = end.clamp(0, len).max(s);
    (s, e)
}

fn char_index_from_utf16_offset(text: &str, utf16_offset: i32) -> i32 {
    if utf16_offset <= 0 {
        return 0;
    }
    let target = i64::from(utf16_offset);
    let mut units = 0i64;
    let mut chars = 0i32;
    for ch in text.chars() {
        units += i64::from(ch.len_utf16() as u32);
        if units > target {
            return chars;
        }
        chars += 1;
    }
    chars
}

impl Testing<'static> {
    /// Exercises X11's positive XIM commit classification state machine without requiring a
    /// live [`crate::PlatformApp`].
    pub fn x11_xim_classify_sequence(
        preedit_start: bool,
        preedit_done: bool,
        keycode: u32,
        lookup_status: i32,
    ) -> Result<bool> {
        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        {
            Ok(crate::x11_backend::xim::classify_sequence(
                preedit_start,
                preedit_done,
                keycode,
                lookup_status,
            ))
        }
        #[cfg(not(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11")))]
        {
            const X_LOOKUP_CHARS: i32 = 2;
            let mut composition_active = false;
            if preedit_start {
                composition_active = true;
            }
            if preedit_done {
                composition_active = false;
            }
            Ok(keycode == 0 || (lookup_status == X_LOOKUP_CHARS && composition_active))
        }
    }

    /// Normalizes Wayland's `(start, length)` preedit selection into the clamped `[start, end)`
    /// character range that [`crate::PlatformEvent::ImePreedit`] carries.
    pub fn ime_range_from_start_length(
        start: i32,
        length: i32,
        text_len: i32,
    ) -> Result<(i32, i32)> {
        let end = i64::from(start) + i64::from(length.max(0));
        let end32 = end.min(i64::from(i32::MAX)) as i32;
        Ok(clamp_ime_range(start, end32, text_len))
    }

    /// Normalizes macOS's `[start, end)` UTF-16 code-unit preedit range over `text` into the
    /// clamped `[start, end)` character range that [`crate::PlatformEvent::ImePreedit`] carries.
    pub fn ime_range_from_utf16(
        text: &str,
        utf16_start: i32,
        utf16_end: i32,
    ) -> Result<(i32, i32)> {
        let text_len = text.chars().count().min(i32::MAX as usize) as i32;
        Ok(clamp_ime_range(
            char_index_from_utf16_offset(text, utf16_start),
            char_index_from_utf16_offset(text, utf16_end),
            text_len,
        ))
    }
}

/// Standard Linux system directories searched for Noto fonts across Arch and Debian/Ubuntu hosts.
pub const DEFAULT_NOTO_FONT_DIRS: &[&str] = &[
    "/usr/share/fonts/noto",
    "/usr/share/fonts/truetype/noto",
    "/usr/share/fonts/opentype/noto",
];

/// Script font families used by integration tests and the demo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotoFont {
    Latin,
    Arabic,
    Hebrew,
}

impl NotoFont {
    /// Environment variable override for this font.
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Latin => "GEDK_LATIN_FONT",
            Self::Arabic => "GEDK_ARABIC_FONT",
            Self::Hebrew => "GEDK_HEBREW_FONT",
        }
    }

    /// Standard Noto font filename searched under system font directories.
    pub const fn filename(self) -> &'static str {
        match self {
            Self::Latin => "NotoSans-Regular.ttf",
            Self::Arabic => "NotoSansArabic-Regular.ttf",
            Self::Hebrew => "NotoSansHebrew-Regular.ttf",
        }
    }
}

fn candidate_font_paths(font: NotoFont) -> Vec<PathBuf> {
    let noto_file = font.filename();

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        let mut paths: Vec<PathBuf> = DEFAULT_NOTO_FONT_DIRS
            .iter()
            .map(|dir| Path::new(dir).join(noto_file))
            .collect();
        paths.push(PathBuf::from("/usr/local/share/fonts").join(noto_file));
        paths.push(PathBuf::from("/usr/local/share/fonts/noto").join(noto_file));
        if font == NotoFont::Latin {
            paths.extend(
                [
                    "/usr/share/fonts/TTF/DejaVuSans.ttf",
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                    "/usr/local/share/fonts/dejavu/DejaVuSans.ttf",
                    "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
                    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                    "/usr/local/share/fonts/Liberation/LiberationSans-Regular.ttf",
                ]
                .into_iter()
                .map(PathBuf::from),
            );
        }
        paths
    }

    #[cfg(target_os = "macos")]
    {
        let mut paths = Vec::new();
        if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            paths.push(
                PathBuf::from(home)
                    .join("Library")
                    .join("Fonts")
                    .join(noto_file),
            );
        }
        for dir in [
            "/Library/Fonts",
            "/System/Library/Fonts/Supplemental",
            "/opt/homebrew/share/fonts",
            "/usr/local/share/fonts",
        ] {
            paths.push(Path::new(dir).join(noto_file));
        }
        let system_fallbacks: &[&str] = match font {
            NotoFont::Latin => &[
                "/System/Library/Fonts/Supplemental/Arial.ttf",
                "/System/Library/Fonts/Helvetica.ttc",
                "/System/Library/Fonts/SFNS.ttf",
            ],
            NotoFont::Arabic => &[
                "/System/Library/Fonts/Supplemental/Arial.ttf",
                "/System/Library/Fonts/Supplemental/GeezaPro.ttc",
                "/System/Library/Fonts/GeezaPro.ttc",
                "/System/Library/Fonts/Supplemental/Damascus.ttc",
            ],
            NotoFont::Hebrew => &[
                "/System/Library/Fonts/Supplemental/Arial.ttf",
                "/System/Library/Fonts/Supplemental/ArialHB.ttc",
                "/System/Library/Fonts/ArialHB.ttc",
                "/System/Library/Fonts/NewPeninimMT.ttc",
            ],
        };
        paths.extend(system_fallbacks.iter().map(PathBuf::from));
        paths
    }

    #[cfg(target_os = "windows")]
    {
        let mut paths = Vec::new();
        if let Some(local_app_data) = env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            paths.push(
                PathBuf::from(local_app_data)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Fonts")
                    .join(noto_file),
            );
        }
        let win_fonts = env::var_os("WINDIR")
            .filter(|v| !v.is_empty())
            .map(|w| PathBuf::from(w).join("Fonts"))
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\Fonts"));
        paths.push(win_fonts.join(noto_file));

        let system_fallbacks: &[&str] = match font {
            NotoFont::Latin => &["segoeui.ttf", "arial.ttf", "calibri.ttf"],
            NotoFont::Arabic => &["segoeui.ttf", "arial.ttf", "tahoma.ttf"],
            NotoFont::Hebrew => &["segoeui.ttf", "arial.ttf", "tahoma.ttf"],
        };
        for file in system_fallbacks {
            paths.push(win_fonts.join(file));
        }
        paths
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "macos",
        target_os = "windows"
    )))]
    {
        let _ = noto_file;
        Vec::new()
    }
}

fn find_font_in_candidates(
    font: NotoFont,
    override_value: Option<OsString>,
    candidates: &[PathBuf],
) -> Result<Option<PathBuf>> {
    if let Some(raw) = override_value {
        let path = PathBuf::from(&raw);
        if !raw.is_empty() && path.is_file() {
            return Ok(Some(path));
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "font override {}={} does not point to an existing file",
                font.env_var(),
                path.display()
            ),
        )
        .into());
    }

    for candidate in candidates {
        if candidate.is_file() {
            return Ok(Some(candidate.clone()));
        }
    }

    Ok(None)
}

fn require_font_in_candidates(
    font: NotoFont,
    override_value: Option<OsString>,
    candidates: &[PathBuf],
) -> Result<PathBuf> {
    if let Some(path) = find_font_in_candidates(font, override_value, candidates)? {
        return Ok(path);
    }

    let searched = candidates
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!(
            "required font {} was not found in [{}]; set {} to override",
            font.filename(),
            searched,
            font.env_var()
        ),
    )
    .into())
}

/// Locate a Noto / system script font, returning `Ok(None)` when absent on the system and no
/// override was set.
///
/// If the corresponding environment variable override is set and does not point to an existing
/// file, this returns `Err` rather than falling back to system directories.
pub fn find_noto_font(font: NotoFont) -> Result<Option<PathBuf>> {
    let candidates = candidate_font_paths(font);
    find_font_in_candidates(font, env::var_os(font.env_var()), &candidates)
}

/// Locate a required Noto / system script font, returning a descriptive error naming the override
/// variable and searched candidate paths if missing.
pub fn require_noto_font(font: NotoFont) -> Result<PathBuf> {
    let candidates = candidate_font_paths(font);
    require_font_in_candidates(font, env::var_os(font.env_var()), &candidates)
}

/// Read the raw bytes of a required Noto / system script font.
pub fn load_noto_font_bytes(font: NotoFont) -> Result<Vec<u8>> {
    let path = require_noto_font(font)?;
    Ok(std::fs::read(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "gedk_platform_font_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn explicit_override_missing_is_error_even_when_system_font_exists() {
        let dir = make_temp_dir("override_missing");
        let sys_font = dir.join(NotoFont::Latin.filename());
        fs::write(&sys_font, b"fake").unwrap();

        let missing = dir.join("does_not_exist.ttf");
        let err = find_font_in_candidates(
            NotoFont::Latin,
            Some(missing.as_os_str().to_os_string()),
            &[sys_font],
        )
        .expect_err("missing override must fail");
        let msg = err.to_string();
        assert!(msg.contains(NotoFont::Latin.env_var()), "msg={msg}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn explicit_override_existing_wins_over_system_dirs() {
        let dir = make_temp_dir("override_present");
        let custom = dir.join("custom.ttf");
        fs::write(&custom, b"fake").unwrap();

        let found = find_font_in_candidates(
            NotoFont::Arabic,
            Some(custom.as_os_str().to_os_string()),
            &[],
        )
        .expect("valid override should succeed");
        assert_eq!(found, Some(custom));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn searches_candidates_in_order_and_reports_missing_clearly() {
        let dir1 = make_temp_dir("search_1");
        let dir2 = make_temp_dir("search_2");
        let c1 = dir1.join(NotoFont::Hebrew.filename());
        let c2 = dir2.join(NotoFont::Hebrew.filename());
        fs::write(&c2, b"fake").unwrap();

        let found = find_font_in_candidates(NotoFont::Hebrew, None, &[c1.clone(), c2.clone()])
            .expect("search should succeed");
        assert_eq!(found, Some(c2));

        let absent_c1 = dir1.join(NotoFont::Arabic.filename());
        let absent_c2 = dir2.join(NotoFont::Arabic.filename());
        let absent = find_font_in_candidates(
            NotoFont::Arabic,
            None,
            &[absent_c1.clone(), absent_c2.clone()],
        )
        .expect("absent optional font returns Ok(None)");
        assert_eq!(absent, None);

        let err =
            require_font_in_candidates(NotoFont::Arabic, None, &[absent_c1.clone(), absent_c2])
                .expect_err("absent required font must error");
        let msg = err.to_string();
        assert!(msg.contains(NotoFont::Arabic.env_var()), "msg={msg}");
        assert!(msg.contains(&absent_c1.display().to_string()), "msg={msg}");

        let _ = fs::remove_dir_all(&dir1);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn finds_latin_font_on_host() {
        let path =
            require_noto_font(NotoFont::Latin).expect("host should have a discoverable Latin font");
        assert!(path.is_file(), "discovered font path must exist: {path:?}");
    }
}
