use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use libloading::Library;

use crate::bundle::ResolvedBundle;
use crate::editor::{EditorSize, ParentWindow, ResizeCallback, WindowApi};
use crate::error::HostError;
use crate::types::{
    AudioPortInfo, HostEvent, NotePortInfo, ParamGestureKind, ParamInfo, PluginDescriptor,
    PluginFormat, PluginId, PluginOutEvent, TransportInfo, format_fuid_hex,
};
use crate::vst3_abi::*;

const MAX_SCRATCH_CHANNELS: usize = 32;
const MAX_PARAM_QUEUES: usize = 128;
const MAX_POINTS_PER_QUEUE: usize = 16;
const MAX_VST3_EVENTS: usize = 256;

// Host COM objects: `IHostApplication`, `IComponentHandler`, and `IBStream`.

#[repr(C)]
struct HostApplication {
    vtbl: *const IHostApplicationVtbl,
}

static HOST_APP_VTBL: IHostApplicationVtbl = IHostApplicationVtbl {
    base: FUnknownVtbl {
        query_interface: host_app_qi,
        add_ref: noop_add_ref,
        release: noop_release,
    },
    get_name: host_app_get_name,
    create_instance: host_app_create_instance,
};

unsafe extern "system" fn noop_add_ref(_this: *mut c_void) -> u32 {
    1
}

unsafe extern "system" fn noop_release(_this: *mut c_void) -> u32 {
    1
}

unsafe extern "system" fn host_app_qi(
    this: *mut c_void,
    iid: *const Tuid,
    obj: *mut *mut c_void,
) -> TResult {
    if iid.is_null() || obj.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let id = unsafe { *iid };
    if id == IID_FUNKNOWN || id == IID_IHOST_APPLICATION {
        unsafe { *obj = this };
        K_RESULT_OK
    } else {
        unsafe { *obj = ptr::null_mut() };
        K_NO_INTERFACE
    }
}

unsafe extern "system" fn host_app_get_name(_this: *mut c_void, name: *mut TChar) -> TResult {
    if name.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let dst = unsafe { std::slice::from_raw_parts_mut(name, 128) };
    write_utf16(dst, "gedk-fx-host");
    K_RESULT_OK
}

unsafe extern "system" fn host_app_create_instance(
    _this: *mut c_void,
    _cid: *mut Tuid,
    _iid: *mut Tuid,
    obj: *mut *mut c_void,
) -> TResult {
    if !obj.is_null() {
        unsafe { *obj = ptr::null_mut() };
    }
    K_NOT_IMPLEMENTED
}

#[repr(C)]
struct ComponentHandler {
    vtbl: *const IComponentHandlerVtbl,
    restart_flags: AtomicI32,
    pending_events: Mutex<Vec<PluginOutEvent>>,
}

static COMPONENT_HANDLER_VTBL: IComponentHandlerVtbl = IComponentHandlerVtbl {
    base: FUnknownVtbl {
        query_interface: handler_qi,
        add_ref: noop_add_ref,
        release: noop_release,
    },
    begin_edit: handler_begin_edit,
    perform_edit: handler_perform_edit,
    end_edit: handler_end_edit,
    restart_component: handler_restart_component,
};

unsafe extern "system" fn handler_qi(
    this: *mut c_void,
    iid: *const Tuid,
    obj: *mut *mut c_void,
) -> TResult {
    if iid.is_null() || obj.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let id = unsafe { *iid };
    if id == IID_FUNKNOWN || id == IID_ICOMPONENT_HANDLER {
        unsafe { *obj = this };
        K_RESULT_OK
    } else {
        unsafe { *obj = ptr::null_mut() };
        K_NO_INTERFACE
    }
}

unsafe extern "system" fn handler_begin_edit(this: *mut c_void, id: ParamId) -> TResult {
    let handler = unsafe { &*(this as *const ComponentHandler) };
    if let Ok(mut q) = handler.pending_events.lock() {
        q.push(PluginOutEvent::GestureBegin(id));
    }
    K_RESULT_OK
}

unsafe extern "system" fn handler_perform_edit(
    this: *mut c_void,
    id: ParamId,
    value: ParamValue,
) -> TResult {
    let handler = unsafe { &*(this as *const ComponentHandler) };
    if let Ok(mut q) = handler.pending_events.lock() {
        q.push(PluginOutEvent::ParamValue {
            param_id: id,
            value,
        });
    }
    K_RESULT_OK
}

unsafe extern "system" fn handler_end_edit(this: *mut c_void, id: ParamId) -> TResult {
    let handler = unsafe { &*(this as *const ComponentHandler) };
    if let Ok(mut q) = handler.pending_events.lock() {
        q.push(PluginOutEvent::GestureEnd(id));
    }
    K_RESULT_OK
}

unsafe extern "system" fn handler_restart_component(this: *mut c_void, flags: i32) -> TResult {
    let handler = unsafe { &*(this as *const ComponentHandler) };
    handler.restart_flags.fetch_or(flags, Ordering::Release);
    K_RESULT_OK
}

#[repr(C)]
struct MemoryBStream {
    vtbl: *const IBStreamVtbl,
    data: Vec<u8>,
    pos: usize,
}

static MEMORY_BSTREAM_VTBL: IBStreamVtbl = IBStreamVtbl {
    base: FUnknownVtbl {
        query_interface: bstream_qi,
        add_ref: noop_add_ref,
        release: noop_release,
    },
    read: bstream_read,
    write: bstream_write,
    seek: bstream_seek,
    tell: bstream_tell,
};

impl MemoryBStream {
    fn new_empty() -> Self {
        Self {
            vtbl: &MEMORY_BSTREAM_VTBL,
            data: Vec::new(),
            pos: 0,
        }
    }

    fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            vtbl: &MEMORY_BSTREAM_VTBL,
            data: bytes.to_vec(),
            pos: 0,
        }
    }
}

unsafe extern "system" fn bstream_qi(
    this: *mut c_void,
    iid: *const Tuid,
    obj: *mut *mut c_void,
) -> TResult {
    if iid.is_null() || obj.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let id = unsafe { *iid };
    if id == IID_FUNKNOWN || id == IID_IBSTREAM {
        unsafe { *obj = this };
        K_RESULT_OK
    } else {
        unsafe { *obj = ptr::null_mut() };
        K_NO_INTERFACE
    }
}

unsafe extern "system" fn bstream_read(
    this: *mut c_void,
    buffer: *mut c_void,
    num_bytes: i32,
    num_bytes_read: *mut i32,
) -> TResult {
    if buffer.is_null() || num_bytes < 0 {
        return K_INVALID_ARGUMENT;
    }
    let stream = unsafe { &mut *(this as *mut MemoryBStream) };
    let avail = stream.data.len().saturating_sub(stream.pos);
    let take = avail.min(num_bytes as usize);
    if take > 0 {
        unsafe {
            ptr::copy_nonoverlapping(
                stream.data.as_ptr().add(stream.pos),
                buffer as *mut u8,
                take,
            );
        }
        stream.pos += take;
    }
    if !num_bytes_read.is_null() {
        unsafe { *num_bytes_read = take as i32 };
    }
    K_RESULT_OK
}

unsafe extern "system" fn bstream_write(
    this: *mut c_void,
    buffer: *const c_void,
    num_bytes: i32,
    num_bytes_written: *mut i32,
) -> TResult {
    if buffer.is_null() || num_bytes < 0 {
        return K_INVALID_ARGUMENT;
    }
    let stream = unsafe { &mut *(this as *mut MemoryBStream) };
    let n = num_bytes as usize;
    let slice = unsafe { std::slice::from_raw_parts(buffer as *const u8, n) };
    let end = stream.pos + n;
    if end > stream.data.len() {
        stream.data.resize(end, 0);
    }
    stream.data[stream.pos..end].copy_from_slice(slice);
    stream.pos = end;
    if !num_bytes_written.is_null() {
        unsafe { *num_bytes_written = n as i32 };
    }
    K_RESULT_OK
}

unsafe extern "system" fn bstream_seek(
    this: *mut c_void,
    pos: i64,
    mode: i32,
    result: *mut i64,
) -> TResult {
    let stream = unsafe { &mut *(this as *mut MemoryBStream) };
    let base: i64 = match mode {
        K_IB_SEEK_SET => 0,
        K_IB_SEEK_CUR => stream.pos as i64,
        K_IB_SEEK_END => stream.data.len() as i64,
        _ => return K_INVALID_ARGUMENT,
    };
    let next = (base + pos).clamp(0, stream.data.len() as i64) as usize;
    stream.pos = next;
    if !result.is_null() {
        unsafe { *result = next as i64 };
    }
    K_RESULT_OK
}

unsafe extern "system" fn bstream_tell(this: *mut c_void, pos: *mut i64) -> TResult {
    if pos.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let stream = unsafe { &*(this as *const MemoryBStream) };
    unsafe { *pos = stream.pos as i64 };
    K_RESULT_OK
}

// Allocation-free audio-thread COM containers: `IParameterChanges` and `IEventList`.

#[repr(C)]
struct HostParamValueQueue {
    vtbl: *const IParamValueQueueVtbl,
    param_id: ParamId,
    points: [(i32, ParamValue); MAX_POINTS_PER_QUEUE],
    len: usize,
}

static PARAM_VALUE_QUEUE_VTBL: IParamValueQueueVtbl = IParamValueQueueVtbl {
    base: FUnknownVtbl {
        query_interface: pvq_qi,
        add_ref: noop_add_ref,
        release: noop_release,
    },
    get_parameter_id: pvq_get_param_id,
    get_point_count: pvq_get_point_count,
    get_point: pvq_get_point,
    add_point: pvq_add_point,
};

impl HostParamValueQueue {
    fn empty() -> Self {
        Self {
            vtbl: &PARAM_VALUE_QUEUE_VTBL,
            param_id: 0,
            points: [(0, 0.0); MAX_POINTS_PER_QUEUE],
            len: 0,
        }
    }

    fn reset(&mut self, param_id: ParamId) {
        self.param_id = param_id;
        self.len = 0;
    }

    fn push_point(&mut self, sample_offset: i32, value: ParamValue) -> Option<i32> {
        if self.len >= MAX_POINTS_PER_QUEUE {
            return None;
        }
        let idx = self.len;
        self.points[idx] = (sample_offset, value);
        self.len += 1;
        Some(idx as i32)
    }
}

unsafe extern "system" fn pvq_qi(
    this: *mut c_void,
    iid: *const Tuid,
    obj: *mut *mut c_void,
) -> TResult {
    if iid.is_null() || obj.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let id = unsafe { *iid };
    if id == IID_FUNKNOWN || id == IID_IPARAM_VALUE_QUEUE {
        unsafe { *obj = this };
        K_RESULT_OK
    } else {
        unsafe { *obj = ptr::null_mut() };
        K_NO_INTERFACE
    }
}

unsafe extern "system" fn pvq_get_param_id(this: *mut c_void) -> ParamId {
    unsafe { (*(this as *const HostParamValueQueue)).param_id }
}

unsafe extern "system" fn pvq_get_point_count(this: *mut c_void) -> i32 {
    unsafe { (*(this as *const HostParamValueQueue)).len as i32 }
}

unsafe extern "system" fn pvq_get_point(
    this: *mut c_void,
    index: i32,
    sample_offset: *mut i32,
    value: *mut ParamValue,
) -> TResult {
    if sample_offset.is_null() || value.is_null() || index < 0 {
        return K_INVALID_ARGUMENT;
    }
    let q = unsafe { &*(this as *const HostParamValueQueue) };
    let idx = index as usize;
    if idx >= q.len {
        return K_INVALID_ARGUMENT;
    }
    let (off, val) = q.points[idx];
    unsafe {
        *sample_offset = off;
        *value = val;
    }
    K_RESULT_OK
}

unsafe extern "system" fn pvq_add_point(
    this: *mut c_void,
    sample_offset: i32,
    value: ParamValue,
    index: *mut i32,
) -> TResult {
    let q = unsafe { &mut *(this as *mut HostParamValueQueue) };
    match q.push_point(sample_offset, value) {
        Some(idx) => {
            if !index.is_null() {
                unsafe { *index = idx };
            }
            K_RESULT_OK
        }
        None => K_RESULT_FALSE,
    }
}

#[repr(C)]
struct HostParamChanges {
    vtbl: *const IParameterChangesVtbl,
    queues: [HostParamValueQueue; MAX_PARAM_QUEUES],
    len: usize,
}

static PARAM_CHANGES_VTBL: IParameterChangesVtbl = IParameterChangesVtbl {
    base: FUnknownVtbl {
        query_interface: pc_qi,
        add_ref: noop_add_ref,
        release: noop_release,
    },
    get_parameter_count: pc_get_parameter_count,
    get_parameter_data: pc_get_parameter_data,
    add_parameter_data: pc_add_parameter_data,
};

impl HostParamChanges {
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            vtbl: &PARAM_CHANGES_VTBL,
            queues: std::array::from_fn(|_| HostParamValueQueue::empty()),
            len: 0,
        })
    }

    fn clear(&mut self) {
        self.len = 0;
    }

    fn add_point(&mut self, param_id: ParamId, sample_offset: i32, value: ParamValue) {
        for q in &mut self.queues[..self.len] {
            if q.param_id == param_id {
                let _ = q.push_point(sample_offset, value);
                return;
            }
        }
        if self.len < MAX_PARAM_QUEUES {
            let q = &mut self.queues[self.len];
            q.reset(param_id);
            let _ = q.push_point(sample_offset, value);
            self.len += 1;
        }
    }
}

unsafe extern "system" fn pc_qi(
    this: *mut c_void,
    iid: *const Tuid,
    obj: *mut *mut c_void,
) -> TResult {
    if iid.is_null() || obj.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let id = unsafe { *iid };
    if id == IID_FUNKNOWN || id == IID_IPARAMETER_CHANGES {
        unsafe { *obj = this };
        K_RESULT_OK
    } else {
        unsafe { *obj = ptr::null_mut() };
        K_NO_INTERFACE
    }
}

unsafe extern "system" fn pc_get_parameter_count(this: *mut c_void) -> i32 {
    unsafe { (*(this as *const HostParamChanges)).len as i32 }
}

unsafe extern "system" fn pc_get_parameter_data(this: *mut c_void, index: i32) -> *mut c_void {
    if index < 0 {
        return ptr::null_mut();
    }
    let pc = unsafe { &mut *(this as *mut HostParamChanges) };
    let idx = index as usize;
    if idx >= pc.len {
        return ptr::null_mut();
    }
    &mut pc.queues[idx] as *mut HostParamValueQueue as *mut c_void
}

unsafe extern "system" fn pc_add_parameter_data(
    this: *mut c_void,
    id: *const ParamId,
    index: *mut i32,
) -> *mut c_void {
    if id.is_null() {
        return ptr::null_mut();
    }
    let param_id = unsafe { *id };
    let pc = unsafe { &mut *(this as *mut HostParamChanges) };
    for i in 0..pc.len {
        if pc.queues[i].param_id == param_id {
            if !index.is_null() {
                unsafe { *index = i as i32 };
            }
            return &mut pc.queues[i] as *mut HostParamValueQueue as *mut c_void;
        }
    }
    if pc.len >= MAX_PARAM_QUEUES {
        return ptr::null_mut();
    }
    let idx = pc.len;
    pc.queues[idx].reset(param_id);
    pc.len += 1;
    if !index.is_null() {
        unsafe { *index = idx as i32 };
    }
    &mut pc.queues[idx] as *mut HostParamValueQueue as *mut c_void
}

#[repr(C)]
struct HostEventList {
    vtbl: *const IEventListVtbl,
    events: [Event; MAX_VST3_EVENTS],
    len: usize,
}

static EVENT_LIST_VTBL: IEventListVtbl = IEventListVtbl {
    base: FUnknownVtbl {
        query_interface: evlist_qi,
        add_ref: noop_add_ref,
        release: noop_release,
    },
    get_event_count: evlist_get_count,
    get_event: evlist_get_event,
    add_event: evlist_add_event,
};

impl HostEventList {
    fn new_boxed() -> Box<Self> {
        let zero_event: Event = unsafe { std::mem::zeroed() };
        Box::new(Self {
            vtbl: &EVENT_LIST_VTBL,
            events: [zero_event; MAX_VST3_EVENTS],
            len: 0,
        })
    }

    fn clear(&mut self) {
        self.len = 0;
    }

    fn push(&mut self, event: Event) -> bool {
        if self.len >= MAX_VST3_EVENTS {
            return false;
        }
        self.events[self.len] = event;
        self.len += 1;
        true
    }
}

unsafe extern "system" fn evlist_qi(
    this: *mut c_void,
    iid: *const Tuid,
    obj: *mut *mut c_void,
) -> TResult {
    if iid.is_null() || obj.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let id = unsafe { *iid };
    if id == IID_FUNKNOWN || id == IID_IEVENT_LIST {
        unsafe { *obj = this };
        K_RESULT_OK
    } else {
        unsafe { *obj = ptr::null_mut() };
        K_NO_INTERFACE
    }
}

unsafe extern "system" fn evlist_get_count(this: *mut c_void) -> i32 {
    unsafe { (*(this as *const HostEventList)).len as i32 }
}

unsafe extern "system" fn evlist_get_event(
    this: *mut c_void,
    index: i32,
    e: *mut Event,
) -> TResult {
    if e.is_null() || index < 0 {
        return K_INVALID_ARGUMENT;
    }
    let list = unsafe { &*(this as *const HostEventList) };
    let idx = index as usize;
    if idx >= list.len {
        return K_INVALID_ARGUMENT;
    }
    unsafe { *e = list.events[idx] };
    K_RESULT_OK
}

unsafe extern "system" fn evlist_add_event(this: *mut c_void, e: *mut Event) -> TResult {
    if e.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let list = unsafe { &mut *(this as *mut HostEventList) };
    if list.push(unsafe { *e }) {
        K_RESULT_OK
    } else {
        K_RESULT_FALSE
    }
}

// Shared VST3 instance and audio-thread scratch.

/// Shared VST3 plug-in instance state in an `Arc`.
///
/// This struct stores the dynamic library last so drop terminates and releases COM interfaces
/// before module exit runs and the shared object unloads.
pub(crate) struct Vst3Shared {
    factory: *mut c_void,
    component: *mut c_void,
    processor: *mut c_void,
    controller: *mut c_void,
    controller_is_separate: bool,
    _host_app: Box<HostApplication>,
    handler: Box<ComponentHandler>,
    midi_cc_params: Box<[[Option<ParamId>; VST3_MIDI_CTRL_COUNT]; 16]>,
    active: AtomicBool,
    processing: AtomicBool,
    sample_rate_bits: AtomicU64,
    module_initialized: bool,
    pub descriptor: PluginDescriptor,
    pub audio_inputs: Vec<AudioPortInfo>,
    pub audio_outputs: Vec<AudioPortInfo>,
    pub note_inputs: Vec<NotePortInfo>,
    pub note_outputs: Vec<NotePortInfo>,
    pub parameters: Vec<ParamInfo>,
    library: Option<Arc<Library>>,
}

// SAFETY: VST3 specifies `IEditController` and `IComponent` state methods as main-thread
// safe while `IAudioProcessor::process` runs on the audio thread. Callers serialize
// activation, deactivation, and destruction when `process` does not run.
unsafe impl Send for Vst3Shared {}
unsafe impl Sync for Vst3Shared {}

impl Drop for Vst3Shared {
    fn drop(&mut self) {
        unsafe {
            if self.processing.swap(false, Ordering::AcqRel) {
                let proc_vtbl = *(self.processor as *const *const IAudioProcessorVtbl);
                ((*proc_vtbl).set_processing)(self.processor, 0);
            }
            if self.active.swap(false, Ordering::AcqRel) {
                let comp_vtbl = *(self.component as *const *const IComponentVtbl);
                ((*comp_vtbl).set_active)(self.component, 0);
            }
            if !self.controller.is_null() {
                let ctrl_vtbl = *(self.controller as *const *const IEditControllerVtbl);
                let _ = ((*ctrl_vtbl).set_component_handler)(self.controller, ptr::null_mut());
                if self.controller_is_separate {
                    let _ = ((*ctrl_vtbl).base.terminate)(self.controller);
                }
                com_release(self.controller);
            }
            com_release(self.processor);
            if !self.component.is_null() {
                let comp_vtbl = *(self.component as *const *const IComponentVtbl);
                let _ = ((*comp_vtbl).base.terminate)(self.component);
                com_release(self.component);
            }
            com_release(self.factory);
            if self.module_initialized
                && let Some(library) = &self.library
            {
                call_module_exit(library);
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

/// Pre-allocated audio-thread scratch buffers for lock-free, allocation-free multi-bus VST3 `process`.
pub(crate) struct Vst3AudioScratch {
    in_buses: Vec<BusScratch>,
    out_buses: Vec<BusScratch>,
    in_bus_bufs: Vec<AudioBusBuffers>,
    out_bus_bufs: Vec<AudioBusBuffers>,
    in_params: Box<HostParamChanges>,
    out_params: Box<HostParamChanges>,
    in_events: Box<HostEventList>,
    out_events: Box<HostEventList>,
    max_frames: usize,
}

// SAFETY: `process_buses` refreshes `ptrs` and `channel_buffers_32` from owned `Vec<Vec<f32>>`
// storage on each call. Those pointers never escape that call.
unsafe impl Send for Vst3AudioScratch {}

impl Vst3AudioScratch {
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
        let in_bus_bufs = in_buses
            .iter()
            .map(|b| AudioBusBuffers {
                num_channels: b.channels.len() as i32,
                silence_flags: 0,
                channel_buffers_32: ptr::null_mut(),
            })
            .collect();
        let out_bus_bufs = out_buses
            .iter()
            .map(|b| AudioBusBuffers {
                num_channels: b.channels.len() as i32,
                silence_flags: 0,
                channel_buffers_32: ptr::null_mut(),
            })
            .collect();
        Self {
            in_buses,
            out_buses,
            in_bus_bufs,
            out_bus_bufs,
            in_params: HostParamChanges::new_boxed(),
            out_params: HostParamChanges::new_boxed(),
            in_events: HostEventList::new_boxed(),
            out_events: HostEventList::new_boxed(),
            max_frames: frames,
        }
    }
}

impl Vst3Shared {
    pub(crate) fn load(resolved: &ResolvedBundle) -> Result<Arc<Self>, HostError> {
        let lib =
            unsafe { Library::new(&resolved.binary_path) }.map_err(|e| HostError::LibraryLoad {
                path: resolved.binary_path.clone(),
                reason: e.to_string(),
            })?;
        let library = Arc::new(lib);
        let module_initialized = unsafe { call_module_entry(&library) };

        let get_factory: unsafe extern "system" fn() -> *mut c_void = unsafe {
            let sym: libloading::Symbol<'_, unsafe extern "system" fn() -> *mut c_void> =
                library.get(b"GetPluginFactory\0").map_err(|_| {
                    if module_initialized {
                        call_module_exit(&library);
                    }
                    HostError::MissingSymbol {
                        path: resolved.binary_path.clone(),
                        symbol: "GetPluginFactory",
                    }
                })?;
            *sym
        };

        let factory = unsafe { get_factory() };
        if factory.is_null() {
            if module_initialized {
                unsafe { call_module_exit(&library) };
            }
            return Err(HostError::InitFailed(
                "GetPluginFactory() returned null".into(),
            ));
        }

        let factory_vtbl = unsafe { *(factory as *const *const IPluginFactoryVtbl) };
        let mut factory_info: PFactoryInfo = unsafe { std::mem::zeroed() };
        let _ = unsafe { ((*factory_vtbl).get_factory_info)(factory, &mut factory_info) };
        let factory_vendor = cstr_buf(&factory_info.vendor);
        let factory_url = cstr_buf(&factory_info.url);

        let factory2 = unsafe { com_query_interface(factory, &IID_IPLUGIN_FACTORY2) };
        let count = unsafe { ((*factory_vtbl).count_classes)(factory) };

        let mut chosen_cid: Option<Tuid> = None;
        let mut class_name = String::new();
        let mut class_vendor = String::new();
        let mut class_version = String::new();
        let mut features = Vec::new();

        for idx in 0..count {
            if let Some(f2) = factory2 {
                let f2_vtbl = unsafe { *(f2 as *const *const IPluginFactory2Vtbl) };
                let mut info2: PClassInfo2 = unsafe { std::mem::zeroed() };
                if unsafe { ((*f2_vtbl).get_class_info2)(f2, idx, &mut info2) } == K_RESULT_OK {
                    let category = cstr_buf(&info2.category);
                    if category == "Audio Module Class" {
                        chosen_cid = Some(info2.cid);
                        class_name = cstr_buf(&info2.name);
                        class_vendor = cstr_buf(&info2.vendor);
                        class_version = cstr_buf(&info2.version);
                        let sub = cstr_buf(&info2.sub_categories);
                        features = sub
                            .split('|')
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect();
                        break;
                    }
                }
            } else {
                let mut info: PClassInfo = unsafe { std::mem::zeroed() };
                if unsafe { ((*factory_vtbl).get_class_info)(factory, idx, &mut info) }
                    == K_RESULT_OK
                {
                    let category = cstr_buf(&info.category);
                    if category == "Audio Module Class" {
                        chosen_cid = Some(info.cid);
                        class_name = cstr_buf(&info.name);
                        break;
                    }
                }
            }
        }
        if let Some(f2) = factory2 {
            unsafe { com_release(f2) };
        }

        let Some(cid) = chosen_cid else {
            unsafe {
                com_release(factory);
                if module_initialized {
                    call_module_exit(&library);
                }
            }
            return Err(HostError::NoPluginsFound(resolved.bundle_path.clone()));
        };

        let mut component = ptr::null_mut();
        let create_res = unsafe {
            ((*factory_vtbl).create_instance)(
                factory,
                &cid as *const Tuid,
                &IID_ICOMPONENT as *const Tuid,
                &mut component,
            )
        };
        if create_res != K_RESULT_OK || component.is_null() {
            unsafe {
                com_release(factory);
                if module_initialized {
                    call_module_exit(&library);
                }
            }
            return Err(HostError::InitFailed(
                "IPluginFactory::createInstance(IComponent) failed".into(),
            ));
        }

        let host_app = Box::new(HostApplication {
            vtbl: &HOST_APP_VTBL,
        });
        let host_app_ptr = &*host_app as *const HostApplication as *mut c_void;

        let comp_vtbl = unsafe { *(component as *const *const IComponentVtbl) };
        if unsafe { ((*comp_vtbl).base.initialize)(component, host_app_ptr) } != K_RESULT_OK {
            unsafe {
                com_release(component);
                com_release(factory);
                if module_initialized {
                    call_module_exit(&library);
                }
            }
            return Err(HostError::InitFailed(
                "IComponent::initialize() failed".into(),
            ));
        }

        let Some(processor) = (unsafe { com_query_interface(component, &IID_IAUDIO_PROCESSOR) })
        else {
            unsafe {
                let _ = ((*comp_vtbl).base.terminate)(component);
                com_release(component);
                com_release(factory);
                if module_initialized {
                    call_module_exit(&library);
                }
            }
            return Err(HostError::InitFailed(
                "VST3 component does not implement IAudioProcessor".into(),
            ));
        };

        let (controller, controller_is_separate) =
            if let Some(ctrl) = unsafe { com_query_interface(component, &IID_IEDIT_CONTROLLER) } {
                (ctrl, false)
            } else {
                let mut ctrl_cid: Tuid = [0u8; 16];
                if unsafe { ((*comp_vtbl).get_controller_class_id)(component, &mut ctrl_cid) }
                    == K_RESULT_OK
                {
                    let mut ctrl = ptr::null_mut();
                    let res = unsafe {
                        ((*factory_vtbl).create_instance)(
                            factory,
                            &ctrl_cid as *const Tuid,
                            &IID_IEDIT_CONTROLLER as *const Tuid,
                            &mut ctrl,
                        )
                    };
                    if res == K_RESULT_OK && !ctrl.is_null() {
                        let ctrl_vtbl = unsafe { *(ctrl as *const *const IEditControllerVtbl) };
                        let _ = unsafe { ((*ctrl_vtbl).base.initialize)(ctrl, host_app_ptr) };
                        (ctrl, true)
                    } else {
                        (ptr::null_mut(), false)
                    }
                } else {
                    (ptr::null_mut(), false)
                }
            };

        let handler = Box::new(ComponentHandler {
            vtbl: &COMPONENT_HANDLER_VTBL,
            restart_flags: AtomicI32::new(0),
            pending_events: Mutex::new(Vec::new()),
        });
        if !controller.is_null() {
            let ctrl_vtbl = unsafe { *(controller as *const *const IEditControllerVtbl) };
            let _ = unsafe {
                ((*ctrl_vtbl).set_component_handler)(
                    controller,
                    &*handler as *const ComponentHandler as *mut c_void,
                )
            };
        }

        let (midi_cc_params, midi_param_ids) = query_midi_mapping(controller);
        let (audio_inputs, audio_outputs) = query_audio_buses(component);
        let (note_inputs, note_outputs) = query_event_buses(component);
        let parameters = query_parameters(controller, &midi_param_ids);

        let canonical_fuid = canonical_fuid_from_platform(cid);
        let stable_id = format_fuid_hex(&canonical_fuid);
        let vendor = if class_vendor.is_empty() {
            factory_vendor
        } else {
            class_vendor
        };
        let descriptor = PluginDescriptor {
            format: PluginFormat::Vst3,
            id: PluginId::Vst3(canonical_fuid),
            stable_id,
            name: class_name.clone(),
            vendor,
            version: class_version,
            description: class_name,
            url: factory_url,
            features,
            bundle_path: resolved.bundle_path.clone(),
            binary_path: resolved.binary_path.clone(),
        };

        Ok(Arc::new(Self {
            factory,
            component,
            processor,
            controller,
            controller_is_separate,
            _host_app: host_app,
            handler,
            midi_cc_params,
            active: AtomicBool::new(false),
            processing: AtomicBool::new(false),
            sample_rate_bits: AtomicU64::new(48_000.0f64.to_bits()),
            module_initialized,
            descriptor,
            audio_inputs,
            audio_outputs,
            note_inputs,
            note_outputs,
            parameters,
            library: Some(library),
        }))
    }

    pub(crate) fn activate(
        &self,
        sample_rate: f64,
        max_block_size: usize,
    ) -> Result<(), HostError> {
        self.deactivate();
        let proc_vtbl = unsafe { *(self.processor as *const *const IAudioProcessorVtbl) };
        let comp_vtbl = unsafe { *(self.component as *const *const IComponentVtbl) };

        let mut in_arrs: Vec<SpeakerArrangement> = self
            .audio_inputs
            .iter()
            .map(|b| speaker_arrangement_for_channels(b.channel_count))
            .collect();
        let mut out_arrs: Vec<SpeakerArrangement> = self
            .audio_outputs
            .iter()
            .map(|b| speaker_arrangement_for_channels(b.channel_count))
            .collect();
        let mut dummy_in: SpeakerArrangement = 0;
        let mut dummy_out: SpeakerArrangement = 0;
        let _ = unsafe {
            ((*proc_vtbl).set_bus_arrangements)(
                self.processor,
                if in_arrs.is_empty() {
                    &mut dummy_in
                } else {
                    in_arrs.as_mut_ptr()
                },
                in_arrs.len() as i32,
                if out_arrs.is_empty() {
                    &mut dummy_out
                } else {
                    out_arrs.as_mut_ptr()
                },
                out_arrs.len() as i32,
            )
        };

        let mut setup = ProcessSetup {
            process_mode: K_REALTIME,
            symbolic_sample_size: K_SAMPLE_32,
            max_samples_per_block: max_block_size.max(1) as i32,
            sample_rate,
        };
        if unsafe { ((*proc_vtbl).setup_processing)(self.processor, &mut setup) } != K_RESULT_OK {
            return Err(HostError::ActivationFailed(
                "IAudioProcessor::setupProcessing() failed".into(),
            ));
        }
        self.sample_rate_bits
            .store(sample_rate.to_bits(), Ordering::Release);

        for bus in &self.audio_inputs {
            let _ = unsafe {
                ((*comp_vtbl).activate_bus)(self.component, K_AUDIO, K_INPUT, bus.index as i32, 1)
            };
        }
        for bus in &self.audio_outputs {
            let _ = unsafe {
                ((*comp_vtbl).activate_bus)(self.component, K_AUDIO, K_OUTPUT, bus.index as i32, 1)
            };
        }
        for bus in &self.note_inputs {
            let _ = unsafe {
                ((*comp_vtbl).activate_bus)(self.component, K_EVENT, K_INPUT, bus.index as i32, 1)
            };
        }
        for bus in &self.note_outputs {
            let _ = unsafe {
                ((*comp_vtbl).activate_bus)(self.component, K_EVENT, K_OUTPUT, bus.index as i32, 1)
            };
        }

        if unsafe { ((*comp_vtbl).set_active)(self.component, 1) } != K_RESULT_OK {
            return Err(HostError::ActivationFailed(
                "IComponent::setActive(true) failed".into(),
            ));
        }
        self.active.store(true, Ordering::Release);

        let proc_res = unsafe { ((*proc_vtbl).set_processing)(self.processor, 1) };
        if proc_res != K_RESULT_OK && proc_res != K_NOT_IMPLEMENTED {
            unsafe { ((*comp_vtbl).set_active)(self.component, 0) };
            self.active.store(false, Ordering::Release);
            return Err(HostError::ActivationFailed(
                "IAudioProcessor::setProcessing(true) failed".into(),
            ));
        }
        self.processing.store(true, Ordering::Release);
        Ok(())
    }

    pub(crate) fn deactivate(&self) {
        if self.processing.swap(false, Ordering::AcqRel) {
            let proc_vtbl = unsafe { *(self.processor as *const *const IAudioProcessorVtbl) };
            unsafe { ((*proc_vtbl).set_processing)(self.processor, 0) };
        }
        if self.active.swap(false, Ordering::AcqRel) {
            let comp_vtbl = unsafe { *(self.component as *const *const IComponentVtbl) };
            unsafe { ((*comp_vtbl).set_active)(self.component, 0) };
        }
    }

    pub(crate) fn reset(&self) {
        if self.processing.load(Ordering::Acquire) {
            let proc_vtbl = unsafe { *(self.processor as *const *const IAudioProcessorVtbl) };
            unsafe {
                let _ = ((*proc_vtbl).set_processing)(self.processor, 0);
                let _ = ((*proc_vtbl).set_processing)(self.processor, 1);
            }
        }
    }

    pub(crate) fn get_param(&self, param_id: u32) -> Result<f64, HostError> {
        if self.controller.is_null() {
            return Err(HostError::InvalidParameter(
                "VST3 plug-in has no IEditController".into(),
            ));
        }
        let ctrl_vtbl = unsafe { *(self.controller as *const *const IEditControllerVtbl) };
        Ok(unsafe { ((*ctrl_vtbl).get_param_normalized)(self.controller, param_id) })
    }

    pub(crate) fn set_param(&self, param_id: u32, value: f64) -> Result<(), HostError> {
        if self.controller.is_null() {
            return Err(HostError::InvalidParameter(
                "VST3 plug-in has no IEditController".into(),
            ));
        }
        let ctrl_vtbl = unsafe { *(self.controller as *const *const IEditControllerVtbl) };
        let res = unsafe { ((*ctrl_vtbl).set_param_normalized)(self.controller, param_id, value) };
        if res == K_RESULT_OK {
            Ok(())
        } else {
            Err(HostError::InvalidParameter(format!(
                "VST3 setParamNormalized failed for parameter {param_id}"
            )))
        }
    }

    pub(crate) fn value_to_text(&self, param_id: u32, value: f64) -> Result<String, HostError> {
        if self.controller.is_null() {
            return Err(HostError::InvalidParameter(
                "VST3 plug-in has no IEditController".into(),
            ));
        }
        let ctrl_vtbl = unsafe { *(self.controller as *const *const IEditControllerVtbl) };
        let mut buf: [TChar; 128] = [0; 128];
        let res = unsafe {
            ((*ctrl_vtbl).get_param_string_by_value)(
                self.controller,
                param_id,
                value,
                buf.as_mut_ptr(),
            )
        };
        if res == K_RESULT_OK {
            Ok(read_utf16(&buf))
        } else {
            Err(HostError::InvalidParameter(format!(
                "VST3 getParamStringByValue failed for parameter {param_id}"
            )))
        }
    }

    pub(crate) fn text_to_value(&self, param_id: u32, text: &str) -> Result<f64, HostError> {
        if self.controller.is_null() {
            return Err(HostError::InvalidParameter(
                "VST3 plug-in has no IEditController".into(),
            ));
        }
        let ctrl_vtbl = unsafe { *(self.controller as *const *const IEditControllerVtbl) };
        let mut buf: [TChar; 128] = [0; 128];
        write_utf16(&mut buf, text);
        let mut value = 0.0;
        let res = unsafe {
            ((*ctrl_vtbl).get_param_value_by_string)(
                self.controller,
                param_id,
                buf.as_ptr(),
                &mut value,
            )
        };
        if res == K_RESULT_OK {
            Ok(value)
        } else {
            Err(HostError::InvalidParameter(format!(
                "VST3 getParamValueByString failed for `{text}` on parameter {param_id}"
            )))
        }
    }

    pub(crate) fn latency_samples(&self) -> u32 {
        let proc_vtbl = unsafe { *(self.processor as *const *const IAudioProcessorVtbl) };
        unsafe { ((*proc_vtbl).get_latency_samples)(self.processor) }
    }

    pub(crate) fn tail_samples(&self) -> u32 {
        let proc_vtbl = unsafe { *(self.processor as *const *const IAudioProcessorVtbl) };
        unsafe { ((*proc_vtbl).get_tail_samples)(self.processor) }
    }

    pub(crate) fn save_state(&self) -> Result<Vec<u8>, HostError> {
        let comp_vtbl = unsafe { *(self.component as *const *const IComponentVtbl) };
        let mut stream = MemoryBStream::new_empty();
        let res = unsafe {
            ((*comp_vtbl).get_state)(
                self.component,
                &mut stream as *mut MemoryBStream as *mut c_void,
            )
        };
        if res == K_RESULT_OK {
            Ok(stream.data)
        } else {
            Err(HostError::StateFailed(
                "VST3 IComponent::getState() failed".into(),
            ))
        }
    }

    pub(crate) fn load_state(&self, data: &[u8]) -> Result<(), HostError> {
        let comp_vtbl = unsafe { *(self.component as *const *const IComponentVtbl) };
        let mut stream = MemoryBStream::from_bytes(data);
        let res = unsafe {
            ((*comp_vtbl).set_state)(
                self.component,
                &mut stream as *mut MemoryBStream as *mut c_void,
            )
        };
        if res != K_RESULT_OK {
            return Err(HostError::StateFailed(
                "VST3 IComponent::setState() failed".into(),
            ));
        }
        if !self.controller.is_null() {
            stream.pos = 0;
            let ctrl_vtbl = unsafe { *(self.controller as *const *const IEditControllerVtbl) };
            let _ = unsafe {
                ((*ctrl_vtbl).set_component_state)(
                    self.controller,
                    &mut stream as *mut MemoryBStream as *mut c_void,
                )
            };
        }
        Ok(())
    }

    pub(crate) fn poll_main_thread(&self) -> Vec<PluginOutEvent> {
        self.handler.restart_flags.swap(0, Ordering::AcqRel);
        if let Ok(mut q) = self.handler.pending_events.lock() {
            std::mem::take(&mut *q)
        } else {
            Vec::new()
        }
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
            .expect("VST3 plug-in instance has a loaded library")
    }

    pub(crate) fn library_arc(&self) -> Arc<Library> {
        self.library
            .as_ref()
            .expect("VST3 plug-in instance has a loaded library")
            .clone()
    }

    pub(crate) fn has_editor(&self) -> bool {
        if self.controller.is_null() {
            return false;
        }
        let ctrl_vtbl = unsafe { *(self.controller as *const *const IEditControllerVtbl) };
        let view = unsafe { ((*ctrl_vtbl).create_view)(self.controller, c"editor".as_ptr()) };
        if view.is_null() {
            false
        } else {
            unsafe { com_release(view) };
            true
        }
    }

    pub(crate) fn supports_editor_api(&self, api: WindowApi) -> bool {
        let Some(platform) = api.vst3_platform_cstr() else {
            return false;
        };
        if self.controller.is_null() {
            return false;
        }
        let ctrl_vtbl = unsafe { *(self.controller as *const *const IEditControllerVtbl) };
        let view = unsafe { ((*ctrl_vtbl).create_view)(self.controller, c"editor".as_ptr()) };
        if view.is_null() {
            return false;
        }
        let view_vtbl = unsafe { *(view as *const *const IPlugViewVtbl) };
        let supported =
            unsafe { ((*view_vtbl).is_platform_type_supported)(view, platform.as_ptr()) }
                == K_RESULT_OK;
        unsafe { com_release(view) };
        supported
    }

    pub(crate) fn open_editor(
        self: &Arc<Self>,
        api: WindowApi,
    ) -> Result<Vst3EditorHandle, HostError> {
        let platform = api.vst3_platform_cstr().ok_or_else(|| {
            HostError::InitFailed(format!("VST3 IPlugView does not support {api:?}"))
        })?;
        if self.controller.is_null() {
            return Err(HostError::InitFailed(
                "VST3 plug-in has no IEditController".into(),
            ));
        }
        let ctrl_vtbl = unsafe { *(self.controller as *const *const IEditControllerVtbl) };
        let raw_view = unsafe { ((*ctrl_vtbl).create_view)(self.controller, c"editor".as_ptr()) };
        if raw_view.is_null() {
            return Err(HostError::InitFailed(
                "VST3 IEditController::createView(\"editor\") returned null".into(),
            ));
        }
        // `createView` returns an `IPlugView*` with a refcount of 1; also verify platform support.
        let view = if let Some(qi_view) = unsafe { com_query_interface(raw_view, &IID_IPLUG_VIEW) }
        {
            unsafe { com_release(raw_view) };
            qi_view
        } else {
            raw_view
        };

        let view_vtbl = unsafe { *(view as *const *const IPlugViewVtbl) };
        if unsafe { ((*view_vtbl).is_platform_type_supported)(view, platform.as_ptr()) }
            != K_RESULT_OK
        {
            unsafe { com_release(view) };
            return Err(HostError::InitFailed(format!(
                "VST3 IPlugView does not support {api:?}"
            )));
        }

        let scale_support =
            unsafe { com_query_interface(view, &IID_IPLUG_VIEW_CONTENT_SCALE_SUPPORT) };

        let frame = Box::new(HostPlugFrame {
            vtbl: &HOST_PLUG_FRAME_VTBL,
            resize_request: Mutex::new(None),
            resize_callback: Mutex::new(None),
        });
        let frame_ptr = &*frame as *const HostPlugFrame as *mut c_void;
        let _ = unsafe { ((*view_vtbl).set_frame)(view, frame_ptr) };

        Ok(Vst3EditorHandle {
            view,
            scale_support,
            frame,
            api,
            attached: false,
            _shared: self.clone(),
        })
    }

    /// Processes one single-bus audio block with optional host transport and zero allocations.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_block_with_transport(
        &self,
        scratch: &mut Vst3AudioScratch,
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

    /// Processes all discovered input and output audio buses with optional host transport and zero allocations.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_buses(
        &self,
        scratch: &mut Vst3AudioScratch,
        inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        if !self.processing.load(Ordering::Acquire) {
            return Err(HostError::ProcessFailed(
                "VST3 plug-in is not activated for processing".into(),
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
            scratch.in_bus_bufs[bus_idx] = AudioBusBuffers {
                num_channels: ch_count as i32,
                silence_flags: 0,
                channel_buffers_32: if ch_count == 0 {
                    ptr::null_mut()
                } else {
                    bus.ptrs.as_mut_ptr()
                },
            };
        }

        for (bus_idx, bus) in scratch.out_buses.iter_mut().enumerate() {
            for (ch, buf) in bus.channels.iter_mut().enumerate() {
                buf[..n].fill(0.0);
                bus.ptrs[ch] = buf.as_mut_ptr();
            }
            let ch_count = bus.channels.len();
            scratch.out_bus_bufs[bus_idx] = AudioBusBuffers {
                num_channels: ch_count as i32,
                silence_flags: 0,
                channel_buffers_32: if ch_count == 0 {
                    ptr::null_mut()
                } else {
                    bus.ptrs.as_mut_ptr()
                },
            };
        }

        scratch.in_params.clear();
        scratch.out_params.clear();
        scratch.in_events.clear();
        scratch.out_events.clear();

        let ppq = transport.map_or(0.0, |t| t.beat_position);
        for ev in in_events {
            let sample_offset = ev.sample_offset().min(n.saturating_sub(1) as u32) as i32;
            match *ev {
                HostEvent::ParamGesture {
                    kind,
                    param_id,
                    value,
                    ..
                } => {
                    if matches!(kind, ParamGestureKind::Change) {
                        scratch.in_params.add_point(param_id, sample_offset, value);
                    }
                }
                HostEvent::ParamValue {
                    param_id, value, ..
                } => {
                    scratch.in_params.add_point(param_id, sample_offset, value);
                }
                HostEvent::NoteOn {
                    channel,
                    key,
                    velocity,
                    ..
                } => {
                    let _ = scratch.in_events.push(Event {
                        bus_index: 0,
                        sample_offset,
                        ppq_position: ppq,
                        flags: 1, // kIsLive
                        event_type: K_NOTE_ON_EVENT,
                        payload: EventPayload {
                            note_on: NoteOnEvent {
                                channel: i16::from(channel & 0x0f),
                                pitch: i16::from(key & 0x7f),
                                tuning: 0.0,
                                velocity: velocity.clamp(0.0, 1.0),
                                length: 0,
                                note_id: -1,
                            },
                        },
                    });
                }
                HostEvent::NoteOff {
                    channel,
                    key,
                    velocity,
                    ..
                } => {
                    let _ = scratch.in_events.push(Event {
                        bus_index: 0,
                        sample_offset,
                        ppq_position: ppq,
                        flags: 1,
                        event_type: K_NOTE_OFF_EVENT,
                        payload: EventPayload {
                            note_off: NoteOffEvent {
                                channel: i16::from(channel & 0x0f),
                                pitch: i16::from(key & 0x7f),
                                velocity: velocity.clamp(0.0, 1.0),
                                note_id: -1,
                                tuning: 0.0,
                            },
                        },
                    });
                }
                HostEvent::MidiCc {
                    channel, cc, value, ..
                } => {
                    let ch = (channel & 0x0f) as usize;
                    let ctrl = (cc & 0x7f) as usize;
                    if let Some(param_id) = self.midi_cc_params[ch][ctrl] {
                        scratch.in_params.add_point(
                            param_id,
                            sample_offset,
                            f64::from(value.clamp(0.0, 1.0)),
                        );
                    }
                }
                HostEvent::MidiRaw { data, .. } => {
                    let status = data[0] & 0xf0;
                    let ch = data[0] & 0x0f;
                    match status {
                        0x90 if data[2] > 0 => {
                            let _ = scratch.in_events.push(Event {
                                bus_index: 0,
                                sample_offset,
                                ppq_position: ppq,
                                flags: 1,
                                event_type: K_NOTE_ON_EVENT,
                                payload: EventPayload {
                                    note_on: NoteOnEvent {
                                        channel: i16::from(ch),
                                        pitch: i16::from(data[1] & 0x7f),
                                        tuning: 0.0,
                                        velocity: f32::from(data[2] & 0x7f) / 127.0,
                                        length: 0,
                                        note_id: -1,
                                    },
                                },
                            });
                        }
                        0x80 | 0x90 => {
                            let _ = scratch.in_events.push(Event {
                                bus_index: 0,
                                sample_offset,
                                ppq_position: ppq,
                                flags: 1,
                                event_type: K_NOTE_OFF_EVENT,
                                payload: EventPayload {
                                    note_off: NoteOffEvent {
                                        channel: i16::from(ch),
                                        pitch: i16::from(data[1] & 0x7f),
                                        velocity: f32::from(data[2] & 0x7f) / 127.0,
                                        note_id: -1,
                                        tuning: 0.0,
                                    },
                                },
                            });
                        }
                        0xB0 => {
                            let ctrl = (data[1] & 0x7f) as usize;
                            if let Some(param_id) = self.midi_cc_params[ch as usize][ctrl] {
                                scratch.in_params.add_point(
                                    param_id,
                                    sample_offset,
                                    f64::from(data[2] & 0x7f) / 127.0,
                                );
                            }
                        }
                        0xD0 => {
                            if let Some(param_id) =
                                self.midi_cc_params[ch as usize][K_CTRL_AFTERTOUCH as usize]
                            {
                                scratch.in_params.add_point(
                                    param_id,
                                    sample_offset,
                                    f64::from(data[1] & 0x7f) / 127.0,
                                );
                            }
                        }
                        0xE0 => {
                            if let Some(param_id) =
                                self.midi_cc_params[ch as usize][K_CTRL_PITCH_BEND as usize]
                            {
                                let raw =
                                    u16::from(data[1] & 0x7f) | (u16::from(data[2] & 0x7f) << 7);
                                scratch.in_params.add_point(
                                    param_id,
                                    sample_offset,
                                    f64::from(raw) / 16383.0,
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let sample_rate = f64::from_bits(self.sample_rate_bits.load(Ordering::Acquire));
        let mut process_ctx = transport.map(|t| build_vst3_process_context(t, sample_rate));
        let process_context = process_ctx
            .as_mut()
            .map_or(ptr::null_mut(), |ctx| ctx as *mut ProcessContext);

        let in_bus_count = scratch.in_bus_bufs.len();
        let out_bus_count = scratch.out_bus_bufs.len();
        let mut data = ProcessData {
            process_mode: K_REALTIME,
            symbolic_sample_size: K_SAMPLE_32,
            num_samples: n as i32,
            num_inputs: in_bus_count as i32,
            num_outputs: out_bus_count as i32,
            inputs: if in_bus_count == 0 {
                ptr::null_mut()
            } else {
                scratch.in_bus_bufs.as_mut_ptr()
            },
            outputs: if out_bus_count == 0 {
                ptr::null_mut()
            } else {
                scratch.out_bus_bufs.as_mut_ptr()
            },
            input_parameter_changes: &mut *scratch.in_params as *mut HostParamChanges
                as *mut c_void,
            output_parameter_changes: &mut *scratch.out_params as *mut HostParamChanges
                as *mut c_void,
            input_events: &mut *scratch.in_events as *mut HostEventList as *mut c_void,
            output_events: &mut *scratch.out_events as *mut HostEventList as *mut c_void,
            process_context,
        };

        let proc_vtbl = unsafe { *(self.processor as *const *const IAudioProcessorVtbl) };
        let res = unsafe { ((*proc_vtbl).process)(self.processor, &mut data) };
        if res != K_RESULT_OK {
            return Err(HostError::ProcessFailed(format!(
                "VST3 IAudioProcessor::process() returned {res}"
            )));
        }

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

        let mut written = 0usize;
        for q in &scratch.out_params.queues[..scratch.out_params.len] {
            for &(_, value) in &q.points[..q.len] {
                if written < out_events.len() {
                    out_events[written] = PluginOutEvent::ParamValue {
                        param_id: q.param_id,
                        value,
                    };
                    written += 1;
                }
            }
        }

        Ok(written)
    }
}

#[repr(C)]
struct HostPlugFrame {
    vtbl: *const IPlugFrameVtbl,
    resize_request: Mutex<Option<EditorSize>>,
    resize_callback: Mutex<Option<ResizeCallback>>,
}

static HOST_PLUG_FRAME_VTBL: IPlugFrameVtbl = IPlugFrameVtbl {
    base: FUnknownVtbl {
        query_interface: plug_frame_qi,
        add_ref: noop_add_ref,
        release: noop_release,
    },
    resize_view: plug_frame_resize_view,
};

unsafe extern "system" fn plug_frame_qi(
    this: *mut c_void,
    iid: *const Tuid,
    obj: *mut *mut c_void,
) -> TResult {
    if iid.is_null() || obj.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let id = unsafe { *iid };
    if id == IID_FUNKNOWN || id == IID_IPLUG_FRAME {
        unsafe { *obj = this };
        K_RESULT_OK
    } else {
        unsafe { *obj = ptr::null_mut() };
        K_NO_INTERFACE
    }
}

unsafe extern "system" fn plug_frame_resize_view(
    this: *mut c_void,
    view: *mut c_void,
    new_size: *mut ViewRect,
) -> TResult {
    if this.is_null() || new_size.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let frame = unsafe { &*(this as *const HostPlugFrame) };
    let rect = unsafe { *new_size };
    let size = EditorSize {
        width: (rect.right - rect.left).max(0) as u32,
        height: (rect.bottom - rect.top).max(0) as u32,
    };
    if let Ok(mut slot) = frame.resize_request.lock() {
        *slot = Some(size);
    }
    let accepted = frame
        .resize_callback
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .is_none_or(|cb| cb(size));
    if !accepted {
        return K_RESULT_FALSE;
    }
    if !view.is_null() {
        let view_vtbl = unsafe { *(view as *const *const IPlugViewVtbl) };
        let _ = unsafe { ((*view_vtbl).on_size)(view, new_size) };
    }
    K_RESULT_OK
}

/// Native VST3 `IPlugView` / `IPlugFrame` editor lifecycle handle.
pub(crate) struct Vst3EditorHandle {
    view: *mut c_void,
    scale_support: Option<*mut c_void>,
    frame: Box<HostPlugFrame>,
    api: WindowApi,
    attached: bool,
    _shared: Arc<Vst3Shared>,
}

impl Drop for Vst3EditorHandle {
    fn drop(&mut self) {
        let view_vtbl = unsafe { *(self.view as *const *const IPlugViewVtbl) };
        if self.attached {
            unsafe {
                let _ = ((*view_vtbl).removed)(self.view);
            }
            self.attached = false;
        }
        unsafe {
            let _ = ((*view_vtbl).set_frame)(self.view, ptr::null_mut());
            if let Some(scale) = self.scale_support.take() {
                com_release(scale);
            }
            com_release(self.view);
        }
    }
}

impl Vst3EditorHandle {
    pub(crate) fn api(&self) -> WindowApi {
        self.api
    }

    pub(crate) fn is_api_supported(&self, api: WindowApi) -> bool {
        let Some(platform) = api.vst3_platform_cstr() else {
            return false;
        };
        let view_vtbl = unsafe { *(self.view as *const *const IPlugViewVtbl) };
        let res =
            unsafe { ((*view_vtbl).is_platform_type_supported)(self.view, platform.as_ptr()) };
        res == K_RESULT_OK
    }

    pub(crate) fn size(&self) -> Result<EditorSize, HostError> {
        let view_vtbl = unsafe { *(self.view as *const *const IPlugViewVtbl) };
        let mut rect = ViewRect::default();
        if unsafe { ((*view_vtbl).get_size)(self.view, &mut rect) } == K_RESULT_OK {
            Ok(EditorSize {
                width: (rect.right - rect.left).max(0) as u32,
                height: (rect.bottom - rect.top).max(0) as u32,
            })
        } else {
            Err(HostError::InitFailed(
                "VST3 IPlugView::getSize() failed".into(),
            ))
        }
    }

    pub(crate) fn can_resize(&self) -> bool {
        let view_vtbl = unsafe { *(self.view as *const *const IPlugViewVtbl) };
        unsafe { ((*view_vtbl).can_resize)(self.view) == K_RESULT_OK }
    }

    pub(crate) fn adjust_size(&self, width: u32, height: u32) -> Result<EditorSize, HostError> {
        let view_vtbl = unsafe { *(self.view as *const *const IPlugViewVtbl) };
        let mut rect = ViewRect {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        let res = unsafe { ((*view_vtbl).check_size_constraint)(self.view, &mut rect) };
        if res == K_RESULT_OK || res == K_NOT_IMPLEMENTED {
            Ok(EditorSize {
                width: (rect.right - rect.left).max(0) as u32,
                height: (rect.bottom - rect.top).max(0) as u32,
            })
        } else {
            Err(HostError::InitFailed(
                "VST3 IPlugView::checkSizeConstraint() failed".into(),
            ))
        }
    }

    pub(crate) fn set_size(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        let view_vtbl = unsafe { *(self.view as *const *const IPlugViewVtbl) };
        let mut rect = ViewRect {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        let res = unsafe { ((*view_vtbl).on_size)(self.view, &mut rect) };
        if res == K_RESULT_OK {
            Ok(())
        } else {
            Err(HostError::InitFailed(
                "VST3 IPlugView::onSize() failed".into(),
            ))
        }
    }

    pub(crate) fn set_scale(&mut self, scale: f64) -> Result<bool, HostError> {
        let Some(scale_obj) = self.scale_support else {
            return Ok(false);
        };
        let vtbl = unsafe { *(scale_obj as *const *const IPlugViewContentScaleSupportVtbl) };
        let res = unsafe { ((*vtbl).set_scale_factor)(scale_obj, scale as f32) };
        Ok(res == K_RESULT_OK)
    }

    pub(crate) fn attach(&mut self, parent: ParentWindow) -> Result<(), HostError> {
        let platform = parent.api().vst3_platform_cstr().ok_or_else(|| {
            HostError::InitFailed(format!(
                "VST3 IPlugView does not support {:?}",
                parent.api()
            ))
        })?;
        let view_vtbl = unsafe { *(self.view as *const *const IPlugViewVtbl) };
        let res = unsafe { ((*view_vtbl).attached)(self.view, parent.as_ptr(), platform.as_ptr()) };
        if res == K_RESULT_OK {
            self.attached = true;
            Ok(())
        } else {
            Err(HostError::InitFailed(
                "VST3 IPlugView::attached() failed".into(),
            ))
        }
    }

    pub(crate) fn detach(&mut self) -> Result<(), HostError> {
        if !self.attached {
            return Ok(());
        }
        let view_vtbl = unsafe { *(self.view as *const *const IPlugViewVtbl) };
        let res = unsafe { ((*view_vtbl).removed)(self.view) };
        self.attached = false;
        if res == K_RESULT_OK {
            Ok(())
        } else {
            Err(HostError::InitFailed(
                "VST3 IPlugView::removed() failed".into(),
            ))
        }
    }

    pub(crate) fn show(&mut self) -> Result<(), HostError> {
        Ok(())
    }

    pub(crate) fn hide(&mut self) -> Result<(), HostError> {
        Ok(())
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.attached
    }

    pub(crate) fn set_resize_callback(&self, cb: Option<ResizeCallback>) {
        if let Ok(mut slot) = self.frame.resize_callback.lock() {
            *slot = cb;
        }
    }

    pub(crate) fn take_resize_request(&self) -> Option<EditorSize> {
        self.frame
            .resize_request
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }
}

fn build_vst3_process_context(t: &TransportInfo, sample_rate: f64) -> ProcessContext {
    let mut state = K_TEMPO_VALID
        | K_PROJECT_TIME_MUSIC_VALID
        | K_BAR_POSITION_VALID
        | K_TIME_SIG_VALID
        | K_CONT_TIME_VALID;
    if t.playing {
        state |= K_PLAYING;
    }
    if t.recording {
        state |= K_RECORDING;
    }
    if t.looping {
        state |= K_CYCLE_ACTIVE | K_CYCLE_VALID;
    } else if t.loop_end_beats > t.loop_start_beats {
        state |= K_CYCLE_VALID;
    }
    ProcessContext {
        state,
        sample_rate,
        project_time_samples: t.position_samples,
        system_time: 0,
        continuous_time_samples: t.position_samples,
        project_time_music: t.beat_position,
        bar_position_music: t.bar_start_beat,
        cycle_start_music: t.loop_start_beats,
        cycle_end_music: t.loop_end_beats,
        tempo: t.tempo,
        time_sig_num: i32::from(t.time_sig_num),
        time_sig_den: i32::from(t.time_sig_denom),
        chord: Chord::default(),
        smpte_offset_subframes: 0,
        frame_rate: FrameRate::default(),
        samples_to_next_clock: 0,
    }
}

unsafe fn call_module_entry(library: &Library) -> bool {
    #[cfg(target_os = "macos")]
    {
        if let Ok(sym) =
            unsafe { library.get::<unsafe extern "C" fn(*mut c_void) -> bool>(b"bundleEntry\0") }
        {
            return unsafe { sym(ptr::null_mut()) };
        }
        false
    }
    #[cfg(all(target_family = "unix", not(target_os = "macos")))]
    {
        if let Ok(sym) =
            unsafe { library.get::<unsafe extern "C" fn(*mut c_void) -> bool>(b"ModuleEntry\0") }
        {
            return unsafe { sym(ptr::null_mut()) };
        }
        false
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(sym) = unsafe { library.get::<unsafe extern "system" fn() -> bool>(b"InitDll\0") }
        {
            return unsafe { sym() };
        }
        false
    }
}

unsafe fn call_module_exit(library: &Library) {
    #[cfg(target_os = "macos")]
    {
        if let Ok(sym) = unsafe { library.get::<unsafe extern "C" fn() -> bool>(b"bundleExit\0") } {
            let _ = unsafe { sym() };
        }
    }
    #[cfg(all(target_family = "unix", not(target_os = "macos")))]
    {
        if let Ok(sym) = unsafe { library.get::<unsafe extern "C" fn() -> bool>(b"ModuleExit\0") } {
            let _ = unsafe { sym() };
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(sym) = unsafe { library.get::<unsafe extern "system" fn() -> bool>(b"ExitDll\0") }
        {
            let _ = unsafe { sym() };
        }
    }
}

fn cstr_buf(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn read_utf16(buf: &[TChar]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn write_utf16(dst: &mut [TChar], text: &str) {
    if dst.is_empty() {
        return;
    }
    let mut i = 0;
    for unit in text.encode_utf16() {
        if i + 1 >= dst.len() {
            break;
        }
        dst[i] = unit;
        i += 1;
    }
    dst[i] = 0;
}

fn query_audio_buses(component: *mut c_void) -> (Vec<AudioPortInfo>, Vec<AudioPortInfo>) {
    let comp_vtbl = unsafe { *(component as *const *const IComponentVtbl) };
    let read_dir = |dir: BusDirection| -> Vec<AudioPortInfo> {
        let count = unsafe { ((*comp_vtbl).get_bus_count)(component, K_AUDIO, dir) };
        let mut ports = Vec::with_capacity(count.max(0) as usize);
        for idx in 0..count.max(0) {
            let mut info: BusInfo = unsafe { std::mem::zeroed() };
            if unsafe { ((*comp_vtbl).get_bus_info)(component, K_AUDIO, dir, idx, &mut info) }
                == K_RESULT_OK
            {
                ports.push(AudioPortInfo {
                    index: idx as u32,
                    name: read_utf16(&info.name),
                    channel_count: info.channel_count.max(0) as u32,
                    is_main: info.bus_type == K_MAIN,
                });
            }
        }
        ports
    };
    (read_dir(K_INPUT), read_dir(K_OUTPUT))
}

fn query_event_buses(component: *mut c_void) -> (Vec<NotePortInfo>, Vec<NotePortInfo>) {
    let comp_vtbl = unsafe { *(component as *const *const IComponentVtbl) };
    let read_dir = |dir: BusDirection| -> Vec<NotePortInfo> {
        let count = unsafe { ((*comp_vtbl).get_bus_count)(component, K_EVENT, dir) };
        let mut ports = Vec::with_capacity(count.max(0) as usize);
        for idx in 0..count.max(0) {
            let mut info: BusInfo = unsafe { std::mem::zeroed() };
            if unsafe { ((*comp_vtbl).get_bus_info)(component, K_EVENT, dir, idx, &mut info) }
                == K_RESULT_OK
            {
                ports.push(NotePortInfo {
                    index: idx as u32,
                    name: read_utf16(&info.name),
                    supports_midi: info.channel_count > 0,
                });
            }
        }
        ports
    };
    (read_dir(K_INPUT), read_dir(K_OUTPUT))
}

fn query_midi_mapping(
    controller: *mut c_void,
) -> (
    Box<[[Option<ParamId>; VST3_MIDI_CTRL_COUNT]; 16]>,
    HashSet<ParamId>,
) {
    let mut table = Box::new([[None; VST3_MIDI_CTRL_COUNT]; 16]);
    let mut mapped_ids = HashSet::new();
    let Some(midi_map) = (unsafe { com_query_interface(controller, &IID_IMIDI_MAPPING) }) else {
        return (table, mapped_ids);
    };
    let vtbl = unsafe { *(midi_map as *const *const IMidiMappingVtbl) };
    for ch in 0..16i16 {
        for ctrl in 0..VST3_MIDI_CTRL_COUNT as i16 {
            let mut param_id: ParamId = 0;
            if unsafe {
                ((*vtbl).get_midi_controller_assignment)(midi_map, 0, ch, ctrl, &mut param_id)
            } == K_RESULT_OK
            {
                table[ch as usize][ctrl as usize] = Some(param_id);
                mapped_ids.insert(param_id);
            }
        }
    }
    unsafe { com_release(midi_map) };
    (table, mapped_ids)
}

fn query_parameters(controller: *mut c_void, midi_param_ids: &HashSet<ParamId>) -> Vec<ParamInfo> {
    if controller.is_null() {
        return Vec::new();
    }
    let ctrl_vtbl = unsafe { *(controller as *const *const IEditControllerVtbl) };
    let count = unsafe { ((*ctrl_vtbl).get_parameter_count)(controller) };
    let mut out = Vec::new();
    for idx in 0..count.max(0) {
        let mut info: ParameterInfo = unsafe { std::mem::zeroed() };
        if unsafe { ((*ctrl_vtbl).get_parameter_info)(controller, idx, &mut info) } == K_RESULT_OK {
            let is_hidden = (info.flags & K_IS_HIDDEN) != 0;
            let is_read_only = (info.flags & K_IS_READ_ONLY) != 0;
            if is_hidden && midi_param_ids.contains(&info.id) {
                continue;
            }
            let out_index = out.len();
            out.push(ParamInfo {
                id: info.id,
                index: out_index,
                name: read_utf16(&info.title),
                module: String::new(),
                unit: read_utf16(&info.units),
                min_value: 0.0,
                max_value: 1.0,
                default_value: info.default_normalized_value,
                step_count: info.step_count,
                is_automatable: (info.flags & K_CAN_AUTOMATE) != 0,
                is_stepped: info.step_count > 0,
                is_enum: (info.flags & K_IS_LIST) != 0,
                is_hidden,
                is_read_only,
                is_bypass: (info.flags & K_IS_BYPASS) != 0,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[repr(C)]
    struct MockPlugView {
        vtbl: *const IPlugViewVtbl,
        scale_vtbl: *const IPlugViewContentScaleSupportVtbl,
        frame: *mut c_void,
        rect: ViewRect,
        attached_parent: *mut c_void,
        removed_called: bool,
        scale_factor: f32,
        released: bool,
    }

    static MOCK_PLUG_VIEW_VTBL: IPlugViewVtbl = IPlugViewVtbl {
        base: FUnknownVtbl {
            query_interface: mock_view_qi,
            add_ref: noop_add_ref,
            release: mock_view_release,
        },
        is_platform_type_supported: mock_view_is_supported,
        attached: mock_view_attached,
        removed: mock_view_removed,
        on_wheel: mock_view_ok_f32,
        on_key_down: mock_view_ok_key,
        on_key_up: mock_view_ok_key,
        get_size: mock_view_get_size,
        on_size: mock_view_on_size,
        on_focus: mock_view_ok_u8,
        set_frame: mock_view_set_frame,
        can_resize: mock_view_can_resize,
        check_size_constraint: mock_view_check_constraint,
    };

    static MOCK_SCALE_VTBL: IPlugViewContentScaleSupportVtbl = IPlugViewContentScaleSupportVtbl {
        base: FUnknownVtbl {
            query_interface: mock_scale_qi,
            add_ref: noop_add_ref,
            release: noop_release,
        },
        set_scale_factor: mock_scale_set_factor,
    };

    unsafe extern "system" fn mock_view_qi(
        this: *mut c_void,
        iid: *const Tuid,
        obj: *mut *mut c_void,
    ) -> TResult {
        let id = unsafe { *iid };
        let view = unsafe { &mut *(this as *mut MockPlugView) };
        if id == IID_FUNKNOWN || id == IID_IPLUG_VIEW {
            unsafe { *obj = this };
            K_RESULT_OK
        } else if id == IID_IPLUG_VIEW_CONTENT_SCALE_SUPPORT {
            unsafe { *obj = &mut view.scale_vtbl as *mut *const _ as *mut c_void };
            K_RESULT_OK
        } else {
            unsafe { *obj = ptr::null_mut() };
            K_NO_INTERFACE
        }
    }

    unsafe extern "system" fn mock_scale_qi(
        this: *mut c_void,
        iid: *const Tuid,
        obj: *mut *mut c_void,
    ) -> TResult {
        let id = unsafe { *iid };
        if id == IID_FUNKNOWN || id == IID_IPLUG_VIEW_CONTENT_SCALE_SUPPORT {
            unsafe { *obj = this };
            K_RESULT_OK
        } else {
            unsafe { *obj = ptr::null_mut() };
            K_NO_INTERFACE
        }
    }

    unsafe extern "system" fn mock_scale_set_factor(this: *mut c_void, factor: f32) -> TResult {
        // `this` points to `MockPlugView::scale_vtbl`.
        let offset = std::mem::offset_of!(MockPlugView, scale_vtbl);
        let view = unsafe { &mut *((this as *mut u8).sub(offset) as *mut MockPlugView) };
        view.scale_factor = factor;
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_view_release(this: *mut c_void) -> u32 {
        let view = unsafe { &mut *(this as *mut MockPlugView) };
        view.released = true;
        0
    }

    unsafe extern "system" fn mock_view_is_supported(
        _this: *mut c_void,
        platform: FidString,
    ) -> TResult {
        if unsafe { CStr::from_ptr(platform) } == c"NSView" {
            K_RESULT_OK
        } else {
            K_RESULT_FALSE
        }
    }

    unsafe extern "system" fn mock_view_attached(
        this: *mut c_void,
        parent: *mut c_void,
        _platform: FidString,
    ) -> TResult {
        let view = unsafe { &mut *(this as *mut MockPlugView) };
        view.attached_parent = parent;
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_view_removed(this: *mut c_void) -> TResult {
        let view = unsafe { &mut *(this as *mut MockPlugView) };
        view.removed_called = true;
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_view_ok_f32(_this: *mut c_void, _v: f32) -> TResult {
        K_RESULT_OK
    }
    unsafe extern "system" fn mock_view_ok_key(
        _this: *mut c_void,
        _k: TChar,
        _kc: i16,
        _m: i16,
    ) -> TResult {
        K_RESULT_OK
    }
    unsafe extern "system" fn mock_view_ok_u8(_this: *mut c_void, _v: TBool) -> TResult {
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_view_get_size(
        this: *mut c_void,
        rect: *mut ViewRect,
    ) -> TResult {
        let view = unsafe { &*(this as *const MockPlugView) };
        unsafe { *rect = view.rect };
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_view_on_size(this: *mut c_void, rect: *mut ViewRect) -> TResult {
        let view = unsafe { &mut *(this as *mut MockPlugView) };
        view.rect = unsafe { *rect };
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_view_set_frame(
        this: *mut c_void,
        frame: *mut c_void,
    ) -> TResult {
        let view = unsafe { &mut *(this as *mut MockPlugView) };
        view.frame = frame;
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_view_can_resize(_this: *mut c_void) -> TResult {
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_view_check_constraint(
        _this: *mut c_void,
        rect: *mut ViewRect,
    ) -> TResult {
        let r = unsafe { &mut *rect };
        r.right = r.right.clamp(300, 1200);
        r.bottom = r.bottom.clamp(200, 900);
        K_RESULT_OK
    }

    #[repr(C)]
    struct MockVst3Component {
        comp_vtbl: *const IComponentVtbl,
        proc_vtbl: *const IAudioProcessorVtbl,
        ctrl_vtbl: *const IEditControllerVtbl,
        seen_in_arrs: Vec<SpeakerArrangement>,
        seen_out_arrs: Vec<SpeakerArrangement>,
        activated_buses: Vec<(MediaType, BusDirection, i32, TBool)>,
        seen_context: Option<ProcessContext>,
        seen_event_ppq: Option<f64>,
        seen_num_inputs: i32,
        seen_num_outputs: i32,
        view_ptr: *mut MockPlugView,
    }

    unsafe fn from_proc(this: *mut c_void) -> &'static mut MockVst3Component {
        let offset = std::mem::offset_of!(MockVst3Component, proc_vtbl);
        unsafe { &mut *((this as *mut u8).sub(offset) as *mut MockVst3Component) }
    }

    unsafe fn from_ctrl(this: *mut c_void) -> &'static mut MockVst3Component {
        let offset = std::mem::offset_of!(MockVst3Component, ctrl_vtbl);
        unsafe { &mut *((this as *mut u8).sub(offset) as *mut MockVst3Component) }
    }

    unsafe extern "system" fn mock_qi_none(
        _this: *mut c_void,
        _iid: *const Tuid,
        obj: *mut *mut c_void,
    ) -> TResult {
        unsafe { *obj = ptr::null_mut() };
        K_NO_INTERFACE
    }
    unsafe extern "system" fn mock_ok_1(_this: *mut c_void, _a: *mut c_void) -> TResult {
        K_RESULT_OK
    }
    unsafe extern "system" fn mock_ok_0(_this: *mut c_void) -> TResult {
        K_RESULT_OK
    }
    unsafe extern "system" fn mock_get_ctrl_cid(_this: *mut c_void, _cid: *mut Tuid) -> TResult {
        K_NOT_IMPLEMENTED
    }
    unsafe extern "system" fn mock_set_io_mode(_this: *mut c_void, _m: IoMode) -> TResult {
        K_RESULT_OK
    }
    unsafe extern "system" fn mock_get_bus_count(
        _this: *mut c_void,
        _mt: MediaType,
        _dir: BusDirection,
    ) -> i32 {
        0
    }
    unsafe extern "system" fn mock_get_bus_info(
        _this: *mut c_void,
        _mt: MediaType,
        _dir: BusDirection,
        _idx: i32,
        _info: *mut BusInfo,
    ) -> TResult {
        K_RESULT_FALSE
    }
    unsafe extern "system" fn mock_get_routing(
        _this: *mut c_void,
        _a: *mut RoutingInfo,
        _b: *mut RoutingInfo,
    ) -> TResult {
        K_NOT_IMPLEMENTED
    }
    unsafe extern "system" fn mock_activate_bus(
        this: *mut c_void,
        mt: MediaType,
        dir: BusDirection,
        idx: i32,
        state: TBool,
    ) -> TResult {
        let comp = unsafe { &mut *(this as *mut MockVst3Component) };
        comp.activated_buses.push((mt, dir, idx, state));
        K_RESULT_OK
    }
    unsafe extern "system" fn mock_set_active(_this: *mut c_void, _state: TBool) -> TResult {
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_set_bus_arrangements(
        this: *mut c_void,
        inputs: *mut SpeakerArrangement,
        num_ins: i32,
        outputs: *mut SpeakerArrangement,
        num_outs: i32,
    ) -> TResult {
        let comp = unsafe { from_proc(this) };
        comp.seen_in_arrs = if inputs.is_null() || num_ins <= 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(inputs, num_ins as usize).to_vec() }
        };
        comp.seen_out_arrs = if outputs.is_null() || num_outs <= 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(outputs, num_outs as usize).to_vec() }
        };
        K_RESULT_OK
    }
    unsafe extern "system" fn mock_get_bus_arrangement(
        _this: *mut c_void,
        _dir: BusDirection,
        _idx: i32,
        _arr: *mut SpeakerArrangement,
    ) -> TResult {
        K_NOT_IMPLEMENTED
    }
    unsafe extern "system" fn mock_can_sample_size(_this: *mut c_void, _sz: i32) -> TResult {
        K_RESULT_OK
    }
    unsafe extern "system" fn mock_u32_zero(_this: *mut c_void) -> u32 {
        0
    }
    unsafe extern "system" fn mock_setup_processing(
        _this: *mut c_void,
        _setup: *mut ProcessSetup,
    ) -> TResult {
        K_RESULT_OK
    }
    unsafe extern "system" fn mock_set_processing(_this: *mut c_void, _s: TBool) -> TResult {
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_vst3_process(
        this: *mut c_void,
        data: *mut ProcessData,
    ) -> TResult {
        let comp = unsafe { from_proc(this) };
        let d = unsafe { &*data };
        comp.seen_num_inputs = d.num_inputs;
        comp.seen_num_outputs = d.num_outputs;
        if !d.process_context.is_null() {
            comp.seen_context = Some(unsafe { *d.process_context });
        }
        if !d.input_events.is_null() {
            let ev_vtbl = unsafe { *(d.input_events as *const *const IEventListVtbl) };
            let count = unsafe { ((*ev_vtbl).get_event_count)(d.input_events) };
            if count > 0 {
                let mut ev: Event = unsafe { std::mem::zeroed() };
                if unsafe { ((*ev_vtbl).get_event)(d.input_events, 0, &mut ev) } == K_RESULT_OK {
                    comp.seen_event_ppq = Some(ev.ppq_position);
                }
            }
        }
        let n = d.num_samples.max(0) as usize;
        if d.num_inputs >= 2 && d.num_outputs >= 1 {
            let in0 = unsafe { &*d.inputs.add(0) };
            let in1 = unsafe { &*d.inputs.add(1) };
            let out0 = unsafe { &*d.outputs.add(0) };
            for ch in 0..in0.num_channels.min(out0.num_channels) as usize {
                let s0 = unsafe { std::slice::from_raw_parts(*in0.channel_buffers_32.add(ch), n) };
                let s1_ch = ch.min((in1.num_channels.max(1) - 1) as usize);
                let s1 =
                    unsafe { std::slice::from_raw_parts(*in1.channel_buffers_32.add(s1_ch), n) };
                let dst =
                    unsafe { std::slice::from_raw_parts_mut(*out0.channel_buffers_32.add(ch), n) };
                for i in 0..n {
                    dst[i] = s0[i] + s1[i];
                }
            }
        }
        K_RESULT_OK
    }

    unsafe extern "system" fn mock_param_count(_this: *mut c_void) -> i32 {
        0
    }
    unsafe extern "system" fn mock_param_info(
        _this: *mut c_void,
        _i: i32,
        _p: *mut ParameterInfo,
    ) -> TResult {
        K_RESULT_FALSE
    }
    unsafe extern "system" fn mock_param_str(
        _this: *mut c_void,
        _id: ParamId,
        _v: ParamValue,
        _s: *mut TChar,
    ) -> TResult {
        K_NOT_IMPLEMENTED
    }
    unsafe extern "system" fn mock_param_val_by_str(
        _this: *mut c_void,
        _id: ParamId,
        _s: *const TChar,
        _v: *mut ParamValue,
    ) -> TResult {
        K_NOT_IMPLEMENTED
    }
    unsafe extern "system" fn mock_identity_param(
        _this: *mut c_void,
        _id: ParamId,
        v: ParamValue,
    ) -> ParamValue {
        v
    }
    unsafe extern "system" fn mock_get_norm(_this: *mut c_void, _id: ParamId) -> ParamValue {
        0.0
    }
    unsafe extern "system" fn mock_set_norm(
        _this: *mut c_void,
        _id: ParamId,
        _v: ParamValue,
    ) -> TResult {
        K_RESULT_OK
    }
    unsafe extern "system" fn mock_create_view(this: *mut c_void, name: FidString) -> *mut c_void {
        let comp = unsafe { from_ctrl(this) };
        if unsafe { CStr::from_ptr(name) } == c"editor" {
            comp.view_ptr as *mut c_void
        } else {
            ptr::null_mut()
        }
    }

    static MOCK_COMP_VTBL: IComponentVtbl = IComponentVtbl {
        base: IPluginBaseVtbl {
            base: FUnknownVtbl {
                query_interface: mock_qi_none,
                add_ref: noop_add_ref,
                release: noop_release,
            },
            initialize: mock_ok_1,
            terminate: mock_ok_0,
        },
        get_controller_class_id: mock_get_ctrl_cid,
        set_io_mode: mock_set_io_mode,
        get_bus_count: mock_get_bus_count,
        get_bus_info: mock_get_bus_info,
        get_routing_info: mock_get_routing,
        activate_bus: mock_activate_bus,
        set_active: mock_set_active,
        set_state: mock_ok_1,
        get_state: mock_ok_1,
    };

    static MOCK_PROC_VTBL: IAudioProcessorVtbl = IAudioProcessorVtbl {
        base: FUnknownVtbl {
            query_interface: mock_qi_none,
            add_ref: noop_add_ref,
            release: noop_release,
        },
        set_bus_arrangements: mock_set_bus_arrangements,
        get_bus_arrangement: mock_get_bus_arrangement,
        can_process_sample_size: mock_can_sample_size,
        get_latency_samples: mock_u32_zero,
        setup_processing: mock_setup_processing,
        set_processing: mock_set_processing,
        process: mock_vst3_process,
        get_tail_samples: mock_u32_zero,
    };

    static MOCK_CTRL_VTBL: IEditControllerVtbl = IEditControllerVtbl {
        base: IPluginBaseVtbl {
            base: FUnknownVtbl {
                query_interface: mock_qi_none,
                add_ref: noop_add_ref,
                release: noop_release,
            },
            initialize: mock_ok_1,
            terminate: mock_ok_0,
        },
        set_component_state: mock_ok_1,
        set_state: mock_ok_1,
        get_state: mock_ok_1,
        get_parameter_count: mock_param_count,
        get_parameter_info: mock_param_info,
        get_param_string_by_value: mock_param_str,
        get_param_value_by_string: mock_param_val_by_str,
        normalized_param_to_plain: mock_identity_param,
        plain_param_to_normalized: mock_identity_param,
        get_param_normalized: mock_get_norm,
        set_param_normalized: mock_set_norm,
        set_component_handler: mock_ok_1,
        create_view: mock_create_view,
    };

    #[test]
    fn vst3_transport_multibus_editor_and_component_handler_drain() {
        let mut mock_view = Box::new(MockPlugView {
            vtbl: &MOCK_PLUG_VIEW_VTBL,
            scale_vtbl: &MOCK_SCALE_VTBL,
            frame: ptr::null_mut(),
            rect: ViewRect {
                left: 0,
                top: 0,
                right: 500,
                bottom: 320,
            },
            attached_parent: ptr::null_mut(),
            removed_called: false,
            scale_factor: 1.0,
            released: false,
        });
        let view_ptr = &mut *mock_view as *mut MockPlugView;

        let mut mock_comp = Box::new(MockVst3Component {
            comp_vtbl: &MOCK_COMP_VTBL,
            proc_vtbl: &MOCK_PROC_VTBL,
            ctrl_vtbl: &MOCK_CTRL_VTBL,
            seen_in_arrs: Vec::new(),
            seen_out_arrs: Vec::new(),
            activated_buses: Vec::new(),
            seen_context: None,
            seen_event_ppq: None,
            seen_num_inputs: 0,
            seen_num_outputs: 0,
            view_ptr,
        });
        let comp_ptr = &mut *mock_comp as *mut MockVst3Component;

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
                channel_count: 1,
                is_main: false,
            },
        ];
        let audio_outputs = vec![AudioPortInfo {
            index: 0,
            name: "Main Out".into(),
            channel_count: 2,
            is_main: true,
        }];

        let handler = Box::new(ComponentHandler {
            vtbl: &COMPONENT_HANDLER_VTBL,
            restart_flags: AtomicI32::new(0),
            pending_events: Mutex::new(Vec::new()),
        });
        let handler_ptr = &*handler as *const ComponentHandler as *mut c_void;

        let shared = Arc::new(Vst3Shared {
            factory: ptr::null_mut(),
            component: comp_ptr as *mut c_void,
            processor: unsafe { &mut (*comp_ptr).proc_vtbl as *mut *const _ as *mut c_void },
            controller: unsafe { &mut (*comp_ptr).ctrl_vtbl as *mut *const _ as *mut c_void },
            controller_is_separate: false,
            _host_app: Box::new(HostApplication {
                vtbl: &HOST_APP_VTBL,
            }),
            handler,
            midi_cc_params: Box::new([[None; VST3_MIDI_CTRL_COUNT]; 16]),
            active: AtomicBool::new(false),
            processing: AtomicBool::new(false),
            sample_rate_bits: AtomicU64::new(48_000.0f64.to_bits()),
            module_initialized: false,
            descriptor: PluginDescriptor {
                format: PluginFormat::Vst3,
                id: PluginId::Vst3([0u8; 16]),
                stable_id: "00000000000000000000000000000000".into(),
                name: "MockVST3".into(),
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
            library: None,
        });

        // 1. Activate verifies setBusArrangements + aux bus activation.
        shared.activate(96_000.0, 64).expect("activate vst3");
        let comp_ref = unsafe { &*comp_ptr };
        assert_eq!(
            comp_ref.seen_in_arrs,
            vec![
                speaker_arrangement_for_channels(2),
                speaker_arrangement_for_channels(1)
            ]
        );
        assert_eq!(
            comp_ref.seen_out_arrs,
            vec![speaker_arrangement_for_channels(2)]
        );
        assert!(comp_ref.activated_buses.contains(&(K_AUDIO, K_INPUT, 0, 1)));
        assert!(comp_ref.activated_buses.contains(&(K_AUDIO, K_INPUT, 1, 1)));
        assert!(
            comp_ref
                .activated_buses
                .contains(&(K_AUDIO, K_OUTPUT, 0, 1))
        );

        // 2. Multi-bus process_buses + ProcessContext + Event.ppq_position.
        let mut scratch = Vst3AudioScratch::new(&audio_inputs, &audio_outputs, 64);
        let main_l = [0.5f32; 8];
        let main_r = [0.25f32; 8];
        let sc_m = [0.125f32; 8];
        let in0: [&[f32]; 2] = [&main_l, &main_r];
        let in1: [&[f32]; 1] = [&sc_m];
        let mut out_l = [0.0f32; 8];
        let mut out_r = [0.0f32; 8];
        let mut out0: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
        let mut out_events = [];

        let transport = TransportInfo {
            tempo: 118.0,
            playing: true,
            recording: true,
            looping: true,
            position_samples: 12_345,
            position_seconds: 0.25,
            beat_position: 7.25,
            bar_start_beat: 4.0,
            time_sig_num: 3,
            time_sig_denom: 4,
            loop_start_beats: 4.0,
            loop_end_beats: 16.0,
        };
        let events = [HostEvent::NoteOn {
            channel: 0,
            key: 60,
            velocity: 0.8,
            sample_offset: 0,
        }];
        shared
            .process_buses(
                &mut scratch,
                &[&in0, &in1],
                &mut [&mut out0],
                8,
                &events,
                &mut out_events,
                Some(&transport),
            )
            .expect("vst3 process_buses");

        assert!((out_l[0] - 0.625).abs() < 1e-6);
        let comp_ref = unsafe { &*comp_ptr };
        assert_eq!(comp_ref.seen_num_inputs, 2);
        assert_eq!(comp_ref.seen_num_outputs, 1);
        assert_eq!(comp_ref.seen_event_ppq, Some(7.25));
        let ctx = comp_ref.seen_context.expect("ProcessContext populated");
        assert!((ctx.sample_rate - 96_000.0).abs() < 1e-9);
        assert!((ctx.tempo - 118.0).abs() < 1e-9);
        assert_eq!(ctx.project_time_samples, 12_345);
        assert!((ctx.project_time_music - 7.25).abs() < 1e-9);
        assert!((ctx.bar_position_music - 4.0).abs() < 1e-9);
        assert!((ctx.cycle_start_music - 4.0).abs() < 1e-9);
        assert!((ctx.cycle_end_music - 16.0).abs() < 1e-9);
        assert_eq!(ctx.time_sig_num, 3);
        assert_eq!(ctx.time_sig_den, 4);
        assert_ne!(ctx.state & K_PLAYING, 0);
        assert_ne!(ctx.state & K_RECORDING, 0);
        assert_ne!(ctx.state & K_CYCLE_ACTIVE, 0);
        assert_ne!(ctx.state & K_TEMPO_VALID, 0);
        assert_ne!(ctx.state & K_PROJECT_TIME_MUSIC_VALID, 0);

        // 3. ComponentHandler pending events must be drained, NOT discarded.
        unsafe {
            assert_eq!(handler_begin_edit(handler_ptr, 42), K_RESULT_OK);
            assert_eq!(handler_perform_edit(handler_ptr, 42, 0.75), K_RESULT_OK);
            assert_eq!(handler_end_edit(handler_ptr, 42), K_RESULT_OK);
        }
        let drained = shared.poll_main_thread();
        assert_eq!(
            drained,
            vec![
                PluginOutEvent::GestureBegin(42),
                PluginOutEvent::ParamValue {
                    param_id: 42,
                    value: 0.75
                },
                PluginOutEvent::GestureEnd(42),
            ]
        );
        assert!(shared.poll_main_thread().is_empty());

        // 4. IPlugView + IPlugFrame::resizeView + IPlugViewContentScaleSupport.
        assert!(shared.has_editor());
        assert!(shared.supports_editor_api(WindowApi::Cocoa));
        assert!(!shared.supports_editor_api(WindowApi::Win32));

        let mut editor = shared
            .open_editor(WindowApi::Cocoa)
            .expect("open vst3 editor");
        assert_eq!(
            editor.size().unwrap(),
            EditorSize {
                width: 500,
                height: 320
            }
        );
        assert!(editor.can_resize());
        assert_eq!(
            editor.adjust_size(100, 1500).unwrap(),
            EditorSize {
                width: 300,
                height: 900
            }
        );
        editor.set_size(700, 420).unwrap();
        assert_eq!(
            editor.size().unwrap(),
            EditorSize {
                width: 700,
                height: 420
            }
        );
        assert!(editor.set_scale(2.0).unwrap());

        let fake_nsview = 0x5678usize as *mut c_void;
        editor.attach(ParentWindow::Cocoa(fake_nsview)).unwrap();
        assert!(editor.is_attached());

        let seen_resize = Arc::new(Mutex::new(None));
        let seen_resize_clone = seen_resize.clone();
        editor.set_resize_callback(Some(Arc::new(move |sz| {
            *seen_resize_clone.lock().unwrap() = Some(sz);
            true
        })));

        // Simulate plug-in calling `IPlugFrame::resizeView`.
        let frame_ptr = unsafe { (*view_ptr).frame };
        assert!(!frame_ptr.is_null());
        let frame_vtbl = unsafe { *(frame_ptr as *const *const IPlugFrameVtbl) };
        let mut req_rect = ViewRect {
            left: 0,
            top: 0,
            right: 880,
            bottom: 540,
        };
        assert_eq!(
            unsafe {
                ((*frame_vtbl).resize_view)(frame_ptr, view_ptr as *mut c_void, &mut req_rect)
            },
            K_RESULT_OK
        );
        assert_eq!(
            editor.take_resize_request(),
            Some(EditorSize {
                width: 880,
                height: 540
            })
        );
        assert_eq!(
            *seen_resize.lock().unwrap(),
            Some(EditorSize {
                width: 880,
                height: 540
            })
        );
        // HostPlugFrame::resize_view must have called IPlugView::onSize as well.
        assert_eq!(
            editor.size().unwrap(),
            EditorSize {
                width: 880,
                height: 540
            }
        );

        editor.detach().unwrap();
        drop(editor);

        let v = unsafe { &*view_ptr };
        assert_eq!(v.attached_parent, fake_nsview);
        assert!(v.removed_called);
        assert!(v.released);
        assert!((v.scale_factor - 2.0).abs() < 1e-6);

        drop(shared);
    }
}
