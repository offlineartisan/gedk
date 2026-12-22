# gedk language semantics

gedk is a single, React-like declarative language (`.gedk`, parsed as TSX) that compiles audio effects, instruments, MIDI processors, and `telephx-ui-react` panels to REAPER JSFX (`--target jsfx`), pure-Rust native DSP (`--target rust`), and compiled native UI (`--target native-ui`). JSFX and EEL2 are compilation details of the `jsfx` target—authors write React-style components, declarative hooks, and pure composable DSP functions.

## Cases that match TypeScript

The compiler lowers these expressions so they behave as TypeScript does across targets:

- `===` and `==` compare exactly. EEL2 `==` treats values within `0.00001` as equal, so the `jsfx` emitter uses exact comparison.
- `%` keeps the fraction and the sign of the dividend. EEL2 `%` works on integers, so the compiler lowers float remainder explicitly.
- `^` is bitwise XOR and `**` is exponentiation (in EEL2, `^` is exponentiation and `~` is XOR).
- `a && b` and `a || b` return one of the operands rather than collapsing to `0` or `1`.
- `x++` returns the old value, and `++x` returns the new value (in UI event handlers and helpers).
- An operator evaluates its left operand before its right operand runs.
- `break`, `continue`, and early `return` work in UI helper loops and functions.
- Compile-time constants fold with TypeScript rules, including 32-bit bitwise operators.

## Cases that differ

| TypeScript code | TypeScript result | gedk result |
| --- | --- | --- |
| `x / 0` | `Infinity` or `NaN` | `0` |
| `x % 0` | `NaN` | `0` |
| `Math.sqrt(x)` for `x < 0` in functional DSP | `NaN` | `0` |
| `Math.log(x)` / `Math.log10(x)` / `Math.log2(x)` for `x <= 0` in functional DSP | `-Infinity` or `NaN` | `0` |
| `a \| b`, `a & b`, `a ^ b`, `~a`, `<<`, `>>` at run time on `--target jsfx` | 32-bit integer math | 64-bit integer math, so values past `2^31` do not wrap |
| Truthiness in UI conditions (`if (x)`) | `NaN` is false | In functional DSP, `x !== 0 && !isNaN(x)` (`NaN` is false); in `--target jsfx` UI code, `NaN !== 0` evaluates true |
| `subscribedBuf[i]` with out-of-range or non-finite runtime index `i` | `undefined` | `0.0` (per-buffer bounds-checked read; constant out-of-range index is a compile error) |
| A UI `while` loop over 1,048,576 iterations on `--target jsfx` | runs to completion | EEL2 stops the loop |
| A local `let x: number;` without an initializer (UI code) | `undefined` | `0` |
| A boolean at run time on `--target jsfx` | `true` or `false` | `1` or `0` |
| `${0.1 + 0.2}` in a template literal | `"0.30000000000000004"` | `"0.3"` (formatted with `%.15g`; use `x.toFixed(n)` for fixed decimals) |

## Plug-in entry and discovery

Every entry module exports a default `createPlugin(...)` call imported from `"gedk/std"`:

```ts
export default createPlugin(Gain, {
  name: "Gain",
  description: "Clean stereo gain utility",
  version: "1.0.0",
  author: "Example Audio",
  tags: ["utility", "gain"],
  inputs: ["In L", "In R"],
  outputs: ["Out L", "Out R"],
  plugin: { id: "com.example.gain", vendor: "Example Audio" },
});
```

- **Root contract**: `createPlugin(Root, props, options?)` must be the entry module's default export. `Root` is a user-defined component function: it declares parameters with `useParam` and binds DSP with `useDsp`, and returns nothing. Passing a built-in layout container (`Column`, `PluginGrid`, etc.) is a compile error.
- **Metadata props (`PluginProps`)**: `name` (required), `description`, `version`, `author`, `tags`, `inputs`/`outputs` (mutually exclusive with `buses`), and `plugin` (`{ id?, vst3Fuid?, vendor? }`) are compile-time constants in the `props` object literal. The compiler extracts them for plug-in descriptors and headers and also passes them to `Root` as its props.
- **Options**: the optional third argument `{ refreshHz?, fontFeatures? }` sets the panel refresh rate (default `30` Hz) and panel-wide OpenType font features (`"tnum"`, `["tnum", "zero"]`, etc.).
- **Deprecated JSX root**: `createPlugin(<Root name="Gain" ... />, options?)` still compiles, with a `jsx-deprecated` warning. Its JSX props are the metadata props, and `options` is its second argument.
- **Folder `index.gedk` discovery**: inside a source folder, the compiler discovers both top-level `*.gedk` files (excluding `*.stories.gedk` and `*.d.ts`) and direct subfolder `*/index.gedk` entry modules. Files inside subfolders other than a direct `index.gedk` are treated as shared modules and only compiled when imported.
- **Root layout sizing**: window dimensions derive directly from the root element returned by `<Root>`:
  - A fixed-size root layout container (`<Column width={320} height={180}>`, `<Box>`, `<Row>`, `<Stack>`) defines a single panel size.
  - A root `<PluginGrid>` defines responsive panel sizes (`sm`, `md`, `lg`) automatically.
  - A root `<JSFXPanel>` from `"gedk/jsfx"` emits no `@gfx` section (`--target jsfx` only).

## Parameters, namespaces, and wire IDs

- **`useParam(info)`**: declares a host-automatable parameter (`Param`) inside a component or custom hook (`use[A-Z]*`). `info` accepts either range options (`id?`, `name`, `unit?`, `default?`, `min?`, `max?`, `step?`, `hidden?`, `scale?: "log" | "sqr"`, `center?`, `exponent?`) or choice options (`id?`, `name`, `unit?`, `choices`, `default?`, `hidden?`).
- **Stable string `param.id`**: every parameter has a stable dot-joined string ID whose segments match `^[a-zA-Z0-9_-]+$` (`.` is reserved strictly as the hierarchy separator). When `id` is omitted, the compiler derives a deterministic ASCII slug from `name`. Inside `"gedk/std/hooks"`, explicit `id` options are decoupled from display `name` prefixes.
- **Declarative scoping (`<Namespace>` and `useScope`)**:
  - `<Namespace id="left">...</Namespace>` (imported from `"gedk/std"`) statically prefixes every nested `useParam` ID and `usePersistedState` key inside its JSX subtree (`left.cutoff`, `left.gain`) with zero ambient global runtime stack.
  - `const scope = useScope(id?, parent?)` returns an explicit local `ScopeHandle` (`{ id, useParam, usePersistedState, useScope }`) that inherits any enclosing `<Namespace>` or explicit `parent` handle.
- **Frozen CLAP and VST3 wire IDs**: native plug-ins persist presets under the full string `param.id` and hash `param.id` to a 31-bit wire ID (`nih_plug::wrapper::util::hash_param_id`). The compiler rejects duplicate `param.id` values, duplicate `usePersistedState` keys, colliding 31-bit hashes, and hashes inside VST3's reserved MIDI CC range (`0x7FFF_F7E0..0x8000_0000`). Parent scope segments join with `/` to populate DAW parameter groups (CLAP `module` paths and VST3 `ParamUnits`).
- **Read/write rules**: interactive UI controls bind via `param={...}`. UI event handlers (`onClick`, `onKeyDown`, etc.) may assign `param.value = ...`, while functional DSP and MIDI processors remain strictly read-only.
- **Hooks rules**: calling `useParam`, `useDsp`, `useMidi`, `useSignal`, `usePersistedState`, `useAudioAsset`, `useHostState`, `useState`, `useRef`, or `useScope` inside a runtime conditional (including early-return continuations) or loop is a compile error.

## Functional DSP and Signal Graph IR

### `useDsp` and `useSignal` wiring

- `const dsp = useDsp(process, params?)` binds at most one pure functional DSP processor per plug-in. `process` may be a local, imported, prop-forwarded, or inline function.
- Each entry in `params` must resolve to a `useParam` handle, `param.value`, a compile-time numeric constant, or an `AudioAsset` handle from `useAudioAsset`. Passing UI `useState`, `useRef`, `useMemo`, `usePersistedState`, `useHostState`, or `useSignal` values into `useDsp` is a compile error (`dsp-param-not-automatable`). Omit `params` when `process` takes no parameter object.
- `process` receives `input: SignalBus<N>` (or zero parameters when `N = 0` and `params` is omitted) and an optional typed `params` object, returning either bare audio (`SignalBus<M>`, or a single `Signal` when `M = 1`) or `{ output, signals?, report? }`. `N` and `M` must match the flat input and output channel counts declared on `<Root>` (defaulting to stereo `2 -> 2` when omitted).
- `useDsp` returns an object of compile-time typed `SignalRef<Signal>` and `SignalRef<SignalBuffer>` handles matching the keys of `signals`.
- `useSignal(ref, options?)` subscribes any UI component (including child components that receive `SignalRef` props) across the audio-to-UI boundary:
  - `SignalRef<Signal>` returns a read-only `number` backed by a Panel link meter probe (`options?: { name?, min?, max? }`).
  - `SignalRef<SignalBuffer>` returns a read-only `SubscribedBuffer` (`options?: { name? }`) that binds to `<Scope>`, `<SpectrumDisplay>`, `<BandMeter>`, `<Goniometer>`, and `<ResponseCurve>` (with compile-time read-count validation against buffer length, including `2 * points` on `Goniometer`) and supports `.length` plus bounds-checked `buf[i]` reads (constant out-of-range indices are compile errors; dynamic out-of-range or non-finite indices return `0.0`).
  - Subscribing to the same `SignalRef` more than once reuses the underlying tap when options match or are omitted, and rejects conflicting `name`/`min`/`max` options.
  - Unsubscribed entries in `signals` (including stateful `delay`, `feedback`, `rdtable`, and `fftMagnitude` subgraphs used only by them) are pruned before validation and codegen, incurring zero state, memory, or CPU cost.

### `SignalBus<N>` chaining and channel wiring

- `Signal` aliases `number`, so standard arithmetic works directly. `SignalBus<N>` is a fixed-length readonly tuple of `N` signals (up to 64 channels) with chainable methods that erase completely at compile time.
- `.split(M)` fans `N` channels cyclically to `M` (`out[j] = in[j % N]`, requiring `M > 0`, `N > 0`, `M % N === 0`, `M <= 64`).
- `.merge(M)` sums `N` channels cyclically into `M` in left-to-right order (`out[j] = sum_k in[j + k * M]`, requiring `M > 0`, `N > 0`, `N % M === 0`). `.sum()` is `.merge(1)` and is absent on `SignalBus<0>`.
- `.concat(other)` appends channels left-to-right up to 64 channels. `.zip(other, fn)` combines matching channels element-wise.
- `.swap()` (stereo `SignalBus<2>` only) swaps channels `[r, l]` without clobbering unread inputs.
- `.pan(pos)` (mono `SignalBus<1>` only) maps mono to stereo with one equal-power law on both targets: `angle = (min(max(pos, -1), 1) + 1) * (Math.PI / 4)`, `left = x * Math.cos(angle)`, `right = x * Math.sin(angle)`.
- `.map(fn)` preserves `SignalBus<N>` width; `.pipe(fn)` forwards the bus to a reusable DSP stage function.

### Stateful primitives, strict selection, and control flow

- `z1(x)` / `.z1()` delays a signal by 1 sample, initialized to `+0.0`.
- `delay(x, samples, maxSamples?)` / `.delay(samples, maxSamples?)` allocates a compiler-managed delay line. Without `maxSamples`, interval analysis must prove a finite non-negative upper bound; statically negative or unbounded delays fail at compile time.
- `feedback(step)` / `.feedback((prev, input) => next)` provides simultaneous causal feedback with an implicit 1-sample delay (`+0.0` at `t = 0`). All next values compute before advancing state, making zero-delay algebraic loops impossible.
- `rdtable(size, init, index)` builds a compile-time or init-time read-only lookup table of positive constant integer `size`. `init` may reference only its index parameter, constants, and `host.sampleRate`; capturing audio inputs, parameters, transport fields, or stateful primitives is a compile error.
- `select(cond, whenTrue, whenFalse)` / `.select(cond, whenFalse)` is always strict: both operands evaluate and advance nested state on every sample.
- `?:`, `&&`, and `||` require stateless conditional branches (unless the condition is compile-time constant); stateful primitives inside non-strict operators are rejected.
- `if`/`else` inside functional DSP is allowed only on compile-time constant conditions. Runtime `if`/`else`, runtime loops (`for`/`while`/`do`), `let` reassignment, mutable module globals, and non-deterministic builtins (`Math.random`) are rejected inside DSP.

### Unified numeric and index saturation contract

- Compile-time folding, `--target rust`, and `--target jsfx` share one numeric contract: division and remainder by `0` evaluate to `+0.0`, `Math.sqrt(x < 0) = 0`, `Math.log`/`Math.log10`/`Math.log2` for `x <= 0` evaluate to `0`, `Math.min`/`Math.max` match IEEE `f64::min`/`f64::max`, truthiness is `x !== 0 && !isNaN(x)`, and comparisons produce exact `0.0` or `1.0`.
- `delay`, `rdtable`, and `audioTable` share one index saturation policy on both targets: non-finite values (`NaN`, `±Inf`) map to `0`, finite values truncate toward zero in `f64`, and the truncated `f64` saturates to `[0, U]` before narrowing to an integer index.
- `ringBuffer(signal, length)` publishes a chronological ring buffer of `length` samples. `indexedBuffer(length, index, value)` writes `value` at `index` and drops writes as a no-op when `index` is non-finite or its truncated value lies outside `[0, length - 1]`.
- Across targets (`--target rust` vs `--target jsfx`), finite outputs match within `1e-9`, `NaN` matches `NaN`, and signed infinities match sign (EEL2 flushes subnormals below `2^-1021` to `0.0`). On Native DSP, scalar and chunk-vectorized (`[f64; K]` SoA lane-packed) modes produce bit-identical `f64` outputs across arbitrary block splits.

### Per-target rate classification and automation guarantees

- Every `SignalGraph` node is classified into `Const`, `Init`, `Block` (tracking parameter and transport dependencies separately), or `Sample` rate.
- On **Native DSP** (`--target rust`), parameter-dependent and mixed parameter+transport expressions refresh inside `apply_sliders()`, keeping automated parameter ramps accurate while non-ramping spans dispatch through `NativeDsp::process_block`.
- On **JSFX** (`--target jsfx`), `Init` nodes and `rdtable` fills run in `@init`, parameter-only nodes run in `@slider`, transport and mixed nodes run in `@block`, and `Sample` nodes run in `@sample`.

### Functional MIDI voice signals

- Functional DSP graphs can read sample-accurate omni MIDI-in directly through built-in primitives: `midiGate()`, `midiNote()`, `midiFreq()`, `midiVelocity()`, `midiTrigger()`, `midiBend()`, `midiAftertouch()`, `midiModWheel()`, `midiCc(cc)` (`0 <= cc <= 127`), and polyphonic voice primitives `midiVoiceGate(voice, voices)`, `midiVoiceNote(voice, voices)`, `midiVoiceFreq(voice, voices)`, `midiVoiceVelocity(voice, voices)`, and `midiVoiceTrigger(voice, voices)` (`1 <= voices <= 16`, `0 <= voice < voices`).
- All `midiVoice*` calls within one graph must agree on `voices`. Voice allocation is deterministic and liveness-independent across both `--target rust` and `--target jsfx`: 256-slot priority queue with stable offset sorting, last-note-priority monophonic note stack, oldest-released-then-oldest-active polyphonic allocator with lowest-index tie-breaking, same-sample Note-On + Note-Off trigger preservation, and CC 120/123 panic release.
- In native plug-in builds, effects with surviving functional MIDI signals emit `SELF_MANAGED_MIDI = true` and `NVOICES = None`, streaming incoming MIDI directly into the graph's block-level queue.

### Custom declarative hooks (`use[A-Z]*`) and `"gedk/std"`

- Any module-level function whose originating declaration name matches `use[A-Z]*` (excluding built-in hooks) is classified as a custom declarative hook regardless of import aliases.
- Custom hooks expand statically in deterministic pre-order at each call site. Dynamic context tracking propagates through nested custom hooks so conditional hook calls fail with `use-param-in-dynamic-context`, and recursive hook cycles fail with `recursive-ui-hook`.
- Closures passed to `useDsp` or `useMidi` snapshot only immutable `const` bindings (`Param`, `param.value`, `AudioAsset`, compile-time constants, nested DSP closures, and static objects).
- `"gedk/std"` is bundled directly inside `gedk-fx-compiler` as real `.gedk` modules with 15 domain subpaths: `"gedk/std/math"`, `"gedk/std/combinators"`, `"gedk/std/osc"`, `"gedk/std/synthesis"`, `"gedk/std/lfo"`, `"gedk/std/envelopes"`, `"gedk/std/modulation"`, `"gedk/std/filters"`, `"gedk/std/distortion"`, `"gedk/std/time"`, `"gedk/std/texture"`, `"gedk/std/dynamics"`, `"gedk/std/physical"`, `"gedk/std/instruments"`, and `"gedk/std/hooks"`.
- Combinators (`chain`, `pipeDsp`, `wetDry`, `parallel`, `midSide`, `stereo`, `oversample2x`, `withMeter`) compose stages at compile time into a zero-allocation `SignalGraph`. Standard hooks (`useGain`, `useDistortion`, `useFilter`, `useLadderFilter`, `useLfo`, `useDelay`, `useChorus`, `useEnsemble`, `useReverb`, `usePlateReverb`, `useGranular`, `useCompressor`, `useEnvelope`, `useFunctionGenerator`, `useMonoSynth`, `usePolySynth`, `useFmSynth`, `usePluckSynth`, `useDrumSynth`) accept `{ id?, name?, scope?, ... }` and pair scoped parameters with `.stage` / `.withMod` / `.process` processors and drop-in `<*Controls>` UI strips.
- **Shared modulation with `poly(voices, voiceFn)`**: because `poly` unrolls `voiceFn` at compile time, any modulator evaluated *outside* `poly` (such as a single `lorenz(...)`, `functionGenerator(...)`, or `lfo(...)` signal) is instantiated once and shared coherently across every voice closure, whereas modulators evaluated *inside* `voiceFn` allocate independent per-voice state.

## Host context, host state, and host reporting

### Read-only `host.*` context (DSP and MIDI only)

`import { host } from "gedk/std"` exposes read-only audio-thread environment values inside `useDsp` and `useMidi`:

- `host.sampleRate` (`Init` rate, Hz)
- `host.blockSize` (`Block` rate, current audio block length in samples)
- `host.tempo` (`Block` rate, BPM, default `120`)
- `host.playState` (`Block` rate: `0` stopped/paused, `1` playing, `5` recording; JSFX also reports `2`/`6` paused states)
- `host.playPosition` (`Block` rate, seconds)
- `host.beatPosition` (`Block` rate, quarter-note beats)
- `host.timeSigNum` / `host.timeSigDenom` (`Block` rate, default `4` / `4`)

Reading `host.*` directly inside a UI component is a compile error (`host-context-in-ui`). To display sample rate, tempo, or transport position in a panel, publish it in `signals` from `useDsp` and read it with `useSignal(...)`.

### Host-provided panel state (`useHostState`)

`useHostState(key, defaultValue)` (imported from `"gedk/std"`) reads optional host-shell UI metadata on the panel thread. A single overloaded hook infers `number` or `string` from `defaultValue` and returns `defaultValue` on hosts that do not supply the key (including REAPER JSFX).

### Declarative host reporting (`report`)

A `useDsp` processor may return an optional `report` object (`HostReport`) alongside `output` and `signals`:

- `latencySamples?: Signal` — activation-fixed processing latency in samples (`Const` or `Init` rate only; sample-varying expressions are rejected). Reported to CLAP, VST3, Dynamic Device ABI v1, and JSFX `pdc_delay`.
- `tailSamples?: Signal | "none" | "infinite"` — activation-fixed reverb/delay tail length in samples (`Const` or `Init` rate), `"none"` (`0`), or `"infinite"`. Reported to CLAP, VST3, and the V1 Dynamic Device ABI tail extension (`tail_samples`).
- `gainReductionDb?: Signal` — live gain adjustment in dB (negative for attenuation, `0` unity, positive for boost) published to hosts that display per-plug-in gain-reduction meters (such as REAPER and CLAP/VST3 gain-reduction extensions).

## MIDI processing (`useMidi`)

`useMidi(process, params?)` (imported from `"gedk/std"`) registers at most one pure, stateless, allocation-free MIDI-to-MIDI processor per plug-in. It runs before `useDsp` on each audio block, feeding both the host MIDI output stream and any functional MIDI signals inside `useDsp`.

- **Unified MIDI 1.0 + MIDI 2.0 `MidiEvent` union**: continuous quantities use resolution-independent normalized floats so authors never shift 7-bit, 14-bit, 16-bit, or 32-bit integers:
  - Channel voice events: `"noteOn"` / `"noteOff"` (`velocity` in `[0, 1]`, optional `noteId`, `attributeType`, `attributeData`), `"cc"` (`controller: 0..127`, `value: [0, 1]`), `"pitchBend"` (`value: [-1, 1]`, `0` = exact center), `"aftertouch"` (`pressure: [0, 1]`), `"polyAftertouch"` (`note`, `pressure: [0, 1]`), `"programChange"` (`program: 0..127`, optional `bankMsb`/`bankLsb`).
  - Expressive & per-note events: `"perNotePitchBend"` (`semitones: [-128, 128]`), `"perNoteCc"` (`index: 0..255`, `registered: boolean`, `value: [0, 1]`), `"perNoteManagement"` (`detach`, `reset`, strictly MIDI 2.0), and `"noteChoke"` (CLAP voice choke with optional wildcard `channel`/`note`/`noteId`).
  - Opaque passthrough: `"other"` (`format: "sysex" | "midi1" | "ump"`, `length`) lets a processor inspect, forward (`return ev`), or drop (`return null`) bounded SysEx or unrecognized packets with zero heap allocation.
  - Additive UMP `group?: number` (`0..15`, default `0` on MIDI 1.0 targets) is preserved automatically by `{ ...ev, ... }` spreads.
- **Return shape and hard caps**: `process` returns `MidiEvent`, `null` (filter/drop), or a bounded array of up to `MAX_MIDI_FANOUT = 8` output events emitted in order at the input's sample offset. Runtime wrappers enforce `MAX_SYSEX_BYTES = 512` and `MAX_MIDI_EVENTS_PER_BLOCK = 1024` with zero audio-thread heap allocations.
- **MIDI-only plug-ins**: set `inputs={[]} outputs={[]}` on `<Root>` when a plug-in processes MIDI without audio channels.

## Spectral analysis (`fftMagnitude`)

`fftMagnitude(signal, opts)` (imported from `"gedk/std"`) is a deterministic functional DSP primitive that produces a `SignalBuffer` of `size / 2` positive-frequency magnitude bins (DC through Nyquist − 1 bin), read in UI panels via `useSignal(dsp.bins)` and `<SpectrumDisplay>`.

- **Compile-time constant options**:
  - `size`: power-of-two FFT size in `64..=8192`.
  - `hop?`: hop interval in samples (`1..=size`, default `size / 2`).
  - `window?`: periodic analysis window (`"hann"` default, `"hamming"`, `"blackman"`, or `"rect"`).
  - `db?`: when `true`, outputs decibel magnitudes clamped to `floor`; when `false` (default), outputs linear magnitudes.
  - `floor?`: lower dB floor when `db: true` (default `-120`).
- **Dynamic smoothing**: `smoothing?` accepts a `Const` or `Block`-rate `Signal` (such as `p.smoothing` from `useParam`), clamped to `[0, 1)` (default `0`).
- **Cross-target determinism and pruning**: `--target rust` and `--target jsfx` run the same windowed radix-2 magnitude analysis (with JSFX block-boundary alignment managed automatically by the compiler), and an unsubscribed `fftMagnitude` branch is pruned with zero CPU or memory cost.

## Persisted state (`usePersistedState`)

`const [value, setValue] = usePersistedState(key, initial)` (imported from `"gedk/std"`, or `scope.usePersistedState(key, initial)`) declares panel-owned, versioned non-parameter state that survives host project and preset save/reload without exposing a DAW automation lane.

- **Supported value types**: `number`, `boolean`, `string`, or fixed-length `readonly number[]`.
- **Scoping and uniqueness**: `key` must be a compile-time constant matching the parameter segment grammar (`^[a-zA-Z0-9_-]+$`), prefixed automatically by any enclosing `<Namespace>` or `useScope`. Duplicate resolved keys are a compile error.
- **Persistence contract**: state is serialized as versioned host state across CLAP, VST3, Standalone, and REAPER JSFX (replacing legacy `@serialize` / `file_var`). Use `useParam` for automatable audio controls and `usePersistedState` for UI-owned state such as held peaks, active tabs, or user notes.

## Embedded audio assets (`useAudioAsset` and `audioTable`)

- **`useAudioAsset(path, opts?)`**: declares a compile-time validated audio file resolved relative to the `.gedk` module. Supports uncompressed WAV (16/24/32-bit PCM and 32-bit IEEE float) and uncompressed AIFF identically across native builds, `ysfx`, and REAPER.
  - `opts?: { maxFrames?: number; truncate?: boolean }` enforces a frame-count ceiling per channel (truncating instead of failing when `truncate: true`).
  - Exposes compile-time constant properties `asset.length` (frames per channel), `asset.sampleRate` (Hz), and `asset.channels`.
- **`audioTable(asset, frame, channel?)`**: samples a validated `AudioAsset` inside `useDsp` using frame-indexed addressing (`channel` defaults to `0`). Both `frame` and `channel` follow the unified index saturation policy (non-finite maps to `0`; finite truncates toward zero and saturates to `[0, length - 1]` / `[0, channels - 1]`).
- **Packaging**: native builds embed decoded PCM data cleanly into the binary; `--target jsfx` stages asset data with zero runtime file I/O on the audio thread.

## Strings

String values in UI components (such as labels, formatted readouts, and `useState`/`usePersistedState` strings) behave as value types:

- Template literals format numbers with up to 15 significant digits (`%.15g`). Use `x.toFixed(n)` whenever you need a fixed number of decimal places.
- String parameters passed to helper functions are read-only.
- Strings support `.length`, `.charCodeAt(i)`, equality comparison, and template-literal interpolation.

## Panels

A panel is idiomatic gedk Rust, not `.gedk`. A device keeps its DSP in `<entry>.gedk` and its panel in `<entry>.panel.rs` beside it. The panel module defines a type named `Panel` that implements `gedk_fx_ui::DevicePanel` and gedk's `Render`:

```rust
use gedk_fx_ui::prelude::*;

use crate::params::{GAIN_DB, LEVEL};

pub struct Panel {
    device: Device,
}

impl DevicePanel for Panel {
    const SIZE: (u32, u32) = (320, 160);

    fn new(device: Device, _cx: &mut Context<Self>) -> Self {
        Self { device }
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = window.theme(cx.app());
        div()
            .size_full()
            .flex()
            .gap(px(16.0))
            .p(px(12.0))
            .bg(theme.background)
            .child(knob(&self.device, GAIN_DB).label("Gain"))
            .child(meter(&self.device, LEVEL).label("Level"))
    }
}
```

- `gedk plugin build` copies the panel into the generated crate as `src/panel.rs` and writes a `params` module. The module has one `ParamId` constant per slider, one `MeterId` per `defineMeter` and one `DisplayId` per `defineDisplayBuffer`. Each constant is named in SCREAMING_SNAKE_CASE after the source's `const`: `const gainDb = defineSlider(...)` becomes `params::GAIN_DB`.
- Section code writes meters with `meter.value = x` and display buffers with `buffer[i] = x`. A device with a Rust panel has no `gfx()`. A device with both is a build error.
- `gedk_fx_ui::prelude` has the device controls `knob`, `fader`, `toggle`, `choice`, `value_text`, `meter` and `scope`, with `Device`, the id types and `gedk::prelude`. A control edit is one host gesture: begin, changes, end. The controls take keyboard input and expose their roles and values to screen readers.
- CLAP, VST3 and the standalone app embed the panel in the host's window. The panel redraws when a parameter, meter or display changes. LV2 hosts show their generic controls for now.

## Deprecated JSX panels and `gedk dev`

JSX panels are deprecated. Each module that has one gets one `jsx-deprecated` warning, and they still compile. `gedk build` ignores them.

Every `.gedk` file is parsed as TSX. A deprecated panel uses `telephx-ui-react` layout primitives (`<Box>`, `<Row>`, `<Column>`, `<Stack>`, `<Card>`, `<PanelHeader>`, `<PluginGrid>`), controls (`<Knob>`, `<SliderControl>`, `<NumberRangeSlider>`, `<Button>`, `<Checkbox>`, `<Switch>`, `<Select>`, `<ButtonGroup>`, `<DragValue>`, `<TextInput>`), displays (`<Meter>`, `<Scope>`, `<SpectrumDisplay>`, `<BandMeter>`, `<ResponseCurve>`, `<TransferCurve>`, `<Goniometer>`, `<EnvelopeDisplay>`, `<WaveformDisplay>`), drawing primitives (`<Rect>`, `<Circle>`, `<Line>`, `<Arc>`, `<Text>`, `<Badge>`, `<Canvas>`), and UI hooks (`useState`, `useRef`, `useMemo`, `usePersistedState`, `useHostState`). Production builds compile straight to native GPUI, `gedk-fx-native-ui`, or JSFX `@gfx` with no React runtime.

Because `.gedk` is parsed as TSX, two standard TypeScript syntax rules apply:

- Use `expr as T` for type assertions; angle-bracket assertions (`<T>expr`) are parsed as JSX and rejected with an `angle-bracket-type-assertion` diagnostic.
- Write a trailing comma in generic arrow functions (`const id = <T,>(x: T) => x`) so `<T>` is not parsed as a JSX tag.

### GPU-native `<Scope>` and stateless `<Canvas>` (`DrawContext`)

- **`<Scope values={wave} ... />`** renders a trigger-stabilized real-time waveform oscilloscope directly from a `SubscribedBuffer` (`trigger?: "none" | "rising" | "falling"`, `triggerLevel?`, `samples?`, `min?`, `max?`, `color?`, `strokeWidth?`, `background?`, `borderColor?`, `grid?`, `gridColor?`), defaulting to live `tokens.*` colors that pass the palette audit out of the box.
- **`<Canvas onDraw={(ctx: DrawContext) => void} />`** provides a stateless vector drawing context in local `(0..ctx.width, 0..ctx.height)` logical pixels across GPUI, `gedk-fx-native-ui`, and JSFX `@gfx`.
  - Every primitive (`fillRect`, `strokeRect`, `fillRoundRect`, `strokeRoundRect`, `line`, `polyline`, `circle`, `arc`, `polygon`, `text`) takes an explicit `Color` (`tokens.*`, `themeColor(token, alpha?)`, `rgb`/`rgba`, or compile-time validated CSS color literals) so drawing never depends on mutable ambient pen state.
  - `polyline` and `polygon` accept either compile-time point tuples (`[[x0, y0], ...]`) or zero-allocation parametric callbacks `(count, (i) => [x, y], color, opts?)` that batch into one GPU path.
  - `ctx.clip(x, y, w, h, () => { ... })` intersects the active clip rectangle strictly for the callback body (max static nesting depth: 4), so clip state can never leak.

### Unstyled REAPER JSFX escape hatch (`"gedk/jsfx"`)

When authoring a REAPER-only utility that should use REAPER's native unstyled slider UI with zero `@gfx` section, import `<JSFXPanel>`, `<JSFXSlider>`, `<JSFXSelect>`, and `<JSFXMeter>` from `"gedk/jsfx"`:

- `<JSFXPanel>` compiles exclusively with `--target jsfx` (passing `--target rust` or `--target native-ui` is a compile error).
- Only `<JSFXSlider param={...} />`, `<JSFXSelect param={...} />`, and `<JSFXMeter />` may appear inside `<JSFXPanel>`.
- Any `useParam` declared in the component that is not rendered inside `<JSFXPanel>` is automatically emitted with REAPER's hidden `-` slider prefix.

### `gedk dev` preview vs compiled panels

`gedk dev` previews `.gedk` panels in a browser using real React and Fast Refresh while running the gedk compiler check on every save. Browser rendering approximates compiled panels for fast layout work. Verify exact output in `gedk host`, `gedk-ysfx-host`, or REAPER (`gedk reaper screenshot`) for these differences:

| Area | `gedk dev` (browser) | Compiled panel (Native UI / REAPER JSFX) |
| --- | --- | --- |
| Text and fonts | Browser font engine and subpixel antialiasing | DirectWrite / `gedk-fx-native-ui` / LICE font metrics |
| Geometry and rounding | CSS flexbox, SVG, and Canvas2D | Allocation-free layout math, GPU `DrawContext` paths, and integer-pixel JSFX `@gfx` |
| Audio harness | Browser harness or live `gedk-fx-host` telemetry bridge | Full real-time or offline DAW audio thread and host buffers |
| Reload lifecycle | React Fast Refresh preserves `useState` and parameters across edits | Compiled host lifecycle preserves `useParam` and `usePersistedState` across saves and hot-swaps |
| Keyboard input | Browser `keydown` events on focused elements | Native window key events or JSFX `gfx_getchar()` polling |
| Mouse wheel | DOM wheel sign (`deltaY`) | Native scroll deltas or host wheel detents |
| Unsupported React features | May execute in React if not blocked | Rejected at compile time (`<div>`, `useEffect`, `useContext`, portals, dynamic components, recursion, unbounded arrays) and shown in the `gedk dev` diagnostic overlay |

### `PluginGrid`

`PluginGrid` lays a panel out at three plug-in sizes from one area map for each size. It follows the `PluginGrid` of `telephx-ui-react`: the same props, the same map grammar, and the same numbers.

```tsx
<PluginGrid
  title="Sweep"
  sm={`
    freq res
    mix  mix
  `}
  md={`
    curve curve freq
    curve curve res
  `}
>
  <PluginGrid.Area name="curve"><ResponseCurve cutoff={freqNorm} /></PluginGrid.Area>
  <PluginGrid.Area name="freq"><Knob param={freq} /></PluginGrid.Area>
  <PluginGrid.Area name="res"><Knob param={res} /></PluginGrid.Area>
  <PluginGrid.Area name="mix"><Knob param={mix} /></PluginGrid.Area>
</PluginGrid>
```

- A map is rows of area names with white space between them. `.` or `...` is an empty cell. A name starts with a letter followed by letters, digits, `-`, or `_`.
- The compiler validates every map at compile time: ragged rows, non-rectangular areas, invalid area names, names with no `<PluginGrid.Area>`, an `sm` map whose row count does not divide `168`, or a grid with no map are compile errors.
- `sm` is the device strip (columns of 48 px, rows sharing 168 px, no gap, no padding, no header). `md` and `lg` are plug-in windows with a 40 px header and equal tracks (8 px gap / 12 px padding at `md`; 12 px gap / 16 px padding at `lg`).
- Colors follow live theme tokens automatically (`tokens.bg`, `tokens.border`, `tokens.accent`, text tokens).
- With no `size`, or with `size="auto"`, the grid picks its size each frame: height `<= 168` px is `sm`, width `>= 840` px and height `>= 480` px is `lg`, and anything else is `md`. A pinned `size` draws that layout in any box.
- A panel whose root element is a `<PluginGrid>` with no pinned size reports three sizes to native hosts (`sm`: `cols * 48 × 168`, `md`: `640 × 420`, `lg`: `960 × 600`), opening editors at `md`, while `--target jsfx` draws the `sm` strip.
- Each area's controls exist once across all maps, preserving state and in-progress drags across resizes. An area omitted from the active map runs no code in that frame (releasing any active drag cleanly on transition).
- A grid with no pinned size cannot appear inside a repeat (`range(n).map(...)`); a grid with a pinned size can.
- Inside an area, a `Knob` with no `size` defaults to `30`, `40`, or `68` px at `sm`, `md`, `lg`; a `Meter` with no `width` defaults to `4`, `6`, or `9` px per channel; and a display (`<Scope>`, `<SpectrumDisplay>`, `<ResponseCurve>`, `<Canvas>`) with no explicit size fills its area box.

The compiled panel differs from the React component in these places:

| Area | React component | Compiled panel |
| --- | --- | --- |
| Limit of `sm` | A height of 186 pixels or less: 168 of body and 18 of header | A height of 168 pixels or less. The panel has no header at `sm`. |
| Before the first measurement | Draws `md` | The panel knows its box in its first frame, so it has no such state. |
| Panel size | The page gives the box | A root `<PluginGrid>` reports `sm`/`md`/`lg` sizes directly to the host. |
| Resize during a drag | The control of the old size leaves the page, and the drag ends | The drag stays with its control, or the new size releases the control when its map leaves it out. |
| JSFX with a root grid | No such target | The strip in any box |
| A grid in a repeat | Each copy is a component of its own | An error for a grid with no pinned size |
| Header at `sm` | A bar of 18 pixels over the body | No header. The box is the body: the column count times 48 pixels, by 168 pixels. |
| Function child of an area | Gets the box of the area | An error. A display with no size takes the box of its area by itself. |
| Two areas with one name | The first one wins | An error |
| A child that is no area | Dropped | An error |
| Dev preview | The component itself | `gedk dev` has no `PluginGrid` yet |
| Tab order | Follows the reading order of the map | A compiled panel has no Tab traversal yet (gedk issue #377). The areas are in reading order for it. |

## Features the compiler rejects

The compiler reports an error for each of these features:

- **Imperative JSFX authoring**: `defineEffect`, `export function render()`, `<Dsp>`, `defineSlider`, `defineBuffer`, `defineConfig`, `defineResource`, imperative section hooks (`init`, `slider`, `block`, `sample`, `serialize`, `gfx`), raw `gfx_*` drawing calls, `spl0..spl63`, `reg00..reg99`, `gmem`, `_global`, `midirecv`/`midisend`, `file_*`, pointers (`pointer(...)`), and `class` / `new` declarations
- **Invalid entry roots**: passing a built-in container (`Column`, `PluginGrid`) to `createPlugin(...)` instead of a user-defined component, passing props that are not an object literal (`create-plugin-props-must-be-object`), or exporting more than one `createPlugin` entry per module
- **Hook rules violations**: calling `useParam`, `useScope`, `useDsp`, `useMidi`, `useSignal`, `usePersistedState`, `useAudioAsset`, `useHostState`, `useState`, or `useRef` inside runtime conditionals, early-return continuations, or loops; registering more than one `useDsp` or `useMidi` per plug-in
- **Boundary violations**: reading `host.*` inside UI components; writing `param.value` inside `useDsp` or `useMidi`; passing non-automatable UI state (`useState`, `useRef`, `usePersistedState`, `useSignal`) into `useDsp` or `useMidi` `params`; writing to a `useSignal` value or `SubscribedBuffer`
- **Invalid parameter/state IDs**: parameter or persisted-state segments outside `^[a-zA-Z0-9_-]+$`, duplicate resolved `param.id` or `usePersistedState` keys, colliding 31-bit CLAP/VST3 wire ID hashes, or hashes in VST3's reserved MIDI CC range (`0x7FFF_F7E0..0x8000_0000`)
- **Impure or unbounded functional DSP**: runtime `if`/`else`, runtime loops (`for`/`while`/`do`), `let` reassignment, mutable module globals, stateful primitives inside non-strict `?:`/`&&`/`||`, unbounded or statically negative `delay(...)`, impure `rdtable` initializers, sample-rate `latencySamples`/`tailSamples`, or `Math.random`
- **Target-specific mismatches**: importing `"gedk/jsfx"` (`<JSFXPanel>`, `<JSFXSlider>`, `<JSFXSelect>`, `<JSFXMeter>`) when building for `--target rust` or `--target native-ui`
- **Unsupported TypeScript and React features**: general runtime recursion (outside bounded compile-time unrolling in functional DSP), `async`/`await`, generators, `try`/`catch`/`throw`, `var`, `switch` (outside `useMidi` event dispatch), `for...of`, `for...in`, labels, angle-bracket type assertions (`<T>expr`), HTML elements (`<div>`, `<span>`), `useEffect`, `useContext`, portals, dynamic component tags, and external npm imports (built-in virtual modules `"gedk/std"`, `"gedk/jsfx"`, `"telephx-ui-react"`, `"telephx-tokens"`, local relative paths, and `@repo/` paths are supported)
