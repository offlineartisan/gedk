//! Unified buffer-layout and slider resolution for Rust targets.

use crate::Diagnostic;
use crate::ir::{Curve, Program};
use crate::native_dsp::{NativeParamKind, classify_param_kind, extract_unit_from_name};
use crate::rust_target::entry_error;

/// Resolved slider metadata for native DSP and UI targets.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedSlider {
    pub number: usize,
    pub index: usize,
    pub id: String,
    pub group: String,
    pub name: String,
    pub unit: Option<String>,
    pub kind: NativeParamKind,
    pub default: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub choices: Vec<String>,
    pub hidden: bool,
    pub curve: Curve,
    pub file_folder: Option<String>,
    pub var_name: Option<String>,
}

/// Resolved buffer layout, total memory slots, and resolved sliders.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedConfig {
    pub buffer_offsets: Vec<u64>,
    pub buffer_lens: Vec<u64>,
    pub sliders: Vec<ResolvedSlider>,
}

/// Resolves buffer layout and slider properties for native Rust DSP emission.
pub(crate) fn resolve_target_config(
    program: &Program,
    entry: &str,
    overrides: &[(String, f64)],
    errors: &mut Vec<Diagnostic>,
) -> ResolvedConfig {
    for (name, _) in overrides {
        errors.push(entry_error(entry, format!("unknown config item `{name}`")));
    }

    let buffer_lens: Vec<u64> = program.buffers.iter().map(|b| b.length).collect();
    let buffer_offsets: Vec<u64> = program.buffers.iter().map(|b| b.offset).collect();

    let mut sliders = Vec::with_capacity(program.sliders.len());
    for (index, s) in program.sliders.iter().enumerate() {
        let (lo, hi) = if s.min <= s.max {
            (s.min, s.max)
        } else {
            (s.max, s.min)
        };
        let kind = classify_param_kind(s, lo, hi, s.step);
        let step = match kind {
            NativeParamKind::Choice => {
                if s.step > 0.0 {
                    s.step
                } else {
                    1.0
                }
            }
            NativeParamKind::Toggle => 1.0,
            NativeParamKind::Continuous => s.step.max(0.0),
        };
        let unit = s
            .unit
            .clone()
            .or_else(|| extract_unit_from_name(&s.name));

        sliders.push(ResolvedSlider {
            number: s.number,
            index,
            id: s.id.clone(),
            group: s.group.clone(),
            name: s.name.clone(),
            unit,
            kind,
            default: s.default,
            min: lo,
            max: hi,
            step,
            choices: s.choices.clone(),
            hidden: s.hidden,
            curve: s.curve,
            file_folder: s.file.as_ref().map(|f| f.folder.clone()),
            var_name: Some(s.id_leaf.clone()),
        });
    }

    ResolvedConfig {
        buffer_offsets,
        buffer_lens,
        sliders,
    }
}
