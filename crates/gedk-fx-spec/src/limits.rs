//! Language limits, scope segment validation, slug derivation, and 31-bit wire ID hashing.

pub const MAX_SIGNAL_BUS_CHANNELS: usize = 64;
pub const MAX_MIDI_VOICES: usize = 16;
pub const MAX_MIDI_FANOUT: usize = 8;
pub const MAX_SYSEX_BYTES: usize = 512;
pub const MAX_MIDI_EVENTS_PER_BLOCK: usize = 1024;
pub const FFT_MIN_SIZE: usize = 64;
pub const FFT_MAX_SIZE: usize = 8192;
pub const FFT_DEFAULT_FLOOR_DB: f64 = -120.0;
pub const MAX_PERSISTED_STATE_KEY_BYTES: usize = 4096;
pub const MAX_SCOPE_SEGMENT_LEN: usize = 64;
pub const DRAW_CONTEXT_MAX_CLIP_DEPTH: usize = 4;

/// Inclusive start of VST3's reserved MIDI CC parameter wire ID range (`0x7FFF_F7E0`).
pub const VST3_RESERVED_PARAM_ID_START: u32 = 2_147_481_568;
/// Exclusive end of VST3's reserved MIDI CC parameter wire ID range (`0x8000_0000`).
pub const VST3_RESERVED_PARAM_ID_END: u32 = 2_147_483_648;

pub const CROSS_TARGET_TOLERANCE: f64 = 1e-9;
pub const DEFAULT_REFRESH_HZ: u32 = 30;
pub const PLUGIN_GRID_SM_HEIGHT: u32 = 168;
pub const PLUGIN_GRID_SM_COL_WIDTH: u32 = 48;
pub const PLUGIN_GRID_LG_MIN_WIDTH: u32 = 840;
pub const PLUGIN_GRID_LG_MIN_HEIGHT: u32 = 480;

/// Returns `true` when `segment` is a valid parameter/namespace segment:
/// `^[a-zA-Z0-9_-]+$` with length in `1..=64`.
pub fn is_valid_scope_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= MAX_SCOPE_SEGMENT_LEN
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Derives a deterministic ASCII slug from a display parameter `name`, returning `None` if empty.
pub fn derive_param_id_slug(name: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev_underscore = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !out.is_empty() && !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        None
    } else {
        if out.len() > MAX_SCOPE_SEGMENT_LEN {
            out.truncate(MAX_SCOPE_SEGMENT_LEN);
            while out.ends_with('_') {
                out.pop();
            }
        }
        if out.is_empty() { None } else { Some(out) }
    }
}

/// Computes the frozen 31-bit CLAP/VST3 wire ID hash for `id` (`nih_plug::wrapper::util::hash_param_id`).
pub fn hash_param_id(id: &str) -> u32 {
    let mut hash: u32 = 0;
    for &b in id.as_bytes() {
        hash = hash.wrapping_mul(31).wrapping_add(b as u32);
    }
    hash & 0x7FFF_FFFF
}

/// Returns `true` when a 31-bit wire ID falls inside VST3's reserved MIDI CC range.
pub fn is_reserved_vst3_wire_id(wire_id: u32) -> bool {
    (VST3_RESERVED_PARAM_ID_START..VST3_RESERVED_PARAM_ID_END).contains(&wire_id)
}

/// Derives the DAW parameter group path from a dot-separated `param.id`.
/// `"gain"` -> `""`, `"left.cutoff"` -> `"left"`, `"left.eq.cutoff"` -> `"left/eq"`.
pub fn param_group_from_id(id: &str) -> String {
    match id.rsplit_once('.') {
        Some((prefix, _)) => prefix.replace('.', "/"),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_catalog_test_vectors_match() {
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../../../catalog/limits.json")).unwrap();
        let vectors = &raw["testVectors"];

        for v in vectors["scopeSegments"].as_array().unwrap() {
            let input = v["input"].as_str().unwrap();
            let valid = v["valid"].as_bool().unwrap();
            assert_eq!(is_valid_scope_segment(input), valid, "segment {input:?}");
        }
        for v in vectors["slugs"].as_array().unwrap() {
            let input = v["input"].as_str().unwrap();
            let expected = v["expected"].as_str().map(str::to_string);
            assert_eq!(derive_param_id_slug(input), expected, "slug {input:?}");
        }
        for v in vectors["wireIdHashes"].as_array().unwrap() {
            let id = v["id"].as_str().unwrap();
            let expected = v["hash"].as_u64().unwrap() as u32;
            assert_eq!(hash_param_id(id), expected, "hash {id:?}");
        }
        for v in vectors["paramGroups"].as_array().unwrap() {
            let id = v["id"].as_str().unwrap();
            let expected = v["group"].as_str().unwrap();
            assert_eq!(param_group_from_id(id), expected, "group {id:?}");
        }
        assert_eq!(hash_param_id("dry_wet"), 1_934_471_890);
    }
}
