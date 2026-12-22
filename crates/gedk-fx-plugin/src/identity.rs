//! Deterministic plug-in identity derivation for CLAP, VST3, AU, and LV2 targets.

use gedk_fx_compiler::NativeEffectMeta;
use gedk_fx_compiler::ir::PluginMeta;
use serde::{Deserialize, Serialize};

/// Effect metadata inputs used to derive a deterministic [`PluginIdentity`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectIdentityInput {
    /// File stem of the entry module, such as `stereo_lowpass`.
    pub entry_stem: String,
    /// Optional explicit display name from `defineEffect({ name })`.
    pub name: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
    pub version: Option<String>,
    pub tags: Vec<String>,
    /// True when the effect takes no audio inputs, produces audio outputs, and consumes MIDI.
    pub is_instrument: bool,
    /// True when the effect produces no audio outputs and handles MIDI.
    pub is_midi_effect: bool,
    /// Output channel count, used to emit `mono` or `stereo` CLAP features.
    pub num_outputs: usize,
    /// Optional identity overrides declared in `defineEffect({ plugin: { ... } })`.
    pub plugin: PluginMeta,
}

impl EffectIdentityInput {
    /// Builds identity inputs from [`NativeEffectMeta`] and the entry file stem.
    pub fn from_native_meta(entry_stem: impl Into<String>, meta: &NativeEffectMeta) -> Self {
        let entry_stem = entry_stem.into();
        let explicit_name = (!meta.name.trim().is_empty()).then(|| meta.name.clone());
        let is_instrument = meta.num_inputs == 0 && meta.num_outputs > 0 && meta.has_midi_in;
        let is_midi_effect = meta.num_outputs == 0 && (meta.has_midi_in || meta.has_midi_out);
        Self {
            entry_stem,
            name: explicit_name,
            description: meta.description.clone(),
            author: meta.author.clone(),
            version: meta.version.clone(),
            tags: meta.tags.clone(),
            is_instrument,
            is_midi_effect,
            num_outputs: meta.num_outputs,
            plugin: meta.plugin.clone(),
        }
    }
}

/// Optional explicit overrides for derived plug-in identity fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginIdentityOverrides {
    pub name: Option<String>,
    pub vendor: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub url: Option<String>,
    pub clap_id: Option<String>,
    pub vst3_fuid: Option<[u8; 16]>,
    pub au_manufacturer: Option<[u8; 4]>,
    pub au_subtype: Option<[u8; 4]>,
    pub lv2_uri: Option<String>,
}

/// Stable cross-format plug-in identity derived from effect metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginIdentity {
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub description: String,
    pub url: String,
    pub slug: String,
    /// Reverse-DNS CLAP identifier, such as `com.gedk.stereo-lowpass`.
    pub clap_id: String,
    /// 16-byte VST3 class FUID derived from `clap_id` or explicitly overridden.
    pub vst3_fuid: [u8; 16],
    /// Four-character ASCII AudioUnit manufacturer code (at least one uppercase letter).
    pub au_manufacturer: [u8; 4],
    /// Four-character ASCII AudioUnit subtype code.
    pub au_subtype: [u8; 4],
    /// Deterministic LV2 plugin URI.
    pub lv2_uri: String,
    /// CLAP feature strings matching `clap/plugin-features.h`.
    pub clap_features: Vec<String>,
}

impl PluginIdentity {
    /// Formats `vst3_fuid` as a 32-character uppercase hex string.
    pub fn vst3_fuid_hex(&self) -> String {
        let mut out = String::with_capacity(32);
        for b in self.vst3_fuid {
            use std::fmt::Write as _;
            let _ = write!(out, "{b:02X}");
        }
        out
    }

    /// Formats `vst3_fuid` as four big-endian 32-bit words for C++ `TUID` / `FUID` literals.
    pub fn vst3_fuid_words(&self) -> [u32; 4] {
        [
            u32::from_be_bytes([
                self.vst3_fuid[0],
                self.vst3_fuid[1],
                self.vst3_fuid[2],
                self.vst3_fuid[3],
            ]),
            u32::from_be_bytes([
                self.vst3_fuid[4],
                self.vst3_fuid[5],
                self.vst3_fuid[6],
                self.vst3_fuid[7],
            ]),
            u32::from_be_bytes([
                self.vst3_fuid[8],
                self.vst3_fuid[9],
                self.vst3_fuid[10],
                self.vst3_fuid[11],
            ]),
            u32::from_be_bytes([
                self.vst3_fuid[12],
                self.vst3_fuid[13],
                self.vst3_fuid[14],
                self.vst3_fuid[15],
            ]),
        ]
    }

    /// Returns `au_manufacturer` as a 4-character UTF-8 string.
    pub fn au_manufacturer_str(&self) -> String {
        String::from_utf8_lossy(&self.au_manufacturer).into_owned()
    }

    /// Returns `au_subtype` as a 4-character UTF-8 string.
    pub fn au_subtype_str(&self) -> String {
        String::from_utf8_lossy(&self.au_subtype).into_owned()
    }
}

/// Derives a deterministic [`PluginIdentity`] from effect metadata and optional overrides.
pub fn derive_plugin_identity(
    input: &EffectIdentityInput,
    overrides: &PluginIdentityOverrides,
) -> Result<PluginIdentity, String> {
    let default_name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            input
                .description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
        .unwrap_or_else(|| {
            if input.entry_stem.trim().is_empty() {
                "GEDK Effect".to_string()
            } else {
                input.entry_stem.trim().to_string()
            }
        });

    let name = overrides
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(default_name);

    let default_vendor = input
        .plugin
        .vendor
        .as_deref()
        .or(input.author.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("gedk")
        .to_string();
    let vendor = overrides
        .vendor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(default_vendor);

    let default_version = input
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("0.1.0")
        .to_string();
    let version = overrides
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(default_version);

    let description = overrides
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            input
                .description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| name.clone());

    let slug_source = if !input.entry_stem.trim().is_empty() {
        input.entry_stem.as_str()
    } else {
        name.as_str()
    };
    let slug = slugify(slug_source);
    // ADR 0004: derive IDs from `plugin.vendor` (default `gedk-fx`), never `author`.
    let id_vendor = overrides
        .vendor
        .as_deref()
        .or(input.plugin.vendor.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("gedk");
    let vendor_slug = slugify(id_vendor);

    let clap_id = overrides
        .clap_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            input
                .plugin
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
        .unwrap_or_else(|| format!("com.{vendor_slug}.{slug}"));

    let vst3_fuid = match overrides.vst3_fuid {
        Some(fuid) => fuid,
        None => match input
            .plugin
            .vst3_fuid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(hex) => parse_vst3_fuid_hex(hex)?,
            None => derive_vst3_fuid(&clap_id),
        },
    };

    let au_manufacturer = match overrides.au_manufacturer {
        Some(code) => {
            validate_fourcc(code, "au_manufacturer")?;
            code
        }
        None => match input
            .plugin
            .au_manufacturer
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            Some(raw) => parse_fourcc(raw, "au_manufacturer")?,
            None => *b"Gedk",
        },
    };

    let au_subtype = match overrides.au_subtype {
        Some(code) => {
            validate_fourcc(code, "au_subtype")?;
            code
        }
        None => match input.plugin.au_subtype.as_deref().filter(|s| !s.is_empty()) {
            Some(raw) => parse_fourcc(raw, "au_subtype")?,
            None => derive_au_subtype(&clap_id),
        },
    };

    let lv2_uri = overrides
        .lv2_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            input
                .plugin
                .lv2_uri
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://gedk.dev/plugins/{slug}"));
    validate_lv2_uri(&lv2_uri)?;

    let url = overrides
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "https://gedk.dev".to_string());

    let clap_features = derive_clap_features(input);

    Ok(PluginIdentity {
        name,
        vendor,
        version,
        description,
        url,
        slug,
        clap_id,
        vst3_fuid,
        au_manufacturer,
        au_subtype,
        lv2_uri,
        clap_features,
    })
}

fn parse_fourcc(raw: &str, field: &str) -> Result<[u8; 4], String> {
    let bytes = raw.as_bytes();
    if bytes.len() != 4 {
        return Err(format!("{field} must be exactly four ASCII characters"));
    }
    let code = [bytes[0], bytes[1], bytes[2], bytes[3]];
    validate_fourcc(code, field)?;
    Ok(code)
}

fn parse_vst3_fuid_hex(raw: &str) -> Result<[u8; 16], String> {
    let cleaned: String = raw.chars().filter(|&c| c != '-').collect();
    if cleaned.len() != 32 || !cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "vst3Fuid `{raw}` must be 32 hexadecimal characters (optional hyphens allowed)"
        ));
    }
    let mut out = [0u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&cleaned[i * 2..i * 2 + 2], 16)
            .map_err(|_| format!("invalid hex byte in vst3Fuid `{raw}`"))?;
    }
    Ok(out)
}

fn validate_fourcc(code: [u8; 4], field: &str) -> Result<(), String> {
    if !code.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
        return Err(format!("{field} must contain four printable ASCII bytes"));
    }
    if code
        .iter()
        .any(|&b| matches!(b, b'"' | b'\'' | b'\\' | b'$'))
    {
        return Err(format!(
            "{field} cannot contain quotes, backslashes, or `$`"
        ));
    }
    Ok(())
}

/// Validates an LV2 plugin URI for safe Turtle (`<...>`) serialization.
pub fn validate_lv2_uri(uri: &str) -> Result<(), String> {
    if uri.is_empty() {
        return Err("lv2_uri cannot be empty".to_string());
    }
    if uri
        .chars()
        .any(|c| matches!(c, '<' | '>') || c.is_whitespace() || c.is_control())
    {
        return Err(format!(
            "invalid lv2_uri `{uri}`: must not contain `<`, `>`, whitespace, or control characters"
        ));
    }
    Ok(())
}

/// Converts text into a lowercase ASCII slug separated by hyphens.
pub fn slugify(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "effect".to_string()
    } else {
        out
    }
}

fn derive_vst3_fuid(clap_id: &str) -> [u8; 16] {
    let mut buf = Vec::with_capacity(15 + clap_id.len());
    buf.extend_from_slice(b"gedk-fx-vst3-fuid:");
    buf.extend_from_slice(clap_id.as_bytes());
    let digest = sha256(&buf);
    let mut fuid = [0u8; 16];
    fuid.copy_from_slice(&digest[..16]);
    fuid
}

fn derive_au_subtype(clap_id: &str) -> [u8; 4] {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut buf = Vec::with_capacity(16 + clap_id.len());
    buf.extend_from_slice(b"gedk-fx-au-subtype:");
    buf.extend_from_slice(clap_id.as_bytes());
    let digest = sha256(&buf);
    [
        ALPHABET[(digest[0] as usize) % ALPHABET.len()],
        ALPHABET[(digest[1] as usize) % ALPHABET.len()],
        ALPHABET[(digest[2] as usize) % ALPHABET.len()],
        ALPHABET[(digest[3] as usize) % ALPHABET.len()],
    ]
}

fn derive_clap_features(input: &EffectIdentityInput) -> Vec<String> {
    let mut features = Vec::new();
    if input.is_instrument {
        features.push("instrument".to_string());
        features.push("synthesizer".to_string());
    } else if input.is_midi_effect {
        features.push("note-effect".to_string());
    } else {
        features.push("audio-effect".to_string());
    }
    match input.num_outputs {
        1 => features.push("mono".to_string()),
        2 => features.push("stereo".to_string()),
        _ => {}
    }
    for tag in &input.tags {
        let mapped = match tag.trim().to_ascii_lowercase().as_str() {
            "utility" | "gain" | "pan" => Some("utility"),
            "filter" | "lowpass" | "highpass" => Some("filter"),
            "delay" | "echo" => Some("delay"),
            "reverb" => Some("reverb"),
            "distortion" | "saturation" | "waveshaper" => Some("distortion"),
            "compressor" | "limiter" | "dynamics" => Some("compressor"),
            "eq" | "equalizer" => Some("equalizer"),
            "analyzer" | "meter" | "scope" => Some("analyzer"),
            "chorus" => Some("chorus"),
            "flanger" => Some("flanger"),
            "phaser" => Some("phaser"),
            "tremolo" => Some("tremolo"),
            "synth" | "synthesizer" => Some("synthesizer"),
            _ => None,
        };
        if let Some(f) = mapped
            && !features.iter().any(|existing| existing == f)
        {
            features.push(f.to_string());
        }
    }
    features
}

/// Deterministic SHA-256 hash (FIPS 180-4) with zero external crate dependencies.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64) * 8;
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_nist_vector() {
        let digest = sha256(b"abc");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn identical_metadata_derives_identical_cross_format_ids() {
        let input = EffectIdentityInput {
            entry_stem: "stereo_lowpass".to_string(),
            description: Some("Stereo lowpass".to_string()),
            author: None,
            version: None,
            tags: vec!["filter".to_string()],
            is_instrument: false,
            num_outputs: 2,
            ..Default::default()
        };
        let a = derive_plugin_identity(&input, &PluginIdentityOverrides::default()).unwrap();
        let b = derive_plugin_identity(&input, &PluginIdentityOverrides::default()).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.clap_id, "com.gedk.stereo-lowpass");
        assert_eq!(a.lv2_uri, "https://gedk.dev/plugins/stereo-lowpass");
        assert_eq!(a.au_manufacturer, *b"Gedk");
        assert!(a.au_subtype.iter().all(|b| b.is_ascii_alphanumeric()));
        assert_eq!(a.vst3_fuid_hex().len(), 32);
        assert!(a.clap_features.contains(&"audio-effect".to_string()));
        assert!(a.clap_features.contains(&"stereo".to_string()));
        assert!(a.clap_features.contains(&"filter".to_string()));
    }

    #[test]
    fn distinct_effects_derive_distinct_vst3_fuid_and_au_subtype() {
        let first = derive_plugin_identity(
            &EffectIdentityInput {
                entry_stem: "stereo_lowpass".to_string(),
                description: Some("Stereo lowpass".to_string()),
                ..Default::default()
            },
            &PluginIdentityOverrides::default(),
        )
        .unwrap();
        let second = derive_plugin_identity(
            &EffectIdentityInput {
                entry_stem: "gain_panel".to_string(),
                description: Some("Gain Panel".to_string()),
                ..Default::default()
            },
            &PluginIdentityOverrides::default(),
        )
        .unwrap();
        assert_ne!(first.clap_id, second.clap_id);
        assert_ne!(first.vst3_fuid, second.vst3_fuid);
        assert_ne!(first.au_subtype, second.au_subtype);
        assert_ne!(first.lv2_uri, second.lv2_uri);
    }

    #[test]
    fn explicit_overrides_take_precedence_over_derived_defaults() {
        let input = EffectIdentityInput {
            entry_stem: "gain_panel".to_string(),
            description: Some("Gain Panel".to_string()),
            author: Some("Author".to_string()),
            version: Some("1.0.0".to_string()),
            tags: vec!["utility".to_string()],
            is_instrument: false,
            num_outputs: 2,
            ..Default::default()
        };
        let custom_fuid = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let overrides = PluginIdentityOverrides {
            name: Some("Custom Gain".to_string()),
            vendor: Some("Acme Audio".to_string()),
            version: Some("2.3.4".to_string()),
            description: Some("Custom description".to_string()),
            url: Some("https://acme.example".to_string()),
            clap_id: Some("com.acme.custom-gain".to_string()),
            vst3_fuid: Some(custom_fuid),
            au_manufacturer: Some(*b"Acme"),
            au_subtype: Some(*b"cg01"),
            lv2_uri: Some("https://acme.example/lv2/custom-gain".to_string()),
        };
        let id = derive_plugin_identity(&input, &overrides).unwrap();
        assert_eq!(id.name, "Custom Gain");
        assert_eq!(id.vendor, "Acme Audio");
        assert_eq!(id.version, "2.3.4");
        assert_eq!(id.description, "Custom description");
        assert_eq!(id.url, "https://acme.example");
        assert_eq!(id.clap_id, "com.acme.custom-gain");
        assert_eq!(id.vst3_fuid, custom_fuid);
        assert_eq!(id.au_manufacturer_str(), "Acme");
        assert_eq!(id.au_subtype_str(), "cg01");
        assert_eq!(id.lv2_uri, "https://acme.example/lv2/custom-gain");
    }

    #[test]
    fn non_printable_au_codes_are_rejected() {
        let input = EffectIdentityInput {
            entry_stem: "fx".to_string(),
            ..Default::default()
        };
        let bad = PluginIdentityOverrides {
            au_manufacturer: Some([0x00, b'A', b'B', b'C']),
            ..Default::default()
        };
        assert!(derive_plugin_identity(&input, &bad).is_err());

        for bad_code in [*b"Ab\"c", *b"Ab'c", *b"Ab\\c", *b"Ab$c"] {
            let bad_m = PluginIdentityOverrides {
                au_manufacturer: Some(bad_code),
                ..Default::default()
            };
            assert!(derive_plugin_identity(&input, &bad_m).is_err());
            let bad_s = PluginIdentityOverrides {
                au_subtype: Some(bad_code),
                ..Default::default()
            };
            assert!(derive_plugin_identity(&input, &bad_s).is_err());
        }
    }

    #[test]
    fn invalid_lv2_uris_are_rejected() {
        let input = EffectIdentityInput {
            entry_stem: "fx".to_string(),
            ..Default::default()
        };
        for bad_uri in [
            "https://example.com/<bad>",
            "https://example.com/a>b",
            "https://example.com/has space",
            "https://example.com/tab\there",
            "https://example.com/ctrl\x07char",
        ] {
            let overrides = PluginIdentityOverrides {
                lv2_uri: Some(bad_uri.to_string()),
                ..Default::default()
            };
            assert!(
                derive_plugin_identity(&input, &overrides).is_err(),
                "expected `{bad_uri}` to be rejected"
            );
        }
    }

    #[test]
    fn define_effect_plugin_overrides_propagate_and_yield_to_explicit_overrides() {
        let src = r#"
import { createPlugin, useDsp } from "gedk/std";

function CustomFx() {
  useDsp((input: SignalBus<2>): SignalBus<2> => input);
  return null;
}

export default createPlugin(CustomFx, {
  name: "Custom FX",
  description: "Custom FX",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
  plugin: {
    id: "com.acme.custom-fx",
    vst3Fuid: "01020304-0506-0708-090A-0B0C0D0E0F10",
    auManufacturer: "Acme",
    auSubtype: "cfx1",
    lv2Uri: "https://acme.example/plugins/custom-fx",
    vendor: "Acme Audio",
  },
});
"#;
        let mut mods = gedk_fx_compiler::MemoryModules::new();
        mods.insert("custom_fx.gedk", src);
        let dsp = gedk_fx_compiler::compile_native_rust_dsp(
            "custom_fx.gedk",
            &mods,
            &gedk_fx_compiler::NativeDspOptions::default(),
        )
        .expect("compile native rust dsp");
        let input = EffectIdentityInput::from_native_meta("custom_fx", &dsp.meta);

        let id = derive_plugin_identity(&input, &PluginIdentityOverrides::default())
            .expect("derive identity from createPlugin.plugin");
        assert_eq!(id.clap_id, "com.acme.custom-fx");
        assert_eq!(id.vst3_fuid_hex(), "0102030405060708090A0B0C0D0E0F10");
        assert_eq!(id.au_manufacturer_str(), "Acme");
        assert_eq!(id.au_subtype_str(), "cfx1");
        assert_eq!(id.lv2_uri, "https://acme.example/plugins/custom-fx");
        assert_eq!(id.vendor, "Acme Audio");

        let explicit = PluginIdentityOverrides {
            clap_id: Some("com.override.fx".to_string()),
            au_subtype: Some(*b"ov99"),
            ..Default::default()
        };
        let overridden = derive_plugin_identity(&input, &explicit).expect("explicit override");
        assert_eq!(overridden.clap_id, "com.override.fx");
        assert_eq!(overridden.au_subtype_str(), "ov99");
        assert_eq!(overridden.au_manufacturer_str(), "Acme");
        assert_eq!(overridden.vendor, "Acme Audio");
    }

    #[test]
    fn editing_author_keeps_derived_ids_stable() {
        let before = EffectIdentityInput {
            entry_stem: "stereo_lowpass".to_string(),
            description: Some("Stereo lowpass".to_string()),
            author: Some("Alice".to_string()),
            ..Default::default()
        };
        let after = EffectIdentityInput {
            author: Some("Alice & Bob".to_string()),
            ..before.clone()
        };
        let a = derive_plugin_identity(&before, &PluginIdentityOverrides::default()).unwrap();
        let b = derive_plugin_identity(&after, &PluginIdentityOverrides::default()).unwrap();
        assert_eq!(a.clap_id, "com.gedk.stereo-lowpass");
        assert_eq!(a.clap_id, b.clap_id);
        assert_eq!(a.vst3_fuid, b.vst3_fuid);
        assert_eq!(a.au_subtype, b.au_subtype);
        assert_eq!(a.lv2_uri, b.lv2_uri);
        assert_eq!(a.vendor, "Alice");
        assert_eq!(b.vendor, "Alice & Bob");
    }
}
