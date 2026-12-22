//! Permissive MIT/Apache-2.0 Steinberg VST3 COM/C ABI definitions.
//!
//! Written directly against the public Steinberg VST3 binary interface specification
//! without linking GPL-3.0 `vst3-sys` (ADR 0007).
#![allow(dead_code)]

use std::ffi::{c_char, c_void};

pub type TResult = i32;
pub type TBool = u8;
pub type TChar = u16;
pub type Tuid = [u8; 16];
pub type FidString = *const c_char;
pub type ParamId = u32;
pub type ParamValue = f64;
pub type UnitId = i32;
pub type CtrlNumber = i16;
pub type MediaType = i32;
pub type BusDirection = i32;
pub type BusType = i32;
pub type IoMode = i32;
pub type SpeakerArrangement = u64;

#[cfg(target_os = "windows")]
pub const K_NO_INTERFACE: TResult = 0x8000_4002u32 as i32;
#[cfg(not(target_os = "windows"))]
pub const K_NO_INTERFACE: TResult = 0x8000_0004u32 as i32;

pub const K_RESULT_OK: TResult = 0;
pub const K_RESULT_TRUE: TResult = 0;
pub const K_RESULT_FALSE: TResult = 1;

#[cfg(target_os = "windows")]
pub const K_INVALID_ARGUMENT: TResult = 0x8007_0057u32 as i32;
#[cfg(not(target_os = "windows"))]
pub const K_INVALID_ARGUMENT: TResult = 0x8000_0003u32 as i32;

#[cfg(target_os = "windows")]
pub const K_NOT_IMPLEMENTED: TResult = 0x8000_4001u32 as i32;
#[cfg(not(target_os = "windows"))]
pub const K_NOT_IMPLEMENTED: TResult = 0x8000_0001u32 as i32;

pub const K_AUDIO: MediaType = 0;
pub const K_EVENT: MediaType = 1;

pub const K_INPUT: BusDirection = 0;
pub const K_OUTPUT: BusDirection = 1;

pub const K_MAIN: BusType = 0;
pub const K_AUX: BusType = 1;

pub const K_SAMPLE_32: i32 = 0;
pub const K_SAMPLE_64: i32 = 1;

pub const K_REALTIME: i32 = 0;

pub const K_IB_SEEK_SET: i32 = 0;
pub const K_IB_SEEK_CUR: i32 = 1;
pub const K_IB_SEEK_END: i32 = 2;

pub const K_CAN_AUTOMATE: i32 = 1 << 0;
pub const K_IS_READ_ONLY: i32 = 1 << 1;
pub const K_IS_LIST: i32 = 1 << 3;
pub const K_IS_HIDDEN: i32 = 1 << 4;
pub const K_IS_BYPASS: i32 = 1 << 16;

pub const K_NOTE_ON_EVENT: u16 = 0;
pub const K_NOTE_OFF_EVENT: u16 = 1;
pub const K_DATA_EVENT: u16 = 2;
pub const K_POLY_PRESSURE_EVENT: u16 = 3;
pub const K_LEGACY_MIDI_CC_OUT_EVENT: u16 = 65535;

pub const K_CTRL_AFTERTOUCH: i16 = 128;
pub const K_CTRL_PITCH_BEND: i16 = 129;
pub const VST3_MIDI_CTRL_COUNT: usize = 130;

// VST3 `ProcessContext::StatesAndFlags`.
pub const K_PLAYING: u32 = 1 << 1;
pub const K_CYCLE_ACTIVE: u32 = 1 << 2;
pub const K_RECORDING: u32 = 1 << 3;
pub const K_SYSTEM_TIME_VALID: u32 = 1 << 8;
pub const K_PROJECT_TIME_MUSIC_VALID: u32 = 1 << 9;
pub const K_TEMPO_VALID: u32 = 1 << 10;
pub const K_BAR_POSITION_VALID: u32 = 1 << 11;
pub const K_CYCLE_VALID: u32 = 1 << 12;
pub const K_TIME_SIG_VALID: u32 = 1 << 13;
pub const K_CONT_TIME_VALID: u32 = 1 << 17;

/// Maps a channel count to a canonical Steinberg VST3 speaker arrangement bitmask.
pub const fn speaker_arrangement_for_channels(channels: u32) -> SpeakerArrangement {
    match channels {
        0 => 0,
        1 => 1 << 19, // kMono (kSpeakerM)
        2 => 0x0003,  // kStereo (L | R)
        3 => 0x0007,  // k30Cine (L | R | C)
        4 => 0x0033,  // k40Music (L | R | Ls | Rs)
        5 => 0x0037,  // k50
        6 => 0x003F,  // k51
        7 => 0x00F7,  // k70Cine
        8 => 0x00FF,  // k71Cine
        n => {
            if n >= 64 {
                u64::MAX
            } else {
                (1u64 << n) - 1
            }
        }
    }
}

/// Encodes four 32-bit words into a platform-order COM `TUID`.
pub const fn inline_uid(l1: u32, l2: u32, l3: u32, l4: u32) -> Tuid {
    #[cfg(target_os = "windows")]
    {
        [
            (l1 & 0x0000_00FF) as u8,
            ((l1 & 0x0000_FF00) >> 8) as u8,
            ((l1 & 0x00FF_0000) >> 16) as u8,
            ((l1 & 0xFF00_0000) >> 24) as u8,
            ((l2 & 0x00FF_0000) >> 16) as u8,
            ((l2 & 0xFF00_0000) >> 24) as u8,
            (l2 & 0x0000_00FF) as u8,
            ((l2 & 0x0000_FF00) >> 8) as u8,
            ((l3 & 0xFF00_0000) >> 24) as u8,
            ((l3 & 0x00FF_0000) >> 16) as u8,
            ((l3 & 0x0000_FF00) >> 8) as u8,
            (l3 & 0x0000_00FF) as u8,
            ((l4 & 0xFF00_0000) >> 24) as u8,
            ((l4 & 0x00FF_0000) >> 16) as u8,
            ((l4 & 0x0000_FF00) >> 8) as u8,
            (l4 & 0x0000_00FF) as u8,
        ]
    }
    #[cfg(not(target_os = "windows"))]
    {
        [
            ((l1 & 0xFF00_0000) >> 24) as u8,
            ((l1 & 0x00FF_0000) >> 16) as u8,
            ((l1 & 0x0000_FF00) >> 8) as u8,
            (l1 & 0x0000_00FF) as u8,
            ((l2 & 0xFF00_0000) >> 24) as u8,
            ((l2 & 0x00FF_0000) >> 16) as u8,
            ((l2 & 0x0000_FF00) >> 8) as u8,
            (l2 & 0x0000_00FF) as u8,
            ((l3 & 0xFF00_0000) >> 24) as u8,
            ((l3 & 0x00FF_0000) >> 16) as u8,
            ((l3 & 0x0000_FF00) >> 8) as u8,
            (l3 & 0x0000_00FF) as u8,
            ((l4 & 0xFF00_0000) >> 24) as u8,
            ((l4 & 0x00FF_0000) >> 16) as u8,
            ((l4 & 0x0000_FF00) >> 8) as u8,
            (l4 & 0x0000_00FF) as u8,
        ]
    }
}

/// Converts a platform-order `TUID` into canonical cross-platform big-endian bytes.
pub const fn canonical_fuid_from_platform(uid: Tuid) -> [u8; 16] {
    #[cfg(target_os = "windows")]
    {
        [
            uid[3], uid[2], uid[1], uid[0], uid[5], uid[4], uid[7], uid[6], uid[8], uid[9],
            uid[10], uid[11], uid[12], uid[13], uid[14], uid[15],
        ]
    }
    #[cfg(not(target_os = "windows"))]
    {
        uid
    }
}

pub const IID_FUNKNOWN: Tuid = inline_uid(0x0000_0000, 0x0000_0000, 0xC000_0000, 0x0000_0046);
pub const IID_IPLUGIN_BASE: Tuid = inline_uid(0x2288_8DDB, 0x156E_45AE, 0x8358_B348, 0x0819_0625);
pub const IID_IPLUGIN_FACTORY: Tuid =
    inline_uid(0x7A4D_811C, 0x5211_4A1F, 0xAED9_D2EE, 0x0B43_BF9F);
pub const IID_IPLUGIN_FACTORY2: Tuid =
    inline_uid(0x0007_B650, 0xF24B_4C0B, 0xA464_EDB9, 0xF00B_2ABB);
pub const IID_IBSTREAM: Tuid = inline_uid(0xC3BF_6EA2, 0x3099_4752, 0x9B6B_F990, 0x1EE3_3E9B);
pub const IID_ICOMPONENT: Tuid = inline_uid(0xE831_FF31, 0xF2D5_4301, 0x928E_BBEE, 0x2569_7802);
pub const IID_IAUDIO_PROCESSOR: Tuid =
    inline_uid(0x4204_3F99, 0xB7DA_453C, 0xA569_E79D, 0x9AAE_C33D);
pub const IID_IEDIT_CONTROLLER: Tuid =
    inline_uid(0xDCD7_BBE3, 0x7742_448D, 0xA874_AACC, 0x979C_759E);
pub const IID_IMIDI_MAPPING: Tuid = inline_uid(0xDF0F_F9F7, 0x49B7_4669, 0xB63A_B732, 0x7ADB_F5E5);
pub const IID_ICOMPONENT_HANDLER: Tuid =
    inline_uid(0x93A0_BEA3, 0x0BD0_45DB, 0x8E89_0B0C, 0xC1E4_6AC6);
pub const IID_IPARAM_VALUE_QUEUE: Tuid =
    inline_uid(0x0126_3A18, 0xED07_4F6F, 0x98C9_D356, 0x4686_F9BA);
pub const IID_IPARAMETER_CHANGES: Tuid =
    inline_uid(0xA477_9663, 0x0BB6_4A56, 0xB443_84A8, 0x466F_EB9D);
pub const IID_IEVENT_LIST: Tuid = inline_uid(0x3A2C_4214, 0x3463_49FE, 0xB2C4_F397, 0xB969_5A44);
pub const IID_IHOST_APPLICATION: Tuid =
    inline_uid(0x58E5_95CC, 0xDB2D_4969, 0x8B6A_AF8C, 0x36A6_64E5);
pub const IID_IPLUG_VIEW: Tuid = inline_uid(0x5BC3_2507, 0xD060_49EA, 0xA615_1B52, 0x2B75_5B29);
pub const IID_IPLUG_FRAME: Tuid = inline_uid(0x367F_AF01, 0xAFA9_4693, 0x8D4D_A2A0, 0xED08_82A3);
pub const IID_IPLUG_VIEW_CONTENT_SCALE_SUPPORT: Tuid =
    inline_uid(0x65ED_9690, 0x8AC4_4525, 0x8AAD_EF7A, 0x72EA_703F);

#[repr(C)]
pub struct FUnknownVtbl {
    pub query_interface:
        unsafe extern "system" fn(*mut c_void, *const Tuid, *mut *mut c_void) -> TResult,
    pub add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    pub release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
pub struct IPluginBaseVtbl {
    pub base: FUnknownVtbl,
    pub initialize: unsafe extern "system" fn(*mut c_void, *mut c_void) -> TResult,
    pub terminate: unsafe extern "system" fn(*mut c_void) -> TResult,
}

#[repr(C)]
pub struct PFactoryInfo {
    pub vendor: [c_char; 64],
    pub url: [c_char; 256],
    pub email: [c_char; 128],
    pub flags: i32,
}

#[repr(C)]
pub struct PClassInfo {
    pub cid: Tuid,
    pub cardinality: i32,
    pub category: [c_char; 32],
    pub name: [c_char; 64],
}

#[repr(C)]
pub struct PClassInfo2 {
    pub cid: Tuid,
    pub cardinality: i32,
    pub category: [c_char; 32],
    pub name: [c_char; 64],
    pub class_flags: u32,
    pub sub_categories: [c_char; 128],
    pub vendor: [c_char; 64],
    pub version: [c_char; 64],
    pub sdk_version: [c_char; 64],
}

#[repr(C)]
pub struct IPluginFactoryVtbl {
    pub base: FUnknownVtbl,
    pub get_factory_info: unsafe extern "system" fn(*mut c_void, *mut PFactoryInfo) -> TResult,
    pub count_classes: unsafe extern "system" fn(*mut c_void) -> i32,
    pub get_class_info: unsafe extern "system" fn(*mut c_void, i32, *mut PClassInfo) -> TResult,
    pub create_instance: unsafe extern "system" fn(
        *mut c_void,
        *const Tuid,
        *const Tuid,
        *mut *mut c_void,
    ) -> TResult,
}

#[repr(C)]
pub struct IPluginFactory2Vtbl {
    pub base: IPluginFactoryVtbl,
    pub get_class_info2: unsafe extern "system" fn(*mut c_void, i32, *mut PClassInfo2) -> TResult,
}

#[repr(C)]
pub struct IBStreamVtbl {
    pub base: FUnknownVtbl,
    pub read: unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *mut i32) -> TResult,
    pub write: unsafe extern "system" fn(*mut c_void, *const c_void, i32, *mut i32) -> TResult,
    pub seek: unsafe extern "system" fn(*mut c_void, i64, i32, *mut i64) -> TResult,
    pub tell: unsafe extern "system" fn(*mut c_void, *mut i64) -> TResult,
}

#[repr(C)]
pub struct BusInfo {
    pub media_type: MediaType,
    pub direction: BusDirection,
    pub channel_count: i32,
    pub name: [TChar; 128],
    pub bus_type: BusType,
    pub flags: u32,
}

#[repr(C)]
pub struct RoutingInfo {
    pub media_type: MediaType,
    pub bus_index: i32,
    pub channel: i32,
}

#[repr(C)]
pub struct IComponentVtbl {
    pub base: IPluginBaseVtbl,
    pub get_controller_class_id: unsafe extern "system" fn(*mut c_void, *mut Tuid) -> TResult,
    pub set_io_mode: unsafe extern "system" fn(*mut c_void, IoMode) -> TResult,
    pub get_bus_count: unsafe extern "system" fn(*mut c_void, MediaType, BusDirection) -> i32,
    pub get_bus_info: unsafe extern "system" fn(
        *mut c_void,
        MediaType,
        BusDirection,
        i32,
        *mut BusInfo,
    ) -> TResult,
    pub get_routing_info:
        unsafe extern "system" fn(*mut c_void, *mut RoutingInfo, *mut RoutingInfo) -> TResult,
    pub activate_bus:
        unsafe extern "system" fn(*mut c_void, MediaType, BusDirection, i32, TBool) -> TResult,
    pub set_active: unsafe extern "system" fn(*mut c_void, TBool) -> TResult,
    pub set_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> TResult,
    pub get_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> TResult,
}

#[repr(C)]
pub struct ProcessSetup {
    pub process_mode: i32,
    pub symbolic_sample_size: i32,
    pub max_samples_per_block: i32,
    pub sample_rate: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AudioBusBuffers {
    pub num_channels: i32,
    pub silence_flags: u64,
    pub channel_buffers_32: *mut *mut f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameRate {
    pub frames_per_second: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Chord {
    pub key_note: u8,
    pub root_note: u8,
    pub chord_mask: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessContext {
    pub state: u32,
    pub sample_rate: f64,
    pub project_time_samples: i64,
    pub system_time: i64,
    pub continuous_time_samples: i64,
    pub project_time_music: f64,
    pub bar_position_music: f64,
    pub cycle_start_music: f64,
    pub cycle_end_music: f64,
    pub tempo: f64,
    pub time_sig_num: i32,
    pub time_sig_den: i32,
    pub chord: Chord,
    pub smpte_offset_subframes: i32,
    pub frame_rate: FrameRate,
    pub samples_to_next_clock: i64,
}

#[repr(C)]
pub struct ProcessData {
    pub process_mode: i32,
    pub symbolic_sample_size: i32,
    pub num_samples: i32,
    pub num_inputs: i32,
    pub num_outputs: i32,
    pub inputs: *mut AudioBusBuffers,
    pub outputs: *mut AudioBusBuffers,
    pub input_parameter_changes: *mut c_void,
    pub output_parameter_changes: *mut c_void,
    pub input_events: *mut c_void,
    pub output_events: *mut c_void,
    pub process_context: *mut ProcessContext,
}

#[repr(C)]
pub struct IAudioProcessorVtbl {
    pub base: FUnknownVtbl,
    pub set_bus_arrangements: unsafe extern "system" fn(
        *mut c_void,
        *mut SpeakerArrangement,
        i32,
        *mut SpeakerArrangement,
        i32,
    ) -> TResult,
    pub get_bus_arrangement: unsafe extern "system" fn(
        *mut c_void,
        BusDirection,
        i32,
        *mut SpeakerArrangement,
    ) -> TResult,
    pub can_process_sample_size: unsafe extern "system" fn(*mut c_void, i32) -> TResult,
    pub get_latency_samples: unsafe extern "system" fn(*mut c_void) -> u32,
    pub setup_processing: unsafe extern "system" fn(*mut c_void, *mut ProcessSetup) -> TResult,
    pub set_processing: unsafe extern "system" fn(*mut c_void, TBool) -> TResult,
    pub process: unsafe extern "system" fn(*mut c_void, *mut ProcessData) -> TResult,
    pub get_tail_samples: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
pub struct ParameterInfo {
    pub id: ParamId,
    pub title: [TChar; 128],
    pub short_title: [TChar; 128],
    pub units: [TChar; 128],
    pub step_count: i32,
    pub default_normalized_value: ParamValue,
    pub unit_id: UnitId,
    pub flags: i32,
}

#[repr(C)]
pub struct IEditControllerVtbl {
    pub base: IPluginBaseVtbl,
    pub set_component_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> TResult,
    pub set_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> TResult,
    pub get_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> TResult,
    pub get_parameter_count: unsafe extern "system" fn(*mut c_void) -> i32,
    pub get_parameter_info:
        unsafe extern "system" fn(*mut c_void, i32, *mut ParameterInfo) -> TResult,
    pub get_param_string_by_value:
        unsafe extern "system" fn(*mut c_void, ParamId, ParamValue, *mut TChar) -> TResult,
    pub get_param_value_by_string:
        unsafe extern "system" fn(*mut c_void, ParamId, *const TChar, *mut ParamValue) -> TResult,
    pub normalized_param_to_plain:
        unsafe extern "system" fn(*mut c_void, ParamId, ParamValue) -> ParamValue,
    pub plain_param_to_normalized:
        unsafe extern "system" fn(*mut c_void, ParamId, ParamValue) -> ParamValue,
    pub get_param_normalized: unsafe extern "system" fn(*mut c_void, ParamId) -> ParamValue,
    pub set_param_normalized:
        unsafe extern "system" fn(*mut c_void, ParamId, ParamValue) -> TResult,
    pub set_component_handler: unsafe extern "system" fn(*mut c_void, *mut c_void) -> TResult,
    pub create_view: unsafe extern "system" fn(*mut c_void, FidString) -> *mut c_void,
}

#[repr(C)]
pub struct IMidiMappingVtbl {
    pub base: FUnknownVtbl,
    pub get_midi_controller_assignment:
        unsafe extern "system" fn(*mut c_void, i32, i16, CtrlNumber, *mut ParamId) -> TResult,
}

#[repr(C)]
pub struct IComponentHandlerVtbl {
    pub base: FUnknownVtbl,
    pub begin_edit: unsafe extern "system" fn(*mut c_void, ParamId) -> TResult,
    pub perform_edit: unsafe extern "system" fn(*mut c_void, ParamId, ParamValue) -> TResult,
    pub end_edit: unsafe extern "system" fn(*mut c_void, ParamId) -> TResult,
    pub restart_component: unsafe extern "system" fn(*mut c_void, i32) -> TResult,
}

#[repr(C)]
pub struct IHostApplicationVtbl {
    pub base: FUnknownVtbl,
    pub get_name: unsafe extern "system" fn(*mut c_void, *mut TChar) -> TResult,
    pub create_instance:
        unsafe extern "system" fn(*mut c_void, *mut Tuid, *mut Tuid, *mut *mut c_void) -> TResult,
}

#[repr(C)]
pub struct IParamValueQueueVtbl {
    pub base: FUnknownVtbl,
    pub get_parameter_id: unsafe extern "system" fn(*mut c_void) -> ParamId,
    pub get_point_count: unsafe extern "system" fn(*mut c_void) -> i32,
    pub get_point:
        unsafe extern "system" fn(*mut c_void, i32, *mut i32, *mut ParamValue) -> TResult,
    pub add_point: unsafe extern "system" fn(*mut c_void, i32, ParamValue, *mut i32) -> TResult,
}

#[repr(C)]
pub struct IParameterChangesVtbl {
    pub base: FUnknownVtbl,
    pub get_parameter_count: unsafe extern "system" fn(*mut c_void) -> i32,
    pub get_parameter_data: unsafe extern "system" fn(*mut c_void, i32) -> *mut c_void,
    pub add_parameter_data:
        unsafe extern "system" fn(*mut c_void, *const ParamId, *mut i32) -> *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NoteOnEvent {
    pub channel: i16,
    pub pitch: i16,
    pub tuning: f32,
    pub velocity: f32,
    pub length: i32,
    pub note_id: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NoteOffEvent {
    pub channel: i16,
    pub pitch: i16,
    pub velocity: f32,
    pub note_id: i32,
    pub tuning: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DataEvent {
    pub size: u32,
    pub data_type: u32,
    pub bytes: *const u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PolyPressureEvent {
    pub channel: i16,
    pub pitch: i16,
    pub pressure: f32,
    pub note_id: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NoteExpressionValueEvent {
    pub type_id: u32,
    pub note_id: i32,
    pub value: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NoteExpressionTextEvent {
    pub type_id: u32,
    pub note_id: i32,
    pub text_len: u32,
    pub text: *const TChar,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct LegacyMidiCcOutEvent {
    pub control_number: u8,
    pub channel: i8,
    pub value: i8,
    pub value2: i8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union EventPayload {
    pub note_on: NoteOnEvent,
    pub note_off: NoteOffEvent,
    pub data: DataEvent,
    pub poly_pressure: PolyPressureEvent,
    pub note_expression_value: NoteExpressionValueEvent,
    pub note_expression_text: NoteExpressionTextEvent,
    pub midi_cc_out: LegacyMidiCcOutEvent,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Event {
    pub bus_index: i32,
    pub sample_offset: i32,
    pub ppq_position: f64,
    pub flags: u16,
    pub event_type: u16,
    pub payload: EventPayload,
}

#[repr(C)]
pub struct IEventListVtbl {
    pub base: FUnknownVtbl,
    pub get_event_count: unsafe extern "system" fn(*mut c_void) -> i32,
    pub get_event: unsafe extern "system" fn(*mut c_void, i32, *mut Event) -> TResult,
    pub add_event: unsafe extern "system" fn(*mut c_void, *mut Event) -> TResult,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub struct IPlugViewVtbl {
    pub base: FUnknownVtbl,
    pub is_platform_type_supported: unsafe extern "system" fn(*mut c_void, FidString) -> TResult,
    pub attached: unsafe extern "system" fn(*mut c_void, *mut c_void, FidString) -> TResult,
    pub removed: unsafe extern "system" fn(*mut c_void) -> TResult,
    pub on_wheel: unsafe extern "system" fn(*mut c_void, f32) -> TResult,
    pub on_key_down: unsafe extern "system" fn(*mut c_void, TChar, i16, i16) -> TResult,
    pub on_key_up: unsafe extern "system" fn(*mut c_void, TChar, i16, i16) -> TResult,
    pub get_size: unsafe extern "system" fn(*mut c_void, *mut ViewRect) -> TResult,
    pub on_size: unsafe extern "system" fn(*mut c_void, *mut ViewRect) -> TResult,
    pub on_focus: unsafe extern "system" fn(*mut c_void, TBool) -> TResult,
    pub set_frame: unsafe extern "system" fn(*mut c_void, *mut c_void) -> TResult,
    pub can_resize: unsafe extern "system" fn(*mut c_void) -> TResult,
    pub check_size_constraint: unsafe extern "system" fn(*mut c_void, *mut ViewRect) -> TResult,
}

#[repr(C)]
pub struct IPlugFrameVtbl {
    pub base: FUnknownVtbl,
    pub resize_view: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut ViewRect) -> TResult,
}

#[repr(C)]
pub struct IPlugViewContentScaleSupportVtbl {
    pub base: FUnknownVtbl,
    pub set_scale_factor: unsafe extern "system" fn(*mut c_void, f32) -> TResult,
}

/// Calls `FUnknown::queryInterface` on a raw COM interface pointer.
pub unsafe fn com_query_interface(obj: *mut c_void, iid: &Tuid) -> Option<*mut c_void> {
    if obj.is_null() {
        return None;
    }
    let vtbl = unsafe { *(obj as *const *const FUnknownVtbl) };
    let mut out = std::ptr::null_mut();
    let res = unsafe { ((*vtbl).query_interface)(obj, iid as *const Tuid, &mut out) };
    if res == K_RESULT_OK && !out.is_null() {
        Some(out)
    } else {
        None
    }
}

/// Calls `FUnknown::release` on a non-null COM interface pointer.
pub unsafe fn com_release(obj: *mut c_void) {
    if !obj.is_null() {
        let vtbl = unsafe { *(obj as *const *const FUnknownVtbl) };
        unsafe { ((*vtbl).release)(obj) };
    }
}
