use std::ffi::{CStr, CString, c_char, c_ulong, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use libloading::Library;

use crate::bundle::ResolvedBundle;
use crate::clap_abi::*;
use crate::editor::{EditorSize, ParentWindow, ResizeCallback, WindowApi};
use crate::error::HostError;
use crate::types::{
    AudioPortInfo, HostEvent, NotePortInfo, ParamGestureKind, ParamInfo, PluginDescriptor,
    PluginFormat, PluginId, PluginOutEvent, TransportInfo,
};

const MAX_SCRATCH_EVENTS: usize = 1024;
const MAX_SCRATCH_CHANNELS: usize = 32;

struct HostCallbacks {
    callback_requested: AtomicBool,
    restart_requested: AtomicBool,
    process_requested: AtomicBool,
    gui_resize_request: Mutex<Option<EditorSize>>,
    gui_resize_callback: Mutex<Option<ResizeCallback>>,
    gui_closed: AtomicBool,
}

impl HostCallbacks {
    fn new() -> Self {
        Self {
            callback_requested: AtomicBool::new(false),
            restart_requested: AtomicBool::new(false),
            process_requested: AtomicBool::new(false),
            gui_resize_request: Mutex::new(None),
            gui_resize_callback: Mutex::new(None),
            gui_closed: AtomicBool::new(false),
        }
    }
}

#[repr(C)]
struct ClapHostLatency {
    changed: unsafe extern "C" fn(*const ClapHost),
}

#[repr(C)]
struct ClapHostTail {
    changed: unsafe extern "C" fn(*const ClapHost),
}

#[repr(C)]
struct ClapHostState {
    mark_dirty: unsafe extern "C" fn(*const ClapHost),
}

#[repr(C)]
struct ClapHostParams {
    rescan: unsafe extern "C" fn(*const ClapHost, u32),
    clear: unsafe extern "C" fn(*const ClapHost, u32, u32),
    request_flush: unsafe extern "C" fn(*const ClapHost),
}

unsafe extern "C" fn host_ext_noop(_host: *const ClapHost) {}
unsafe extern "C" fn host_params_rescan(_host: *const ClapHost, _flags: u32) {}
unsafe extern "C" fn host_params_clear(_host: *const ClapHost, _param_id: u32, _flags: u32) {}

unsafe extern "C" fn host_gui_request_resize(
    host: *const ClapHost,
    width: u32,
    height: u32,
) -> bool {
    if host.is_null() {
        return false;
    }
    let data = unsafe { (*host).host_data as *const HostCallbacks };
    if data.is_null() {
        return false;
    }
    let callbacks = unsafe { &*data };
    let size = EditorSize { width, height };
    if let Ok(mut slot) = callbacks.gui_resize_request.lock() {
        *slot = Some(size);
    }
    let cb = callbacks
        .gui_resize_callback
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    match cb {
        Some(f) => f(size),
        None => true,
    }
}

unsafe extern "C" fn host_gui_request_show(_host: *const ClapHost) -> bool {
    true
}

unsafe extern "C" fn host_gui_request_hide(_host: *const ClapHost) -> bool {
    true
}

unsafe extern "C" fn host_gui_closed(host: *const ClapHost, _was_destroyed: bool) {
    if host.is_null() {
        return;
    }
    let data = unsafe { (*host).host_data as *const HostCallbacks };
    if !data.is_null() {
        unsafe { (*data).gui_closed.store(true, Ordering::Release) };
    }
}

static HOST_LATENCY_EXT: ClapHostLatency = ClapHostLatency {
    changed: host_ext_noop,
};
static HOST_TAIL_EXT: ClapHostTail = ClapHostTail {
    changed: host_ext_noop,
};
static HOST_STATE_EXT: ClapHostState = ClapHostState {
    mark_dirty: host_ext_noop,
};
static HOST_PARAMS_EXT: ClapHostParams = ClapHostParams {
    rescan: host_params_rescan,
    clear: host_params_clear,
    request_flush: host_ext_noop,
};
static HOST_GUI_EXT: ClapHostGui = ClapHostGui {
    resize_hints_changed: host_ext_noop,
    request_resize: host_gui_request_resize,
    request_show: host_gui_request_show,
    request_hide: host_gui_request_hide,
    closed: host_gui_closed,
};

unsafe extern "C" fn host_get_extension(
    _host: *const ClapHost,
    id: *const c_char,
) -> *const c_void {
    if id.is_null() {
        return ptr::null();
    }
    let name = unsafe { CStr::from_ptr(id) };
    if name == c"clap.latency" {
        &HOST_LATENCY_EXT as *const ClapHostLatency as *const c_void
    } else if name == c"clap.tail" {
        &HOST_TAIL_EXT as *const ClapHostTail as *const c_void
    } else if name == c"clap.state" {
        &HOST_STATE_EXT as *const ClapHostState as *const c_void
    } else if name == c"clap.params" {
        &HOST_PARAMS_EXT as *const ClapHostParams as *const c_void
    } else if name == c"clap.gui" {
        &HOST_GUI_EXT as *const ClapHostGui as *const c_void
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn host_request_restart(host: *const ClapHost) {
    if host.is_null() {
        return;
    }
    let data = unsafe { (*host).host_data as *const HostCallbacks };
    if !data.is_null() {
        unsafe { (*data).restart_requested.store(true, Ordering::Release) };
    }
}

unsafe extern "C" fn host_request_process(host: *const ClapHost) {
    if host.is_null() {
        return;
    }
    let data = unsafe { (*host).host_data as *const HostCallbacks };
    if !data.is_null() {
        unsafe { (*data).process_requested.store(true, Ordering::Release) };
    }
}

unsafe extern "C" fn host_request_callback(host: *const ClapHost) {
    if host.is_null() {
        return;
    }
    let data = unsafe { (*host).host_data as *const HostCallbacks };
    if !data.is_null() {
        unsafe { (*data).callback_requested.store(true, Ordering::Release) };
    }
}

#[derive(Clone, Copy)]
enum ClapInEvent {
    ParamValue(ClapEventParamValue),
    ParamGesture(ClapEventParamGesture),
    Note(ClapEventNote),
    Midi(ClapEventMidi),
}

impl ClapInEvent {
    fn as_header_ptr(&self) -> *const ClapEventHeader {
        match self {
            ClapInEvent::ParamValue(e) => &e.header,
            ClapInEvent::ParamGesture(e) => &e.header,
            ClapInEvent::Note(e) => &e.header,
            ClapInEvent::Midi(e) => &e.header,
        }
    }
}

struct InEventsCtx {
    events: *const ClapInEvent,
    len: usize,
}

unsafe extern "C" fn in_events_size(list: *const ClapInputEvents) -> u32 {
    let ctx = unsafe { &*((*list).ctx as *const InEventsCtx) };
    ctx.len as u32
}

unsafe extern "C" fn in_events_get(
    list: *const ClapInputEvents,
    idx: u32,
) -> *const ClapEventHeader {
    let ctx = unsafe { &*((*list).ctx as *const InEventsCtx) };
    unsafe { (*ctx.events.add(idx as usize)).as_header_ptr() }
}

struct OutEventsCtx<'a> {
    dst: &'a mut [PluginOutEvent],
    written: usize,
}

unsafe extern "C" fn out_events_push(
    list: *const ClapOutputEvents,
    hdr: *const ClapEventHeader,
) -> bool {
    if list.is_null() || hdr.is_null() {
        return false;
    }
    let ctx = unsafe { &mut *((*list).ctx as *mut OutEventsCtx<'_>) };
    let h = unsafe { &*hdr };
    if h.space_id == CLAP_CORE_EVENT_SPACE_ID {
        let parsed = match h.event_type {
            CLAP_EVENT_PARAM_GESTURE_BEGIN => {
                let g = unsafe { &*(hdr as *const ClapEventParamGesture) };
                Some(PluginOutEvent::GestureBegin(g.param_id))
            }
            CLAP_EVENT_PARAM_VALUE => {
                let pv = unsafe { &*(hdr as *const ClapEventParamValue) };
                Some(PluginOutEvent::ParamValue {
                    param_id: pv.param_id,
                    value: pv.value,
                })
            }
            CLAP_EVENT_PARAM_GESTURE_END => {
                let g = unsafe { &*(hdr as *const ClapEventParamGesture) };
                Some(PluginOutEvent::GestureEnd(g.param_id))
            }
            _ => None,
        };
        if let Some(ev) = parsed
            && ctx.written < ctx.dst.len()
        {
            ctx.dst[ctx.written] = ev;
            ctx.written += 1;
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

struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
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

/// Shared state for a CLAP plug-in instance.
///
/// An `Arc` owns this struct and keeps the dynamic library last. `ClapShared::drop`
/// destroys the plug-in and runs `clap_entry.deinit()` before the shared object unloads.
pub(crate) struct ClapShared {
    plugin: *const ClapPlugin,
    entry: *const ClapPluginEntry,
    _host: Box<ClapHost>,
    callbacks: Box<HostCallbacks>,
    active: AtomicBool,
    processing: AtomicBool,
    pub descriptor: PluginDescriptor,
    pub audio_inputs: Vec<AudioPortInfo>,
    pub audio_outputs: Vec<AudioPortInfo>,
    pub note_inputs: Vec<NotePortInfo>,
    pub note_outputs: Vec<NotePortInfo>,
    pub parameters: Vec<ParamInfo>,
    param_cookies: Vec<(u32, *mut c_void)>,
    library: Option<Arc<Library>>,
}

// SAFETY: CLAP specifies audio-thread `process` and main-thread `params`, `state`, `latency`,
// `tail`, and `on_main_thread` as thread-safe. The host serializes `activate`, `deactivate`,
// and `destroy` on the main thread while no `process` call runs.
unsafe impl Send for ClapShared {}
unsafe impl Sync for ClapShared {}

impl Drop for ClapShared {
    fn drop(&mut self) {
        unsafe {
            if self.processing.swap(false, Ordering::AcqRel) {
                ((*self.plugin).stop_processing)(self.plugin);
            }
            if self.active.swap(false, Ordering::AcqRel) {
                ((*self.plugin).deactivate)(self.plugin);
            }
            ((*self.plugin).destroy)(self.plugin);
            if !self.entry.is_null() {
                ((*self.entry).deinit)();
            }
        }
    }
}

struct BusScratch {
    channels: Vec<Vec<f32>>,
    ptrs: Vec<*mut f32>,
}

impl BusScratch {
    fn new(channel_count: usize, frames: usize) -> Self {
        let ch = channel_count.min(MAX_SCRATCH_CHANNELS);
        Self {
            channels: (0..ch).map(|_| vec![0.0f32; frames]).collect(),
            ptrs: vec![ptr::null_mut(); ch],
        }
    }
}

/// Scratch buffers for CLAP `process` on the audio thread across all input and output buses.
///
/// `ClapAudioScratch::new` allocates these buffers once so `process_buses` and `process_block`
/// never lock or allocate.
pub(crate) struct ClapAudioScratch {
    in_buses: Vec<BusScratch>,
    out_buses: Vec<BusScratch>,
    in_clap_bufs: Vec<ClapAudioBuffer>,
    out_clap_bufs: Vec<ClapAudioBuffer>,
    in_events: Vec<ClapInEvent>,
    max_frames: usize,
    steady_time: i64,
}

// SAFETY: Every `process_buses` call refreshes `ptrs` and `data32` pointers from owned
// `Vec<Vec<f32>>` storage. Those pointers never outlive the call.
unsafe impl Send for ClapAudioScratch {}

impl ClapAudioScratch {
    pub(crate) fn new(
        audio_inputs: &[AudioPortInfo],
        audio_outputs: &[AudioPortInfo],
        max_block_size: usize,
    ) -> Self {
        let frames = max_block_size.max(1);
        let in_buses: Vec<BusScratch> = audio_inputs
            .iter()
            .map(|bus| BusScratch::new(bus.channel_count as usize, frames))
            .collect();
        let out_buses: Vec<BusScratch> = audio_outputs
            .iter()
            .map(|bus| BusScratch::new(bus.channel_count as usize, frames))
            .collect();
        let in_clap_bufs = in_buses
            .iter()
            .map(|b| ClapAudioBuffer {
                data32: ptr::null_mut(),
                data64: ptr::null_mut(),
                channel_count: b.channels.len() as u32,
                latency: 0,
                constant_mask: 0,
            })
            .collect();
        let out_clap_bufs = out_buses
            .iter()
            .map(|b| ClapAudioBuffer {
                data32: ptr::null_mut(),
                data64: ptr::null_mut(),
                channel_count: b.channels.len() as u32,
                latency: 0,
                constant_mask: 0,
            })
            .collect();
        Self {
            in_buses,
            out_buses,
            in_clap_bufs,
            out_clap_bufs,
            in_events: Vec::with_capacity(MAX_SCRATCH_EVENTS),
            max_frames: frames,
            steady_time: 0,
        }
    }
}

impl ClapShared {
    pub(crate) fn load(resolved: &ResolvedBundle) -> Result<Arc<Self>, HostError> {
        let lib =
            unsafe { Library::new(&resolved.binary_path) }.map_err(|e| HostError::LibraryLoad {
                path: resolved.binary_path.clone(),
                reason: e.to_string(),
            })?;
        let library = Arc::new(lib);

        let entry: *const ClapPluginEntry = unsafe {
            let sym: libloading::Symbol<'_, *const ClapPluginEntry> = library
                .get(b"clap_entry\0")
                .map_err(|_| HostError::MissingSymbol {
                    path: resolved.binary_path.clone(),
                    symbol: "clap_entry",
                })?;
            *sym
        };
        if entry.is_null() {
            return Err(HostError::InitFailed(
                "`clap_entry` pointer was null".into(),
            ));
        }
        let entry_ref = unsafe { &*entry };
        if entry_ref.clap_version.major != 1 {
            return Err(HostError::IncompatibleVersion {
                path: resolved.binary_path.clone(),
                detail: format!(
                    "expected CLAP 1.x, got {}.{}.{}",
                    entry_ref.clap_version.major,
                    entry_ref.clap_version.minor,
                    entry_ref.clap_version.revision
                ),
            });
        }

        let c_path = CString::new(resolved.bundle_path.to_string_lossy().as_bytes())
            .map_err(|_| HostError::InitFailed("bundle path contains NUL byte".into()))?;
        if !unsafe { (entry_ref.init)(c_path.as_ptr()) } {
            return Err(HostError::InitFailed(
                "clap_entry.init() returned false".into(),
            ));
        }

        let fac_ptr = unsafe { (entry_ref.get_factory)(c"clap.plugin-factory".as_ptr()) }
            as *const ClapPluginFactory;
        if fac_ptr.is_null() {
            unsafe { (entry_ref.deinit)() };
            return Err(HostError::NoPluginsFound(resolved.bundle_path.clone()));
        }
        let fac = unsafe { &*fac_ptr };
        let count = unsafe { (fac.get_plugin_count)(fac_ptr) };
        if count == 0 {
            unsafe { (entry_ref.deinit)() };
            return Err(HostError::NoPluginsFound(resolved.bundle_path.clone()));
        }

        let desc_ptr = unsafe { (fac.get_plugin_descriptor)(fac_ptr, 0) };
        if desc_ptr.is_null() {
            unsafe { (entry_ref.deinit)() };
            return Err(HostError::NoPluginsFound(resolved.bundle_path.clone()));
        }
        let desc = unsafe { &*desc_ptr };
        let clap_id = cstr_opt(desc.id);
        if clap_id.is_empty() {
            unsafe { (entry_ref.deinit)() };
            return Err(HostError::InitFailed("CLAP descriptor has empty id".into()));
        }
        let descriptor = PluginDescriptor {
            format: PluginFormat::Clap,
            id: PluginId::Clap(clap_id.clone()),
            stable_id: clap_id,
            name: cstr_opt(desc.name),
            vendor: cstr_opt(desc.vendor),
            version: cstr_opt(desc.version),
            description: cstr_opt(desc.description),
            url: cstr_opt(desc.url),
            features: read_cstr_array(desc.features),
            bundle_path: resolved.bundle_path.clone(),
            binary_path: resolved.binary_path.clone(),
        };

        let callbacks = Box::new(HostCallbacks::new());
        let host = Box::new(ClapHost {
            clap_version: ClapVersion {
                major: 1,
                minor: 2,
                revision: 2,
            },
            host_data: &*callbacks as *const HostCallbacks as *mut c_void,
            name: c"gedk-fx-host".as_ptr(),
            vendor: c"gedk".as_ptr(),
            url: c"https://gedk.dev".as_ptr(),
            version: c"0.1.0".as_ptr(),
            get_extension: host_get_extension,
            request_restart: host_request_restart,
            request_process: host_request_process,
            request_callback: host_request_callback,
        });

        let plugin = unsafe { (fac.create_plugin)(fac_ptr, &*host, desc.id) };
        if plugin.is_null() {
            unsafe { (entry_ref.deinit)() };
            return Err(HostError::InitFailed("create_plugin returned null".into()));
        }
        if !unsafe { ((*plugin).init)(plugin) } {
            unsafe {
                ((*plugin).destroy)(plugin);
                (entry_ref.deinit)();
            }
            return Err(HostError::InitFailed("plugin.init() returned false".into()));
        }

        let (audio_inputs, audio_outputs) = query_audio_ports(plugin);
        let (note_inputs, note_outputs) = query_note_ports(plugin);
        let (parameters, param_cookies) = query_params(plugin);

        Ok(Arc::new(Self {
            plugin,
            entry,
            _host: host,
            callbacks,
            active: AtomicBool::new(false),
            processing: AtomicBool::new(false),
            descriptor,
            audio_inputs,
            audio_outputs,
            note_inputs,
            note_outputs,
            parameters,
            param_cookies,
            library: Some(library),
        }))
    }

    fn ext<T>(&self, id: &CStr) -> Option<&T> {
        let ptr = unsafe { ((*self.plugin).get_extension)(self.plugin, id.as_ptr()) };
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { &*(ptr as *const T) })
        }
    }

    fn cookie_for(&self, param_id: u32) -> *mut c_void {
        self.param_cookies
            .iter()
            .find_map(|&(id, cookie)| (id == param_id).then_some(cookie))
            .unwrap_or(ptr::null_mut())
    }

    pub(crate) fn activate(
        &self,
        sample_rate: f64,
        max_block_size: usize,
    ) -> Result<(), HostError> {
        self.deactivate();
        let max_frames = max_block_size.max(1) as u32;
        if !unsafe { ((*self.plugin).activate)(self.plugin, sample_rate, 1, max_frames) } {
            return Err(HostError::ActivationFailed(
                "CLAP activate() returned false".into(),
            ));
        }
        self.active.store(true, Ordering::Release);
        if !unsafe { ((*self.plugin).start_processing)(self.plugin) } {
            unsafe { ((*self.plugin).deactivate)(self.plugin) };
            self.active.store(false, Ordering::Release);
            return Err(HostError::ActivationFailed(
                "CLAP start_processing() returned false".into(),
            ));
        }
        self.processing.store(true, Ordering::Release);
        Ok(())
    }

    pub(crate) fn deactivate(&self) {
        if self.processing.swap(false, Ordering::AcqRel) {
            unsafe { ((*self.plugin).stop_processing)(self.plugin) };
        }
        if self.active.swap(false, Ordering::AcqRel) {
            unsafe { ((*self.plugin).deactivate)(self.plugin) };
        }
    }

    pub(crate) fn reset(&self) {
        if self.active.load(Ordering::Acquire) {
            unsafe { ((*self.plugin).reset)(self.plugin) };
        }
    }

    pub(crate) fn get_param(&self, param_id: u32) -> Result<f64, HostError> {
        let params = self
            .ext::<ClapPluginParams>(c"clap.params")
            .ok_or_else(|| HostError::InvalidParameter("plug-in lacks clap.params".into()))?;
        let mut value = 0.0;
        if unsafe { (params.get_value)(self.plugin, param_id, &mut value) } {
            Ok(value)
        } else {
            Err(HostError::InvalidParameter(format!(
                "CLAP get_value failed for parameter {param_id}"
            )))
        }
    }

    pub(crate) fn set_param(&self, param_id: u32, value: f64) -> Result<(), HostError> {
        let params = self
            .ext::<ClapPluginParams>(c"clap.params")
            .ok_or_else(|| HostError::InvalidParameter("plug-in lacks clap.params".into()))?;
        let ev = [ClapInEvent::ParamValue(ClapEventParamValue {
            header: ClapEventHeader {
                size: std::mem::size_of::<ClapEventParamValue>() as u32,
                time: 0,
                space_id: CLAP_CORE_EVENT_SPACE_ID,
                event_type: CLAP_EVENT_PARAM_VALUE,
                flags: 0,
            },
            param_id,
            cookie: self.cookie_for(param_id),
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
            value,
        })];
        let in_ctx = InEventsCtx {
            events: ev.as_ptr(),
            len: ev.len(),
        };
        let in_list = ClapInputEvents {
            ctx: &in_ctx as *const InEventsCtx as *mut c_void,
            size: in_events_size,
            get: in_events_get,
        };
        let mut ignored = [];
        let mut out_ctx = OutEventsCtx {
            dst: &mut ignored,
            written: 0,
        };
        let out_list = ClapOutputEvents {
            ctx: &mut out_ctx as *mut OutEventsCtx<'_> as *mut c_void,
            try_push: out_events_push,
        };
        unsafe { (params.flush)(self.plugin, &in_list, &out_list) };
        Ok(())
    }

    pub(crate) fn value_to_text(&self, param_id: u32, value: f64) -> Result<String, HostError> {
        let params = self
            .ext::<ClapPluginParams>(c"clap.params")
            .ok_or_else(|| HostError::InvalidParameter("plug-in lacks clap.params".into()))?;
        let mut buf = [0 as c_char; 128];
        if unsafe {
            (params.value_to_text)(
                self.plugin,
                param_id,
                value,
                buf.as_mut_ptr(),
                buf.len() as u32,
            )
        } {
            Ok(unsafe { CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned() })
        } else {
            Err(HostError::InvalidParameter(format!(
                "CLAP value_to_text failed for parameter {param_id}"
            )))
        }
    }

    pub(crate) fn text_to_value(&self, param_id: u32, text: &str) -> Result<f64, HostError> {
        let params = self
            .ext::<ClapPluginParams>(c"clap.params")
            .ok_or_else(|| HostError::InvalidParameter("plug-in lacks clap.params".into()))?;
        let c_text = CString::new(text)
            .map_err(|_| HostError::InvalidParameter("parameter text contains NUL".into()))?;
        let mut value = 0.0;
        if unsafe { (params.text_to_value)(self.plugin, param_id, c_text.as_ptr(), &mut value) } {
            Ok(value)
        } else {
            Err(HostError::InvalidParameter(format!(
                "CLAP text_to_value failed for `{text}` on parameter {param_id}"
            )))
        }
    }

    pub(crate) fn latency_samples(&self) -> u32 {
        self.ext::<ClapPluginLatency>(c"clap.latency")
            .map(|lat| unsafe { (lat.get)(self.plugin) })
            .unwrap_or(0)
    }

    pub(crate) fn tail_samples(&self) -> u32 {
        self.ext::<ClapPluginTail>(c"clap.tail")
            .map(|tail| unsafe { (tail.get)(self.plugin) })
            .unwrap_or(0)
    }

    pub(crate) fn save_state(&self) -> Result<Vec<u8>, HostError> {
        let state = self
            .ext::<ClapPluginState>(c"clap.state")
            .ok_or_else(|| HostError::StateFailed("plug-in lacks clap.state".into()))?;
        let mut bytes = Vec::new();
        let ostream = ClapOStream {
            ctx: &mut bytes as *mut Vec<u8> as *mut c_void,
            write: ostream_write,
        };
        if unsafe { (state.save)(self.plugin, &ostream) } {
            Ok(bytes)
        } else {
            Err(HostError::StateFailed(
                "CLAP state.save() returned false".into(),
            ))
        }
    }

    pub(crate) fn load_state(&self, data: &[u8]) -> Result<(), HostError> {
        let state = self
            .ext::<ClapPluginState>(c"clap.state")
            .ok_or_else(|| HostError::StateFailed("plug-in lacks clap.state".into()))?;
        let mut reader = ByteReader { data, pos: 0 };
        let istream = ClapIStream {
            ctx: &mut reader as *mut ByteReader<'_> as *mut c_void,
            read: istream_read,
        };
        if unsafe { (state.load)(self.plugin, &istream) } {
            Ok(())
        } else {
            Err(HostError::StateFailed(
                "CLAP state.load() returned false".into(),
            ))
        }
    }

    pub(crate) fn poll_main_thread(&self) -> Vec<PluginOutEvent> {
        if self
            .callbacks
            .callback_requested
            .swap(false, Ordering::AcqRel)
        {
            unsafe { ((*self.plugin).on_main_thread)(self.plugin) };
        }
        self.callbacks
            .restart_requested
            .swap(false, Ordering::AcqRel);
        self.callbacks
            .process_requested
            .swap(false, Ordering::AcqRel);
        Vec::new()
    }

    pub(crate) fn lookup_symbol(&self, name: &CStr) -> Option<*const c_void> {
        let library = self.library.as_ref()?;
        unsafe {
            library
                .get::<*const c_void>(name.to_bytes_with_nul())
                .ok()
                .map(|sym| *sym)
        }
    }

    pub(crate) fn library(&self) -> &Library {
        self.library
            .as_ref()
            .expect("CLAP plug-in instance has a loaded library")
    }

    pub(crate) fn library_arc(&self) -> Arc<Library> {
        self.library
            .as_ref()
            .expect("CLAP plug-in instance has a loaded library")
            .clone()
    }

    pub(crate) fn has_editor(&self) -> bool {
        self.ext::<ClapPluginGui>(c"clap.gui").is_some()
    }

    pub(crate) fn supports_editor_api(&self, api: WindowApi) -> bool {
        let Some(gui) = self.ext::<ClapPluginGui>(c"clap.gui") else {
            return false;
        };
        let Some(is_supported) = gui.is_api_supported else {
            return false;
        };
        unsafe { is_supported(self.plugin, api.clap_api_cstr().as_ptr(), false) }
    }

    pub(crate) fn open_editor(
        self: &Arc<Self>,
        api: WindowApi,
    ) -> Result<ClapEditorHandle, HostError> {
        let gui_ptr = unsafe { ((*self.plugin).get_extension)(self.plugin, c"clap.gui".as_ptr()) }
            as *const ClapPluginGui;
        if gui_ptr.is_null() {
            return Err(HostError::InitFailed(
                "CLAP plug-in does not expose clap.gui".into(),
            ));
        }
        let gui = unsafe { &*gui_ptr };
        let api_cstr = api.clap_api_cstr();
        if let Some(is_supported) = gui.is_api_supported
            && !unsafe { is_supported(self.plugin, api_cstr.as_ptr(), false) }
        {
            return Err(HostError::InitFailed(format!(
                "CLAP plug-in editor does not support {api:?}"
            )));
        }
        let create = gui.create.ok_or_else(|| {
            HostError::InitFailed("CLAP clap.gui extension is missing create()".into())
        })?;
        if !unsafe { create(self.plugin, api_cstr.as_ptr(), false) } {
            return Err(HostError::InitFailed(format!(
                "CLAP clap.gui.create({api:?}) returned false"
            )));
        }
        self.callbacks.gui_closed.store(false, Ordering::Release);
        if let Ok(mut slot) = self.callbacks.gui_resize_request.lock() {
            *slot = None;
        }
        Ok(ClapEditorHandle {
            shared: self.clone(),
            gui: gui_ptr,
            api,
            attached: false,
            shown: false,
        })
    }

    /// Processes one single-bus audio block with optional host transport and zero allocations.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_block_with_transport(
        &self,
        scratch: &mut ClapAudioScratch,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        let in_single: [&[&[f32]]; 1] = [inputs];
        let in_buses: &[&[&[f32]]] = if inputs.is_empty() { &[] } else { &in_single };
        let mut out_single: [&mut [&mut [f32]]; 1] = [outputs];
        let out_buses: &mut [&mut [&mut [f32]]] = if out_single[0].is_empty() {
            &mut []
        } else {
            &mut out_single
        };
        self.process_buses(
            scratch, in_buses, out_buses, frames, in_events, out_events, transport,
        )
    }

    /// Processes all discovered input and output audio buses in scratch memory with zero allocations.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_buses(
        &self,
        scratch: &mut ClapAudioScratch,
        inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        if !self.processing.load(Ordering::Acquire) {
            return Err(HostError::ProcessFailed(
                "CLAP plug-in is not activated for processing".into(),
            ));
        }

        let n = frames.min(scratch.max_frames);

        for (bus_idx, bus) in scratch.in_buses.iter_mut().enumerate() {
            let src_bus = inputs.get(bus_idx).copied().unwrap_or(&[]);
            for (ch, buf) in bus.channels.iter_mut().enumerate() {
                if let Some(src) = src_bus.get(ch) {
                    let copy_len = n.min(src.len());
                    buf[..copy_len].copy_from_slice(&src[..copy_len]);
                    buf[copy_len..n].fill(0.0);
                } else {
                    buf[..n].fill(0.0);
                }
                bus.ptrs[ch] = buf.as_mut_ptr();
            }
            let ch_count = bus.channels.len();
            scratch.in_clap_bufs[bus_idx] = ClapAudioBuffer {
                data32: if ch_count == 0 {
                    ptr::null_mut()
                } else {
                    bus.ptrs.as_mut_ptr()
                },
                data64: ptr::null_mut(),
                channel_count: ch_count as u32,
                latency: 0,
                constant_mask: 0,
            };
        }

        for (bus_idx, bus) in scratch.out_buses.iter_mut().enumerate() {
            for (ch, buf) in bus.channels.iter_mut().enumerate() {
                buf[..n].fill(0.0);
                bus.ptrs[ch] = buf.as_mut_ptr();
            }
            let ch_count = bus.channels.len();
            scratch.out_clap_bufs[bus_idx] = ClapAudioBuffer {
                data32: if ch_count == 0 {
                    ptr::null_mut()
                } else {
                    bus.ptrs.as_mut_ptr()
                },
                data64: ptr::null_mut(),
                channel_count: ch_count as u32,
                latency: 0,
                constant_mask: 0,
            };
        }

        scratch.in_events.clear();
        for ev in in_events {
            if scratch.in_events.len() + 2 > scratch.in_events.capacity() {
                break;
            }
            let time = ev.sample_offset().min(n.saturating_sub(1) as u32);
            match *ev {
                HostEvent::ParamGesture {
                    kind,
                    param_id,
                    value,
                    ..
                } => match kind {
                    ParamGestureKind::Begin => {
                        scratch
                            .in_events
                            .push(ClapInEvent::ParamGesture(ClapEventParamGesture {
                                header: ClapEventHeader {
                                    size: std::mem::size_of::<ClapEventParamGesture>() as u32,
                                    time,
                                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                                    event_type: CLAP_EVENT_PARAM_GESTURE_BEGIN,
                                    flags: 0,
                                },
                                param_id,
                            }));
                    }
                    ParamGestureKind::Change => {
                        scratch
                            .in_events
                            .push(ClapInEvent::ParamValue(ClapEventParamValue {
                                header: ClapEventHeader {
                                    size: std::mem::size_of::<ClapEventParamValue>() as u32,
                                    time,
                                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                                    event_type: CLAP_EVENT_PARAM_VALUE,
                                    flags: 0,
                                },
                                param_id,
                                cookie: self.cookie_for(param_id),
                                note_id: -1,
                                port_index: -1,
                                channel: -1,
                                key: -1,
                                value,
                            }));
                    }
                    ParamGestureKind::End => {
                        scratch
                            .in_events
                            .push(ClapInEvent::ParamGesture(ClapEventParamGesture {
                                header: ClapEventHeader {
                                    size: std::mem::size_of::<ClapEventParamGesture>() as u32,
                                    time,
                                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                                    event_type: CLAP_EVENT_PARAM_GESTURE_END,
                                    flags: 0,
                                },
                                param_id,
                            }));
                    }
                },
                HostEvent::ParamValue {
                    param_id, value, ..
                } => {
                    scratch
                        .in_events
                        .push(ClapInEvent::ParamValue(ClapEventParamValue {
                            header: ClapEventHeader {
                                size: std::mem::size_of::<ClapEventParamValue>() as u32,
                                time,
                                space_id: CLAP_CORE_EVENT_SPACE_ID,
                                event_type: CLAP_EVENT_PARAM_VALUE,
                                flags: 0,
                            },
                            param_id,
                            cookie: self.cookie_for(param_id),
                            note_id: -1,
                            port_index: -1,
                            channel: -1,
                            key: -1,
                            value,
                        }));
                }
                HostEvent::NoteOn {
                    channel,
                    key,
                    velocity,
                    ..
                } => {
                    scratch.in_events.push(ClapInEvent::Note(ClapEventNote {
                        header: ClapEventHeader {
                            size: std::mem::size_of::<ClapEventNote>() as u32,
                            time,
                            space_id: CLAP_CORE_EVENT_SPACE_ID,
                            event_type: CLAP_EVENT_NOTE_ON,
                            flags: 0,
                        },
                        note_id: -1,
                        port_index: 0,
                        channel: i16::from(channel & 0x0f),
                        key: i16::from(key & 0x7f),
                        velocity: f64::from(velocity.clamp(0.0, 1.0)),
                    }));
                }
                HostEvent::NoteOff {
                    channel,
                    key,
                    velocity,
                    ..
                } => {
                    scratch.in_events.push(ClapInEvent::Note(ClapEventNote {
                        header: ClapEventHeader {
                            size: std::mem::size_of::<ClapEventNote>() as u32,
                            time,
                            space_id: CLAP_CORE_EVENT_SPACE_ID,
                            event_type: CLAP_EVENT_NOTE_OFF,
                            flags: 0,
                        },
                        note_id: -1,
                        port_index: 0,
                        channel: i16::from(channel & 0x0f),
                        key: i16::from(key & 0x7f),
                        velocity: f64::from(velocity.clamp(0.0, 1.0)),
                    }));
                }
                HostEvent::MidiCc {
                    channel, cc, value, ..
                } => {
                    let byte_val = (value.clamp(0.0, 1.0) * 127.0).round() as u8;
                    scratch.in_events.push(ClapInEvent::Midi(ClapEventMidi {
                        header: ClapEventHeader {
                            size: std::mem::size_of::<ClapEventMidi>() as u32,
                            time,
                            space_id: CLAP_CORE_EVENT_SPACE_ID,
                            event_type: CLAP_EVENT_MIDI,
                            flags: 0,
                        },
                        port_index: 0,
                        data: [0xB0 | (channel & 0x0f), cc & 0x7f, byte_val & 0x7f],
                    }));
                }
                HostEvent::MidiRaw { data, .. } => {
                    scratch.in_events.push(ClapInEvent::Midi(ClapEventMidi {
                        header: ClapEventHeader {
                            size: std::mem::size_of::<ClapEventMidi>() as u32,
                            time,
                            space_id: CLAP_CORE_EVENT_SPACE_ID,
                            event_type: CLAP_EVENT_MIDI,
                            flags: 0,
                        },
                        port_index: 0,
                        data,
                    }));
                }
            }
        }

        let clap_transport = transport.map(build_clap_transport);
        let transport_ptr = clap_transport
            .as_ref()
            .map_or(ptr::null(), |t| t as *const ClapEventTransport);

        let in_ctx = InEventsCtx {
            events: scratch.in_events.as_ptr(),
            len: scratch.in_events.len(),
        };
        let in_ev_list = ClapInputEvents {
            ctx: &in_ctx as *const InEventsCtx as *mut c_void,
            size: in_events_size,
            get: in_events_get,
        };
        let mut out_ctx = OutEventsCtx {
            dst: out_events,
            written: 0,
        };
        let out_ev_list = ClapOutputEvents {
            ctx: &mut out_ctx as *mut OutEventsCtx<'_> as *mut c_void,
            try_push: out_events_push,
        };

        let in_bus_count = scratch.in_clap_bufs.len();
        let out_bus_count = scratch.out_clap_bufs.len();
        let proc_data = ClapProcess {
            steady_time: scratch.steady_time,
            frames_count: n as u32,
            transport: transport_ptr,
            audio_inputs: if in_bus_count == 0 {
                ptr::null()
            } else {
                scratch.in_clap_bufs.as_ptr()
            },
            audio_outputs: if out_bus_count == 0 {
                ptr::null_mut()
            } else {
                scratch.out_clap_bufs.as_mut_ptr()
            },
            audio_inputs_count: in_bus_count as u32,
            audio_outputs_count: out_bus_count as u32,
            in_events: &in_ev_list,
            out_events: &out_ev_list,
        };

        let status = unsafe { ((*self.plugin).process)(self.plugin, &proc_data) };
        if status == CLAP_PROCESS_ERROR {
            return Err(HostError::ProcessFailed(
                "CLAP process() returned CLAP_PROCESS_ERROR".into(),
            ));
        }
        scratch.steady_time += n as i64;

        for (bus_idx, dst_bus) in outputs.iter_mut().enumerate() {
            let src_bus = scratch.out_buses.get(bus_idx);
            for (ch, dst) in dst_bus.iter_mut().enumerate() {
                let dst_len = frames.min(dst.len());
                if let Some(src) = src_bus.and_then(|b| b.channels.get(ch)) {
                    let copy_len = n.min(dst_len);
                    dst[..copy_len].copy_from_slice(&src[..copy_len]);
                    dst[copy_len..dst_len].fill(0.0);
                } else {
                    dst[..dst_len].fill(0.0);
                }
            }
        }

        Ok(out_ctx.written)
    }
}

/// Native CLAP `clap.gui` editor lifecycle handle.
pub(crate) struct ClapEditorHandle {
    shared: Arc<ClapShared>,
    gui: *const ClapPluginGui,
    api: WindowApi,
    attached: bool,
    shown: bool,
}

impl Drop for ClapEditorHandle {
    fn drop(&mut self) {
        let gui = unsafe { &*self.gui };
        if self.shown
            && let Some(hide) = gui.hide
        {
            unsafe {
                let _ = hide(self.shared.plugin);
            }
            self.shown = false;
        }
        if let Some(destroy) = gui.destroy {
            unsafe { destroy(self.shared.plugin) };
        }
        if let Ok(mut cb) = self.shared.callbacks.gui_resize_callback.lock() {
            *cb = None;
        }
    }
}

impl ClapEditorHandle {
    pub(crate) fn api(&self) -> WindowApi {
        self.api
    }

    pub(crate) fn is_api_supported(&self, api: WindowApi) -> bool {
        self.shared.supports_editor_api(api)
    }

    pub(crate) fn size(&self) -> Result<EditorSize, HostError> {
        let gui = unsafe { &*self.gui };
        let get_size = gui.get_size.ok_or_else(|| {
            HostError::InitFailed("CLAP clap.gui extension is missing get_size()".into())
        })?;
        let (mut w, mut h) = (0u32, 0u32);
        if unsafe { get_size(self.shared.plugin, &mut w, &mut h) } {
            Ok(EditorSize {
                width: w,
                height: h,
            })
        } else {
            Err(HostError::InitFailed(
                "CLAP clap.gui.get_size() returned false".into(),
            ))
        }
    }

    pub(crate) fn can_resize(&self) -> bool {
        let gui = unsafe { &*self.gui };
        gui.can_resize
            .is_some_and(|f| unsafe { f(self.shared.plugin) })
    }

    pub(crate) fn adjust_size(&self, width: u32, height: u32) -> Result<EditorSize, HostError> {
        let gui = unsafe { &*self.gui };
        let (mut w, mut h) = (width, height);
        if let Some(adjust) = gui.adjust_size {
            if unsafe { adjust(self.shared.plugin, &mut w, &mut h) } {
                return Ok(EditorSize {
                    width: w,
                    height: h,
                });
            }
            return Err(HostError::InitFailed(
                "CLAP clap.gui.adjust_size() returned false".into(),
            ));
        }
        Ok(EditorSize { width, height })
    }

    pub(crate) fn set_size(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        let gui = unsafe { &*self.gui };
        let set_size = gui.set_size.ok_or_else(|| {
            HostError::InitFailed("CLAP clap.gui extension is missing set_size()".into())
        })?;
        if unsafe { set_size(self.shared.plugin, width, height) } {
            Ok(())
        } else {
            Err(HostError::InitFailed(
                "CLAP clap.gui.set_size() returned false".into(),
            ))
        }
    }

    pub(crate) fn set_scale(&mut self, scale: f64) -> Result<bool, HostError> {
        let gui = unsafe { &*self.gui };
        if let Some(set_scale) = gui.set_scale {
            Ok(unsafe { set_scale(self.shared.plugin, scale) })
        } else {
            Ok(false)
        }
    }

    pub(crate) fn attach(&mut self, parent: ParentWindow) -> Result<(), HostError> {
        let gui = unsafe { &*self.gui };
        let set_parent = gui.set_parent.ok_or_else(|| {
            HostError::InitFailed("CLAP clap.gui extension is missing set_parent()".into())
        })?;
        let window = ClapWindow {
            api: parent.api().clap_api_cstr().as_ptr(),
            specific: match parent {
                ParentWindow::Cocoa(ptr) => ClapWindowHandle { cocoa: ptr },
                ParentWindow::Win32(ptr) => ClapWindowHandle { win32: ptr },
                ParentWindow::X11(id) => ClapWindowHandle { x11: id as c_ulong },
                ParentWindow::Wayland(ptr) => ClapWindowHandle { ptr },
            },
        };
        if unsafe { set_parent(self.shared.plugin, &window) } {
            self.attached = true;
            Ok(())
        } else {
            Err(HostError::InitFailed(
                "CLAP clap.gui.set_parent() returned false".into(),
            ))
        }
    }

    pub(crate) fn detach(&mut self) -> Result<(), HostError> {
        if self.shown {
            self.hide()?;
        }
        self.attached = false;
        Ok(())
    }

    pub(crate) fn show(&mut self) -> Result<(), HostError> {
        let gui = unsafe { &*self.gui };
        if let Some(show) = gui.show
            && !unsafe { show(self.shared.plugin) }
        {
            return Err(HostError::InitFailed(
                "CLAP clap.gui.show() returned false".into(),
            ));
        }
        self.shown = true;
        Ok(())
    }

    pub(crate) fn hide(&mut self) -> Result<(), HostError> {
        let gui = unsafe { &*self.gui };
        if let Some(hide) = gui.hide
            && !unsafe { hide(self.shared.plugin) }
        {
            return Err(HostError::InitFailed(
                "CLAP clap.gui.hide() returned false".into(),
            ));
        }
        self.shown = false;
        Ok(())
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.attached
    }

    pub(crate) fn set_resize_callback(&self, cb: Option<ResizeCallback>) {
        if let Ok(mut slot) = self.shared.callbacks.gui_resize_callback.lock() {
            *slot = cb;
        }
    }

    pub(crate) fn take_resize_request(&self) -> Option<EditorSize> {
        self.shared
            .callbacks
            .gui_resize_request
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }
}

fn build_clap_transport(t: &TransportInfo) -> ClapEventTransport {
    let mut flags = CLAP_TRANSPORT_HAS_TEMPO
        | CLAP_TRANSPORT_HAS_BEATS_TIMELINE
        | CLAP_TRANSPORT_HAS_SECONDS_TIMELINE
        | CLAP_TRANSPORT_HAS_TIME_SIGNATURE;
    if t.playing {
        flags |= CLAP_TRANSPORT_IS_PLAYING;
    }
    if t.recording {
        flags |= CLAP_TRANSPORT_IS_RECORDING;
    }
    if t.looping {
        flags |= CLAP_TRANSPORT_IS_LOOP_ACTIVE;
    }

    let beat_factor = CLAP_BEATTIME_FACTOR as f64;
    let sec_factor = CLAP_SECTIME_FACTOR as f64;
    let beats_per_sec = t.tempo.max(1.0) / 60.0;
    let beats_per_bar =
        f64::from(t.time_sig_num.max(1)) * (4.0 / f64::from(t.time_sig_denom.max(1)));
    let bar_number = if beats_per_bar > 0.0 {
        (t.bar_start_beat / beats_per_bar).floor() as i32
    } else {
        0
    };

    ClapEventTransport {
        header: ClapEventHeader {
            size: std::mem::size_of::<ClapEventTransport>() as u32,
            time: 0,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            event_type: CLAP_EVENT_TRANSPORT,
            flags: 0,
        },
        flags,
        song_pos_beats: (t.beat_position * beat_factor).round() as i64,
        song_pos_seconds: (t.position_seconds * sec_factor).round() as i64,
        tempo: t.tempo,
        tempo_inc: 0.0,
        loop_start_beats: (t.loop_start_beats * beat_factor).round() as i64,
        loop_end_beats: (t.loop_end_beats * beat_factor).round() as i64,
        loop_start_seconds: ((t.loop_start_beats / beats_per_sec) * sec_factor).round() as i64,
        loop_end_seconds: ((t.loop_end_beats / beats_per_sec) * sec_factor).round() as i64,
        bar_start: (t.bar_start_beat * beat_factor).round() as i64,
        bar_number,
        tsig_num: t.time_sig_num,
        tsig_denom: t.time_sig_denom,
    }
}

fn cstr_opt(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
    }
}

fn cstr_buf(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned() }
}

fn read_cstr_array(mut ptr: *const *const c_char) -> Vec<String> {
    let mut out = Vec::new();
    if ptr.is_null() {
        return out;
    }
    unsafe {
        while !(*ptr).is_null() {
            out.push(cstr_opt(*ptr));
            ptr = ptr.add(1);
        }
    }
    out
}

fn query_audio_ports(plugin: *const ClapPlugin) -> (Vec<AudioPortInfo>, Vec<AudioPortInfo>) {
    let ptr = unsafe { ((*plugin).get_extension)(plugin, c"clap.audio-ports".as_ptr()) }
        as *const ClapPluginAudioPorts;
    if ptr.is_null() {
        return (Vec::new(), Vec::new());
    }
    let ext = unsafe { &*ptr };
    let read_dir = |is_input: bool| -> Vec<AudioPortInfo> {
        let count = unsafe { (ext.count)(plugin, is_input) };
        let mut ports = Vec::with_capacity(count as usize);
        for index in 0..count {
            let mut info: ClapAudioPortInfo = unsafe { std::mem::zeroed() };
            if unsafe { (ext.get)(plugin, index, is_input, &mut info) } {
                ports.push(AudioPortInfo {
                    index,
                    name: cstr_buf(&info.name),
                    channel_count: info.channel_count,
                    is_main: (info.flags & CLAP_AUDIO_PORT_IS_MAIN) != 0,
                });
            }
        }
        ports
    };
    (read_dir(true), read_dir(false))
}

fn query_note_ports(plugin: *const ClapPlugin) -> (Vec<NotePortInfo>, Vec<NotePortInfo>) {
    let ptr = unsafe { ((*plugin).get_extension)(plugin, c"clap.note-ports".as_ptr()) }
        as *const ClapPluginNotePorts;
    if ptr.is_null() {
        return (Vec::new(), Vec::new());
    }
    let ext = unsafe { &*ptr };
    let read_dir = |is_input: bool| -> Vec<NotePortInfo> {
        let count = unsafe { (ext.count)(plugin, is_input) };
        let mut ports = Vec::with_capacity(count as usize);
        for index in 0..count {
            let mut info: ClapNotePortInfo = unsafe { std::mem::zeroed() };
            if unsafe { (ext.get)(plugin, index, is_input, &mut info) } {
                ports.push(NotePortInfo {
                    index,
                    name: cstr_buf(&info.name),
                    supports_midi: (info.supported_dialects
                        & (CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI))
                        != 0,
                });
            }
        }
        ports
    };
    (read_dir(true), read_dir(false))
}

fn query_params(plugin: *const ClapPlugin) -> (Vec<ParamInfo>, Vec<(u32, *mut c_void)>) {
    let ptr = unsafe { ((*plugin).get_extension)(plugin, c"clap.params".as_ptr()) }
        as *const ClapPluginParams;
    if ptr.is_null() {
        return (Vec::new(), Vec::new());
    }
    let ext = unsafe { &*ptr };
    let count = unsafe { (ext.count)(plugin) };
    let mut params = Vec::with_capacity(count as usize);
    let mut cookies = Vec::with_capacity(count as usize);
    for index in 0..count {
        let mut info: ClapParamInfo = unsafe { std::mem::zeroed() };
        if unsafe { (ext.get_info)(plugin, index, &mut info) } {
            let is_stepped = (info.flags & CLAP_PARAM_FLAG_STEPPED) != 0;
            let step_count = if is_stepped && info.max_value > info.min_value {
                (info.max_value - info.min_value).round() as i32
            } else {
                0
            };
            cookies.push((info.id, info.cookie));
            params.push(ParamInfo {
                id: info.id,
                index: index as usize,
                name: cstr_buf(&info.name),
                module: cstr_buf(&info.module),
                unit: String::new(),
                min_value: info.min_value,
                max_value: info.max_value,
                default_value: info.default_value,
                step_count,
                is_automatable: (info.flags & CLAP_PARAM_FLAG_AUTOMATABLE) != 0,
                is_stepped,
                is_enum: (info.flags & CLAP_PARAM_FLAG_ENUM) != 0,
                is_hidden: (info.flags & CLAP_PARAM_FLAG_HIDDEN) != 0,
                is_read_only: (info.flags & CLAP_PARAM_FLAG_READONLY) != 0,
                is_bypass: (info.flags & CLAP_PARAM_FLAG_BYPASS) != 0,
            });
        }
    }
    (params, cookies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct MockClapState {
        host: *const ClapHost,
        seen_transport: Option<ClapEventTransport>,
        seen_in_buses: u32,
        seen_out_buses: u32,
        gui_created: bool,
        gui_destroyed: bool,
        gui_shown: bool,
        gui_parent: *mut c_void,
        gui_scale: f64,
        gui_width: u32,
        gui_height: u32,
    }

    unsafe extern "C" fn mock_init(_plugin: *const ClapPlugin) -> bool {
        true
    }
    unsafe extern "C" fn mock_destroy(_plugin: *const ClapPlugin) {}
    unsafe extern "C" fn mock_activate(
        _plugin: *const ClapPlugin,
        _sr: f64,
        _min: u32,
        _max: u32,
    ) -> bool {
        true
    }
    unsafe extern "C" fn mock_deactivate(_plugin: *const ClapPlugin) {}
    unsafe extern "C" fn mock_start_processing(_plugin: *const ClapPlugin) -> bool {
        true
    }
    unsafe extern "C" fn mock_stop_processing(_plugin: *const ClapPlugin) {}
    unsafe extern "C" fn mock_reset(_plugin: *const ClapPlugin) {}
    unsafe extern "C" fn mock_on_main_thread(_plugin: *const ClapPlugin) {}

    unsafe extern "C" fn mock_process(plugin: *const ClapPlugin, proc: *const ClapProcess) -> i32 {
        let state = unsafe { &mut *((*plugin).plugin_data as *mut MockClapState) };
        let p = unsafe { &*proc };
        state.seen_in_buses = p.audio_inputs_count;
        state.seen_out_buses = p.audio_outputs_count;
        if !p.transport.is_null() {
            state.seen_transport = Some(unsafe { *p.transport });
        }
        let n = p.frames_count as usize;
        // Mix bus 0 (main) * (1 - |bus 1 (sidechain)|) into output bus 0,
        // and echo bus 1 into output bus 1.
        if p.audio_inputs_count >= 2 && p.audio_outputs_count >= 2 {
            let in0 = unsafe { &*p.audio_inputs.add(0) };
            let in1 = unsafe { &*p.audio_inputs.add(1) };
            let out0 = unsafe { &*p.audio_outputs.add(0) };
            let out1 = unsafe { &*p.audio_outputs.add(1) };
            for ch in 0..in0.channel_count.min(out0.channel_count) as usize {
                let s0 = unsafe { std::slice::from_raw_parts(*in0.data32.add(ch), n) };
                let s1 = unsafe { std::slice::from_raw_parts(*in1.data32.add(ch), n) };
                let d0 = unsafe { std::slice::from_raw_parts_mut(*out0.data32.add(ch), n) };
                let d1 = unsafe { std::slice::from_raw_parts_mut(*out1.data32.add(ch), n) };
                for i in 0..n {
                    d0[i] = s0[i] * (1.0 - s1[i].abs());
                    d1[i] = s1[i];
                }
            }
        }
        1 // CLAP_PROCESS_CONTINUE
    }

    unsafe extern "C" fn mock_gui_is_api_supported(
        _plugin: *const ClapPlugin,
        api: *const c_char,
        is_floating: bool,
    ) -> bool {
        !is_floating && unsafe { CStr::from_ptr(api) } == c"cocoa"
    }

    unsafe extern "C" fn mock_gui_create(
        plugin: *const ClapPlugin,
        _api: *const c_char,
        _is_floating: bool,
    ) -> bool {
        let state = unsafe { &mut *((*plugin).plugin_data as *mut MockClapState) };
        state.gui_created = true;
        true
    }

    unsafe extern "C" fn mock_gui_destroy(plugin: *const ClapPlugin) {
        let state = unsafe { &mut *((*plugin).plugin_data as *mut MockClapState) };
        state.gui_destroyed = true;
    }

    unsafe extern "C" fn mock_gui_set_scale(plugin: *const ClapPlugin, scale: f64) -> bool {
        let state = unsafe { &mut *((*plugin).plugin_data as *mut MockClapState) };
        state.gui_scale = scale;
        true
    }

    unsafe extern "C" fn mock_gui_get_size(
        plugin: *const ClapPlugin,
        w: *mut u32,
        h: *mut u32,
    ) -> bool {
        let state = unsafe { &*((*plugin).plugin_data as *const MockClapState) };
        unsafe {
            *w = state.gui_width;
            *h = state.gui_height;
        }
        true
    }

    unsafe extern "C" fn mock_gui_can_resize(_plugin: *const ClapPlugin) -> bool {
        true
    }

    unsafe extern "C" fn mock_gui_adjust_size(
        _plugin: *const ClapPlugin,
        w: *mut u32,
        h: *mut u32,
    ) -> bool {
        unsafe {
            *w = (*w).clamp(320, 1280);
            *h = (*h).clamp(200, 960);
        }
        true
    }

    unsafe extern "C" fn mock_gui_set_size(plugin: *const ClapPlugin, w: u32, h: u32) -> bool {
        let state = unsafe { &mut *((*plugin).plugin_data as *mut MockClapState) };
        state.gui_width = w;
        state.gui_height = h;
        true
    }

    unsafe extern "C" fn mock_gui_set_parent(
        plugin: *const ClapPlugin,
        window: *const ClapWindow,
    ) -> bool {
        let state = unsafe { &mut *((*plugin).plugin_data as *mut MockClapState) };
        state.gui_parent = unsafe { (*window).specific.cocoa };
        true
    }

    unsafe extern "C" fn mock_gui_show(plugin: *const ClapPlugin) -> bool {
        let state = unsafe { &mut *((*plugin).plugin_data as *mut MockClapState) };
        state.gui_shown = true;
        true
    }

    unsafe extern "C" fn mock_gui_hide(plugin: *const ClapPlugin) -> bool {
        let state = unsafe { &mut *((*plugin).plugin_data as *mut MockClapState) };
        state.gui_shown = false;
        true
    }

    static MOCK_CLAP_GUI: ClapPluginGui = ClapPluginGui {
        is_api_supported: Some(mock_gui_is_api_supported),
        get_preferred_api: None,
        create: Some(mock_gui_create),
        destroy: Some(mock_gui_destroy),
        set_scale: Some(mock_gui_set_scale),
        get_size: Some(mock_gui_get_size),
        can_resize: Some(mock_gui_can_resize),
        get_resize_hints: None,
        adjust_size: Some(mock_gui_adjust_size),
        set_size: Some(mock_gui_set_size),
        set_parent: Some(mock_gui_set_parent),
        set_transient: None,
        suggest_title: None,
        show: Some(mock_gui_show),
        hide: Some(mock_gui_hide),
    };

    unsafe extern "C" fn mock_get_extension(
        _plugin: *const ClapPlugin,
        id: *const c_char,
    ) -> *const c_void {
        if unsafe { CStr::from_ptr(id) } == c"clap.gui" {
            &MOCK_CLAP_GUI as *const ClapPluginGui as *const c_void
        } else {
            ptr::null()
        }
    }

    #[test]
    fn clap_transport_multibus_and_editor_lifecycle() {
        let callbacks = Box::new(HostCallbacks::new());
        let host = Box::new(ClapHost {
            clap_version: ClapVersion {
                major: 1,
                minor: 2,
                revision: 2,
            },
            host_data: &*callbacks as *const HostCallbacks as *mut c_void,
            name: c"gedk-fx-host".as_ptr(),
            vendor: c"gedk".as_ptr(),
            url: c"https://gedk.dev".as_ptr(),
            version: c"0.1.0".as_ptr(),
            get_extension: host_get_extension,
            request_restart: host_request_restart,
            request_process: host_request_process,
            request_callback: host_request_callback,
        });
        let host_ptr = &*host as *const ClapHost;

        let mut mock_state = Box::new(MockClapState {
            host: host_ptr,
            seen_transport: None,
            seen_in_buses: 0,
            seen_out_buses: 0,
            gui_created: false,
            gui_destroyed: false,
            gui_shown: false,
            gui_parent: ptr::null_mut(),
            gui_scale: 1.0,
            gui_width: 640,
            gui_height: 400,
        });
        let state_ptr = &mut *mock_state as *mut MockClapState;

        let mock_plugin = Box::new(ClapPlugin {
            desc: ptr::null(),
            plugin_data: state_ptr as *mut c_void,
            init: mock_init,
            destroy: mock_destroy,
            activate: mock_activate,
            deactivate: mock_deactivate,
            start_processing: mock_start_processing,
            stop_processing: mock_stop_processing,
            reset: mock_reset,
            process: mock_process,
            get_extension: mock_get_extension,
            on_main_thread: mock_on_main_thread,
        });
        let plugin_ptr = Box::into_raw(mock_plugin);

        let audio_inputs = vec![
            AudioPortInfo {
                index: 0,
                name: "Main".into(),
                channel_count: 2,
                is_main: true,
            },
            AudioPortInfo {
                index: 1,
                name: "Sidechain".into(),
                channel_count: 2,
                is_main: false,
            },
        ];
        let audio_outputs = vec![
            AudioPortInfo {
                index: 0,
                name: "Main Out".into(),
                channel_count: 2,
                is_main: true,
            },
            AudioPortInfo {
                index: 1,
                name: "Aux Out".into(),
                channel_count: 2,
                is_main: false,
            },
        ];

        let shared = Arc::new(ClapShared {
            plugin: plugin_ptr,
            entry: ptr::null(),
            _host: host,
            callbacks,
            active: AtomicBool::new(false),
            processing: AtomicBool::new(false),
            descriptor: PluginDescriptor {
                format: PluginFormat::Clap,
                id: PluginId::Clap("com.gedk.mock".into()),
                stable_id: "com.gedk.mock".into(),
                name: "Mock".into(),
                vendor: "gedk".into(),
                version: "1.0".into(),
                description: String::new(),
                url: String::new(),
                features: Vec::new(),
                bundle_path: PathBuf::new(),
                binary_path: PathBuf::new(),
            },
            audio_inputs: audio_inputs.clone(),
            audio_outputs: audio_outputs.clone(),
            note_inputs: Vec::new(),
            note_outputs: Vec::new(),
            parameters: Vec::new(),
            param_cookies: Vec::new(),
            library: None,
        });

        shared.activate(48_000.0, 64).expect("activate");
        let mut scratch = ClapAudioScratch::new(&audio_inputs, &audio_outputs, 64);

        let main_l = [0.8f32; 16];
        let main_r = [0.4f32; 16];
        let sc_l = [0.5f32; 16];
        let sc_r = [0.25f32; 16];
        let in0: [&[f32]; 2] = [&main_l, &main_r];
        let in1: [&[f32]; 2] = [&sc_l, &sc_r];

        let mut o0_l = [0.0f32; 16];
        let mut o0_r = [0.0f32; 16];
        let mut o1_l = [0.0f32; 16];
        let mut o1_r = [0.0f32; 16];
        let mut out0: [&mut [f32]; 2] = [&mut o0_l, &mut o0_r];
        let mut out1: [&mut [f32]; 2] = [&mut o1_l, &mut o1_r];
        let mut out_events = [];

        let transport = TransportInfo {
            tempo: 132.5,
            playing: true,
            recording: true,
            looping: true,
            position_samples: 48_000,
            position_seconds: 1.0,
            beat_position: 2.5,
            bar_start_beat: 0.0,
            time_sig_num: 6,
            time_sig_denom: 8,
            loop_start_beats: 4.0,
            loop_end_beats: 12.0,
        };

        shared
            .process_buses(
                &mut scratch,
                &[&in0, &in1],
                &mut [&mut out0, &mut out1],
                16,
                &[],
                &mut out_events,
                Some(&transport),
            )
            .expect("process_buses");

        assert!((o0_l[0] - 0.4).abs() < 1e-6);
        assert!((o0_r[0] - 0.3).abs() < 1e-6);
        assert!((o1_l[0] - 0.5).abs() < 1e-6);
        assert!((o1_r[0] - 0.25).abs() < 1e-6);

        let st = unsafe { &*state_ptr };
        assert_eq!(st.seen_in_buses, 2);
        assert_eq!(st.seen_out_buses, 2);
        let tr = st.seen_transport.expect("CLAP transport populated");
        assert_eq!(tr.header.event_type, CLAP_EVENT_TRANSPORT);
        assert!((tr.tempo - 132.5).abs() < 1e-9);
        assert_eq!(tr.tsig_num, 6);
        assert_eq!(tr.tsig_denom, 8);
        assert_ne!(tr.flags & CLAP_TRANSPORT_IS_PLAYING, 0);
        assert_ne!(tr.flags & CLAP_TRANSPORT_IS_RECORDING, 0);
        assert_ne!(tr.flags & CLAP_TRANSPORT_IS_LOOP_ACTIVE, 0);
        assert_eq!(
            tr.song_pos_beats,
            (2.5 * CLAP_BEATTIME_FACTOR as f64).round() as i64
        );
        assert_eq!(tr.song_pos_seconds, CLAP_SECTIME_FACTOR);

        // Editor lifecycle + clap_host_gui.request_resize callback.
        assert!(shared.has_editor());
        assert!(shared.supports_editor_api(WindowApi::Cocoa));
        assert!(!shared.supports_editor_api(WindowApi::Win32));

        let mut editor = shared.open_editor(WindowApi::Cocoa).expect("open editor");
        assert_eq!(
            editor.size().unwrap(),
            EditorSize {
                width: 640,
                height: 400
            }
        );
        assert!(editor.can_resize());
        assert_eq!(
            editor.adjust_size(100, 2000).unwrap(),
            EditorSize {
                width: 320,
                height: 960
            }
        );
        editor.set_size(800, 500).unwrap();
        assert_eq!(
            editor.size().unwrap(),
            EditorSize {
                width: 800,
                height: 500
            }
        );
        assert!(editor.set_scale(2.0).unwrap());

        let fake_parent = 0x1234usize as *mut c_void;
        editor.attach(ParentWindow::Cocoa(fake_parent)).unwrap();
        assert!(editor.is_attached());
        editor.show().unwrap();

        let resized_cb = Arc::new(Mutex::new(None));
        let resized_cb_clone = resized_cb.clone();
        editor.set_resize_callback(Some(Arc::new(move |sz| {
            *resized_cb_clone.lock().unwrap() = Some(sz);
            true
        })));

        // Simulate plug-in calling host's `clap.gui` extension `request_resize`.
        let host_gui = unsafe {
            let ext =
                ((*st.host).get_extension)(st.host, c"clap.gui".as_ptr()) as *const ClapHostGui;
            assert!(!ext.is_null());
            &*ext
        };
        assert!(unsafe { (host_gui.request_resize)(st.host, 900, 600) });
        assert_eq!(
            editor.take_resize_request(),
            Some(EditorSize {
                width: 900,
                height: 600
            })
        );
        assert_eq!(
            *resized_cb.lock().unwrap(),
            Some(EditorSize {
                width: 900,
                height: 600
            })
        );

        editor.hide().unwrap();
        editor.detach().unwrap();
        drop(editor);

        let st = unsafe { &*state_ptr };
        assert!(st.gui_created);
        assert!(st.gui_destroyed);
        assert!(!st.gui_shown);
        assert_eq!(st.gui_parent, fake_parent);
        assert!((st.gui_scale - 2.0).abs() < 1e-9);

        drop(shared);
        unsafe {
            drop(Box::from_raw(plugin_ptr));
        }
    }
}
