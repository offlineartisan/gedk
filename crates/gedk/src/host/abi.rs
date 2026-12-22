//! Versioned native module ABI. The matching C declarations live outside the Rust workspace
//! in `tools/touchdesigner/module.h`. Buffers belong to the caller and never cross allocators.
use std::ffi::{c_char, c_void};

pub const ABI_VERSION: u32 = 2;
pub const MAX_CHANNELS: usize = 1024;
pub const MAX_EVENTS: usize = 4096;
pub const MAX_EDITS: usize = 4096;
pub const MAX_STATE: usize = 256;
pub const MAX_DIMENSION: u32 = 4096;

/// Workbench appearance event. Bit 0 of code selects dark mode, bit 1 high contrast.
pub const WORKBENCH_APPEARANCE: u32 = 8;

/// Kind: move, button, key, focus, scroll, text, exit, enter, appearance. Coordinates are logical,
/// top-left pixels. Key names/text must be NUL-terminated UTF-8; modifiers are toolkit bits.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct InputEvent {
    pub kind: u32,
    pub x: f32,
    pub y: f32,
    pub code: u32,
    pub pressed: u32,
    pub modifiers: u32,
    pub key: [u8; 32],
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CookStats {
    pub size: u32,
    pub ready: u32,
    pub preparation_ms: f64,
    pub render_readback_ms: f64,
    pub edit_serial: u64,
    pub redrawn: u32,
    pub wants_cook: u32,
}
/// Borrowed until `cook` returns. The worker process, never the TD cook thread, invokes it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CookRequest {
    pub size: u32,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub seconds: f64,
    pub names: *const *const c_char,
    pub values: *const f32,
    pub channels: usize,
    pub driven: *const c_char,
    pub events: *const InputEvent,
    pub event_count: usize,
    /// Last edit serial applied by the host bridge, within this instance's session.
    pub edit_ack: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Channel {
    pub name: [c_char; 64],
    pub value: f32,
}
impl Default for Channel {
    fn default() -> Self {
        Self {
            name: [0; 64],
            value: 0.0,
        }
    }
}
pub type Create = extern "C" fn() -> *mut c_void;
pub type Free = unsafe extern "C" fn(*mut c_void);
pub type Save = unsafe extern "C" fn(*const c_void, *mut f64, usize) -> usize;
pub type Restore = unsafe extern "C" fn(*mut c_void, *const f64, usize) -> u32;
pub type Error = unsafe extern "C" fn(*const c_void, *mut c_char, usize) -> u32;

#[repr(C)]
pub struct PanelApi {
    pub size: u32,
    pub reserved: u32,
    pub state_schema: u64,
    pub create: Option<Create>,
    pub free: Option<Free>,
    pub cook: Option<unsafe extern "C" fn(*mut c_void, *const CookRequest, *mut CookStats) -> u32>,
    pub copy: Option<unsafe extern "C" fn(*mut c_void, *mut u8, usize) -> u32>,
    pub edit: Option<
        unsafe extern "C" fn(*const c_void, usize, *mut u64, *mut f64, *mut c_char, usize) -> u32,
    >,
    pub error: Option<Error>,
    pub save: Option<Save>,
    pub restore: Option<Restore>,
}
#[repr(C)]
pub struct EngineApi {
    pub size: u32,
    pub reserved: u32,
    pub state_schema: u64,
    pub create: Option<Create>,
    pub free: Option<Free>,
    /// Writes up to `capacity` channels; returns zero on failure. `count` must not exceed capacity.
    pub cook: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const CookRequest,
            f32,
            *mut Channel,
            usize,
            *mut usize,
        ) -> u32,
    >,
    pub error: Option<Error>,
    pub save: Option<Save>,
    pub restore: Option<Restore>,
}
#[repr(C)]
pub struct Module {
    pub abi: u32,
    pub size: u32,
    pub name: *const c_char,
    pub version: *const c_char,
    pub panel: *const PanelApi,
    pub engine: *const EngineApi,
}
// SAFETY: descriptors are immutable process-lifetime data, pointing only at static strings/tables.
unsafe impl Sync for Module {}
impl Module {
    pub const fn new(
        name: &'static std::ffi::CStr,
        version: &'static std::ffi::CStr,
        panel: Option<&'static PanelApi>,
        engine: Option<&'static EngineApi>,
    ) -> Self {
        Self {
            abi: ABI_VERSION,
            size: size_of::<Self>() as u32,
            name: name.as_ptr(),
            version: version.as_ptr(),
            panel: match panel {
                Some(p) => p,
                None => std::ptr::null(),
            },
            engine: match engine {
                Some(p) => p,
                None => std::ptr::null(),
            },
        }
    }
}
