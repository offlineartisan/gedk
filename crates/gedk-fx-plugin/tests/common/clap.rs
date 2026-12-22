//! Minimal CLAP 1.2 host over the C ABI, shared by the plug-in tests.

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;

use libloading::Library;

pub const CLAP_NAME_SIZE: usize = 256;
pub const CLAP_PATH_SIZE: usize = 1024;
pub const CLAP_CORE_EVENT_SPACE_ID: u16 = 0;

pub const CLAP_EVENT_NOTE_ON: u16 = 0;
pub const CLAP_EVENT_NOTE_OFF: u16 = 1;
pub const CLAP_EVENT_PARAM_VALUE: u16 = 5;
pub const CLAP_EVENT_PARAM_GESTURE_BEGIN: u16 = 7;
pub const CLAP_EVENT_PARAM_GESTURE_END: u16 = 8;
pub const CLAP_EVENT_MIDI: u16 = 10;

pub const CLAP_PARAM_IS_STEPPED: u32 = 1 << 0;
pub const CLAP_PARAM_IS_AUTOMATABLE: u32 = 1 << 5;
pub const CLAP_PARAM_IS_ENUM: u32 = 1 << 16;

pub const CLAP_NOTE_DIALECT_CLAP: u32 = 1 << 0;
pub const CLAP_NOTE_DIALECT_MIDI: u32 = 1 << 1;

pub const CLAP_PROCESS_CONTINUE: i32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClapVersion {
    pub major: u32,
    pub minor: u32,
    pub revision: u32,
}

#[repr(C)]
pub struct ClapPluginEntry {
    pub clap_version: ClapVersion,
    pub init: unsafe extern "C" fn(*const c_char) -> bool,
    pub deinit: unsafe extern "C" fn(),
    pub get_factory: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

#[repr(C)]
pub struct ClapPluginDescriptor {
    pub clap_version: ClapVersion,
    pub id: *const c_char,
    pub name: *const c_char,
    pub vendor: *const c_char,
    pub url: *const c_char,
    pub manual_url: *const c_char,
    pub support_url: *const c_char,
    pub version: *const c_char,
    pub description: *const c_char,
    pub features: *const *const c_char,
}

#[repr(C)]
pub struct ClapHost {
    pub clap_version: ClapVersion,
    pub host_data: *mut c_void,
    pub name: *const c_char,
    pub vendor: *const c_char,
    pub url: *const c_char,
    pub version: *const c_char,
    pub get_extension: unsafe extern "C" fn(*const ClapHost, *const c_char) -> *const c_void,
    pub request_restart: unsafe extern "C" fn(*const ClapHost),
    pub request_process: unsafe extern "C" fn(*const ClapHost),
    pub request_callback: unsafe extern "C" fn(*const ClapHost),
}

#[repr(C)]
pub struct ClapPluginFactory {
    pub get_plugin_count: unsafe extern "C" fn(*const ClapPluginFactory) -> u32,
    pub get_plugin_descriptor:
        unsafe extern "C" fn(*const ClapPluginFactory, u32) -> *const ClapPluginDescriptor,
    pub create_plugin: unsafe extern "C" fn(
        *const ClapPluginFactory,
        *const ClapHost,
        *const c_char,
    ) -> *const ClapPlugin,
}

#[repr(C)]
pub struct ClapPlugin {
    pub desc: *const ClapPluginDescriptor,
    pub plugin_data: *mut c_void,
    pub init: unsafe extern "C" fn(*const ClapPlugin) -> bool,
    pub destroy: unsafe extern "C" fn(*const ClapPlugin),
    pub activate: unsafe extern "C" fn(*const ClapPlugin, f64, u32, u32) -> bool,
    pub deactivate: unsafe extern "C" fn(*const ClapPlugin),
    pub start_processing: unsafe extern "C" fn(*const ClapPlugin) -> bool,
    pub stop_processing: unsafe extern "C" fn(*const ClapPlugin),
    pub reset: unsafe extern "C" fn(*const ClapPlugin),
    pub process: unsafe extern "C" fn(*const ClapPlugin, *const ClapProcess) -> i32,
    pub get_extension: unsafe extern "C" fn(*const ClapPlugin, *const c_char) -> *const c_void,
    pub on_main_thread: unsafe extern "C" fn(*const ClapPlugin),
}

#[repr(C)]
pub struct ClapAudioBuffer {
    pub data32: *mut *mut f32,
    pub data64: *mut *mut f64,
    pub channel_count: u32,
    pub latency: u32,
    pub constant_mask: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClapEventHeader {
    pub size: u32,
    pub time: u32,
    pub space_id: u16,
    pub event_type: u16,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClapEventParamValue {
    pub header: ClapEventHeader,
    pub param_id: u32,
    pub cookie: *mut c_void,
    pub note_id: i32,
    pub port_index: i16,
    pub channel: i16,
    pub key: i16,
    pub value: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClapEventParamGesture {
    pub header: ClapEventHeader,
    pub param_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClapEventNote {
    pub header: ClapEventHeader,
    pub note_id: i32,
    pub port_index: i16,
    pub channel: i16,
    pub key: i16,
    pub velocity: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClapEventMidi {
    pub header: ClapEventHeader,
    pub port_index: u16,
    pub data: [u8; 3],
}

#[repr(C)]
pub struct ClapInputEvents {
    pub ctx: *mut c_void,
    pub size: unsafe extern "C" fn(*const ClapInputEvents) -> u32,
    pub get: unsafe extern "C" fn(*const ClapInputEvents, u32) -> *const ClapEventHeader,
}

#[repr(C)]
pub struct ClapOutputEvents {
    pub ctx: *mut c_void,
    pub try_push: unsafe extern "C" fn(*const ClapOutputEvents, *const ClapEventHeader) -> bool,
}

#[repr(C)]
pub struct ClapProcess {
    pub steady_time: i64,
    pub frames_count: u32,
    pub transport: *const c_void,
    pub audio_inputs: *const ClapAudioBuffer,
    pub audio_outputs: *mut ClapAudioBuffer,
    pub audio_inputs_count: u32,
    pub audio_outputs_count: u32,
    pub in_events: *const ClapInputEvents,
    pub out_events: *const ClapOutputEvents,
}

#[repr(C)]
pub struct ClapAudioPortInfo {
    pub id: u32,
    pub name: [c_char; CLAP_NAME_SIZE],
    pub flags: u32,
    pub channel_count: u32,
    pub port_type: *const c_char,
    pub in_place_pair: u32,
}

#[repr(C)]
pub struct ClapPluginAudioPorts {
    pub count: unsafe extern "C" fn(*const ClapPlugin, bool) -> u32,
    pub get: unsafe extern "C" fn(*const ClapPlugin, u32, bool, *mut ClapAudioPortInfo) -> bool,
}

#[repr(C)]
pub struct ClapNotePortInfo {
    pub id: u32,
    pub supported_dialects: u32,
    pub preferred_dialect: u32,
    pub name: [c_char; CLAP_NAME_SIZE],
}

#[repr(C)]
pub struct ClapPluginNotePorts {
    pub count: unsafe extern "C" fn(*const ClapPlugin, bool) -> u32,
    pub get: unsafe extern "C" fn(*const ClapPlugin, u32, bool, *mut ClapNotePortInfo) -> bool,
}

#[repr(C)]
pub struct ClapParamInfo {
    pub id: u32,
    pub flags: u32,
    pub cookie: *mut c_void,
    pub name: [c_char; CLAP_NAME_SIZE],
    pub module: [c_char; CLAP_PATH_SIZE],
    pub min_value: f64,
    pub max_value: f64,
    pub default_value: f64,
}

#[repr(C)]
pub struct ClapPluginParams {
    pub count: unsafe extern "C" fn(*const ClapPlugin) -> u32,
    pub get_info: unsafe extern "C" fn(*const ClapPlugin, u32, *mut ClapParamInfo) -> bool,
    pub get_value: unsafe extern "C" fn(*const ClapPlugin, u32, *mut f64) -> bool,
    pub value_to_text: unsafe extern "C" fn(*const ClapPlugin, u32, f64, *mut c_char, u32) -> bool,
    pub text_to_value:
        unsafe extern "C" fn(*const ClapPlugin, u32, *const c_char, *mut f64) -> bool,
    pub flush:
        unsafe extern "C" fn(*const ClapPlugin, *const ClapInputEvents, *const ClapOutputEvents),
}

#[repr(C)]
pub struct ClapOStream {
    pub ctx: *mut c_void,
    pub write: unsafe extern "C" fn(*const ClapOStream, *const c_void, u64) -> i64,
}

#[repr(C)]
pub struct ClapIStream {
    pub ctx: *mut c_void,
    pub read: unsafe extern "C" fn(*const ClapIStream, *mut c_void, u64) -> i64,
}

#[repr(C)]
pub struct ClapPluginState {
    pub save: unsafe extern "C" fn(*const ClapPlugin, *const ClapOStream) -> bool,
    pub load: unsafe extern "C" fn(*const ClapPlugin, *const ClapIStream) -> bool,
}

#[repr(C)]
pub struct ClapPluginLatency {
    pub get: unsafe extern "C" fn(*const ClapPlugin) -> u32,
}

#[repr(C)]
pub struct ClapPluginTail {
    pub get: unsafe extern "C" fn(*const ClapPlugin) -> u32,
}

#[repr(C)]
pub struct ClapPluginGui {
    pub is_api_supported: unsafe extern "C" fn(*const ClapPlugin, *const c_char, bool) -> bool,
    pub get_preferred_api:
        unsafe extern "C" fn(*const ClapPlugin, *mut *const c_char, *mut bool) -> bool,
    pub create: unsafe extern "C" fn(*const ClapPlugin, *const c_char, bool) -> bool,
    pub destroy: unsafe extern "C" fn(*const ClapPlugin),
    pub set_scale: unsafe extern "C" fn(*const ClapPlugin, f64) -> bool,
    pub get_size: unsafe extern "C" fn(*const ClapPlugin, *mut u32, *mut u32) -> bool,
    pub can_resize: unsafe extern "C" fn(*const ClapPlugin) -> bool,
    pub get_resize_hints: unsafe extern "C" fn(*const ClapPlugin, *mut c_void) -> bool,
    pub adjust_size: unsafe extern "C" fn(*const ClapPlugin, *mut u32, *mut u32) -> bool,
    pub set_size: unsafe extern "C" fn(*const ClapPlugin, u32, u32) -> bool,
    pub set_parent: unsafe extern "C" fn(*const ClapPlugin, *const c_void) -> bool,
    pub set_transient: unsafe extern "C" fn(*const ClapPlugin, *const c_void) -> bool,
    pub suggest_title: unsafe extern "C" fn(*const ClapPlugin, *const c_char),
    pub show: unsafe extern "C" fn(*const ClapPlugin) -> bool,
    pub hide: unsafe extern "C" fn(*const ClapPlugin) -> bool,
}

// --- Test host helper ---

unsafe extern "C" fn host_get_ext(_host: *const ClapHost, _id: *const c_char) -> *const c_void {
    ptr::null()
}
unsafe extern "C" fn host_noop(_host: *const ClapHost) {}

#[derive(Debug, Clone, PartialEq)]
pub enum OutEvent {
    GestureBegin(u32),
    ParamValue(u32, f64),
    GestureEnd(u32),
    /// A note event that the plug-in sent: its sample, whether the note starts, its
    /// channel and its key.
    Note {
        time: u32,
        on: bool,
        channel: i16,
        key: i16,
    },
    /// A MIDI event that the plug-in sent: its sample and its three bytes.
    Midi {
        time: u32,
        data: [u8; 3],
    },
}

pub enum InEvent {
    ParamValue(ClapEventParamValue),
    Note(ClapEventNote),
    Midi(ClapEventMidi),
}

impl InEvent {
    pub fn as_header_ptr(&self) -> *const ClapEventHeader {
        match self {
            InEvent::ParamValue(e) => &e.header,
            InEvent::Note(e) => &e.header,
            InEvent::Midi(e) => &e.header,
        }
    }
}

unsafe extern "C" fn in_events_size(list: *const ClapInputEvents) -> u32 {
    let vec = unsafe { &*((*list).ctx as *const Vec<InEvent>) };
    vec.len() as u32
}

unsafe extern "C" fn in_events_get(
    list: *const ClapInputEvents,
    idx: u32,
) -> *const ClapEventHeader {
    let vec = unsafe { &*((*list).ctx as *const Vec<InEvent>) };
    vec[idx as usize].as_header_ptr()
}

unsafe extern "C" fn out_events_push(
    list: *const ClapOutputEvents,
    hdr: *const ClapEventHeader,
) -> bool {
    let out = unsafe { &mut *((*list).ctx as *mut Vec<OutEvent>) };
    let h = unsafe { &*hdr };
    if h.space_id == CLAP_CORE_EVENT_SPACE_ID {
        match h.event_type {
            CLAP_EVENT_PARAM_GESTURE_BEGIN => {
                let g = unsafe { &*(hdr as *const ClapEventParamGesture) };
                out.push(OutEvent::GestureBegin(g.param_id));
            }
            CLAP_EVENT_PARAM_VALUE => {
                let pv = unsafe { &*(hdr as *const ClapEventParamValue) };
                out.push(OutEvent::ParamValue(pv.param_id, pv.value));
            }
            CLAP_EVENT_PARAM_GESTURE_END => {
                let g = unsafe { &*(hdr as *const ClapEventParamGesture) };
                out.push(OutEvent::GestureEnd(g.param_id));
            }
            CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF => {
                let note = unsafe { &*(hdr as *const ClapEventNote) };
                out.push(OutEvent::Note {
                    time: h.time,
                    on: h.event_type == CLAP_EVENT_NOTE_ON,
                    channel: note.channel,
                    key: note.key,
                });
            }
            CLAP_EVENT_MIDI => {
                let midi = unsafe { &*(hdr as *const ClapEventMidi) };
                out.push(OutEvent::Midi {
                    time: h.time,
                    data: midi.data,
                });
            }
            _ => {}
        }
    }
    true
}

unsafe extern "C" fn ostream_write(
    stream: *const ClapOStream,
    buf: *const c_void,
    size: u64,
) -> i64 {
    let dst = unsafe { &mut *((*stream).ctx as *mut Vec<u8>) };
    let slice = unsafe { std::slice::from_raw_parts(buf as *const u8, size as usize) };
    dst.extend_from_slice(slice);
    size as i64
}

pub struct ByteReader<'a> {
    pub data: &'a [u8],
    pub pos: usize,
}

unsafe extern "C" fn istream_read(stream: *const ClapIStream, buf: *mut c_void, size: u64) -> i64 {
    let reader = unsafe { &mut *((*stream).ctx as *mut ByteReader<'_>) };
    let avail = reader.data.len().saturating_sub(reader.pos);
    let take = avail.min(size as usize);
    if take > 0 {
        unsafe {
            ptr::copy_nonoverlapping(reader.data.as_ptr().add(reader.pos), buf as *mut u8, take);
        }
        reader.pos += take;
    }
    take as i64
}

pub struct LoadedClapPlugin {
    pub plugin: *const ClapPlugin,
    pub entry: *const ClapPluginEntry,
    pub _host: Box<ClapHost>,
    pub lib: Library,
    pub active: bool,
    pub processing: bool,
}

impl LoadedClapPlugin {
    pub fn load(binary_path: &std::path::Path) -> Self {
        let lib = unsafe { Library::new(binary_path) }.unwrap_or_else(|e| {
            panic!("failed to load CLAP binary {}: {e}", binary_path.display())
        });
        let entry: *const ClapPluginEntry = unsafe {
            let sym: libloading::Symbol<'_, *const ClapPluginEntry> =
                lib.get(b"clap_entry\0").expect("clap_entry symbol");
            *sym
        };
        assert!(!entry.is_null());
        let entry_ref = unsafe { &*entry };
        assert_eq!(entry_ref.clap_version.major, 1);

        let c_path = CString::new(binary_path.to_string_lossy().as_bytes()).unwrap();
        assert!(unsafe { (entry_ref.init)(c_path.as_ptr()) });

        let fac_id = CString::new("clap.plugin-factory").unwrap();
        let fac_ptr =
            unsafe { (entry_ref.get_factory)(fac_id.as_ptr()) } as *const ClapPluginFactory;
        assert!(!fac_ptr.is_null());
        let fac = unsafe { &*fac_ptr };
        assert_eq!(unsafe { (fac.get_plugin_count)(fac_ptr) }, 1);
        let desc = unsafe { (fac.get_plugin_descriptor)(fac_ptr, 0) };
        assert!(!desc.is_null());

        let host = Box::new(ClapHost {
            clap_version: ClapVersion {
                major: 1,
                minor: 2,
                revision: 2,
            },
            host_data: ptr::null_mut(),
            name: c"gedk-fx-test-host".as_ptr(),
            vendor: c"gedk".as_ptr(),
            url: c"https://gedk.dev".as_ptr(),
            version: c"0.1.0".as_ptr(),
            get_extension: host_get_ext,
            request_restart: host_noop,
            request_process: host_noop,
            request_callback: host_noop,
        });

        let plugin = unsafe { (fac.create_plugin)(fac_ptr, &*host, (*desc).id) };
        assert!(!plugin.is_null());
        assert!(unsafe { ((*plugin).init)(plugin) });

        Self {
            plugin,
            entry,
            _host: host,
            lib,
            active: false,
            processing: false,
        }
    }

    pub fn descriptor_id(&self) -> String {
        unsafe {
            CStr::from_ptr((*(*self.plugin).desc).id)
                .to_string_lossy()
                .into_owned()
        }
    }

    pub fn descriptor_name(&self) -> String {
        unsafe {
            CStr::from_ptr((*(*self.plugin).desc).name)
                .to_string_lossy()
                .into_owned()
        }
    }

    pub fn ext<T>(&self, id: &CStr) -> Option<&T> {
        let ptr = unsafe { ((*self.plugin).get_extension)(self.plugin, id.as_ptr()) };
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { &*(ptr as *const T) })
        }
    }

    pub fn activate(&mut self, sample_rate: f64, max_frames: u32) {
        assert!(unsafe { ((*self.plugin).activate)(self.plugin, sample_rate, 1, max_frames) });
        self.active = true;
        assert!(unsafe { ((*self.plugin).start_processing)(self.plugin) });
        self.processing = true;
    }

    pub fn process_float(
        &self,
        inputs: &[Vec<f32>],
        num_outputs: usize,
        frames: usize,
        events: &[InEvent],
    ) -> (Vec<Vec<f32>>, Vec<OutEvent>) {
        let mut in_copy: Vec<Vec<f32>> = inputs.to_vec();
        let mut in_ptrs: Vec<*mut f32> = in_copy.iter_mut().map(|c| c.as_mut_ptr()).collect();
        let mut outputs = vec![vec![0.0f32; frames]; num_outputs];
        let mut out_ptrs: Vec<*mut f32> = outputs.iter_mut().map(|c| c.as_mut_ptr()).collect();

        let in_buf = ClapAudioBuffer {
            data32: if in_ptrs.is_empty() {
                ptr::null_mut()
            } else {
                in_ptrs.as_mut_ptr()
            },
            data64: ptr::null_mut(),
            channel_count: in_ptrs.len() as u32,
            latency: 0,
            constant_mask: 0,
        };
        let mut out_buf = ClapAudioBuffer {
            data32: if out_ptrs.is_empty() {
                ptr::null_mut()
            } else {
                out_ptrs.as_mut_ptr()
            },
            data64: ptr::null_mut(),
            channel_count: out_ptrs.len() as u32,
            latency: 0,
            constant_mask: 0,
        };

        let ev_vec: Vec<InEvent> = events
            .iter()
            .map(|e| match e {
                InEvent::ParamValue(v) => InEvent::ParamValue(*v),
                InEvent::Note(n) => InEvent::Note(*n),
                InEvent::Midi(m) => InEvent::Midi(*m),
            })
            .collect();
        let in_ev_list = ClapInputEvents {
            ctx: &ev_vec as *const Vec<InEvent> as *mut c_void,
            size: in_events_size,
            get: in_events_get,
        };
        let mut recorded_out: Vec<OutEvent> = Vec::new();
        let out_ev_list = ClapOutputEvents {
            ctx: &mut recorded_out as *mut Vec<OutEvent> as *mut c_void,
            try_push: out_events_push,
        };

        let proc = ClapProcess {
            steady_time: 0,
            frames_count: frames as u32,
            transport: ptr::null(),
            audio_inputs: if in_ptrs.is_empty() {
                ptr::null()
            } else {
                &in_buf
            },
            audio_outputs: if out_ptrs.is_empty() {
                ptr::null_mut()
            } else {
                &mut out_buf
            },
            audio_inputs_count: if in_ptrs.is_empty() { 0 } else { 1 },
            audio_outputs_count: if out_ptrs.is_empty() { 0 } else { 1 },
            in_events: &in_ev_list,
            out_events: &out_ev_list,
        };

        let status = unsafe { ((*self.plugin).process)(self.plugin, &proc) };
        // Any status except CLAP_PROCESS_ERROR (0) is a successful block.
        assert_ne!(status, 0, "process() returned CLAP_PROCESS_ERROR");
        (outputs, recorded_out)
    }

    /// CLAP parameter ID of the parameter at `index`.
    pub fn param_id(&self, index: u32) -> u32 {
        let params = self
            .ext::<ClapPluginParams>(c"clap.params")
            .expect("clap.params");
        let mut info: ClapParamInfo = unsafe { std::mem::zeroed() };
        assert!(unsafe { (params.get_info)(self.plugin, index, &mut info) });
        info.id
    }

    /// CLAP value (normalized by nih-plug) that parses from `text`.
    pub fn value_for_text(&self, param_id: u32, text: &str) -> f64 {
        let params = self
            .ext::<ClapPluginParams>(c"clap.params")
            .expect("clap.params");
        let c = CString::new(text).unwrap();
        let mut value = 0.0;
        assert!(
            unsafe { (params.text_to_value)(self.plugin, param_id, c.as_ptr(), &mut value) },
            "text_to_value({text}) failed"
        );
        value
    }

    /// Current CLAP value of `param_id`.
    pub fn value(&self, param_id: u32) -> f64 {
        let params = self
            .ext::<ClapPluginParams>(c"clap.params")
            .expect("clap.params");
        let mut value = 0.0;
        assert!(unsafe { (params.get_value)(self.plugin, param_id, &mut value) });
        value
    }

    /// Text the plug-in shows for CLAP value `value` of `param_id`.
    pub fn text_for_value(&self, param_id: u32, value: f64) -> String {
        let params = self
            .ext::<ClapPluginParams>(c"clap.params")
            .expect("clap.params");
        let mut buf = [0 as c_char; 64];
        assert!(unsafe {
            (params.value_to_text)(self.plugin, param_id, value, buf.as_mut_ptr(), 64)
        });
        unsafe { CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned() }
    }

    /// Processes `f64` signals through the plug-in's 32-bit buffers.
    pub fn process(
        &self,
        inputs: &[Vec<f64>],
        num_outputs: usize,
        frames: usize,
        events: &[InEvent],
    ) -> (Vec<Vec<f64>>, Vec<OutEvent>) {
        let ins: Vec<Vec<f32>> = inputs
            .iter()
            .map(|c| c.iter().map(|&v| v as f32).collect())
            .collect();
        let (outs, events) = self.process_float(&ins, num_outputs, frames, events);
        (
            outs.into_iter()
                .map(|c| c.into_iter().map(f64::from).collect())
                .collect(),
            events,
        )
    }

    pub fn save_state(&self) -> Vec<u8> {
        let state = self
            .ext::<ClapPluginState>(c"clap.state")
            .expect("clap.state extension");
        let mut bytes = Vec::new();
        let ostream = ClapOStream {
            ctx: &mut bytes as *mut Vec<u8> as *mut c_void,
            write: ostream_write,
        };
        assert!(unsafe { (state.save)(self.plugin, &ostream) });
        bytes
    }

    pub fn load_state(&self, data: &[u8]) {
        let state = self
            .ext::<ClapPluginState>(c"clap.state")
            .expect("clap.state extension");
        let mut reader = ByteReader { data, pos: 0 };
        let istream = ClapIStream {
            ctx: &mut reader as *mut ByteReader<'_> as *mut c_void,
            read: istream_read,
        };
        assert!(unsafe { (state.load)(self.plugin, &istream) });
    }
}

impl Drop for LoadedClapPlugin {
    fn drop(&mut self) {
        unsafe {
            if self.processing {
                ((*self.plugin).stop_processing)(self.plugin);
            }
            if self.active {
                ((*self.plugin).deactivate)(self.plugin);
            }
            ((*self.plugin).destroy)(self.plugin);
            ((*self.entry).deinit)();
        }
    }
}

pub fn param_event(param_id: u32, value: f64, time: u32) -> InEvent {
    InEvent::ParamValue(ClapEventParamValue {
        header: ClapEventHeader {
            size: std::mem::size_of::<ClapEventParamValue>() as u32,
            time,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            event_type: CLAP_EVENT_PARAM_VALUE,
            flags: 0,
        },
        param_id,
        cookie: ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    })
}

pub fn note_event(event_type: u16, key: i16, velocity: f64, time: u32) -> InEvent {
    InEvent::Note(ClapEventNote {
        header: ClapEventHeader {
            size: std::mem::size_of::<ClapEventNote>() as u32,
            time,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            event_type,
            flags: 0,
        },
        note_id: -1,
        port_index: 0,
        channel: 0,
        key,
        velocity,
    })
}

pub fn midi_event(b0: u8, b1: u8, b2: u8, time: u32) -> InEvent {
    InEvent::Midi(ClapEventMidi {
        header: ClapEventHeader {
            size: std::mem::size_of::<ClapEventMidi>() as u32,
            time,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            event_type: CLAP_EVENT_MIDI,
            flags: 0,
        },
        port_index: 0,
        data: [b0, b1, b2],
    })
}
