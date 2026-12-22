//! Formally verified IFC-26 parameter value preservation, two-pass stable slot allocator,
//! and 3-tier effect/instrument classifier.
//!
//! Ported directly from the AnTT-verified Rattle specification (`p07_verified_slots`):
//! - **Algorithm 1 (`preserve_param_values`)**: Matches parameters across structural reloads by
//!   semantic address, clamping finite surviving values strictly into `[min, max]` and
//!   initializing new, renamed, or non-finite parameters to `default` clamped into `[min, max]`.
//! - **Two-Pass Stable Slot Allocator (`StableSlotTable::reconstruct`)**: Maintains four
//!   invariants across arbitrary structural mutations (reorders, insertions, deletions, renames,
//!   and `> K` parameter counts):
//!   1. **Slot Preservation**: Every previously bound address surviving in `new_params` keeps its
//!      exact immutable slot index `s` and updates its `param_index`.
//!   2. **Slot Injectivity**: No two distinct occupied slots ever bind the same address.
//!   3. **Valid Indices**: Every occupied slot points to `param_index < new_params.len()` whose
//!      descriptor matches the slot's address.
//!   4. **Deterministic Truncation**: Every unique parameter in `new_params` is either bound in a
//!      slot or all `K` slots are occupied.
//! - **3-Tier Effect vs. Instrument Classifier (`classify_plugin_category`)**:
//!   Tier 1 explicit metadata override > Tier 2 case-insensitive filename/name keywords >
//!   Tier 3 structural input count (`num_inputs == 0` -> `Instrument`, `> 0` -> `Effect`).

use serde::{Deserialize, Serialize};

use crate::limits::hash_param_id;

/// Default fixed immutable automation slot count (`K = 12`, IFC-26 §4.2).
pub const DEFAULT_STABLE_SLOTS: usize = 12;

/// Descriptor of a single parameter for IFC-26 value preservation and stable slot allocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamSlotDescriptor {
    pub address: String,
    pub wire_id: u32,
    pub min: f64,
    pub max: f64,
    pub default: f64,
}

impl ParamSlotDescriptor {
    /// Creates a descriptor deriving its 31-bit wire ID via [`crate::limits::hash_param_id`].
    pub fn new(address: impl Into<String>, min: f64, max: f64, default: f64) -> Self {
        let address = address.into();
        let wire_id = hash_param_id(&address);
        Self {
            address,
            wire_id,
            min,
            max,
            default,
        }
    }

    /// Creates a descriptor with an explicit wire ID (e.g., host-exposed CLAP or VST3 param ID).
    pub fn with_wire_id(
        address: impl Into<String>,
        wire_id: u32,
        min: f64,
        max: f64,
        default: f64,
    ) -> Self {
        Self {
            address: address.into(),
            wire_id,
            min,
            max,
            default,
        }
    }

    /// Returns `default` safely clamped to `[min, max]` without panicking on inverted or
    /// non-finite bounds.
    pub fn clamped_default(&self) -> f64 {
        clamp_f64_or_default(self.default, self.min, self.max, self.default)
    }

    /// Clamps a candidate `value` strictly into `[min, max]`, falling back to
    /// [`Self::clamped_default`] whenever `value` is non-finite (`NaN`, `±inf`).
    pub fn clamp_value(&self, value: f64) -> f64 {
        clamp_f64_or_default(value, self.min, self.max, self.default)
    }
}

/// Panic-free clamping of `value` into `[min, max]` with safe fallback for non-finite values.
fn clamp_f64_or_default(value: f64, min: f64, max: f64, default: f64) -> f64 {
    match (min.is_finite(), max.is_finite()) {
        (true, true) => {
            let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
            let fallback = if default.is_finite() {
                default.clamp(lo, hi)
            } else {
                lo
            };
            if value.is_finite() {
                value.clamp(lo, hi)
            } else {
                fallback
            }
        }
        (true, false) => {
            let fallback = if default.is_finite() {
                default.max(min)
            } else {
                min
            };
            if value.is_finite() {
                value.max(min)
            } else {
                fallback
            }
        }
        (false, true) => {
            let fallback = if default.is_finite() {
                default.min(max)
            } else {
                max
            };
            if value.is_finite() {
                value.min(max)
            } else {
                fallback
            }
        }
        (false, false) => {
            let fallback = if default.is_finite() { default } else { 0.0 };
            if value.is_finite() { value } else { fallback }
        }
    }
}

/// An occupied immutable automation slot binding a semantic address to its current DSP index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotBinding {
    pub slot: usize,
    pub address: String,
    pub wire_id: u32,
    pub param_index: usize,
}

/// Summary of slot transitions performed during one [`StableSlotTable::reconstruct`] pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotReconcileReport {
    pub preserved_slots: usize,
    pub newly_bound_slots: usize,
    pub vacated_slots: usize,
    pub truncated_count: usize,
}

/// Combined outcome of one atomic reload pass (slot reconciliation plus preserved values).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReloadResult {
    pub report: SlotReconcileReport,
    pub values: Vec<f64>,
}

/// IFC-26 Algorithm 1: Address-based parameter value preservation with clamping.
///
/// For each descriptor in `new_params`:
/// - If a matching `address` exists in `previous` and its value is finite, the value is strictly
///   clamped into `[min, max]`.
/// - If no matching `address` exists (new or renamed parameter) or the previous value is
///   non-finite (`NaN`, `±inf`), the parameter initializes to `default` clamped into `[min, max]`.
pub fn preserve_param_values(
    previous: &[(&str, f64)],
    new_params: &[ParamSlotDescriptor],
) -> Vec<f64> {
    new_params
        .iter()
        .map(|desc| {
            match previous
                .iter()
                .find(|(addr, _)| *addr == desc.address.as_str())
            {
                Some(&(_, old_val)) => desc.clamp_value(old_val),
                None => desc.clamped_default(),
            }
        })
        .collect()
}

/// Configurable-capacity immutable automation slot table implementing the AnTT-verified
/// IFC-26 Two-Pass Stable Slot Allocator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StableSlotTable {
    slots: Vec<Option<SlotBinding>>,
}

impl Default for StableSlotTable {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_STABLE_SLOTS)
    }
}

impl StableSlotTable {
    /// Creates an empty slot table with the default capacity ([`DEFAULT_STABLE_SLOTS`] = 12).
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty slot table with a configurable fixed capacity `capacity`.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            slots: vec![None; capacity],
        }
    }

    /// Returns the configured slot capacity `K`.
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Returns the raw slice of slots `0..K`.
    pub fn slots(&self) -> &[Option<SlotBinding>] {
        &self.slots
    }

    /// Returns the active binding at `slot`, if occupied.
    pub fn get(&self, slot: usize) -> Option<&SlotBinding> {
        self.slots.get(slot).and_then(Option::as_ref)
    }

    /// Returns the number of currently occupied slots.
    pub fn occupied_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    /// Returns `true` when every slot in `0..K` is empty.
    pub fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }

    /// Returns `true` when every slot in `0..K` is occupied.
    pub fn is_full(&self) -> bool {
        self.slots.iter().all(Option::is_some)
    }

    /// Vacates every slot while preserving the table's configured capacity `K`.
    pub fn clear(&mut self) {
        self.slots.fill(None);
    }

    /// Resizes the table capacity `K`, preserving existing bindings in `0..capacity.min(old_cap)`
    /// and deterministically truncating bindings at indices `>= capacity` when shrinking.
    pub fn resize_capacity(&mut self, capacity: usize) {
        self.slots.resize(capacity, None);
    }

    /// Looks up the occupied slot binding for semantic `address`, if present.
    pub fn slot_for_address(&self, address: &str) -> Option<&SlotBinding> {
        self.slots.iter().flatten().find(|b| b.address == address)
    }

    /// Looks up the occupied slot binding for `wire_id`, if present.
    pub fn slot_for_wire_id(&self, wire_id: u32) -> Option<&SlotBinding> {
        self.slots.iter().flatten().find(|b| b.wire_id == wire_id)
    }

    /// Looks up the occupied slot binding pointing to `param_index`, if present.
    pub fn slot_for_param_index(&self, param_index: usize) -> Option<&SlotBinding> {
        self.slots
            .iter()
            .flatten()
            .find(|b| b.param_index == param_index)
    }

    /// Iterates over all occupied bindings in ascending slot-index order.
    pub fn bindings(&self) -> impl Iterator<Item = &SlotBinding> {
        self.slots.iter().flatten()
    }

    /// Verifies the **Slot Injectivity** invariant: no two distinct occupied slots bind the
    /// same semantic `address`, and every occupied slot records its own index `b.slot == s`.
    pub fn is_injective(&self) -> bool {
        for (s1, slot1) in self.slots.iter().enumerate() {
            let Some(b1) = slot1 else {
                continue;
            };
            if b1.slot != s1 {
                return false;
            }
            for slot2 in &self.slots[s1 + 1..] {
                if let Some(b2) = slot2
                    && b1.address == b2.address
                {
                    return false;
                }
            }
        }
        true
    }

    /// Verifies the **Valid Indices** invariant against `params`: every occupied slot points to
    /// `b.param_index < params.len()` with `params[b.param_index].address == b.address`.
    pub fn is_valid_for(&self, params: &[ParamSlotDescriptor]) -> bool {
        self.slots.iter().enumerate().all(|(s, slot)| match slot {
            None => true,
            Some(b) => {
                b.slot == s
                    && params
                        .get(b.param_index)
                        .is_some_and(|d| d.address == b.address)
            }
        })
    }

    /// Reconstructs immutable slot bindings for `new_params` using the AnTT-verified IFC-26
    /// two-pass algorithm:
    ///
    /// - **Pass 1**: Walk existing occupied slots `0..K`. If a slot's `address` survives in
    ///   `new_params` at index `j`, keep it pinned to the exact same slot `s` and update
    ///   `param_index = j` (and `wire_id`). Otherwise vacate slot `s`.
    /// - **Pass 2**: Walk `new_params` in declaration order. Bind each address not yet bound in
    ///   Pass 1 into the lowest-index free slot `s`, deterministically truncating any excess
    ///   unique parameters once all `K` slots are occupied.
    pub fn reconstruct(&mut self, new_params: &[ParamSlotDescriptor]) -> SlotReconcileReport {
        let cap = self.slots.len();
        let mut next: Vec<Option<SlotBinding>> = vec![None; cap];
        let mut preserved_slots = 0usize;
        let mut vacated_slots = 0usize;
        let mut newly_bound_slots = 0usize;
        let mut truncated_count = 0usize;

        // Pass 1: preserve surviving addresses in their exact immutable slots.
        for (s, old_slot) in self.slots.iter().enumerate() {
            let Some(old_binding) = old_slot else {
                continue;
            };
            if next
                .iter()
                .flatten()
                .any(|b| b.address == old_binding.address)
            {
                vacated_slots += 1;
                continue;
            }
            let matched_idx = new_params
                .iter()
                .position(|d| d.address == old_binding.address && d.wire_id == old_binding.wire_id)
                .or_else(|| {
                    new_params
                        .iter()
                        .position(|d| d.address == old_binding.address)
                });
            if let Some(j) = matched_idx {
                let desc = &new_params[j];
                next[s] = Some(SlotBinding {
                    slot: s,
                    address: desc.address.clone(),
                    wire_id: desc.wire_id,
                    param_index: j,
                });
                preserved_slots += 1;
            } else {
                vacated_slots += 1;
            }
        }

        // Pass 2: bind remaining new addresses into the lowest free slots; truncate excess.
        let mut seen_truncated: Vec<&str> = Vec::new();
        for (j, desc) in new_params.iter().enumerate() {
            if next.iter().flatten().any(|b| b.address == desc.address) {
                continue;
            }
            if let Some(free_s) = next.iter().position(Option::is_none) {
                next[free_s] = Some(SlotBinding {
                    slot: free_s,
                    address: desc.address.clone(),
                    wire_id: desc.wire_id,
                    param_index: j,
                });
                newly_bound_slots += 1;
            } else if !seen_truncated.contains(&desc.address.as_str()) {
                seen_truncated.push(desc.address.as_str());
                truncated_count += 1;
            }
        }

        self.slots = next;
        SlotReconcileReport {
            preserved_slots,
            newly_bound_slots,
            vacated_slots,
            truncated_count,
        }
    }

    /// Performs an atomic reload combining Two-Pass Stable Slot Reconstruction and
    /// Algorithm 1 value preservation with clamping.
    pub fn reload(
        &mut self,
        previous_values: &[(&str, f64)],
        new_params: &[ParamSlotDescriptor],
    ) -> ReloadResult {
        let report = self.reconstruct(new_params);
        let values = preserve_param_values(previous_values, new_params);
        ReloadResult { report, values }
    }
}

/// Semantic plug-in category determined by the IFC-26 3-tier classifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginCategory {
    Effect,
    Instrument,
}

impl PluginCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Effect => "effect",
            Self::Instrument => "instrument",
        }
    }

    pub fn from_spec_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "effect" | "fx" | "audio-effect" | "audio_effect" => Some(Self::Effect),
            "instrument" | "synth" | "synthesizer" => Some(Self::Instrument),
            _ => None,
        }
    }
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Tier 2 lexical filename / plug-in name heuristic (IFC-26 §4.3).
///
/// - Effect keywords: `reverb`, `delay`, `filter`, `compress`, `phaser`, `chorus`.
/// - Instrument keywords: `synth`, `organ`, `piano`, `osc`.
pub fn classify_name_hint(file_or_plugin_name: &str) -> Option<PluginCategory> {
    const EFFECT_KEYWORDS: &[&str] = &[
        "reverb", "delay", "filter", "compress", "phaser", "chorus",
    ];
    const INSTRUMENT_KEYWORDS: &[&str] = &["synth", "organ", "piano", "osc"];

    if EFFECT_KEYWORDS
        .iter()
        .any(|kw| contains_ascii_ci(file_or_plugin_name, kw))
    {
        return Some(PluginCategory::Effect);
    }
    if INSTRUMENT_KEYWORDS
        .iter()
        .any(|kw| contains_ascii_ci(file_or_plugin_name, kw))
    {
        return Some(PluginCategory::Instrument);
    }
    None
}

/// 3-Tier Effect vs. Instrument Classifier (IFC-26 §4.3):
///
/// - **Tier 1**: Explicit metadata override always wins (e.g., vocoder with audio inputs).
/// - **Tier 2**: Case-insensitive filename/name keyword scan applies when Tier 1 is absent.
/// - **Tier 3**: Structural fallback: `num_inputs == 0` -> [`PluginCategory::Instrument`],
///   `num_inputs > 0` -> [`PluginCategory::Effect`].
pub fn classify_plugin_category(
    explicit_override: Option<PluginCategory>,
    file_or_plugin_name: &str,
    num_inputs: usize,
) -> PluginCategory {
    if let Some(category) = explicit_override {
        return category;
    }
    if let Some(category) = classify_name_hint(file_or_plugin_name) {
        return category;
    }
    if num_inputs == 0 {
        PluginCategory::Instrument
    } else {
        PluginCategory::Effect
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_all_invariants(table: &StableSlotTable, params: &[ParamSlotDescriptor]) {
        assert!(table.is_injective(), "slot injectivity violated: {table:?}");
        assert!(
            table.is_valid_for(params),
            "valid index invariant violated: {table:?}"
        );
        // Deterministic truncation invariant: every param is bound OR all K slots are occupied.
        for desc in params {
            assert!(
                table.is_full() || table.slot_for_address(&desc.address).is_some(),
                "deterministic truncation violated for `{}`: {table:?}",
                desc.address
            );
        }
    }

    #[test]
    fn descriptor_wire_id_matches_frozen_hash_vectors() {
        let dry_wet = ParamSlotDescriptor::new("dry_wet", 0.0, 1.0, 0.5);
        let gain = ParamSlotDescriptor::new("gain", 0.0, 2.0, 1.0);
        let cutoff = ParamSlotDescriptor::new("filter.cutoff", 20.0, 20_000.0, 2_000.0);

        assert_eq!(dry_wet.wire_id, 1_934_471_890);
        assert_eq!(gain.wire_id, 3_165_055);
        assert!(cutoff.wire_id < 0x8000_0000);
        assert_eq!(
            ParamSlotDescriptor::with_wire_id("custom", 42, 0.0, 1.0, 0.25).wire_id,
            42
        );
    }

    #[test]
    fn scenario_all_five_structural_mutations() {
        let mut table = StableSlotTable::new();
        assert_eq!(table.capacity(), DEFAULT_STABLE_SLOTS);
        assert!(table.is_empty());

        // Initial DSP: [master.gain, master.pan]
        let d0 = vec![
            ParamSlotDescriptor::new("master.gain", 0.0, 2.0, 1.0),
            ParamSlotDescriptor::new("master.pan", -1.0, 1.0, 0.0),
        ];
        let r0 = table.reconstruct(&d0);
        assert_eq!(
            r0,
            SlotReconcileReport {
                preserved_slots: 0,
                newly_bound_slots: 2,
                vacated_slots: 0,
                truncated_count: 0,
            }
        );
        assert_all_invariants(&table, &d0);
        assert_eq!(table.get(0).unwrap().address, "master.gain");
        assert_eq!(table.get(0).unwrap().param_index, 0);
        assert_eq!(table.get(1).unwrap().address, "master.pan");
        assert_eq!(table.get(1).unwrap().param_index, 1);

        // 1. Reorder: [master.pan, master.gain] with tighter gain max = 1.2 (1.4 -> clamped 1.2)
        let d_reorder = vec![
            ParamSlotDescriptor::new("master.pan", -1.0, 1.0, 0.0),
            ParamSlotDescriptor::new("master.gain", 0.0, 1.2, 1.0),
        ];
        let res_reorder = table.reload(&[("master.gain", 1.4), ("master.pan", -0.5)], &d_reorder);
        assert_eq!(
            res_reorder.report,
            SlotReconcileReport {
                preserved_slots: 2,
                newly_bound_slots: 0,
                vacated_slots: 0,
                truncated_count: 0,
            }
        );
        assert_all_invariants(&table, &d_reorder);
        // Slots stay immutable: slot 0 is STILL master.gain (now param_index=1),
        // slot 1 is STILL master.pan (now param_index=0).
        assert_eq!(table.get(0).unwrap().address, "master.gain");
        assert_eq!(table.get(0).unwrap().param_index, 1);
        assert_eq!(table.get(1).unwrap().address, "master.pan");
        assert_eq!(table.get(1).unwrap().param_index, 0);
        assert_eq!(res_reorder.values, vec![-0.5, 1.2]);

        // 2. Filter stage addition: insert filter.cutoff & filter.resonance before gain/pan.
        let d_filter = vec![
            ParamSlotDescriptor::new("filter.cutoff", 20.0, 20_000.0, 2_000.0),
            ParamSlotDescriptor::new("filter.resonance", 0.0, 1.0, 0.1),
            ParamSlotDescriptor::new("master.gain", 0.0, 2.0, 1.0),
            ParamSlotDescriptor::new("master.pan", -1.0, 1.0, 0.0),
        ];
        let res_filter = table.reload(
            &[
                ("master.pan", res_reorder.values[0]),
                ("master.gain", res_reorder.values[1]),
            ],
            &d_filter,
        );
        assert_eq!(
            res_filter.report,
            SlotReconcileReport {
                preserved_slots: 2,
                newly_bound_slots: 2,
                vacated_slots: 0,
                truncated_count: 0,
            }
        );
        assert_all_invariants(&table, &d_filter);
        assert_eq!(table.get(0).unwrap().address, "master.gain");
        assert_eq!(table.get(0).unwrap().param_index, 2);
        assert_eq!(table.get(1).unwrap().address, "master.pan");
        assert_eq!(table.get(1).unwrap().param_index, 3);
        assert_eq!(table.get(2).unwrap().address, "filter.cutoff");
        assert_eq!(table.get(2).unwrap().param_index, 0);
        assert_eq!(table.get(3).unwrap().address, "filter.resonance");
        assert_eq!(table.get(3).unwrap().param_index, 1);
        assert_eq!(res_filter.values, vec![2_000.0, 0.1, 1.2, -0.5]);

        // 3. Delete master.pan + insert delay.time_ms -> freed slot 1 is reused deterministically!
        let d_del_ins = vec![
            ParamSlotDescriptor::new("delay.time_ms", 1.0, 1_000.0, 250.0),
            ParamSlotDescriptor::new("filter.cutoff", 20.0, 20_000.0, 2_000.0),
            ParamSlotDescriptor::new("filter.resonance", 0.0, 1.0, 0.1),
            ParamSlotDescriptor::new("master.gain", 0.0, 2.0, 1.0),
        ];
        let res_del_ins = table.reload(
            &[
                ("filter.cutoff", 4_500.0),
                ("filter.resonance", 0.35),
                ("master.gain", 1.2),
                ("master.pan", -0.5),
            ],
            &d_del_ins,
        );
        assert_eq!(
            res_del_ins.report,
            SlotReconcileReport {
                preserved_slots: 3,
                newly_bound_slots: 1,
                vacated_slots: 1,
                truncated_count: 0,
            }
        );
        assert_all_invariants(&table, &d_del_ins);
        assert_eq!(table.get(0).unwrap().address, "master.gain");
        assert_eq!(table.get(0).unwrap().param_index, 3);
        assert_eq!(table.get(1).unwrap().address, "delay.time_ms");
        assert_eq!(table.get(1).unwrap().param_index, 0);
        assert_eq!(table.get(2).unwrap().address, "filter.cutoff");
        assert_eq!(table.get(2).unwrap().param_index, 1);
        assert_eq!(table.get(3).unwrap().address, "filter.resonance");
        assert_eq!(table.get(3).unwrap().param_index, 2);
        assert_eq!(res_del_ins.values, vec![250.0, 4_500.0, 0.35, 1.2]);

        // 4. Rename reset: filter.cutoff -> lpf.freq severs link & resets to default 1500.
        let d_rename = vec![
            ParamSlotDescriptor::new("delay.time_ms", 1.0, 1_000.0, 250.0),
            ParamSlotDescriptor::new("lpf.freq", 20.0, 20_000.0, 1_500.0),
            ParamSlotDescriptor::new("filter.resonance", 0.0, 1.0, 0.1),
            ParamSlotDescriptor::new("master.gain", 0.0, 2.0, 1.0),
        ];
        let res_rename = table.reload(
            &[
                ("delay.time_ms", 320.0),
                ("filter.cutoff", 4_500.0),
                ("filter.resonance", 0.35),
                ("master.gain", 1.2),
            ],
            &d_rename,
        );
        assert_eq!(
            res_rename.report,
            SlotReconcileReport {
                preserved_slots: 3,
                newly_bound_slots: 1,
                vacated_slots: 1,
                truncated_count: 0,
            }
        );
        assert_all_invariants(&table, &d_rename);
        assert_eq!(res_rename.values, vec![320.0, 1_500.0, 0.35, 1.2]);
        assert_eq!(table.get(2).unwrap().address, "lpf.freq");
        assert_eq!(table.get(2).unwrap().param_index, 1);
    }

    #[test]
    fn deterministic_truncation_above_capacity_k() {
        let mut table = StableSlotTable::with_capacity(DEFAULT_STABLE_SLOTS);
        let d_many: Vec<ParamSlotDescriptor> = (0..15)
            .map(|k| ParamSlotDescriptor::new(format!("p{k}"), 0.0, 100.0, 50.0))
            .collect();

        let report = table.reconstruct(&d_many);
        assert_eq!(
            report,
            SlotReconcileReport {
                preserved_slots: 0,
                newly_bound_slots: 12,
                vacated_slots: 0,
                truncated_count: 3,
            }
        );
        assert_all_invariants(&table, &d_many);
        assert_eq!(table.occupied_count(), 12);
        assert!(table.is_full());
        for s in 0..DEFAULT_STABLE_SLOTS {
            let b = table.get(s).unwrap();
            assert_eq!(b.slot, s);
            assert_eq!(b.address, format!("p{s}"));
            assert_eq!(b.param_index, s);
        }

        // Remove p2 and p7, and add 5 new parameters: first 2 take slots 2 and 7; remaining 3 +
        // surviving p12..p15 cannot fit (2 freed slots filled -> 6 total unbound unique params).
        let mut d_next: Vec<ParamSlotDescriptor> = (0..15)
            .filter(|&k| k != 2 && k != 7)
            .map(|k| ParamSlotDescriptor::new(format!("p{k}"), 0.0, 100.0, 50.0))
            .collect();
        for n in 0..5 {
            d_next.push(ParamSlotDescriptor::new(
                format!("new{n}"),
                0.0,
                100.0,
                25.0,
            ));
        }
        let r2 = table.reconstruct(&d_next);
        assert_eq!(
            r2,
            SlotReconcileReport {
                preserved_slots: 10,
                newly_bound_slots: 2,
                vacated_slots: 2,
                truncated_count: 6,
            }
        );
        assert_all_invariants(&table, &d_next);
        // p12 and p13 (first unbound in declaration order) deterministically claim freed slots 2 & 7.
        assert_eq!(table.get(2).unwrap().address, "p12");
        assert_eq!(table.get(7).unwrap().address, "p13");

        // All 15 values are still preserved even when > K slots exist.
        let vals = preserve_param_values(&[], &d_many);
        assert_eq!(vals.len(), 15);
        assert!(vals.iter().all(|&v| v == 50.0));

        // Zero-capacity table deterministically truncates all parameters without panicking.
        let mut zero_table = StableSlotTable::with_capacity(0);
        let r_zero = zero_table.reconstruct(&d_many);
        assert_eq!(r_zero.truncated_count, 15);
        assert_all_invariants(&zero_table, &d_many);
    }

    #[test]
    fn algorithm1_clamping_handles_non_finite_and_out_of_range_values() {
        let descs = vec![
            ParamSlotDescriptor::new("nan_param", 0.0, 10.0, 4.0),
            ParamSlotDescriptor::new("pos_inf", -5.0, 5.0, 1.5),
            ParamSlotDescriptor::new("neg_inf", -5.0, 5.0, -1.5),
            ParamSlotDescriptor::new("too_high", 0.0, 1.0, 0.5),
            ParamSlotDescriptor::new("too_low", 10.0, 20.0, 15.0),
            ParamSlotDescriptor::new("clamped_default", 0.0, 1.0, 99.0),
            ParamSlotDescriptor::new("inverted_bounds", 10.0, 2.0, 5.0),
            ParamSlotDescriptor::new("nan_default", 2.0, 8.0, f64::NAN),
        ];

        let prev = [
            ("nan_param", f64::NAN),
            ("pos_inf", f64::INFINITY),
            ("neg_inf", f64::NEG_INFINITY),
            ("too_high", 42.0),
            ("too_low", -100.0),
            ("inverted_bounds", 50.0),
            ("nan_default", f64::NAN),
        ];

        let vals = preserve_param_values(&prev, &descs);
        assert_eq!(vals, vec![4.0, 1.5, -1.5, 1.0, 10.0, 1.0, 10.0, 2.0]);
        assert!(vals.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn resize_capacity_preserves_prefix_and_truncates_tail() {
        let mut table = StableSlotTable::with_capacity(4);
        let descs: Vec<ParamSlotDescriptor> = (0..6)
            .map(|i| ParamSlotDescriptor::new(format!("p{i}"), 0.0, 1.0, 0.5))
            .collect();
        let r1 = table.reconstruct(&descs);
        assert_eq!(r1.newly_bound_slots, 4);
        assert_eq!(r1.truncated_count, 2);

        table.resize_capacity(6);
        assert_eq!(table.capacity(), 6);
        let r2 = table.reconstruct(&descs);
        assert_eq!(r2.preserved_slots, 4);
        assert_eq!(r2.newly_bound_slots, 2);
        assert_eq!(r2.truncated_count, 0);
        assert_all_invariants(&table, &descs);

        table.resize_capacity(3);
        assert_eq!(table.capacity(), 3);
        assert_eq!(table.occupied_count(), 3);
        assert_eq!(table.get(0).unwrap().address, "p0");
        assert_eq!(table.get(2).unwrap().address, "p2");
        assert!(table.get(3).is_none());
    }

    #[test]
    fn duplicate_addresses_in_new_params_preserve_injectivity() {
        let mut table = StableSlotTable::with_capacity(4);
        let descs = vec![
            ParamSlotDescriptor::with_wire_id("dup", 1, 0.0, 1.0, 0.5),
            ParamSlotDescriptor::with_wire_id("dup", 2, 0.0, 1.0, 0.5),
            ParamSlotDescriptor::with_wire_id("other", 3, 0.0, 1.0, 0.5),
        ];
        let report = table.reconstruct(&descs);
        assert_eq!(report.newly_bound_slots, 2);
        assert_eq!(report.truncated_count, 0);
        assert_all_invariants(&table, &descs);
    }

    #[test]
    fn three_tier_classifier_covers_all_tiers_and_keywords() {
        // Tier 1 explicit override always wins over filename keywords and input count.
        assert_eq!(
            classify_plugin_category(Some(PluginCategory::Instrument), "reverb_vocoder.gedk", 2),
            PluginCategory::Instrument
        );
        assert_eq!(
            classify_plugin_category(Some(PluginCategory::Effect), "my_synth.gedk", 0),
            PluginCategory::Effect
        );

        // Tier 2 effect keywords (case-insensitive) beat num_inputs == 0.
        for name in [
            "HallReverb.gedk",
            "TapeDelay_Stereo.gedk",
            "Ladder_FILTER.gedk",
            "BusCOMPRESSor.gedk",
            "DualPhaser.gedk",
            "BBD_Chorus.gedk",
        ] {
            assert_eq!(
                classify_name_hint(name),
                Some(PluginCategory::Effect),
                "expected effect hint for {name}"
            );
            assert_eq!(
                classify_plugin_category(None, name, 0),
                PluginCategory::Effect,
                "expected effect classification for {name}"
            );
        }

        // Tier 2 instrument keywords (case-insensitive) beat num_inputs > 0.
        for name in [
            "PolySynth.gedk",
            "Drawbar_ORGAN.gedk",
            "Warm_Piano_V2.gedk",
            "DualOscillator.gedk",
        ] {
            assert_eq!(
                classify_name_hint(name),
                Some(PluginCategory::Instrument),
                "expected instrument hint for {name}"
            );
            assert_eq!(
                classify_plugin_category(None, name, 2),
                PluginCategory::Instrument,
                "expected instrument classification for {name}"
            );
        }

        // Effect keyword takes precedence over instrument keyword when both appear.
        assert_eq!(
            classify_plugin_category(None, "SynthFilter.gedk", 0),
            PluginCategory::Effect
        );

        // Tier 3 structural fallback when Tier 1 and Tier 2 are absent.
        assert_eq!(classify_name_hint("mystery_unit.gedk"), None);
        assert_eq!(
            classify_plugin_category(None, "mystery_unit.gedk", 0),
            PluginCategory::Instrument
        );
        assert_eq!(
            classify_plugin_category(None, "mystery_unit.gedk", 1),
            PluginCategory::Effect
        );
        assert_eq!(
            classify_plugin_category(None, "mystery_unit.gedk", 2),
            PluginCategory::Effect
        );
    }

    #[test]
    fn serde_round_trip_for_slot_types_and_category() {
        let mut table = StableSlotTable::with_capacity(4);
        let descs = vec![
            ParamSlotDescriptor::new("filter.cutoff", 20.0, 20_000.0, 1_000.0),
            ParamSlotDescriptor::new("master.gain", 0.0, 2.0, 1.0),
        ];
        let outcome = table.reload(&[("master.gain", 1.25)], &descs);

        let table_json = serde_json::to_string(&table).expect("serialize table");
        let table_back: StableSlotTable =
            serde_json::from_str(&table_json).expect("deserialize table");
        assert_eq!(table_back, table);

        let outcome_json = serde_json::to_string(&outcome).expect("serialize outcome");
        let outcome_back: ReloadResult =
            serde_json::from_str(&outcome_json).expect("deserialize outcome");
        assert_eq!(outcome_back, outcome);

        assert_eq!(
            serde_json::to_string(&PluginCategory::Effect).unwrap(),
            "\"effect\""
        );
        assert_eq!(
            serde_json::to_string(&PluginCategory::Instrument).unwrap(),
            "\"instrument\""
        );
        assert_eq!(
            PluginCategory::from_spec_str("Audio-Effect"),
            Some(PluginCategory::Effect)
        );
        assert_eq!(
            PluginCategory::from_spec_str("Synthesizer"),
            Some(PluginCategory::Instrument)
        );
    }
}
