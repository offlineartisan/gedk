//! Synchronous access to platform services (clipboard, URL opening, native file dialogs,
//! mouse modes, window icons, custom cursors, screen keep-on, appearance, and OS accessibility
//! preferences) from views and event handlers under [`crate::run`].

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gedk_platform::{
    AccessibilityPreferences, Appearance, CursorShape, DisplayInfo, FileDialogOptions, MouseMode,
    PlatformApp, Result, WindowId, WindowMode,
};

/// Result delivered when a native file dialog completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDialogResult {
    pub request_id: u64,
    pub confirmed: bool,
    pub paths: Vec<PathBuf>,
}

/// Backend interface powering [`PlatformServices`].
///
/// [`crate::run`] installs a live host backed by `Rc<RefCell<PlatformApp>>`. Pure unit tests
/// default to [`MemoryPlatformHost`], so clipboard, preferences, and mouse-mode calls work
/// identically without opening a display server.
pub trait PlatformServiceHost {
    fn clipboard(&self) -> Result<String>;
    fn set_clipboard(&self, text: &str) -> Result<()>;
    fn has_clipboard(&self) -> Result<bool>;
    fn primary_clipboard(&self) -> Result<String>;
    fn set_primary_clipboard(&self, text: &str) -> Result<()>;
    fn open_url(&self, uri: &str) -> Result<()>;
    fn show_file_dialog(&self, window_id: WindowId, options: &FileDialogOptions) -> Result<u64>;
    fn cancel_file_dialog(&self, request_id: u64) -> Result<()>;
    fn appearance(&self) -> Result<Appearance>;
    fn accent_color(&self) -> Result<[f32; 4]>;
    fn accessibility_preferences(&self) -> Result<AccessibilityPreferences>;
    fn set_mouse_mode(&self, mode: MouseMode) -> Result<()>;
    fn mouse_mode(&self) -> Result<MouseMode>;
    fn warp_mouse(&self, window_id: WindowId, x: f32, y: f32) -> Result<()>;
    fn set_custom_cursor_image(
        &self,
        shape: CursorShape,
        width: u32,
        height: u32,
        rgba8: &[u8],
        hotspot: (f32, f32),
    ) -> Result<()>;
    fn clear_custom_cursor_image(&self, shape: CursorShape) -> Result<()>;
    fn set_icon(&self, width: u32, height: u32, rgba8: &[u8]) -> Result<()>;
    fn set_window_icon(
        &self,
        window_id: WindowId,
        width: u32,
        height: u32,
        rgba8: &[u8],
    ) -> Result<()>;
    fn set_keep_screen_on(&self, enabled: bool) -> Result<()>;
    fn is_screen_kept_on(&self) -> Result<bool>;
    fn set_window_title(&self, window_id: WindowId, title: &str) -> Result<()>;
    fn set_window_mode(&self, window_id: WindowId, mode: WindowMode) -> Result<()>;
    fn window_mode(&self, window_id: WindowId) -> Result<WindowMode>;
    fn window_position(&self, window_id: WindowId) -> Result<(i32, i32)>;
    fn set_window_position(&self, window_id: WindowId, x: i32, y: i32) -> Result<()>;
    fn window_logical_size(&self, window_id: WindowId) -> Result<(u32, u32)>;
    fn set_window_size(&self, window_id: WindowId, width: u32, height: u32) -> Result<()>;
    fn set_window_min_size(&self, window_id: WindowId, width: u32, height: u32) -> Result<()>;
    fn set_window_max_size(&self, window_id: WindowId, width: u32, height: u32) -> Result<()>;
    fn request_window_attention(&self, window_id: WindowId) -> Result<()>;
    fn displays(&self) -> Result<Vec<DisplayInfo>>;
}

/// Live [`PlatformServiceHost`] backed by a shared [`PlatformApp`].
pub struct LivePlatformHost {
    platform: Rc<RefCell<PlatformApp>>,
}

impl LivePlatformHost {
    pub fn new(platform: Rc<RefCell<PlatformApp>>) -> Self {
        Self { platform }
    }
}

impl PlatformServiceHost for LivePlatformHost {
    fn clipboard(&self) -> Result<String> {
        self.platform.borrow().clipboard()
    }

    fn set_clipboard(&self, text: &str) -> Result<()> {
        self.platform.borrow().set_clipboard(text)
    }

    fn has_clipboard(&self) -> Result<bool> {
        self.platform.borrow().has_clipboard()
    }

    fn primary_clipboard(&self) -> Result<String> {
        self.platform.borrow().primary_clipboard()
    }

    fn set_primary_clipboard(&self, text: &str) -> Result<()> {
        self.platform.borrow().set_primary_clipboard(text)
    }

    fn open_url(&self, uri: &str) -> Result<()> {
        self.platform.borrow().open_url(uri)
    }

    fn show_file_dialog(&self, window_id: WindowId, options: &FileDialogOptions) -> Result<u64> {
        self.platform.borrow().show_file_dialog(window_id, options)
    }

    fn cancel_file_dialog(&self, request_id: u64) -> Result<()> {
        self.platform.borrow().cancel_file_dialog(request_id)
    }

    fn appearance(&self) -> Result<Appearance> {
        self.platform.borrow().appearance()
    }

    fn accent_color(&self) -> Result<[f32; 4]> {
        self.platform.borrow().accent_color()
    }

    fn accessibility_preferences(&self) -> Result<AccessibilityPreferences> {
        self.platform.borrow().accessibility_preferences()
    }

    fn set_mouse_mode(&self, mode: MouseMode) -> Result<()> {
        self.platform.borrow().set_mouse_mode(mode)
    }

    fn mouse_mode(&self) -> Result<MouseMode> {
        self.platform.borrow().mouse_mode()
    }

    fn warp_mouse(&self, window_id: WindowId, x: f32, y: f32) -> Result<()> {
        self.platform.borrow().warp_mouse(window_id, x, y)
    }

    fn set_custom_cursor_image(
        &self,
        shape: CursorShape,
        width: u32,
        height: u32,
        rgba8: &[u8],
        hotspot: (f32, f32),
    ) -> Result<()> {
        self.platform
            .borrow()
            .set_custom_cursor_image(shape, width, height, rgba8, hotspot)
    }

    fn clear_custom_cursor_image(&self, shape: CursorShape) -> Result<()> {
        self.platform.borrow().clear_custom_cursor_image(shape)
    }

    fn set_icon(&self, width: u32, height: u32, rgba8: &[u8]) -> Result<()> {
        self.platform.borrow().set_icon(width, height, rgba8)
    }

    fn set_window_icon(
        &self,
        window_id: WindowId,
        width: u32,
        height: u32,
        rgba8: &[u8],
    ) -> Result<()> {
        self.platform
            .borrow()
            .set_window_icon(window_id, width, height, rgba8)
    }

    fn set_keep_screen_on(&self, enabled: bool) -> Result<()> {
        self.platform.borrow().set_keep_screen_on(enabled)
    }

    fn is_screen_kept_on(&self) -> Result<bool> {
        self.platform.borrow().is_screen_kept_on()
    }

    fn set_window_title(&self, window_id: WindowId, title: &str) -> Result<()> {
        self.platform.borrow().set_window_title(window_id, title)
    }

    fn set_window_mode(&self, window_id: WindowId, mode: WindowMode) -> Result<()> {
        self.platform.borrow().set_window_mode(window_id, mode)
    }

    fn window_mode(&self, window_id: WindowId) -> Result<WindowMode> {
        self.platform.borrow().window_mode(window_id)
    }

    fn window_position(&self, window_id: WindowId) -> Result<(i32, i32)> {
        self.platform.borrow().window_position(window_id)
    }

    fn set_window_position(&self, window_id: WindowId, x: i32, y: i32) -> Result<()> {
        self.platform.borrow().set_window_position(window_id, x, y)
    }

    fn window_logical_size(&self, window_id: WindowId) -> Result<(u32, u32)> {
        self.platform.borrow().logical_size(window_id)
    }

    fn set_window_size(&self, window_id: WindowId, width: u32, height: u32) -> Result<()> {
        self.platform
            .borrow()
            .set_window_size(window_id, width, height)
    }

    fn set_window_min_size(&self, window_id: WindowId, width: u32, height: u32) -> Result<()> {
        self.platform
            .borrow()
            .set_window_min_size(window_id, width, height)
    }

    fn set_window_max_size(&self, window_id: WindowId, width: u32, height: u32) -> Result<()> {
        self.platform
            .borrow()
            .set_window_max_size(window_id, width, height)
    }

    fn request_window_attention(&self, window_id: WindowId) -> Result<()> {
        self.platform.borrow().request_window_attention(window_id)
    }

    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        self.platform.borrow().displays()
    }
}

#[derive(Default)]
struct MemoryPlatformState {
    clipboard: String,
    primary_clipboard: String,
    opened_urls: Vec<String>,
    next_dialog_id: u64,
    appearance: Appearance,
    accent_color: [f32; 4],
    accessibility_preferences: AccessibilityPreferences,
    mouse_mode: MouseMode,
    keep_screen_on: bool,
    window_title: String,
    window_mode: WindowMode,
    window_position: (i32, i32),
    window_size: (u32, u32),
}

/// In-memory [`PlatformServiceHost`] used by default when [`crate::App`] is constructed outside
/// [`crate::run`], enabling pure unit tests for clipboard, URL, mouse mode, and preference logic.
#[derive(Clone, Default)]
pub struct MemoryPlatformHost {
    state: Rc<RefCell<MemoryPlatformState>>,
}

impl MemoryPlatformHost {
    pub fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(MemoryPlatformState {
                next_dialog_id: 1,
                appearance: Appearance::Dark,
                accent_color: [0.2, 0.5, 0.95, 1.0],
                ..Default::default()
            })),
        }
    }

    pub fn opened_urls(&self) -> Vec<String> {
        self.state.borrow().opened_urls.clone()
    }

    pub fn set_appearance(&self, appearance: Appearance) {
        self.state.borrow_mut().appearance = appearance;
    }

    pub fn set_accessibility_preferences(&self, prefs: AccessibilityPreferences) {
        self.state.borrow_mut().accessibility_preferences = prefs;
    }
}

impl PlatformServiceHost for MemoryPlatformHost {
    fn clipboard(&self) -> Result<String> {
        Ok(self.state.borrow().clipboard.clone())
    }

    fn set_clipboard(&self, text: &str) -> Result<()> {
        self.state.borrow_mut().clipboard = text.to_string();
        Ok(())
    }

    fn has_clipboard(&self) -> Result<bool> {
        Ok(!self.state.borrow().clipboard.is_empty())
    }

    fn primary_clipboard(&self) -> Result<String> {
        Ok(self.state.borrow().primary_clipboard.clone())
    }

    fn set_primary_clipboard(&self, text: &str) -> Result<()> {
        self.state.borrow_mut().primary_clipboard = text.to_string();
        Ok(())
    }

    fn open_url(&self, uri: &str) -> Result<()> {
        self.state.borrow_mut().opened_urls.push(uri.to_string());
        Ok(())
    }

    fn show_file_dialog(&self, _window_id: WindowId, _options: &FileDialogOptions) -> Result<u64> {
        let mut st = self.state.borrow_mut();
        let id = st.next_dialog_id.max(1);
        st.next_dialog_id = id + 1;
        Ok(id)
    }

    fn cancel_file_dialog(&self, _request_id: u64) -> Result<()> {
        Ok(())
    }

    fn appearance(&self) -> Result<Appearance> {
        Ok(self.state.borrow().appearance)
    }

    fn accent_color(&self) -> Result<[f32; 4]> {
        Ok(self.state.borrow().accent_color)
    }

    fn accessibility_preferences(&self) -> Result<AccessibilityPreferences> {
        Ok(self.state.borrow().accessibility_preferences)
    }

    fn set_mouse_mode(&self, mode: MouseMode) -> Result<()> {
        self.state.borrow_mut().mouse_mode = mode;
        Ok(())
    }

    fn mouse_mode(&self) -> Result<MouseMode> {
        Ok(self.state.borrow().mouse_mode)
    }

    fn warp_mouse(&self, _window_id: WindowId, _x: f32, _y: f32) -> Result<()> {
        Ok(())
    }

    fn set_custom_cursor_image(
        &self,
        _shape: CursorShape,
        _width: u32,
        _height: u32,
        _rgba8: &[u8],
        _hotspot: (f32, f32),
    ) -> Result<()> {
        Ok(())
    }

    fn clear_custom_cursor_image(&self, _shape: CursorShape) -> Result<()> {
        Ok(())
    }

    fn set_icon(&self, _width: u32, _height: u32, _rgba8: &[u8]) -> Result<()> {
        Ok(())
    }

    fn set_window_icon(
        &self,
        _window_id: WindowId,
        _width: u32,
        _height: u32,
        _rgba8: &[u8],
    ) -> Result<()> {
        Ok(())
    }

    fn set_keep_screen_on(&self, enabled: bool) -> Result<()> {
        self.state.borrow_mut().keep_screen_on = enabled;
        Ok(())
    }

    fn is_screen_kept_on(&self) -> Result<bool> {
        Ok(self.state.borrow().keep_screen_on)
    }

    fn set_window_title(&self, _window_id: WindowId, title: &str) -> Result<()> {
        self.state.borrow_mut().window_title = title.to_string();
        Ok(())
    }

    fn set_window_mode(&self, _window_id: WindowId, mode: WindowMode) -> Result<()> {
        self.state.borrow_mut().window_mode = mode;
        Ok(())
    }

    fn window_mode(&self, _window_id: WindowId) -> Result<WindowMode> {
        Ok(self.state.borrow().window_mode)
    }

    fn window_position(&self, _window_id: WindowId) -> Result<(i32, i32)> {
        Ok(self.state.borrow().window_position)
    }

    fn set_window_position(&self, _window_id: WindowId, x: i32, y: i32) -> Result<()> {
        self.state.borrow_mut().window_position = (x, y);
        Ok(())
    }

    fn window_logical_size(&self, _window_id: WindowId) -> Result<(u32, u32)> {
        Ok(self.state.borrow().window_size)
    }

    fn set_window_size(&self, _window_id: WindowId, width: u32, height: u32) -> Result<()> {
        self.state.borrow_mut().window_size = (width, height);
        Ok(())
    }

    fn set_window_min_size(&self, _window_id: WindowId, _width: u32, _height: u32) -> Result<()> {
        Ok(())
    }

    fn set_window_max_size(&self, _window_id: WindowId, _width: u32, _height: u32) -> Result<()> {
        Ok(())
    }

    fn request_window_attention(&self, _window_id: WindowId) -> Result<()> {
        Ok(())
    }

    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(Vec::new())
    }
}

/// Handle exposed by [`crate::App::platform`] and [`crate::Context::platform`] so views and event
/// handlers can reach OS platform services during [`crate::run`].
#[derive(Clone)]
pub struct PlatformServices {
    host: Rc<dyn PlatformServiceHost>,
}

impl Default for PlatformServices {
    fn default() -> Self {
        Self::new(MemoryPlatformHost::new())
    }
}

impl PlatformServices {
    pub fn new(host: impl PlatformServiceHost + 'static) -> Self {
        Self {
            host: Rc::new(host),
        }
    }

    pub fn from_platform(platform: Rc<RefCell<PlatformApp>>) -> Self {
        Self::new(LivePlatformHost::new(platform))
    }

    pub fn clipboard(&self) -> Result<String> {
        self.host.clipboard()
    }

    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        self.host.set_clipboard(text)
    }

    pub fn has_clipboard(&self) -> Result<bool> {
        self.host.has_clipboard()
    }

    pub fn primary_clipboard(&self) -> Result<String> {
        self.host.primary_clipboard()
    }

    pub fn set_primary_clipboard(&self, text: &str) -> Result<()> {
        self.host.set_primary_clipboard(text)
    }

    pub fn open_url(&self, uri: &str) -> Result<()> {
        self.host.open_url(uri)
    }

    pub fn show_file_dialog(
        &self,
        window_id: WindowId,
        options: &FileDialogOptions,
    ) -> Result<u64> {
        self.host.show_file_dialog(window_id, options)
    }

    pub fn cancel_file_dialog(&self, request_id: u64) -> Result<()> {
        self.host.cancel_file_dialog(request_id)
    }

    pub fn appearance(&self) -> Result<Appearance> {
        self.host.appearance()
    }

    pub fn accent_color(&self) -> Result<[f32; 4]> {
        self.host.accent_color()
    }

    pub fn accessibility_preferences(&self) -> Result<AccessibilityPreferences> {
        self.host.accessibility_preferences()
    }

    pub fn set_mouse_mode(&self, mode: MouseMode) -> Result<()> {
        self.host.set_mouse_mode(mode)
    }

    pub fn mouse_mode(&self) -> Result<MouseMode> {
        self.host.mouse_mode()
    }

    pub fn warp_mouse(&self, window_id: WindowId, x: f32, y: f32) -> Result<()> {
        self.host.warp_mouse(window_id, x, y)
    }

    pub fn set_custom_cursor_image(
        &self,
        shape: CursorShape,
        width: u32,
        height: u32,
        rgba8: &[u8],
        hotspot: (f32, f32),
    ) -> Result<()> {
        self.host
            .set_custom_cursor_image(shape, width, height, rgba8, hotspot)
    }

    pub fn clear_custom_cursor_image(&self, shape: CursorShape) -> Result<()> {
        self.host.clear_custom_cursor_image(shape)
    }

    pub fn set_icon(&self, width: u32, height: u32, rgba8: &[u8]) -> Result<()> {
        self.host.set_icon(width, height, rgba8)
    }

    pub fn set_window_icon(
        &self,
        window_id: WindowId,
        width: u32,
        height: u32,
        rgba8: &[u8],
    ) -> Result<()> {
        self.host.set_window_icon(window_id, width, height, rgba8)
    }

    pub fn set_keep_screen_on(&self, enabled: bool) -> Result<()> {
        self.host.set_keep_screen_on(enabled)
    }

    pub fn is_screen_kept_on(&self) -> Result<bool> {
        self.host.is_screen_kept_on()
    }

    pub fn set_window_title(&self, window_id: WindowId, title: &str) -> Result<()> {
        self.host.set_window_title(window_id, title)
    }

    pub fn set_window_mode(&self, window_id: WindowId, mode: WindowMode) -> Result<()> {
        self.host.set_window_mode(window_id, mode)
    }

    pub fn window_mode(&self, window_id: WindowId) -> Result<WindowMode> {
        self.host.window_mode(window_id)
    }

    pub fn window_position(&self, window_id: WindowId) -> Result<(i32, i32)> {
        self.host.window_position(window_id)
    }

    pub fn set_window_position(&self, window_id: WindowId, x: i32, y: i32) -> Result<()> {
        self.host.set_window_position(window_id, x, y)
    }

    pub fn window_logical_size(&self, window_id: WindowId) -> Result<(u32, u32)> {
        self.host.window_logical_size(window_id)
    }

    pub fn set_window_size(&self, window_id: WindowId, width: u32, height: u32) -> Result<()> {
        self.host.set_window_size(window_id, width, height)
    }

    pub fn set_window_min_size(&self, window_id: WindowId, width: u32, height: u32) -> Result<()> {
        self.host.set_window_min_size(window_id, width, height)
    }

    pub fn set_window_max_size(&self, window_id: WindowId, width: u32, height: u32) -> Result<()> {
        self.host.set_window_max_size(window_id, width, height)
    }

    pub fn request_window_attention(&self, window_id: WindowId) -> Result<()> {
        self.host.request_window_attention(window_id)
    }

    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        self.host.displays()
    }
}
