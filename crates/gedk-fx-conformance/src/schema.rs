//! Deserialization types matching `spec/conformance.md` (`schemaVersion: 1`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuiteIndex {
    pub schema_version: u32,
    pub spec_version: String,
    pub suites: SuiteFiles,
}

#[derive(Debug, Deserialize)]
pub struct SuiteFiles {
    pub diagnostics: String,
    pub descriptors: String,
    pub behavioral: String,
}

#[derive(Debug, Deserialize)]
pub struct DiagnosticsSuite {
    pub cases: Vec<DiagnosticCase>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticCase {
    pub id: String,
    pub capability: String,
    #[serde(default = "default_target")]
    pub target: String,
    pub entry: String,
    pub modules: BTreeMap<String, String>,
    pub expected_severity: String,
    pub expected_codes: Vec<String>,
}

fn default_target() -> String {
    "any".to_string()
}

#[derive(Debug, Deserialize)]
pub struct DescriptorsSuite {
    pub cases: Vec<DescriptorCase>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DescriptorCase {
    pub id: String,
    pub capability: String,
    pub entry: String,
    pub modules: BTreeMap<String, String>,
    pub expected: ExpectedDescriptor,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedDescriptor {
    pub name: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    #[serde(default)]
    pub gfx_size: Option<[u32; 2]>,
    #[serde(default)]
    pub panel_sizes: Option<ExpectedPanelSizes>,
    #[serde(default)]
    pub params: Vec<ExpectedParam>,
    #[serde(default)]
    pub persisted_states: Vec<ExpectedPersistedState>,
    #[serde(default)]
    pub meters: Vec<ExpectedMeter>,
    #[serde(default)]
    pub display_buffers: Vec<ExpectedDisplayBuffer>,
}

#[derive(Debug, Deserialize)]
pub struct ExpectedPanelSizes {
    pub sm: [u32; 2],
    pub md: [u32; 2],
    pub lg: [u32; 2],
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedParam {
    pub id: String,
    pub wire_id: u32,
    pub group: String,
    pub name: String,
    pub unit: Option<String>,
    pub default: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Debug, Deserialize)]
pub struct ExpectedPersistedState {
    pub key: String,
    pub kind: String,
}

#[derive(Debug, Deserialize)]
pub struct ExpectedMeter {
    pub name: String,
    pub min: f64,
    pub max: f64,
}

#[derive(Debug, Deserialize)]
pub struct ExpectedDisplayBuffer {
    pub name: String,
    pub length: u64,
}

#[derive(Debug, Deserialize)]
pub struct BehavioralManifest {
    #[serde(default)]
    pub includes: Vec<String>,
    #[serde(default)]
    pub cases: Vec<BehavioralCase>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BehavioralCase {
    pub id: String,
    pub capability: String,
    pub entry: String,
    pub modules: BTreeMap<String, String>,
    pub sample_rate: f64,
    #[serde(default)]
    pub sample_rates: Vec<f64>,
    #[serde(default)]
    pub params: BTreeMap<String, SpecialFloat>,
    #[serde(default)]
    pub param_script: Vec<ParamScriptEntry>,
    #[serde(default)]
    pub inputs: Option<Vec<Vec<f64>>>,
    #[serde(default)]
    pub stimulus: Option<StimulusSpec>,
    #[serde(default)]
    pub midi_in: Vec<MidiEventSpec>,
    #[serde(default)]
    pub expected_outputs: Option<Vec<Vec<f64>>>,
    #[serde(default)]
    pub expected_properties: Option<Vec<ChannelProperties>>,
    #[serde(default)]
    pub expected_midi_out: Option<Vec<MidiEventSpec>>,
    #[serde(default)]
    pub expected_report: Option<ExpectedReport>,
    #[serde(default = "default_tolerance")]
    pub tolerance: f64,
}

fn default_tolerance() -> f64 {
    1e-9
}

#[derive(Debug, Clone, Copy)]
pub struct SpecialFloat(pub f64);

impl<'de> Deserialize<'de> for SpecialFloat {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(deserializer)?;
        match v {
            serde_json::Value::Number(n) => n
                .as_f64()
                .map(SpecialFloat)
                .ok_or_else(|| serde::de::Error::custom("number out of f64 range")),
            serde_json::Value::String(s) => match s.as_str() {
                "NaN" => Ok(SpecialFloat(f64::NAN)),
                "Infinity" | "+Infinity" => Ok(SpecialFloat(f64::INFINITY)),
                "-Infinity" => Ok(SpecialFloat(f64::NEG_INFINITY)),
                other => Err(serde::de::Error::custom(format!(
                    "unsupported special float string `{other}`"
                ))),
            },
            other => Err(serde::de::Error::custom(format!(
                "expected number or special float string, got {other}"
            ))),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ParamScriptEntry {
    pub frame: usize,
    pub param: String,
    pub value: SpecialFloat,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StimulusSpec {
    pub frames: Option<usize>,
    pub duration_ms: Option<f64>,
    pub channels: Vec<ChannelGenerator>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChannelGenerator {
    Silence,
    Impulse {
        #[serde(default = "default_one")]
        amplitude: f64,
        #[serde(default)]
        offset: usize,
    },
    Step {
        #[serde(default = "default_one")]
        amplitude: f64,
        #[serde(default)]
        offset: usize,
    },
    Sine {
        #[serde(rename = "freqHz")]
        freq_hz: f64,
        #[serde(default = "default_one")]
        amplitude: f64,
        #[serde(rename = "phaseRad", default)]
        phase_rad: f64,
    },
    Noise {
        #[serde(default = "default_seed")]
        seed: i64,
        #[serde(default = "default_one")]
        amplitude: f64,
    },
}

fn default_one() -> f64 {
    1.0
}

fn default_seed() -> i64 {
    12345
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MidiEventSpec {
    pub offset: u32,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedReport {
    pub latency_samples: Option<f64>,
    pub tail_samples: Option<f64>,
    pub gain_reduction_db: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelProperties {
    pub all_finite: Option<bool>,
    pub peak_abs_max: Option<f64>,
    pub rms: Option<RmsProp>,
    pub dc_abs_max: Option<f64>,
    pub fundamental_hz: Option<FundamentalProp>,
    pub silent_after: Option<SilentAfterProp>,
    pub matches_channel: Option<MatchesChannelProp>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RmsProp {
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub start_frame: Option<usize>,
    pub end_frame: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FundamentalProp {
    pub target_hz: f64,
    pub cents_tolerance: f64,
    pub start_frame: Option<usize>,
    pub skip_ms: Option<f64>,
    pub end_frame: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SilentAfterProp {
    pub frame: Option<usize>,
    pub ms: Option<f64>,
    pub threshold: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchesChannelProp {
    pub channel: usize,
    pub tolerance: f64,
}

pub struct LoadedSuites {
    pub index: SuiteIndex,
    pub diagnostics: Vec<DiagnosticCase>,
    pub descriptors: Vec<DescriptorCase>,
    pub behavioral: Vec<BehavioralCase>,
}

pub fn load_suites(dir: &Path) -> Result<LoadedSuites, String> {
    let index_text = fs::read_to_string(dir.join("index.json"))
        .map_err(|e| format!("failed to read index.json: {e}"))?;
    let index: SuiteIndex =
        serde_json::from_str(&index_text).map_err(|e| format!("invalid index.json: {e}"))?;

    let diag_text = fs::read_to_string(dir.join(&index.suites.diagnostics))
        .map_err(|e| format!("failed to read {}: {e}", index.suites.diagnostics))?;
    let diag: DiagnosticsSuite = serde_json::from_str(&diag_text)
        .map_err(|e| format!("invalid {}: {e}", index.suites.diagnostics))?;

    let desc_text = fs::read_to_string(dir.join(&index.suites.descriptors))
        .map_err(|e| format!("failed to read {}: {e}", index.suites.descriptors))?;
    let desc: DescriptorsSuite = serde_json::from_str(&desc_text)
        .map_err(|e| format!("invalid {}: {e}", index.suites.descriptors))?;

    let beh_text = fs::read_to_string(dir.join(&index.suites.behavioral))
        .map_err(|e| format!("failed to read {}: {e}", index.suites.behavioral))?;
    let beh_root: BehavioralManifest = serde_json::from_str(&beh_text)
        .map_err(|e| format!("invalid {}: {e}", index.suites.behavioral))?;

    let mut behavioral = beh_root.cases;
    for inc in &beh_root.includes {
        let shard_text = fs::read_to_string(dir.join(inc))
            .map_err(|e| format!("failed to read shard {inc}: {e}"))?;
        let shard: BehavioralManifest =
            serde_json::from_str(&shard_text).map_err(|e| format!("invalid shard {inc}: {e}"))?;
        behavioral.extend(shard.cases);
    }

    // Verify unique IDs across behavioral shards per spec/conformance.md.
    let mut seen = std::collections::HashSet::new();
    for c in &behavioral {
        if !seen.insert(c.id.as_str()) {
            return Err(format!("duplicate behavioral case id `{}`", c.id));
        }
    }

    Ok(LoadedSuites {
        index,
        diagnostics: diag.cases,
        descriptors: desc.cases,
        behavioral,
    })
}
