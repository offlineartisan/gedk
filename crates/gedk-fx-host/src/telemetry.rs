//! Opt-in dev telemetry ABI client and compact binary WebSocket wire framing.

use std::ffi::CStr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use libloading::Library;
use serde::{Deserialize, Serialize};

use crate::error::HostError;
use crate::plugin::LoadedPlugin;
use crate::types::{IoMetrics, PluginFormat};

/// Supported dev telemetry C ABI version.
pub const DEV_TELEMETRY_ABI_VERSION: u32 = 1;

/// Magic bytes prefixing every binary WebSocket telemetry frame.
pub const TELEMETRY_MAGIC: [u8; 4] = *b"GEDK";
/// Wire format version for binary WebSocket telemetry frames.
pub const TELEMETRY_WIRE_VERSION: u8 = 1;
/// Fixed header size in bytes of one binary telemetry frame.
pub const TELEMETRY_HEADER_BYTES: usize = 64;

const FLAG_HAS_DEV_TELEMETRY: u8 = 0x01;
const FLAG_PLUGIN_LOADED: u8 = 0x02;
const FLAG_BYPASS: u8 = 0x04;
const FLAG_HAS_HOST_SCOPE: u8 = 0x08;

/// Serializes plug-in load + dev telemetry instance ID capture across threads.
static PLUGIN_LOAD_LOCK: Mutex<()> = Mutex::new(());

/// Mapping from one 1-based gedk slider to its 0-based plug-in parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SliderParamMap {
    pub slider: u32,
    pub index: usize,
    #[serde(default)]
    pub param_id: u32,
    pub param_id_str: String,
    pub name: String,
    pub kind: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub step: f64,
    pub scale: String,
    pub choices: Vec<String>,
    pub hidden: bool,
    pub unit: String,
}

/// Named Panel link meter probe descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeterProbeDescriptor {
    pub index: usize,
    pub name: String,
    pub label: String,
}

/// Named fixed-length Panel link display buffer descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayBufferDescriptor {
    pub index: usize,
    pub name: String,
    pub length: usize,
}

/// Logical Native UI panel size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiSize {
    pub width: u32,
    pub height: u32,
}

/// Metadata exported by a dev-hosted `gedk-fx` plug-in bundle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DevTelemetryDescriptor {
    pub abi_version: u32,
    pub sliders: Vec<SliderParamMap>,
    pub meters: Vec<MeterProbeDescriptor>,
    pub displays: Vec<DisplayBufferDescriptor>,
    pub ui: Option<UiSize>,
    pub has_serialize: bool,
    pub latency_samples: u32,
    pub tail_samples: u32,
}

/// Offscreen RGBA8 frame rendered by a plug-in's compiled Native UI runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeUiRgbaFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

type FnAbiVersion = extern "C" fn() -> u32;
type FnLatestInstanceId = extern "C" fn() -> u64;
type FnDescriptorJson = unsafe extern "C" fn(u64, *mut u8, u32) -> u32;
type FnPlainToNorm = unsafe extern "C" fn(u64, u32, f64, *mut f64) -> bool;
type FnNormToPlain = unsafe extern "C" fn(u64, u32, f64, *mut f64) -> bool;
type FnProbeValue = unsafe extern "C" fn(u64, u32, *mut f64) -> bool;
type FnDisplayRead = unsafe extern "C" fn(u64, u32, *mut f64, u32) -> u32;
type FnRenderRgba = unsafe extern "C" fn(u64, f64, *mut u8, u32, *mut u32, *mut u32) -> u32;

/// Lock-free reader bound to one live plug-in instance's opt-in dev telemetry ABI.
pub struct DevTelemetryReader {
    _library: Arc<Library>,
    instance_id: u64,
    descriptor: DevTelemetryDescriptor,
    plain_to_normalized: FnPlainToNorm,
    normalized_to_plain: FnNormToPlain,
    probe_value: FnProbeValue,
    display_read: FnDisplayRead,
    render_rgba: FnRenderRgba,
}

// SAFETY: The library stays loaded via `_library` and all C ABI entry points are thread-safe.
unsafe impl Send for DevTelemetryReader {}
unsafe impl Sync for DevTelemetryReader {}

/// Loads a plug-in bundle and captures its dev telemetry reader atomically if present.
pub fn load_plugin_with_telemetry(
    path: &Path,
    format: Option<PluginFormat>,
) -> Result<(LoadedPlugin, Option<DevTelemetryReader>), HostError> {
    let _guard = PLUGIN_LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let plugin = match format {
        Some(fmt) => LoadedPlugin::load_with_format(path, fmt)?,
        None => LoadedPlugin::load(path)?,
    };
    let reader = DevTelemetryReader::probe(&plugin);
    Ok((plugin, reader))
}

unsafe fn lookup_fn<T: Copy>(plugin: &LoadedPlugin, name: &CStr) -> Option<T> {
    let ptr = plugin.lookup_symbol(name)?;
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

impl DevTelemetryReader {
    /// Probes `plugin` for the opt-in `gedk_fx_dev_telemetry_*` C ABI.
    ///
    /// Returns `None` for production `gedk-fx` bundles and external third-party bundles.
    pub fn probe(plugin: &LoadedPlugin) -> Option<Self> {
        let abi_ver: FnAbiVersion =
            unsafe { lookup_fn(plugin, c"gedk_fx_dev_telemetry_abi_version") }?;
        if abi_ver() != DEV_TELEMETRY_ABI_VERSION {
            return None;
        }
        let latest_id: FnLatestInstanceId =
            unsafe { lookup_fn(plugin, c"gedk_fx_dev_telemetry_latest_instance_id") }?;
        let descriptor_json: FnDescriptorJson =
            unsafe { lookup_fn(plugin, c"gedk_fx_dev_telemetry_descriptor_json") }?;
        let plain_to_normalized: FnPlainToNorm =
            unsafe { lookup_fn(plugin, c"gedk_fx_dev_telemetry_plain_to_normalized") }?;
        let normalized_to_plain: FnNormToPlain =
            unsafe { lookup_fn(plugin, c"gedk_fx_dev_telemetry_normalized_to_plain") }?;
        let probe_value: FnProbeValue =
            unsafe { lookup_fn(plugin, c"gedk_fx_dev_telemetry_probe_value") }?;
        let display_read: FnDisplayRead =
            unsafe { lookup_fn(plugin, c"gedk_fx_dev_telemetry_display_read") }?;
        let render_rgba: FnRenderRgba =
            unsafe { lookup_fn(plugin, c"gedk_fx_dev_telemetry_render_rgba") }?;

        let instance_id = latest_id();
        if instance_id == 0 {
            return None;
        }
        let needed = unsafe { descriptor_json(instance_id, std::ptr::null_mut(), 0) } as usize;
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed];
        let written =
            unsafe { descriptor_json(instance_id, buf.as_mut_ptr(), needed as u32) } as usize;
        if written != needed {
            return None;
        }
        let mut descriptor: DevTelemetryDescriptor = serde_json::from_slice(&buf).ok()?;
        let params = plugin.parameters();
        for slider in &mut descriptor.sliders {
            slider.param_id = params
                .get(slider.index)
                .map_or(slider.index as u32, |p| p.id);
        }

        Some(Self {
            _library: plugin.library_arc(),
            instance_id,
            descriptor,
            plain_to_normalized,
            normalized_to_plain,
            probe_value,
            display_read,
            render_rgba,
        })
    }

    pub fn descriptor(&self) -> &DevTelemetryDescriptor {
        &self.descriptor
    }

    pub fn slider_for_index(&self, index: usize) -> Option<&SliderParamMap> {
        self.descriptor.sliders.iter().find(|s| s.index == index)
    }

    pub fn slider_for_number(&self, slider: u32) -> Option<&SliderParamMap> {
        self.descriptor.sliders.iter().find(|s| s.slider == slider)
    }

    pub fn plain_to_normalized(&self, param_index: usize, plain: f64) -> Option<f64> {
        let mut out = 0.0;
        let ok = unsafe {
            (self.plain_to_normalized)(self.instance_id, param_index as u32, plain, &mut out)
        };
        ok.then_some(out)
    }

    pub fn normalized_to_plain(&self, param_index: usize, normalized: f64) -> Option<f64> {
        let mut out = 0.0;
        let ok = unsafe {
            (self.normalized_to_plain)(self.instance_id, param_index as u32, normalized, &mut out)
        };
        ok.then_some(out)
    }

    /// Reads all named Panel link meter probes lock-free into `out`.
    pub fn read_meters(&self, out: &mut Vec<f32>) {
        out.clear();
        out.reserve(self.descriptor.meters.len());
        for meter in &self.descriptor.meters {
            let mut value = 0.0;
            let ok =
                unsafe { (self.probe_value)(self.instance_id, meter.index as u32, &mut value) };
            out.push(if ok { value as f32 } else { 0.0 });
        }
    }

    /// Reads all named triple-buffered display buffers lock-free into `out`.
    pub fn read_displays(&self, scratch: &mut Vec<f64>, out: &mut Vec<Vec<f32>>) {
        out.resize_with(self.descriptor.displays.len(), Vec::new);
        for (slot, desc) in out.iter_mut().zip(&self.descriptor.displays) {
            scratch.resize(desc.length, 0.0);
            let n = unsafe {
                (self.display_read)(
                    self.instance_id,
                    desc.index as u32,
                    scratch.as_mut_ptr(),
                    desc.length as u32,
                )
            } as usize;
            slot.clear();
            slot.reserve(n);
            for &v in &scratch[..n] {
                slot.push(v as f32);
            }
        }
    }

    /// Renders one offscreen RGBA8 frame into `pixels` and returns its size.
    ///
    /// Once `pixels` holds a frame of the current size, each call renders exactly once,
    /// so timing this call measures one frame. [`Self::render_rgba`] renders twice,
    /// once to learn the size.
    pub fn render_rgba_into(&self, scale: f64, pixels: &mut Vec<u8>) -> Option<(u32, u32)> {
        for _ in 0..2 {
            let (mut w, mut h) = (0u32, 0u32);
            let needed = unsafe {
                (self.render_rgba)(
                    self.instance_id,
                    scale,
                    pixels.as_mut_ptr(),
                    pixels.len() as u32,
                    &mut w,
                    &mut h,
                )
            } as usize;
            if needed == 0 || w == 0 || h == 0 || needed != (w as usize) * (h as usize) * 4 {
                return None;
            }
            if needed <= pixels.len() {
                pixels.truncate(needed);
                return Some((w, h));
            }
            pixels.resize(needed, 0);
        }
        None
    }

    /// Renders an offscreen RGBA8 frame from the compiled Native UI runtime.
    pub fn render_rgba(&self, scale: f64) -> Option<NativeUiRgbaFrame> {
        let (mut w, mut h) = (0u32, 0u32);
        let needed = unsafe {
            (self.render_rgba)(
                self.instance_id,
                scale,
                std::ptr::null_mut(),
                0,
                &mut w,
                &mut h,
            )
        } as usize;
        if needed == 0 || w == 0 || h == 0 {
            return None;
        }
        let mut pixels = vec![0u8; needed];
        let written = unsafe {
            (self.render_rgba)(
                self.instance_id,
                scale,
                pixels.as_mut_ptr(),
                needed as u32,
                &mut w,
                &mut h,
            )
        } as usize;
        if written == 0 || written != (w as usize) * (h as usize) * 4 {
            return None;
        }
        pixels.truncate(written);
        Some(NativeUiRgbaFrame {
            width: w,
            height: h,
            pixels,
        })
    }
}

/// Decoded binary WebSocket telemetry frame.
///
/// Wire layout (all integers and floats little-endian):
/// - `0..4`: magic `b"GEDK"`
/// - `4`: version (`1`)
/// - `5`: flags (`0x01` dev telemetry, `0x02` plug-in loaded, `0x04` bypass, `0x08` host output scope)
/// - `6..8`: reserved (`0`)
/// - `8..16`: sequence (`u64`)
/// - `16..24`: `frames_processed` (`u64`)
/// - `24..32`: `input_peak[0..2]` (`[f32; 2]`)
/// - `32..40`: `input_rms[0..2]` (`[f32; 2]`)
/// - `40..48`: `output_peak[0..2]` (`[f32; 2]`)
/// - `48..56`: `output_rms[0..2]` (`[f32; 2]`)
/// - `56..60`: `meter_count` (`u32`)
/// - `60..64`: `display_count` (`u32`)
/// - body: `meter_count * f32`, followed by `display_count` records of `(len: u32, len * f32)`,
///   and optionally `(scope_len: u32, scope_len * f32)` when `0x08` is set.
#[derive(Debug, Clone, PartialEq)]
pub struct TelemetryFrame {
    pub sequence: u64,
    pub frames_processed: u64,
    pub has_dev_telemetry: bool,
    pub plugin_loaded: bool,
    pub bypass: bool,
    pub input_peak: [f32; 2],
    pub input_rms: [f32; 2],
    pub output_peak: [f32; 2],
    pub output_rms: [f32; 2],
    pub meters: Vec<f32>,
    pub displays: Vec<Vec<f32>>,
    pub output_scope: Vec<f32>,
}

impl TelemetryFrame {
    pub fn from_snapshot(
        sequence: u64,
        metrics: IoMetrics,
        has_dev_telemetry: bool,
        plugin_loaded: bool,
        bypass: bool,
        meters: Vec<f32>,
        displays: Vec<Vec<f32>>,
    ) -> Self {
        Self {
            sequence,
            frames_processed: metrics.frames_processed,
            has_dev_telemetry,
            plugin_loaded,
            bypass,
            input_peak: metrics.input_peak,
            input_rms: metrics.input_rms,
            output_peak: metrics.output_peak,
            output_rms: metrics.output_rms,
            meters,
            displays,
            output_scope: Vec::new(),
        }
    }

    /// Attaches a host-side mono output waveform slice to this telemetry frame.
    pub fn with_output_scope(mut self, output_scope: Vec<f32>) -> Self {
        self.output_scope = output_scope;
        self
    }

    pub fn encode_binary(&self) -> Vec<u8> {
        let display_bytes: usize = self.displays.iter().map(|d| 4 + d.len() * 4).sum();
        let scope_bytes = if self.output_scope.is_empty() {
            0
        } else {
            4 + self.output_scope.len() * 4
        };
        let total = TELEMETRY_HEADER_BYTES + self.meters.len() * 4 + display_bytes + scope_bytes;
        let mut out = Vec::with_capacity(total);

        let mut flags = 0u8;
        if self.has_dev_telemetry {
            flags |= FLAG_HAS_DEV_TELEMETRY;
        }
        if self.plugin_loaded {
            flags |= FLAG_PLUGIN_LOADED;
        }
        if self.bypass {
            flags |= FLAG_BYPASS;
        }
        if !self.output_scope.is_empty() {
            flags |= FLAG_HAS_HOST_SCOPE;
        }

        out.extend_from_slice(&TELEMETRY_MAGIC);
        out.push(TELEMETRY_WIRE_VERSION);
        out.push(flags);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&self.sequence.to_le_bytes());
        out.extend_from_slice(&self.frames_processed.to_le_bytes());
        for v in self.input_peak {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.input_rms {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.output_peak {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.output_rms {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&(self.meters.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.displays.len() as u32).to_le_bytes());

        for &m in &self.meters {
            out.extend_from_slice(&m.to_le_bytes());
        }
        for display in &self.displays {
            out.extend_from_slice(&(display.len() as u32).to_le_bytes());
            for &sample in display {
                out.extend_from_slice(&sample.to_le_bytes());
            }
        }
        if !self.output_scope.is_empty() {
            out.extend_from_slice(&(self.output_scope.len() as u32).to_le_bytes());
            for &sample in &self.output_scope {
                out.extend_from_slice(&sample.to_le_bytes());
            }
        }
        out
    }

    pub fn decode_binary(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < TELEMETRY_HEADER_BYTES {
            return Err("telemetry frame shorter than 64-byte header".into());
        }
        if bytes[0..4] != TELEMETRY_MAGIC {
            return Err("invalid telemetry magic".into());
        }
        if bytes[4] != TELEMETRY_WIRE_VERSION {
            return Err(format!("unsupported telemetry wire version {}", bytes[4]));
        }
        let flags = bytes[5];
        let sequence = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
        let frames_processed = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
        let read_pair = |off: usize| -> [f32; 2] {
            [
                f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()),
                f32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap()),
            ]
        };
        let input_peak = read_pair(24);
        let input_rms = read_pair(32);
        let output_peak = read_pair(40);
        let output_rms = read_pair(48);
        let meter_count = u32::from_le_bytes(bytes[56..60].try_into().unwrap()) as usize;
        let display_count = u32::from_le_bytes(bytes[60..64].try_into().unwrap()) as usize;

        let mut pos = TELEMETRY_HEADER_BYTES;
        let meters_end = pos
            .checked_add(meter_count.saturating_mul(4))
            .ok_or("meter length overflow")?;
        if meters_end > bytes.len() {
            return Err("truncated telemetry meter slice".into());
        }
        let mut meters = Vec::with_capacity(meter_count);
        for chunk in bytes[pos..meters_end].chunks_exact(4) {
            meters.push(f32::from_le_bytes(chunk.try_into().unwrap()));
        }
        pos = meters_end;

        let mut displays = Vec::with_capacity(display_count);
        for _ in 0..display_count {
            if pos + 4 > bytes.len() {
                return Err("truncated display buffer header".into());
            }
            let len = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;
            let end = pos
                .checked_add(len.saturating_mul(4))
                .ok_or("display length overflow")?;
            if end > bytes.len() {
                return Err("truncated display buffer payload".into());
            }
            let mut slice = Vec::with_capacity(len);
            for chunk in bytes[pos..end].chunks_exact(4) {
                slice.push(f32::from_le_bytes(chunk.try_into().unwrap()));
            }
            displays.push(slice);
            pos = end;
        }

        let mut output_scope = Vec::new();
        if (flags & FLAG_HAS_HOST_SCOPE) != 0 {
            if pos + 4 > bytes.len() {
                return Err("truncated host scope header".into());
            }
            let len = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;
            let end = pos
                .checked_add(len.saturating_mul(4))
                .ok_or("host scope length overflow")?;
            if end > bytes.len() {
                return Err("truncated host scope payload".into());
            }
            output_scope.reserve(len);
            for chunk in bytes[pos..end].chunks_exact(4) {
                output_scope.push(f32::from_le_bytes(chunk.try_into().unwrap()));
            }
        }

        Ok(Self {
            sequence,
            frames_processed,
            has_dev_telemetry: (flags & FLAG_HAS_DEV_TELEMETRY) != 0,
            plugin_loaded: (flags & FLAG_PLUGIN_LOADED) != 0,
            bypass: (flags & FLAG_BYPASS) != 0,
            input_peak,
            input_rms,
            output_peak,
            output_rms,
            meters,
            displays,
            output_scope,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct SharedTelemetryFixture {
        version: u8,
        bytes_hex: String,
        expected: ExpectedTelemetryFrame,
        truncation_lengths: TruncationLengths,
    }

    #[derive(Deserialize)]
    struct ExpectedTelemetryFrame {
        sequence: u64,
        frames_processed: u64,
        has_dev_telemetry: bool,
        plugin_loaded: bool,
        bypass: bool,
        input_peak: [f32; 2],
        input_rms: [f32; 2],
        output_peak: [f32; 2],
        output_rms: [f32; 2],
        meters: Vec<f32>,
        displays: Vec<Vec<f32>>,
        output_scope: Vec<f32>,
    }

    #[derive(Deserialize)]
    struct TruncationLengths {
        header: usize,
        meters: usize,
        display_header: usize,
        display_payload: usize,
        scope_header: usize,
        scope_payload: usize,
    }

    fn decode_hex(hex: &str) -> Vec<u8> {
        assert!(hex.len().is_multiple_of(2));
        hex.as_bytes()
            .chunks_exact(2)
            .map(|pair| {
                let s = std::str::from_utf8(pair).unwrap();
                u8::from_str_radix(s, 16).unwrap()
            })
            .collect()
    }

    fn load_shared_fixture() -> (SharedTelemetryFixture, Vec<u8>, TelemetryFrame) {
        let fixture: SharedTelemetryFixture =
            serde_json::from_str(include_str!("../fixtures/telemetry_frame_v1.json"))
                .expect("parse shared telemetry fixture");
        let bytes = decode_hex(&fixture.bytes_hex);
        let frame = TelemetryFrame {
            sequence: fixture.expected.sequence,
            frames_processed: fixture.expected.frames_processed,
            has_dev_telemetry: fixture.expected.has_dev_telemetry,
            plugin_loaded: fixture.expected.plugin_loaded,
            bypass: fixture.expected.bypass,
            input_peak: fixture.expected.input_peak,
            input_rms: fixture.expected.input_rms,
            output_peak: fixture.expected.output_peak,
            output_rms: fixture.expected.output_rms,
            meters: fixture.expected.meters.clone(),
            displays: fixture.expected.displays.clone(),
            output_scope: fixture.expected.output_scope.clone(),
        };
        (fixture, bytes, frame)
    }

    #[test]
    fn binary_telemetry_matches_shared_wire_fixture() {
        let (fixture, bytes, expected) = load_shared_fixture();
        assert_eq!(fixture.version, TELEMETRY_WIRE_VERSION);
        assert!(expected.sequence > u64::from(u32::MAX));
        assert!(expected.frames_processed > u64::from(u32::MAX));

        let encoded = expected.encode_binary();
        assert_eq!(
            encoded, bytes,
            "Rust encoder must match the shared wire fixture byte-for-byte"
        );

        let decoded = TelemetryFrame::decode_binary(&bytes).expect("decode shared fixture");
        assert_eq!(decoded, expected);
    }

    #[test]
    fn binary_telemetry_rejects_bad_magic_version_and_section_truncation() {
        let (fixture, bytes, _) = load_shared_fixture();

        // Bad magic.
        let mut bad_magic = bytes.clone();
        bad_magic[0] = b'X';
        assert!(TelemetryFrame::decode_binary(&bad_magic).is_err());

        // Unsupported wire versions.
        for bad_ver in [0u8, TELEMETRY_WIRE_VERSION + 1, 255] {
            let mut bad_version = bytes.clone();
            bad_version[4] = bad_ver;
            let err = TelemetryFrame::decode_binary(&bad_version)
                .expect_err("unsupported version must fail");
            assert!(err.contains("version"), "unexpected error: {err}");
        }

        // Truncation within header, meters, displays (header & payload), and scope (header & payload).
        let trunc = &fixture.truncation_lengths;
        for (label, len) in [
            ("header", trunc.header),
            ("meters", trunc.meters),
            ("display_header", trunc.display_header),
            ("display_payload", trunc.display_payload),
            ("scope_header", trunc.scope_header),
            ("scope_payload", trunc.scope_payload),
        ] {
            assert!(
                TelemetryFrame::decode_binary(&bytes[..len]).is_err(),
                "frame truncated in {label} (len={len}) must be rejected"
            );
        }
    }
}
