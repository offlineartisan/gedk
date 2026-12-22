//! Pure-Rust runtime for gedk native plug-ins and in-process devices.
//!
//! With default features disabled, this crate builds only the format-independent
//! core (`spec`, `engine`, `device`, `link`, `abi`) and depends solely on
//! `gedk-fx-spec`. Optional Cargo features opt into plug-in wrappers (`nih-plug`,
//! `lv2`), Rust `gedk` panel editors (`gedk`), `windowing`, `standalone-io`,
//! `dev-telemetry`, `inspector`, and `dynamic-abi-host`.

pub mod abi;
#[cfg(feature = "dev-telemetry")]
pub mod dev_telemetry;
pub mod device;
pub mod engine;
#[cfg(feature = "nih-plug")]
pub mod format_resize;
#[cfg(feature = "gedk")]
pub mod gedk_editor;
#[cfg(feature = "inspector")]
pub mod inspector;
pub(crate) mod json_fmt;
pub mod link;
#[cfg(feature = "lv2")]
pub mod lv2;
#[cfg(feature = "nih-plug")]
pub mod params;
#[cfg(feature = "nih-plug")]
pub mod plugin;
pub mod spec;
pub mod standalone;
#[cfg(test)]
mod testing;

#[cfg(feature = "standalone-io")]
pub use gedk_fx_audio;
pub use gedk_fx_spec::PanelSizes;
#[cfg(feature = "gedk")]
pub use gedk_fx_ui;
#[cfg(feature = "nih-plug")]
pub use nih_plug;
#[cfg(feature = "nih-plug")]
pub use plugin::GedkPlugin;

pub use abi::{DynamicDevice, GEDK_FX_DEVICE_ABI_VERSION_1, GedkDeviceEntryV1};
pub use device::Device;
pub use engine::{
    Engine, MAX_CHANNELS, MAX_HELD_BACK_NOTES, MAX_UNORDERED_MIDI_EVENTS, MAX_VOICES, MidiBytes,
    MidiEvent, MidiEventData, MidiOutEvent, MidiOutList, ParamChange, ProcessContext, RampCurve,
    TransportInfo, new_link,
};
pub use link::{
    GestureEvent, GestureKind, HostMenuMode, HostPanelState, HostStateValue, MenuEntry, MenuRect,
    MenuRequest, MenuResponse, PanelLink,
};
pub use spec::{
    AudioBusSpec, AudioResourceData, BusLayoutSpec, DisplaySpec, EffectDescriptor, EffectSpec,
    MIN_EDITOR_SIZE, MidiIoConfig, NativeDsp, OwnedAudioBusSpec, OwnedBusLayoutSpec,
    OwnedDisplaySpec, OwnedParamSpec, ParamKind, ParamScale, ParamSpec, PluginFeature,
    ResourceProvider, clamp_editor_size, default_editor_size,
};

/// Raw native parent window handle passed by a plug-in host (CLAP, VST3, LV2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawParentWindow {
    AppKit(*mut std::ffi::c_void),
    Win32(*mut std::ffi::c_void),
    X11 {
        window: u64,
        display: *mut std::ffi::c_void,
    },
    Wayland {
        surface: *mut std::ffi::c_void,
        display: *mut std::ffi::c_void,
    },
}

/// Host-specific hooks a Rust `gedk` panel editor calls before rendering and when gestures arrive.
pub trait PanelBackend: Send + 'static {
    /// Refreshes the link from host state before each frame.
    fn sync(&mut self, _link: &PanelLink) {}

    /// True when the editor should drain the gesture ring itself.
    fn drains_gestures(&self) -> bool {
        true
    }

    /// Forwards one panel gesture to the host.
    fn gesture(&mut self, _event: GestureEvent) {}

    /// Minimum logical `(width, height)` when this editor supports resizing, or `None` when
    /// the editor has one fixed size (`EffectSpec::UI_SIZES == None`).
    fn resize_min_size(&self) -> Option<(u32, u32)> {
        None
    }

    /// Asks the host to resize the editor window to logical `(width, height)`.
    ///
    /// Returns `Some((accepted_w, accepted_h))` when accepted (and persisted), or `None` when
    /// fixed-size, rejected by the host, or called off the host GUI thread.
    fn request_resize(&mut self, _width: u32, _height: u32) -> Option<(u32, u32)> {
        None
    }

    /// Records a host-driven logical resize `(width, height)` so plug-in state persists it.
    fn on_host_resize(&mut self, _width: u32, _height: u32) {}

    /// Returns a newly restored logical `(width, height)` when host state deserialization
    /// updates the saved editor size while the window is already open AND the host accepts
    /// resizing to that size on the host GUI thread.
    fn take_restored_size(&mut self) -> Option<(u32, u32)> {
        None
    }

    /// Drains any pending off-thread corner-drag resize or live state restore on the host
    /// GUI thread. Returns `Some((accepted_w, accepted_h))` when the live window should resize.
    fn drain_pending_gui_resizes(&mut self) -> Option<(u32, u32)> {
        None
    }

    /// Returns `true` (and clears the flag) when an off-thread call queued resize/restore work
    /// that needs the host GUI-thread callback woken after the `backend` mutex is dropped.
    fn take_gui_wakeup_needed(&mut self) -> bool {
        false
    }

    /// Returns the thread-safe host GUI-thread wakeup trigger, invoked after releasing
    /// the `backend` mutex.
    fn gui_wakeup_trigger(&self) -> Option<std::sync::Arc<dyn Fn() + Send + Sync>> {
        None
    }
}
