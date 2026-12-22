//! Embedded canonical `gedk/std` modules from `stdlib/`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdlibModule {
    pub specifier: &'static str,
    pub subpath: Option<&'static str>,
    pub id: &'static str,
    pub source: &'static str,
    pub description: &'static str,
}

pub const MANIFEST_JSON: &str = include_str!("../../../stdlib/manifest.json");

pub const MODULES: &[StdlibModule] = &[
    StdlibModule {
        specifier: "gedk/std",
        subpath: None,
        id: "@gedk/std/index.gedk",
        source: include_str!("../../../stdlib/index.gedk"),
        description: "Umbrella barrel re-exporting all gedk standard library modules",
    },
    StdlibModule {
        specifier: "gedk/std/math",
        subpath: Some("math"),
        id: "@gedk/std/math.gedk",
        source: include_str!("../../../stdlib/math.gedk"),
        description: "Numerically safe math, unit conversions, smoothing, and DC blocking",
    },
    StdlibModule {
        specifier: "gedk/std/combinators",
        subpath: Some("combinators"),
        id: "@gedk/std/combinators.gedk",
        source: include_str!("../../../stdlib/combinators.gedk"),
        description: "Higher-order signal routing combinators (chain, pipeDsp, wetDry, parallel, midSide, stereo, oversample2x, withMeter)",
    },
    StdlibModule {
        specifier: "gedk/std/osc",
        subpath: Some("osc"),
        id: "@gedk/std/osc.gedk",
        source: include_str!("../../../stdlib/osc.gedk"),
        description: "Anti-aliased PolyBLEP/PolyBLAMP oscillators, variable-shape, hard-sync, impulse train, stepped noise, and LFSR noise",
    },
    StdlibModule {
        specifier: "gedk/std/synthesis",
        subpath: Some("synthesis"),
        id: "@gedk/std/synthesis.gedk",
        source: include_str!("../../../stdlib/synthesis.gedk"),
        description: "Additive, 2-D wavetable, wave-terrain, formant, VOSIM, grainlet, phase-distortion, and 4-operator FM synthesis",
    },
    StdlibModule {
        specifier: "gedk/std/lfo",
        subpath: Some("lfo"),
        id: "@gedk/std/lfo.gedk",
        source: include_str!("../../../stdlib/lfo.gedk"),
        description: "Audio-rate LFOs and modulation scaling helpers",
    },
    StdlibModule {
        specifier: "gedk/std/envelopes",
        subpath: Some("envelopes"),
        id: "@gedk/std/envelopes.gedk",
        source: include_str!("../../../stdlib/envelopes.gedk"),
        description: "Sample-accurate ADSR/AR/decay envelopes and peak/RMS followers",
    },
    StdlibModule {
        specifier: "gedk/std/modulation",
        subpath: Some("modulation"),
        id: "@gedk/std/modulation.gedk",
        source: include_str!("../../../stdlib/modulation.gedk"),
        description: "Edge detectors, sample-and-hold, easing, keyframes, function/segment generators, Lorenz chaos, clocked randoms, pitch/hysteresis quantizers, and fractional tick clocks",
    },
    StdlibModule {
        specifier: "gedk/std/filters",
        subpath: Some("filters"),
        id: "@gedk/std/filters.gedk",
        source: include_str!("../../../stdlib/filters.gedk"),
        description: "One-pole, Cytomic TPT SVF, biquad EQ, and DC-blocker filter stages",
    },
    StdlibModule {
        specifier: "gedk/std/distortion",
        subpath: Some("distortion"),
        id: "@gedk/std/distortion.gedk",
        source: include_str!("../../../stdlib/distortion.gedk"),
        description: "Soft/hard clipping, overdrive, fuzz, wavefolder, bitcrusher, and multi-mode distortion",
    },
    StdlibModule {
        specifier: "gedk/std/time",
        subpath: Some("time"),
        id: "@gedk/std/time.gedk",
        source: include_str!("../../../stdlib/time.gedk"),
        description: "Fractional delay primitives, delay, ping-pong, chorus, flanger, ensemble, wow & flutter, tremolo, auto-pan, comb, allpass, diffuser, Schroeder reverb, and plate reverb",
    },
    StdlibModule {
        specifier: "gedk/std/texture",
        subpath: Some("texture"),
        id: "@gedk/std/texture.gedk",
        source: include_str!("../../../stdlib/texture.gedk"),
        description: "Freezable circular buffers, granular synthesis, delay-line pitch shifting, looping delay, and multitap delay",
    },
    StdlibModule {
        specifier: "gedk/std/dynamics",
        subpath: Some("dynamics"),
        id: "@gedk/std/dynamics.gedk",
        source: include_str!("../../../stdlib/dynamics.gedk"),
        description: "Gain, compressor, limiter, and noise gate stages",
    },
    StdlibModule {
        specifier: "gedk/std/physical",
        subpath: Some("physical"),
        id: "@gedk/std/physical.gedk",
        source: include_str!("../../../stdlib/physical.gedk"),
        description: "Physical modeling modal resonator bank, waveguide string, and bow, blow, strike, and pluck exciters",
    },
    StdlibModule {
        specifier: "gedk/std/instruments",
        subpath: Some("instruments"),
        id: "@gedk/std/instruments.gedk",
        source: include_str!("../../../stdlib/instruments.gedk"),
        description: "Polyphony combinator, voice builders, and complete functional synthesizers",
    },
    StdlibModule {
        specifier: "gedk/std/hooks",
        subpath: Some("hooks"),
        id: "@gedk/std/hooks.gedk",
        source: include_str!("../../../stdlib/hooks.gedk"),
        description: "Composable declarative TSX hooks and drop-in control strip components",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_modules_match_manifest() {
        let manifest: serde_json::Value = serde_json::from_str(MANIFEST_JSON).unwrap();
        let listed = manifest["modules"].as_array().unwrap();
        assert_eq!(listed.len(), MODULES.len());
        for (entry, embedded) in listed.iter().zip(MODULES.iter()) {
            assert_eq!(entry["specifier"].as_str().unwrap(), embedded.specifier);
            assert_eq!(entry["id"].as_str().unwrap(), embedded.id);
            assert_eq!(entry["subpath"].as_str(), embedded.subpath);
        }
    }
}
