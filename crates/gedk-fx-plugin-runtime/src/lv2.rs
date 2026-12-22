//! Thin pure-Rust LV2 adapter over the shared [`Engine`] and Rust `gedk` panel editors.
//!
//! Port order matches `gedk-fx-plugin`'s Turtle output: audio inputs, audio
//! outputs, one control port per parameter, an optional MIDI atom input, and
//! an optional latency output.
//!
//! # Safety
//!
//! Every `unsafe extern "C"` function here is an LV2 C ABI entry point. Hosts
//! must pass only handles that this module returned and follow the LV2
//! threading rules.
#![allow(clippy::missing_safety_doc)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::engine::{Engine, new_link};
use crate::link::{GestureKind, PanelLink};
use crate::spec::{
    EffectSpec, MIN_EDITOR_SIZE, NativeDsp, clamp_editor_size, default_editor_size,
    pack_editor_size, unpack_editor_size,
};
use crate::{PanelBackend, RawParentWindow};

pub const URID_MAP: &CStr = c"http://lv2plug.in/ns/ext/urid#map";
pub const MIDI_EVENT: &CStr = c"http://lv2plug.in/ns/ext/midi#MidiEvent";
pub const ATOM_CHUNK: &CStr = c"http://lv2plug.in/ns/ext/atom#Chunk";
pub const STATE_INTERFACE: &CStr = c"http://lv2plug.in/ns/ext/state#interface";
pub const INSTANCE_ACCESS: &CStr = c"http://lv2plug.in/ns/ext/instance-access";
pub const UI_PARENT: &CStr = c"http://lv2plug.in/ns/extensions/ui#parent";
pub const UI_IDLE: &CStr = c"http://lv2plug.in/ns/extensions/ui#idleInterface";
pub const UI_RESIZE: &CStr = c"http://lv2plug.in/ns/extensions/ui#resize";

/// Default largest block before `run` splits the host buffer.
const MAX_BLOCK: usize = 4096;

#[repr(C)]
pub struct Lv2Feature {
    pub uri: *const c_char,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct Lv2Descriptor {
    pub uri: *const c_char,
    pub instantiate: unsafe extern "C" fn(
        *const Lv2Descriptor,
        f64,
        *const c_char,
        *const *const Lv2Feature,
    ) -> *mut c_void,
    pub connect_port: unsafe extern "C" fn(*mut c_void, u32, *mut c_void),
    pub activate: Option<unsafe extern "C" fn(*mut c_void)>,
    pub run: unsafe extern "C" fn(*mut c_void, u32),
    pub deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    pub cleanup: unsafe extern "C" fn(*mut c_void),
    pub extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

pub type WriteFunction = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

#[repr(C)]
pub struct Lv2UiDescriptor {
    pub uri: *const c_char,
    pub instantiate: unsafe extern "C" fn(
        *const Lv2UiDescriptor,
        *const c_char,
        *const c_char,
        Option<WriteFunction>,
        *mut c_void,
        *mut *mut c_void,
        *const *const Lv2Feature,
    ) -> *mut c_void,
    pub cleanup: unsafe extern "C" fn(*mut c_void),
    pub port_event: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void),
    pub extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

#[repr(C)]
struct UridMap {
    handle: *mut c_void,
    map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

pub type StoreFn = unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize, u32, u32) -> u32;
pub type RetrieveFn =
    unsafe extern "C" fn(*mut c_void, u32, *mut usize, *mut u32, *mut u32) -> *const c_void;

#[repr(C)]
pub struct StateInterface {
    pub save: unsafe extern "C" fn(
        *mut c_void,
        StoreFn,
        *mut c_void,
        u32,
        *const *const Lv2Feature,
    ) -> u32,
    pub restore: unsafe extern "C" fn(
        *mut c_void,
        RetrieveFn,
        *mut c_void,
        u32,
        *const *const Lv2Feature,
    ) -> u32,
}

#[repr(C)]
pub struct IdleInterface {
    idle: unsafe extern "C" fn(*mut c_void) -> i32,
}

/// `LV2UI_Resize` feature (UI -> host) and extension data (host -> UI).
#[repr(C)]
pub struct ResizeInterface {
    pub handle: *mut c_void,
    pub ui_resize: unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
}

const STATE_SUCCESS: u32 = 0;
const STATE_ERR_UNKNOWN: u32 = 1;
const STATE_ERR_NO_FEATURE: u32 = 5;
const STATE_IS_POD: u32 = 1;
const STATE_IS_PORTABLE: u32 = 2;

unsafe fn find_feature(features: *const *const Lv2Feature, uri: &CStr) -> Option<*mut c_void> {
    if features.is_null() {
        return None;
    }
    let mut p = features;
    unsafe {
        while !(*p).is_null() {
            let f = &**p;
            if !f.uri.is_null() && CStr::from_ptr(f.uri) == uri {
                return Some(f.data);
            }
            p = p.add(1);
        }
    }
    None
}

/// Port indices for one effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortLayout {
    pub inputs: usize,
    pub outputs: usize,
    pub params: usize,
    pub first_control: u32,
    pub midi: Option<u32>,
    pub latency: Option<u32>,
}

impl PortLayout {
    /// Derives the LV2 port layout directly from a format-agnostic [`EffectSpec`]:
    /// audio inputs, audio outputs, parameter control inputs, optional MIDI atom input,
    /// and optional latency control output.
    pub const fn of<S: EffectSpec>() -> Self {
        let inputs = S::Dsp::NUM_INPUTS;
        let outputs = S::Dsp::NUM_OUTPUTS;
        let params = S::PARAMS.len();
        let first_control = (inputs + outputs) as u32;
        let mut next = first_control + params as u32;
        let midi = if S::MIDI_INPUT.is_enabled() {
            let port = next;
            next += 1;
            Some(port)
        } else {
            None
        };
        let latency = if S::LATENCY > 0 { Some(next) } else { None };
        Self {
            inputs,
            outputs,
            params,
            first_control,
            midi,
            latency,
        }
    }

    pub const fn control_port(&self, param: usize) -> u32 {
        self.first_control + param as u32
    }
}

/// One LV2 plug-in instance.
pub struct Lv2Instance<S: EffectSpec> {
    engine: Mutex<Engine<S>>,
    link: Arc<PanelLink>,
    layout: PortLayout,
    audio_in: Vec<*const f32>,
    audio_out: Vec<*mut f32>,
    controls: Vec<*const f32>,
    midi_in: *const u8,
    latency_out: *mut f32,
    midi_event: u32,
    chunk: u32,
    serialize_key: u32,
    editor_size_key: u32,
    editor_size: Arc<AtomicU64>,
    editor_size_restored_rev: Arc<AtomicU64>,
    #[cfg(feature = "dev-telemetry")]
    _dev_telemetry: crate::dev_telemetry::Registration,
}

fn serialize_key_uri(plugin_uri: &str) -> CString {
    CString::new(format!("{plugin_uri}#serialize")).unwrap_or_default()
}

fn editor_size_key_uri(plugin_uri: &str) -> CString {
    CString::new(format!("{plugin_uri}#editor-size")).unwrap_or_default()
}

/// `LV2_Descriptor::instantiate`.
pub unsafe extern "C" fn instantiate<S: EffectSpec>(
    _descriptor: *const Lv2Descriptor,
    sample_rate: f64,
    _bundle: *const c_char,
    features: *const *const Lv2Feature,
) -> *mut c_void {
    let map = unsafe { find_feature(features, URID_MAP) }
        .filter(|p| !p.is_null())
        .map(|p| unsafe { &*(p as *const UridMap) });
    let urid = |uri: &CStr| map.map_or(0, |m| unsafe { (m.map)(m.handle, uri.as_ptr()) });
    if S::MIDI_INPUT.is_enabled() && map.is_none() {
        return std::ptr::null_mut();
    }
    let link = new_link::<S>();
    let mut engine = Engine::<S>::new(link.clone());
    engine.set_auto_sync_panel_params(false);
    engine.prepare(sample_rate, MAX_BLOCK);
    let layout = PortLayout::of::<S>();
    let (init_w, init_h) = default_editor_size::<S>();
    let instance = Lv2Instance::<S> {
        engine: Mutex::new(engine),
        audio_in: vec![std::ptr::null(); layout.inputs],
        audio_out: vec![std::ptr::null_mut(); layout.outputs],
        controls: vec![std::ptr::null(); layout.params],
        midi_in: std::ptr::null(),
        latency_out: std::ptr::null_mut(),
        midi_event: urid(MIDI_EVENT),
        chunk: urid(ATOM_CHUNK),
        serialize_key: urid(&serialize_key_uri(S::LV2_URI)),
        editor_size_key: urid(&editor_size_key_uri(S::LV2_URI)),
        editor_size: Arc::new(AtomicU64::new(pack_editor_size(init_w, init_h))),
        editor_size_restored_rev: Arc::new(AtomicU64::new(0)),
        layout,
        #[cfg(feature = "dev-telemetry")]
        _dev_telemetry: crate::dev_telemetry::register_spec::<S>(link.clone()),
        link,
    };
    Box::into_raw(Box::new(instance)) as *mut c_void
}

/// `LV2_Descriptor::connect_port`.
pub unsafe extern "C" fn connect_port<S: EffectSpec>(
    handle: *mut c_void,
    port: u32,
    data: *mut c_void,
) {
    let Some(inst) = (unsafe { (handle as *mut Lv2Instance<S>).as_mut() }) else {
        return;
    };
    let mut p = port as usize;
    let l = &inst.layout;
    if p < l.inputs {
        inst.audio_in[p] = data as *const f32;
        return;
    }
    p -= l.inputs;
    if p < l.outputs {
        inst.audio_out[p] = data as *mut f32;
        return;
    }
    p -= l.outputs;
    if p < l.params {
        inst.controls[p] = data as *const f32;
        return;
    }
    if Some(port) == l.midi {
        inst.midi_in = data as *const u8;
    } else if Some(port) == l.latency {
        inst.latency_out = data as *mut f32;
    }
}

/// `LV2_Descriptor::activate`.
pub unsafe extern "C" fn activate<S: EffectSpec>(handle: *mut c_void) {
    if let Some(inst) = unsafe { (handle as *mut Lv2Instance<S>).as_mut() }
        && let Ok(mut engine) = inst.engine.lock()
    {
        engine.reset();
    }
}

unsafe fn run_span<S: EffectSpec>(
    engine: &mut Engine<S>,
    inst_in: &[*const f32],
    inst_out: &[*mut f32],
    start: usize,
    end: usize,
) {
    let mut pos = start;
    while pos < end {
        let n = (end - pos).min(engine.max_block().max(1));
        for (ch, &src) in inst_in.iter().enumerate() {
            if let Some(dst) = engine.input_mut(ch) {
                if src.is_null() {
                    dst[..n].fill(0.0);
                } else {
                    for (i, d) in dst[..n].iter_mut().enumerate() {
                        *d = f64::from(unsafe { *src.add(pos + i) });
                    }
                }
            }
        }
        engine.run(n);
        for (ch, &dst) in inst_out.iter().enumerate() {
            if dst.is_null() {
                continue;
            }
            match engine.output(ch) {
                Some(src) => {
                    for (i, s) in src[..n].iter().enumerate() {
                        unsafe { *dst.add(pos + i) = *s as f32 };
                    }
                }
                None => {
                    for i in 0..n {
                        unsafe { *dst.add(pos + i) = 0.0 };
                    }
                }
            }
        }
        pos += n;
    }
}

/// Walks an `atom:Sequence` and yields `(frame, bytes)` for MIDI events.
unsafe fn for_each_midi(seq: *const u8, midi_type: u32, mut f: impl FnMut(usize, &[u8])) {
    if seq.is_null() || midi_type == 0 {
        return;
    }
    unsafe {
        let size = (seq as *const u32).read_unaligned() as usize;
        let body_end = 8 + size;
        let mut off = 16usize;
        while off + 16 <= body_end {
            let ev = seq.add(off);
            let frames = (ev as *const i64).read_unaligned();
            let ev_size = (ev.add(8) as *const u32).read_unaligned() as usize;
            let ev_type = (ev.add(12) as *const u32).read_unaligned();
            if ev_type == midi_type {
                let data = std::slice::from_raw_parts(ev.add(16), ev_size);
                f(frames.max(0) as usize, data);
            }
            off += 16 + ((ev_size + 7) & !7);
        }
    }
}

/// `LV2_Descriptor::run`.
pub unsafe extern "C" fn run<S: EffectSpec>(handle: *mut c_void, sample_count: u32) {
    #[cfg(feature = "inspector")]
    let _scope = crate::inspector::AudioScope::enter();
    let Some(inst) = (unsafe { (handle as *mut Lv2Instance<S>).as_mut() }) else {
        return;
    };
    let Ok(mut engine) = inst.engine.lock() else {
        return;
    };
    for (i, &ptr) in inst.controls.iter().enumerate() {
        if !ptr.is_null() {
            engine.set_param(i, f64::from(unsafe { *ptr }));
        }
    }
    let frames = sample_count as usize;
    let mut pos = 0usize;
    unsafe {
        for_each_midi(inst.midi_in, inst.midi_event, |at, bytes| {
            let at = at.min(frames);
            if at > pos {
                run_span(&mut engine, &inst.audio_in, &inst.audio_out, pos, at);
                pos = at;
            }
            engine.midi(bytes);
        });
        run_span(&mut engine, &inst.audio_in, &inst.audio_out, pos, frames);
    }
    if !inst.latency_out.is_null() {
        unsafe { *inst.latency_out = engine.latency_samples() as f32 };
    }
    engine.publish_telemetry();
}

/// `LV2_Descriptor::cleanup`.
pub unsafe extern "C" fn cleanup<S: EffectSpec>(handle: *mut c_void) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle as *mut Lv2Instance<S>) });
    }
}

unsafe extern "C" fn state_save<S: EffectSpec>(
    handle: *mut c_void,
    store: StoreFn,
    state: *mut c_void,
    _flags: u32,
    _features: *const *const Lv2Feature,
) -> u32 {
    let Some(inst) = (unsafe { (handle as *mut Lv2Instance<S>).as_ref() }) else {
        return STATE_ERR_UNKNOWN;
    };
    if S::HAS_SERIALIZE {
        if inst.serialize_key == 0 || inst.chunk == 0 {
            return STATE_ERR_NO_FEATURE;
        }
        let Ok(mut engine) = inst.engine.lock() else {
            return STATE_ERR_UNKNOWN;
        };
        let data = engine.save_custom_state();
        let rc = unsafe {
            store(
                state,
                inst.serialize_key,
                data.as_ptr() as *const c_void,
                data.len(),
                inst.chunk,
                STATE_IS_POD | STATE_IS_PORTABLE,
            )
        };
        if rc != STATE_SUCCESS {
            return rc;
        }
    }
    if S::UI_SIZES.is_some() {
        if inst.editor_size_key == 0 || inst.chunk == 0 {
            return STATE_ERR_NO_FEATURE;
        }
        let (w, h) = unpack_editor_size(inst.editor_size.load(Ordering::Acquire));
        let (w, h) = clamp_editor_size::<S>(w, h);
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&w.to_le_bytes());
        bytes[4..].copy_from_slice(&h.to_le_bytes());
        let rc = unsafe {
            store(
                state,
                inst.editor_size_key,
                bytes.as_ptr() as *const c_void,
                bytes.len(),
                inst.chunk,
                STATE_IS_POD | STATE_IS_PORTABLE,
            )
        };
        if rc != STATE_SUCCESS {
            return rc;
        }
    }
    STATE_SUCCESS
}

unsafe extern "C" fn state_restore<S: EffectSpec>(
    handle: *mut c_void,
    retrieve: RetrieveFn,
    state: *mut c_void,
    _flags: u32,
    _features: *const *const Lv2Feature,
) -> u32 {
    let Some(inst) = (unsafe { (handle as *mut Lv2Instance<S>).as_ref() }) else {
        return STATE_ERR_UNKNOWN;
    };
    if S::HAS_SERIALIZE && inst.serialize_key != 0 {
        let (mut size, mut ty, mut flags) = (0usize, 0u32, 0u32);
        let ptr = unsafe { retrieve(state, inst.serialize_key, &mut size, &mut ty, &mut flags) };
        if !ptr.is_null() {
            let data = unsafe { std::slice::from_raw_parts(ptr as *const u8, size) };
            if let Ok(mut engine) = inst.engine.lock() {
                engine.load_custom_state(data);
            }
        }
    }
    if S::UI_SIZES.is_some() {
        let next = if inst.editor_size_key != 0 {
            let (mut size, mut ty, mut flags) = (0usize, 0u32, 0u32);
            let ptr =
                unsafe { retrieve(state, inst.editor_size_key, &mut size, &mut ty, &mut flags) };
            if !ptr.is_null() && size == 8 {
                let data = unsafe { std::slice::from_raw_parts(ptr as *const u8, 8) };
                let w = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                let h = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
                if w > 0 && h > 0 {
                    clamp_editor_size::<S>(w, h)
                } else {
                    default_editor_size::<S>()
                }
            } else {
                default_editor_size::<S>()
            }
        } else {
            default_editor_size::<S>()
        };
        let packed = pack_editor_size(next.0, next.1);
        let prev = inst.editor_size.swap(packed, Ordering::AcqRel);
        if prev != packed {
            inst.editor_size_restored_rev.fetch_add(1, Ordering::AcqRel);
        }
    }
    STATE_SUCCESS
}

/// Returns the `state:interface` table for `S`.
pub fn state_interface<S: EffectSpec>() -> StateInterface {
    StateInterface {
        save: state_save::<S>,
        restore: state_restore::<S>,
    }
}

/// Builds the plug-in descriptor for `S` with a NUL-terminated `uri`.
pub fn descriptor<S: EffectSpec>(
    uri: &'static CStr,
    extension_data: unsafe extern "C" fn(*const c_char) -> *const c_void,
) -> Lv2Descriptor {
    Lv2Descriptor {
        uri: uri.as_ptr(),
        instantiate: instantiate::<S>,
        connect_port: connect_port::<S>,
        activate: Some(activate::<S>),
        run: run::<S>,
        deactivate: None,
        cleanup: cleanup::<S>,
        extension_data: Some(extension_data),
    }
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct HostResize {
    handle: *mut c_void,
    ui_resize: unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
}

// SAFETY: LV2 UI calls execute on the host's GUI thread.
unsafe impl Send for HostResize {}

struct Lv2Backend<S: EffectSpec> {
    editor_size: Arc<AtomicU64>,
    editor_size_restored_rev: Arc<AtomicU64>,
    seen_restored_rev: u64,
    current_live_size: (u32, u32),
    host_resize: Option<HostResize>,
    _spec: std::marker::PhantomData<S>,
}

impl<S: EffectSpec> PanelBackend for Lv2Backend<S> {
    fn drains_gestures(&self) -> bool {
        false
    }

    fn resize_min_size(&self) -> Option<(u32, u32)> {
        S::UI_SIZES.map(|_| MIN_EDITOR_SIZE)
    }

    fn request_resize(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        S::UI_SIZES?;
        let next = clamp_editor_size::<S>(width, height);
        if let Some(hr) = self.host_resize {
            let rc = unsafe { (hr.ui_resize)(hr.handle, next.0 as i32, next.1 as i32) };
            if rc != 0 {
                return None;
            }
        }
        self.current_live_size = next;
        self.editor_size
            .store(pack_editor_size(next.0, next.1), Ordering::Release);
        Some(next)
    }

    fn on_host_resize(&mut self, width: u32, height: u32) {
        if S::UI_SIZES.is_some() {
            let clamped = clamp_editor_size::<S>(width, height);
            self.current_live_size = clamped;
            self.editor_size
                .store(pack_editor_size(clamped.0, clamped.1), Ordering::Release);
        }
    }

    fn take_restored_size(&mut self) -> Option<(u32, u32)> {
        S::UI_SIZES?;
        let rev = self.editor_size_restored_rev.load(Ordering::Acquire);
        if rev == self.seen_restored_rev {
            return None;
        }
        self.seen_restored_rev = rev;
        let (w, h) = unpack_editor_size(self.editor_size.load(Ordering::Acquire));
        let next = clamp_editor_size::<S>(w, h);
        if next == self.current_live_size {
            return None;
        }
        if let Some(hr) = self.host_resize {
            let rc = unsafe { (hr.ui_resize)(hr.handle, next.0 as i32, next.1 as i32) };
            if rc != 0 {
                // Host rejected the resize: revert persisted size to the unchanged live container.
                self.editor_size.store(
                    pack_editor_size(self.current_live_size.0, self.current_live_size.1),
                    Ordering::Release,
                );
                return None;
            }
        }
        self.current_live_size = next;
        Some(next)
    }
}

/// One LV2 UI instance.
pub struct Lv2Ui<S: EffectSpec> {
    link: Arc<PanelLink>,
    write: Option<WriteFunction>,
    controller: *mut c_void,
    layout: PortLayout,
    editor_size: Arc<AtomicU64>,
    host_resize: Option<HostResize>,
    in_ui_resize: AtomicBool,
    #[cfg(feature = "gedk")]
    editor: Option<crate::gedk_editor::OfflineKitEditorHandle>,
    #[cfg(target_os = "macos")]
    container: *mut c_void,
    _spec: std::marker::PhantomData<S>,
}

#[cfg(target_os = "macos")]
mod cocoa {
    use std::ffi::{c_char, c_void};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSRect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
    }

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    pub unsafe fn new_view(w: u32, h: u32) -> *mut c_void {
        unsafe {
            let class = objc_getClass(c"NSView".as_ptr());
            let alloc: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let init: unsafe extern "C" fn(*mut c_void, *mut c_void, NSRect) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let obj = alloc(class, sel_registerName(c"alloc".as_ptr()));
            init(
                obj,
                sel_registerName(c"initWithFrame:".as_ptr()),
                NSRect {
                    x: 0.0,
                    y: 0.0,
                    w: f64::from(w),
                    h: f64::from(h),
                },
            )
        }
    }

    pub unsafe fn release(obj: *mut c_void) {
        if obj.is_null() {
            return;
        }
        unsafe {
            let send: unsafe extern "C" fn(*mut c_void, *mut c_void) =
                std::mem::transmute(objc_msgSend as *const ());
            send(obj, sel_registerName(c"release".as_ptr()));
        }
    }
}

fn parent_handle(data: *mut c_void) -> RawParentWindow {
    if cfg!(target_os = "macos") {
        RawParentWindow::AppKit(data)
    } else if cfg!(target_os = "windows") {
        RawParentWindow::Win32(data)
    } else {
        RawParentWindow::X11 {
            window: data as usize as u64,
            display: std::ptr::null_mut(),
        }
    }
}

fn native_view(handle: RawParentWindow) -> *mut c_void {
    match handle {
        RawParentWindow::AppKit(v) | RawParentWindow::Win32(v) => v,
        RawParentWindow::X11 { window, .. } => window as usize as *mut c_void,
        RawParentWindow::Wayland { surface, .. } => surface,
    }
}

/// `LV2UI_Descriptor::instantiate`.
pub unsafe extern "C" fn ui_instantiate<S: EffectSpec>(
    _descriptor: *const Lv2UiDescriptor,
    _plugin_uri: *const c_char,
    _bundle: *const c_char,
    write: Option<WriteFunction>,
    controller: *mut c_void,
    widget: *mut *mut c_void,
    features: *const *const Lv2Feature,
) -> *mut c_void {
    if S::UI_SIZE.is_none() && S::UI_SIZES.is_none() {
        return std::ptr::null_mut();
    }
    let (link, editor_size, editor_size_restored_rev) =
        match unsafe { find_feature(features, INSTANCE_ACCESS) } {
            Some(p) if !p.is_null() => {
                let inst = unsafe { &*(p as *const Lv2Instance<S>) };
                (
                    inst.link.clone(),
                    inst.editor_size.clone(),
                    inst.editor_size_restored_rev.clone(),
                )
            }
            _ => {
                let (dw, dh) = default_editor_size::<S>();
                (
                    new_link::<S>(),
                    Arc::new(AtomicU64::new(pack_editor_size(dw, dh))),
                    Arc::new(AtomicU64::new(0)),
                )
            }
        };
    let host_resize = unsafe { find_feature(features, UI_RESIZE) }
        .filter(|p| !p.is_null())
        .map(|p| {
            let r = unsafe { &*(p as *const ResizeInterface) };
            HostResize {
                handle: r.handle,
                ui_resize: r.ui_resize,
            }
        });
    let (w, h) = if S::UI_SIZES.is_some() {
        let (rw, rh) = unpack_editor_size(editor_size.load(Ordering::Acquire));
        clamp_editor_size::<S>(rw, rh)
    } else {
        default_editor_size::<S>()
    };
    #[allow(unused_mut)]
    let mut parent = unsafe { find_feature(features, UI_PARENT) }.filter(|p| !p.is_null());
    #[cfg(target_os = "macos")]
    let mut container = std::ptr::null_mut();
    #[cfg(target_os = "macos")]
    if parent.is_none() {
        container = unsafe { cocoa::new_view(w, h) };
        parent = Some(container).filter(|p| !p.is_null());
    }
    let Some(parent) = parent else {
        return std::ptr::null_mut();
    };
    let backend = Lv2Backend::<S> {
        editor_size: editor_size.clone(),
        editor_size_restored_rev: editor_size_restored_rev.clone(),
        seen_restored_rev: editor_size_restored_rev.load(Ordering::Acquire),
        current_live_size: (w, h),
        host_resize,
        _spec: std::marker::PhantomData,
    };
    #[cfg(feature = "gedk")]
    let editor = S::GEDK_PANEL.and_then(|spec| {
        let port = crate::gedk_editor::LinkPort::for_spec::<S>(link.clone());
        crate::gedk_editor::open_editor(
            parent_handle(parent),
            spec,
            link.clone(),
            port,
            backend,
            None,
        )
    });
    #[cfg(not(feature = "gedk"))]
    let _ = backend;
    if S::UI_SIZES.is_some()
        && let Some(hr) = host_resize
    {
        let _ = unsafe { (hr.ui_resize)(hr.handle, w as i32, h as i32) };
    }
    if !widget.is_null() {
        #[cfg(target_os = "macos")]
        let view = if container.is_null() {
            parent
        } else {
            container
        };
        #[cfg(not(target_os = "macos"))]
        let view = native_view(parent_handle(parent));
        unsafe { *widget = view };
    }
    let ui = Lv2Ui::<S> {
        link,
        write,
        controller,
        layout: PortLayout::of::<S>(),
        editor_size,
        host_resize,
        in_ui_resize: AtomicBool::new(false),
        #[cfg(feature = "gedk")]
        editor,
        #[cfg(target_os = "macos")]
        container,
        _spec: std::marker::PhantomData,
    };
    Box::into_raw(Box::new(ui)) as *mut c_void
}

/// `LV2UI_Descriptor::cleanup`.
pub unsafe extern "C" fn ui_cleanup<S: EffectSpec>(handle: *mut c_void) {
    if handle.is_null() {
        return;
    }
    #[allow(unused_mut)]
    let mut ui = unsafe { Box::from_raw(handle as *mut Lv2Ui<S>) };
    #[cfg(feature = "gedk")]
    ui.editor.take();
    #[cfg(target_os = "macos")]
    unsafe {
        cocoa::release(ui.container);
    }
}

/// `LV2UI_Descriptor::port_event`: mirrors host control values into the link.
pub unsafe extern "C" fn ui_port_event<S: EffectSpec>(
    handle: *mut c_void,
    port: u32,
    size: u32,
    format: u32,
    buffer: *const c_void,
) {
    let Some(ui) = (unsafe { (handle as *mut Lv2Ui<S>).as_ref() }) else {
        return;
    };
    if format != 0 || size != 4 || buffer.is_null() {
        return;
    }
    let first = ui.layout.control_port(0);
    if port >= first && ((port - first) as usize) < ui.layout.params {
        let value = unsafe { *(buffer as *const f32) };
        let idx = (port - first) as usize;
        ui.link.ack_panel_edits(idx);
        ui.link.set_param_from_host(idx, f64::from(value));
    }
}

/// `ui:idleInterface` callback: ticks the child view and forwards panel edits to the host.
pub unsafe extern "C" fn ui_idle<S: EffectSpec>(handle: *mut c_void) -> i32 {
    let Some(ui) = (unsafe { (handle as *mut Lv2Ui<S>).as_ref() }) else {
        return 1;
    };
    while let Some(event) = ui.link.gestures.pop() {
        if event.kind != GestureKind::Change {
            continue;
        }
        if let Some(write) = ui.write {
            let value = event.value as f32;
            let port = ui.layout.control_port(event.param as usize);
            unsafe {
                write(
                    ui.controller,
                    port,
                    4,
                    0,
                    &value as *const f32 as *const c_void,
                );
            }
        }
    }
    0
}

/// `ui:resize` extension callback: applies a host-requested size when `S::UI_SIZES.is_some()`.
pub unsafe extern "C" fn ui_resize<S: EffectSpec>(
    handle: *mut c_void,
    width: i32,
    height: i32,
) -> i32 {
    if S::UI_SIZES.is_none() || handle.is_null() || width <= 0 || height <= 0 {
        return 1;
    }
    let Some(ui) = (unsafe { (handle as *mut Lv2Ui<S>).as_ref() }) else {
        return 1;
    };
    let (w, h) = clamp_editor_size::<S>(width as u32, height as u32);
    ui.editor_size
        .store(pack_editor_size(w, h), Ordering::Release);
    if (w as i32 != width || h as i32 != height)
        && let Some(hr) = ui.host_resize
        && !ui.in_ui_resize.swap(true, Ordering::AcqRel)
    {
        let _ = unsafe { (hr.ui_resize)(hr.handle, w as i32, h as i32) };
        ui.in_ui_resize.store(false, Ordering::Release);
    }
    0
}

/// Returns the idle interface table for `S`.
pub fn idle_interface<S: EffectSpec>() -> IdleInterface {
    IdleInterface { idle: ui_idle::<S> }
}

/// Returns the `ui:resize` extension table for `S`.
pub fn resize_interface<S: EffectSpec>() -> ResizeInterface {
    ResizeInterface {
        handle: std::ptr::null_mut(),
        ui_resize: ui_resize::<S>,
    }
}

/// Builds the UI descriptor for `S`.
pub fn ui_descriptor<S: EffectSpec>(
    uri: &'static CStr,
    extension_data: unsafe extern "C" fn(*const c_char) -> *const c_void,
) -> Lv2UiDescriptor {
    Lv2UiDescriptor {
        uri: uri.as_ptr(),
        instantiate: ui_instantiate::<S>,
        cleanup: ui_cleanup::<S>,
        port_event: ui_port_event::<S>,
        extension_data: Some(extension_data),
    }
}

/// Wraps a descriptor so it can live in a `static`.
pub struct SyncCell<T>(pub T);
// SAFETY: descriptors hold only immutable pointers to `'static` data.
unsafe impl<T> Sync for SyncCell<T> {}
unsafe impl<T> Send for SyncCell<T> {}

/// Defines `lv2_descriptor` and `lv2ui_descriptor` for an [`EffectSpec`].
#[macro_export]
macro_rules! export_lv2 {
    ($spec:ty) => {
        #[doc(hidden)]
        mod __gedk_fx_lv2 {
            use super::*;
            use ::std::ffi::{CStr, CString, c_char, c_void};
            use ::std::sync::OnceLock;
            use $crate::EffectSpec as _;
            use $crate::lv2 as l;

            fn uri() -> &'static CStr {
                static URI: OnceLock<CString> = OnceLock::new();
                URI.get_or_init(|| CString::new(<$spec>::LV2_URI).unwrap_or_default())
            }

            fn ui_uri() -> &'static CStr {
                static URI: OnceLock<CString> = OnceLock::new();
                URI.get_or_init(|| {
                    CString::new(format!("{}#ui", <$spec>::LV2_URI)).unwrap_or_default()
                })
            }

            unsafe extern "C" fn extension_data(uri: *const c_char) -> *const c_void {
                static STATE: OnceLock<l::SyncCell<l::StateInterface>> = OnceLock::new();
                if uri.is_null() {
                    return ::std::ptr::null();
                }
                if unsafe { CStr::from_ptr(uri) } == l::STATE_INTERFACE {
                    let s = STATE.get_or_init(|| l::SyncCell(l::state_interface::<$spec>()));
                    return &s.0 as *const l::StateInterface as *const c_void;
                }
                ::std::ptr::null()
            }

            unsafe extern "C" fn ui_extension_data(uri: *const c_char) -> *const c_void {
                static IDLE: OnceLock<l::SyncCell<l::IdleInterface>> = OnceLock::new();
                static RESIZE: OnceLock<l::SyncCell<l::ResizeInterface>> = OnceLock::new();
                if uri.is_null() {
                    return ::std::ptr::null();
                }
                let requested = unsafe { CStr::from_ptr(uri) };
                if requested == l::UI_IDLE {
                    let s = IDLE.get_or_init(|| l::SyncCell(l::idle_interface::<$spec>()));
                    return &s.0 as *const l::IdleInterface as *const c_void;
                }
                if <$spec>::UI_SIZES.is_some() && requested == l::UI_RESIZE {
                    let s = RESIZE.get_or_init(|| l::SyncCell(l::resize_interface::<$spec>()));
                    return &s.0 as *const l::ResizeInterface as *const c_void;
                }
                ::std::ptr::null()
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn lv2_descriptor(index: u32) -> *const l::Lv2Descriptor {
                static DESC: OnceLock<l::SyncCell<l::Lv2Descriptor>> = OnceLock::new();
                if index != 0 {
                    return ::std::ptr::null();
                }
                let d =
                    DESC.get_or_init(|| l::SyncCell(l::descriptor::<$spec>(uri(), extension_data)));
                &d.0
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn lv2ui_descriptor(index: u32) -> *const l::Lv2UiDescriptor {
                static DESC: OnceLock<l::SyncCell<l::Lv2UiDescriptor>> = OnceLock::new();
                if index != 0 || (<$spec>::UI_SIZE.is_none() && <$spec>::UI_SIZES.is_none()) {
                    return ::std::ptr::null();
                }
                let d = DESC.get_or_init(|| {
                    l::SyncCell(l::ui_descriptor::<$spec>(ui_uri(), ui_extension_data))
                });
                &d.0
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{BusLayoutSpec, MidiIoConfig, ParamSpec};
    use crate::testing::{
        FakeNativeDsp, MidiEchoSpec, MonoSpec, PolySpec, SPEC_PARAMS, SidechainDsp, SidechainSpec,
        StatefulSpec,
    };

    struct StereoDsp;

    impl NativeDsp for StereoDsp {
        const NUM_INPUTS: usize = 2;
        const NUM_OUTPUTS: usize = 2;
        const NUM_PARAMS: usize = 2;
        const NUM_METERS: usize = 0;
        const NUM_DISPLAY_BUFFERS: usize = 0;
        const IS_INSTRUMENT: bool = false;

        fn new() -> Self {
            Self
        }
        fn set_voice_seed(&mut self, _: u32) {}
        fn init(&mut self, _: f64) {}
        fn reset(&mut self) {}
        fn set_param(&mut self, _: usize, _: f64) {}
        fn get_param(&self, _: usize) -> f64 {
            0.0
        }
        fn apply_sliders(&mut self) {}
        fn set_transport(&mut self, _: f64, _: i32, _: f64, _: f64, _: i32, _: i32) {}
        fn push_midi_short(&mut self, _: u32, _: u8, _: u8, _: u8) {}
        fn push_midi_sysex(&mut self, _: u32, _: &[u8]) {}
        fn drain_midi_out(&mut self, _: &mut dyn FnMut(u32, &[u8])) {}
        fn load_resource_bytes(&mut self, _: &str, _: &[u8]) {}
        fn load_audio_resource(&mut self, _: &str, _: usize, _: f64, _: &[f64]) {}
        fn set_gmem(&mut self, _: Option<Arc<Vec<std::sync::atomic::AtomicU64>>>) {}
        fn begin_block(&mut self, _: usize) {}
        fn process_sample(&mut self, _: &[f64], _: &mut [f64]) {}
        fn process_block(&mut self, _: &[&[f64]], _: &mut [&mut [f64]], _: usize) {}
        fn read_meter(&self, _: usize) -> f64 {
            0.0
        }
        fn write_meter(&mut self, _: usize, _: f64) {}
        fn display_buffer(&self, _: usize) -> &[f64] {
            &[]
        }
        fn pdc_delay(&self) -> f64 {
            0.0
        }
        fn ext_tail_size(&self) -> f64 {
            0.0
        }
        fn serialize_save(&mut self) -> Vec<f64> {
            Vec::new()
        }
        fn serialize_load(&mut self, _: &[f64]) {}
    }

    struct StereoLatencySpec;

    impl EffectSpec for StereoLatencySpec {
        type Dsp = StereoDsp;
        const NAME: &'static str = "Stereo Latency";
        const VENDOR: &'static str = "gedk";
        const VERSION: &'static str = "0.1.0";
        const DESCRIPTION: &'static str = "Stereo latency without MIDI";
        const CLAP_ID: &'static str = "test.stereo.latency";
        const LV2_URI: &'static str = "urn:test:stereo-latency";
        const VST3_CLASS_ID: [u8; 16] = *b"StereoLatTestV01";
        const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::stereo()];
        const PARAMS: &'static [ParamSpec] = SPEC_PARAMS;
        const LATENCY: u32 = 64;
    }

    struct SidechainMidiLatencySpec;

    impl EffectSpec for SidechainMidiLatencySpec {
        type Dsp = SidechainDsp;
        const NAME: &'static str = "Sidechain MIDI Latency";
        const VENDOR: &'static str = "gedk";
        const VERSION: &'static str = "0.1.0";
        const DESCRIPTION: &'static str = "Sidechain + MIDI + latency";
        const CLAP_ID: &'static str = "test.sidechain.midi.latency";
        const LV2_URI: &'static str = "urn:test:sidechain-midi-latency";
        const VST3_CLASS_ID: [u8; 16] = *b"SideMidiLatVst01";
        const BUS_LAYOUTS: &'static [BusLayoutSpec] = SidechainSpec::BUS_LAYOUTS;
        const PARAMS: &'static [ParamSpec] = SPEC_PARAMS;
        const MIDI_INPUT: MidiIoConfig = MidiIoConfig::Basic;
        const LATENCY: u32 = 128;
    }

    struct MonoNoMidiLatencySpec;

    impl EffectSpec for MonoNoMidiLatencySpec {
        type Dsp = FakeNativeDsp;
        const NAME: &'static str = "Mono Latency";
        const VENDOR: &'static str = "gedk";
        const VERSION: &'static str = "0.1.0";
        const DESCRIPTION: &'static str = "Mono latency without MIDI";
        const CLAP_ID: &'static str = "test.mono.latency";
        const LV2_URI: &'static str = "urn:test:mono-latency";
        const VST3_CLASS_ID: [u8; 16] = *b"MonoLatTestVst01";
        const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];
        const PARAMS: &'static [ParamSpec] = SPEC_PARAMS;
        const LATENCY: u32 = 16;
    }

    #[test]
    fn port_layout_with_midi_and_latency() {
        let layout = PortLayout::of::<PolySpec>();
        assert_eq!((layout.inputs, layout.outputs, layout.params), (1, 1, 2));
        assert_eq!(layout.control_port(0), 2);
        assert_eq!(layout.control_port(1), 3);
        assert_eq!(layout.midi, Some(4));
        assert_eq!(layout.latency, Some(5));
    }

    #[test]
    fn port_layout_without_latency() {
        let layout = PortLayout::of::<MonoSpec>();
        assert_eq!(layout.midi, Some(4));
        assert_eq!(layout.latency, None);
    }

    #[test]
    fn port_layout_without_midi_or_latency() {
        let layout = PortLayout::of::<StatefulSpec>();
        assert_eq!(layout.midi, None);
        assert_eq!(layout.latency, None);
        assert_eq!(layout.control_port(1), 3);
    }

    #[test]
    fn port_layout_derives_stereo_sidechain_midi_only_and_latency_combinations() {
        let stereo = PortLayout::of::<StereoLatencySpec>();
        assert_eq!((stereo.inputs, stereo.outputs, stereo.params), (2, 2, 2));
        assert_eq!(stereo.first_control, 4);
        assert_eq!(stereo.control_port(0), 4);
        assert_eq!(stereo.control_port(1), 5);
        assert_eq!(stereo.midi, None);
        assert_eq!(stereo.latency, Some(6));

        let sc = PortLayout::of::<SidechainSpec>();
        assert_eq!((sc.inputs, sc.outputs, sc.params), (4, 2, 0));
        assert_eq!(sc.first_control, 6);
        assert_eq!(sc.midi, None);
        assert_eq!(sc.latency, None);

        let sc_full = PortLayout::of::<SidechainMidiLatencySpec>();
        assert_eq!((sc_full.inputs, sc_full.outputs, sc_full.params), (4, 2, 2));
        assert_eq!(sc_full.first_control, 6);
        assert_eq!(sc_full.control_port(1), 7);
        assert_eq!(sc_full.midi, Some(8));
        assert_eq!(sc_full.latency, Some(9));

        let midi_only = PortLayout::of::<MidiEchoSpec>();
        assert_eq!(
            (midi_only.inputs, midi_only.outputs, midi_only.params),
            (0, 0, 0)
        );
        assert_eq!(midi_only.first_control, 0);
        assert_eq!(midi_only.midi, Some(0));
        assert_eq!(midi_only.latency, None);

        let mono_lat = PortLayout::of::<MonoNoMidiLatencySpec>();
        assert_eq!(mono_lat.first_control, 2);
        assert_eq!(mono_lat.midi, None);
        assert_eq!(mono_lat.latency, Some(4));
    }

    struct ResizableLv2Spec;

    impl EffectSpec for ResizableLv2Spec {
        type Dsp = FakeNativeDsp;
        const NAME: &'static str = "Resizable LV2";
        const VENDOR: &'static str = "gedk";
        const VERSION: &'static str = "0.1.0";
        const DESCRIPTION: &'static str = "Resizable PluginGrid LV2 test";
        const CLAP_ID: &'static str = "test.resizable.lv2";
        const LV2_URI: &'static str = "urn:test:resizable-lv2";
        const VST3_CLASS_ID: [u8; 16] = *b"ResizeLv2TestV01";
        const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];
        const PARAMS: &'static [ParamSpec] = SPEC_PARAMS;
        const UI_SIZE: Option<(u32, u32)> = Some((640, 420));
        const UI_SIZES: Option<gedk_fx_spec::PanelSizes> = Some(gedk_fx_spec::PanelSizes {
            sm: (240, 168),
            md: (640, 420),
            lg: (900, 540),
        });
    }

    struct FixedLv2Spec;

    impl EffectSpec for FixedLv2Spec {
        type Dsp = FakeNativeDsp;
        const NAME: &'static str = "Fixed LV2";
        const VENDOR: &'static str = "gedk";
        const VERSION: &'static str = "0.1.0";
        const DESCRIPTION: &'static str = "Fixed LV2 test";
        const CLAP_ID: &'static str = "test.fixed.lv2";
        const LV2_URI: &'static str = "urn:test:fixed-lv2";
        const VST3_CLASS_ID: [u8; 16] = *b"FixedLv2TestV001";
        const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];
        const PARAMS: &'static [ParamSpec] = SPEC_PARAMS;
        const UI_SIZE: Option<(u32, u32)> = Some((320, 120));
        const UI_SIZES: Option<gedk_fx_spec::PanelSizes> = None;
    }

    #[test]
    fn lv2_state_round_trips_and_clamps_resizable_editor_size() {
        use std::collections::HashMap;

        struct MapState {
            next: u32,
            by_uri: HashMap<String, u32>,
        }
        unsafe extern "C" fn map_uri(handle: *mut c_void, uri: *const c_char) -> u32 {
            let st = unsafe { &mut *(handle as *mut MapState) };
            let key = unsafe { CStr::from_ptr(uri) }
                .to_string_lossy()
                .into_owned();
            *st.by_uri.entry(key).or_insert_with(|| {
                st.next += 1;
                st.next
            })
        }

        struct StoreBag {
            entries: HashMap<u32, Vec<u8>>,
        }
        unsafe extern "C" fn store_fn(
            handle: *mut c_void,
            key: u32,
            value: *const c_void,
            size: usize,
            _ty: u32,
            _flags: u32,
        ) -> u32 {
            let bag = unsafe { &mut *(handle as *mut StoreBag) };
            let slice = unsafe { std::slice::from_raw_parts(value as *const u8, size) };
            bag.entries.insert(key, slice.to_vec());
            STATE_SUCCESS
        }
        unsafe extern "C" fn retrieve_fn(
            handle: *mut c_void,
            key: u32,
            size: *mut usize,
            _ty: *mut u32,
            _flags: *mut u32,
        ) -> *const c_void {
            let bag = unsafe { &*(handle as *const StoreBag) };
            match bag.entries.get(&key) {
                Some(buf) => {
                    unsafe { *size = buf.len() };
                    buf.as_ptr() as *const c_void
                }
                None => std::ptr::null(),
            }
        }

        let mut map_state = MapState {
            next: 0,
            by_uri: HashMap::new(),
        };
        let mut urid_map = UridMap {
            handle: &mut map_state as *mut MapState as *mut c_void,
            map: map_uri,
        };
        let feat = Lv2Feature {
            uri: URID_MAP.as_ptr(),
            data: &mut urid_map as *mut UridMap as *mut c_void,
        };
        let features = [&feat as *const Lv2Feature, std::ptr::null()];

        let raw_a = unsafe {
            instantiate::<ResizableLv2Spec>(
                std::ptr::null(),
                48_000.0,
                std::ptr::null(),
                features.as_ptr(),
            )
        };
        assert!(!raw_a.is_null());
        let inst_a = unsafe { &*(raw_a as *const Lv2Instance<ResizableLv2Spec>) };
        assert_eq!(
            unpack_editor_size(inst_a.editor_size.load(Ordering::Acquire)),
            (640, 420)
        );
        inst_a
            .editor_size
            .store(pack_editor_size(900, 540), Ordering::Release);

        let mut bag = StoreBag {
            entries: HashMap::new(),
        };
        let state_if = state_interface::<ResizableLv2Spec>();
        let rc = unsafe {
            (state_if.save)(
                raw_a,
                store_fn,
                &mut bag as *mut StoreBag as *mut c_void,
                0,
                std::ptr::null(),
            )
        };
        assert_eq!(rc, STATE_SUCCESS);

        // Restore into a second instance.
        let raw_b = unsafe {
            instantiate::<ResizableLv2Spec>(
                std::ptr::null(),
                48_000.0,
                std::ptr::null(),
                features.as_ptr(),
            )
        };
        let rc = unsafe {
            (state_if.restore)(
                raw_b,
                retrieve_fn,
                &mut bag as *mut StoreBag as *mut c_void,
                0,
                std::ptr::null(),
            )
        };
        assert_eq!(rc, STATE_SUCCESS);
        let inst_b = unsafe { &*(raw_b as *const Lv2Instance<ResizableLv2Spec>) };
        assert_eq!(
            unpack_editor_size(inst_b.editor_size.load(Ordering::Acquire)),
            (900, 540)
        );

        // Undersized state clamps to 480x320.
        let mut tiny = [0u8; 8];
        tiny[..4].copy_from_slice(&300u32.to_le_bytes());
        tiny[4..].copy_from_slice(&150u32.to_le_bytes());
        bag.entries.insert(inst_b.editor_size_key, tiny.to_vec());
        let rc = unsafe {
            (state_if.restore)(
                raw_b,
                retrieve_fn,
                &mut bag as *mut StoreBag as *mut c_void,
                0,
                std::ptr::null(),
            )
        };
        assert_eq!(rc, STATE_SUCCESS);
        assert_eq!(
            unpack_editor_size(inst_b.editor_size.load(Ordering::Acquire)),
            (480, 320)
        );

        // Fixed-size LV2 ui_resize rejects resize requests.
        assert_eq!(
            unsafe { ui_resize::<FixedLv2Spec>(std::ptr::null_mut(), 900, 540) },
            1
        );

        unsafe {
            cleanup::<ResizableLv2Spec>(raw_a);
            cleanup::<ResizableLv2Spec>(raw_b);
        }
    }
}
