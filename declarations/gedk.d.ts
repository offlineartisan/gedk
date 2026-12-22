// gedk declarations: the declarative language types, hooks, and module surface that the gedk compiler
// supports. This file ships with the compiler, and `gedk init` writes the
// copy that matches the compiler version. The editor checks effects against
// it, and the compiler checks the same names.
//
// The tsconfig that `gedk init` writes sets `noLib`, so only these names
// exist. The interfaces below are the core types that TypeScript requires.

interface Array<T> {
  readonly length: number;
  readonly [index: number]: T;
  /** Maps a compile-time bounded list to JSX elements. */
  map<U>(callback: (value: T, index: number) => U): U[];
}
interface ReadonlyArray<T> {
  readonly length: number;
  readonly [index: number]: T;
  map<U>(callback: (value: T, index: number) => U): U[];
}
interface Boolean {}
interface CallableFunction {}
interface Function {}
interface IArguments {}
interface NewableFunction {}
interface Number {
  /** Formats the number with `digits` digits after the point, with a constant `digits`. */
  toFixed(digits: number): string;
}
interface Object {}
interface RegExp {}
interface String {
  /** The number of characters. */
  readonly length: number;
  /** The character code at `index`. */
  charCodeAt(index: number): number;
}

// ---------------------------------------------------------------------------
// Functional DSP (`SignalBus<N>`, `useParam`, `useDsp`, & `useSignal`)


/** A pure scalar audio or control signal (`number` alias for natural arithmetic). */
type Signal = number;

/** A host-automatable parameter declared via `useParam`. */
interface Param {
  /** The current parameter value. Writable in UI event handlers; read-only in DSP. */
  value: number;
  readonly __gedkParam: true;
}

/** A range parameter descriptor for `useParam(...)`. */
interface RangeParamInfo {
  /** Optional stable automation ID segment (`^[a-zA-Z0-9_-]+$`). Derived from `name` when omitted. */
  id?: string;
  name: string;
  unit?: string;
  default?: number;
  min?: number;
  max?: number;
  step?: number;
  hidden?: boolean;
  scale?: "log" | "sqr";
  center?: number;
  exponent?: number;
}

/** A choice parameter descriptor for `useParam(...)`. */
interface ChoiceParamInfo {
  /** Optional stable automation ID segment (`^[a-zA-Z0-9_-]+$`). Derived from `name` when omitted. */
  id?: string;
  name: string;
  unit?: string;
  choices: readonly string[];
  default?: number;
  min?: number;
  max?: number;
  step?: number;
  hidden?: boolean;
}

/**
 * Scope handle returned by `useScope(...)`.
 * Named `ScopeHandle` (not `Scope`) to avoid colliding with `<Scope>` from `"studio-ui-react"`.
 */
interface ScopeHandle {
  /** Fully resolved dot-joined prefix (`""` at root with no active scope). */
  readonly id: string;
  useParam(info: RangeParamInfo | ChoiceParamInfo): Param;
  usePersistedState(key: string, initial: number): [number, (next: number | ((prev: number) => number)) => void];
  usePersistedState(key: string, initial: boolean): [boolean, (next: boolean | ((prev: boolean) => boolean)) => void];
  usePersistedState(key: string, initial: string): [string, (next: string | ((prev: string) => string)) => void];
  usePersistedState(key: string, initial: readonly number[]): [readonly number[], (next: readonly number[] | ((prev: readonly number[]) => readonly number[])) => void];
  useScope(childId: string): ScopeHandle;
}

/** Creates an explicit local parameter/state scope handle inheriting any enclosing `<Namespace>` or `parent`. */
declare function useScope(id?: string, parent?: ScopeHandle): ScopeHandle;

/** Declares a host-automatable parameter inside a declarative component. */
declare function useParam(info: RangeParamInfo | ChoiceParamInfo): Param;

/** A buffered signal published by a functional DSP processor via `ringBuffer`, `indexedBuffer`, or `fftMagnitude`. */
interface SignalBuffer {
  readonly __gedkSignalBuffer: true;
}

/** Supported periodic window functions for `fftMagnitude`. */
type FftWindow = "hann" | "hamming" | "blackman" | "rect";

/** Compile-time configuration and optional smoothing for `fftMagnitude`. */
interface FftMagnitudeOptions {
  /** Power-of-two FFT size in `64..=8192` (compile-time constant). */
  readonly size: number;
  /** Hop size in samples (`1..=size`, compile-time constant, default `size / 2`). */
  readonly hop?: number;
  /** Periodic analysis window (compile-time constant, default `"hann"`). */
  readonly window?: FftWindow;
  /** Optional `Const` or `Block`-rate smoothing factor in `[0, 1)` (default `0`). */
  readonly smoothing?: Signal;
  /** Output magnitudes in dB when `true`, or linear magnitude when `false` (default `false`). */
  readonly db?: boolean;
  /** Lower floor in dB when `db: true` (compile-time constant, default `-120`). */
  readonly floor?: number;
}

/** Options for compile-time audio asset validation in `useAudioAsset`. */
interface AudioAssetOptions {
  /** Maximum permitted length in frames per channel. */
  readonly maxFrames?: number;
  /** When `true`, truncate assets longer than `maxFrames` instead of failing at compile time. */
  readonly truncate?: boolean;
}

/** A compile-time validated WAV or AIFF audio asset declared via `useAudioAsset`. */
interface AudioAsset {
  /** Decoded length in frames per channel. */
  readonly length: Signal;
  /** Source sample rate in Hz. */
  readonly sampleRate: Signal;
  /** Number of audio channels. */
  readonly channels: Signal;
  readonly __gedkAudioAsset: true;
}

/** A read-only, bounds-checked buffer returned by `useSignal(ref)` for a buffered DSP signal. */
interface SubscribedBuffer {
  /** Reads one slot. Out-of-range or non-finite dynamic indices return `0`. */
  readonly [index: number]: number;
  /** The number of slots in this subscribed buffer. */
  readonly length: number;
  readonly __gedkSubscribedBuffer: true;
}

/** Publishes a scalar signal as a chronological ring buffer of `length` samples. */
declare function ringBuffer(signal: Signal, length: number): SignalBuffer;

/** Publishes a scalar signal written at sample-rate `index` into a buffer of `length` slots. */
declare function indexedBuffer(length: number, index: Signal, value: Signal): SignalBuffer;

type IsUnion<T, U = T> =
  (T extends unknown ? ([U] extends [T] ? false : true) : never) extends false ? false : true;

type BuildTuple<T, N extends number, R extends readonly T[] = []> =
  number extends N ? false
  : IsUnion<N> extends true ? false
  : R["length"] extends N ? R
  : R["length"] extends 64 ? false
  : BuildTuple<T, N, readonly [...R, T]>;

type Add<A extends number, B extends number> =
  BuildTuple<0, A> extends infer TA extends readonly 0[]
    ? BuildTuple<0, B> extends infer TB extends readonly 0[]
      ? ([...TA, ...TB])["length"] extends infer Sum extends number
        ? BuildTuple<0, Sum> extends readonly 0[] ? Sum : never
        : never
      : never
    : never;

type IsMultipleTuple<Big extends readonly 0[], Small extends readonly 0[]> =
  Small["length"] extends 0 ? false
  : Big["length"] extends 0 ? true
  : Big extends readonly [...Small, ...infer Rest extends readonly 0[]]
    ? IsMultipleTuple<Rest, Small>
    : false;

type IsMultiple<Big extends number, Small extends number> =
  [Big] extends [0] ? false
  : [Small] extends [0] ? false
  : BuildTuple<0, Big> extends infer TB extends readonly 0[]
    ? BuildTuple<0, Small> extends infer TS extends readonly 0[]
      ? IsMultipleTuple<TB, TS>
      : false
    : false;

type NonZeroChannel =
  | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 | 13 | 14 | 15 | 16
  | 17 | 18 | 19 | 20 | 21 | 22 | 23 | 24 | 25 | 26 | 27 | 28 | 29 | 30 | 31 | 32
  | 33 | 34 | 35 | 36 | 37 | 38 | 39 | 40 | 41 | 42 | 43 | 44 | 45 | 46 | 47 | 48
  | 49 | 50 | 51 | 52 | 53 | 54 | 55 | 56 | 57 | 58 | 59 | 60 | 61 | 62 | 63 | 64;

interface SignalChain<N extends number> {
  readonly __gedkChannels: N;
  map(fn: (ch: Signal, index: number) => Signal): SignalBus<N>;
  pipe<M extends number>(stage: (bus: SignalBus<N>) => SignalBus<M>): SignalBus<M>;
  split<M extends number>(channels: IsMultiple<M, N> extends true ? M : never): SignalBus<M>;
  merge<M extends number>(channels: IsMultiple<N, M> extends true ? M : never): SignalBus<M>;
  sum(this: { readonly __gedkChannels: NonZeroChannel }): SignalBus<1>;
  concat<M extends number>(
    other: [Add<N, M>] extends [never] ? never : SignalBus<M>,
  ): SignalBus<Add<N, M>>;
  zip(other: SignalBus<N>, fn: (a: Signal, b: Signal, index: number) => Signal): SignalBus<N>;
  z1(): SignalBus<N>;
  delay(samples: Signal, maxSamples?: number): SignalBus<N>;
  feedback(step: (prev: SignalBus<N>, input: SignalBus<N>) => SignalBus<N>): SignalBus<N>;
  select(cond: Signal | boolean, whenFalse: SignalBus<N>): SignalBus<N>;
}

type SignalBus<N extends number> =
  SignalChain<N>
  & (BuildTuple<Signal, N> extends infer T extends readonly Signal[] ? T : never)
  & ([N] extends [2] ? { swap(): SignalBus<2>; } : {})
  & ([N] extends [1] ? { pan(pos: Signal): SignalBus<2>; value(): Signal; } : {});

type ValidAudioOutput<A> =
  [A] extends [Signal] ? A
  : A extends { readonly __gedkChannels: infer W extends number }
    ? (A extends SignalBus<W> ? A : never)
  : never;

type ExtraKeys<K, Allowed> = K extends Allowed ? never : K;

type IsSignalMapObject<S> =
  [S] extends [object]
    ? ([S] extends [readonly unknown[]] ? false
      : [S] extends [(...args: readonly never[]) => unknown] ? false
      : true)
    : false;

type AllKeys<U> = U extends unknown ? keyof U : never;
type BranchValueAt<U, K extends string | number> =
  U extends unknown
    ? (K extends keyof U ? U[K] : undefined)
    : never;

type SingleKindValue<V> =
  [V] extends [never] ? never
  : [V] extends [Signal] ? Signal
  : [V] extends [SignalBuffer] ? SignalBuffer
  : never;

type HasNeverProp<M> =
  true extends { [K in keyof M]: [M[K]] extends [never] ? true : false }[keyof M]
    ? true
    : false;

type ValidSignalsUnion<U> =
  (U extends unknown ? IsSignalMapObject<U> : never) extends true
    ? {
        readonly [K in AllKeys<U> & (string | number)]-?: SingleKindValue<BranchValueAt<U, K>>;
      }
    : never;

type ValidSignalsObject<U> =
  [ValidSignalsUnion<U>] extends [never]
    ? never
    : HasNeverProp<ValidSignalsUnion<U>> extends true
      ? never
      : ValidSignalsUnion<U>;

type SignalsOfBranch<R> =
  R extends { readonly signals: infer S } ? S : {};

/** Read-only audio & transport context available inside functional DSP (and MIDI) processors. */
interface HostContext {
  /** Active audio sample rate in Hz (`Init` rate). */
  readonly sampleRate: Signal;
  /** Current host audio block size in samples (`Block` rate). */
  readonly blockSize: Signal;
  /** Host tempo in BPM (`Block` rate, default 120). */
  readonly tempo: Signal;
  /** Transport state (`Block` rate): JSFX `0/1/2/5/6`; native CLAP/VST3/Standalone `0` stopped/paused, `1` playing, `5` recording. */
  readonly playState: Signal;
  /** Playhead position in seconds (`Block` rate). */
  readonly playPosition: Signal;
  /** Playhead position in quarter-note beats (`Block` rate). */
  readonly beatPosition: Signal;
  /** Time signature numerator (`Block` rate, default 4). */
  readonly timeSigNum: Signal;
  /** Time signature denominator (`Block` rate, default 4). */
  readonly timeSigDenom: Signal;
}

/** Read-only host audio and transport context (`host.sampleRate`, `host.tempo`, etc.). */
declare const host: HostContext;

/** Declarative DSP-to-host reporting metadata returned under `return { output, signals?, report? }`. */
interface HostReport {
  /** Activation-fixed latency in samples (`Const` or `Init` rate only). */
  readonly latencySamples?: Signal;
  /** Activation-fixed tail length in samples (`Const`/`Init`), `"none"`, or `"infinite"`. */
  readonly tailSamples?: Signal | "none" | "infinite";
  /** Live gain adjustment in dB (negative for reduction, 0 unity, positive boost). */
  readonly gainReductionDb?: Signal;
}

type NonUndefined<T> = T extends undefined ? never : T;

type ValidReportProp<R> =
  "report" extends keyof R
    ? (R extends { readonly report?: infer H }
        ? ([NonUndefined<H>] extends [HostReport]
            ? (ExtraKeys<keyof NonUndefined<H>, "latencySamples" | "tailSamples" | "gainReductionDb"> extends never ? true : false)
            : false)
        : false)
    : true;

type ValidBranchShape<R> =
  R extends ValidAudioOutput<R> ? true
  : R extends { readonly output: infer A }
    ? ([A] extends [ValidAudioOutput<A>]
        ? (ExtraKeys<keyof R, "output" | "signals" | "report"> extends never
            ? (ValidReportProp<R> extends true
                ? ("signals" extends keyof R
                    ? (R extends { readonly signals: infer S }
                        ? ([ValidSignalsObject<S>] extends [never] ? false : ([S] extends [ValidSignalsObject<S>] ? true : false))
                        : false)
                    : true)
                : false)
            : false)
        : false)
    : false;

type DspParamBindings<P> = {
  readonly [K in keyof P]-?:
    [P[K]] extends [Signal] ? Param | number
    : [P[K]] extends [AudioAsset] ? AudioAsset
    : never;
};

type ExactParamBindings<P, B> =
  [ExtraKeys<AllKeys<B>, keyof P>] extends [never]
    ? DspParamBindings<P>
    : never;

type MidiParamBindings<P> = {
  readonly [K in keyof P]-?:
    [P[K]] extends [number] ? Param | number
    : never;
};

type ExactMidiParamBindings<P, B> =
  [ExtraKeys<AllKeys<B>, keyof P>] extends [never]
    ? MidiParamBindings<P>
    : never;

type DspSignalsOf<R> =
  [ValidSignalsObject<SignalsOfBranch<R>>] extends [never]
    ? never
    : ValidSignalsObject<SignalsOfBranch<R>>;

type ValidDspReturn<R> =
  (R extends unknown ? ValidBranchShape<R> : never) extends true
    ? ([ValidSignalsObject<SignalsOfBranch<R>>] extends [never]
        ? never
        : R)
    : never;

/** Optional panel-manifest metadata for a scalar `useSignal(ref, options)` call. */
interface SubscribeMeterOptions {
  name?: string;
  min?: number;
  max?: number;
}

/** Optional panel-manifest metadata for a buffered `useSignal(ref, options)` call. */
interface SubscribeBufferOptions {
  name?: string;
}

/** Bundles scalar signals into a compile-time `SignalBus<N>`. */
declare function bus<const T extends readonly Signal[]>(...channels: T): SignalBus<T["length"]>;

/** One-sample delay initialized to `+0.0`. */
declare function z1(x: Signal): Signal;

/** Bounded delay line with compiler-managed storage and deterministic saturation. */
declare function delay(x: Signal, samples: Signal, maxSamples?: number): Signal;

/** Simultaneous causal feedback with an implicit 1-sample delay. */
declare function feedback(step: (prev: Signal) => Signal): Signal;
declare function feedback<N extends number>(step: (prev: SignalBus<N>) => SignalBus<N>): SignalBus<N>;

/** Read-only lookup table filled at compile or init time from a pure initializer. */
declare function rdtable(size: number, init: (index: number) => Signal, index: Signal): Signal;

/** Bounds-checked, frame-indexed sample lookup into a compile-time `AudioAsset` (`channel` defaults to `0`). */
declare function audioTable(asset: AudioAsset, frame: Signal, channel?: Signal): Signal;

/** Strict branchless selection: both operands always evaluate and advance state. */
declare function select(cond: Signal | boolean, whenTrue: Signal, whenFalse: Signal): Signal;
declare function select<N extends number>(cond: Signal | boolean, whenTrue: SignalBus<N>, whenFalse: SignalBus<N>): SignalBus<N>;

// ----- Functional MIDI Signal Primitives (sample-accurate omni MIDI-in) -----

/** Sample-accurate monophonic gate signal (`1` while any note is held, `0` otherwise). */
declare function midiGate(): Signal;
/** Sample-accurate monophonic active MIDI note number (`0..127`, last-note priority). */
declare function midiNote(): Signal;
/** Sample-accurate monophonic active frequency in Hz (`440 * 2^((note - 69) / 12)`). */
declare function midiFreq(): Signal;
/** Sample-accurate monophonic velocity in `[0, 1]`. */
declare function midiVelocity(): Signal;
/** Sample-accurate single-sample impulse (`1` on Note-On frame, `0` otherwise). */
declare function midiTrigger(): Signal;
/** Sample-accurate global MIDI pitch bend normalized to `[-1, 1]`. */
declare function midiBend(): Signal;
/** Sample-accurate global MIDI channel pressure (aftertouch) normalized to `[0, 1]`. */
declare function midiAftertouch(): Signal;
/** Sample-accurate MIDI CC 1 (modulation wheel) normalized to `[0, 1]`. */
declare function midiModWheel(): Signal;
/** Sample-accurate MIDI Control Change `cc` (compile-time integer `0..=127`) normalized to `[0, 1]`. */
declare function midiCc(cc: number): Signal;
/** Sample-accurate polyphonic voice gate (`0` or `1`) for `voice` in `0..voices` (`1 <= voices <= 16`). */
declare function midiVoiceGate(voice: number, voices: number): Signal;
/** Sample-accurate polyphonic voice MIDI note number (`0..127`) for `voice` in `0..voices`. */
declare function midiVoiceNote(voice: number, voices: number): Signal;
/** Sample-accurate polyphonic voice frequency in Hz for `voice` in `0..voices`. */
declare function midiVoiceFreq(voice: number, voices: number): Signal;
/** Sample-accurate polyphonic voice velocity in `[0, 1]` for `voice` in `0..voices`. */
declare function midiVoiceVelocity(voice: number, voices: number): Signal;
/** Sample-accurate polyphonic voice single-sample Note-On trigger (`0` or `1`) for `voice` in `0..voices`. */
declare function midiVoiceTrigger(voice: number, voices: number): Signal;

/** The `Math` members that gedk supports. */
declare const Math: {
  readonly PI: number;
  readonly E: number;
  readonly LN2: number;
  readonly LN10: number;
  readonly LOG2E: number;
  readonly LOG10E: number;
  readonly SQRT2: number;
  readonly SQRT1_2: number;
  sin(x: number): number;
  cos(x: number): number;
  tan(x: number): number;
  asin(x: number): number;
  acos(x: number): number;
  atan(x: number): number;
  atan2(y: number, x: number): number;
  sqrt(x: number): number;
  pow(x: number, y: number): number;
  exp(x: number): number;
  log(x: number): number;
  log10(x: number): number;
  log2(x: number): number;
  abs(x: number): number;
  /** Takes exactly two arguments in gedk. */
  min(a: number, b: number): number;
  /** Takes exactly two arguments in gedk. */
  max(a: number, b: number): number;
  sign(x: number): number;
  floor(x: number): number;
  ceil(x: number): number;
  round(x: number): number;
  trunc(x: number): number;
  /** A random number from 0 up to 1. */
  random(): number;
};

// ---------------------------------------------------------------------------
// Declarative UI (TSX) types, hooks and primitives

declare namespace JSX {
  interface Element {
    readonly __gedkElement: true;
  }
  type Child = Element | string | number | boolean | null | undefined | readonly Child[];
  type Children = Child;
  type TextChild = string | number | boolean | null | undefined;
  type TextChildren = TextChild | readonly TextChild[];
  interface ElementChildrenAttribute {
    children: {};
  }
  interface IntrinsicAttributes {
    key?: number | string;
  }
  /** HTML and DOM tags are not supported in compiled JSFX. */
  interface IntrinsicElements {}
}

/** Live theme token color or numeric/tuple color value. */
type ThemeTokenColor =
  | string
  | number
  | readonly [number, number, number]
  | readonly [number, number, number, number];

/**
 * Unified declarative color:
 * - Live theme tokens (`tokens.signal`, `tokens.displayBg`, ...) or `themeColor(token, alpha?)`
 * - Compile-time CSS color literals (`"#rgb"`, `"#rrggbb"`, `"#rrggbbaa"`, `"rgb(...)"`, `"rgba(...)"`)
 * - `rgb(r, g, b)` / `rgba(r, g, b, a)` with 0..1 channel floats
 * - Packed `0xRRGGBB` number or RGB/RGBA tuple
 */
type GedkColor = ThemeTokenColor | string;
type Color = GedkColor;

interface GedkStrokeOptions {
  /** Stroke width in logical px. Default: 1. */
  readonly width?: number;
}
type StrokeOptions = GedkStrokeOptions;

interface GedkPolylineOptions extends GedkStrokeOptions {
  /** Close the path back to the first vertex. Default: false. */
  readonly closed?: boolean;
}
type PolylineOptions = GedkPolylineOptions;

interface GedkShapeOptions {
  /** Fill shape when true (default), or stroke outline when false. */
  readonly fill?: boolean;
  /** Stroke width in logical px when `fill: false`. Default: 1. */
  readonly width?: number;
}
type ShapeOptions = GedkShapeOptions;

interface GedkDrawTextOptions {
  /** Font size in logical px. Default: `tokens.fontSizeSm` (11). */
  readonly size?: number;
  /** Font family token or name. Default: `tokens.fontMono`. */
  readonly font?: string;
  readonly align?: "left" | "center" | "right";
  readonly baseline?: "top" | "middle" | "bottom";
  readonly fontFeatures?: string | readonly string[];
}
type DrawTextOptions = GedkDrawTextOptions;

type GedkPoint2D = readonly [x: number, y: number];
type Point2D = GedkPoint2D;

/** Stateless vector drawing context in local `(0..width, 0..height)` logical pixels. */
interface GedkDrawContext {
  readonly width: number;
  readonly height: number;

  fillRect(x: number, y: number, w: number, h: number, color: GedkColor): void;
  strokeRect(x: number, y: number, w: number, h: number, color: GedkColor, opts?: GedkStrokeOptions): void;
  fillRoundRect(x: number, y: number, w: number, h: number, radius: number, color: GedkColor): void;
  strokeRoundRect(x: number, y: number, w: number, h: number, radius: number, color: GedkColor, opts?: GedkStrokeOptions): void;

  line(x1: number, y1: number, x2: number, y2: number, color: GedkColor, opts?: GedkStrokeOptions): void;

  /** Batched polyline from a static point array or zero-alloc indexed point generator. */
  polyline(points: readonly GedkPoint2D[], color: GedkColor, opts?: GedkPolylineOptions): void;
  polyline(
    count: number,
    pointAt: (index: number) => GedkPoint2D,
    color: GedkColor,
    opts?: GedkPolylineOptions,
  ): void;

  circle(cx: number, cy: number, r: number, color: GedkColor, opts?: GedkShapeOptions): void;

  /**
   * Circular arc in standard math radians: `0` = 3 o'clock (+X), increasing clockwise
   * in screen Y-down coordinates (matching Canvas2D; JSFX emitter adds `PI / 2` internally).
   */
  arc(
    cx: number,
    cy: number,
    r: number,
    startRad: number,
    endRad: number,
    color: GedkColor,
    opts?: GedkStrokeOptions,
  ): void;

  /** Filled (default) or stroked closed polygon from a static array or indexed generator. */
  polygon(points: readonly GedkPoint2D[], color: GedkColor, opts?: GedkShapeOptions): void;
  polygon(
    count: number,
    pointAt: (index: number) => GedkPoint2D,
    color: GedkColor,
    opts?: GedkShapeOptions,
  ): void;

  text(value: string, x: number, y: number, color: GedkColor, opts?: GedkDrawTextOptions): void;

  /**
   * Intersects the active clip rectangle with `(x, y, w, h)` for the duration of `draw`.
   * Callback-scoped so clip state can never leak. Max static nesting depth: 4.
   */
  clip(x: number, y: number, w: number, h: number, draw: () => void): void;
}
type DrawContext = GedkDrawContext;

/** Builds a color from red, green and blue channels in 0..1. */
declare function rgb(r: number, g: number, b: number): Color;
/** Builds a color from red, green, blue and alpha channels in 0..1. */
declare function rgba(r: number, g: number, b: number, a: number): Color;

/** Frame-persistent state for a UI component call site. */
declare function useState(initial: number): [number, (next: number | ((prev: number) => number)) => void];
declare function useState(initial: boolean): [boolean, (next: boolean | ((prev: boolean) => boolean)) => void];
declare function useState(initial: string): [string, (next: string | ((prev: string) => string)) => void];

/** Frame-persistent mutable cell for a UI component call site. */
declare function useRef(initial: number): { current: number };
declare function useRef(initial: boolean): { current: boolean };

/** Evaluates a derived value without heap allocation. */
declare function useMemo<T extends number | boolean | string>(
  factory: () => T,
  deps?: readonly (number | boolean | string)[],
): T;

/** Renders `count` (a compile-time constant) repeated UI elements. */
declare function repeat(count: number, render: (index: number) => JSX.Child): JSX.Element;
/** Produces a compile-time bounded index sequence `0..count` for `.map(...)` in JSX. */
declare function range(count: number): readonly number[];

/** Pointer and keyboard event props shared by interactive UI primitives. */
interface PointerProps {
  onClick?: () => void;
  onPress?: (x: number, y: number) => void;
  onRelease?: (x: number, y: number) => void;
  onPointerDown?: (x: number, y: number) => void;
  onPointerMove?: (x: number, y: number) => void;
  onPointerUp?: (x: number, y: number) => void;
  onDrag?: (dx: number, dy: number, x: number, y: number, fine: boolean) => void;
  onHover?: (hovered: boolean) => void;
  onWheel?: (delta: number) => void;
  onKeyDown?: (key: number) => void;
}

type Align = "start" | "center" | "end" | "stretch";
type Justify = "start" | "center" | "end" | "space-between";

interface LayoutProps extends PointerProps {
  width?: number;
  height?: number;
  flex?: number;
  padding?: number;
  paddingX?: number;
  paddingY?: number;
  paddingTop?: number;
  paddingRight?: number;
  paddingBottom?: number;
  paddingLeft?: number;
  gap?: number;
  align?: Align;
  justify?: Justify;
  background?: Color;
  opacity?: number;
  borderColor?: Color;
  borderWidth?: number;
  radius?: number;
  children?: JSX.Children;
}


interface TextProps extends PointerProps {
  children?: JSX.TextChildren;
  text?: string;
  color?: Color;
  font?: string;
  /** OpenType font features (e.g. `"ss04"`, `"ss04, tnum"`, `"liga=0"`, or `["ss04", "tnum"]`). */
  fontFeatures?: string | string[];
  size?: number;
  align?: "left" | "center" | "right";
  vAlign?: "top" | "center" | "bottom";
  /** Clockwise text rotation in degrees around the text box center. */
  rotate?: number;
  /** Alias for `rotate` in degrees. */
  angle?: number;
  width?: number;
  height?: number;
  flex?: number;
  opacity?: number;
}

interface RectProps extends PointerProps {
  x?: number;
  y?: number;
  width?: number;
  height?: number;
  flex?: number;
  fill?: Color;
  stroke?: Color;
  radius?: number;
  opacity?: number;
}

interface CircleProps extends PointerProps {
  cx?: number;
  cy?: number;
  radius?: number;
  r?: number;
  width?: number;
  height?: number;
  flex?: number;
  fill?: Color;
  stroke?: Color;
  opacity?: number;
  aa?: boolean;
}

interface LineProps {
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  color?: Color;
  opacity?: number;
  aa?: boolean;
  width?: number;
  height?: number;
  flex?: number;
}

interface ArcProps {
  cx?: number;
  cy?: number;
  radius?: number;
  r?: number;
  startAngle: number;
  endAngle: number;
  color?: Color;
  opacity?: number;
  aa?: boolean;
  width?: number;
  height?: number;
  flex?: number;
}

interface GedkDrawContextCanvasProps extends PointerProps {
  /**
   * Stateless drawing callback receiving `DrawContext` in local `(0..ctx.width, 0..ctx.height)`
   * logical pixels.
   */
  onDraw: (ctx: GedkDrawContext) => void;
  width?: number;
  height?: number;
  flex?: number;
}

type GedkCanvasProps = GedkDrawContextCanvasProps;
type CanvasProps = GedkCanvasProps;

interface ButtonProps {
  label?: string;
  children?: JSX.Children;
  onClick?: () => void;
  onPress?: (x: number, y: number) => void;
  onRelease?: (x: number, y: number) => void;
  onHover?: (hovered: boolean) => void;
  active?: boolean;
  width?: number;
  height?: number;
  flex?: number;
  background?: Color;
  activeBackground?: Color;
  hoverBackground?: Color;
  color?: Color;
  borderColor?: Color;
  radius?: number;
  font?: string;
  size?: number;
}

interface ToggleProps {
  param?: Param;
  value?: boolean;
  onChange?: (next: boolean) => void;
  label?: string;
  width?: number;
  height?: number;
  flex?: number;
  onColor?: Color;
  offColor?: Color;
  color?: Color;
  borderColor?: Color;
  radius?: number;
  font?: string;
  size?: number;
}

interface SliderControlProps {
  param?: Param;
  value?: number;
  min?: number;
  max?: number;
  step?: number;
  defaultValue?: number;
  onChange?: (next: number) => void;
  orientation?: "horizontal" | "vertical";
  label?: string;
  showValue?: boolean;
  width?: number;
  height?: number;
  flex?: number;
  trackColor?: Color;
  fillColor?: Color;
  thumbColor?: Color;
  color?: Color;
  radius?: number;
  font?: string;
  size?: number;
}

interface KnobProps {
  param?: Param;
  value?: number;
  min?: number;
  max?: number;
  step?: number;
  defaultValue?: number;
  onChange?: (next: number) => void;
  label?: string;
  showValue?: boolean;
  size?: number;
  width?: number;
  height?: number;
  flex?: number;
  trackColor?: Color;
  arcColor?: Color;
  bodyColor?: Color;
  indicatorColor?: Color;
  /** Colour of the value text. Defaults to the text token `#ECECE6`. */
  color?: Color;
  /** Colour of the label. Defaults to the label token `#A3A39B`. */
  labelColor?: Color;
  /** Size of the label in pixels. Defaults to 10, the control-label size of the design canvas. */
  labelSize?: number;
  /** Face of the label. Defaults to `font`. */
  labelFont?: string;
  /**
   * Uppercase is the default for a text label, as the design canvas sets control labels.
   * `none` draws the label as written. A label from an expression is drawn as its text is.
   * Letter tracking is not drawn: the gfx text path cannot space glyphs.
   */
  labelCase?: "upper" | "none";
  font?: string;
  /** Size of the readout in pixels. Defaults to 12. */
  fontSize?: number;
  /** Arc starts at the centre of travel instead of the minimum. */
  bipolar?: boolean;
  /** printf-style readout pattern, e.g. "%+.1f dB". */
  valueFormat?: string;
  /**
   * A named readout, in place of `valueFormat`. `hz` (850 Hz, 1.8 kHz), `pan` (L 30, C, R 30),
   * `ratio` (4.0 : 1), `db` (+3.2 dB), `percent` (the value's place in its range: 0 % at the
   * bottom, 100 % at the top, whatever the unit; the range is the slider's min and max, or
   * `displayMin` and `displayMax` when set), `ms` (a value in
   * milliseconds: 500 ms, then 1.50 s from 1000 on), `s` (a value in seconds: 500 ms below one
   * second, then 2.50 s), `semitones` (+12 st), `cents` (-7 ct), `note` (MIDI number, C4 for 60).
   */
  format?: KnobFormat;
  /**
   * With a label and a readout, the label sits under the dial and the readout under the label,
   * as in the design canvas. `above` puts the label above the dial and the readout below it.
   */
  labelPosition?: "below" | "above";
  /** Multiplies the value before `valueFormat` or `format` is applied, e.g. 0.001 for Hz to kHz. */
  valueScale?: number;
  /**
   * The readout range that the slider range maps onto, from the bottom of the slider to its top.
   * A 0 to 1 slider with `displayMin={-3}` and `displayMax={3}` reads -3.0 dB to +3.0 dB. Set both or neither.
   */
  displayMin?: number;
  /** The readout at the top of the slider range. See `displayMin`. */
  displayMax?: number;
  /** Outer modulation ring, as a fraction of full travel (-1 to 1). */
  modAmount?: number;
  modColor?: Color;
}
type KnobFormat = "hz" | "pan" | "ratio" | "db" | "percent" | "ms" | "s" | "semitones" | "cents" | "note";

interface ScrollViewProps {
  width?: number;
  height?: number;
  flex?: number;
  padding?: number;
  paddingX?: number;
  paddingY?: number;
  paddingTop?: number;
  paddingRight?: number;
  paddingBottom?: number;
  paddingLeft?: number;
  gap?: number;
  align?: Align;
  justify?: Justify;
  direction?: "vertical" | "horizontal" | "both";
  contentWidth?: number;
  contentHeight?: number;
  onScroll?: (scrollX: number, scrollY: number) => void;
  showScrollbar?: boolean;
  background?: Color;
  borderColor?: Color;
  radius?: number;
  opacity?: number;
  children?: JSX.Children;
}

interface TextInputProps {
  width?: number;
  height?: number;
  flex?: number;
  value?: string;
  onChange?: (value: string) => void;
  onSubmit?: (value: string) => void;
  placeholder?: string;
  background?: Color;
  borderColor?: Color;
  focusBorderColor?: Color;
  color?: Color;
  placeholderColor?: Color;
  radius?: number;
  font?: string;
  size?: number;
}

interface ListViewProps {
  width?: number;
  height?: number;
  flex?: number;
  count?: number;
  items?: string[];
  rowHeight?: number;
  selected?: number;
  onSelect?: (index: number) => void;
  renderItem?: (index: number) => JSX.Child;
  children?: (index: number) => JSX.Child;
  background?: Color;
  borderColor?: Color;
  selectedBackground?: Color;
  color?: Color;
  selectedColor?: Color;
  radius?: number;
  font?: string;
  size?: number;
}

interface DragValueProps {
  width?: number;
  height?: number;
  flex?: number;
  param?: Param;
  value?: number;
  min?: number;
  max?: number;
  step?: number;
  defaultValue?: number;
  onChange?: (next: number) => void;
  valueFormat?: string;
  format?: KnobFormat;
  prefix?: string;
  suffix?: string;
  /** A text that the panel computes, such as `"-inf dB"`. It replaces the formatted value, with its `prefix` and `suffix`. */
  text?: string;
  label?: string;
  background?: Color;
  borderColor?: Color;
  /** The border while a drag holds the control. Defaults to the accent. */
  activeBorderColor?: Color;
  color?: Color;
  /** The colour of `label`. Defaults to a dim grey. */
  labelColor?: Color;
  radius?: number;
  font?: string;
  size?: number;
}

interface StudioTokenMap {
  readonly bg: Color;
  readonly surface: Color;
  readonly surfaceRaised: Color;
  readonly well: Color;
  readonly displayBg: Color;
  readonly border: Color;
  readonly borderStrong: Color;
  readonly text: Color;
  readonly textMuted: Color;
  readonly textDim: Color;
  readonly textInverse: Color;
  readonly accent: Color;
  readonly accentDim: Color;
  readonly accentHover: Color;
  readonly signal: Color;
  readonly warning: Color;
  readonly danger: Color;
  readonly bypass: Color;
  readonly fontMono: string;
  readonly fontDisplay: string;
  readonly fontUi: string;
  readonly fontFeatures: string;
  readonly fontSizeXs: number;
  readonly fontSizeSm: number;
  readonly fontSizeMd: number;
  readonly fontSizeLg: number;
  readonly fontSizeXl: number;
  readonly radiusNone: number;
  readonly radiusSm: number;
  readonly radiusMd: number;
  readonly radiusLg: number;
  readonly radiusPill: number;
  readonly spaceXs: number;
  readonly spaceSm: number;
  readonly spaceMd: number;
  readonly spaceLg: number;
  readonly spaceXl: number;
}

declare module "studio-tokens" {
  /** Live Studio design tokens. Reads the host's active colourway at runtime in native panels. */
  export const tokens: StudioTokenMap;
  /** Returns a live color for the given `TOKEN_*` slot, token name, or `tokens.*` token, with optional alpha. */
  export function themeColor(slotOrName: number | string | Color, alpha?: number): Color;

  export const COLOR_BG: Color;
  export const COLOR_SURFACE: Color;
  export const COLOR_SURFACE_RAISED: Color;
  export const COLOR_WELL: Color;
  export const COLOR_DISPLAY_BG: Color;
  export const COLOR_BORDER: Color;
  export const COLOR_BORDER_STRONG: Color;
  export const COLOR_TEXT: Color;
  export const COLOR_TEXT_MUTED: Color;
  export const COLOR_TEXT_DIM: Color;
  export const COLOR_TEXT_INVERSE: Color;
  export const COLOR_ACCENT: Color;
  export const COLOR_ACCENT_DIM: Color;
  export const COLOR_ACCENT_HOVER: Color;
  export const COLOR_SIGNAL: Color;
  export const COLOR_WARNING: Color;
  export const COLOR_DANGER: Color;
  export const COLOR_BYPASS: Color;

  export const TOKEN_BG: number;
  export const TOKEN_SURFACE: number;
  export const TOKEN_SURFACE_RAISED: number;
  export const TOKEN_WELL: number;
  export const TOKEN_DISPLAY_BG: number;
  export const TOKEN_BORDER: number;
  export const TOKEN_BORDER_STRONG: number;
  export const TOKEN_TEXT: number;
  export const TOKEN_TEXT_MUTED: number;
  export const TOKEN_TEXT_DIM: number;
  export const TOKEN_TEXT_INVERSE: number;
  export const TOKEN_ACCENT: number;
  export const TOKEN_ACCENT_DIM: number;
  export const TOKEN_ACCENT_HOVER: number;
  export const TOKEN_SIGNAL: number;
  export const TOKEN_WARNING: number;
  export const TOKEN_DANGER: number;
  export const TOKEN_BYPASS: number;

  export const FONT_MONO: string;
  export const FONT_DISPLAY: string;
  export const FONT_UI: string;
  export const FONT_FEATURES: string;
  export const FONT_SIZE_XS: number;
  export const FONT_SIZE_SM: number;
  export const FONT_SIZE_MD: number;
  export const FONT_SIZE_LG: number;
  export const FONT_SIZE_XL: number;
  export const RADIUS_NONE: number;
  export const RADIUS_SM: number;
  export const RADIUS_MD: number;
  export const RADIUS_LG: number;
  export const RADIUS_PILL: number;
  export const SPACE_XS: number;
  export const SPACE_SM: number;
  export const SPACE_MD: number;
  export const SPACE_LG: number;
  export const SPACE_XL: number;
}

/**
 * @deprecated JSX panels are deprecated. `gedk build` ignores them, and a device's panel is a
 * Rust gedk view in `<entry>.panel.rs`. They still compile, with a `jsx-deprecated`
 * warning.
 */
declare module "studio-ui-react" {
  interface StudioCardProps extends LayoutProps {
    title?: string;
    mode?: string;
    /**
     * Opts the panel in to HiDPI drawing. Set it on the root `Card`. The panel
     * then draws at the host's retina scale: fixed pixel values are multiplied
     * by `gfx_ext_retina`, and layout and hit tests stay in logical pixels.
     * A panel without it keeps its output unchanged. The compiler reads this
     * prop; the React preview ignores it.
     */
    retina?: boolean;
  }
  export function Card(props: StudioCardProps): JSX.Element;

  interface StudioButtonProps extends ButtonProps {
    theme?: "PRIMARY" | "SECONDARY";
    isDisabled?: boolean;
    /** Text colour while the button is active. Defaults to the dark ground `#0E0E0D`. */
    activeColor?: Color;
  }
  export function Button(props: StudioButtonProps): JSX.Element;

  interface StudioActionButtonProps extends ButtonProps {
    hotkey?: string;
    /** Draws the button selected, as `active` does: accent fill and dark text. */
    isSelected?: boolean;
    /** Text colour while selected. Defaults to the dark ground `#0E0E0D`. */
    activeColor?: Color;
  }
  export function ActionButton(props: StudioActionButtonProps): JSX.Element;

  interface StudioBadgeProps {
    children?: JSX.TextChildren;
    width?: number;
    height?: number;
    flex?: number;
    /** Fill behind the label. */
    background?: Color;
    /** A 1 px border in this colour. */
    borderColor?: Color;
    radius?: number;
    color?: Color;
    font?: string;
    /** OpenType font features (e.g. `"ss04"` or `["ss04", "tnum"]`). */
    fontFeatures?: string | string[];
    size?: number;
  }
  export function Badge(props: StudioBadgeProps): JSX.Element;

  export function Text(props: TextProps): JSX.Element;
  export function Row(props: LayoutProps): JSX.Element;
  export function Column(props: LayoutProps): JSX.Element;
  export function Box(props: LayoutProps): JSX.Element;
  export function Stack(props: LayoutProps): JSX.Element;

  interface StudioCheckboxProps {
      param?: Param;
    value?: boolean;
    defaultChecked?: boolean;
    onChange?: (next: boolean) => void;
    name?: string;
    label?: string;
    children?: JSX.TextChildren;
    width?: number;
    height?: number;
    flex?: number;
    onColor?: Color;
    offColor?: Color;
    color?: Color;
    /** Text colour while checked. Defaults to the dark ground `#0E0E0D`. */
    activeColor?: Color;
    borderColor?: Color;
    radius?: number;
    font?: string;
    size?: number;
  }
  export function Checkbox(props: StudioCheckboxProps): JSX.Element;

  interface StudioSelectProps {
    /** A choice slider, or a file slider. A click opens a menu of its choices, or of the previous and next file. */
      /** A choice or file `Param` declared with `useParam`. */
    param?: Param;
    /** The form field name in the React original. The JSFX drawing does not show it. */
    name?: string;
    /** Accepted for the React original. The JSFX drawing does not show it. */
    label?: string;
    /** One short name per choice, for the closed control. The menu still lists the choice names of the slider. The value is still the choice index. */
    labels?: string[];
    width?: number;
    height?: number;
    flex?: number;
    background?: Color;
    /** The fill while the pointer is over the control. Defaults to `background`. */
    hoverBackground?: Color;
    borderColor?: Color;
    radius?: number;
    color?: Color;
    font?: string;
    size?: number;
  }
  export function Select(props: StudioSelectProps): JSX.Element;

  interface StudioButtonGroupProps {
    /**
     * A choice slider with any number of choices, or a numeric slider with an integer step
     * and two to four values. Each button sets one choice or value. Leave out with `value`.
     */
      /** A `Param` declared with `useParam`. Leave out with `value`. */
    param?: Param;
    /**
     * A state-bound group, as `useState` gives: the selected index, from 0. With `value`, pass
     * `labels` (any number, at least one) and `onChange`, which receives the picked index. Each button
     * shows the index it names, so a panel can switch which controls it renders.
     */
    value?: number;
    onChange?: (next: number) => void;
    /**
     * Display labels for the buttons, one per choice or value. A numeric slider needs them.
     * A choice slider keeps its own choice names.
     */
    labels?: string[];
    width?: number;
    height?: number;
    flex?: number;
    gap?: number;
    background?: Color;
    activeBackground?: Color;
    /** Text colour of the selected button. Defaults to the dark palette text. */
    activeColor?: Color;
    borderColor?: Color;
    radius?: number;
    color?: Color;
    font?: string;
    size?: number;
  }
  export function ButtonGroup(props: StudioButtonGroupProps): JSX.Element;

  interface StudioNumberRangeSliderProps extends SliderControlProps {
    defaultValue?: number;
  }
  export function NumberRangeSlider(props: StudioNumberRangeSliderProps): JSX.Element;

  interface StudioDividerProps {
    /**
     * `horizontal` (the default) is a 1 px tall rule. In a row it fills the row's width unless
     * it has `width` or `flex`; in a column it keeps its 1 px height. `vertical` is a 1 px wide
     * rule that keeps its height.
     */
    orientation?: "horizontal" | "vertical";
    /** The rule's colour. Defaults to the hairline token `#2C2C29`. */
    color?: Color;
    width?: number;
    height?: number;
    flex?: number;
  }
  export function Divider(props: StudioDividerProps): JSX.Element;
  interface StudioSwitchProps {
    /** A slider with two values. It is off at the minimum and on at the maximum. */
      /** A two-value `Param` declared with `useParam`. */
    param?: Param;
    /** State-bound on/off, for a panel-local `useState` value. Use with `onChange`. */
    value?: boolean;
    /** Called with the next on/off state when the switch is clicked. */
    onChange?: (next: boolean) => void;
    label?: string;
    width?: number;
    height?: number;
    flex?: number;
    color?: Color;
    borderColor?: Color;
    radius?: number;
    font?: string;
    size?: number;
  }
  /** A bordered toggle with a 6 px status dot: the accent when on, grey when off. */
  export function Switch(props: StudioSwitchProps): JSX.Element;

  interface StudioMeterProps extends LayoutProps {
    /** The level, in the same units as `min` and `max`. */
    value: number;
    /** The peak-hold level, drawn as a 2 px tick. */
    peak?: number;
    /** The level where the clip zone starts. The zone runs from here to the end of the scale. */
    clip?: number;
    /** The bottom of the scale. Defaults to -40. */
    min?: number;
    /** The top of the scale. Defaults to 0. */
    max?: number;
    /** `vertical` (default) or `horizontal`. */
    orientation?: "vertical" | "horizontal";
    /** Gain-reduction fill: anchored to the far edge (right or top) and drawn in the clip colour. */
    reduction?: boolean;
    /** The track. Defaults to `#20201E`. */
    background?: Color;
    /** The fill of a level meter. Defaults to the signal colour. */
    color?: Color;
    /** The clip zone and the fill of a reduction meter. Defaults to the clip colour. */
    clipColor?: Color;
    /** The peak tick. Defaults to the text colour. */
    peakColor?: Color;
  }
  export function Meter(props: StudioMeterProps): JSX.Element;

  interface StudioPanelHeaderProps extends LayoutProps {
    /** The panel name, in the header's title style. */
    title?: string;
    /** The category line under the title. */
    category?: string;
    /** The colour of the 8x8 mark. Defaults to the accent. */
    color?: string;
    /** Controls placed at the right edge of the header. */
    children?: JSX.Children;
  }
  /**
   * Opts the panel in to HiDPI drawing, as `Card retina` does. Rendering it
   * sets the panel's retina flag.
   */
  export function PanelHeader(props: StudioPanelHeaderProps): JSX.Element;

  interface StudioBarProgressProps {
    progress?: number;
    width?: number;
    height?: number;
    flex?: number;
  }
  export function BarProgress(props: StudioBarProgressProps): JSX.Element;

  export type Color = GedkColor;
  export type StrokeOptions = GedkStrokeOptions;
  export type PolylineOptions = GedkPolylineOptions;
  export type ShapeOptions = GedkShapeOptions;
  export type DrawTextOptions = GedkDrawTextOptions;
  export type Point2D = GedkPoint2D;
  export type DrawContext = GedkDrawContext;
  export type CanvasProps = GedkCanvasProps;

  export function Toggle(props: ToggleProps): JSX.Element;
  export function SliderControl(props: SliderControlProps): JSX.Element;
  export function Knob(props: KnobProps): JSX.Element;
  export function Canvas(props: GedkCanvasProps): JSX.Element;
  export function Rect(props: RectProps): JSX.Element;
  export function Circle(props: CircleProps): JSX.Element;
  export function Line(props: LineProps): JSX.Element;
  export function Arc(props: ArcProps): JSX.Element;

  interface StudioEnvelopeDisplayProps {
    /** Attack, decay and release are shares of one total time. Hold is fixed. */
    attack: number;
    decay: number;
    /** The sustain level, from 0 to 1. Its dot sits at the sustain point. */
    sustain: number;
    release: number;
    width?: number;
    height?: number;
    flex?: number;
    /** The curve colour. @default #4FD3DB */
    color?: Color;
    /** The sustain dot colour. @default #E2EE3A */
    dotColor?: Color;
  }
  export function EnvelopeDisplay(props: StudioEnvelopeDisplayProps): JSX.Element;

  interface StudioWaveformDisplayProps {
    /** The wave index, from 0 to 44. */
    wave: number;
    width?: number;
    height?: number;
    flex?: number;
    /** The curve colour. @default #4FD3DB */
    color?: Color;
  }
  export function WaveformDisplay(props: StudioWaveformDisplayProps): JSX.Element;

  interface StudioModRoute {
    /** A name, or a choice `Param` whose value shows the choice name. */
    source: string | Param;
    /** A name, or a choice `Param` whose value shows the choice name. */
    destination: string | Param;
    /** Shown as a signed percentage, for example `+12%`. A numeric `Param` or a number. */
    amount: number | Param;
    /** A route shows when this is not 0. Without it, the route shows while its amount is nonzero. */
    active?: number;
  }
  interface StudioModRoutingListProps {
    /** An array literal. Each entry is one row, and inactive rows take no space. With no row shown, a "No routes" placeholder appears. */
    routes: StudioModRoute[];
    /** A caption above the rows. */
    title?: string;
    width?: number;
    height?: number;
    flex?: number;
  }
  export function ModRoutingList(props: StudioModRoutingListProps): JSX.Element;

  /** A drive saturation curve with the operating point. Colours: `color` (curve), `dotColor`. */
  interface TransferCurveProps extends LayoutProps {
    /** 0 to 1. Sets the saturation `k = 0.6 + 3.4 * drive`. Default 0.5. */
    drive?: number;
    /** Input from -1 to 1 where the dot sits. Default 0.55. */
    operating?: number;
    /** Compile-time sample count, from 2 to 512. Default 81. */
    points?: number;
    background?: Color;
    borderColor?: Color;
    color?: Color;
    dotColor?: Color;
  }
  export function TransferCurve(props: TransferCurveProps): JSX.Element;

  /** Filter shapes for a `ResponseCurve` band. Each is an analog prototype. */
  type ResponseFilterType = "lowpass" | "highpass" | "bandpass" | "peak" | "lowshelf" | "highshelf" | "notch";

  /** One filter of a `ResponseCurve`. Bands are summed in dB. */
  interface ResponseBand {
    /** Filter shape. Must be a string literal in the JSX. Default "lowpass". */
    type?: ResponseFilterType;
    /** Cutoff, 0 to 1 on the 20 Hz to 20 kHz log axis. Default 0.5. */
    cutoff: number;
    /** 0 to 1. Sets Q = 0.7 + 4 * resonance. Default 0. */
    resonance?: number;
    /** Gain in dB, for "peak" and the shelves. Default 0. */
    gain?: number;
  }

  /**
   * A filter magnitude response on a 20 Hz to 20 kHz log axis, with a dashed cutoff marker.
   * Give `type`, `cutoff`, `resonance` and `gain` for one filter, `bands` for several summed in dB
   * (up to 8, as an array literal), or `values` for a precomputed curve.
   */
  interface ResponseCurveProps extends LayoutProps {
    /** Filter shape for the single-band form. Default "lowpass" (a two-pole low-pass). */
    type?: ResponseFilterType;
    /** Filter shapes, one per choice index. Pair it with `typeParam`. Replaces `type`. */
    types?: ResponseFilterType[];
    /** A choice `Param` whose value picks the entry of `types`. A value past the end takes the last entry. */
    typeParam?: Param;
    /** Cutoff position on the log axis, 0 to 1. Default 0.5. */
    cutoff?: number;
    /** 0 to 1. Sets Q = 0.7 + 4 * resonance. Default 0. */
    resonance?: number;
    /** Gain in dB, for "peak" and the shelves. Default 0. */
    gain?: number;
    /** Several filters summed in dB. Replaces type, cutoff, resonance and gain. */
    bands?: ResponseBand[];
    /** A `SubscribedBuffer` of levels, 0 (floor) to 1 (top), one per point. Replaces type and bands. */
    values?: SubscribedBuffer;
    /** Compile-time sample count, from 2 to 512. Default 64. */
    points?: number;
    background?: Color;
    borderColor?: Color;
    color?: Color;
    markerColor?: Color;
  }
  export function ResponseCurve(props: ResponseCurveProps): JSX.Element;

  /** N bars from a buffer of levels (0 to 1), with a dashed gate line. */
  interface BandMeterProps extends LayoutProps {
    /** A `SubscribedBuffer` holding one level per bar, 0 to 1. */
    values: SubscribedBuffer;
    /** Compile-time bar count, from 1 to 256. */
    bars: number;
    /** Gate height, 0 to 1. Default 0.25. */
    gate?: number;
    background?: Color;
    borderColor?: Color;
    color?: Color;
    inactiveColor?: Color;
    gateColor?: Color;
  }
  export function BandMeter(props: BandMeterProps): JSX.Element;

  /** Spectrum bins from a buffer, spread evenly in frequency from `minHz` to `maxHz`. */
  interface SpectrumDisplayProps extends LayoutProps {
    /** A `SubscribedBuffer` of bin levels: 0 to 1, or dB when `floor` is set. */
    values: SubscribedBuffer;
    /** Compile-time bin count, from 2 to 512. */
    bins: number;
    /** A `SubscribedBuffer` of peak-hold levels, read the same way as `values`. */
    peaks?: SubscribedBuffer;
    /** Lowest frequency on the axis, in Hz, above 0. Default 20. */
    minHz?: number;
    /** Highest frequency on the axis, in Hz. Default 20000. */
    maxHz?: number;
    /** How frequency maps to x. Default "log". */
    axis?: "log" | "linear";
    /** Bottom of a dB scale, negative. Its presence makes `values` dB, from this floor to 0 dB. */
    floor?: number;
    /** Tilt in dB per octave around 1 kHz, added to the dB values. Needs `floor`. */
    tilt?: number;
    /** "bars" (default) or "line", a filled line through the bin levels. */
    style?: "bars" | "line";
    /** Size of the frequency tick labels. Default 9. */
    tickSize?: number;
    /** Monospace family for the tick labels. */
    font?: string;
    background?: Color;
    borderColor?: Color;
    color?: Color;
    peakColor?: Color;
    tickColor?: Color;
  }
  export function SpectrumDisplay(props: SpectrumDisplayProps): JSX.Element;

  /** A mid/side scatter of L, R pairs in a 45-degree frame, with the correlation under the plot. */
  interface GoniometerProps extends LayoutProps {
    /** A `SubscribedBuffer` of interleaved L, R samples: index 2i is L and 2i + 1 is R, each -1 to 1. */
    values: SubscribedBuffer;
    /** Compile-time pair count, from 2 to 512. The newest pair is the last one. */
    points: number;
    /** Alpha of the oldest point, 0 to 1. Default 1 (no fade). */
    fade?: number;
    /** Monospace family for the correlation readout. */
    font?: string;
    background?: Color;
    borderColor?: Color;
    color?: Color;
    tickColor?: Color;
  }
  export function Goniometer(props: GoniometerProps): JSX.Element;

  /** Trigger-stabilized real-time waveform oscilloscope display. */
  export interface ScopeProps extends LayoutProps {
    /** A `SubscribedBuffer` (from `useSignal(...)`) of length N >= 2. */
    values: SubscribedBuffer;
    /** Zero-/threshold-crossing stabilization mode. Default: `"rising"`. */
    trigger?: "none" | "rising" | "falling";
    /** Threshold amplitude for rising/falling trigger. Default: `0`. */
    triggerLevel?: number;
    /** Number of samples displayed across the plot width. Default: `N` when `trigger="none"`, else `max(2, floor(N / 2))`. */
    samples?: number;
    /** Vertical floor mapped to bottom edge. Default: `-1`. */
    min?: number;
    /** Vertical ceiling mapped to top edge. Default: `1`. */
    max?: number;
    /** Trace color. Default: `tokens.signal`. */
    color?: Color;
    /** Trace stroke width in logical px. Default: `1.5`. */
    strokeWidth?: number;
    /** Plot background color. Default: `tokens.displayBg`. */
    background?: Color;
    /** Plot border color. Default: `tokens.border`. */
    borderColor?: Color;
    /** Draw center zero-line and quarter-scale reference hairlines. Default: `true`. */
    grid?: boolean;
    /** Grid hairline color. Default: `tokens.border`. */
    gridColor?: Color;
  }
  export function Scope(props: ScopeProps): JSX.Element;
  export function ScrollView(props: ScrollViewProps): JSX.Element;
  export function TextInput(props: TextInputProps): JSX.Element;
  export function ListView(props: ListViewProps): JSX.Element;
  export function DragValue(props: DragValueProps): JSX.Element;

  /** One size of a plug-in panel: the device strip (`sm`) or a plug-in window (`md`, `lg`). */
  export type PluginSize = "sm" | "md" | "lg";

  interface PluginGridProps {
    /**
     * The name of the panel. A window shows it in its header. The strip draws no header in a
     * panel: its host draws the title bar.
     */
    title: string;
    /** The category line under the title, in the header of a window. */
    category?: string;
    /**
     * The size that the panel draws. `auto` is the default: the grid picks the size in each
     * frame. A height of 168 pixels or less is `sm`, a box of 840 by 480 pixels or more is
     * `lg`, and any other box is `md`. A pinned size draws its layout in any box.
     *
     * A panel whose root is the grid takes its size from the grid. A native panel reads the size that its host gives, and a plug-in window
     * opens at 640 by 420 pixels. The JSFX draws the strip in any box.
     *
     * A grid with no pinned size cannot be inside a repeat.
     */
    size?: "auto" | PluginSize;
    /**
     * The map of the device strip. A map is rows of area names with white space between them,
     * and `.` or `...` is an empty cell. A name is a letter, then letters, digits, `-` or `_`.
     * The cells of one name must form one rectangle, and each row needs the same count of
     * cells. The compiler reads each map at compile time and reports a fault at its place.
     *
     * The strip has columns of 48 pixels and rows that share 168 pixels, with no gap and no
     * padding. The row count must divide 168: 1, 2, 3, 4, 6, 7, 8, 12 or 14 rows, for example.
     */
    sm?: string;
    /**
     * The map of the medium window. Its tracks share the box under a header of 40 pixels in
     * equal parts, with a gap of 8 pixels and a padding of 12 pixels.
     */
    md?: string;
    /**
     * The map of the large window. Its tracks share the box under a header of 40 pixels in
     * equal parts, with a gap of 12 pixels and a padding of 16 pixels.
     */
    lg?: string;
    /** The areas. Each child is one `<PluginGrid.Area>`. */
    children?: JSX.Children;
  }

  interface PluginGridAreaProps {
    /** The name of the area in the maps. No two areas of a grid share a name. */
    name: string;
    /**
     * The controls of the area, in its middle. A function child is not supported: a display
     * with no size takes the box of its area by itself.
     */
    children?: JSX.Children;
  }

  /**
   * One layout for a plug-in panel at three sizes, from one area map for each size. It follows
   * the `PluginGrid` of studio-ui-react.
   *
   * - Each control sits in a named `<PluginGrid.Area>`. An area that the map of the size leaves
   *   out is not in the panel. The areas keep the reading order of the map.
   * - A size with no map takes the map of the nearest size that has one: `sm` tries `md` then
   *   `lg`, `md` tries `lg` then `sm`, and `lg` tries `md` then `sm`. It keeps its own tracks.
   * - Inside an area, a `Knob` with no `size` takes 30, 40 or 68 pixels at `sm`, `md` and `lg`.
   *   A `Meter` with no width takes a channel of 4, 6 or 9 pixels. A display or a `Canvas`
   *   with no `width`, `height` or `flex` takes the pixel box of its area.
   * - A grid opts the panel in to HiDPI drawing, as `PanelHeader` does.
   */
  export function PluginGrid(props: PluginGridProps): JSX.Element;
  export namespace PluginGrid {
    /** One named area of a `PluginGrid`. It must be a child of the grid. */
    export function Area(props: PluginGridAreaProps): JSX.Element;
  }

  export const tokens: StudioTokenMap;
  export function themeColor(slotOrName: number | string | Color, alpha?: number): Color;

  export const COLOR_BG: Color;
  export const COLOR_SURFACE: Color;
  export const COLOR_SURFACE_RAISED: Color;
  export const COLOR_WELL: Color;
  export const COLOR_DISPLAY_BG: Color;
  export const COLOR_BORDER: Color;
  export const COLOR_BORDER_STRONG: Color;
  export const COLOR_TEXT: Color;
  export const COLOR_TEXT_MUTED: Color;
  export const COLOR_TEXT_DIM: Color;
  export const COLOR_TEXT_INVERSE: Color;
  export const COLOR_ACCENT: Color;
  export const COLOR_ACCENT_DIM: Color;
  export const COLOR_ACCENT_HOVER: Color;
  export const COLOR_SIGNAL: Color;
  export const COLOR_WARNING: Color;
  export const COLOR_DANGER: Color;
  export const COLOR_BYPASS: Color;

  export const TOKEN_BG: number;
  export const TOKEN_SURFACE: number;
  export const TOKEN_SURFACE_RAISED: number;
  export const TOKEN_WELL: number;
  export const TOKEN_DISPLAY_BG: number;
  export const TOKEN_BORDER: number;
  export const TOKEN_BORDER_STRONG: number;
  export const TOKEN_TEXT: number;
  export const TOKEN_TEXT_MUTED: number;
  export const TOKEN_TEXT_DIM: number;
  export const TOKEN_TEXT_INVERSE: number;
  export const TOKEN_ACCENT: number;
  export const TOKEN_ACCENT_DIM: number;
  export const TOKEN_ACCENT_HOVER: number;
  export const TOKEN_SIGNAL: number;
  export const TOKEN_WARNING: number;
  export const TOKEN_DANGER: number;
  export const TOKEN_BYPASS: number;

  export const FONT_MONO: string;
  export const FONT_DISPLAY: string;
  export const FONT_UI: string;
  export const FONT_FEATURES: string;
  export const FONT_SIZE_XS: number;
  export const FONT_SIZE_SM: number;
  export const FONT_SIZE_MD: number;
  export const FONT_SIZE_LG: number;
  export const FONT_SIZE_XL: number;
  export const RADIUS_NONE: number;
  export const RADIUS_SM: number;
  export const RADIUS_MD: number;
  export const RADIUS_LG: number;
  export const RADIUS_PILL: number;
  export const SPACE_XS: number;
  export const SPACE_SM: number;
  export const SPACE_MD: number;
  export const SPACE_LG: number;
  export const SPACE_XL: number;
}

// ===========================================================================
// Standard Library (`gedk/std` and domain subpaths)
// ===========================================================================

declare module "gedk/std/math" {
  /** Returns `x` when finite and within `(-1e30, 1e30)`, otherwise `fallback`. */
  export function safeNum(x: Signal, fallback: Signal): Signal;
  /** Clamps `x` to `[lo, hi]`, guarding non-finite inputs to `lo`. */
  export function clamp(x: Signal, lo: Signal, hi: Signal): Signal;
  /** Linearly interpolates between `a` and `b` by `t`. */
  export function lerp(a: Signal, b: Signal, t: Signal): Signal;
  /** Converts decibels (`[-144, 60]`) to linear amplitude gain. */
  export function dbToGain(db: Signal): Signal;
  /** Converts linear amplitude gain to decibels (floored at `-140 dB`). */
  export function gainToDb(gain: Signal): Signal;
  /** Converts MIDI note number (`69 = A4 = 440 Hz`) to frequency in Hz. */
  export function midiToHz(note: Signal): Signal;
  /** Converts frequency in Hz to MIDI note number (`440 Hz = 69`). */
  export function hzToMidi(hz: Signal): Signal;
  /** Converts Eurorack 1 V/oct pitch CV (`0 V = C4 = 261.6256 Hz`) to frequency in Hz. */
  export function vOctToHz(voct: Signal, baseHz?: Signal): Signal;
  /** Converts frequency in Hz to Eurorack 1 V/oct pitch CV (`0 V = C4 = 261.6256 Hz`). */
  export function hzToVOct(hz: Signal, baseHz?: Signal): Signal;
  /** Bipolar attenuverter scaling `x` by `amount` in `[-1, 1]` plus optional `offset`. */
  export function attenuverter(x: Signal, amount?: Signal, offset?: Signal): Signal;
  /** Eurorack slew limiter with independent rise/fall times in seconds and linear/exponential `shape`. */
  export function slewLimiter(x: Signal, riseSec?: Signal, fallSec?: Signal, shape?: Signal): Signal;
  /** Converts milliseconds to samples at the current sample rate. */
  export function msToSamples(ms: Signal): Signal;
  /** Converts seconds to samples at the current sample rate. */
  export function secToSamples(sec: Signal): Signal;
  /** One-pole exponential smoothing coefficient for time constant `ms`. */
  export function onePoleCoef(ms: Signal): Signal;
  /** Overflow-free, NaN-safe hyperbolic tangent soft clipper. */
  export function tanhClip(x: Signal): Signal;
  /** Linear crossfade between `a` (`mix = 0`) and `b` (`mix = 1`). */
  export function crossfade(a: Signal, b: Signal, mix: Signal): Signal;
  /** Exponential one-pole parameter smoother with time constant `ms`. */
  export function smooth(x: Signal, ms?: Signal): Signal;
  /** First-order highpass DC blocker for a scalar signal. */
  export function dcBlock(x: Signal, cutoffHz?: Signal): Signal;
  /** Linear slew limiter with independent rise and fall rates in units/second. */
  export function slew(x: Signal, risePerSec: Signal, fallPerSec?: Signal): Signal;
  /** Cubic Hermite smoothstep clamped to `[0, 1]`. */
  export function smoothStep(x: Signal): Signal;
  /** Four-point Catmull-Rom / cubic Hermite interpolation between `y0` and `y1` at `t` in `[0, 1]`. */
  export function hermite(ym1: Signal, y0: Signal, y1: Signal, y2: Signal, t: Signal): Signal;
  /** Floored modulo wrapping `x` into `[lo, hi)` (defaults `lo = 0`, `hi = 1`). */
  export function wrap(x: Signal, lo?: Signal, hi?: Signal): Signal;
  /** Finite division `num / denom` returning `fallback` when `|denom| < eps` or inputs are non-finite. */
  export function safeDiv(num: Signal, denom: Signal, fallback?: Signal, eps?: Signal): Signal;
  /** Rescales a one-pole step coefficient `coefAtRef` tuned at `refRateHz` to `host.sampleRate`. */
  export function rateScaledCoef(coefAtRef: Signal, refRateHz: Signal): Signal;
}

declare module "gedk/std/combinators" {
  /** Pure stateless or stateful bus transformer mapping `SignalBus<N>` to `SignalBus<M>`. */
  export type DspStage<N extends number = 2, M extends number = N> =
    (input: SignalBus<N>) => SignalBus<M>;

  /** Return shape for telemetry-publishing functional DSP processors. */
  export interface DspOutput<M extends number = 2, S = {}> {
    readonly output: SignalBus<M>;
    readonly signals: S;
    readonly report?: HostReport;
  }

  /** Telemetry-publishing functional DSP processor compatible with `<Dsp process={...}>`. */
  export type DspProcessor<N extends number = 2, M extends number = 2, S = {}> =
    (input: SignalBus<N>) => DspOutput<M, S>;

  // Deferred conditional wrappers keep generic combinator calls non-context-sensitive when
  // passed inline to `<Dsp process={pipeDsp(...)}>{({ subscribe }) => ...}</Dsp>`, while
  // instantiating identically to `DspStage` / `DspProcessor` for every concrete channel count.
  type ResolvedDspStage<N extends number, M extends number> =
    [N] extends [never] ? never : DspStage<N, M>;
  type ResolvedDspProcessor<N extends number, M extends number, S> =
    [N] extends [never] ? never : DspProcessor<N, M, S>;

  /** Identity bus stage passing all channels through unchanged. */
  export function identity<N extends number>(input: SignalBus<N>): SignalBus<N>;

  /** Composes 1 to 8 `DspStage` functions sequentially with exact channel-width tracking. */
  export function chain<N0 extends number, N1 extends number>(
    s1: DspStage<N0, N1>,
  ): ResolvedDspStage<N0, N1>;
  export function chain<N0 extends number, N1 extends number, N2 extends number>(
    s1: DspStage<N0, N1>,
    s2: DspStage<N1, N2>,
  ): ResolvedDspStage<N0, N2>;
  export function chain<N0 extends number, N1 extends number, N2 extends number, N3 extends number>(
    s1: DspStage<N0, N1>,
    s2: DspStage<N1, N2>,
    s3: DspStage<N2, N3>,
  ): ResolvedDspStage<N0, N3>;
  export function chain<
    N0 extends number,
    N1 extends number,
    N2 extends number,
    N3 extends number,
    N4 extends number,
  >(
    s1: DspStage<N0, N1>,
    s2: DspStage<N1, N2>,
    s3: DspStage<N2, N3>,
    s4: DspStage<N3, N4>,
  ): ResolvedDspStage<N0, N4>;
  export function chain<
    N0 extends number,
    N1 extends number,
    N2 extends number,
    N3 extends number,
    N4 extends number,
    N5 extends number,
  >(
    s1: DspStage<N0, N1>,
    s2: DspStage<N1, N2>,
    s3: DspStage<N2, N3>,
    s4: DspStage<N3, N4>,
    s5: DspStage<N4, N5>,
  ): ResolvedDspStage<N0, N5>;
  export function chain<
    N0 extends number,
    N1 extends number,
    N2 extends number,
    N3 extends number,
    N4 extends number,
    N5 extends number,
    N6 extends number,
  >(
    s1: DspStage<N0, N1>,
    s2: DspStage<N1, N2>,
    s3: DspStage<N2, N3>,
    s4: DspStage<N3, N4>,
    s5: DspStage<N4, N5>,
    s6: DspStage<N5, N6>,
  ): ResolvedDspStage<N0, N6>;
  export function chain<
    N0 extends number,
    N1 extends number,
    N2 extends number,
    N3 extends number,
    N4 extends number,
    N5 extends number,
    N6 extends number,
    N7 extends number,
  >(
    s1: DspStage<N0, N1>,
    s2: DspStage<N1, N2>,
    s3: DspStage<N2, N3>,
    s4: DspStage<N3, N4>,
    s5: DspStage<N4, N5>,
    s6: DspStage<N5, N6>,
    s7: DspStage<N6, N7>,
  ): ResolvedDspStage<N0, N7>;
  export function chain<
    N0 extends number,
    N1 extends number,
    N2 extends number,
    N3 extends number,
    N4 extends number,
    N5 extends number,
    N6 extends number,
    N7 extends number,
    N8 extends number,
  >(
    s1: DspStage<N0, N1>,
    s2: DspStage<N1, N2>,
    s3: DspStage<N2, N3>,
    s4: DspStage<N3, N4>,
    s5: DspStage<N4, N5>,
    s6: DspStage<N5, N6>,
    s7: DspStage<N6, N7>,
    s8: DspStage<N7, N8>,
  ): ResolvedDspStage<N0, N8>;

  /** Pipes a `DspProcessor` through 0 to 8 post-stages while preserving its exact `signals` map `S`. */
  export function pipeDsp<N0 extends number, M0 extends number, S>(
    source: DspProcessor<N0, M0, S>,
  ): ResolvedDspProcessor<N0, M0, S>;
  export function pipeDsp<N0 extends number, M0 extends number, S, M1 extends number>(
    source: DspProcessor<N0, M0, S>,
    s1: DspStage<M0, M1>,
  ): ResolvedDspProcessor<N0, M1, S>;
  export function pipeDsp<
    N0 extends number,
    M0 extends number,
    S,
    M1 extends number,
    M2 extends number,
  >(
    source: DspProcessor<N0, M0, S>,
    s1: DspStage<M0, M1>,
    s2: DspStage<M1, M2>,
  ): ResolvedDspProcessor<N0, M2, S>;
  export function pipeDsp<
    N0 extends number,
    M0 extends number,
    S,
    M1 extends number,
    M2 extends number,
    M3 extends number,
  >(
    source: DspProcessor<N0, M0, S>,
    s1: DspStage<M0, M1>,
    s2: DspStage<M1, M2>,
    s3: DspStage<M2, M3>,
  ): ResolvedDspProcessor<N0, M3, S>;
  export function pipeDsp<
    N0 extends number,
    M0 extends number,
    S,
    M1 extends number,
    M2 extends number,
    M3 extends number,
    M4 extends number,
  >(
    source: DspProcessor<N0, M0, S>,
    s1: DspStage<M0, M1>,
    s2: DspStage<M1, M2>,
    s3: DspStage<M2, M3>,
    s4: DspStage<M3, M4>,
  ): ResolvedDspProcessor<N0, M4, S>;
  export function pipeDsp<
    N0 extends number,
    M0 extends number,
    S,
    M1 extends number,
    M2 extends number,
    M3 extends number,
    M4 extends number,
    M5 extends number,
  >(
    source: DspProcessor<N0, M0, S>,
    s1: DspStage<M0, M1>,
    s2: DspStage<M1, M2>,
    s3: DspStage<M2, M3>,
    s4: DspStage<M3, M4>,
    s5: DspStage<M4, M5>,
  ): ResolvedDspProcessor<N0, M5, S>;
  export function pipeDsp<
    N0 extends number,
    M0 extends number,
    S,
    M1 extends number,
    M2 extends number,
    M3 extends number,
    M4 extends number,
    M5 extends number,
    M6 extends number,
  >(
    source: DspProcessor<N0, M0, S>,
    s1: DspStage<M0, M1>,
    s2: DspStage<M1, M2>,
    s3: DspStage<M2, M3>,
    s4: DspStage<M3, M4>,
    s5: DspStage<M4, M5>,
    s6: DspStage<M5, M6>,
  ): ResolvedDspProcessor<N0, M6, S>;
  export function pipeDsp<
    N0 extends number,
    M0 extends number,
    S,
    M1 extends number,
    M2 extends number,
    M3 extends number,
    M4 extends number,
    M5 extends number,
    M6 extends number,
    M7 extends number,
  >(
    source: DspProcessor<N0, M0, S>,
    s1: DspStage<M0, M1>,
    s2: DspStage<M1, M2>,
    s3: DspStage<M2, M3>,
    s4: DspStage<M3, M4>,
    s5: DspStage<M4, M5>,
    s6: DspStage<M5, M6>,
    s7: DspStage<M6, M7>,
  ): ResolvedDspProcessor<N0, M7, S>;
  export function pipeDsp<
    N0 extends number,
    M0 extends number,
    S,
    M1 extends number,
    M2 extends number,
    M3 extends number,
    M4 extends number,
    M5 extends number,
    M6 extends number,
    M7 extends number,
    M8 extends number,
  >(
    source: DspProcessor<N0, M0, S>,
    s1: DspStage<M0, M1>,
    s2: DspStage<M1, M2>,
    s3: DspStage<M2, M3>,
    s4: DspStage<M3, M4>,
    s5: DspStage<M4, M5>,
    s6: DspStage<M5, M6>,
    s7: DspStage<M6, M7>,
    s8: DspStage<M7, M8>,
  ): ResolvedDspProcessor<N0, M8, S>;

  /** Blends dry input (`mix = 0`) with `stage(input)` (`mix = 1`). */
  export function wetDry<N extends number>(mix: Signal, stage: DspStage<N, N>): ResolvedDspStage<N, N>;
  /** Runs two stages in parallel and blends `a` (`mix = 0`) with `b` (`mix = 1`). */
  export function parallel<N extends number>(
    a: DspStage<N, N>,
    b: DspStage<N, N>,
    mix?: Signal,
  ): ResolvedDspStage<N, N>;
  /** Encodes stereo to mid/side, applies `midStage` and `sideStage`, and decodes to stereo. */
  export function midSide(midStage: DspStage<1, 1>, sideStage: DspStage<1, 1>): DspStage<2, 2>;
  /** Lifts a mono scalar function into a dual-mono stereo stage. */
  export function stereo(monoFn: (x: Signal) => Signal): DspStage<2, 2>;
  /**
   * Wraps a memoryless scalar function in 2x oversampling (4-tap Lagrange midpoint
   * interpolation + 3-tap `[0.25, 0.5, 0.25]` decimation; fixed `1.5`-sample latency).
   */
  export function oversample2x(fn: (x: Signal) => Signal): (x: Signal) => Signal;
  /** Wraps a stereo-output stage to publish `level` and a 256-sample `wave` ring buffer. */
  export function withMeter<N extends number>(
    stage: DspStage<N, 2>,
  ): ResolvedDspProcessor<N, 2, { readonly level: Signal; readonly wave: SignalBuffer }>;
}

declare module "gedk/std/osc" {
  /** PolyBLEP current-sample step residual `0.5 * t^2` for `t` clamped to `[0, 1]`. */
  export function thisBlepSample(t: Signal): Signal;
  /** PolyBLEP next-sample step residual `-0.5 * (1 - t)^2` for `t` clamped to `[0, 1]`. */
  export function nextBlepSample(t: Signal): Signal;
  /** PolyBLAMP (integrated PolyBLEP) next-sample slope residual in `[0, 0.1875]` for `t` clamped to `[0, 1]`. */
  export function nextIntegratedBlepSample(t: Signal): Signal;
  /** PolyBLAMP (integrated PolyBLEP) current-sample slope residual in `[0, 0.1875]` for `t` clamped to `[0, 1]`. */
  export function thisIntegratedBlepSample(t: Signal): Signal;
  /** Unipolar phase accumulator in `[0, 1)` advancing at `freq` Hz with optional hard sync. */
  export function phasor(freq: Signal, sync?: Signal): Signal;
  /** Pure sine oscillator at `freq` Hz with optional phase offset (radians) and sync. */
  export function sineOsc(freq: Signal, phaseOffset?: Signal, sync?: Signal): Signal;
  /** PolyBLAMP anti-aliased triangle oscillator in `[-1, 1]` at `freq` Hz. */
  export function triOsc(freq: Signal, sync?: Signal): Signal;
  /** PolyBLEP anti-aliased sawtooth oscillator in `[-1, 1]`. */
  export function sawOsc(freq: Signal, sync?: Signal): Signal;
  /** PolyBLEP anti-aliased pulse/square oscillator with pulse width `pw` in `[0.05, 0.95]`. */
  export function pulseOsc(freq: Signal, pw?: Signal, sync?: Signal): Signal;
  /** Sub-octave sine/square hybrid oscillator one octave below `freq` Hz. */
  export function subOsc(freq: Signal, shape?: Signal, sync?: Signal): Signal;
  /** Deterministic white noise in `[-1, 1]` using the exact 31-bit Park-Miller LCG. */
  export function noiseOsc(seed?: Signal): Signal;
  /** Continuously variable PolyBLEP/PolyBLAMP triangle (`0`) to saw (`0.5`) to square (`1`) oscillator with variable slope/PW. */
  export function shapeOsc(freq: Signal, pw?: Signal, shape?: Signal): Signal;
  /** Hard-synced variable-shape oscillator with internal master at `masterFreq` Hz and sub-sample BLEP-corrected reset. */
  export function hardSyncOsc(
    masterFreq: Signal,
    slaveFreq: Signal,
    pw?: Signal,
    shape?: Signal,
  ): Signal;
  /** Band-limited impulse-train oscillator at `freq` Hz with sample-rate-scaled smoothing and rising-edge `sync`. */
  export function impulseOsc(freq: Signal, sync?: Signal): Signal;
  /** Sample-and-hold stepped noise at `rateHz` Hz with PolyBLEP smoothing and rising-edge `sync`. */
  export function steppedNoise(rateHz: Signal, sync?: Signal, seed?: number): Signal;
  /** Clean-room maximal-length bipolar LFSR noise (`shortMode`: 0 = 15-bit long, 1 = 7-bit short metallic). */
  export function lfsrNoise(rateHz: Signal, shortMode?: Signal, seed?: number): Signal;
  /** Causal minimum-phase band-limited step (MinBLEP) residual helper. */
  export function minBlep(phase: Signal, inc: Signal, step?: Signal): Signal;
}

declare module "gedk/std/synthesis" {
  import type { VoiceSignals } from "gedk/std/instruments";

  /** Per-operator configuration for `fm4Voice`. */
  export interface Fm4OpOpts {
    readonly ratio?: Signal;
    readonly detuneHz?: Signal;
    readonly level?: Signal;
    readonly attackMs?: Signal;
    readonly decayMs?: Signal;
    readonly sustain?: Signal;
    readonly releaseMs?: Signal;
  }

  /** Configuration options for the clean-room 4-operator FM voice `fm4Voice`. */
  export interface Fm4VoiceOpts {
    /** 4-operator FM routing topology `0..7` (default `0`: serial `1->2->3->4`). */
    readonly algorithm?: Signal;
    /** Operator 1 self-feedback depth in radians `[0, 4]` (default `0`). */
    readonly feedback?: Signal;
    readonly op1?: Fm4OpOpts;
    readonly op2?: Fm4OpOpts;
    readonly op3?: Fm4OpOpts;
    readonly op4?: Fm4OpOpts;
    readonly bendRange?: Signal;
    readonly pitchOctaves?: Signal;
  }

  /** Chebyshev additive oscillator at `freq` Hz with `center`, `spread`, `oddEven` balance, and Nyquist suppression. */
  export function additiveOsc(
    freq: Signal,
    center?: Signal,
    spread?: Signal,
    oddEven?: Signal,
    harmonics?: number,
  ): Signal;
  /**
   * 3-axis trilinearly interpolated wavetable oscillator (`frame`, `x`, `y` each independently in `[0, 1]`).
   * Memory layout: `(bank * 16 + row * 4 + col) * 64 + sample` (`2 x 4 x 4 x 64 = 2048` samples).
   * Accepts an optional pure initializer callback (`rdtable(2048, ...)`) or a compile-time `AudioAsset` (`audioTable`).
   */
  export function wavetableOsc(
    freq: Signal,
    frame?: Signal,
    x?: Signal,
    y?: Signal,
    source?: ((index: number) => Signal) | AudioAsset,
  ): Signal;
  /** Analytic 2-D wave-terrain oscillator with 2x midpoint oversampling and pitch-tracked DC blocker. */
  export function waveTerrainOsc(
    freq: Signal,
    terrain?: Signal,
    radius?: Signal,
    offset?: Signal,
  ): Signal;
  /** PolyBLEP-corrected carrier-synced formant sine oscillator (`carrierFreq` and `formantFreq` in Hz, `phaseShift` in cycles). */
  export function formantOsc(
    carrierFreq: Signal,
    formantFreq: Signal,
    phaseShift?: Signal,
  ): Signal;
  /** Dual-formant VOSIM oscillator synced to `carrierFreq` Hz with integrated DC removal across `shape` in `[0, 1]`. */
  export function vosimOsc(
    carrierFreq: Signal,
    formant1Freq: Signal,
    formant2Freq: Signal,
    shape?: Signal,
  ): Signal;
  /** Windowed formant grainlet oscillator synced to `carrierFreq` Hz with 3-segment window `shape`, `bleed`, and PolyBLEP reset. */
  export function grainletOsc(
    carrierFreq: Signal,
    formantFreq: Signal,
    shape?: Signal,
    bleed?: Signal,
  ): Signal;
  /** 2x sub-stepped phase-distortion oscillator at `freq` Hz with linear `ratio`, `depth`, `symmetry`, and HF attenuation. */
  export function phaseDistortionOsc(
    freq: Signal,
    ratio?: Signal,
    depth?: Signal,
    symmetry?: Signal,
  ): Signal;
  /** Clean-room floating-point PM FM operator with 2-sample averaged self-feedback (`feedbackAmt` in radians) and rising-edge `sync`. */
  export function fm4Operator(
    freq: Signal,
    phaseMod?: Signal,
    level?: Signal,
    feedbackAmt?: Signal,
    sync?: Signal,
  ): Signal;
  /** Clean-room 4-operator FM voice with 8 routing algorithms (`0..7`), compatible with `poly(voices, voiceFn)`. */
  export function fm4Voice(voice: VoiceSignals, opts?: Fm4VoiceOpts): SignalBus<2>;
}

declare module "gedk/std/lfo" {
  /** Bipolar sine LFO in `[-1, 1]`. */
  export function sineLfo(rateHz: Signal, phaseOffset?: Signal): Signal;
  /** Bipolar triangle LFO in `[-1, 1]`. */
  export function triLfo(rateHz: Signal, phaseOffset?: Signal): Signal;
  /** Bipolar sawtooth LFO in `[-1, 1]`. */
  export function sawLfo(rateHz: Signal, phaseOffset?: Signal): Signal;
  /** Bipolar square LFO in `[-1, 1]`. */
  export function squareLfo(rateHz: Signal, phaseOffset?: Signal): Signal;
  /** Multi-shape bipolar LFO (`0 = sine`, `1 = tri`, `2 = saw`, `3 = square`). */
  export function lfo(rateHz: Signal, shape?: Signal, phaseOffset?: Signal): Signal;
  /** Maps a bipolar `[-1, 1]` signal into `[0, 1]`. */
  export function unipolar(sig: Signal): Signal;
  /** Maps a bipolar `[-1, 1]` signal into `[lo, hi]`. */
  export function modRange(sig: Signal, lo: Signal, hi: Signal): Signal;
  /** Converts a signed octave offset to a frequency multiplier `2^octaves`. */
  export function octavesToRatio(octaves: Signal): Signal;
}

declare module "gedk/std/envelopes" {
  /** Gate/trigger-driven ADSR envelope generator in `[0, 1]`. */
  export function adsr(
    gate: Signal,
    attackMs: Signal,
    decayMs: Signal,
    sustain: Signal,
    releaseMs: Signal,
    trigger?: Signal,
  ): Signal;
  /** Attack-Release envelope generator in `[0, 1]`. */
  export function ar(gate: Signal, attackMs: Signal, releaseMs: Signal, trigger?: Signal): Signal;
  /** Percussive exponential decay envelope fired on `trigger > 0.5`. */
  export function decayEnv(trigger: Signal, decayMs: Signal): Signal;
  /** Peak envelope follower with separate attack and release time constants. */
  export function peakFollower(attackMs?: Signal, releaseMs?: Signal): (x: Signal) => Signal;
  /** Exponential RMS envelope follower. */
  export function rmsFollower(windowMs?: Signal): (x: Signal) => Signal;
}

declare module "gedk/std/modulation" {
  /** Emits a 1-sample pulse (`1` or `0`) when `sig > threshold && z1(sig) <= threshold` (default `threshold = 0.5`). */
  export function risingEdge(sig: Signal, threshold?: Signal): Signal;
  /** Emits a 1-sample pulse (`1` or `0`) when `sig <= threshold && z1(sig) > threshold` (default `threshold = 0.5`). */
  export function fallingEdge(sig: Signal, threshold?: Signal): Signal;
  /** Latches `input` on each rising edge of `trigger` (`> 0.5`) and holds until the next rising edge. */
  export function sampleHold(input: Signal, trigger: Signal): Signal;
  /** Pure easing transfer curve on `t` in `[0, 1]` (`curve`: 0 linear, 1 cosine, 2 quartic in, 3 quartic out, 4 step). */
  export function ease(t: Signal, curve?: Signal): Signal;
  /** Keyframe interpolation across a compile-time array `points` by `position` in `[0, 1]` with easing `curve`. */
  export function keyframes(position: Signal, points: readonly number[], curve?: Signal): Signal;
  /** Function generator returning `[out, eoa, eoc]` (`riseMs`/`fallMs` in ms, `shape` in `[0, 1]`, `mode`: 0 one-shot, 1 gated, 2 looping). */
  export function functionGenerator(
    riseMs: Signal,
    fallMs: Signal,
    shape?: Signal,
    mode?: Signal,
    trigger?: Signal,
  ): SignalBus<3>;
  /** Multi-stage segment generator returning `[value, stageNorm]` (`mode`: 0 one-shot, 1 loop, 2 step, 3 cascade; rising-edge `trigger`). */
  export function segmentGenerator(
    levels: readonly number[],
    timesMs: readonly number[],
    curves: readonly number[],
    mode?: Signal,
    trigger?: Signal,
  ): SignalBus<2>;
  /** Chaotic Lorenz attractor modulator returning bounded bipolar normalized `[x, y, z]` in `[-1, 1]`. */
  export function lorenz(rateHz?: Signal): SignalBus<3>;
  /** Jittered clock emitting `[trigger, phase]` using exact f64 Park-Miller LCG arithmetic. */
  export function clock(rateHz: Signal, jitter?: Signal, seed?: number): SignalBus<2>;
  /** Probabilistic gate router emitting `[outA, outB]`, rolling once per rising edge of `trigger`. */
  export function bernoulliGate(trigger: Signal, probability?: Signal, seed?: number): SignalBus<2>;
  /** Rising-edge-triggered shaped random value in `[0, 1]` with Marbles `spread` and `bias` controls. */
  export function randomValue(
    trigger: Signal,
    spread?: Signal,
    bias?: Signal,
    seed?: number,
  ): Signal;
  /** Turing-machine / Marbles looping random shift register (`length` in `[1, 16]`, `lock` in `[0, 1]`), rising-edge triggered. */
  export function randomRegister(
    trigger: Signal,
    lock?: Signal,
    length?: Signal,
    seed?: number,
  ): Signal;
  /** Snaps continuous note value (semitones / MIDI) to nearest pitch in compile-time `scale` (mod 12), shifted by `root`. */
  export function quantizePitch(note: Signal, scale: readonly number[], root?: Signal): Signal;
  /** Stable integer step quantizer in `[0, steps - 1]` with hysteresis to prevent boundary chatter. */
  export function hysteresisQuantize(
    value: Signal,
    steps: Signal,
    hysteresis?: Signal,
    symmetric?: boolean,
  ): Signal;
  /** Clean-room fractional phase accumulator emitting integer ticks per host sample at `rateHz` (below or above sample rate). */
  export function tickClock(rateHz: Signal): Signal;
  /** Schmitt trigger comparator with hysteresis (`lowThreshold = 0.1`, `highThreshold = 1.0`). */
  export function schmittTrigger(x: Signal, lowThreshold?: Signal, highThreshold?: Signal): Signal;
  /** Rising-edge clock divider emitting a 1-sample pulse every `divisor` clocks (`1..64`) with optional `reset`. */
  export function clockDivider(clock: Signal, divisor?: Signal, reset?: Signal): Signal;
}

declare module "gedk/std/filters" {
  import type { DspStage } from "gedk/std/combinators";

  /** One-pole lowpass filter stage. */
  export function onePoleLowpass<N extends number = 2>(cutoffHz: Signal): DspStage<N, N>;
  /** One-pole highpass filter stage. */
  export function onePoleHighpass<N extends number = 2>(cutoffHz: Signal): DspStage<N, N>;
  /** Zero-delay-feedback state-variable lowpass filter stage. */
  export function svfLowpass<N extends number = 2>(cutoffHz: Signal, res?: Signal): DspStage<N, N>;
  /** Zero-delay-feedback state-variable highpass filter stage. */
  export function svfHighpass<N extends number = 2>(cutoffHz: Signal, res?: Signal): DspStage<N, N>;
  /** Zero-delay-feedback state-variable bandpass filter stage. */
  export function svfBandpass<N extends number = 2>(cutoffHz: Signal, res?: Signal): DspStage<N, N>;
  /** Zero-delay-feedback state-variable notch filter stage. */
  export function svfNotch<N extends number = 2>(cutoffHz: Signal, res?: Signal): DspStage<N, N>;
  /** Multi-mode ZDF SVF stage (`0 = LP`, `1 = HP`, `2 = BP`, `3 = Notch`). */
  export function svf<N extends number = 2>(
    mode: Signal,
    cutoffHz: Signal,
    res?: Signal,
  ): DspStage<N, N>;
  /** Second-order RBJ biquad lowpass filter stage. */
  export function biquadLowpass<N extends number = 2>(cutoffHz: Signal, q?: Signal): DspStage<N, N>;
  /** Second-order RBJ biquad highpass filter stage. */
  export function biquadHighpass<N extends number = 2>(cutoffHz: Signal, q?: Signal): DspStage<N, N>;
  /** Second-order RBJ peaking EQ filter stage. */
  export function biquadPeak<N extends number = 2>(
    cutoffHz: Signal,
    q?: Signal,
    gainDb?: Signal,
  ): DspStage<N, N>;
  /** Second-order RBJ low-shelf EQ filter stage. */
  export function biquadLowShelf<N extends number = 2>(
    cutoffHz: Signal,
    gainDb?: Signal,
    slope?: Signal,
  ): DspStage<N, N>;
  /** Second-order RBJ high-shelf EQ filter stage. */
  export function biquadHighShelf<N extends number = 2>(
    cutoffHz: Signal,
    gainDb?: Signal,
    slope?: Signal,
  ): DspStage<N, N>;
  /** Multi-channel DC blocker filter stage. */
  export function dcBlocker<N extends number = 2>(cutoffHz?: Signal): DspStage<N, N>;
  /** Simultaneous ZDF SVF outputs `[lp, bp, hp, notch]` from one shared state (optional unity-peak BP). */
  export function svfOutputs(
    x: Signal,
    cutoffHz: Signal,
    res?: Signal,
    unityPeakBp?: boolean,
  ): SignalBus<4>;
  /** Continuous LP (`0`) to BP (`0.5`) to HP (`1`) morphing ZDF SVF stage. */
  export function svfMorph<N extends number = 2>(
    cutoffHz: Signal,
    res?: Signal,
    morph?: Signal,
  ): DspStage<N, N>;
  /** Fourth-order Linkwitz-Riley (LR4) crossover returning `[low, high]` with flat allpass sum. */
  export function crossover(x: Signal, cutoffHz: Signal): SignalBus<2>;
  /** Nonlinear 4-pole TPT/ZDF transistor-ladder lowpass filter stage (`24 dB/oct`) with bounded `tanhClip` saturation. */
  export function ladderLowpass<N extends number = 2>(
    cutoffHz: Signal,
    res?: Signal,
    drive?: Signal,
    passbandComp?: Signal,
  ): DspStage<N, N>;
  /** Saturating Chamberlin SVF stage with bounded `tanhClip` loop saturation (`mode`: `0=LP, 1=HP, 2=BP, 3=Notch`). */
  export function saturatingSvf<N extends number = 2>(
    cutoffHz: Signal,
    res?: Signal,
    drive?: Signal,
    mode?: Signal,
  ): DspStage<N, N>;
  /** Parallel N-band resonant ZDF bandpass filter bank stage with log-spaced center frequencies from `lowHz` to `highHz`. */
  export function filterBank<N extends number = 2>(
    bands: number,
    lowHz: Signal,
    highHz: Signal,
    q?: Signal,
    gains?: readonly Signal[],
  ): DspStage<N, N>;
  /** Configuration options for the multi-band channel `vocoder` stage. */
  export interface VocoderOpts {
    readonly bands?: number;
    readonly formantShift?: Signal;
    readonly releaseMs?: Signal;
    readonly freeze?: Signal;
    readonly lowHz?: number;
    readonly highHz?: number;
    readonly emphasis?: Signal;
    readonly stereoWidth?: Signal;
  }
  /** Multi-band channel vocoder stage (`input[0]` = modulator, `input[1]` = carrier, stereo output). */
  export function vocoder(opts?: VocoderOpts): DspStage<2, 2>;
}

declare module "gedk/std/distortion" {
  import type { DspStage } from "gedk/std/combinators";

  /** Hyperbolic-tangent soft clipper stage. */
  export function softClipper<N extends number = 2>(driveDb?: Signal, mix?: Signal): DspStage<N, N>;
  /** Hard clipper stage with configurable ceiling. */
  export function hardClipper<N extends number = 2>(
    driveDb?: Signal,
    ceiling?: Signal,
    mix?: Signal,
  ): DspStage<N, N>;
  /** Asymmetric tube-style overdrive stage with post-clip tone filter. */
  export function overdrive<N extends number = 2>(
    driveDb?: Signal,
    toneHz?: Signal,
    mix?: Signal,
  ): DspStage<N, N>;
  /** High-gain asymmetric fuzz stage. */
  export function fuzz<N extends number = 2>(
    driveDb?: Signal,
    asymmetry?: Signal,
    mix?: Signal,
  ): DspStage<N, N>;
  /** West-coast sine wavefolder stage. */
  export function wavefolder<N extends number = 2>(
    driveDb?: Signal,
    symmetry?: Signal,
    mix?: Signal,
  ): DspStage<N, N>;
  /** Bit-depth quantizer and sample-rate reduction bitcrusher stage. */
  export function bitcrusher<N extends number = 2>(
    bits?: Signal,
    downsampleFactor?: Signal,
    mix?: Signal,
  ): DspStage<N, N>;
  /** Multi-mode distortion stage (`0 = Soft`, `1 = Hard`, `2 = Overdrive`, `3 = Fuzz`, `4 = Fold`, `5 = Crush`). */
  export function distortion<N extends number = 2>(
    mode: Signal,
    driveDb?: Signal,
    toneHz?: Signal,
    mix?: Signal,
  ): DspStage<N, N>;
  /**
   * Scalar two-input digital ring modulator (`4 * carrier * modulator * (1 + 8 * drive)`
   * softly bounded in `(-1, 1)`). Returns exact `0` when either input is `0`.
   */
  export function ringMod(carrier: Signal, modulator: Signal, drive?: Signal): Signal;
  /**
   * Scalar two-input double-balanced diode-bridge ring modulator model with conduction dead zone
   * and bounded `tanhClip` saturation. Nulls cleanly to exact `0` when either input is `0`.
   */
  export function diodeRingMod(carrier: Signal, modulator: Signal, drive?: Signal): Signal;
  /** Scalar two-input cross-folder with Gaussian-windowed sine/tanh transfer and bounded `tanhClip` saturation. */
  export function crossFold(carrier: Signal, modulator: Signal, timbre?: Signal): Signal;
  /**
   * Scalar two-input full 16-bit bitwise XOR cross-modulation implemented with exact f64 bit math.
   * `timbre` in `[0, 1]` blends from `(carrier + modulator) * 0.7` (`0`) to full 16-bit XOR (`1`, default).
   */
  export function digitalXor(carrier: Signal, modulator: Signal, timbre?: Signal): Signal;
  /** Scalar two-input analog comparator cross-modulation morphing across 4 comparison stages (`timbre` in `[0, 1]`). */
  export function comparatorMod(carrier: Signal, modulator: Signal, timbre?: Signal): Signal;
  /**
   * 2x-oversampled two-input cross-modulation stage (`[carrier, modulator]`) morphing continuously across
   * crossfade (`0.0`), `crossFold` (`0.2`), `diodeRingMod` (`0.4`), `ringMod` (`0.6`), `digitalXor` (`0.8`),
   * and `comparatorMod` (`1.0`). Output channel 0 is cross-modulated and channel 1 is the latency-aligned
   * auxiliary sum `(carrier + modulator) * 0.5` sharing the exact same `1.5`-sample linear-phase delay.
   */
  export function crossModulate(algorithm?: Signal, timbre?: Signal): DspStage<2, 2>;
  /**
   * 5-cell Buchla 259 diode-resistor deadband wavefolder stage with automatic `dcBlock(..., 25)` when
   * asymmetric (`symmetry !== 0`). Choose over `wavefolder` for richer analog multi-stage folding.
   */
  export function circuitFolder<N extends number = 2>(
    driveDb?: Signal,
    symmetry?: Signal,
    mix?: Signal,
  ): DspStage<N, N>;
  /**
   * ITU-T G.711 mu-law companding quantizer stage with finer resolution near `0` than near `+/-1`.
   * `steps` in `[2, 65536]` (default `64`), `mu` in `[1, 1024]` (default `255`), `mix` in `[0, 1]` (default `1`).
   */
  export function muLawCrusher<N extends number = 2>(
    steps?: Signal,
    mu?: Signal,
    mix?: Signal,
  ): DspStage<N, N>;
  /**
   * PolyBLEP-corrected sample-rate reducer taking `targetRateHz` in Hz (`[20, host.sampleRate]`, default `8000`)
   * with exact dry bypass when `targetRateHz >= host.sampleRate`. Choose over `bitcrusher` for sample-rate-independent
   * anti-aliased decimation without bit-depth crushing.
   */
  export function rateReducer<N extends number = 2>(
    targetRateHz?: Signal,
    mix?: Signal,
  ): DspStage<N, N>;
}

declare module "gedk/std/time" {
  import type { DspStage } from "gedk/std/combinators";

  /**
   * Fractional delay read with linear interpolation (`delaySamples` clamped to `[0, maxSamples - 2]`).
   * `maxSamples` must be a compile-time constant sized at 192 kHz.
   */
  export function delayLinear(x: Signal, delaySamples: Signal, maxSamples: number): Signal;
  /**
   * Fractional delay read with 4-point Catmull-Rom / cubic Hermite interpolation
   * (`delaySamples` clamped to `[1, maxSamples - 3]`). `maxSamples` must be a compile-time constant (`>= 4`).
   */
  export function delayHermite(x: Signal, delaySamples: Signal, maxSamples: number): Signal;
  /** Fractional feedback delay stage (`maxMs` defaults to 2000 ms at up to 192 kHz). */
  export function delayStage<N extends number = 2>(
    timeMs: Signal,
    fb?: Signal,
    mix?: Signal,
    maxMs?: number,
  ): DspStage<N, N>;
  /** Stereo ping-pong feedback delay stage. */
  export function pingPongDelay(
    timeMs: Signal,
    fb?: Signal,
    mix?: Signal,
    maxMs?: number,
  ): DspStage<2, 2>;
  /**
   * Stereo modulated chorus stage (`maxSamples = 8192`).
   * Choose `chorus` for simple single-LFO quadrature stereo doubling with explicit `rateHz` and `depthMs`;
   * choose `ensemble` for three-phase string-machine / BBD stereo widening.
   */
  export function chorus(rateHz?: Signal, depthMs?: Signal, mix?: Signal): DspStage<2, 2>;
  /** Stereo modulated flanger stage (`maxSamples = 8192`). */
  export function flanger(
    rateHz?: Signal,
    depthMs?: Signal,
    fb?: Signal,
    mix?: Signal,
  ): DspStage<2, 2>;
  /** Stereo amplitude tremolo stage. */
  export function tremolo(rateHz?: Signal, depth?: Signal, stereoPhase?: Signal): DspStage<2, 2>;
  /** Stereo equal-power auto-panner stage. */
  export function autoPan(rateHz?: Signal, depth?: Signal): DspStage<2, 2>;
  /** Feedback comb filter stage with high-frequency damping. */
  export function combFilter<N extends number = 2>(
    delayMs: Signal,
    fb?: Signal,
    damp?: Signal,
    maxSamples?: number,
  ): DspStage<N, N>;
  /** Schroeder allpass diffuser stage. */
  export function allpass<N extends number = 2>(
    delayMs: Signal,
    gain?: Signal,
    maxSamples?: number,
  ): DspStage<N, N>;
  /** Stereo Schroeder algorithmic reverb (`maxSamples = 16384` per line). */
  export function schroederReverb(roomSize?: Signal, damp?: Signal, mix?: Signal): DspStage<2, 2>;
  /**
   * Standalone channel-generic multi-stage integer-delay allpass diffuser (`stages` in `1..=8`, default `4`).
   * Alternates L/R prime delay tables across even/odd channels, preserving stereo decorrelation for `N = 2`
   * and Parseval energy at `mix = 1`; delay ceilings are sized for 192 kHz.
   */
  export function diffuser<N extends number = 2>(stages?: number, diffusion?: Signal, mix?: Signal): DspStage<N, N>;
  /**
   * Stereo Griesinger/Dattorro plate-style tank reverb with 4-stage input diffuser,
   * cross-coupled modulated allpass tank, bounded `tanhClip` saturation, and DC blocking.
   * `damp` is in `[0, 1]` (higher = darker, matching `schroederReverb`).
   */
  export function plateReverb(
    decay?: Signal,
    diffusion?: Signal,
    damp?: Signal,
    modDepth?: Signal,
    mix?: Signal,
  ): DspStage<2, 2>;
  /**
   * Stereo three-phase BBD-style string ensemble driven by locked slow (~0.75 Hz) and fast (~6.58 Hz)
   * LFOs at 0/120/240 degrees with symmetric L/R cross-channel mixing.
   * Choose `ensemble` for classic triple-BBD string widening; choose `chorus` for single-LFO quadrature doubling.
   */
  export function ensemble(depth?: Signal, rateScale?: Signal, mix?: Signal): DspStage<2, 2>;
  /**
   * Stereo tape wow & flutter stage with randomly drifting wow, flutter, fractional delay modulation,
   * and rate-compensated tape damping (`damp` in `[0, 1]`, higher = darker; `seed` compile-time PRNG seed).
   */
  export function wowFlutter(
    amount?: Signal,
    rateScale?: Signal,
    damp?: Signal,
    mix?: Signal,
    seed?: number,
  ): DspStage<2, 2>;
}

declare module "gedk/std/texture" {
  import type { DspStage } from "gedk/std/combinators";

  /** Options for `granular` stereo granular synthesis stage. */
  export interface GranularOpts {
    readonly position?: Signal;
    readonly size?: Signal;
    readonly density?: Signal;
    readonly pitchSemitones?: Signal;
    readonly texture?: Signal;
    readonly stereoSpread?: Signal;
    readonly freeze?: Signal;
    readonly mix?: Signal;
    readonly numGrains?: number;
    readonly maxMs?: number;
  }

  /**
   * Stereo freezable circular stream buffer returning `[streamL, streamR, freezeGate, freezeOffset]`.
   * Locks into exact unity-gain integer-sample recirculation while `freeze >= 0.5`; `maxMs` is sized at 192 kHz.
   */
  export function freezeBuffer(
    inL: Signal,
    inR: Signal,
    freeze: Signal,
    bufferMs?: Signal,
    maxMs?: number,
  ): SignalBus<4>;
  /**
   * Stereo granular synthesizer over a freezable buffer (`numGrains` in `1..=8`, default `4`;
   * `maxMs` default `1000` sized at 192 kHz).
   */
  export function granular(opts?: GranularOpts): DspStage<2, 2>;
  /**
   * Stereo two-tap delay-line pitch shifter (`pitchSemitones` in `[-24, 24]`, `windowMs` in `[10, 64]` ms,
   * `mix` in `[0, 1]`). Exact zero-delay identity passthrough when `|pitchSemitones| <= 0.02`,
   * smoothly crossfading across `[0.02, 0.07]` semitones.
   */
  export function pitchShifter(
    pitchSemitones?: Signal,
    windowMs?: Signal,
    mix?: Signal,
  ): DspStage<2, 2>;
  /**
   * Stereo looping delay over a freezable buffer: live smoothed fractional delay (`position`),
   * or frozen variable-speed sub-loop playback (`position`, `size`, `pitchSemitones`) with crossfaded seams.
   */
  export function loopingDelay(
    position?: Signal,
    size?: Signal,
    pitchSemitones?: Signal,
    freeze?: Signal,
    mix?: Signal,
    maxMs?: number,
  ): DspStage<2, 2>;
  /**
   * Four-tap stereo delay with morphing tap ratios (`density`), decaying-to-rising tap gain slope (`size`),
   * alternating linear fold-over stereo panning (`stereoSpread`), and freeze hold (`freeze`).
   */
  export function multitapDelay(
    position?: Signal,
    size?: Signal,
    density?: Signal,
    stereoSpread?: Signal,
    freeze?: Signal,
    mix?: Signal,
    maxMs?: number,
  ): DspStage<2, 2>;
}

declare module "gedk/std/dynamics" {
  import type { DspProcessor, DspStage } from "gedk/std/combinators";

  /** Smoothed linear gain stage in decibels (`[-96, 36]` dB). */
  export function gainStage<N extends number = 2>(gainDb?: Signal): DspStage<N, N>;
  /** Feed-forward peak compressor stage. */
  export function compressor<N extends 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 = 2>(
    thresholdDb?: Signal,
    ratio?: Signal,
    attackMs?: Signal,
    releaseMs?: Signal,
    makeupDb?: Signal,
  ): DspStage<N, N>;
  /** Stereo feed-forward compressor publishing `grDb` and `level` telemetry. */
  export function compressorWithGr(
    thresholdDb?: Signal,
    ratio?: Signal,
    attackMs?: Signal,
    releaseMs?: Signal,
    makeupDb?: Signal,
  ): DspProcessor<2, 2, { readonly grDb: Signal; readonly level: Signal }>;
  /** Peak brickwall safety limiter stage. */
  export function limiter<N extends 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 = 2>(
    ceilingDb?: Signal,
    releaseMs?: Signal,
  ): DspStage<N, N>;
  /** Downward noise gate stage. */
  export function gate<N extends 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 = 2>(
    thresholdDb?: Signal,
    attackMs?: Signal,
    releaseMs?: Signal,
    floorDb?: Signal,
  ): DspStage<N, N>;
  /** History-dependent vactrol photocell envelope returning linear gain in `[0, 1]`. */
  export function vactrol(
    control: Signal,
    attackMs?: Signal,
    releaseMs?: Signal,
    memory?: Signal,
  ): Signal;
  /** Low-pass gate stage where one `control` signal drives linear gain and log-swept lowpass cutoff together. */
  export function lowPassGate<N extends number = 2>(
    control: Signal,
    cutoffMaxHz?: Signal,
    res?: Signal,
    hfBleed?: Signal,
  ): DspStage<N, N>;
  /** Three-band peak-riding envelope follower returning `(x) => [low, mid, high, centroid]`. */
  export function bandFollower(
    attackMs?: Signal,
    releaseMs?: Signal,
  ): (x: Signal) => SignalBus<4>;
}

declare module "gedk/std/physical" {
  /** Options for `modalBank`. */
  export interface ModalBankOpts {
    /** Compile-time mode count in `1..=32` (default `24`). */
    readonly modes?: number;
    /** Inharmonicity / structure control in `[0, 1]` (`0.25..0.3` harmonic, `< 0.25` compressed, `> 0.3` stretched; default `0.25`). */
    readonly stiffness?: Signal;
    /** Upper-partial Q retention in `[0, 1]` (default `0.5`). */
    readonly brightness?: Signal;
    /** Mode Q / ring time control in `[0, 0.995]` (higher = longer ring; default `0.7`). */
    readonly damping?: Signal;
    /** Strike / excitation position in `[0, 1]` (`0.5` suppresses even partials; default `0.25`). */
    readonly position?: Signal;
  }

  /** Options for `waveguideString`. */
  export interface WaveguideStringOpts {
    /** Decay time (RT60) in milliseconds (`[10, 60000]`, default `2000`). */
    readonly rt60Ms?: Signal;
    /** High-frequency damping brightness in `[0, 1]` (default `0.5`). */
    readonly brightness?: Signal;
    /** Stiffness / bridge nonlinearity in `[-1, 1]` (`> 0` allpass stiffness, `< 0` curved bridge, `0` ideal string; default `0`). */
    readonly dispersion?: Signal;
    /** Pickup / comb auxiliary tap position in `[0, 1]` (default `0.25`). */
    readonly position?: Signal;
  }

  /** Options for `bowExciter`. */
  export interface BowExciterOpts {
    /** Velocity / amplitude scale in `[0, 1.5]` (default `1`). */
    readonly velocity?: Signal;
    /** Friction noise lowpass brightness in `[0, 1]` (`140 Hz..8960 Hz`, default `0.5`). */
    readonly timbre?: Signal;
    /** Bow excitation level in `[0, 1]` (default `1`). */
    readonly level?: Signal;
    /** Envelope contour shape in `[0, 1]` (`< 0.4` percussive, `0.4..0.6` transition, `>= 0.6` sustained; default `0.7`). */
    readonly shape?: Signal;
  }

  /** Options for `blowExciter`. */
  export interface BlowExciterOpts {
    /** Breath velocity / pressure scale in `[0, 1.5]` (default `1`). */
    readonly velocity?: Signal;
    /** Breath filter cutoff and tube brightness in `[0, 1]` (default `0.5`). */
    readonly timbre?: Signal;
    /** Breath turbulence / filter resonance in `[0, 1]` (default `0.5`). */
    readonly flow?: Signal;
    /** Breath-into-tube gain damping in `[0, 1]` (default `0.5`). */
    readonly damping?: Signal;
    /** Envelope contour shape in `[0, 1]` (default `0.7`). */
    readonly shape?: Signal;
  }

  /** Options for `strikeExciter`. */
  export interface StrikeExciterOpts {
    /** Strike velocity / amplitude scale in `[0, 1.5]` (default `1`). */
    readonly velocity?: Signal;
    /** Mallet cutoff brightness in `[0, 1]` (`200 Hz..~16 kHz` with level compensation; default `0.5`). */
    readonly timbre?: Signal;
    /** Mallet hardness / scrape noise & palm-mute balance in `[0, 1]` (default `0.5`). */
    readonly hardness?: Signal;
  }

  /** Options for `pluckExciter`. */
  export interface PluckExciterOpts {
    /** Lowpass filter cutoff frequency in Hz (`[20, 0.45 * sampleRate]`, default `4000`). */
    readonly cutoffHz?: Signal;
    /** Pluck position in `[0, 1]` controlling burst duration and comb feedback (default `0.25`). */
    readonly position?: Signal;
    /** Pluck velocity / amplitude scale in `[0, 1.5]` (default `1`). */
    readonly velocity?: Signal;
  }

  /** Parallel modal resonator bank returning `[oddModes, evenModes]`. */
  export function modalBank(
    input: Signal,
    freqHz: Signal,
    opts?: ModalBankOpts,
  ): SignalBus<2>;

  /** Externally excited waveguide string resonator returning `[main, aux]` (MIDI 21-108, 44.1-192 kHz). */
  export function waveguideString(
    input: Signal,
    freqHz: Signal,
    opts?: WaveguideStringOpts,
  ): SignalBus<2>;

  /** Bowed friction noise exciter returning `[exciterAudio, bowStrength]`. */
  export function bowExciter(
    gate: Signal,
    trigger: Signal,
    opts?: BowExciterOpts,
  ): SignalBus<2>;

  /** Blown breath + nonlinear reed-tube waveguide exciter returning filtered audio. */
  export function blowExciter(
    gate: Signal,
    trigger: Signal,
    freqHz: Signal,
    opts?: BlowExciterOpts,
  ): Signal;

  /** Percussive mallet/strike exciter returning `[exciterAudio, palmMuteDamp]`. */
  export function strikeExciter(
    trigger: Signal,
    gate: Signal,
    opts?: StrikeExciterOpts,
  ): SignalBus<2>;

  /** Period-proportional Karplus-Strong pluck noise-burst + comb exciter. */
  export function pluckExciter(
    trigger: Signal,
    freqHz: Signal,
    opts?: PluckExciterOpts,
  ): Signal;
}

declare module "gedk/std/instruments" {
  /** Per-voice sample-accurate MIDI control bundle passed to voice builders. */
  export interface VoiceSignals {
    readonly gate: Signal;
    readonly note: Signal;
    readonly freq: Signal;
    readonly velocity: Signal;
    readonly trigger: Signal;
    readonly bend: Signal;
  }

  /** Options for `subtractiveVoice`, `monoSynth`, and `polySynth`. */
  export interface SubtractiveVoiceOpts {
    readonly waveform?: Signal;
    readonly pulseWidth?: Signal;
    readonly subLevel?: Signal;
    readonly cutoff?: Signal;
    readonly resonance?: Signal;
    readonly envAmount?: Signal;
    readonly attackMs?: Signal;
    readonly decayMs?: Signal;
    readonly sustain?: Signal;
    readonly releaseMs?: Signal;
    readonly bendRange?: Signal;
    readonly pitchOctaves?: Signal;
    readonly cutoffOctaves?: Signal;
  }

  /** Options for `fmVoice` and `fmSynth`. */
  export interface FmVoiceOpts {
    readonly ratio?: Signal;
    readonly index?: Signal;
    readonly attackMs?: Signal;
    readonly decayMs?: Signal;
    readonly sustain?: Signal;
    readonly releaseMs?: Signal;
    readonly modDecayMs?: Signal;
    readonly bendRange?: Signal;
    readonly pitchOctaves?: Signal;
  }

  /** Options for `pluckVoice` and `pluckSynth`. */
  export interface PluckVoiceOpts {
    readonly decay?: Signal;
    readonly brightness?: Signal;
    readonly bendRange?: Signal;
    readonly pitchOctaves?: Signal;
  }

  /** Options for `drumSynth`. */
  export interface DrumSynthOpts {
    readonly kickPitch?: Signal;
    readonly kickDecayMs?: Signal;
    readonly snareTone?: Signal;
    readonly snareDecayMs?: Signal;
    readonly hatDecayMs?: Signal;
    readonly drive?: Signal;
  }

  /** Collects monophonic MIDI signals into a `VoiceSignals` record. */
  export function monoVoice(): VoiceSignals;
  /** Evaluates `voices` (`1..=16`) polyphonic voices and scales their sum by `1 / Math.sqrt(voices)`. */
  export function poly(voices: number, voiceFn: (voice: VoiceSignals) => SignalBus<2>): SignalBus<2>;
  /** Single subtractive synthesizer voice. */
  export function subtractiveVoice(voice: VoiceSignals, opts?: SubtractiveVoiceOpts): SignalBus<2>;
  /** Two-operator phase-modulation FM voice. */
  export function fmVoice(voice: VoiceSignals, opts?: FmVoiceOpts): SignalBus<2>;
  /** Karplus-Strong physical-modeling plucked string voice (MIDI 21-108, 44.1-192 kHz). */
  export function pluckVoice(voice: VoiceSignals, opts?: PluckVoiceOpts): SignalBus<2>;
  /** Analog kick drum voice driven by `trigger` and `velocity`. */
  export function kickVoice(
    trigger: Signal,
    velocity?: Signal,
    basePitchHz?: Signal,
    decayMs?: Signal,
  ): SignalBus<2>;
  /** Complete monophonic subtractive synthesizer. */
  export function monoSynth(opts?: SubtractiveVoiceOpts): SignalBus<2>;
  /** Complete polyphonic subtractive synthesizer (`1..=16` voices). */
  export function polySynth(voices?: number, opts?: SubtractiveVoiceOpts): SignalBus<2>;
  /** Complete polyphonic 2-operator FM synthesizer (`1..=16` voices). */
  export function fmSynth(voices?: number, opts?: FmVoiceOpts): SignalBus<2>;
  /** Complete polyphonic Karplus-Strong plucked string synthesizer (`1..=16` voices). */
  export function pluckSynth(voices?: number, opts?: PluckVoiceOpts): SignalBus<2>;
  /** Complete GM-mapped drum synthesizer (kick, snare, hi-hat). */
  export function drumSynth(opts?: DrumSynthOpts): SignalBus<2>;
}

declare module "gedk/std/hooks" {
  import type { DspProcessor, DspStage } from "gedk/std/combinators";

  /** Modulation inputs accepted by `useFilter().withMod(...)`. */
  export interface FilterMod {
    readonly cutoffOctaves?: Signal;
    readonly resonanceMod?: Signal;
  }

  /** Modulation inputs accepted by `useDistortion().withMod(...)`. */
  export interface DistortionMod {
    readonly driveMod?: Signal;
    readonly mixMod?: Signal;
  }

  /** Modulation inputs accepted by synth hook `.withMod(...)`. */
  export interface SynthMod {
    readonly pitchOctaves?: Signal;
    readonly cutoffOctaves?: Signal;
    readonly gainMod?: Signal;
  }

  /** Standard stereo meter and 256-sample oscilloscope telemetry map. */
  export interface StdMeterSignals {
    readonly level: Signal;
    readonly wave: SignalBuffer;
  }

  /** Compressor telemetry map publishing gain reduction (dB), output level, and 256-sample wave. */
  export interface CompMeterSignals {
    readonly grDb: Signal;
    readonly level: Signal;
    readonly wave: SignalBuffer;
  }

  /** Monophonic synthesizer telemetry map (`level`, `env`, `gate`, `freq`, 256-sample `wave`). */
  export interface MonoSynthSignals {
    readonly level: Signal;
    readonly env: Signal;
    readonly gate: Signal;
    readonly freq: Signal;
    readonly wave: SignalBuffer;
  }

  /** Polyphonic instrument telemetry map (`level`, 256-sample `wave`). */
  export interface PolySynthSignals {
    readonly level: Signal;
    readonly wave: SignalBuffer;
  }

  /** Declares a gain parameter and returns `{ gain, stage, process }`. */
  export function useGain(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly gainDb?: number;
  }): {
    readonly gain: Param;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, StdMeterSignals>;
  };

  /** Declares distortion parameters and returns `{ mode, drive, tone, mix, withMod, stage, process }`. */
  export function useDistortion(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly mode?: number;
    readonly drive?: number;
    readonly tone?: number;
    readonly mix?: number;
  }): {
    readonly mode: Param;
    readonly drive: Param;
    readonly tone: Param;
    readonly mix: Param;
    readonly withMod: (mod?: DistortionMod) => DspStage<2, 2>;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, StdMeterSignals>;
  };

  /** Declares ZDF SVF filter parameters and returns `{ mode, cutoff, resonance, withMod, stage, process }`. */
  export function useFilter(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly mode?: number;
    readonly cutoff?: number;
    readonly resonance?: number;
  }): {
    readonly mode: Param;
    readonly cutoff: Param;
    readonly resonance: Param;
    readonly withMod: (mod?: FilterMod) => DspStage<2, 2>;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, StdMeterSignals>;
  };

  /** Declares LFO parameters and returns `{ rate, depth, shape, bipolar, unipolar }`. */
  export function useLfo(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly rate?: number;
    readonly depth?: number;
    readonly shape?: number;
  }): {
    readonly rate: Param;
    readonly depth: Param;
    readonly shape: Param;
    readonly bipolar: () => Signal;
    readonly unipolar: () => Signal;
  };

  /** Declares delay parameters and returns `{ time, feedback, mix, stage, process }`. */
  export function useDelay(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly time?: number;
    readonly feedback?: number;
    readonly mix?: number;
    readonly maxMs?: number;
  }): {
    readonly time: Param;
    readonly feedback: Param;
    readonly mix: Param;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, StdMeterSignals>;
  };

  /** Declares chorus parameters and returns `{ rate, depth, mix, stage, process }`. */
  export function useChorus(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly rate?: number;
    readonly depth?: number;
    readonly mix?: number;
  }): {
    readonly rate: Param;
    readonly depth: Param;
    readonly mix: Param;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, StdMeterSignals>;
  };

  /** Declares Schroeder reverb parameters and returns `{ roomSize, damp, mix, stage, process }`. */
  export function useReverb(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly roomSize?: number;
    readonly damp?: number;
    readonly mix?: number;
  }): {
    readonly roomSize: Param;
    readonly damp: Param;
    readonly mix: Param;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, StdMeterSignals>;
  };

  /** Declares compressor parameters and returns `{ threshold, ratio, attack, release, makeup, stage, process }`. */
  export function useCompressor(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly threshold?: number;
    readonly ratio?: number;
    readonly attack?: number;
    readonly release?: number;
    readonly makeup?: number;
  }): {
    readonly threshold: Param;
    readonly ratio: Param;
    readonly attack: Param;
    readonly release: Param;
    readonly makeup: Param;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, CompMeterSignals>;
  };

  /** Declares ADSR envelope parameters and returns `{ attack, decay, sustain, release, apply }`. */
  export function useEnvelope(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly attack?: number;
    readonly decay?: number;
    readonly sustain?: number;
    readonly release?: number;
  }): {
    readonly attack: Param;
    readonly decay: Param;
    readonly sustain: Param;
    readonly release: Param;
    readonly apply: (gate: Signal, trigger?: Signal) => Signal;
  };

  /** Options for `useLadderFilter`. */
  export interface UseLadderFilterOpts {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly cutoff?: number;
    readonly resonance?: number;
    readonly drive?: number;
    readonly passbandComp?: number;
  }

  /** Return value of `useLadderFilter`. */
  export interface LadderFilterHook {
    readonly cutoff: Param;
    readonly resonance: Param;
    readonly drive: Param;
    readonly passbandComp: Param;
    readonly withMod: (mod?: FilterMod) => DspStage<2, 2>;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, StdMeterSignals>;
  }

  /** Declares 4-pole ladder lowpass filter controls (`cutoff`, `resonance`, `drive`, `passbandComp`) and returns `{ cutoff, resonance, drive, passbandComp, withMod, stage, process }`. */
  export function useLadderFilter(opts?: UseLadderFilterOpts): LadderFilterHook;

  /** Options for `usePlateReverb`. */
  export interface UsePlateReverbOpts {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly decay?: number;
    readonly diffusion?: number;
    readonly damp?: number;
    readonly modDepth?: number;
    readonly mix?: number;
  }

  /** Return value of `usePlateReverb`. */
  export interface PlateReverbHook {
    readonly decay: Param;
    readonly diffusion: Param;
    readonly damp: Param;
    readonly modDepth: Param;
    readonly mix: Param;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, StdMeterSignals>;
  }

  /** Declares Griesinger/Dattorro plate reverb controls (`decay`, `diffusion`, `damp`, `modDepth`, `mix`) and returns `{ decay, diffusion, damp, modDepth, mix, stage, process }`. */
  export function usePlateReverb(opts?: UsePlateReverbOpts): PlateReverbHook;

  /** Options for `useEnsemble`. */
  export interface UseEnsembleOpts {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly depth?: number;
    readonly rateScale?: number;
    readonly mix?: number;
  }

  /** Return value of `useEnsemble`. */
  export interface EnsembleHook {
    readonly depth: Param;
    readonly rateScale: Param;
    readonly mix: Param;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, StdMeterSignals>;
  }

  /** Declares three-phase string ensemble controls (`depth`, `rateScale`, `mix`) and returns `{ depth, rateScale, mix, stage, process }`. */
  export function useEnsemble(opts?: UseEnsembleOpts): EnsembleHook;

  /** Options for `useGranular`. */
  export interface UseGranularOpts {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly position?: number;
    readonly size?: number;
    readonly density?: number;
    readonly pitch?: number;
    readonly texture?: number;
    readonly spread?: number;
    readonly freeze?: number;
    readonly mix?: number;
    readonly numGrains?: number;
    readonly maxMs?: number;
  }

  /** Return value of `useGranular`. */
  export interface GranularHook {
    readonly position: Param;
    readonly size: Param;
    readonly density: Param;
    readonly pitch: Param;
    readonly texture: Param;
    readonly spread: Param;
    readonly freeze: Param;
    readonly mix: Param;
    readonly stage: DspStage<2, 2>;
    readonly process: DspProcessor<2, 2, StdMeterSignals>;
  }

  /** Declares stereo granular processor controls (`position`, `size`, `density`, `pitch`, `texture`, `spread`, `freeze`, `mix`) and returns `{ position, size, density, pitch, texture, spread, freeze, mix, stage, process }`. */
  export function useGranular(opts?: UseGranularOpts): GranularHook;

  /** Options for `useFunctionGenerator`. */
  export interface UseFunctionGeneratorOpts {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly rise?: number;
    readonly fall?: number;
    readonly shape?: number;
    readonly mode?: number;
  }

  /** Return value of `useFunctionGenerator`. */
  export interface FunctionGeneratorHook {
    readonly rise: Param;
    readonly fall: Param;
    readonly shape: Param;
    readonly mode: Param;
    readonly outputs: (trigger?: Signal) => SignalBus<3>;
    readonly signal: (trigger?: Signal) => Signal;
    readonly stage: DspStage<1, 3>;
    readonly process: DspProcessor<1, 3, StdMeterSignals>;
  }

  /** Declares function generator controls (`rise`, `fall`, `shape`, `mode`) and returns `{ rise, fall, shape, mode, outputs, signal, stage, process }`. */
  export function useFunctionGenerator(opts?: UseFunctionGeneratorOpts): FunctionGeneratorHook;

  /** Complete monophonic subtractive synthesizer hook with telemetry (`level`, `env`, `gate`, `freq`, `wave`). */
  export function useMonoSynth(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly waveform?: number;
    readonly cutoff?: number;
    readonly resonance?: number;
    readonly envAmount?: number;
    readonly attack?: number;
    readonly decay?: number;
    readonly sustain?: number;
    readonly release?: number;
    readonly gain?: number;
  }): {
    readonly waveform: Param;
    readonly cutoff: Param;
    readonly resonance: Param;
    readonly envAmount: Param;
    readonly attack: Param;
    readonly decay: Param;
    readonly sustain: Param;
    readonly release: Param;
    readonly gain: Param;
    readonly withMod: (mod?: SynthMod) => DspStage<0, 2>;
    readonly stage: DspStage<0, 2>;
    readonly process: DspProcessor<0, 2, MonoSynthSignals>;
  };

  /** Complete polyphonic subtractive synthesizer hook (default `voices: 4`). */
  export function usePolySynth(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly voices?: number;
    readonly waveform?: number;
    readonly cutoff?: number;
    readonly resonance?: number;
    readonly envAmount?: number;
    readonly attack?: number;
    readonly decay?: number;
    readonly sustain?: number;
    readonly release?: number;
    readonly gain?: number;
  }): {
    readonly waveform: Param;
    readonly cutoff: Param;
    readonly resonance: Param;
    readonly envAmount: Param;
    readonly attack: Param;
    readonly decay: Param;
    readonly sustain: Param;
    readonly release: Param;
    readonly gain: Param;
    readonly withMod: (mod?: SynthMod) => DspStage<0, 2>;
    readonly stage: DspStage<0, 2>;
    readonly process: DspProcessor<0, 2, PolySynthSignals>;
  };

  /** Complete polyphonic 2-operator FM synthesizer hook (default `voices: 4`). */
  export function useFmSynth(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly voices?: number;
    readonly ratio?: number;
    readonly index?: number;
    readonly attack?: number;
    readonly decay?: number;
    readonly sustain?: number;
    readonly release?: number;
    readonly gain?: number;
  }): {
    readonly ratio: Param;
    readonly index: Param;
    readonly attack: Param;
    readonly decay: Param;
    readonly sustain: Param;
    readonly release: Param;
    readonly gain: Param;
    readonly withMod: (mod?: SynthMod) => DspStage<0, 2>;
    readonly stage: DspStage<0, 2>;
    readonly process: DspProcessor<0, 2, PolySynthSignals>;
  };

  /** Complete polyphonic Karplus-Strong plucked string synthesizer hook (default `voices: 4`). */
  export function usePluckSynth(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly voices?: number;
    readonly decay?: number;
    readonly brightness?: number;
    readonly gain?: number;
  }): {
    readonly decay: Param;
    readonly brightness: Param;
    readonly gain: Param;
    readonly stage: DspStage<0, 2>;
    readonly process: DspProcessor<0, 2, PolySynthSignals>;
  };

  /** Complete GM-mapped drum synthesizer hook. */
  export function useDrumSynth(opts?: {
    readonly id?: string;
    readonly name?: string;
    readonly scope?: ScopeHandle;
    readonly kickPitch?: number;
    readonly kickDecay?: number;
    readonly snareTone?: number;
    readonly snareDecay?: number;
    readonly hatDecay?: number;
    readonly drive?: number;
  }): {
    readonly kickPitch: Param;
    readonly kickDecay: Param;
    readonly snareTone: Param;
    readonly snareDecay: Param;
    readonly hatDecay: Param;
    readonly drive: Param;
    readonly stage: DspStage<0, 2>;
    readonly process: DspProcessor<0, 2, PolySynthSignals>;
  };
}

declare module "gedk/std" {
  export * from "gedk/std/math";
  export * from "gedk/std/combinators";
  export * from "gedk/std/osc";
  export * from "gedk/std/synthesis";
  export * from "gedk/std/lfo";
  export * from "gedk/std/envelopes";
  export * from "gedk/std/modulation";
  export * from "gedk/std/filters";
  export * from "gedk/std/distortion";
  export * from "gedk/std/time";
  export * from "gedk/std/texture";
  export * from "gedk/std/dynamics";
  export * from "gedk/std/physical";
  export * from "gedk/std/instruments";
  export * from "gedk/std/hooks";
  type _AudioAsset = AudioAsset;
  type _AudioAssetOptions = AudioAssetOptions;
  type _FftMagnitudeOptions = FftMagnitudeOptions;
  type _FftWindow = FftWindow;
  export type {
    _AudioAsset as AudioAsset,
    _AudioAssetOptions as AudioAssetOptions,
    _FftMagnitudeOptions as FftMagnitudeOptions,
    _FftWindow as FftWindow,
  };
  export function fftMagnitude(signal: Signal, opts: FftMagnitudeOptions): SignalBuffer;
  export function useAudioAsset(path: string, opts?: AudioAssetOptions): AudioAsset;
  export function audioTable(asset: AudioAsset, frame: Signal, channel?: Signal): Signal;

  // ----- Plug-in entry contract (#474) -----

  export interface PluginIdentityProps {
    /** Stable CLAP plug-in ID (frozen on release per ADR-0004). */
    readonly id?: string;
    /** Explicit 32-hex-char VST3 FUID override (defaults to hash of `id`). */
    readonly vst3Fuid?: string;
    /** Vendor slug for default ID derivation and native vendor metadata. */
    readonly vendor?: string;
  }

  export type PortKind = "audio" | "cv" | "gate" | "trigger" | "1v_oct";
  export type SignalPolarity = "bipolar" | "unipolar";

  export interface PortSpec {
    readonly name: string;
    readonly kind?: PortKind;
    readonly polarity?: SignalPolarity;
    readonly normalVoltage?: number;
  }

  export type PortDecl = string | PortSpec;

  export interface AudioBusSpec {
    readonly name: string;
    readonly channels: readonly PortDecl[];
    readonly kind?: PortKind;
    readonly polarity?: SignalPolarity;
    readonly normalVoltage?: number;
    readonly optional?: boolean;
  }

  export interface PluginBuses {
    readonly main: {
      readonly inputs?: readonly string[];
      readonly outputs?: readonly string[];
    };
    readonly auxInputs?: readonly AudioBusSpec[];
    readonly auxOutputs?: readonly AudioBusSpec[];
  }

  interface PluginMetaBase {
    readonly name: string;
    readonly description?: string;
    readonly version?: string;
    readonly author?: string;
    readonly tags?: readonly string[];
    readonly plugin?: PluginIdentityProps;
  }

  type PluginIoProps =
    | {
        readonly inputs?: readonly PortDecl[];
        readonly outputs?: readonly PortDecl[];
        readonly buses?: never;
      }
    | {
        readonly buses: PluginBuses;
        readonly inputs?: never;
        readonly outputs?: never;
      };

  /** Descriptor props accepted by a `createPlugin` root component and passed through at compile time. */
  export type PluginProps = PluginMetaBase & PluginIoProps;

  /** Presentation-only options for `createPlugin(...)`. */
  export interface CreatePluginOptions {
    /** Panel refresh rate in Hz (default 30). Replaces JSFX `options.gfxHz`. */
    readonly refreshHz?: number;
    /** Panel-wide OpenType font feature tags (e.g. `"tnum"` or `["tnum", "zero"]`). */
    readonly fontFeatures?: string | readonly string[];
  }

  export interface PluginEntry {
    readonly __gedkPluginEntry: true;
  }

  /**
   * Declares a plug-in entry point: `export default createPlugin(Root, { name, inputs, outputs })`.
   * Must be the module's default export. `Root` is the user-defined component that calls
   * `useParam` and `useDsp`; `props` are its plug-in metadata.
   */
  export function createPlugin(
    root: () => void,
    props: PluginProps,
    options?: CreatePluginOptions,
  ): PluginEntry;
  /**
   * @deprecated Pass the component and its props separately: `createPlugin(Root, { name: ... })`.
   * The JSX form still compiles, with a `jsx-deprecated` warning.
   */
  export function createPlugin(
    root: JSX.Element,
    options?: CreatePluginOptions,
  ): PluginEntry;

  // ----- Core hooks & parameter scoping (#474, #476) -----

  export interface RangeParamInfo {
    /** Optional stable automation ID segment (`^[a-zA-Z0-9_-]+$`). Derived from `name` when omitted. */
    id?: string;
    name: string;
    unit?: string;
    default?: number;
    min?: number;
    max?: number;
    step?: number;
    hidden?: boolean;
    scale?: "log" | "sqr";
    center?: number;
    exponent?: number;
  }

  export interface ChoiceParamInfo {
    /** Optional stable automation ID segment (`^[a-zA-Z0-9_-]+$`). Derived from `name` when omitted. */
    id?: string;
    name: string;
    unit?: string;
    choices: readonly string[];
    default?: number;
    min?: number;
    max?: number;
    step?: number;
    hidden?: boolean;
  }

  export interface ScopeHandle {
    /** Fully resolved dot-joined prefix (`""` at root with no active scope). */
    readonly id: string;
    useParam(info: RangeParamInfo | ChoiceParamInfo): Param;
    usePersistedState(key: string, initial: number): [number, (next: number | ((prev: number) => number)) => void];
    usePersistedState(key: string, initial: boolean): [boolean, (next: boolean | ((prev: boolean) => boolean)) => void];
    usePersistedState(key: string, initial: string): [string, (next: string | ((prev: string) => string)) => void];
    usePersistedState(key: string, initial: readonly number[]): [readonly number[], (next: readonly number[] | ((prev: readonly number[]) => readonly number[])) => void];
    useScope(childId: string): ScopeHandle;
  }

  export interface NamespaceProps {
    /** Compile-time constant scope segment matching `^[a-zA-Z0-9_-]+$`. */
    id: string;
    children?: JSX.Children;
  }

  export function Namespace(props: NamespaceProps): JSX.Element;
  export function useScope(id?: string, parent?: ScopeHandle): ScopeHandle;
  export function useParam(info: RangeParamInfo | ChoiceParamInfo): Param;

  export function useState(initial: number): [number, (next: number | ((prev: number) => number)) => void];
  export function useState(initial: boolean): [boolean, (next: boolean | ((prev: boolean) => boolean)) => void];
  export function useState(initial: string): [string, (next: string | ((prev: string) => string)) => void];

  export function useRef(initial: number): { current: number };
  export function useRef(initial: boolean): { current: boolean };

  export function useMemo<T extends number | boolean | string>(
    factory: () => T,
    deps?: readonly (number | boolean | string)[],
  ): T;

  export function usePersistedState(key: string, initial: number): [number, (next: number | ((prev: number) => number)) => void];
  export function usePersistedState(key: string, initial: boolean): [boolean, (next: boolean | ((prev: boolean) => boolean)) => void];
  export function usePersistedState(key: string, initial: string): [string, (next: string | ((prev: string) => string)) => void];
  export function usePersistedState(key: string, initial: readonly number[]): [readonly number[], (next: readonly number[] | ((prev: readonly number[]) => readonly number[])) => void];

  // ----- Hook-based DSP, telemetry & host context (#475) -----

  /** Compile-time typed handle to a signal published by `useDsp(...)`. */
  export interface SignalRef<T extends Signal | SignalBuffer = Signal> {
    readonly __gedkSignalRef: T;
  }

  type SignalRefMap<S> = {
    readonly [K in keyof S]: [S[K]] extends [SignalBuffer]
      ? SignalRef<SignalBuffer>
      : [S[K]] extends [Signal]
        ? SignalRef<Signal>
        : never;
  };

  /** Binds a single pure functional DSP processor to this plug-in and returns typed `SignalRef` handles. */
  export function useDsp<N extends number, const R>(
    process: (input: SignalBus<N>) => R,
    ...check: [ValidDspReturn<R>] extends [never] ? [invalidReturn: never] : []
  ): SignalRefMap<DspSignalsOf<R>>;
  export function useDsp<N extends number, P, B, const R>(
    process: (input: SignalBus<N>, params: P) => R,
    params: B & ExactParamBindings<P, B>,
    ...check: [ValidDspReturn<R>] extends [never] ? [invalidReturn: never] : []
  ): SignalRefMap<DspSignalsOf<R>>;

  /** Subscribes a UI component to a `SignalRef` published by `useDsp(...)`. */
  export function useSignal(ref: SignalRef<Signal>, options?: SubscribeMeterOptions): number;
  export function useSignal(ref: SignalRef<SignalBuffer>, options?: SubscribeBufferOptions): SubscribedBuffer;

  /** Read-only audio & transport context available inside functional DSP (and MIDI) processors. */
  type _HostContext = HostContext;
  export type { _HostContext as HostContext };

  export const host: HostContext;

  /** Declarative DSP-to-host reporting metadata returned under `return { output, signals?, report? }`. */
  type _HostReport = HostReport;
  export type { _HostReport as HostReport };

  // ----- Length-aware, allocation-free MIDI-to-MIDI processing (#479 / Spike #498) -----

  interface MidiEventBase {
    /** UMP group index `0..15` (MIDI 2.0; defaults to `0` on MIDI 1.0 targets). */
    readonly group?: number;
  }

  interface MidiChannelBase extends MidiEventBase {
    /** 0-based MIDI channel `0..15`. */
    readonly channel: number;
  }

  interface MidiNoteBase extends MidiChannelBase {
    /** MIDI note number `0..127`. */
    readonly note: number;
    /** Optional CLAP/VST3/MIDI-2.0 voice/note identifier (`>= 0` when assigned). */
    readonly noteId?: number;
  }

  export interface MidiNoteOnEvent extends MidiNoteBase {
    readonly kind: "noteOn";
    /** Normalized velocity in `[0, 1]` (MIDI 1.0 7-bit or MIDI 2.0 16-bit). */
    readonly velocity: number;
    /** Optional MIDI 2.0 attribute type `0..255` (e.g. `3` = Pitch 7.9; ignored on MIDI 1.0). */
    readonly attributeType?: number;
    /** Optional MIDI 2.0 16-bit attribute data `0..65535` (ignored on MIDI 1.0). */
    readonly attributeData?: number;
  }

  export interface MidiNoteOffEvent extends MidiNoteBase {
    readonly kind: "noteOff";
    /** Release velocity in `[0, 1]`. */
    readonly velocity: number;
    readonly attributeType?: number;
    readonly attributeData?: number;
  }

  export interface MidiCcEvent extends MidiChannelBase {
    readonly kind: "cc";
    /** Controller index `0..127`. */
    readonly controller: number;
    /** Normalized value in `[0, 1]` (MIDI 1.0 7-bit or MIDI 2.0 32-bit). */
    readonly value: number;
  }

  export interface MidiPitchBendEvent extends MidiChannelBase {
    readonly kind: "pitchBend";
    /** Bipolar pitch bend in `[-1, 1]` (`0` = exact center; MIDI 1.0 14-bit or MIDI 2.0 32-bit). */
    readonly value: number;
  }

  export interface MidiAftertouchEvent extends MidiChannelBase {
    readonly kind: "aftertouch";
    /** Channel pressure in `[0, 1]` (MIDI 1.0 7-bit or MIDI 2.0 32-bit). */
    readonly pressure: number;
  }

  export interface MidiPolyAftertouchEvent extends MidiNoteBase {
    readonly kind: "polyAftertouch";
    /** Per-note pressure in `[0, 1]` (MIDI 1.0 7-bit, MIDI 2.0 32-bit, or CLAP/VST3). */
    readonly pressure: number;
  }

  export interface MidiProgramChangeEvent extends MidiChannelBase {
    readonly kind: "programChange";
    /** Program number `0..127`. */
    readonly program: number;
    /** Optional MIDI 2.0 bank select MSB `0..127` (when bank-valid option flag is set). */
    readonly bankMsb?: number;
    /** Optional MIDI 2.0 bank select LSB `0..127`. */
    readonly bankLsb?: number;
  }

  /** MIDI 2.0 Per-Note Pitch Bend / CLAP & VST3 PolyTuning. */
  export interface MidiPerNotePitchBendEvent extends MidiNoteBase {
    readonly kind: "perNotePitchBend";
    /** Pitch offset in semitones (`[-128, 128]`; maps to MIDI 2.0 Pitch 7.25 / CLAP & VST3 tuning). */
    readonly semitones: number;
  }

  /**
   * MIDI 2.0 Registered (`registered: true`) or Assignable (`registered: false`)
   * Per-Note Controller (`index: 0..255`, 32-bit normalized `value: [0, 1]`).
   * Standard RPNC indices (M2-104-UM) bridge seamlessly with CLAP/VST3 note expressions:
   * `1` Modulation/Vibrato, `7` Volume, `10` Pan, `11` Expression, `74` Brightness/Timbre.
   */
  export interface MidiPerNoteCcEvent extends MidiNoteBase {
    readonly kind: "perNoteCc";
    readonly index: number;
    readonly registered: boolean;
    readonly value: number;
  }

  /** MIDI 2.0 Per-Note Management (`detach`/`reset`). Strictly MIDI 2.0 (never bridged to CLAP Note Choke). */
  export interface MidiPerNoteManagementEvent extends MidiNoteBase {
    readonly kind: "perNoteManagement";
    readonly detach: boolean;
    readonly reset: boolean;
  }

  /**
   * CLAP Note Choke (silences matching voice(s) immediately).
   * Omitted `channel`, `note`, or `noteId` encodes CLAP's `-1` wildcard target.
   */
  export interface MidiNoteChokeEvent extends MidiEventBase {
    readonly kind: "noteChoke";
    /** Optional 0-based channel `0..15`; omit for CLAP wildcard `-1`. */
    readonly channel?: number;
    /** Optional MIDI note `0..127`; omit for CLAP wildcard `-1`. */
    readonly note?: number;
    /** Optional CLAP `note_id` (`>= 0`); omit for CLAP wildcard `-1`. */
    readonly noteId?: number;
  }

  /** Opaque bounded passthrough event (SysEx `<= 512` bytes, unrecognized short MIDI, or raw UMP). */
  export interface MidiOtherEvent extends MidiEventBase {
    readonly kind: "other";
    readonly format: "sysex" | "midi1" | "ump";
    readonly length: number;
    readonly __gedkOpaqueMidi: true;
  }

  export type MidiEvent =
    | MidiNoteOnEvent
    | MidiNoteOffEvent
    | MidiCcEvent
    | MidiPitchBendEvent
    | MidiAftertouchEvent
    | MidiPolyAftertouchEvent
    | MidiProgramChangeEvent
    | MidiPerNotePitchBendEvent
    | MidiPerNoteCcEvent
    | MidiPerNoteManagementEvent
    | MidiNoteChokeEvent
    | MidiOtherEvent;

  /** Up to `MAX_MIDI_FANOUT = 8` output events emitted in order at the input's `sample_offset`. */
  export type MidiTransformResult = MidiEvent | null | readonly MidiEvent[];

  /**
   * Binds at most one pure, stateless, allocation-free MIDI-to-MIDI processor per plug-in.
   * Runs before `useDsp` each block and feeds both host MIDI output and `useDsp` MIDI signals.
   */
  export function useMidi(
    process: (event: MidiEvent) => MidiTransformResult,
  ): void;
  export function useMidi<P, B>(
    process: (event: MidiEvent, params: P) => MidiTransformResult,
    params: B & ExactMidiParamBindings<P, B>,
  ): void;

  /** Overloaded host-provided panel state hook (replaces `host_state_number` / `host_state_string`). */
  export function useHostState(key: string, defaultValue: number): number;
  export function useHostState(key: string, defaultValue: string): string;

  // Functional DSP primitives re-exported from `gedk/std`
  export function bus<const T extends readonly Signal[]>(...channels: T): SignalBus<T["length"]>;
  export function z1(x: Signal): Signal;
  export function delay(x: Signal, samples: Signal, maxSamples?: number): Signal;
  export function feedback(step: (prev: Signal) => Signal): Signal;
  export function feedback<N extends number>(step: (prev: SignalBus<N>) => SignalBus<N>): SignalBus<N>;
  export function rdtable(size: number, init: (index: number) => Signal, index: Signal): Signal;
  export function select(cond: Signal | boolean, whenTrue: Signal, whenFalse: Signal): Signal;
  export function select<N extends number>(cond: Signal | boolean, whenTrue: SignalBus<N>, whenFalse: SignalBus<N>): SignalBus<N>;
  export function ringBuffer(signal: Signal, length: number): SignalBuffer;
  export function indexedBuffer(length: number, index: Signal, value: Signal): SignalBuffer;
}

declare module "gedk/jsfx" {
  /** Props for `<JSFXPanel>` (unstyled REAPER JSFX root wrapper, `--target jsfx` only). */
  export interface JSFXPanelProps {
    children?: JSX.Children;
  }

  /** Props for `<JSFXSlider>` (exposes a range `useParam` as a visible REAPER JSFX slider). */
  export interface JSFXSliderProps {
    param: Param;
  }

  /** Props for `<JSFXSelect>` (exposes a choice `useParam` as a visible REAPER JSFX dropdown). */
  export interface JSFXSelectProps {
    param: Param;
  }

  /** Props for `<JSFXMeter>` (enables REAPER's built-in VU meter inside `<JSFXPanel>`). */
  export interface JSFXMeterProps {}

  /**
   * Root wrapper for an unstyled REAPER JSFX UI (`--target jsfx` only).
   * Emits no `@gfx` section. Any `useParam` not rendered via `<JSFXSlider>` or
   * `<JSFXSelect>` emits with the JSFX hidden `-` prefix.
   */
  export function JSFXPanel(props: JSFXPanelProps): JSX.Element;

  /** Renders a range `useParam` as a visible REAPER JSFX slider. */
  export function JSFXSlider(props: JSFXSliderProps): JSX.Element;

  /** Renders a choice `useParam` as a visible REAPER JSFX dropdown. */
  export function JSFXSelect(props: JSFXSelectProps): JSX.Element;

  /** Enables REAPER's built-in VU meter inside a `<JSFXPanel>` plug-in. */
  export function JSFXMeter(props: JSFXMeterProps): JSX.Element;
}

/** Core intrinsics (`createPlugin`, `bus`, `z1`, `delay`, `feedback`, `select`, buffers) and plug-in types. */
declare module "gedk/core" {
  export * from "gedk/std";
}

/** Hooks (`useParam`, `useDsp`, `useMidi`, `useState`, `useAudioAsset`, and the rest). */
declare module "gedk/hooks" {
  export * from "gedk/std";
}
