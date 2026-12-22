//! Opt-in dev telemetry C ABI for locally hosted `gedk-fx dev` bundles.
//!
//! Compiled only with the `dev-telemetry` feature. Production `gedk-fx plugin build`
//! artifacts omit this module and export none of these symbols.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::json_fmt::{push_json_f64, push_json_str};
use crate::link::{GestureKind, PanelLink};
use crate::spec::{DisplaySpec, EffectSpec, ParamSpec};

/// Dev telemetry C ABI version exported by `gedk_fx_dev_telemetry_abi_version`.
pub const ABI_VERSION: u32 = 1;

/// Type-erased parameter sync inside the telemetry registry.
pub trait PanelParamSync: Send + Sync {
    fn sync_to_link(&self, link: &PanelLink);
    fn plain_to_normalized(&self, index: usize, plain: f64) -> Option<f64>;
    fn normalized_to_plain(&self, index: usize, normalized: f64) -> Option<f64>;
}

/// Static effect metadata captured for the dev telemetry JSON descriptor.
#[derive(Clone, Copy)]
pub struct EffectMeta {
    pub params: &'static [ParamSpec],
    pub meters: &'static [&'static str],
    pub meter_names: &'static [&'static str],
    pub displays: &'static [DisplaySpec],
    pub ui_size: Option<(u32, u32)>,
    pub has_serialize: bool,
    pub latency_samples: u32,
    pub tail_samples: u32,
}

impl EffectMeta {
    pub fn from_spec<S: EffectSpec>() -> Self {
        Self {
            params: S::PARAMS,
            meters: S::METERS,
            meter_names: S::METER_NAMES,
            displays: S::DISPLAYS,
            ui_size: S::UI_SIZE,
            has_serialize: S::HAS_SERIALIZE,
            latency_samples: S::LATENCY,
            tail_samples: S::TAIL,
        }
    }
}

/// One live plug-in instance registered for dev telemetry and test inspection.
pub struct Entry {
    pub id: u64,
    pub link: Arc<PanelLink>,
    params: Arc<dyn PanelParamSync>,
    descriptor_json: String,
}

/// Keeps an instance registered until dropped.
pub struct Registration(#[allow(dead_code)] Arc<Entry>);

struct LinkParamSync;

impl PanelParamSync for LinkParamSync {
    fn sync_to_link(&self, _link: &PanelLink) {}
    fn plain_to_normalized(&self, _index: usize, plain: f64) -> Option<f64> {
        Some(plain)
    }
    fn normalized_to_plain(&self, _index: usize, normalized: f64) -> Option<f64> {
        Some(normalized)
    }
}

/// Registers a link-backed instance (such as LV2) using `S`'s real [`EffectMeta`].
pub fn register_spec<S: EffectSpec>(link: Arc<PanelLink>) -> Registration {
    register_for_spec::<S>(link, Arc::new(LinkParamSync))
}

/// Registers an instance using `S`'s effect metadata.
pub fn register_for_spec<S: EffectSpec>(
    link: Arc<PanelLink>,
    params: Arc<dyn PanelParamSync>,
) -> Registration {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let descriptor_json = format_descriptor_json(&EffectMeta::from_spec::<S>());
    register_entry(id, link, params, descriptor_json)
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static LATEST_ID: AtomicU64 = AtomicU64::new(0);
static REGISTRY: Mutex<Vec<Weak<Entry>>> = Mutex::new(Vec::new());

fn register_entry(
    id: u64,
    link: Arc<PanelLink>,
    params: Arc<dyn PanelParamSync>,
    descriptor_json: String,
) -> Registration {
    let entry = Arc::new(Entry {
        id,
        link,
        params,
        descriptor_json,
    });
    if let Ok(mut reg) = REGISTRY.lock() {
        reg.retain(|w| w.strong_count() > 0);
        reg.push(Arc::downgrade(&entry));
    }
    LATEST_ID.store(id, Ordering::Release);
    Registration(entry)
}

pub fn register(
    link: Arc<PanelLink>,
    params: Arc<dyn PanelParamSync>,
    meta: EffectMeta,
) -> Registration {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let descriptor_json = format_descriptor_json(&meta);
    register_entry(id, link, params, descriptor_json)
}

fn live() -> Vec<Arc<Entry>> {
    REGISTRY
        .lock()
        .map(|reg| reg.iter().filter_map(Weak::upgrade).collect())
        .unwrap_or_default()
}

pub fn latest_instance_id() -> u64 {
    LATEST_ID.load(Ordering::Acquire)
}

pub fn instance_count() -> u32 {
    live().len() as u32
}

pub fn entry_by_index(index: u32) -> Option<Arc<Entry>> {
    live().into_iter().nth(index as usize)
}

pub fn entry_by_id(id: u64) -> Option<Arc<Entry>> {
    if id == 0 {
        return None;
    }
    live().into_iter().find(|e| e.id == id)
}

impl Entry {
    pub fn descriptor_json(&self) -> &[u8] {
        self.descriptor_json.as_bytes()
    }

    pub fn plain_to_normalized(&self, index: usize, plain: f64) -> Option<f64> {
        self.params.plain_to_normalized(index, plain)
    }

    pub fn normalized_to_plain(&self, index: usize, normalized: f64) -> Option<f64> {
        self.params.normalized_to_plain(index, normalized)
    }

    /// Renders one offscreen frame and returns its pixel size.
    ///
    /// Legacy Canvas/GPUI offscreen panel rendering has been removed; this returns `None`.
    pub fn render(&self) -> Option<(u32, u32)> {
        self.params.sync_to_link(&self.link);
        None
    }

    /// Renders one offscreen RGBA8 frame at `scale` and copies into `dst` when large enough.
    ///
    /// Legacy Canvas/GPUI offscreen panel rendering has been removed; this returns `None`.
    pub fn render_rgba(&self, _scale: f64, _dst: Option<&mut [u8]>) -> Option<(u32, u32, usize)> {
        self.params.sync_to_link(&self.link);
        None
    }

    /// Feeds pointer state to a legacy panel driver (no-op after Canvas/GPUI removal).
    pub fn mouse(
        &self,
        _mods: u32,
        _x: i32,
        _y: i32,
        _buttons: u32,
        _wheel: f64,
        _hwheel: f64,
    ) -> bool {
        false
    }

    /// Pops one gesture as `(kind, param, value)`.
    pub fn pop_gesture(&self) -> Option<(u32, u32, f64)> {
        self.link.gestures.pop().map(|g| {
            let kind = match g.kind {
                GestureKind::Begin => 0,
                GestureKind::Change => 1,
                GestureKind::End => 2,
            };
            (kind, g.param, g.value)
        })
    }
}

fn meter_display_name(meta: &EffectMeta, index: usize) -> &str {
    if let Some(&name) = meta.meter_names.get(index)
        && !name.is_empty()
    {
        return name;
    }
    meta.meters.get(index).copied().unwrap_or("")
}

fn format_descriptor_json(meta: &EffectMeta) -> String {
    let mut out = String::with_capacity(512);
    let _ = write!(out, "{{\"abi_version\":{ABI_VERSION},\"sliders\":[");
    for (index, p) in meta.params.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let kind = p.kind.as_str();
        let scale = p.scale.as_str();
        let _ = write!(
            out,
            "{{\"slider\":{},\"index\":{index},\"param_id_str\":\"s{}\",\"name\":",
            p.number, p.number
        );
        push_json_str(&mut out, p.name);
        out.push_str(",\"kind\":");
        push_json_str(&mut out, kind);
        out.push_str(",\"min\":");
        push_json_f64(&mut out, p.min);
        out.push_str(",\"max\":");
        push_json_f64(&mut out, p.max);
        out.push_str(",\"default\":");
        push_json_f64(&mut out, p.default);
        out.push_str(",\"step\":");
        push_json_f64(&mut out, p.step);
        out.push_str(",\"scale\":");
        push_json_str(&mut out, scale);
        out.push_str(",\"choices\":[");
        for (ci, c) in p.choices.iter().enumerate() {
            if ci > 0 {
                out.push(',');
            }
            push_json_str(&mut out, c);
        }
        let _ = write!(out, "],\"hidden\":{},\"unit\":", p.hidden);
        push_json_str(&mut out, p.unit);
        out.push('}');
    }

    out.push_str("],\"meters\":[");
    for (index, label) in meta.meters.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let name = meter_display_name(meta, index);
        let _ = write!(out, "{{\"index\":{index},\"name\":");
        push_json_str(&mut out, name);
        out.push_str(",\"label\":");
        push_json_str(&mut out, label);
        out.push('}');
    }

    out.push_str("],\"displays\":[");
    for (index, d) in meta.displays.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"index\":{index},\"name\":");
        push_json_str(&mut out, d.name);
        let _ = write!(out, ",\"length\":{}}}", d.len);
    }

    out.push_str("],\"ui\":");
    match meta.ui_size {
        Some((w, h)) => {
            let _ = write!(out, "{{\"width\":{w},\"height\":{h}}}");
        }
        None => out.push_str("null"),
    }
    let _ = write!(
        out,
        ",\"has_serialize\":{},\"latency_samples\":{},\"tail_samples\":{}}}",
        meta.has_serialize, meta.latency_samples, meta.tail_samples
    );
    out
}

/// Shared C-ABI helpers used by both [`export_dev_telemetry!`] and [`crate::export_inspector!`].
pub mod c_abi {
    use std::sync::Arc;

    use super::Entry;

    /// Copies the instance descriptor JSON into `dst` when `cap` is large enough; returns full length.
    ///
    /// # Safety
    /// `dst` must be null or writable for `cap` bytes.
    pub unsafe fn copy_descriptor_json(entry: Option<Arc<Entry>>, dst: *mut u8, cap: u32) -> u32 {
        let Some(entry) = entry else {
            return 0;
        };
        let bytes = entry.descriptor_json();
        if !dst.is_null() && (cap as usize) >= bytes.len() {
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            }
        }
        bytes.len() as u32
    }

    /// Writes `value` into `out` when both are present.
    ///
    /// # Safety
    /// `out` must be null or valid for a single `f64` write.
    pub unsafe fn write_f64(value: Option<f64>, out: *mut f64) -> bool {
        match value {
            Some(v) if !out.is_null() => {
                unsafe { *out = v };
                true
            }
            _ => false,
        }
    }

    /// # Safety
    /// `out` must be null or valid for a single `f64` write.
    pub unsafe fn write_plain_to_normalized(
        entry: Option<Arc<Entry>>,
        param_index: u32,
        plain: f64,
        out: *mut f64,
    ) -> bool {
        let val = entry.and_then(|e| e.plain_to_normalized(param_index as usize, plain));
        unsafe { write_f64(val, out) }
    }

    /// # Safety
    /// `out` must be null or valid for a single `f64` write.
    pub unsafe fn write_normalized_to_plain(
        entry: Option<Arc<Entry>>,
        param_index: u32,
        normalized: f64,
        out: *mut f64,
    ) -> bool {
        let val = entry.and_then(|e| e.normalized_to_plain(param_index as usize, normalized));
        unsafe { write_f64(val, out) }
    }

    /// # Safety
    /// `out` must be null or valid for a single `f64` write.
    pub unsafe fn write_param(entry: Option<Arc<Entry>>, idx: u32, out: *mut f64) -> bool {
        let val = entry.and_then(|e| e.link.param(idx as usize));
        unsafe { write_f64(val, out) }
    }

    pub fn probe_count(entry: Option<Arc<Entry>>) -> u32 {
        entry.map_or(0, |e| e.link.meter_count() as u32)
    }

    /// # Safety
    /// `out` must be null or valid for a single `f64` write.
    pub unsafe fn write_probe_value(entry: Option<Arc<Entry>>, idx: u32, out: *mut f64) -> bool {
        let val = entry.and_then(|e| e.link.meter(idx as usize));
        unsafe { write_f64(val, out) }
    }

    pub fn display_count(entry: Option<Arc<Entry>>) -> u32 {
        entry.map_or(0, |e| e.link.display_count() as u32)
    }

    pub fn display_len(entry: Option<Arc<Entry>>, idx: u32) -> u32 {
        entry.map_or(0, |e| e.link.display_len(idx as usize) as u32)
    }

    /// # Safety
    /// `dst` must be null or writable for `cap` `f64` elements.
    pub unsafe fn read_display(
        entry: Option<Arc<Entry>>,
        idx: u32,
        dst: *mut f64,
        cap: u32,
    ) -> u32 {
        if dst.is_null() {
            return 0;
        }
        let dst = unsafe { std::slice::from_raw_parts_mut(dst, cap as usize) };
        entry.map_or(0, |e| e.link.read_display(idx as usize, dst) as u32)
    }

    /// # Safety
    /// `w` and `h` must be null or valid for `u32` writes.
    pub unsafe fn render_size(entry: Option<Arc<Entry>>, w: *mut u32, h: *mut u32) -> bool {
        match entry.and_then(|e| e.render()) {
            Some((fw, fh)) => {
                if !w.is_null() {
                    unsafe { *w = fw };
                }
                if !h.is_null() {
                    unsafe { *h = fh };
                }
                true
            }
            None => false,
        }
    }

    /// # Safety
    /// `dst` must be null or writable for `cap` bytes; `out_w`/`out_h` must be null or writable.
    pub unsafe fn render_rgba(
        entry: Option<Arc<Entry>>,
        scale: f64,
        dst: *mut u8,
        cap: u32,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> u32 {
        let Some(entry) = entry else {
            return 0;
        };
        let slice = if dst.is_null() || cap == 0 {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts_mut(dst, cap as usize) })
        };
        match entry.render_rgba(scale, slice) {
            Some((w, h, len)) => {
                if !out_w.is_null() {
                    unsafe { *out_w = w };
                }
                if !out_h.is_null() {
                    unsafe { *out_h = h };
                }
                len as u32
            }
            None => 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn mouse(
        entry: Option<Arc<Entry>>,
        mods: u32,
        x: i32,
        y: i32,
        buttons: u32,
        wheel: f64,
        hwheel: f64,
    ) -> bool {
        entry.is_some_and(|e| e.mouse(mods, x, y, buttons, wheel, hwheel))
    }

    /// # Safety
    /// `kind`, `param`, and `value` must be null or valid for single writes.
    pub unsafe fn pop_gesture(
        entry: Option<Arc<Entry>>,
        kind: *mut u32,
        param: *mut u32,
        value: *mut f64,
    ) -> bool {
        match entry.and_then(|e| e.pop_gesture()) {
            Some((k, p, v)) if !kind.is_null() && !param.is_null() && !value.is_null() => {
                unsafe {
                    *kind = k;
                    *param = p;
                    *value = v;
                }
                true
            }
            _ => false,
        }
    }
}

/// Defines the `gedk_fx_dev_telemetry_*` C exports in a dev-hosted plug-in binary.
#[macro_export]
macro_rules! export_dev_telemetry {
    () => {
        #[doc(hidden)]
        mod __gedk_fx_dev_telemetry {
            use $crate::dev_telemetry as dt;

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_dev_telemetry_abi_version() -> u32 {
                dt::ABI_VERSION
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_dev_telemetry_latest_instance_id() -> u64 {
                dt::latest_instance_id()
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_dev_telemetry_descriptor_json(
                id: u64,
                dst: *mut u8,
                cap: u32,
            ) -> u32 {
                unsafe { dt::c_abi::copy_descriptor_json(dt::entry_by_id(id), dst, cap) }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_dev_telemetry_plain_to_normalized(
                id: u64,
                param_index: u32,
                plain: f64,
                out_normalized: *mut f64,
            ) -> bool {
                unsafe {
                    dt::c_abi::write_plain_to_normalized(
                        dt::entry_by_id(id),
                        param_index,
                        plain,
                        out_normalized,
                    )
                }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_dev_telemetry_normalized_to_plain(
                id: u64,
                param_index: u32,
                normalized: f64,
                out_plain: *mut f64,
            ) -> bool {
                unsafe {
                    dt::c_abi::write_normalized_to_plain(
                        dt::entry_by_id(id),
                        param_index,
                        normalized,
                        out_plain,
                    )
                }
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_dev_telemetry_probe_count(id: u64) -> u32 {
                dt::c_abi::probe_count(dt::entry_by_id(id))
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_dev_telemetry_probe_value(
                id: u64,
                idx: u32,
                out: *mut f64,
            ) -> bool {
                unsafe { dt::c_abi::write_probe_value(dt::entry_by_id(id), idx, out) }
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_dev_telemetry_display_count(id: u64) -> u32 {
                dt::c_abi::display_count(dt::entry_by_id(id))
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_dev_telemetry_display_len(id: u64, idx: u32) -> u32 {
                dt::c_abi::display_len(dt::entry_by_id(id), idx)
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_dev_telemetry_display_read(
                id: u64,
                idx: u32,
                dst: *mut f64,
                cap: u32,
            ) -> u32 {
                unsafe { dt::c_abi::read_display(dt::entry_by_id(id), idx, dst, cap) }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_dev_telemetry_render_rgba(
                id: u64,
                scale: f64,
                dst: *mut u8,
                cap: u32,
                out_w: *mut u32,
                out_h: *mut u32,
            ) -> u32 {
                unsafe {
                    dt::c_abi::render_rgba(dt::entry_by_id(id), scale, dst, cap, out_w, out_h)
                }
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::new_link;
    use crate::testing::MonoSpec;

    #[test]
    fn register_spec_records_real_effect_metadata_instead_of_empty_stub() {
        let link = new_link::<MonoSpec>();
        link.set_meter_from_dsp(0, 0.75);
        let _reg = register_spec::<MonoSpec>(link);
        let id = latest_instance_id();
        let entry = entry_by_id(id).expect("registered instance");
        let json = std::str::from_utf8(entry.descriptor_json()).expect("utf8 json");
        assert!(
            json.contains("\"meters\":[{\"index\":0,\"name\":\"level\",\"label\":\"level\"}]"),
            "expected real meter metadata in descriptor JSON: {json}"
        );
        assert!(
            json.contains("\"displays\":[{\"index\":0,\"name\":\"scope\",\"length\":5}]"),
            "expected real display metadata in descriptor JSON: {json}"
        );
        assert!(
            json.contains("\"ui\":{\"width\":100,\"height\":50}"),
            "expected UI size in descriptor JSON: {json}"
        );

        let mut probe = 0.0;
        assert!(unsafe { c_abi::write_probe_value(Some(entry.clone()), 0, &mut probe) });
        assert_eq!(probe, 0.75);
        assert_eq!(c_abi::probe_count(Some(entry.clone())), 1);
        assert_eq!(c_abi::display_count(Some(entry.clone())), 1);
        assert_eq!(c_abi::display_len(Some(entry), 0), 5);
    }
}
