# gedk Language Conformance Suite

`conformance/` defines a compiler-independent, black-box conformance suite for the `gedk` language. Any compiler implementation (Rust or non-Rust) can validate its conformance against this suite by implementing a small adapter that feeds `.gedk` module bundles from these manifests into the compiler and verifies observable external outcomes.

## Suite Layout

- `conformance/index.json` — master index listing the schema version (`1`), spec version, and suite files.
- `conformance/diagnostics.json` — invalid and retired `.gedk` bundles with expected canonical diagnostic code(s) and severity.
- `conformance/descriptors.json` — valid `.gedk` bundles with expected static plug-in metadata (name, audio I/O layout, resolved Parameter IDs, 31-bit wire IDs, DAW parameter groups, persisted state keys/kinds, panel sizes, meter probes, display buffers).
- `conformance/behavioral.json` — valid DSP and MIDI `.gedk` bundles with deterministic stimulus scripts, optional modular shard `"includes": [...]` (under `conformance/behavioral/*.json`), expected audio outputs and/or property assertions (within `tolerance`), MIDI outputs, and host reports.

## Behavioral Fixture Schema (`schemaVersion: 1`)

All fields beyond the original literal `inputs` / `expectedOutputs` form are strictly additive so existing fixtures remain valid without bumping `schemaVersion`.

### Modular Sharding (`includes`)

`conformance/behavioral.json` may declare an optional `"includes": ["behavioral/<shard>.json", ...]` array alongside `"cases": [...]`. Each included file has the same `{ "cases": [...] }` shape and is merged in declaration order. All case `id`s MUST be globally unique across the root manifest and all included shards.

### Multi-Sample-Rate Verification (`sampleRates`)

- `sampleRate`: primary sample rate in Hz (required, finite, `> 0`).
- `sampleRates`: optional array of additional sample rates in Hz (e.g. `[44100, 48000, 96000, 192000]`).
- Runners evaluate the primary `sampleRate` first, followed by each unique rate in `sampleRates`, resetting all DSP state, MIDI queues, and parameters back to defaults before each rate.
- Literal `expectedOutputs`, `expectedMidiOut`, and `expectedReport` apply at the primary `sampleRate` only.
- `expectedProperties` and cross-target sample parity (`|rust - jsfx| <= tolerance`) apply at **every** evaluated sample rate.

### Special Float Values (`params` and `paramScript`)

Because JSON numbers cannot encode IEEE-754 non-finite values, parameter values in both `params` and `paramScript[*].value` accept either a JSON number or one of the canonical strings:

- `"NaN"` → IEEE-754 quiet NaN
- `"Infinity"` or `"+Infinity"` → `+∞`
- `"-Infinity"` → `-∞`

### Timed Parameter Automation (`paramScript`)

`paramScript` is a monotonically non-decreasing array of `{ "frame": usize, "param": string, "value": number | SpecialFloat }` entries. All entries sharing the same `frame` take effect immediately before rendering `frame`, and `frame` MUST be `< totalFrames` at every evaluated sample rate.

### Deterministic Stimulus Generator (`stimulus`)

A behavioral case specifies either literal `inputs` OR `stimulus` (mutually exclusive):

```json
{
  "frames": 1024,
  "channels": [ ... ]
}
```

or sample-rate-independent duration:

```json
{
  "durationMs": 50.0,
  "channels": [ ... ]
}
```

- Exactly one of `frames` (positive integer) or `durationMs` (positive finite float, resolving to `ceil(durationMs * sampleRate / 1000)` frames) MUST be set.
- `channels` is an array of per-channel generators. An empty array `[]` denotes a 0-input generator or instrument plug-in (`inputs={[]}`), which still renders `frameCount` output frames.
- Supported `kind` variants:
  - `{ "kind": "silence" }` — `0.0` for all `n`.
  - `{ "kind": "impulse", "amplitude"?: 1.0, "offset"?: 0 }` — `amplitude` at `n == offset`, `0.0` elsewhere.
  - `{ "kind": "step", "amplitude"?: 1.0, "offset"?: 0 }` — `amplitude` for `n >= offset`, `0.0` for `n < offset`.
  - `{ "kind": "sine", "freqHz": f, "amplitude"?: 1.0, "phaseRad"?: 0.0 }` — `amplitude * sin(2 * PI * freqHz * (n / sampleRate) + phaseRad)`.
  - `{ "kind": "noise", "seed"?: 12345, "amplitude"?: 1.0 }` — exact 31-bit Park-Miller LCG:
    - Clamp `seed` to `[1, 2147483646]` as initial `state`.
    - For each frame `n`: `state = (state * 48271) % 2147483647`, `sample = amplitude * (state / 1073741823.5 - 1.0)`.

### Property Assertions (`expectedProperties`)

`expectedProperties` is an optional array with one entry per output channel (`expectedProperties[ch]` checks output channel `ch`). Every field is optional:

- `allFinite: true` — every sample in the channel satisfies `v.is_finite()`.
- `peakAbsMax: f64` — `max_i |x[i]| <= peakAbsMax`.
- `rms: { min?, max?, startFrame?, endFrame? }` — `sqrt(mean(x[start..end]^2))` lies within `[min, max]` (default window `[0, len)`).
- `dcAbsMax: f64` — `|mean(x)| <= dcAbsMax`.
- `fundamentalHz: { targetHz, centsTolerance, startFrame?, skipMs?, endFrame? }` — normalized autocorrelation peak around `sampleRate / targetHz` (`[0.85, 1.15]` lag window) with parabolic sub-sample interpolation; measured frequency satisfies `|1200 * log2(measuredHz / targetHz)| <= centsTolerance`. At most one of `startFrame` or `skipMs` (`ceil(skipMs * sampleRate / 1000)`) may be specified.
- `silentAfter: { frame?, ms?, threshold }` — `|x[i]| <= threshold` for all `i >= start`, where exactly one of `frame` or `ms` (`ceil(ms * sampleRate / 1000)`) is set.
- `matchesChannel: { channel, tolerance }` — `|x_ch[i] - x_other[i]| <= tolerance` for every sample `i`.

## Capabilities & Targets

Each fixture declares a `capability` (`core`, `dsp`, `midi`, `ui`, `jsfx-escape-hatch`) and diagnostic cases may optionally declare a `target` (`any`, `jsfx`, `rust`). Compilers that target a subset of backends may skip cases outside their declared capabilities while reporting coverage clearly.
