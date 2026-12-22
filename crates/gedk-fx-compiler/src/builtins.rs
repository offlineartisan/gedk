//! Declarative gedk built-in registry backed by `gedk-fx-spec`, plus EEL2/JSFX target-specific
//! reserved identifiers and memory limits.

pub use gedk_fx_spec::diagnostics::retired_symbol_diagnostic;
pub use gedk_fx_spec::intrinsics::{
    GlobalTableSpec as GlobalTableInfo, IntrinsicSpec as IntrinsicInfo,
    ObjectKeySpec as ObjectKeyInfo, global_tables, intrinsic, intrinsic_doc, intrinsics,
};
pub use gedk_fx_spec::math::{MathMemberSpec as MathMemberInfo, doc as math_doc, members as math_members};

/// A built-in function descriptor used by `Math.*` lowering.
pub struct BuiltinFn {
    pub name: &'static str,
    pub min_args: usize,
    pub max_args: usize,
}

/// What a `Math.*` member lowers to.
pub enum MathMember {
    Const(f64),
    Fn(BuiltinFn),
    Round,
    Trunc,
    Random,
    Log2,
}

pub fn math(member: &str) -> Option<MathMember> {
    let spec = gedk_fx_spec::math::lookup(member)?;
    if spec.is_const {
        return gedk_fx_spec::math::const_value(member).map(MathMember::Const);
    }
    Some(match spec.name.as_str() {
        "round" => MathMember::Round,
        "trunc" => MathMember::Trunc,
        "random" => MathMember::Random,
        "log2" => MathMember::Log2,
        name => MathMember::Fn(BuiltinFn {
            name,
            min_args: spec.min_args,
            max_args: spec.max_args,
        }),
    })
}

/// EEL2 keywords and built-in names that user identifiers must not take when emitting `--target jsfx`.
/// EEL2 names are case-insensitive, so the list is lower case.
const RESERVED: &[&str] = &[
    // keywords and scope words
    "function",
    "local",
    "static",
    "instance",
    "global",
    "globals",
    "this",
    "loop",
    "while",
    "_global",
    "_self",
    "_parent",
    // math and memory
    "sin",
    "cos",
    "tan",
    "asin",
    "acos",
    "atan",
    "atan2",
    "sqrt",
    "pow",
    "exp",
    "log",
    "log10",
    "abs",
    "min",
    "max",
    "sign",
    "floor",
    "ceil",
    "invsqrt",
    "rand",
    "sqr",
    "int",
    "freembuf",
    "memcpy",
    "memset",
    "mem_set_values",
    "mem_get_values",
    "mem_multiply_sum",
    "mem_insert_shuffle",
    "__memtop",
    "stack_push",
    "stack_pop",
    "stack_peek",
    "stack_exch",
    "fft",
    "ifft",
    "fft_real",
    "ifft_real",
    "fft_permute",
    "fft_ipermute",
    "convolve_c",
    "mdct",
    "imdct",
    "time",
    "time_precise",
    "gmem",
    "atomic_setifequal",
    "atomic_exch",
    "atomic_add",
    "atomic_set",
    "atomic_get",
    "tanh",
    "printf",
    "sprintf",
    // strings
    "strlen",
    "strcpy",
    "strcat",
    "strcmp",
    "stricmp",
    "strncmp",
    "strnicmp",
    "strncpy",
    "strncat",
    "strcpy_from",
    "strcpy_substr",
    "str_getchar",
    "str_setchar",
    "str_setlen",
    "str_delsub",
    "str_insert",
    "match",
    "matchi",
    "strcpy_fromslider",
    // midi and files
    "midisend",
    "midirecv",
    "midisyx",
    "midirecv_buf",
    "midisend_buf",
    "midisend_str",
    "midirecv_str",
    "file_open",
    "file_close",
    "file_rewind",
    "file_var",
    "file_mem",
    "file_avail",
    "file_riff",
    "file_text",
    "file_string",
    // sliders and host
    "slider",
    "sliderchange",
    "slider_automate",
    "slider_next_chg",
    "slider_show",
    "spl",
    "export_buffer_to_project",
    "get_host_numchan",
    "set_host_numchan",
    "get_pin_mapping",
    "set_pin_mapping",
    "get_pinmapper_flags",
    "set_pinmapper_flags",
    "get_host_placement",
    // host variables
    "srate",
    "num_ch",
    "samplesblock",
    "tempo",
    "play_state",
    "play_position",
    "beat_position",
    "ts_num",
    "ts_denom",
    "trigger",
    "pdc_delay",
    "pdc_bot_ch",
    "pdc_top_ch",
    "pdc_midi",
    "ext_noinit",
    "ext_nodenorm",
    "ext_tail_size",
    "ext_gr_meter",
    "ext_midi_bus",
    "midi_bus",
    "mouse_x",
    "mouse_y",
    "mouse_cap",
    "mouse_wheel",
    "mouse_hwheel",
];

/// True when an EEL2 name (any case) is taken by EEL2 or JSFX.
pub fn is_reserved(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if RESERVED.contains(&lower.as_str()) {
        return true;
    }
    if lower.starts_with("gfx_") || lower.starts_with("__gedk") {
        return true;
    }
    let numbered = |prefix: &str| {
        lower
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    };
    numbered("spl") || numbered("slider") || numbered("reg")
}

/// Default JSFX local memory size in slots.
pub const DEFAULT_MAX_MEMORY: u64 = 8 * 1024 * 1024;

/// Maximum JSFX local memory size in slots.
pub const MAX_MEMORY_LIMIT: u64 = 128 * 1024 * 1024;

#[cfg(test)]
mod catalog_tests {
    use super::*;

    #[test]
    fn legacy_vars_and_functions_have_retired_diagnostics() {
        for legacy_var in [
            "spl0", "spl1", "reg00", "srate", "samplesblock", "tempo", "play_state",
            "pdc_delay", "ext_tail_size", "ext_gr_meter", "gfx_r", "gfx_w", "mouse_x",
        ] {
            assert!(
                retired_symbol_diagnostic(legacy_var).is_some(),
                "legacy variable `{legacy_var}` must have a retired diagnostic"
            );
        }
        for legacy_fn in [
            "sin", "cos", "abs", "invsqrt", "sqr", "rand", "gfx_rect", "gfx_set",
            "midirecv", "midisend", "file_open", "file_var", "fft", "mdct",
            "host_state_number", "host_state_string", "memcpy", "sprintf",
        ] {
            assert!(
                retired_symbol_diagnostic(legacy_fn).is_some(),
                "legacy function `{legacy_fn}` must have a retired diagnostic"
            );
        }
    }

    #[test]
    fn every_intrinsic_and_global_table_is_declarative_and_documented() {
        for forbidden in [
            "defineEffect",
            "defineSlider",
            "defineBuffer",
            "defineConfig",
            "defineResource",
            "pinsByConfig",
            "pointer",
            "handleOf",
            "stringAt",
            "gmem",
            "_global",
            "sliders",
            "samples",
        ] {
            assert!(
                intrinsic(forbidden).is_none() && intrinsic_doc(forbidden).is_none(),
                "retired symbol `{forbidden}` must not appear in declarative catalog"
            );
        }

        for intr in intrinsics() {
            let (sig, detail) = intrinsic_doc(&intr.name)
                .unwrap_or_else(|| panic!("missing intrinsic_doc for `{}`", intr.name));
            assert!(
                sig.starts_with(&format!("function {}(", intr.name)),
                "malformed signature `{sig}` for `{}`",
                intr.name
            );
            assert!(
                !detail.trim().is_empty(),
                "empty description for intrinsic `{}`",
                intr.name
            );
        }
        assert_eq!(global_tables().len(), 1);
        assert_eq!(global_tables()[0].name, "Math");
        assert!(intrinsic_doc("Math").is_some());

        let mut mods = crate::MemoryModules::new();
        mods.insert(
            "catalog_probe.gedk",
            r#"
import { createPlugin, useDsp, useParam } from "gedk/std";

function CatalogProbe() {
  const gain = useParam({ id: "gain", name: "Gain", default: 1, min: 0, max: 2, step: 0.1 });
  useDsp(
    (input: SignalBus<2>, p: { gain: Signal }): SignalBus<2> =>
      input.map((s) => Math.sin(s * p.gain)),
    { gain },
  );
}

export default createPlugin(CatalogProbe, { name: "Catalog Probe", inputs: ["L", "R"], outputs: ["L", "R"] });
"#,
        );
        let compiled = crate::compile("catalog_probe.gedk", &mods)
            .expect("declarative catalog probe must compile");
        assert!(compiled.jsfx.contains("slider1:1<0,2,0.1>Gain"));
    }

    #[test]
    fn every_math_catalog_entry_matches_math_lookup() {
        for m in math_members() {
            assert!(
                math(&m.name).is_some(),
                "Math catalog entry `{}` not accepted by builtins::math",
                m.name
            );
        }
    }
}
