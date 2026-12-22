//! Minimal LV2 host over the C ABI, with `urid:map` and `state:interface`.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;

use libloading::Library;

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

#[repr(C)]
pub struct Lv2UiDescriptor {
    pub uri: *const c_char,
    pub instantiate: unsafe extern "C" fn(
        *const Lv2UiDescriptor,
        *const c_char,
        *const c_char,
        Option<unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void)>,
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

type StoreFn = unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize, u32, u32) -> u32;
type RetrieveFn =
    unsafe extern "C" fn(*mut c_void, u32, *mut usize, *mut u32, *mut u32) -> *const c_void;

#[repr(C)]
struct StateInterface {
    save: unsafe extern "C" fn(
        *mut c_void,
        StoreFn,
        *mut c_void,
        u32,
        *const *const Lv2Feature,
    ) -> u32,
    restore: unsafe extern "C" fn(
        *mut c_void,
        RetrieveFn,
        *mut c_void,
        u32,
        *const *const Lv2Feature,
    ) -> u32,
}

/// URI-to-ID table behind `urid:map`.
#[derive(Default)]
pub struct Urids {
    ids: HashMap<String, u32>,
}

unsafe extern "C" fn map_uri(handle: *mut c_void, uri: *const c_char) -> u32 {
    let urids = unsafe { &mut *(handle as *mut Urids) };
    let key = unsafe { CStr::from_ptr(uri) }
        .to_string_lossy()
        .into_owned();
    let next = urids.ids.len() as u32 + 1;
    *urids.ids.entry(key).or_insert(next)
}

impl Urids {
    pub fn id(&mut self, uri: &str) -> u32 {
        let c = CString::new(uri).unwrap();
        unsafe { map_uri(self as *mut Urids as *mut c_void, c.as_ptr()) }
    }
}

/// Saved `(key, type, bytes)` entries.
pub type StateStore = Vec<(u32, u32, Vec<u8>)>;

unsafe extern "C" fn store(
    handle: *mut c_void,
    key: u32,
    value: *const c_void,
    size: usize,
    ty: u32,
    _flags: u32,
) -> u32 {
    let s = unsafe { &mut *(handle as *mut StateStore) };
    let bytes = unsafe { std::slice::from_raw_parts(value as *const u8, size) }.to_vec();
    s.push((key, ty, bytes));
    0
}

unsafe extern "C" fn retrieve(
    handle: *mut c_void,
    key: u32,
    size: *mut usize,
    ty: *mut u32,
    flags: *mut u32,
) -> *const c_void {
    let s = unsafe { &*(handle as *const StateStore) };
    match s.iter().find(|(k, _, _)| *k == key) {
        Some((_, t, bytes)) => unsafe {
            *size = bytes.len();
            *ty = *t;
            *flags = 0;
            bytes.as_ptr() as *const c_void
        },
        None => std::ptr::null(),
    }
}

/// One running LV2 instance with every port backed by host memory.
pub struct Lv2Host {
    pub lib: Library,
    desc: *const Lv2Descriptor,
    pub handle: *mut c_void,
    urids: Box<Urids>,
    _map: Box<UridMap>,
    _feature_uris: Vec<CString>,
    _features: Vec<Lv2Feature>,
    inputs: Vec<Vec<f32>>,
    outputs: Vec<Vec<f32>>,
    pub controls: Vec<f32>,
    /// Boxed so its address survives moving the host.
    pub latency: Box<f32>,
    midi: Vec<u64>,
    max_frames: usize,
}

impl Lv2Host {
    /// Loads `binary`, checks its descriptor URI, and connects every port.
    pub fn load(
        binary: &Path,
        bundle: &Path,
        expected_uri: &str,
        sample_rate: f64,
        layout: (usize, usize, usize),
        has_midi: bool,
        has_latency: bool,
    ) -> Self {
        let (n_in, n_out, n_ctrl) = layout;
        let max_frames = 4096;
        unsafe {
            let lib = Library::new(binary).expect("load LV2 binary");
            let desc_fn: libloading::Symbol<unsafe extern "C" fn(u32) -> *const Lv2Descriptor> =
                lib.get(b"lv2_descriptor\0").expect("lv2_descriptor symbol");
            let desc = desc_fn(0);
            assert!(!desc.is_null(), "lv2_descriptor(0) must be non-null");
            assert!(desc_fn(1).is_null(), "lv2_descriptor(1) must be null");
            assert_eq!(CStr::from_ptr((*desc).uri).to_string_lossy(), expected_uri);

            let mut urids = Box::new(Urids::default());
            let map = Box::new(UridMap {
                handle: &mut *urids as *mut Urids as *mut c_void,
                map: map_uri,
            });
            let map_uri_c = CString::new("http://lv2plug.in/ns/ext/urid#map").unwrap();
            let features = vec![Lv2Feature {
                uri: map_uri_c.as_ptr(),
                data: &*map as *const UridMap as *mut c_void,
            }];
            let mut feature_ptrs: Vec<*const Lv2Feature> =
                features.iter().map(|f| f as *const Lv2Feature).collect();
            feature_ptrs.push(std::ptr::null());
            let bundle_c = CString::new(bundle.to_string_lossy().as_ref()).unwrap();
            let handle =
                ((*desc).instantiate)(desc, sample_rate, bundle_c.as_ptr(), feature_ptrs.as_ptr());
            assert!(!handle.is_null(), "LV2 instantiate returned null");

            let mut host = Self {
                lib,
                desc,
                handle,
                urids,
                _map: map,
                _feature_uris: vec![map_uri_c],
                _features: features,
                inputs: vec![vec![0.0; max_frames]; n_in],
                outputs: vec![vec![0.0; max_frames]; n_out],
                controls: vec![0.0; n_ctrl],
                latency: Box::new(-1.0),
                midi: vec![0; 512],
                max_frames,
            };
            let mut port = 0u32;
            for ch in 0..n_in {
                ((*desc).connect_port)(handle, port, host.inputs[ch].as_mut_ptr().cast());
                port += 1;
            }
            for ch in 0..n_out {
                ((*desc).connect_port)(handle, port, host.outputs[ch].as_mut_ptr().cast());
                port += 1;
            }
            for i in 0..n_ctrl {
                ((*desc).connect_port)(handle, port, (&mut host.controls[i] as *mut f32).cast());
                port += 1;
            }
            if has_midi {
                ((*desc).connect_port)(handle, port, host.midi.as_mut_ptr().cast());
                port += 1;
            }
            if has_latency {
                ((*desc).connect_port)(handle, port, (&mut *host.latency as *mut f32).cast());
            }
            if let Some(act) = (*desc).activate {
                act(handle);
            }
            host
        }
    }

    /// Writes an empty `atom:Sequence` (or MIDI events at frame offsets) into the MIDI port.
    pub fn set_midi(&mut self, events: &[(i64, [u8; 3])]) {
        let midi_type = self.urids.id("http://lv2plug.in/ns/ext/midi#MidiEvent");
        let seq_type = self.urids.id("http://lv2plug.in/ns/ext/atom#Sequence");
        let mut bytes: Vec<u8> = Vec::new();
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&seq_type.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        for (frame, msg) in events {
            bytes.extend_from_slice(&frame.to_le_bytes());
            bytes.extend_from_slice(&3u32.to_le_bytes());
            bytes.extend_from_slice(&midi_type.to_le_bytes());
            bytes.extend_from_slice(msg);
            bytes.extend_from_slice(&[0u8; 5]);
        }
        let body = (bytes.len() - 8) as u32;
        bytes[0..4].copy_from_slice(&body.to_le_bytes());
        let dst = unsafe {
            std::slice::from_raw_parts_mut(self.midi.as_mut_ptr() as *mut u8, self.midi.len() * 8)
        };
        dst[..bytes.len()].copy_from_slice(&bytes);
    }

    /// Runs `input` through the plug-in and returns the outputs.
    pub fn run(&mut self, input: &[Vec<f64>], frames: usize) -> Vec<Vec<f64>> {
        assert!(frames <= self.max_frames);
        for (ch, buf) in self.inputs.iter_mut().enumerate() {
            for (i, s) in buf[..frames].iter_mut().enumerate() {
                *s = input.get(ch).and_then(|c| c.get(i)).copied().unwrap_or(0.0) as f32;
            }
        }
        unsafe { ((*self.desc).run)(self.handle, frames as u32) };
        self.outputs
            .iter()
            .map(|c| c[..frames].iter().map(|&v| f64::from(v)).collect())
            .collect()
    }

    fn state(&self) -> &StateInterface {
        unsafe {
            let ext = (*self.desc).extension_data.expect("extension_data");
            let p = ext(c"http://lv2plug.in/ns/ext/state#interface".as_ptr());
            assert!(!p.is_null(), "plug-in must provide state:interface");
            &*(p as *const StateInterface)
        }
    }

    pub fn save_state(&self) -> StateStore {
        let mut out: StateStore = Vec::new();
        let status = unsafe {
            (self.state().save)(
                self.handle,
                store,
                &mut out as *mut StateStore as *mut c_void,
                0,
                std::ptr::null(),
            )
        };
        assert_eq!(status, 0, "LV2 state save failed");
        out
    }

    pub fn restore_state(&self, saved: &StateStore) {
        let status = unsafe {
            (self.state().restore)(
                self.handle,
                retrieve,
                saved as *const StateStore as *mut c_void,
                0,
                std::ptr::null(),
            )
        };
        assert_eq!(status, 0, "LV2 state restore failed");
    }

    pub fn ui_descriptor(&self) -> *const Lv2UiDescriptor {
        unsafe {
            let f: libloading::Symbol<unsafe extern "C" fn(u32) -> *const Lv2UiDescriptor> = self
                .lib
                .get(b"lv2ui_descriptor\0")
                .expect("lv2ui_descriptor");
            f(0)
        }
    }
}

impl Drop for Lv2Host {
    fn drop(&mut self) {
        unsafe {
            if let Some(deact) = (*self.desc).deactivate {
                deact(self.handle);
            }
            ((*self.desc).cleanup)(self.handle);
        }
    }
}
