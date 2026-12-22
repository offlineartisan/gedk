//! Native CLAP (`clap.gui`) and VST3 (`IPlugView` / `IPlugFrame`) plug-in editor embedding.

use std::ffi::{CStr, c_void};
use std::sync::Arc;

use crate::clap_host::ClapEditorHandle;
use crate::error::HostError;
use crate::vst3_host::Vst3EditorHandle;

/// Native windowing API used when embedding a third-party plug-in editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowApi {
    Cocoa,
    Win32,
    X11,
    Wayland,
}

impl WindowApi {
    /// Returns the default native windowing API for the current target platform.
    pub fn platform_default() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::Cocoa
        }
        #[cfg(target_os = "windows")]
        {
            Self::Win32
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            Self::X11
        }
    }

    /// Returns the CLAP 1.2 `clap.gui` API identifier string.
    pub(crate) fn clap_api_cstr(self) -> &'static CStr {
        match self {
            WindowApi::Cocoa => c"cocoa",
            WindowApi::Win32 => c"win32",
            WindowApi::X11 => c"x11",
            WindowApi::Wayland => c"wayland",
        }
    }

    /// Returns the Steinberg VST3 `IPlugView` platform type string (`None` for Wayland).
    pub(crate) fn vst3_platform_cstr(self) -> Option<&'static CStr> {
        match self {
            WindowApi::Cocoa => Some(c"NSView"),
            WindowApi::Win32 => Some(c"HWND"),
            WindowApi::X11 => Some(c"X11EmbedWindowID"),
            WindowApi::Wayland => None,
        }
    }
}

/// Raw parent window handle passed to a plug-in editor during attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParentWindow {
    Cocoa(*mut c_void),
    Win32(*mut c_void),
    X11(u64),
    Wayland(*mut c_void),
}

impl ParentWindow {
    pub fn api(&self) -> WindowApi {
        match self {
            ParentWindow::Cocoa(_) => WindowApi::Cocoa,
            ParentWindow::Win32(_) => WindowApi::Win32,
            ParentWindow::X11(_) => WindowApi::X11,
            ParentWindow::Wayland(_) => WindowApi::Wayland,
        }
    }

    pub fn as_ptr(&self) -> *mut c_void {
        match *self {
            ParentWindow::Cocoa(p) | ParentWindow::Win32(p) | ParentWindow::Wayland(p) => p,
            ParentWindow::X11(id) => id as usize as *mut c_void,
        }
    }
}

/// Logical or physical editor window dimensions in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditorSize {
    pub width: u32,
    pub height: u32,
}

/// Host callback invoked when a plug-in editor requests a resize.
pub type ResizeCallback = Arc<dyn Fn(EditorSize) -> bool + Send + Sync>;

/// Alias for [`PluginEditor`] matching host embedding conventions.
pub type EditorHandle = PluginEditor;

pub(crate) enum EditorBackend {
    Clap(ClapEditorHandle),
    Vst3(Vst3EditorHandle),
}

/// Active native editor instance for a hosted CLAP or VST3 plug-in.
///
/// Keeps the underlying plug-in library alive until dropped, then detaches and destroys
/// the native view before releasing the plug-in reference.
pub struct PluginEditor {
    backend: EditorBackend,
}

impl PluginEditor {
    pub(crate) fn from_clap(handle: ClapEditorHandle) -> Self {
        Self {
            backend: EditorBackend::Clap(handle),
        }
    }

    pub(crate) fn from_vst3(handle: Vst3EditorHandle) -> Self {
        Self {
            backend: EditorBackend::Vst3(handle),
        }
    }

    pub fn api(&self) -> WindowApi {
        match &self.backend {
            EditorBackend::Clap(h) => h.api(),
            EditorBackend::Vst3(h) => h.api(),
        }
    }

    pub fn is_api_supported(&self, api: WindowApi) -> bool {
        match &self.backend {
            EditorBackend::Clap(h) => h.is_api_supported(api),
            EditorBackend::Vst3(h) => h.is_api_supported(api),
        }
    }

    pub fn size(&self) -> Result<EditorSize, HostError> {
        match &self.backend {
            EditorBackend::Clap(h) => h.size(),
            EditorBackend::Vst3(h) => h.size(),
        }
    }

    pub fn can_resize(&self) -> bool {
        match &self.backend {
            EditorBackend::Clap(h) => h.can_resize(),
            EditorBackend::Vst3(h) => h.can_resize(),
        }
    }

    pub fn adjust_size(&self, width: u32, height: u32) -> Result<EditorSize, HostError> {
        match &self.backend {
            EditorBackend::Clap(h) => h.adjust_size(width, height),
            EditorBackend::Vst3(h) => h.adjust_size(width, height),
        }
    }

    pub fn set_size(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        match &mut self.backend {
            EditorBackend::Clap(h) => h.set_size(width, height),
            EditorBackend::Vst3(h) => h.set_size(width, height),
        }
    }

    pub fn set_scale(&mut self, scale: f64) -> Result<bool, HostError> {
        match &mut self.backend {
            EditorBackend::Clap(h) => h.set_scale(scale),
            EditorBackend::Vst3(h) => h.set_scale(scale),
        }
    }

    pub fn attach(&mut self, parent: ParentWindow) -> Result<(), HostError> {
        match &mut self.backend {
            EditorBackend::Clap(h) => h.attach(parent),
            EditorBackend::Vst3(h) => h.attach(parent),
        }
    }

    pub fn detach(&mut self) -> Result<(), HostError> {
        match &mut self.backend {
            EditorBackend::Clap(h) => h.detach(),
            EditorBackend::Vst3(h) => h.detach(),
        }
    }

    pub fn show(&mut self) -> Result<(), HostError> {
        match &mut self.backend {
            EditorBackend::Clap(h) => h.show(),
            EditorBackend::Vst3(h) => h.show(),
        }
    }

    pub fn hide(&mut self) -> Result<(), HostError> {
        match &mut self.backend {
            EditorBackend::Clap(h) => h.hide(),
            EditorBackend::Vst3(h) => h.hide(),
        }
    }

    pub fn is_attached(&self) -> bool {
        match &self.backend {
            EditorBackend::Clap(h) => h.is_attached(),
            EditorBackend::Vst3(h) => h.is_attached(),
        }
    }

    pub fn set_resize_callback(&self, cb: Option<ResizeCallback>) {
        match &self.backend {
            EditorBackend::Clap(h) => h.set_resize_callback(cb),
            EditorBackend::Vst3(h) => h.set_resize_callback(cb),
        }
    }

    pub fn take_resize_request(&self) -> Option<EditorSize> {
        match &self.backend {
            EditorBackend::Clap(h) => h.take_resize_request(),
            EditorBackend::Vst3(h) => h.take_resize_request(),
        }
    }
}
