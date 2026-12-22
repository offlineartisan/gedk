//! The checked program that lowering produces and codegen consumes. Names are
//! resolved, types are checked and constants are folded. EEL2 naming and
//! control-flow lowering happen later, in codegen.

/// A source location: module index, 1-based line, and 1-based column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loc {
    pub module: usize,
    pub line: u32,
    pub column: u32,
}

impl Default for Loc {
    fn default() -> Self {
        Self {
            module: 0,
            line: 1,
            column: 1,
        }
    }
}

#[derive(Debug, Default)]
pub struct Program {
    pub module_ids: Vec<String>,
    pub meta: Meta,
    pub sliders: Vec<Slider>,
    pub buffers: Vec<Buffer>,
    pub globals: Vec<Global>,
    /// Module-level initializers, in dependency order.
    pub global_inits: Vec<Stmt>,
    pub functions: Vec<Function>,
    pub sections: Vec<(Section, FuncId)>,
    pub options: Options,
    /// Functional meter probes allocated via `useSignal(...)`, in subscription order.
    pub meter_decls: Vec<MeterDecl>,
    /// Functional display buffers allocated via `useSignal(...)`, in subscription order.
    pub display_buffer_decls: Vec<DisplayBufferDecl>,
    /// Compile-time validated audio assets declared via `useAudioAsset(...)`.
    pub audio_assets: Vec<AudioAssetDef>,
    /// Functional DSP Signal Graph IR when the entry module uses `useDsp(...)`.
    pub functional: Option<crate::functional::FunctionalProgram>,
    /// Functional MIDI-to-MIDI processor IR when the entry module calls `useMidi(...)`.
    pub functional_midi: Option<crate::functional::midi::FunctionalMidiProgram>,
    /// Compiler-private scratch buffer for batched `DrawContext` / `<Scope>` polylines and polygons in JSFX.
    pub dc_path_buffer: Option<BufferId>,
    /// Maximum number of `(x, y)` path points reserved in `dc_path_buffer`.
    pub dc_path_cap: usize,
    /// Compiler-private JSFX image slots for `DrawContext`/`<Scope>`: `[clip0, clip1, clip2, clip3, union]`.
    pub dc_image_slots: Option<[u8; 5]>,
    /// True when the entry module declared `export default createPlugin(...)`.
    pub is_create_plugin: bool,
    /// Panel-owned versioned persisted UI state declared via `usePersistedState(...)` (#481).
    pub persisted_states: Vec<PersistedStateDecl>,
    /// Present when the entry plug-in uses `<JSFXPanel>` from `"gedk/jsfx"` (#499, `--target jsfx` only).
    pub jsfx_panel: Option<JsfxPanelMeta>,
}

/// Typed storage and compile-time default for one `usePersistedState` declaration.
#[derive(Debug, Clone, PartialEq)]
pub enum PersistedStateKind {
    Number {
        default: f64,
        global_id: GlobalId,
    },
    Boolean {
        default: bool,
        global_id: GlobalId,
    },
    String {
        default: String,
        global_id: GlobalId,
    },
    NumberArray {
        defaults: Vec<f64>,
        buffer_id: BufferId,
    },
}

/// Maximum byte length of a resolved dot-joined `usePersistedState` key across compiler and JSFX wire format.
pub use gedk_fx_spec::limits::MAX_PERSISTED_STATE_KEY_BYTES;

/// One panel-owned versioned persisted UI state declaration (`usePersistedState`).
#[derive(Debug, Clone)]
pub struct PersistedStateDecl {
    /// Fully resolved dot-joined key (e.g. `"preset_name"` or `"left.expanded"`).
    pub key: String,
    pub kind: PersistedStateKind,
    pub loc: Loc,
}

/// Metadata for a strictly `--target jsfx`-only `<JSFXPanel>` plug-in (#499).
#[derive(Debug, Clone, Default)]
pub struct JsfxPanelMeta {
    /// 1-based slider numbers rendered visibly via `<JSFXSlider>` / `<JSFXSelect>`.
    pub visible_sliders: Vec<usize>,
    /// True when `<JSFXMeter />` was declared inside `<JSFXPanel>`.
    pub show_meter: bool,
    /// Declaration location of `<JSFXPanel>`.
    pub loc: Loc,
}

/// A compile-time validated, decoded audio asset declared via `useAudioAsset(...)`.
#[derive(Debug, Clone)]
pub struct AudioAssetDef {
    /// Resolved module-relative asset id (e.g. `"assets/ir.wav"` or `"@repo/shared/ir.wav"`).
    pub asset_id: String,
    /// Number of decoded frames per channel (after optional `truncate`).
    pub frames: usize,
    /// Number of channels (`>= 1`).
    pub channels: usize,
    /// Source sample rate in Hz.
    pub sample_rate: u32,
    /// Channel-interleaved `f32` samples (`frames * channels` elements).
    pub samples: Vec<f32>,
    /// Declaration location.
    pub loc: Loc,
}

/// A panel meter probe allocated by subscribing to a scalar DSP signal.
#[derive(Debug, Clone)]
pub struct MeterDecl {
    pub var_name: String,
    pub name: String,
    pub min: f64,
    pub max: f64,
    pub global_id: GlobalId,
    pub loc: Loc,
}

/// A panel display buffer allocated by subscribing to a buffered DSP signal.
#[derive(Debug, Clone)]
pub struct DisplayBufferDecl {
    pub name: String,
    pub buffer_id: BufferId,
    pub length: u64,
    pub loc: Loc,
}

/// The settings of the header's `options:` line.
#[derive(Debug, Default, Clone)]
pub struct Options {
    /// The buffer memory in slots, or the JSFX default when unset.
    pub maxmem: Option<u64>,
    pub no_meter: bool,
    pub gfx_hz: Option<u32>,
    pub want_all_keyboard: bool,
    /// Runs `@gfx` even when the window is not open.
    pub gfx_idle: bool,
}

/// Native plug-in identity overrides declared under `defineEffect({ plugin: { ... } })`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PluginMeta {
    pub id: Option<String>,
    pub vst3_fuid: Option<String>,
    pub au_manufacturer: Option<String>,
    pub au_subtype: Option<String>,
    pub lv2_uri: Option<String>,
    pub vendor: Option<String>,
}

/// One audio bus declared under `defineEffect({ buses: { ... } })`.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioBusSpec {
    pub name: String,
    pub channels: Vec<String>,
    pub is_main: bool,
    pub optional: bool,
    pub kind: gedk_fx_spec::PortKind,
    pub polarity: gedk_fx_spec::SignalPolarity,
    pub normal_voltage: f64,
    pub ports: Vec<gedk_fx_spec::PortMeta>,
}

/// Multi-bus input and output layout declared under `defineEffect({ buses: { ... } })`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct AudioBuses {
    pub inputs: Option<Vec<AudioBusSpec>>,
    pub outputs: Option<Vec<AudioBusSpec>>,
}

pub use gedk_fx_spec::PanelSizes;

/// One validated OpenType font feature tag and parameter value (for example, `ss04 = 1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFeature {
    pub tag: String,
    pub value: u32,
}

/// Returns true when `tag` is a valid 4-byte OpenType tag per the OpenType Tag spec:
/// four printable ASCII bytes (`0x20..=0x7E`), at least one non-space byte (`bytes[0] != 0x20`),
/// and trailing spaces only (no leading or interior spaces).
pub fn is_valid_font_feature_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    if bytes.len() != 4 || bytes[0] < 0x21 || bytes[0] > 0x7E {
        return false;
    }
    let mut saw_space = false;
    for &b in &bytes[1..] {
        if !(0x20..=0x7E).contains(&b) {
            return false;
        }
        if b == b' ' {
            saw_space = true;
        } else if saw_space {
            return false;
        }
    }
    true
}

fn parse_feature_value(tag: &str, raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    match trimmed {
        "on" | "true" => Ok(1),
        "off" | "false" => Ok(0),
        _ => trimmed.parse::<u32>().map_err(|_| {
            format!(
                "invalid value `{trimmed}` for OpenType font feature `{tag}`: expected a non-negative integer, `on`, or `off`"
            )
        }),
    }
}

fn split_feature_entries(spec: &str) -> Result<Vec<&str>, String> {
    let mut entries = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (i, &b) in spec.as_bytes().iter().enumerate() {
        match quote {
            Some(_) if escaped => escaped = false,
            Some(_) if b == b'\\' => escaped = true,
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'\'' || b == b'"' => quote = Some(b),
            None if b == b',' => {
                entries.push(&spec[start..i]);
                start = i + 1;
            }
            None => {}
        }
    }
    if quote.is_some() {
        return Err(format!(
            "invalid OpenType font feature tag `{}`: unterminated quote",
            spec[start..].trim()
        ));
    }
    entries.push(&spec[start..]);
    Ok(entries)
}

fn parse_quoted_feature_tag(trimmed: &str, quote: char) -> Result<(String, &str), String> {
    let mut tag = String::with_capacity(4);
    let mut escaped = false;
    for (i, ch) in trimmed[1..].char_indices() {
        if escaped {
            if matches!(ch, '\\' | '\'' | '"') {
                tag.push(ch);
                escaped = false;
            } else {
                return Err(format!(
                    "invalid OpenType font feature tag `{trimmed}`: unsupported escape `\\{ch}`"
                ));
            }
        } else if ch == '\\' {
            escaped = true;
        } else if ch == quote {
            return Ok((tag, &trimmed[2 + i..]));
        } else {
            tag.push(ch);
        }
    }
    Err(format!(
        "invalid OpenType font feature tag `{trimmed}`: unterminated quote"
    ))
}

fn parse_one_font_feature(entry: &str) -> Result<FontFeature, String> {
    if entry.len() == 4
        && entry.ends_with(' ')
        && !entry.starts_with(['+', '-', '\'', '"'])
        && is_valid_font_feature_tag(entry)
    {
        return Ok(FontFeature {
            tag: entry.to_string(),
            value: 1,
        });
    }
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return Err("empty OpenType font feature entry".to_string());
    }
    if let Some(q) = trimmed.chars().next().filter(|&c| c == '\'' || c == '"') {
        let (tag, after_quote) = parse_quoted_feature_tag(trimmed, q)?;
        if !is_valid_font_feature_tag(&tag) {
            return Err(format!(
                "invalid OpenType font feature tag `{tag}`: must be 4 printable ASCII characters (e.g. `ss04`, `zero`, `tnum`)"
            ));
        }
        let rest = after_quote.trim();
        let value = if rest.is_empty() {
            1
        } else if let Some(after_eq) = rest.strip_prefix('=') {
            parse_feature_value(&tag, after_eq)?
        } else {
            parse_feature_value(&tag, rest)?
        };
        return Ok(FontFeature { tag, value });
    }
    if let Some((raw_tag, raw_val)) = trimmed.split_once('=') {
        let tag = raw_tag.trim();
        if !is_valid_font_feature_tag(tag) {
            return Err(format!(
                "invalid OpenType font feature tag `{tag}`: must be 4 printable ASCII characters (e.g. `ss04`, `zero`, `tnum`)"
            ));
        }
        let value = parse_feature_value(tag, raw_val)?;
        return Ok(FontFeature {
            tag: tag.to_string(),
            value,
        });
    }
    let mut parts = trimmed.split_whitespace();
    let first = parts.next().expect("non-empty trimmed entry");
    if let Some(second) = parts.next() {
        if parts.next().is_some() {
            return Err(format!(
                "invalid OpenType font feature `{trimmed}`: must be a 4-character ASCII tag with optional value"
            ));
        }
        if !is_valid_font_feature_tag(first) {
            return Err(format!(
                "invalid OpenType font feature tag `{first}`: must be 4 printable ASCII characters (e.g. `ss04`, `zero`, `tnum`)"
            ));
        }
        let value = parse_feature_value(first, second)?;
        return Ok(FontFeature {
            tag: first.to_string(),
            value,
        });
    }
    let (tag, value) = if let Some(rest) = first.strip_prefix('+') {
        (rest, 1)
    } else if let Some(rest) = first.strip_prefix('-') {
        (rest, 0)
    } else {
        (first, 1)
    };
    if !is_valid_font_feature_tag(tag) {
        return Err(format!(
            "invalid OpenType font feature tag `{tag}`: must be 4 printable ASCII characters (e.g. `ss04`, `zero`, `tnum`)"
        ));
    }
    Ok(FontFeature {
        tag: tag.to_string(),
        value,
    })
}

/// Parses a comma-separated OpenType font feature specification (for example `"ss04"`,
/// `"ss04, tnum"`, `"ss04=1, liga=0"`, `"+ss04, -liga"`, `"'abc ' 1"`, or `""`).
pub fn parse_font_features(spec: &str) -> Result<Vec<FontFeature>, String> {
    if spec.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut out: Vec<FontFeature> = Vec::new();
    for part in split_feature_entries(spec)? {
        let feat = parse_one_font_feature(part)?;
        if let Some(existing) = out.iter_mut().find(|f| f.tag == feat.tag) {
            existing.value = feat.value;
        } else {
            out.push(feat);
        }
    }
    Ok(out)
}

#[derive(Debug, Default)]
pub struct Meta {
    /// Explicit effect name for native targets. Falls back to `description`.
    pub name: Option<String>,
    pub description: Option<String>,
    /// More `desc:` lines, after the one that names the effect.
    pub more_descriptions: Vec<String>,
    pub tags: Vec<String>,
    pub inputs: Option<Vec<String>>,
    pub outputs: Option<Vec<String>>,
    /// Typed Eurorack/modular metadata for flat `inputs` when declared.
    pub input_ports: Option<Vec<gedk_fx_spec::PortMeta>>,
    /// Typed Eurorack/modular metadata for flat `outputs` when declared.
    pub output_ports: Option<Vec<gedk_fx_spec::PortMeta>>,
    /// Explicit multi-bus layout (main plus auxiliary/sidechain buses).
    pub buses: Option<AudioBuses>,
    /// The size of the graphics window, in pixels. A 0 leaves that side to the host.
    pub gfx: Option<(u32, u32)>,
    /// The sizes of a panel whose root is a `<PluginGrid>` with no pinned size. The panel
    /// draws at any box, and `gfx` is then `None`.
    pub panel_sizes: Option<PanelSizes>,
    /// The panel opted in to HiDPI drawing (`true` for `createPlugin` plug-ins).
    /// `@init` then sets `gfx_ext_retina` to 1, and the drawing multiplies its fixed pixel values by it.
    pub retina: bool,
    /// Lines of a notice, such as a license, that the JSFX file carries as
    /// comments after its code.
    pub notice: Vec<String>,
    /// ReaPack header lines, as key and value lines, in declaration order.
    /// A list always takes the block form, with one indented line per entry.
    pub reapack: Vec<(String, Vec<String>, bool)>,
    /// Native plug-in identity overrides from `defineEffect({ plugin: { ... } })`.
    pub plugin: PluginMeta,
    /// Panel-default OpenType font features from `defineEffect({ fontFeatures })`.
    pub font_features: Vec<FontFeature>,
    /// True when the entry module uses declarative `createPlugin(...)`.
    pub is_create_plugin: bool,
}

pub use gedk_fx_spec::limits::{
    VST3_RESERVED_PARAM_ID_END, VST3_RESERVED_PARAM_ID_START, derive_param_id_slug, hash_param_id,
    is_reserved_vst3_wire_id, is_valid_scope_segment, param_group_from_id,
};

#[derive(Debug, Clone)]
pub struct Slider {
    /// The JSFX slider number, from 1.
    pub number: usize,
    /// Stable host-facing dot-separated parameter identifier (e.g. `"cutoff"`, `"left.eq.cutoff"`).
    pub id: String,
    /// Unscoped leaf parameter identifier segment (e.g. `"cutoff"`).
    pub id_leaf: String,
    /// True when `id` was explicitly specified in options rather than derived from `name` or legacy `s<N>`.
    pub id_explicit: bool,
    /// Byte span `(start, end)` of the parsed options object literal in `useParam({ ... })`.
    pub options_span: Option<(u32, u32)>,
    /// DAW parameter group path (`/`-joined parent scope segments, e.g. `"left/eq"`).
    pub group: String,
    /// True when declared via declarative `useParam(...)` rather than legacy `defineSlider(...)`.
    pub from_use_param: bool,
    pub name: String,
    /// Explicit display unit such as `"dB"`, `"Hz"`, `"ms"`, or `"%"`.
    pub unit: Option<String>,
    pub default: f64,
    pub min: f64,
    pub max: f64,
    /// Normalized lower bound across all config variants (or the active specialized variant).
    pub min_across_configs: f64,
    /// Normalized upper bound across all config variants (or the active specialized variant).
    pub max_across_configs: f64,
    pub step: f64,
    pub choices: Vec<String>,
    /// A hidden slider has no visible control until a script shows it.
    pub hidden: bool,
    pub curve: Curve,
    /// Set for a file slider, which lists the files of a folder.
    pub file: Option<FileSlider>,
    /// Declaration location of `useParam`.
    pub loc: Loc,
}

/// How a slider maps its position to its value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Curve {
    Linear,
    /// A log curve, with the optional center value.
    Log(Option<f64>),
    /// A square-law curve, with the optional exponent.
    Sqr(Option<f64>),
}

/// A file slider. The folder is relative to the data root, and the default
/// is the index of the file that starts selected.
#[derive(Debug, Clone)]
pub struct FileSlider {
    pub folder: String,
    pub default: u32,
}

#[derive(Debug, Clone)]
pub struct Buffer {
    pub name: String,
    pub offset: u64,
    pub length: u64,
    /// Declaration location of this internal buffer.
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub struct Global {
    /// The TypeScript name, used as the preferred EEL2 name.
    pub name: String,
    /// True for a string. Its EEL2 name starts with `#`, and its value is a
    /// string handle.
    pub string: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Section {
    Init,
    Slider,
    Block,
    Sample,
    Serialize,
    Gfx,
}

impl Section {
    pub fn from_export_name(name: &str) -> Option<Section> {
        Some(match name {
            "init" => Section::Init,
            "slider" => Section::Slider,
            "block" => Section::Block,
            "sample" => Section::Sample,
            "serialize" => Section::Serialize,
            "gfx" => Section::Gfx,
            _ => return None,
        })
    }

    pub fn header(self) -> &'static str {
        match self {
            Section::Init => "@init",
            Section::Slider => "@slider",
            Section::Block => "@block",
            Section::Sample => "@sample",
            Section::Serialize => "@serialize",
            Section::Gfx => "@gfx",
        }
    }
}

pub type FuncId = usize;
pub type GlobalId = usize;
pub type LocalId = usize;
pub type BufferId = usize;

#[derive(Debug, Clone)]
pub struct Function {
    pub name: String,
    pub loc: Loc,
    pub params: Vec<LocalId>,
    /// Names of the parameters and locals, indexed by `LocalId`.
    pub locals: Vec<String>,
    pub body: Vec<Stmt>,
    pub returns_value: bool,
    /// User functions this function calls.
    pub calls: Vec<FuncId>,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Expr(Expr, Loc),
    If {
        cond: Expr,
        then: Vec<Stmt>,
        otherwise: Vec<Stmt>,
        loc: Loc,
    },
    /// A `while` or `for` loop. `update` runs after each iteration, also after
    /// `continue`.
    Loop {
        cond: Option<Expr>,
        body: Vec<Stmt>,
        update: Vec<Stmt>,
        loc: Loc,
    },
    Break(Loc),
    Continue(Loc),
    Return(Option<Expr>, Loc),
    /// Callback-scoped rectangular clip inside a `DrawContext` canvas (max static nesting depth 4: `depth` in `0..=3`).
    DrawClip {
        x: Expr,
        y: Expr,
        w: Expr,
        h: Expr,
        depth: u8,
        body: Vec<Stmt>,
        loc: Loc,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Var {
    Global(GlobalId),
    Local(LocalId),
    Builtin(&'static str),
}

#[derive(Debug, Clone)]
pub enum Place {
    Var(Var),
    Slider(usize),
    Index {
        buffer: BufferId,
        index: Box<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    /// TypeScript `%`: the remainder takes the sign of the dividend.
    Rem,
    Pow,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    /// Logical not of a boolean.
    Not,
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicOp {
    And,
    Or,
}

#[derive(Debug, Clone)]
pub enum Callee {
    User(FuncId),
    /// An EEL2 built-in function, by its EEL2 name.
    Builtin(&'static str),
    /// A helper that codegen emits once, such as `fmod` for `%`.
    Helper(Helper),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Helper {
    /// Rounds toward zero, like `Math.trunc`. Declared first because `Rem`
    /// calls it, and EEL2 needs a function defined before its callers.
    Trunc,
    /// Remainder with the sign of the dividend, like TypeScript `%`.
    Rem,
    /// Bounds-checked read of a subscribed display buffer.
    BoundedRead,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Num(f64),
    /// Read-only bounds-checked read from a subscribed display buffer (`0.0` out of bounds or non-finite).
    BoundedBufferRead {
        buffer: BufferId,
        length: u64,
        index: Box<Expr>,
    },
    /// A string literal. Its value is a string handle.
    Str(String),
    /// A number used as a condition: true when it is not exactly 0.
    Truthy(Box<Expr>),
    Read(Place),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `&&` or `||` on two booleans.
    Logic(LogicOp, Box<Expr>, Box<Expr>),
    /// `&&` or `||` where an operand is a number, so the result is one of the
    /// operand values, as in TypeScript.
    LogicValue(LogicOp, Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    Call(Callee, Vec<Expr>),
    /// Plain or compound assignment. `op` is `None` for `=`.
    Assign(Place, Option<BinOp>, Box<Expr>),
    /// `++` or `--`. `delta` is 1 or -1.
    Update {
        place: Place,
        delta: f64,
        prefix: bool,
    },
    Seq(Vec<Expr>),
}
