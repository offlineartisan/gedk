//! Versioned C-ABI (`GedkDeviceEntryV1`) for runtime-loaded native gedk-fx devices.
//!
//! Plug-in / device libraries export [`gedk_fx_device_entry_v1`] via [`export_dynamic_abi!`]
//! with zero `libloading` dependency. Hosts load compiled `.dylib`/`.so`/`.dll` artifacts
//! through [`DynamicDevice::load`] (behind the `dynamic-abi-host` feature) or construct
//! an in-process [`DynamicDevice::from_entry`] directly, using it seamlessly as a
//! `Box<dyn Device>`.
//!
//! # The MIDI that a device drops
//!
//! A device has a fixed room for the MIDI of one span, and it drops a message that finds
//! none. The section "The MIDI of a block" of [`crate::engine`] holds the rules. Version 1
//! of this ABI has no field for the count of the dropped messages, so the count does not
//! reach the host:
//!
//! - [`MidiOutList::dropped`] of the host of a [`DynamicDevice`] counts the messages that
//!   the list of the host dropped. It does not count a message that the device dropped
//!   on its own side of the ABI.
//! - Before the room was fixed, the device kept such a message and allocated for it. Now
//!   the message is lost with no sign. It can be a NoteOff.
//! - The list of the device side of the ABI grows, so a device behind the ABI can still
//!   allocate on the audio thread.
//!
//! A host that must end its notes after a loss holds the device in process, as an
//! [`Engine`]. gedk issue #385 carries the count across the ABI.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fmt::Write as _;
#[cfg(feature = "dynamic-abi-host")]
use std::path::Path;
use std::sync::Arc;

use crate::device::Device;
use crate::engine::{
    Engine, MidiEvent, MidiEventData, MidiOutList, ParamChange, ProcessContext, RampCurve,
    TransportInfo, hex_decode, hex_encode, new_link,
};
use crate::json_fmt::{push_json_f64, push_json_str, push_kv_str};
use crate::link::{HostStateValue, PanelLink};
use crate::spec::{
    AudioBusSpec, EffectDescriptor, EffectSpec, MidiIoConfig, NativeDsp, OwnedAudioBusSpec,
    OwnedBusLayoutSpec, OwnedDisplaySpec, OwnedParamSpec, ParamKind, ParamScale, ResourceProvider,
};

const MAX_ABI_BUSES: usize = 16;
const MAX_ABI_CHANNELS: usize = 64;

/// Current C-ABI version for [`GedkDeviceEntryV1`].
pub const GEDK_FX_DEVICE_ABI_VERSION_1: u32 = 1;

/// Exported C symbol name for [`GedkDeviceEntryV1`].
pub const GEDK_FX_DEVICE_ENTRY_SYMBOL: &[u8] = b"gedk_fx_device_entry_v1\0";

/// C-ABI transport snapshot passed into `process_f64` / `process_f32`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct GedkTransportV1 {
    pub tempo: f64,
    pub play_state: i32,
    pub ts_num: i32,
    pub ts_denom: i32,
    pub play_position: f64,
    pub beat_position: f64,
}

impl From<TransportInfo> for GedkTransportV1 {
    fn from(t: TransportInfo) -> Self {
        Self {
            tempo: t.tempo,
            play_state: t.play_state,
            ts_num: t.ts_num,
            ts_denom: t.ts_denom,
            play_position: t.play_position,
            beat_position: t.beat_position,
        }
    }
}

impl From<GedkTransportV1> for TransportInfo {
    fn from(t: GedkTransportV1) -> Self {
        Self {
            tempo: t.tempo,
            play_state: t.play_state,
            play_position: t.play_position,
            beat_position: t.beat_position,
            ts_num: t.ts_num,
            ts_denom: t.ts_denom,
        }
    }
}

/// C-ABI sample-timed MIDI input message (short or SysEx).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GedkMidiEventV1 {
    pub sample_offset: u32,
    pub length: u32,
    pub data: *const u8,
}

/// Callback invoked for each sample-timed outgoing MIDI event.
pub type GedkMidiOutCallbackV1 =
    unsafe extern "C" fn(user_data: *mut c_void, sample_offset: u32, data: *const u8, length: u32);

/// C-ABI sample-accurate parameter change or ramp.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GedkParamChangeV1 {
    pub sample_offset: u32,
    pub param_index: u32,
    pub value: f64,
    pub ramp_samples: u32,
    /// `0` = linear, `1` = exponential.
    pub curve: u32,
}

impl From<ParamChange> for GedkParamChangeV1 {
    fn from(c: ParamChange) -> Self {
        Self {
            sample_offset: c.sample_offset,
            param_index: c.param_index as u32,
            value: c.value,
            ramp_samples: c.ramp_samples,
            curve: match c.curve {
                RampCurve::Linear => 0,
                RampCurve::Exponential => 1,
            },
        }
    }
}

impl From<GedkParamChangeV1> for ParamChange {
    fn from(c: GedkParamChangeV1) -> Self {
        Self {
            sample_offset: c.sample_offset,
            param_index: c.param_index as usize,
            value: c.value,
            ramp_samples: c.ramp_samples,
            curve: if c.curve == 1 {
                RampCurve::Exponential
            } else {
                RampCurve::Linear
            },
        }
    }
}

/// C-ABI read-only `f64` bus slice.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GedkBusSliceF64V1 {
    pub channels: *const *const f64,
    pub num_channels: u32,
}

/// C-ABI mutable `f64` bus slice.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GedkMutBusSliceF64V1 {
    pub channels: *const *mut f64,
    pub num_channels: u32,
}

/// C-ABI read-only `f32` bus slice.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GedkBusSliceF32V1 {
    pub channels: *const *const f32,
    pub num_channels: u32,
}

/// C-ABI mutable `f32` bus slice.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GedkMutBusSliceF32V1 {
    pub channels: *const *mut f32,
    pub num_channels: u32,
}

/// C-ABI multi-bus `f64` process block.
#[repr(C)]
pub struct GedkProcessBlockF64V1 {
    pub input_buses: *const GedkBusSliceF64V1,
    pub num_input_buses: u32,
    pub output_buses: *const GedkMutBusSliceF64V1,
    pub num_output_buses: u32,
    pub frames: u32,
    pub transport: GedkTransportV1,
    pub midi_in: *const GedkMidiEventV1,
    pub num_midi_in: u32,
    pub midi_out_cb: Option<GedkMidiOutCallbackV1>,
    pub midi_out_user_data: *mut c_void,
    pub param_changes: *const GedkParamChangeV1,
    pub num_param_changes: u32,
}

/// C-ABI multi-bus `f32` process block.
#[repr(C)]
pub struct GedkProcessBlockF32V1 {
    pub input_buses: *const GedkBusSliceF32V1,
    pub num_input_buses: u32,
    pub output_buses: *const GedkMutBusSliceF32V1,
    pub num_output_buses: u32,
    pub frames: u32,
    pub transport: GedkTransportV1,
    pub midi_in: *const GedkMidiEventV1,
    pub num_midi_in: u32,
    pub midi_out_cb: Option<GedkMidiOutCallbackV1>,
    pub midi_out_user_data: *mut c_void,
    pub param_changes: *const GedkParamChangeV1,
    pub num_param_changes: u32,
}

/// Discriminant for [`GedkPanelEventV1`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GedkPanelEventKindV1 {
    PointerDown = 0,
    PointerUp = 1,
    PointerMove = 2,
    Wheel = 3,
    KeyDown = 4,
    KeyUp = 5,
    Focus = 6,
    Resize = 7,
    TextInput = 8,
}

/// C-ABI panel input event for offscreen panel hosting.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GedkPanelEventV1 {
    pub kind: u32,
    pub x: f64,
    pub y: f64,
    pub delta_x: f64,
    pub delta_y: f64,
    pub button: u32,
    pub click_count: u8,
    pub modifiers: u32,
    pub key_code: u32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

/// Versioned C-ABI vtable exported by `gedk_fx_device_entry_v1`.
#[repr(C)]
pub struct GedkDeviceEntryV1 {
    pub abi_version: u32,
    pub struct_size: u32,
    pub descriptor_json: unsafe extern "C" fn(out_len: *mut usize) -> *const u8,
    pub create: unsafe extern "C" fn() -> *mut c_void,
    pub destroy: unsafe extern "C" fn(handle: *mut c_void),
    pub prepare: unsafe extern "C" fn(handle: *mut c_void, sample_rate: f64, max_block_size: u32),
    pub reset: unsafe extern "C" fn(handle: *mut c_void),
    pub process_f64: unsafe extern "C" fn(handle: *mut c_void, block: *mut GedkProcessBlockF64V1),
    pub process_f32: unsafe extern "C" fn(handle: *mut c_void, block: *mut GedkProcessBlockF32V1),
    pub get_param:
        unsafe extern "C" fn(handle: *mut c_void, index: u32, out_value: *mut f64) -> bool,
    pub set_param: unsafe extern "C" fn(handle: *mut c_void, index: u32, value: f64),
    pub schedule_param: unsafe extern "C" fn(handle: *mut c_void, change: GedkParamChangeV1),
    pub set_max_voices: unsafe extern "C" fn(handle: *mut c_void, voices: u32),
    pub max_voices: unsafe extern "C" fn(handle: *mut c_void) -> u32,
    pub latency_samples: unsafe extern "C" fn(handle: *mut c_void) -> u32,
    pub tail_samples: unsafe extern "C" fn(handle: *mut c_void) -> u32,
    pub save_state: unsafe extern "C" fn(handle: *mut c_void, dst: *mut u8, cap: usize) -> usize,
    pub load_state: unsafe extern "C" fn(handle: *mut c_void, data: *const u8, len: usize),
    pub read_meter:
        unsafe extern "C" fn(handle: *mut c_void, index: u32, out_value: *mut f64) -> bool,
    pub write_meter: unsafe extern "C" fn(handle: *mut c_void, index: u32, value: f64),
    pub display_buffer:
        unsafe extern "C" fn(handle: *mut c_void, index: u32, out_len: *mut usize) -> *const f64,
    pub panel_push_event:
        unsafe extern "C" fn(handle: *mut c_void, event: GedkPanelEventV1) -> bool,
    pub panel_render_rgba: unsafe extern "C" fn(
        handle: *mut c_void,
        scale: f64,
        dst: *mut u8,
        cap: usize,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> usize,
    pub panel_is_dirty: unsafe extern "C" fn(handle: *mut c_void) -> bool,
    pub panel_set_colourway: unsafe extern "C" fn(handle: *mut c_void, ptr: *const u8, len: usize),
    pub load_resource_bytes: unsafe extern "C" fn(
        handle: *mut c_void,
        name_ptr: *const u8,
        name_len: usize,
        data_ptr: *const u8,
        data_len: usize,
    ),
    pub load_audio_resource: unsafe extern "C" fn(
        handle: *mut c_void,
        name_ptr: *const u8,
        name_len: usize,
        channels: u32,
        sample_rate: f64,
        samples_ptr: *const f64,
        samples_len: usize,
    ),
}

// SAFETY: `GedkDeviceEntryV1` contains only version integers and function pointers.
unsafe impl Sync for GedkDeviceEntryV1 {}
unsafe impl Send for GedkDeviceEntryV1 {}

struct AbiEventScratch {
    midi_in: Vec<MidiEvent>,
    midi_out: MidiOutList,
    param_changes: Vec<ParamChange>,
}

impl AbiEventScratch {
    fn new() -> Self {
        Self {
            midi_in: Vec::with_capacity(256),
            // The list of the device side of the ABI. It grows past 256 events, as it did
            // before the list of a host had a fixed size. The callback of the host then
            // applies the room of the list of the host.
            midi_out: MidiOutList::growing(256),
            param_changes: Vec::with_capacity(64),
        }
    }
}

struct AbiEventsRef {
    transport: GedkTransportV1,
    midi_in: *const GedkMidiEventV1,
    num_midi_in: u32,
    midi_out_cb: Option<GedkMidiOutCallbackV1>,
    midi_out_user_data: *mut c_void,
    param_changes: *const GedkParamChangeV1,
    num_param_changes: u32,
}

struct F32Scratch {
    in_buses: Vec<Vec<Vec<f64>>>,
    out_buses: Vec<Vec<Vec<f64>>>,
    max_frames: usize,
}

impl F32Scratch {
    fn new() -> Self {
        Self {
            in_buses: Vec::new(),
            out_buses: Vec::new(),
            max_frames: 0,
        }
    }

    fn max_bus_channels<S: EffectSpec>() -> (Vec<usize>, Vec<usize>) {
        let mut in_bus_chs: Vec<usize> = Vec::new();
        let mut out_bus_chs: Vec<usize> = Vec::new();
        let bump = |dst: &mut Vec<usize>, idx: usize, ch: usize| {
            if idx >= MAX_ABI_BUSES {
                return;
            }
            if dst.len() <= idx {
                dst.resize(idx + 1, 0);
            }
            dst[idx] = dst[idx].max(ch.min(MAX_ABI_CHANNELS));
        };

        for layout in S::BUS_LAYOUTS {
            let mut in_idx = 0usize;
            if layout.main_input_channels > 0 {
                bump(&mut in_bus_chs, in_idx, layout.main_input_channels as usize);
                in_idx += 1;
            }
            for aux in layout.aux_inputs {
                bump(&mut in_bus_chs, in_idx, aux.channels as usize);
                in_idx += 1;
            }

            let mut out_idx = 0usize;
            if layout.main_output_channels > 0 {
                bump(
                    &mut out_bus_chs,
                    out_idx,
                    layout.main_output_channels as usize,
                );
                out_idx += 1;
            }
            for aux in layout.aux_outputs {
                bump(&mut out_bus_chs, out_idx, aux.channels as usize);
                out_idx += 1;
            }
        }

        if S::Dsp::NUM_INPUTS > 0 {
            bump(&mut in_bus_chs, 0, S::Dsp::NUM_INPUTS);
        }
        if S::Dsp::NUM_OUTPUTS > 0 {
            bump(&mut out_bus_chs, 0, S::Dsp::NUM_OUTPUTS);
        }
        (in_bus_chs, out_bus_chs)
    }

    fn prepare<S: EffectSpec>(&mut self, max_block: usize) {
        let frames = max_block.max(1);
        let (in_bus_chs, out_bus_chs) = Self::max_bus_channels::<S>();

        self.in_buses.resize_with(in_bus_chs.len(), Vec::new);
        for (bi, &nch) in in_bus_chs.iter().enumerate() {
            self.in_buses[bi].resize_with(nch, Vec::new);
            for ch in &mut self.in_buses[bi] {
                if ch.len() < frames {
                    ch.resize(frames, 0.0);
                }
            }
        }

        self.out_buses.resize_with(out_bus_chs.len(), Vec::new);
        for (bi, &nch) in out_bus_chs.iter().enumerate() {
            self.out_buses[bi].resize_with(nch, Vec::new);
            for ch in &mut self.out_buses[bi] {
                if ch.len() < frames {
                    ch.resize(frames, 0.0);
                }
            }
        }
        self.max_frames = self.max_frames.max(frames);
    }
}

struct AbiInstance<S: EffectSpec> {
    engine: Engine<S>,
    link: Arc<PanelLink>,
    f32_scratch: F32Scratch,
    events: AbiEventScratch,
}

unsafe extern "C" fn abi_create<S: EffectSpec>() -> *mut c_void {
    let link = new_link::<S>();
    let engine = Engine::<S>::new(link.clone());
    let inst = AbiInstance::<S> {
        engine,
        link,
        f32_scratch: F32Scratch::new(),
        events: AbiEventScratch::new(),
    };
    Box::into_raw(Box::new(inst)) as *mut c_void
}

unsafe extern "C" fn abi_destroy<S: EffectSpec>(handle: *mut c_void) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle as *mut AbiInstance<S>) });
    }
}

unsafe extern "C" fn abi_prepare<S: EffectSpec>(
    handle: *mut c_void,
    sample_rate: f64,
    max_block_size: u32,
) {
    if let Some(inst) = unsafe { (handle as *mut AbiInstance<S>).as_mut() } {
        inst.engine.prepare(sample_rate, max_block_size as usize);
        inst.f32_scratch.prepare::<S>(max_block_size as usize);
    }
}

unsafe extern "C" fn abi_reset<S: EffectSpec>(handle: *mut c_void) {
    if let Some(inst) = unsafe { (handle as *mut AbiInstance<S>).as_mut() } {
        inst.engine.reset();
    }
}

unsafe fn collect_abi_events(events: &AbiEventsRef, scratch: &mut AbiEventScratch) {
    scratch.midi_in.clear();
    if !events.midi_in.is_null() && events.num_midi_in > 0 {
        let slice =
            unsafe { std::slice::from_raw_parts(events.midi_in, events.num_midi_in as usize) };
        for ev in slice {
            if !ev.data.is_null() && ev.length > 0 {
                let bytes = unsafe { std::slice::from_raw_parts(ev.data, ev.length as usize) };
                if let Some(parsed) = MidiEvent::from_raw(ev.sample_offset, bytes) {
                    scratch.midi_in.push(parsed);
                }
            }
        }
    }
    scratch.param_changes.clear();
    if !events.param_changes.is_null() && events.num_param_changes > 0 {
        let slice = unsafe {
            std::slice::from_raw_parts(events.param_changes, events.num_param_changes as usize)
        };
        for &c in slice {
            scratch.param_changes.push(c.into());
        }
    }
}

struct AbiProcessBuses<'a> {
    in_ch_storage: &'a [&'a [f64]; MAX_ABI_CHANNELS],
    in_bus_ranges: &'a [(usize, usize); MAX_ABI_BUSES],
    n_in_buses: usize,
    out_ch_storage: [&'a mut [f64]; MAX_ABI_CHANNELS],
    out_bus_lens: &'a [usize; MAX_ABI_BUSES],
    n_out_buses: usize,
    out_cursor: usize,
    frames: usize,
}

unsafe fn run_abi_process<S: EffectSpec>(
    engine: &mut Engine<S>,
    scratch: &mut AbiEventScratch,
    mut buses: AbiProcessBuses<'_>,
    events: AbiEventsRef,
) {
    unsafe { collect_abi_events(&events, scratch) };

    let mut in_bus_slices: [&[&[f64]]; MAX_ABI_BUSES] = [&[]; MAX_ABI_BUSES];
    for (bi, &(start, end)) in buses.in_bus_ranges[..buses.n_in_buses].iter().enumerate() {
        in_bus_slices[bi] = &buses.in_ch_storage[start..end];
    }

    let mut out_reborrowed: [&mut [f64]; MAX_ABI_CHANNELS] =
        buses.out_ch_storage.each_mut().map(|s| &mut **s);
    let mut out_bus_slices: [&mut [&mut [f64]]; MAX_ABI_BUSES] =
        std::array::from_fn(|_| &mut [][..]);
    let mut rest = &mut out_reborrowed[..buses.out_cursor];
    for (bi, &len) in buses.out_bus_lens[..buses.n_out_buses].iter().enumerate() {
        let (head, tail) = rest.split_at_mut(len);
        out_bus_slices[bi] = head;
        rest = tail;
    }

    scratch.midi_out.clear();
    let mut ctx = ProcessContext {
        input_buses: &in_bus_slices[..buses.n_in_buses],
        output_buses: &mut out_bus_slices[..buses.n_out_buses],
        frames: buses.frames,
        transport: events.transport.into(),
        midi_in: &scratch.midi_in,
        midi_out: &mut scratch.midi_out,
        param_changes: &scratch.param_changes,
    };
    engine.process_buses(&mut ctx);

    if let Some(cb) = events.midi_out_cb {
        for ev in &scratch.midi_out {
            unsafe {
                cb(
                    events.midi_out_user_data,
                    ev.sample_offset,
                    ev.bytes.as_ptr(),
                    ev.bytes.len() as u32,
                );
            }
        }
    }
}

unsafe extern "C" fn abi_process_f64<S: EffectSpec>(
    handle: *mut c_void,
    block: *mut GedkProcessBlockF64V1,
) {
    let (Some(inst), Some(blk)) = (
        unsafe { (handle as *mut AbiInstance<S>).as_mut() },
        unsafe { block.as_mut() },
    ) else {
        return;
    };
    let frames = blk.frames as usize;
    if frames == 0 {
        return;
    }

    let n_in_buses = (blk.num_input_buses as usize).min(MAX_ABI_BUSES);
    let mut in_ch_storage: [&[f64]; MAX_ABI_CHANNELS] = [&[]; MAX_ABI_CHANNELS];
    let mut in_bus_ranges = [(0usize, 0usize); MAX_ABI_BUSES];
    let mut in_cursor = 0usize;
    if !blk.input_buses.is_null() && n_in_buses > 0 {
        let buses = unsafe { std::slice::from_raw_parts(blk.input_buses, n_in_buses) };
        for (bi, b) in buses.iter().enumerate() {
            let start = in_cursor;
            if !b.channels.is_null() && b.num_channels > 0 {
                let ptrs =
                    unsafe { std::slice::from_raw_parts(b.channels, b.num_channels as usize) };
                for &p in ptrs {
                    if !p.is_null() && in_cursor < MAX_ABI_CHANNELS {
                        in_ch_storage[in_cursor] = unsafe { std::slice::from_raw_parts(p, frames) };
                        in_cursor += 1;
                    }
                }
            }
            in_bus_ranges[bi] = (start, in_cursor);
        }
    }

    let n_out_buses = (blk.num_output_buses as usize).min(MAX_ABI_BUSES);
    let mut out_ch_storage: [&mut [f64]; MAX_ABI_CHANNELS] = std::array::from_fn(|_| &mut [][..]);
    let mut out_bus_lens = [0usize; MAX_ABI_BUSES];
    let mut out_cursor = 0usize;
    if !blk.output_buses.is_null() && n_out_buses > 0 {
        let buses = unsafe { std::slice::from_raw_parts(blk.output_buses, n_out_buses) };
        for (bi, b) in buses.iter().enumerate() {
            let start = out_cursor;
            if !b.channels.is_null() && b.num_channels > 0 {
                let ptrs =
                    unsafe { std::slice::from_raw_parts(b.channels, b.num_channels as usize) };
                for &p in ptrs {
                    if !p.is_null() && out_cursor < MAX_ABI_CHANNELS {
                        out_ch_storage[out_cursor] =
                            unsafe { std::slice::from_raw_parts_mut(p, frames) };
                        out_cursor += 1;
                    }
                }
            }
            out_bus_lens[bi] = out_cursor - start;
        }
    }

    unsafe {
        run_abi_process(
            &mut inst.engine,
            &mut inst.events,
            AbiProcessBuses {
                in_ch_storage: &in_ch_storage,
                in_bus_ranges: &in_bus_ranges,
                n_in_buses,
                out_ch_storage,
                out_bus_lens: &out_bus_lens,
                n_out_buses,
                out_cursor,
                frames,
            },
            AbiEventsRef {
                transport: blk.transport,
                midi_in: blk.midi_in,
                num_midi_in: blk.num_midi_in,
                midi_out_cb: blk.midi_out_cb,
                midi_out_user_data: blk.midi_out_user_data,
                param_changes: blk.param_changes,
                num_param_changes: blk.num_param_changes,
            },
        );
    }
}

unsafe extern "C" fn abi_process_f32<S: EffectSpec>(
    handle: *mut c_void,
    block: *mut GedkProcessBlockF32V1,
) {
    let (Some(inst), Some(blk)) = (
        unsafe { (handle as *mut AbiInstance<S>).as_mut() },
        unsafe { block.as_mut() },
    ) else {
        return;
    };
    let req_frames = blk.frames as usize;
    if req_frames == 0 {
        return;
    }
    // Clamp strictly within pre-allocated scratch capacity so `abi_process_f32`
    // never allocates on the audio thread.
    let frames = req_frames.min(inst.f32_scratch.max_frames);
    let total_out_buses = (blk.num_output_buses as usize).min(MAX_ABI_BUSES);
    if frames == 0 {
        if !blk.output_buses.is_null() && total_out_buses > 0 {
            let buses = unsafe { std::slice::from_raw_parts(blk.output_buses, total_out_buses) };
            for b in buses {
                if !b.channels.is_null() && b.num_channels > 0 {
                    let ptrs =
                        unsafe { std::slice::from_raw_parts(b.channels, b.num_channels as usize) };
                    for &p in ptrs {
                        if !p.is_null() {
                            unsafe { std::slice::from_raw_parts_mut(p, req_frames).fill(0.0) };
                        }
                    }
                }
            }
        }
        return;
    }

    let n_in_buses = (blk.num_input_buses as usize)
        .min(MAX_ABI_BUSES)
        .min(inst.f32_scratch.in_buses.len());
    let mut in_bus_counts = [0usize; MAX_ABI_BUSES];
    if !blk.input_buses.is_null() && n_in_buses > 0 {
        let buses = unsafe { std::slice::from_raw_parts(blk.input_buses, n_in_buses) };
        for (bi, b) in buses.iter().enumerate() {
            let nch = (b.num_channels as usize).min(inst.f32_scratch.in_buses[bi].len());
            in_bus_counts[bi] = nch;
            if !b.channels.is_null() && nch > 0 {
                let ptrs = unsafe { std::slice::from_raw_parts(b.channels, nch) };
                for (ci, &p) in ptrs.iter().enumerate() {
                    let dst = &mut inst.f32_scratch.in_buses[bi][ci][..frames];
                    if p.is_null() {
                        dst.fill(0.0);
                    } else {
                        let src = unsafe { std::slice::from_raw_parts(p, frames) };
                        for (d, &s) in dst.iter_mut().zip(src) {
                            *d = f64::from(s);
                        }
                    }
                }
            } else {
                for ch in inst.f32_scratch.in_buses[bi].iter_mut().take(nch) {
                    ch[..frames].fill(0.0);
                }
            }
        }
    }

    let n_out_buses = total_out_buses.min(inst.f32_scratch.out_buses.len());
    let mut out_bus_counts = [0usize; MAX_ABI_BUSES];
    if !blk.output_buses.is_null() && n_out_buses > 0 {
        let buses = unsafe { std::slice::from_raw_parts(blk.output_buses, n_out_buses) };
        for (bi, b) in buses.iter().enumerate() {
            let nch = (b.num_channels as usize).min(inst.f32_scratch.out_buses[bi].len());
            out_bus_counts[bi] = nch;
            for ch in inst.f32_scratch.out_buses[bi].iter_mut().take(nch) {
                ch[..frames].fill(0.0);
            }
        }
    }

    let mut in_ch_storage: [&[f64]; MAX_ABI_CHANNELS] = [&[]; MAX_ABI_CHANNELS];
    let mut in_bus_ranges = [(0usize, 0usize); MAX_ABI_BUSES];
    let mut in_cursor = 0usize;
    for (bi, bus) in inst.f32_scratch.in_buses[..n_in_buses].iter().enumerate() {
        let start = in_cursor;
        for ch in bus.iter().take(in_bus_counts[bi]) {
            if in_cursor < MAX_ABI_CHANNELS {
                in_ch_storage[in_cursor] = &ch[..frames];
                in_cursor += 1;
            }
        }
        in_bus_ranges[bi] = (start, in_cursor);
    }

    let mut out_ch_storage: [&mut [f64]; MAX_ABI_CHANNELS] = std::array::from_fn(|_| &mut [][..]);
    let mut out_bus_lens = [0usize; MAX_ABI_BUSES];
    let mut out_cursor = 0usize;
    for (bi, bus) in inst.f32_scratch.out_buses[..n_out_buses]
        .iter_mut()
        .enumerate()
    {
        let start = out_cursor;
        for ch in bus.iter_mut().take(out_bus_counts[bi]) {
            if out_cursor < MAX_ABI_CHANNELS {
                out_ch_storage[out_cursor] = &mut ch[..frames];
                out_cursor += 1;
            }
        }
        out_bus_lens[bi] = out_cursor - start;
    }

    unsafe {
        run_abi_process(
            &mut inst.engine,
            &mut inst.events,
            AbiProcessBuses {
                in_ch_storage: &in_ch_storage,
                in_bus_ranges: &in_bus_ranges,
                n_in_buses,
                out_ch_storage,
                out_bus_lens: &out_bus_lens,
                n_out_buses,
                out_cursor,
                frames,
            },
            AbiEventsRef {
                transport: blk.transport,
                midi_in: blk.midi_in,
                num_midi_in: blk.num_midi_in,
                midi_out_cb: blk.midi_out_cb,
                midi_out_user_data: blk.midi_out_user_data,
                param_changes: blk.param_changes,
                num_param_changes: blk.num_param_changes,
            },
        );
    }

    if !blk.output_buses.is_null() && total_out_buses > 0 {
        let buses = unsafe { std::slice::from_raw_parts(blk.output_buses, total_out_buses) };
        for (bi, b) in buses.iter().enumerate() {
            let host_nch = b.num_channels as usize;
            if b.channels.is_null() || host_nch == 0 {
                continue;
            }
            let ptrs = unsafe { std::slice::from_raw_parts(b.channels, host_nch) };
            let rendered_nch = if bi < n_out_buses {
                out_bus_counts[bi]
            } else {
                0
            };
            for (ci, &p) in ptrs.iter().enumerate() {
                if p.is_null() {
                    continue;
                }
                let dst = unsafe { std::slice::from_raw_parts_mut(p, req_frames) };
                if ci < rendered_nch {
                    for (d, &s) in dst[..frames]
                        .iter_mut()
                        .zip(&inst.f32_scratch.out_buses[bi][ci][..frames])
                    {
                        *d = s as f32;
                    }
                    if frames < req_frames {
                        dst[frames..req_frames].fill(0.0);
                    }
                } else {
                    dst.fill(0.0);
                }
            }
        }
    }
}

unsafe extern "C" fn abi_get_param<S: EffectSpec>(
    handle: *mut c_void,
    index: u32,
    out_value: *mut f64,
) -> bool {
    let Some(inst) = (unsafe { (handle as *mut AbiInstance<S>).as_ref() }) else {
        return false;
    };
    match inst.engine.param(index as usize) {
        Some(v) if !out_value.is_null() => {
            unsafe { *out_value = v };
            true
        }
        _ => false,
    }
}

unsafe extern "C" fn abi_set_param<S: EffectSpec>(handle: *mut c_void, index: u32, value: f64) {
    if let Some(inst) = unsafe { (handle as *mut AbiInstance<S>).as_mut() } {
        inst.engine.set_param(index as usize, value);
    }
}

unsafe extern "C" fn abi_schedule_param<S: EffectSpec>(
    handle: *mut c_void,
    change: GedkParamChangeV1,
) {
    if let Some(inst) = unsafe { (handle as *mut AbiInstance<S>).as_mut() } {
        inst.engine.schedule_param(change.into());
    }
}

unsafe extern "C" fn abi_set_max_voices<S: EffectSpec>(handle: *mut c_void, voices: u32) {
    if let Some(inst) = unsafe { (handle as *mut AbiInstance<S>).as_mut() } {
        inst.engine.set_max_voices(voices as usize);
    }
}

unsafe extern "C" fn abi_max_voices<S: EffectSpec>(handle: *mut c_void) -> u32 {
    unsafe { (handle as *mut AbiInstance<S>).as_ref() }
        .map_or(0, |inst| inst.engine.max_voices() as u32)
}

unsafe extern "C" fn abi_latency_samples<S: EffectSpec>(handle: *mut c_void) -> u32 {
    unsafe { (handle as *mut AbiInstance<S>).as_ref() }
        .map_or(0, |inst| inst.engine.latency_samples())
}

unsafe extern "C" fn abi_tail_samples<S: EffectSpec>(handle: *mut c_void) -> u32 {
    unsafe { (handle as *mut AbiInstance<S>).as_ref() }.map_or(0, |inst| inst.engine.tail_samples())
}

unsafe extern "C" fn abi_save_state<S: EffectSpec>(
    handle: *mut c_void,
    dst: *mut u8,
    cap: usize,
) -> usize {
    let Some(inst) = (unsafe { (handle as *mut AbiInstance<S>).as_mut() }) else {
        return 0;
    };
    let bytes = inst.engine.save_custom_state();
    if !dst.is_null() && cap >= bytes.len() {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
    }
    bytes.len()
}

unsafe extern "C" fn abi_load_state<S: EffectSpec>(
    handle: *mut c_void,
    data: *const u8,
    len: usize,
) {
    let Some(inst) = (unsafe { (handle as *mut AbiInstance<S>).as_mut() }) else {
        return;
    };
    if data.is_null() && len > 0 {
        return;
    }
    let slice = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    inst.engine.load_custom_state(slice);
}

unsafe extern "C" fn abi_read_meter<S: EffectSpec>(
    handle: *mut c_void,
    index: u32,
    out_value: *mut f64,
) -> bool {
    let Some(inst) = (unsafe { (handle as *mut AbiInstance<S>).as_ref() }) else {
        return false;
    };
    match inst.engine.read_meter(index as usize) {
        Some(v) if !out_value.is_null() => {
            unsafe { *out_value = v };
            true
        }
        _ => false,
    }
}

unsafe extern "C" fn abi_write_meter<S: EffectSpec>(handle: *mut c_void, index: u32, value: f64) {
    if let Some(inst) = unsafe { (handle as *mut AbiInstance<S>).as_mut() } {
        inst.engine.write_meter(index as usize, value);
    }
}

unsafe extern "C" fn abi_display_buffer<S: EffectSpec>(
    handle: *mut c_void,
    index: u32,
    out_len: *mut usize,
) -> *const f64 {
    let Some(inst) = (unsafe { (handle as *mut AbiInstance<S>).as_ref() }) else {
        if !out_len.is_null() {
            unsafe { *out_len = 0 };
        }
        return std::ptr::null();
    };
    let slice = inst.engine.display_buffer(index as usize);
    if !out_len.is_null() {
        unsafe { *out_len = slice.len() };
    }
    slice.as_ptr()
}

unsafe extern "C" fn abi_panel_push_event<S: EffectSpec>(
    _handle: *mut c_void,
    _event: GedkPanelEventV1,
) -> bool {
    false
}

unsafe extern "C" fn abi_panel_render_rgba<S: EffectSpec>(
    _handle: *mut c_void,
    _scale: f64,
    _dst: *mut u8,
    _cap: usize,
    _out_w: *mut u32,
    _out_h: *mut u32,
) -> usize {
    0
}

unsafe extern "C" fn abi_panel_is_dirty<S: EffectSpec>(handle: *mut c_void) -> bool {
    let Some(inst) = (unsafe { (handle as *const AbiInstance<S>).as_ref() }) else {
        return false;
    };
    inst.link.is_panel_dirty()
}

fn parse_hex_rgba(s: &str) -> Option<(u8, u8, u8, u8)> {
    let hex = s.strip_prefix('#')?;
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((r, g, b, 255))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some((r, g, b, a))
        }
        _ => None,
    }
}

fn split_abi_theme_entries(payload: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = payload.as_bytes();
    // First segment is the colourway name, terminated by the first raw `;`.
    let mut pos = match payload.find(';') {
        Some(idx) => {
            out.push(&payload[..idx]);
            idx + 1
        }
        None => {
            out.push(payload);
            return out;
        }
    };
    // Subsequent segments are `key=value`. Scope quote/escape-aware `;` scanning
    // strictly to `font_features` so apostrophes in font family names (for example
    // `font_ui=O'Brien Mono;...`) never swallow following entries.
    while pos <= bytes.len() {
        let rest = &payload[pos..];
        let next_semi = rest.find(';');
        let next_eq = rest.find('=');
        let is_font_features = match (next_eq, next_semi) {
            (Some(eq), Some(semi)) if eq < semi => {
                let key = rest[..eq].trim();
                key.eq_ignore_ascii_case("font_features")
                    || key.eq_ignore_ascii_case("font-features")
            }
            (Some(eq), None) => {
                let key = rest[..eq].trim();
                key.eq_ignore_ascii_case("font_features")
                    || key.eq_ignore_ascii_case("font-features")
            }
            _ => false,
        };
        if is_font_features {
            let eq = next_eq.expect("checked Some above");
            let mut quote: Option<u8> = None;
            let mut escaped = false;
            let mut end = bytes.len();
            for (offset, &b) in bytes[(pos + eq + 1)..].iter().enumerate() {
                match quote {
                    Some(_) if escaped => escaped = false,
                    Some(_) if b == b'\\' => escaped = true,
                    Some(q) if b == q => quote = None,
                    Some(_) => {}
                    None if b == b'\'' || b == b'"' => quote = Some(b),
                    None if b == b';' => {
                        end = pos + eq + 1 + offset;
                        break;
                    }
                    None => {}
                }
            }
            out.push(&payload[pos..end]);
            if end == bytes.len() {
                break;
            }
            pos = end + 1;
        } else if let Some(semi) = next_semi {
            out.push(&rest[..semi]);
            pos += semi + 1;
        } else {
            out.push(rest);
            break;
        }
    }
    out
}

unsafe extern "C" fn abi_panel_set_colourway<S: EffectSpec>(
    handle: *mut c_void,
    ptr: *const u8,
    len: usize,
) {
    let Some(inst) = (unsafe { (handle as *const AbiInstance<S>).as_ref() }) else {
        return;
    };
    if ptr.is_null() || len == 0 {
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    if let Ok(payload) = std::str::from_utf8(bytes) {
        let mut parts = split_abi_theme_entries(payload).into_iter();
        let colourway = parts
            .next()
            .filter(|name| !name.is_empty())
            .map(ToString::to_string);
        let mut tokens = BTreeMap::new();
        for entry in parts {
            if let Some((key, val)) = entry.split_once('=') {
                let value = if let Some((r, g, b, a)) = parse_hex_rgba(val) {
                    HostStateValue::Color { r, g, b, a }
                } else {
                    HostStateValue::String(val.to_string())
                };
                tokens.insert(key.to_string(), value);
            }
        }
        inst.link.replace_theme_state(colourway, tokens);
    }
}

unsafe extern "C" fn abi_load_resource_bytes<S: EffectSpec>(
    handle: *mut c_void,
    name_ptr: *const u8,
    name_len: usize,
    data_ptr: *const u8,
    data_len: usize,
) {
    let Some(inst) = (unsafe { (handle as *mut AbiInstance<S>).as_mut() }) else {
        return;
    };
    if name_ptr.is_null() || name_len == 0 || (data_ptr.is_null() && data_len > 0) {
        return;
    }
    let name_bytes = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = std::str::from_utf8(name_bytes) else {
        return;
    };
    let data = if data_len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data_ptr, data_len) }
    };
    inst.engine.load_resource_bytes(name, data);
}

unsafe extern "C" fn abi_load_audio_resource<S: EffectSpec>(
    handle: *mut c_void,
    name_ptr: *const u8,
    name_len: usize,
    channels: u32,
    sample_rate: f64,
    samples_ptr: *const f64,
    samples_len: usize,
) {
    let Some(inst) = (unsafe { (handle as *mut AbiInstance<S>).as_mut() }) else {
        return;
    };
    if name_ptr.is_null() || name_len == 0 || (samples_ptr.is_null() && samples_len > 0) {
        return;
    }
    let name_bytes = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = std::str::from_utf8(name_bytes) else {
        return;
    };
    let samples = if samples_len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(samples_ptr, samples_len) }
    };
    inst.engine
        .load_audio_resource(name, channels as usize, sample_rate, samples);
}

/// Builds a [`GedkDeviceEntryV1`] for `S` given a descriptor-JSON callback.
pub fn entry_v1<S: EffectSpec>(
    descriptor_json: unsafe extern "C" fn(*mut usize) -> *const u8,
) -> GedkDeviceEntryV1 {
    GedkDeviceEntryV1 {
        abi_version: GEDK_FX_DEVICE_ABI_VERSION_1,
        struct_size: std::mem::size_of::<GedkDeviceEntryV1>() as u32,
        descriptor_json,
        create: abi_create::<S>,
        destroy: abi_destroy::<S>,
        prepare: abi_prepare::<S>,
        reset: abi_reset::<S>,
        process_f64: abi_process_f64::<S>,
        process_f32: abi_process_f32::<S>,
        get_param: abi_get_param::<S>,
        set_param: abi_set_param::<S>,
        schedule_param: abi_schedule_param::<S>,
        set_max_voices: abi_set_max_voices::<S>,
        max_voices: abi_max_voices::<S>,
        latency_samples: abi_latency_samples::<S>,
        tail_samples: abi_tail_samples::<S>,
        save_state: abi_save_state::<S>,
        load_state: abi_load_state::<S>,
        read_meter: abi_read_meter::<S>,
        write_meter: abi_write_meter::<S>,
        display_buffer: abi_display_buffer::<S>,
        panel_push_event: abi_panel_push_event::<S>,
        panel_render_rgba: abi_panel_render_rgba::<S>,
        panel_is_dirty: abi_panel_is_dirty::<S>,
        panel_set_colourway: abi_panel_set_colourway::<S>,
        load_resource_bytes: abi_load_resource_bytes::<S>,
        load_audio_resource: abi_load_audio_resource::<S>,
    }
}

fn push_aux_buses_json(out: &mut String, buses: &[AudioBusSpec]) {
    out.push('[');
    for (j, aux) in buses.iter().enumerate() {
        if j > 0 {
            out.push(',');
        }
        out.push('{');
        push_kv_str(out, "name", aux.name, true);
        let _ = write!(
            out,
            ",\"channels\":{},\"is_main\":{},\"optional\":{}}}",
            aux.channels, aux.is_main, aux.optional
        );
    }
    out.push(']');
}

/// Serializes an [`EffectSpec`]'s metadata to JSON for `GedkDeviceEntryV1::descriptor_json`.
pub fn format_effect_descriptor_json<S: EffectSpec>() -> String {
    let mut out = String::with_capacity(512);
    out.push('{');
    push_kv_str(&mut out, "name", S::NAME, true);
    push_kv_str(&mut out, "vendor", S::VENDOR, false);
    push_kv_str(&mut out, "url", S::URL, false);
    push_kv_str(&mut out, "email", S::EMAIL, false);
    push_kv_str(&mut out, "version", S::VERSION, false);
    push_kv_str(&mut out, "description", S::DESCRIPTION, false);
    push_kv_str(&mut out, "clap_id", S::CLAP_ID, false);
    push_kv_str(&mut out, "lv2_uri", S::LV2_URI, false);
    push_kv_str(
        &mut out,
        "vst3_class_id",
        &hex_encode(&S::VST3_CLASS_ID),
        false,
    );
    let _ = write!(
        out,
        ",\"num_inputs\":{},\"num_outputs\":{},\"is_instrument\":{},\"has_serialize\":{},\"retina\":{}",
        S::Dsp::NUM_INPUTS,
        S::Dsp::NUM_OUTPUTS,
        S::Dsp::IS_INSTRUMENT,
        S::HAS_SERIALIZE,
        S::RETINA
    );
    let midi_str = |m: MidiIoConfig| match m {
        MidiIoConfig::None => "none",
        MidiIoConfig::Basic => "basic",
        MidiIoConfig::Full => "full",
    };
    push_kv_str(&mut out, "midi_input", midi_str(S::MIDI_INPUT), false);
    push_kv_str(&mut out, "midi_output", midi_str(S::MIDI_OUTPUT), false);
    match S::NVOICES {
        Some(n) => {
            let _ = write!(out, ",\"default_voices\":{n}");
        }
        None => out.push_str(",\"default_voices\":null"),
    }
    match S::UI_SIZE {
        Some((w, h)) => {
            let _ = write!(out, ",\"ui_size\":[{w},{h}]");
        }
        None => out.push_str(",\"ui_size\":null"),
    }
    match S::UI_SIZES {
        Some(sizes) => {
            let _ = write!(
                out,
                ",\"ui_sizes\":{{\"sm\":[{},{}],\"md\":[{},{}],\"lg\":[{},{}]}}",
                sizes.sm.0, sizes.sm.1, sizes.md.0, sizes.md.1, sizes.lg.0, sizes.lg.1
            );
        }
        None => out.push_str(",\"ui_sizes\":null"),
    }

    out.push_str(",\"bus_layouts\":[");
    for (i, b) in S::BUS_LAYOUTS.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"main_in\":{},\"main_out\":{},\"aux_in\":",
            b.main_input_channels, b.main_output_channels
        );
        push_aux_buses_json(&mut out, b.aux_inputs);
        out.push_str(",\"aux_out\":");
        push_aux_buses_json(&mut out, b.aux_outputs);
        out.push('}');
    }

    out.push_str("],\"params\":[");
    for (i, p) in S::PARAMS.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let scale_param = match p.scale {
            ParamScale::Linear => None,
            ParamScale::Log(skew) => skew.filter(|v| v.is_finite()),
            ParamScale::Sqr(exp) => exp.filter(|v| v.is_finite()),
        };
        let _ = write!(out, "{{\"number\":{}", p.number);
        push_kv_str(&mut out, "name", p.name, false);
        push_kv_str(&mut out, "label", p.display_label(), false);
        push_kv_str(&mut out, "kind", p.kind.as_str(), false);
        push_kv_str(&mut out, "scale", p.scale.as_str(), false);
        match scale_param {
            Some(v) => {
                let _ = write!(out, ",\"scale_param\":{v}");
            }
            None => out.push_str(",\"scale_param\":null"),
        }
        push_kv_str(&mut out, "unit", p.unit, false);
        out.push_str(",\"default\":");
        push_json_f64(&mut out, p.default);
        out.push_str(",\"min\":");
        push_json_f64(&mut out, p.min);
        out.push_str(",\"max\":");
        push_json_f64(&mut out, p.max);
        out.push_str(",\"step\":");
        push_json_f64(&mut out, p.step);
        let _ = write!(out, ",\"hidden\":{},\"smooth_ms\":", p.hidden);
        push_json_f64(&mut out, p.smooth_ms);
        match p.midi_cc {
            Some(cc) => {
                let _ = write!(out, ",\"midi_cc\":{cc}");
            }
            None => out.push_str(",\"midi_cc\":null"),
        }
        out.push_str(",\"choices\":[");
        for (ci, c) in p.choices.iter().enumerate() {
            if ci > 0 {
                out.push(',');
            }
            push_json_str(&mut out, c);
        }
        out.push_str("]}");
    }

    out.push_str("],\"meters\":[");
    for (i, m) in S::METERS.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_str(&mut out, m);
    }

    out.push_str("],\"displays\":[");
    for (i, d) in S::DISPLAYS.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('{');
        push_kv_str(&mut out, "name", d.name, true);
        let _ = write!(out, ",\"len\":{}}}", d.len);
    }

    out.push_str("],\"resources\":[");
    for (i, r) in S::RESOURCES.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_str(&mut out, r);
    }
    out.push_str("]}");
    out
}

/// Exports `gedk_fx_device_entry_v1` for an [`EffectSpec`] without requiring `libloading`.
#[macro_export]
macro_rules! export_dynamic_abi {
    ($spec:ty) => {
        #[doc(hidden)]
        mod __gedk_fx_dynamic_abi {
            use super::*;
            use ::std::sync::OnceLock;

            unsafe extern "C" fn descriptor_json(out_len: *mut usize) -> *const u8 {
                static JSON: OnceLock<String> = OnceLock::new();
                let s = JSON.get_or_init(|| $crate::abi::format_effect_descriptor_json::<$spec>());
                if !out_len.is_null() {
                    unsafe { *out_len = s.len() };
                }
                s.as_ptr()
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_device_entry_v1() -> *const $crate::abi::GedkDeviceEntryV1 {
                static ENTRY: OnceLock<$crate::abi::GedkDeviceEntryV1> = OnceLock::new();
                ENTRY.get_or_init(|| $crate::abi::entry_v1::<$spec>(descriptor_json))
                    as *const $crate::abi::GedkDeviceEntryV1
            }
        }
    };
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency JSON parser for `EffectDescriptor`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn get(&self, key: &str) -> Option<&JsonVal> {
        match self {
            JsonVal::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            JsonVal::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            JsonVal::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            JsonVal::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.src.get(self.pos).copied()
    }

    fn parse_val(&mut self) -> Result<JsonVal, String> {
        match self.peek().ok_or("unexpected EOF")? {
            b'"' => self.parse_str().map(JsonVal::Str),
            b'{' => self.parse_obj(),
            b'[' => self.parse_arr(),
            b't' => self.expect_lit(b"true", JsonVal::Bool(true)),
            b'f' => self.expect_lit(b"false", JsonVal::Bool(false)),
            b'n' => self.expect_lit(b"null", JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_num().map(JsonVal::Num),
            other => Err(format!("unexpected byte 0x{other:02x} at {}", self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: JsonVal) -> Result<JsonVal, String> {
        if self.src[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at {}", self.pos))
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.src.get(self.pos) != Some(&b'"') {
            return Err("expected '\"'".to_string());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                let esc = *self.src.get(self.pos).ok_or("unterminated escape")?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        if self.pos + 4 > self.src.len() {
                            return Err("short \\u escape".to_string());
                        }
                        let hex = std::str::from_utf8(&self.src[self.pos..self.pos + 4])
                            .map_err(|_| "invalid utf8")?;
                        let code = u32::from_str_radix(hex, 16).map_err(|_| "invalid hex")?;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                        self.pos += 4;
                    }
                    _ => out.push(esc as char),
                }
            } else if b < 0x80 {
                out.push(b as char);
            } else {
                let start = self.pos - 1;
                let s = std::str::from_utf8(&self.src[start..]).map_err(|_| "invalid utf8")?;
                let ch = s.chars().next().ok_or("invalid utf8")?;
                out.push(ch);
                self.pos = start + ch.len_utf8();
            }
        }
        Err("unterminated string".to_string())
    }

    fn parse_num(&mut self) -> Result<f64, String> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            if matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.src[start..self.pos]).map_err(|_| "invalid number")?;
        s.parse::<f64>().map_err(|e| format!("bad number {s}: {e}"))
    }

    fn parse_arr(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_val()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err("expected ',' or ']'".to_string()),
            }
        }
    }

    fn parse_obj(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(entries));
        }
        loop {
            let key = self.parse_str()?;
            if self.peek() != Some(b':') {
                return Err("expected ':'".to_string());
            }
            self.pos += 1;
            let val = self.parse_val()?;
            entries.push((key, val));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(entries));
                }
                _ => return Err("expected ',' or '}'".to_string()),
            }
        }
    }
}

/// Parses JSON emitted by [`format_effect_descriptor_json`] into an [`EffectDescriptor`].
pub fn parse_effect_descriptor_json(json: &str) -> Result<EffectDescriptor, String> {
    let root = JsonParser::new(json).parse_val()?;
    let str_field = |k: &str| {
        root.get(k)
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_string()
    };
    let parse_midi = |k: &str| match root.get(k).and_then(JsonVal::as_str) {
        Some("basic") => MidiIoConfig::Basic,
        Some("full") => MidiIoConfig::Full,
        _ => MidiIoConfig::None,
    };
    let parse_aux = |v: &JsonVal| -> Vec<OwnedAudioBusSpec> {
        v.as_arr()
            .unwrap_or(&[])
            .iter()
            .map(|b| OwnedAudioBusSpec {
                name: b
                    .get("name")
                    .and_then(JsonVal::as_str)
                    .unwrap_or("")
                    .to_string(),
                channels: b.get("channels").and_then(JsonVal::as_f64).unwrap_or(0.0) as u32,
                is_main: b.get("is_main").and_then(JsonVal::as_bool).unwrap_or(false),
                optional: b
                    .get("optional")
                    .and_then(JsonVal::as_bool)
                    .unwrap_or(false),
            })
            .collect()
    };

    let bus_layouts = root
        .get("bus_layouts")
        .and_then(JsonVal::as_arr)
        .unwrap_or(&[])
        .iter()
        .map(|b| OwnedBusLayoutSpec {
            main_input_channels: b.get("main_in").and_then(JsonVal::as_f64).unwrap_or(0.0) as u32,
            main_output_channels: b.get("main_out").and_then(JsonVal::as_f64).unwrap_or(0.0) as u32,
            aux_inputs: b.get("aux_in").map(parse_aux).unwrap_or_default(),
            aux_outputs: b.get("aux_out").map(parse_aux).unwrap_or_default(),
        })
        .collect();

    let params = root
        .get("params")
        .and_then(JsonVal::as_arr)
        .unwrap_or(&[])
        .iter()
        .map(|p| {
            let kind = match p.get("kind").and_then(JsonVal::as_str) {
                Some("toggle") => ParamKind::Toggle,
                Some("choice") => ParamKind::Choice,
                _ => ParamKind::Continuous,
            };
            let scale_param = p.get("scale_param").and_then(JsonVal::as_f64);
            let scale = match p.get("scale").and_then(JsonVal::as_str) {
                Some("log") => ParamScale::Log(scale_param),
                Some("sqr") => ParamScale::Sqr(scale_param),
                _ => ParamScale::Linear,
            };
            let choices = p
                .get("choices")
                .and_then(JsonVal::as_arr)
                .unwrap_or(&[])
                .iter()
                .filter_map(JsonVal::as_str)
                .map(ToString::to_string)
                .collect();
            OwnedParamSpec {
                number: p.get("number").and_then(JsonVal::as_f64).unwrap_or(1.0) as u32,
                name: p
                    .get("name")
                    .and_then(JsonVal::as_str)
                    .unwrap_or("")
                    .to_string(),
                label: p
                    .get("label")
                    .and_then(JsonVal::as_str)
                    .unwrap_or("")
                    .to_string(),
                kind,
                default: p.get("default").and_then(JsonVal::as_f64).unwrap_or(0.0),
                min: p.get("min").and_then(JsonVal::as_f64).unwrap_or(0.0),
                max: p.get("max").and_then(JsonVal::as_f64).unwrap_or(1.0),
                step: p.get("step").and_then(JsonVal::as_f64).unwrap_or(0.0),
                choices,
                scale,
                hidden: p.get("hidden").and_then(JsonVal::as_bool).unwrap_or(false),
                unit: p
                    .get("unit")
                    .and_then(JsonVal::as_str)
                    .unwrap_or("")
                    .to_string(),
                midi_cc: p.get("midi_cc").and_then(JsonVal::as_f64).map(|v| v as u8),
                smooth_ms: p.get("smooth_ms").and_then(JsonVal::as_f64).unwrap_or(0.0),
            }
        })
        .collect();

    let meters = root
        .get("meters")
        .and_then(JsonVal::as_arr)
        .unwrap_or(&[])
        .iter()
        .filter_map(JsonVal::as_str)
        .map(ToString::to_string)
        .collect();

    let displays = root
        .get("displays")
        .and_then(JsonVal::as_arr)
        .unwrap_or(&[])
        .iter()
        .map(|d| OwnedDisplaySpec {
            name: d
                .get("name")
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .to_string(),
            len: d.get("len").and_then(JsonVal::as_f64).unwrap_or(0.0) as usize,
        })
        .collect();

    let resources = root
        .get("resources")
        .and_then(JsonVal::as_arr)
        .unwrap_or(&[])
        .iter()
        .filter_map(JsonVal::as_str)
        .map(ToString::to_string)
        .collect();

    let ui_size = root.get("ui_size").and_then(JsonVal::as_arr).and_then(|a| {
        if a.len() >= 2 {
            Some((a[0].as_f64()? as u32, a[1].as_f64()? as u32))
        } else {
            None
        }
    });
    // A descriptor from before the sizes has no `ui_sizes`: the panel then has one size.
    let ui_sizes = root.get("ui_sizes").and_then(|sizes| {
        let size = |name: &str| {
            let pair = sizes.get(name)?.as_arr()?;
            Some((
                pair.first()?.as_f64()? as u32,
                pair.get(1)?.as_f64()? as u32,
            ))
        };
        Some(gedk_fx_spec::PanelSizes {
            sm: size("sm")?,
            md: size("md")?,
            lg: size("lg")?,
        })
    });

    let mut vst3_class_id = [0u8; 16];
    if let Some(bytes) = root
        .get("vst3_class_id")
        .and_then(JsonVal::as_str)
        .and_then(hex_decode)
        && bytes.len() == 16
    {
        vst3_class_id.copy_from_slice(&bytes);
    }

    Ok(EffectDescriptor {
        name: str_field("name"),
        vendor: str_field("vendor"),
        url: str_field("url"),
        email: str_field("email"),
        version: str_field("version"),
        description: str_field("description"),
        clap_id: str_field("clap_id"),
        lv2_uri: str_field("lv2_uri"),
        vst3_class_id,
        bus_layouts,
        params,
        meters,
        displays,
        resources,
        num_inputs: root
            .get("num_inputs")
            .and_then(JsonVal::as_f64)
            .unwrap_or(0.0) as usize,
        num_outputs: root
            .get("num_outputs")
            .and_then(JsonVal::as_f64)
            .unwrap_or(0.0) as usize,
        midi_input: parse_midi("midi_input"),
        midi_output: parse_midi("midi_output"),
        default_voices: root
            .get("default_voices")
            .and_then(JsonVal::as_f64)
            .map(|v| v as u32),
        has_serialize: root
            .get("has_serialize")
            .and_then(JsonVal::as_bool)
            .unwrap_or(false),
        retina: root
            .get("retina")
            .and_then(JsonVal::as_bool)
            .unwrap_or(false),
        ui_size,
        ui_sizes,
        is_instrument: root
            .get("is_instrument")
            .and_then(JsonVal::as_bool)
            .unwrap_or(false),
    })
}

// ---------------------------------------------------------------------------
// Host-side `DynamicDevice` implementing `Device`
// ---------------------------------------------------------------------------

struct DynamicAbiHandle {
    entry: *const GedkDeviceEntryV1,
    handle: *mut c_void,
    #[cfg(feature = "dynamic-abi-host")]
    _library: Option<Arc<libloading::Library>>,
}

// SAFETY: `GedkDeviceEntryV1` wraps thread-safe panel state (mutex-guarded) and an `Engine<S>`
// accessed exclusively via `&mut DynamicDevice`. `Drop` destroys the instance before `_library`
// unloads.
unsafe impl Send for DynamicAbiHandle {}
unsafe impl Sync for DynamicAbiHandle {}

impl Drop for DynamicAbiHandle {
    fn drop(&mut self) {
        if !self.handle.is_null() && !self.entry.is_null() {
            unsafe {
                ((*self.entry).destroy)(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
        // `_library` drops AFTER `destroy` runs so the destructor code remains mapped.
    }
}

trait AbiBusSample: Copy {
    type BusSlice;
    type MutBusSlice;
    fn bus_slice(channels: *const *const Self, num_channels: u32) -> Self::BusSlice;
    fn mut_bus_slice(channels: *const *mut Self, num_channels: u32) -> Self::MutBusSlice;
}

impl AbiBusSample for f64 {
    type BusSlice = GedkBusSliceF64V1;
    type MutBusSlice = GedkMutBusSliceF64V1;
    fn bus_slice(channels: *const *const Self, num_channels: u32) -> Self::BusSlice {
        GedkBusSliceF64V1 {
            channels,
            num_channels,
        }
    }
    fn mut_bus_slice(channels: *const *mut Self, num_channels: u32) -> Self::MutBusSlice {
        GedkMutBusSliceF64V1 {
            channels,
            num_channels,
        }
    }
}

impl AbiBusSample for f32 {
    type BusSlice = GedkBusSliceF32V1;
    type MutBusSlice = GedkMutBusSliceF32V1;
    fn bus_slice(channels: *const *const Self, num_channels: u32) -> Self::BusSlice {
        GedkBusSliceF32V1 {
            channels,
            num_channels,
        }
    }
    fn mut_bus_slice(channels: *const *mut Self, num_channels: u32) -> Self::MutBusSlice {
        GedkMutBusSliceF32V1 {
            channels,
            num_channels,
        }
    }
}

struct AbiBusPacker<T: AbiBusSample> {
    in_ptrs: Vec<*const T>,
    c_in_buses: Vec<T::BusSlice>,
    out_ptrs: Vec<*mut T>,
    c_out_buses: Vec<T::MutBusSlice>,
}

impl<T: AbiBusSample> AbiBusPacker<T> {
    fn new() -> Self {
        Self {
            in_ptrs: Vec::with_capacity(MAX_ABI_CHANNELS),
            c_in_buses: Vec::with_capacity(MAX_ABI_BUSES),
            out_ptrs: Vec::with_capacity(MAX_ABI_CHANNELS),
            c_out_buses: Vec::with_capacity(MAX_ABI_BUSES),
        }
    }

    fn reserve_channels(&mut self, total_in: usize, total_out: usize) {
        if self.in_ptrs.capacity() < total_in {
            self.in_ptrs.reserve(total_in - self.in_ptrs.capacity());
        }
        if self.out_ptrs.capacity() < total_out {
            self.out_ptrs.reserve(total_out - self.out_ptrs.capacity());
        }
    }

    fn pack(&mut self, input_buses: &[&[&[T]]], output_buses: &mut [&mut [&mut [T]]]) {
        self.in_ptrs.clear();
        self.c_in_buses.clear();
        let in_bus_count = input_buses.len().min(MAX_ABI_BUSES);
        let in_ptr_cap = self.in_ptrs.capacity();
        let mut in_counts = [0usize; MAX_ABI_BUSES];
        for (bi, bus) in input_buses[..in_bus_count].iter().enumerate() {
            let take = bus.len().min(in_ptr_cap.saturating_sub(self.in_ptrs.len()));
            in_counts[bi] = take;
            for ch in &bus[..take] {
                self.in_ptrs.push(ch.as_ptr());
            }
        }
        let mut in_off = 0usize;
        for &count in &in_counts[..in_bus_count] {
            let ptr = if count == 0 {
                std::ptr::null()
            } else {
                unsafe { self.in_ptrs.as_ptr().add(in_off) }
            };
            self.c_in_buses.push(T::bus_slice(ptr, count as u32));
            in_off += count;
        }

        self.out_ptrs.clear();
        self.c_out_buses.clear();
        let out_bus_count = output_buses.len().min(MAX_ABI_BUSES);
        let out_ptr_cap = self.out_ptrs.capacity();
        let mut out_counts = [0usize; MAX_ABI_BUSES];
        for (bi, bus) in output_buses[..out_bus_count].iter_mut().enumerate() {
            let take = bus
                .len()
                .min(out_ptr_cap.saturating_sub(self.out_ptrs.len()));
            out_counts[bi] = take;
            for ch in bus[..take].iter_mut() {
                self.out_ptrs.push(ch.as_mut_ptr());
            }
        }
        let mut out_off = 0usize;
        for &count in &out_counts[..out_bus_count] {
            let ptr = if count == 0 {
                std::ptr::null()
            } else {
                unsafe { self.out_ptrs.as_ptr().add(out_off) }
            };
            self.c_out_buses.push(T::mut_bus_slice(ptr, count as u32));
            out_off += count;
        }
    }
}

/// Dynamically loaded device backed by a [`GedkDeviceEntryV1`] C-ABI vtable.
///
/// Implements [`Device`] so runtime-compiled `.dylib`/`.so`/`.dll` artifacts plug
/// directly into any host's `Vec<Box<dyn Device>>`.
pub struct DynamicDevice {
    abi: Arc<DynamicAbiHandle>,
    descriptor: EffectDescriptor,
    link: Arc<PanelLink>,
    buses_f64: AbiBusPacker<f64>,
    buses_f32: AbiBusPacker<f32>,
    midi_short_scratch: Vec<[u8; 3]>,
    c_midi_scratch: Vec<GedkMidiEventV1>,
    c_params_scratch: Vec<GedkParamChangeV1>,
}

// SAFETY: `DynamicAbiHandle` is `Send + Sync`, and the scratch pointer tables are only
// populated and read within `&mut self` process calls.
unsafe impl Send for DynamicDevice {}

unsafe extern "C" fn abi_on_midi_out(
    user_data: *mut c_void,
    sample_offset: u32,
    data: *const u8,
    length: u32,
) {
    if user_data.is_null() || data.is_null() || length == 0 {
        return;
    }
    let out = unsafe { &mut *(user_data as *mut MidiOutList) };
    let bytes = unsafe { std::slice::from_raw_parts(data, length as usize) };
    out.push(sample_offset, bytes);
}

impl DynamicDevice {
    /// Instantiates a [`DynamicDevice`] from an already-resolved [`GedkDeviceEntryV1`] table.
    ///
    /// # Safety
    /// `entry` must point to a valid [`GedkDeviceEntryV1`] whose code stays mapped for the
    /// lifetime of the returned `DynamicDevice`.
    pub unsafe fn from_entry_ptr(entry: *const GedkDeviceEntryV1) -> Result<Self, String> {
        if entry.is_null() {
            return Err("gedk_fx_device_entry_v1 returned null".to_string());
        }
        let abi_version = unsafe { std::ptr::addr_of!((*entry).abi_version).read() };
        if abi_version != GEDK_FX_DEVICE_ABI_VERSION_1 {
            return Err(format!("unsupported gedk-fx device ABI version {abi_version}"));
        }
        let struct_size = unsafe { std::ptr::addr_of!((*entry).struct_size).read() };
        let expected_size = std::mem::size_of::<GedkDeviceEntryV1>() as u32;
        if (struct_size as usize) < std::mem::size_of::<GedkDeviceEntryV1>() {
            return Err(format!(
                "gedk_fx_device_entry_v1 struct_size {struct_size} is smaller than required {expected_size}"
            ));
        }
        let table = unsafe { &*entry };
        let mut json_len = 0usize;
        let json_ptr = unsafe { (table.descriptor_json)(&mut json_len) };
        if json_ptr.is_null() || json_len == 0 {
            return Err("descriptor_json returned empty payload".to_string());
        }
        let json_bytes = unsafe { std::slice::from_raw_parts(json_ptr, json_len) };
        let json = std::str::from_utf8(json_bytes).map_err(|e| format!("invalid UTF-8: {e}"))?;
        let descriptor = parse_effect_descriptor_json(json)?;

        let handle = unsafe { (table.create)() };
        if handle.is_null() {
            return Err("gedk_fx_device_entry_v1::create returned null".to_string());
        }

        let defaults: Vec<f64> = descriptor.params.iter().map(|p| p.default).collect();
        let display_lens: Vec<usize> = descriptor.displays.iter().map(|d| d.len).collect();
        let latency = unsafe { (table.latency_samples)(handle) };
        let tail = unsafe { (table.tail_samples)(handle) };
        let link = Arc::new(PanelLink::new(
            &defaults,
            descriptor.meters.len(),
            &display_lens,
            latency,
            tail,
        ));
        let abi = Arc::new(DynamicAbiHandle {
            entry,
            handle,
            #[cfg(feature = "dynamic-abi-host")]
            _library: None,
        });

        Ok(Self {
            abi,
            descriptor,
            link,
            buses_f64: AbiBusPacker::new(),
            buses_f32: AbiBusPacker::new(),
            midi_short_scratch: Vec::with_capacity(256),
            c_midi_scratch: Vec::with_capacity(256),
            c_params_scratch: Vec::with_capacity(64),
        })
    }

    /// Instantiates an in-process [`DynamicDevice`] from a `'static` [`GedkDeviceEntryV1`].
    pub fn from_entry(entry: &'static GedkDeviceEntryV1) -> Result<Self, String> {
        unsafe { Self::from_entry_ptr(entry as *const GedkDeviceEntryV1) }
    }

    /// Loads a compiled dynamic library (`.dylib`/`.so`/`.dll`) exporting `gedk_fx_device_entry_v1`.
    #[cfg(feature = "dynamic-abi-host")]
    pub fn load(path: impl AsRef<Path>) -> Result<Self, String> {
        let lib = unsafe { libloading::Library::new(path.as_ref()) }
            .map_err(|e| format!("failed to load library: {e}"))?;
        let lib = Arc::new(lib);
        let entry_ptr = unsafe {
            let sym: libloading::Symbol<'_, unsafe extern "C" fn() -> *const GedkDeviceEntryV1> =
                lib.get(GEDK_FX_DEVICE_ENTRY_SYMBOL)
                    .map_err(|e| format!("missing gedk_fx_device_entry_v1 symbol: {e}"))?;
            sym()
        };
        let mut dev = unsafe { Self::from_entry_ptr(entry_ptr)? };
        if let Some(inner) = Arc::get_mut(&mut dev.abi) {
            inner._library = Some(lib);
        }
        Ok(dev)
    }

    fn prepare_abi_events(&mut self, midi_in: &[MidiEvent], param_changes: &[ParamChange]) {
        // Two-pass encoding into pre-allocated scratch buffers keeps pointers stable and zero-alloc.
        self.midi_short_scratch.clear();
        self.c_midi_scratch.clear();
        for ev in midi_in {
            if !matches!(ev.data, MidiEventData::SysEx(_))
                && let Some((s, d1, d2)) = ev.to_raw_short()
            {
                self.midi_short_scratch.push([s, d1, d2]);
            }
        }
        let mut short_idx = 0usize;
        for ev in midi_in {
            match &ev.data {
                MidiEventData::SysEx(b) => {
                    self.c_midi_scratch.push(GedkMidiEventV1 {
                        sample_offset: ev.sample_offset,
                        length: b.len() as u32,
                        data: b.as_ptr(),
                    });
                }
                _ if ev.to_raw_short().is_some() => {
                    let bytes = &self.midi_short_scratch[short_idx];
                    short_idx += 1;
                    self.c_midi_scratch.push(GedkMidiEventV1 {
                        sample_offset: ev.sample_offset,
                        length: 3,
                        data: bytes.as_ptr(),
                    });
                }
                _ => {}
            }
        }
        self.c_params_scratch.clear();
        for &ch in param_changes {
            self.c_params_scratch.push(ch.into());
        }
    }

    fn sync_telemetry_to_link(&self) {
        self.link.set_latency_samples(self.latency_samples());
        self.link.set_tail_samples(self.tail_samples());
        for i in 0..self.descriptor.meters.len() {
            if let Some(m) = self.read_meter(i) {
                self.link.set_meter_from_dsp(i, m);
            }
        }
    }

    /// Pushes an input event into the dynamic device's offscreen panel.
    pub fn panel_push_event(&mut self, event: GedkPanelEventV1) -> bool {
        unsafe { ((*self.abi.entry).panel_push_event)(self.abi.handle, event) }
    }

    /// Renders an offscreen RGBA8 frame from the dynamic device's panel at `scale`.
    pub fn panel_render_rgba(&mut self, scale: f64) -> Option<(u32, u32, Vec<u8>)> {
        let mut w = 0u32;
        let mut h = 0u32;
        let needed = unsafe {
            ((*self.abi.entry).panel_render_rgba)(
                self.abi.handle,
                scale,
                std::ptr::null_mut(),
                0,
                &mut w,
                &mut h,
            )
        };
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed];
        let written = unsafe {
            ((*self.abi.entry).panel_render_rgba)(
                self.abi.handle,
                scale,
                buf.as_mut_ptr(),
                buf.len(),
                &mut w,
                &mut h,
            )
        };
        buf.truncate(written);
        Some((w, h, buf))
    }

    /// Returns `true` when the dynamic device's panel needs a repaint.
    pub fn panel_is_dirty(&self) -> bool {
        unsafe { ((*self.abi.entry).panel_is_dirty)(self.abi.handle) }
    }

    /// Updates the colourway name on the dynamic device's panel link.
    pub fn panel_set_colourway(&self, name: &str) {
        unsafe {
            ((*self.abi.entry).panel_set_colourway)(self.abi.handle, name.as_ptr(), name.len());
        }
    }

    /// Processes a multi-bus `f32` block through the C ABI `process_f32` entry point.
    #[allow(clippy::too_many_arguments)]
    pub fn process_buses_f32(
        &mut self,
        input_buses: &[&[&[f32]]],
        output_buses: &mut [&mut [&mut [f32]]],
        frames: usize,
        transport: TransportInfo,
        midi_in: &[MidiEvent],
        midi_out: &mut MidiOutList,
        param_changes: &[ParamChange],
    ) {
        self.buses_f32.pack(input_buses, output_buses);
        self.prepare_abi_events(midi_in, param_changes);

        let mut blk = GedkProcessBlockF32V1 {
            input_buses: self.buses_f32.c_in_buses.as_ptr(),
            num_input_buses: self.buses_f32.c_in_buses.len() as u32,
            output_buses: self.buses_f32.c_out_buses.as_ptr(),
            num_output_buses: self.buses_f32.c_out_buses.len() as u32,
            frames: frames as u32,
            transport: transport.into(),
            midi_in: self.c_midi_scratch.as_ptr(),
            num_midi_in: self.c_midi_scratch.len() as u32,
            midi_out_cb: Some(abi_on_midi_out),
            midi_out_user_data: midi_out as *mut MidiOutList as *mut c_void,
            param_changes: self.c_params_scratch.as_ptr(),
            num_param_changes: self.c_params_scratch.len() as u32,
        };
        unsafe { ((*self.abi.entry).process_f32)(self.abi.handle, &mut blk) };
        self.sync_telemetry_to_link();
    }
}

impl Device for DynamicDevice {
    fn spec(&self) -> &EffectDescriptor {
        &self.descriptor
    }

    fn prepare(&mut self, sample_rate: f64, max_block_size: usize) {
        let total_in = self.descriptor.num_inputs.max(MAX_ABI_CHANNELS);
        let total_out = self.descriptor.num_outputs.max(MAX_ABI_CHANNELS);
        self.buses_f64.reserve_channels(total_in, total_out);
        self.buses_f32.reserve_channels(total_in, total_out);
        unsafe {
            ((*self.abi.entry).prepare)(self.abi.handle, sample_rate, max_block_size as u32);
        }
    }

    fn reset(&mut self) {
        unsafe {
            ((*self.abi.entry).reset)(self.abi.handle);
        }
    }

    fn process_buses(&mut self, ctx: &mut ProcessContext<'_>) {
        self.buses_f64.pack(ctx.input_buses, ctx.output_buses);
        self.prepare_abi_events(ctx.midi_in, ctx.param_changes);

        let mut blk = GedkProcessBlockF64V1 {
            input_buses: self.buses_f64.c_in_buses.as_ptr(),
            num_input_buses: self.buses_f64.c_in_buses.len() as u32,
            output_buses: self.buses_f64.c_out_buses.as_ptr(),
            num_output_buses: self.buses_f64.c_out_buses.len() as u32,
            frames: ctx.frames as u32,
            transport: ctx.transport.into(),
            midi_in: self.c_midi_scratch.as_ptr(),
            num_midi_in: self.c_midi_scratch.len() as u32,
            midi_out_cb: Some(abi_on_midi_out),
            midi_out_user_data: ctx.midi_out as *mut MidiOutList as *mut c_void,
            param_changes: self.c_params_scratch.as_ptr(),
            num_param_changes: self.c_params_scratch.len() as u32,
        };
        unsafe { ((*self.abi.entry).process_f64)(self.abi.handle, &mut blk) };
        self.sync_telemetry_to_link();
    }

    fn set_param(&mut self, index: usize, value: f64) {
        unsafe {
            ((*self.abi.entry).set_param)(self.abi.handle, index as u32, value);
        }
        self.link.set_param_from_host(index, value);
    }

    fn get_param(&self, index: usize) -> Option<f64> {
        let mut out = 0.0;
        let ok = unsafe { ((*self.abi.entry).get_param)(self.abi.handle, index as u32, &mut out) };
        ok.then_some(out)
    }

    fn schedule_param(&mut self, change: ParamChange) {
        unsafe {
            ((*self.abi.entry).schedule_param)(self.abi.handle, change.into());
        }
    }

    fn set_max_voices(&mut self, voices: usize) {
        unsafe {
            ((*self.abi.entry).set_max_voices)(self.abi.handle, voices as u32);
        }
    }

    fn max_voices(&self) -> usize {
        unsafe { ((*self.abi.entry).max_voices)(self.abi.handle) as usize }
    }

    fn latency_samples(&self) -> u32 {
        unsafe { ((*self.abi.entry).latency_samples)(self.abi.handle) }
    }

    fn tail_samples(&self) -> u32 {
        unsafe { ((*self.abi.entry).tail_samples)(self.abi.handle) }
    }

    fn save_state(&mut self) -> Vec<u8> {
        let needed =
            unsafe { ((*self.abi.entry).save_state)(self.abi.handle, std::ptr::null_mut(), 0) };
        if needed == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; needed];
        let written =
            unsafe { ((*self.abi.entry).save_state)(self.abi.handle, buf.as_mut_ptr(), buf.len()) };
        buf.truncate(written);
        buf
    }

    fn load_state(&mut self, data: &[u8]) {
        unsafe {
            ((*self.abi.entry).load_state)(self.abi.handle, data.as_ptr(), data.len());
        }
    }

    fn read_meter(&self, index: usize) -> Option<f64> {
        let mut out = 0.0;
        let ok = unsafe { ((*self.abi.entry).read_meter)(self.abi.handle, index as u32, &mut out) };
        ok.then_some(out)
    }

    fn write_meter(&mut self, index: usize, value: f64) {
        unsafe {
            ((*self.abi.entry).write_meter)(self.abi.handle, index as u32, value);
        }
    }

    fn display_buffer(&self, index: usize) -> &[f64] {
        let mut len = 0usize;
        let ptr =
            unsafe { ((*self.abi.entry).display_buffer)(self.abi.handle, index as u32, &mut len) };
        if ptr.is_null() || len == 0 {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }

    fn panel_link(&self) -> &Arc<PanelLink> {
        &self.link
    }

    fn load_resources(&mut self, provider: &mut dyn ResourceProvider) {
        for name in &self.descriptor.resources {
            if let Some(audio) = provider.load_audio(name) {
                unsafe {
                    ((*self.abi.entry).load_audio_resource)(
                        self.abi.handle,
                        name.as_ptr(),
                        name.len(),
                        audio.channels as u32,
                        audio.sample_rate,
                        audio.interleaved.as_ptr(),
                        audio.interleaved.len(),
                    );
                }
            } else if let Some(bytes) = provider.load_bytes(name) {
                unsafe {
                    ((*self.abi.entry).load_resource_bytes)(
                        self.abi.handle,
                        name.as_ptr(),
                        name.len(),
                        bytes.as_ptr(),
                        bytes.len(),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;
    use crate::testing::{MidiEchoSpec, MonoSpec, SidechainSpec, StatefulSpec};

    fn static_entry<S: EffectSpec>() -> &'static GedkDeviceEntryV1 {
        unsafe extern "C" fn desc<S: EffectSpec>(out_len: *mut usize) -> *const u8 {
            let json = Box::leak(format_effect_descriptor_json::<S>().into_boxed_str());
            if !out_len.is_null() {
                unsafe { *out_len = json.len() };
            }
            json.as_ptr()
        }
        Box::leak(Box::new(entry_v1::<S>(desc::<S>)))
    }

    #[test]
    fn dynamic_device_round_trips_audio_params_meters_displays_and_panel() {
        static ENTRY: OnceLock<&'static GedkDeviceEntryV1> = OnceLock::new();
        let entry = *ENTRY.get_or_init(static_entry::<MonoSpec>);

        let mut dyn_dev = DynamicDevice::from_entry(entry).expect("create DynamicDevice");
        assert_eq!(dyn_dev.spec().name, "Fake Mono");
        assert_eq!(dyn_dev.spec().params.len(), 2);
        assert_eq!(dyn_dev.spec().ui_size, Some((100, 50)));
        // The sizes of a panel that picks its layout from its box cross the ABI too.
        assert_eq!(
            dyn_dev.spec().ui_sizes,
            Some(gedk_fx_spec::PanelSizes {
                sm: (96, 168),
                md: (100, 50),
                lg: (960, 600),
            })
        );

        // Colourway forwarding across the C ABI marks the link dirty.
        dyn_dev.panel_set_colourway("light");
        assert!(dyn_dev.panel_is_dirty());
        assert!(dyn_dev.panel_render_rgba(2.0).is_none());

        // Use seamlessly through `Box<dyn Device>`.
        let mut boxed: Box<dyn Device> = Box::new(dyn_dev);
        boxed.prepare(48_000.0, 16);
        boxed.set_param(0, 3.0);
        assert_eq!(boxed.get_param(0), Some(3.0));
        boxed.set_param(1, 0.8);

        let inp = [1.0_f64; 4];
        let mut out = [0.0_f64; 4];
        let in_bus: [&[f64]; 1] = [&inp];
        let in_buses: [&[&[f64]]; 1] = [&in_bus];
        let mut out_bus: [&mut [f64]; 1] = [&mut out];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut midi_out = MidiOutList::growing(0);
        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames: 4,
            transport: TransportInfo::default(),
            midi_in: &[],
            midi_out: &mut midi_out,
            param_changes: &[ParamChange::step(2, 0, 5.0)],
        };
        boxed.process_buses(&mut ctx);

        assert_eq!(out, [3.0, 3.0, 5.0, 5.0]);
        assert_eq!(boxed.latency_samples(), 80);
        assert_eq!(boxed.tail_samples(), 800);
        assert_eq!(boxed.read_meter(0), Some(5.0));
        assert_eq!(boxed.display_buffer(0)[3], 4.0);
    }

    #[test]
    fn dynamic_device_supports_f32_multi_bus_midi_out_and_state() {
        let mut sc = DynamicDevice::from_entry(static_entry::<SidechainSpec>()).unwrap();
        sc.prepare(48_000.0, 8);
        let ml = [2.0_f32; 4];
        let mr = [4.0_f32; 4];
        let sl = [0.5_f32; 4];
        let sr = [0.25_f32; 4];
        let mut ol = [0.0_f32; 4];
        let mut or = [0.0_f32; 4];
        let b0: [&[f32]; 2] = [&ml, &mr];
        let b1: [&[f32]; 2] = [&sl, &sr];
        let mut ob0: [&mut [f32]; 2] = [&mut ol, &mut or];
        let mut midi_out = MidiOutList::growing(0);
        sc.process_buses_f32(
            &[&b0, &b1],
            &mut [&mut ob0],
            4,
            TransportInfo::default(),
            &[],
            &mut midi_out,
            &[],
        );
        assert_eq!(ol, [1.0; 4]);
        assert_eq!(or, [1.0; 4]);

        let mut midi = DynamicDevice::from_entry(static_entry::<MidiEchoSpec>()).unwrap();
        midi.prepare(48_000.0, 8);
        let mut out_events = MidiOutList::growing(0);
        let mut empty: [&mut [&mut [f64]]; 0] = [];
        let mut ctx = ProcessContext {
            input_buses: &[],
            output_buses: &mut empty,
            frames: 8,
            transport: TransportInfo::default(),
            midi_in: &[MidiEvent {
                sample_offset: 4,
                data: MidiEventData::SysEx(vec![0xF0, 0x01, 0x02, 0xF7]),
            }],
            midi_out: &mut out_events,
            param_changes: &[],
        };
        midi.process_buses(&mut ctx);
        assert_eq!(out_events.len(), 1);
        assert_eq!(out_events[0].sample_offset, 4);
        assert_eq!(out_events[0].bytes, vec![0xF0, 0x01, 0x02, 0xF7]);

        let mut stateful = DynamicDevice::from_entry(static_entry::<StatefulSpec>()).unwrap();
        stateful.prepare(48_000.0, 8);
        let blob = 99.0_f64.to_le_bytes().to_vec();
        stateful.load_state(&blob);
        assert_eq!(stateful.save_state(), blob);
    }

    #[test]
    fn from_entry_ptr_rejects_truncated_struct_size() {
        let base = static_entry::<MonoSpec>();
        let mut truncated = GedkDeviceEntryV1 {
            abi_version: base.abi_version,
            struct_size: (std::mem::size_of::<GedkDeviceEntryV1>() - 8) as u32,
            descriptor_json: base.descriptor_json,
            create: base.create,
            destroy: base.destroy,
            prepare: base.prepare,
            reset: base.reset,
            process_f64: base.process_f64,
            process_f32: base.process_f32,
            get_param: base.get_param,
            set_param: base.set_param,
            schedule_param: base.schedule_param,
            set_max_voices: base.set_max_voices,
            max_voices: base.max_voices,
            latency_samples: base.latency_samples,
            tail_samples: base.tail_samples,
            save_state: base.save_state,
            load_state: base.load_state,
            read_meter: base.read_meter,
            write_meter: base.write_meter,
            display_buffer: base.display_buffer,
            panel_push_event: base.panel_push_event,
            panel_render_rgba: base.panel_render_rgba,
            panel_is_dirty: base.panel_is_dirty,
            panel_set_colourway: base.panel_set_colourway,
            load_resource_bytes: base.load_resource_bytes,
            load_audio_resource: base.load_audio_resource,
        };
        let err = unsafe { DynamicDevice::from_entry_ptr(&mut truncated as *const _) }
            .err()
            .expect("truncated struct_size must fail");
        assert!(err.contains("struct_size"), "unexpected error: {err}");
    }

    #[test]
    fn from_entry_ptr_rejects_unsupported_abi_version_before_invoking_callbacks() {
        use std::sync::atomic::{AtomicBool, Ordering};

        static CALLBACK_INVOKED: AtomicBool = AtomicBool::new(false);

        unsafe extern "C" fn forbidden_descriptor(_out_len: *mut usize) -> *const u8 {
            CALLBACK_INVOKED.store(true, Ordering::SeqCst);
            std::ptr::null()
        }
        unsafe extern "C" fn forbidden_create() -> *mut c_void {
            CALLBACK_INVOKED.store(true, Ordering::SeqCst);
            std::ptr::null_mut()
        }

        CALLBACK_INVOKED.store(false, Ordering::SeqCst);
        let base = static_entry::<MonoSpec>();
        for bad_version in [0u32, GEDK_FX_DEVICE_ABI_VERSION_1 + 1] {
            let entry = GedkDeviceEntryV1 {
                abi_version: bad_version,
                struct_size: std::mem::size_of::<GedkDeviceEntryV1>() as u32,
                descriptor_json: forbidden_descriptor,
                create: forbidden_create,
                destroy: base.destroy,
                prepare: base.prepare,
                reset: base.reset,
                process_f64: base.process_f64,
                process_f32: base.process_f32,
                get_param: base.get_param,
                set_param: base.set_param,
                schedule_param: base.schedule_param,
                set_max_voices: base.set_max_voices,
                max_voices: base.max_voices,
                latency_samples: base.latency_samples,
                tail_samples: base.tail_samples,
                save_state: base.save_state,
                load_state: base.load_state,
                read_meter: base.read_meter,
                write_meter: base.write_meter,
                display_buffer: base.display_buffer,
                panel_push_event: base.panel_push_event,
                panel_render_rgba: base.panel_render_rgba,
                panel_is_dirty: base.panel_is_dirty,
                panel_set_colourway: base.panel_set_colourway,
                load_resource_bytes: base.load_resource_bytes,
                load_audio_resource: base.load_audio_resource,
            };
            let err = unsafe { DynamicDevice::from_entry_ptr(&entry as *const _) }
                .err()
                .expect("unsupported ABI version must fail");
            assert!(
                err.contains("ABI version") && err.contains(&bad_version.to_string()),
                "unexpected error for version {bad_version}: {err}"
            );
            assert!(
                !CALLBACK_INVOKED.load(Ordering::SeqCst),
                "plug-in callback invoked despite unsupported ABI version {bad_version}"
            );
        }
    }

    #[test]
    fn from_entry_ptr_loads_independently_defined_extended_v1_entry() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static DESTROY_CALLS: AtomicUsize = AtomicUsize::new(0);
        const INDEPENDENT_DESCRIPTOR: &str = concat!(
            "{",
            "\"name\":\"ExtendedV1Fixture\",",
            "\"vendor\":\"external\",",
            "\"version\":\"1.2.3\",",
            "\"description\":\"Independent extended V1 ABI fixture\",",
            "\"clap_id\":\"ext.v1.fixture\",",
            "\"lv2_uri\":\"urn:ext:v1-fixture\",",
            "\"vst3_class_id\":\"00112233445566778899aabbccddeeff\",",
            "\"features\":[\"audio-effect\"],",
            "\"bus_layouts\":[{\"main_inputs\":1,\"main_outputs\":1,\"aux_inputs\":[],\"aux_outputs\":[]}],",
            "\"params\":[{\"number\":1,\"name\":\"gain\",\"label\":\"Gain\",\"kind\":\"continuous\",",
            "\"default\":2.0,\"min\":0.0,\"max\":8.0,\"step\":0.1,\"choices\":[],",
            "\"scale\":\"linear\",\"hidden\":false,\"unit\":\"\",\"midi_cc\":null,\"smooth_ms\":0.0}],",
            "\"meters\":[\"out\"],",
            "\"displays\":[],",
            "\"resources\":[],",
            "\"latency\":12,",
            "\"tail\":24,",
            "\"midi_input\":\"none\",",
            "\"midi_output\":\"none\",",
            "\"nvoices\":null,",
            "\"ui_size\":null,",
            "\"retina\":false,",
            "\"has_serialize\":false",
            "}"
        );

        struct ExtInstance {
            gain: f64,
            last_out: f64,
        }

        // Independently declared C-ABI V1 layout (does not embed `GedkDeviceEntryV1`)
        // plus trailing extension fields so struct layout drift in V1 is caught directly.
        #[repr(C)]
        struct ExtendedDeviceEntryV1 {
            abi_version: u32,
            struct_size: u32,
            descriptor_json: unsafe extern "C" fn(*mut usize) -> *const u8,
            create: unsafe extern "C" fn() -> *mut c_void,
            destroy: unsafe extern "C" fn(*mut c_void),
            prepare: unsafe extern "C" fn(*mut c_void, f64, u32),
            reset: unsafe extern "C" fn(*mut c_void),
            process_f64: unsafe extern "C" fn(*mut c_void, *mut GedkProcessBlockF64V1),
            process_f32: unsafe extern "C" fn(*mut c_void, *mut GedkProcessBlockF32V1),
            get_param: unsafe extern "C" fn(*mut c_void, u32, *mut f64) -> bool,
            set_param: unsafe extern "C" fn(*mut c_void, u32, f64),
            schedule_param: unsafe extern "C" fn(*mut c_void, GedkParamChangeV1),
            set_max_voices: unsafe extern "C" fn(*mut c_void, u32),
            max_voices: unsafe extern "C" fn(*mut c_void) -> u32,
            latency_samples: unsafe extern "C" fn(*mut c_void) -> u32,
            tail_samples: unsafe extern "C" fn(*mut c_void) -> u32,
            save_state: unsafe extern "C" fn(*mut c_void, *mut u8, usize) -> usize,
            load_state: unsafe extern "C" fn(*mut c_void, *const u8, usize),
            read_meter: unsafe extern "C" fn(*mut c_void, u32, *mut f64) -> bool,
            write_meter: unsafe extern "C" fn(*mut c_void, u32, f64),
            display_buffer: unsafe extern "C" fn(*mut c_void, u32, *mut usize) -> *const f64,
            panel_push_event: unsafe extern "C" fn(*mut c_void, GedkPanelEventV1) -> bool,
            panel_render_rgba:
                unsafe extern "C" fn(*mut c_void, f64, *mut u8, usize, *mut u32, *mut u32) -> usize,
            panel_is_dirty: unsafe extern "C" fn(*mut c_void) -> bool,
            panel_set_colourway: unsafe extern "C" fn(*mut c_void, *const u8, usize),
            load_resource_bytes:
                unsafe extern "C" fn(*mut c_void, *const u8, usize, *const u8, usize),
            load_audio_resource:
                unsafe extern "C" fn(*mut c_void, *const u8, usize, u32, f64, *const f64, usize),
            extra_magic: u64,
            extra_flags: u64,
        }

        unsafe extern "C" fn ext_descriptor(out_len: *mut usize) -> *const u8 {
            if !out_len.is_null() {
                unsafe { *out_len = INDEPENDENT_DESCRIPTOR.len() };
            }
            INDEPENDENT_DESCRIPTOR.as_ptr()
        }
        unsafe extern "C" fn ext_create() -> *mut c_void {
            Box::into_raw(Box::new(ExtInstance {
                gain: 2.0,
                last_out: 0.0,
            })) as *mut c_void
        }
        unsafe extern "C" fn ext_destroy(handle: *mut c_void) {
            if !handle.is_null() {
                DESTROY_CALLS.fetch_add(1, Ordering::SeqCst);
                unsafe { drop(Box::from_raw(handle as *mut ExtInstance)) };
            }
        }
        unsafe extern "C" fn ext_prepare(_: *mut c_void, _: f64, _: u32) {}
        unsafe extern "C" fn ext_reset(handle: *mut c_void) {
            unsafe { (*(handle as *mut ExtInstance)).last_out = 0.0 };
        }
        unsafe extern "C" fn ext_process_f64(
            handle: *mut c_void,
            block: *mut GedkProcessBlockF64V1,
        ) {
            let inst = unsafe { &mut *(handle as *mut ExtInstance) };
            let block = unsafe { &*block };
            if block.num_input_buses == 0 || block.num_output_buses == 0 {
                return;
            }
            let in_bus = unsafe { &*block.input_buses };
            let out_bus = unsafe { &*block.output_buses };
            if in_bus.num_channels == 0 || out_bus.num_channels == 0 {
                return;
            }
            let frames = block.frames as usize;
            let inp = unsafe { std::slice::from_raw_parts(*in_bus.channels, frames) };
            let out = unsafe { std::slice::from_raw_parts_mut(*out_bus.channels, frames) };
            for i in 0..frames {
                let y = inp[i] * inst.gain;
                out[i] = y;
                inst.last_out = y;
            }
        }
        unsafe extern "C" fn ext_process_f32(_: *mut c_void, _: *mut GedkProcessBlockF32V1) {}
        unsafe extern "C" fn ext_get_param(handle: *mut c_void, idx: u32, out: *mut f64) -> bool {
            if idx != 0 || out.is_null() {
                return false;
            }
            unsafe { *out = (*(handle as *mut ExtInstance)).gain };
            true
        }
        unsafe extern "C" fn ext_set_param(handle: *mut c_void, idx: u32, value: f64) {
            if idx == 0 {
                unsafe { (*(handle as *mut ExtInstance)).gain = value };
            }
        }
        unsafe extern "C" fn ext_schedule_param(_: *mut c_void, _: GedkParamChangeV1) {}
        unsafe extern "C" fn ext_set_max_voices(_: *mut c_void, _: u32) {}
        unsafe extern "C" fn ext_max_voices(_: *mut c_void) -> u32 {
            1
        }
        unsafe extern "C" fn ext_latency(_: *mut c_void) -> u32 {
            12
        }
        unsafe extern "C" fn ext_tail(_: *mut c_void) -> u32 {
            24
        }
        unsafe extern "C" fn ext_save_state(_: *mut c_void, _: *mut u8, _: usize) -> usize {
            0
        }
        unsafe extern "C" fn ext_load_state(_: *mut c_void, _: *const u8, _: usize) {}
        unsafe extern "C" fn ext_read_meter(handle: *mut c_void, idx: u32, out: *mut f64) -> bool {
            if idx != 0 || out.is_null() {
                return false;
            }
            unsafe { *out = (*(handle as *mut ExtInstance)).last_out };
            true
        }
        unsafe extern "C" fn ext_write_meter(_: *mut c_void, _: u32, _: f64) {}
        unsafe extern "C" fn ext_display_buffer(
            _: *mut c_void,
            _: u32,
            out_len: *mut usize,
        ) -> *const f64 {
            if !out_len.is_null() {
                unsafe { *out_len = 0 };
            }
            std::ptr::null()
        }
        unsafe extern "C" fn ext_panel_push(_: *mut c_void, _: GedkPanelEventV1) -> bool {
            false
        }
        unsafe extern "C" fn ext_panel_render(
            _: *mut c_void,
            _: f64,
            _: *mut u8,
            _: usize,
            _: *mut u32,
            _: *mut u32,
        ) -> usize {
            0
        }
        unsafe extern "C" fn ext_panel_dirty(_: *mut c_void) -> bool {
            false
        }
        unsafe extern "C" fn ext_panel_colourway(_: *mut c_void, _: *const u8, _: usize) {}
        unsafe extern "C" fn ext_load_bytes(
            _: *mut c_void,
            _: *const u8,
            _: usize,
            _: *const u8,
            _: usize,
        ) {
        }
        unsafe extern "C" fn ext_load_audio(
            _: *mut c_void,
            _: *const u8,
            _: usize,
            _: u32,
            _: f64,
            _: *const f64,
            _: usize,
        ) {
        }

        let extended = Box::leak(Box::new(ExtendedDeviceEntryV1 {
            abi_version: GEDK_FX_DEVICE_ABI_VERSION_1,
            struct_size: std::mem::size_of::<ExtendedDeviceEntryV1>() as u32,
            descriptor_json: ext_descriptor,
            create: ext_create,
            destroy: ext_destroy,
            prepare: ext_prepare,
            reset: ext_reset,
            process_f64: ext_process_f64,
            process_f32: ext_process_f32,
            get_param: ext_get_param,
            set_param: ext_set_param,
            schedule_param: ext_schedule_param,
            set_max_voices: ext_set_max_voices,
            max_voices: ext_max_voices,
            latency_samples: ext_latency,
            tail_samples: ext_tail,
            save_state: ext_save_state,
            load_state: ext_load_state,
            read_meter: ext_read_meter,
            write_meter: ext_write_meter,
            display_buffer: ext_display_buffer,
            panel_push_event: ext_panel_push,
            panel_render_rgba: ext_panel_render,
            panel_is_dirty: ext_panel_dirty,
            panel_set_colourway: ext_panel_colourway,
            load_resource_bytes: ext_load_bytes,
            load_audio_resource: ext_load_audio,
            extra_magic: 0x5453_4658_0001_0002,
            extra_flags: 0x0000_0003,
        }));
        assert!(
            std::mem::size_of::<ExtendedDeviceEntryV1>() > std::mem::size_of::<GedkDeviceEntryV1>()
        );

        let before_destroys = DESTROY_CALLS.load(Ordering::SeqCst);
        {
            let mut dev = unsafe {
                DynamicDevice::from_entry_ptr(
                    extended as *const ExtendedDeviceEntryV1 as *const GedkDeviceEntryV1,
                )
            }
            .expect("extended V1 entry must load cleanly");

            assert_eq!(dev.spec().name, "ExtendedV1Fixture");
            assert_eq!(dev.latency_samples(), 12);
            assert_eq!(dev.tail_samples(), 24);
            assert_eq!(dev.get_param(0), Some(2.0));

            dev.set_param(0, 3.5);
            let inp = [1.0_f64, -2.0, 0.5, 4.0];
            let mut out = [0.0_f64; 4];
            let in_bus: [&[f64]; 1] = [&inp];
            let in_buses: [&[&[f64]]; 1] = [&in_bus];
            let mut out_bus: [&mut [f64]; 1] = [&mut out];
            let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
            let mut midi_out = MidiOutList::growing(0);
            let mut ctx = ProcessContext {
                input_buses: &in_buses,
                output_buses: &mut out_buses,
                frames: 4,
                transport: TransportInfo::default(),
                midi_in: &[],
                midi_out: &mut midi_out,
                param_changes: &[],
            };
            dev.process_buses(&mut ctx);
            assert_eq!(out, [3.5, -7.0, 1.75, 14.0]);
            assert_eq!(dev.read_meter(0), Some(14.0));
        }
        assert_eq!(DESTROY_CALLS.load(Ordering::SeqCst), before_destroys + 1);
    }

    #[test]
    fn descriptor_json_preserves_param_scale_skew_and_vst3_class_id() {
        use crate::spec::{BusLayoutSpec, ParamKind, ParamScale, ParamSpec, PluginFeature};
        use crate::testing::FakeNativeDsp;

        struct SkewedSpec;
        impl EffectSpec for SkewedSpec {
            type Dsp = FakeNativeDsp;
            const NAME: &'static str = "Skewed";
            const VENDOR: &'static str = "gedk";
            const VERSION: &'static str = "1.0.0";
            const DESCRIPTION: &'static str = "Skewed param test";
            const CLAP_ID: &'static str = "test.skewed";
            const LV2_URI: &'static str = "urn:test:skewed";
            const VST3_CLASS_ID: [u8; 16] = [
                0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
                0x32, 0x10,
            ];
            const FEATURES: &'static [PluginFeature] = &[PluginFeature::AudioEffect];
            const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];
            const PARAMS: &'static [ParamSpec] = &[
                ParamSpec {
                    number: 1,
                    name: "Freq",
                    label: "Freq",
                    kind: ParamKind::Continuous,
                    default: 1000.0,
                    min: 20.0,
                    max: 20_000.0,
                    step: 1.0,
                    choices: &[],
                    scale: ParamScale::Log(Some(1000.0)),
                    hidden: false,
                    unit: " Hz",
                    midi_cc: None,
                    smooth_ms: 0.0,
                },
                ParamSpec {
                    number: 2,
                    name: "Curve",
                    label: "Curve",
                    kind: ParamKind::Continuous,
                    default: 0.5,
                    min: 0.0,
                    max: 1.0,
                    step: 0.01,
                    choices: &[],
                    scale: ParamScale::Sqr(Some(2.5)),
                    hidden: false,
                    unit: "",
                    midi_cc: None,
                    smooth_ms: 0.0,
                },
            ];
        }

        let json = format_effect_descriptor_json::<SkewedSpec>();
        let parsed = parse_effect_descriptor_json(&json).expect("parse descriptor JSON");
        assert_eq!(parsed.vst3_class_id, SkewedSpec::VST3_CLASS_ID);
        assert_eq!(parsed.params[0].scale, ParamScale::Log(Some(1000.0)));
        assert_eq!(parsed.params[1].scale, ParamScale::Sqr(Some(2.5)));
    }

}
