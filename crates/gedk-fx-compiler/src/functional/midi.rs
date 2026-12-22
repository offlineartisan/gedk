//! Pure, stateless, allocation-free MIDI-to-MIDI processor (`useMidi`) IR and frontend lowerer
//! (#479 / Spike #498).

use std::collections::HashMap;

use oxc_ast::ast::*;
use oxc_span::{GetSpan, Span};

use crate::ir::{Loc, Program};
use crate::modules::ParsedModule;
use crate::{Diagnostic, Severity};

use super::eval::{BoundDspKind, CapturedUiVal, DspParamBinding, DspTarget};

/// Compile-time maximum fan-out per incoming event in `useMidi`.
pub const MAX_MIDI_FANOUT: usize = gedk_fx_spec::limits::MAX_MIDI_FANOUT;
/// Dedicated JSFX scratch buffer size in bytes/slots for `midirecv_buf`/`midisend_buf`.
pub const MIDI_SCRATCH_BYTES: usize = gedk_fx_spec::limits::MAX_SYSEX_BYTES;
/// Maximum inlined helper call depth inside `useMidi`.
const MAX_MIDI_CALL_DEPTH: usize = 16;

/// Numeric event kind tags shared between compiler IR, JSFX codegen, and Native Rust codegen
/// (matches `gedk_fx_plugin_runtime::midi::raw_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MidiKindTag {
    NoteOn = 0,
    NoteOff = 1,
    Cc = 2,
    PitchBend = 3,
    Aftertouch = 4,
    PolyAftertouch = 5,
    ProgramChange = 6,
    PerNotePitchBend = 7,
    PerNoteCc = 8,
    PerNoteManagement = 9,
    NoteChoke = 10,
    /// Matches any `"other"` subtype (`11 = sysex`, `12 = midi1`, `13 = ump`).
    Other = 11,
}

impl MidiKindTag {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "noteOn" => Some(Self::NoteOn),
            "noteOff" => Some(Self::NoteOff),
            "cc" => Some(Self::Cc),
            "pitchBend" => Some(Self::PitchBend),
            "aftertouch" => Some(Self::Aftertouch),
            "polyAftertouch" => Some(Self::PolyAftertouch),
            "programChange" => Some(Self::ProgramChange),
            "perNotePitchBend" => Some(Self::PerNotePitchBend),
            "perNoteCc" => Some(Self::PerNoteCc),
            "perNoteManagement" => Some(Self::PerNoteManagement),
            "noteChoke" => Some(Self::NoteChoke),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

/// Sub-format tags for `MidiOtherEvent.format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MidiFormatTag {
    SysEx = 11,
    Midi1 = 12,
    Ump = 13,
}

impl MidiFormatTag {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "sysex" => Some(Self::SysEx),
            "midi1" => Some(Self::Midi1),
            "ump" => Some(Self::Ump),
            _ => None,
        }
    }
}

/// Read-only `host.*` context properties available inside `useMidi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MidiHostField {
    SampleRate,
    BlockSize,
    Tempo,
    PlayState,
    PlayPosition,
    BeatPosition,
    TimeSigNum,
    TimeSigDenom,
}

impl MidiHostField {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "sampleRate" => Some(Self::SampleRate),
            "blockSize" => Some(Self::BlockSize),
            "tempo" => Some(Self::Tempo),
            "playState" => Some(Self::PlayState),
            "playPosition" => Some(Self::PlayPosition),
            "beatPosition" => Some(Self::BeatPosition),
            "timeSigNum" => Some(Self::TimeSigNum),
            "timeSigDenom" => Some(Self::TimeSigDenom),
            _ => None,
        }
    }
}

/// Scalar/optional fields readable or writable on a `MidiEvent` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MidiEventField {
    Group,
    Channel,
    Note,
    NoteId,
    Velocity,
    AttributeType,
    AttributeData,
    Controller,
    Value,
    Pressure,
    Program,
    BankMsb,
    BankLsb,
    Semitones,
    Index,
    Registered,
    Detach,
    Reset,
    Length,
}

impl MidiEventField {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "group" => Some(Self::Group),
            "channel" => Some(Self::Channel),
            "note" => Some(Self::Note),
            "noteId" => Some(Self::NoteId),
            "velocity" => Some(Self::Velocity),
            "attributeType" => Some(Self::AttributeType),
            "attributeData" => Some(Self::AttributeData),
            "controller" => Some(Self::Controller),
            "value" => Some(Self::Value),
            "pressure" => Some(Self::Pressure),
            "program" => Some(Self::Program),
            "bankMsb" => Some(Self::BankMsb),
            "bankLsb" => Some(Self::BankLsb),
            "semitones" => Some(Self::Semitones),
            "index" => Some(Self::Index),
            "registered" => Some(Self::Registered),
            "detach" => Some(Self::Detach),
            "reset" => Some(Self::Reset),
            "length" => Some(Self::Length),
            _ => None,
        }
    }

    pub fn is_optional(self) -> bool {
        matches!(
            self,
            Self::Group
                | Self::Channel
                | Self::Note
                | Self::NoteId
                | Self::AttributeType
                | Self::AttributeData
                | Self::BankMsb
                | Self::BankLsb
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidiUnaryOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidiBinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidiMathFn {
    Abs,
    Floor,
    Ceil,
    Round,
    Trunc,
    Sign,
    Min,
    Max,
    Pow,
    Sqrt,
    Sin,
    Cos,
    Tan,
    Exp,
    Log,
    Log10,
}

/// Scalar expression inside a `useMidi` transform.
#[derive(Debug, Clone)]
pub enum MidiExpr {
    Num(f64),
    Bool(bool),
    /// Scalar local variable (`f64`), 0-based index into `num_scalar_locals`.
    Local(usize),
    /// 0-based slider index into `program.sliders`.
    Slider(usize),
    Host(MidiHostField),
    /// Reads a scalar/optional field from event slot `ev_id` (`0` = input event).
    EventField(usize, MidiEventField),
    /// Tests whether an optional field on event slot `ev_id` is present (`!== undefined`).
    HasEventField(usize, MidiEventField),
    /// Tests `ev.kind === kind`.
    IsKind(usize, MidiKindTag),
    /// Tests `ev.format === format`.
    IsFormat(usize, MidiFormatTag),
    Unary(MidiUnaryOp, Box<MidiExpr>),
    Binary(MidiBinaryOp, Box<MidiExpr>, Box<MidiExpr>),
    Ternary(Box<MidiExpr>, Box<MidiExpr>, Box<MidiExpr>),
    CallMath(MidiMathFn, Vec<MidiExpr>),
}

/// A single constructed or referenced `MidiEvent` value.
#[derive(Debug, Clone)]
pub enum MidiEventValue {
    /// Existing event variable (`0` = input event, `1..` = local event slots).
    Var(usize),
    /// Constructed event object, optionally spreading an existing event slot `base`.
    Construct {
        base: Option<usize>,
        kind: Option<MidiKindTag>,
        /// Field overrides; `None` clears an optional field (`undefined`).
        fields: Vec<(MidiEventField, Option<MidiExpr>)>,
    },
}

/// Statement in the lowered `useMidi` transform body.
#[derive(Debug, Clone)]
pub enum MidiStmt {
    AssignLocal(usize, MidiExpr),
    AssignEvent(usize, MidiEventValue),
    If {
        cond: MidiExpr,
        then_branch: Vec<MidiStmt>,
        else_branch: Vec<MidiStmt>,
    },
    /// Emits `0..=MAX_MIDI_FANOUT` events in order at the input's `sample_offset` and returns.
    EmitAndReturn(Vec<MidiEventValue>),
}

/// Compiled pure-functional `useMidi` program attached to `ir::Program`.
#[derive(Debug, Clone)]
pub struct FunctionalMidiProgram {
    pub midi_loc: Loc,
    pub midi_span: (usize, u32, u32),
    pub num_scalar_locals: usize,
    /// Total event variable slots (slot `0` is always the incoming event).
    pub num_event_locals: usize,
    /// Base slot in JSFX linear memory reserved for `useMidi`'s 512-byte scratch + tracker.
    pub jsfx_mem_base: u64,
    pub body: Vec<MidiStmt>,
}

/// DSP/UI primitives forbidden inside `useMidi`.
const FORBIDDEN_IN_MIDI: &[&str] = &[
    "bus",
    "z1",
    "delay",
    "feedback",
    "rdtable",
    "select",
    "ringBuffer",
    "indexedBuffer",
    "fftMagnitude",
    "midiGate",
    "midiNote",
    "midiFreq",
    "midiVelocity",
    "midiTrigger",
    "midiBend",
    "midiAftertouch",
    "midiModWheel",
    "midiCc",
    "midiVoiceGate",
    "midiVoiceNote",
    "midiVoiceFreq",
    "midiVoiceVelocity",
    "midiVoiceTrigger",
    "useParam",
    "useState",
    "useRef",
    "useMemo",
    "usePersistedState",
    "useHostState",
    "useDsp",
    "useMidi",
    "useSignal",
    "useScope",
    "useAudioAsset",
];

#[derive(Clone)]
enum MidiVal<'a> {
    Scalar(MidiExpr),
    Event(usize),
    EventList(Vec<MidiEventValue>),
    Null,
    Undefined,
    Str(String),
    ParamObj(HashMap<String, MidiVal<'a>>),
    /// Direct `useParam` handle (requires `.value`).
    ParamHandle(usize),
    Fn(DspTarget<'a>),
    ForbiddenUi { name: String, reason: String },
}

struct MidiLowerer<'m, 'a> {
    modules: &'a [ParsedModule<'a>],
    module: usize,
    diags: &'m mut Vec<Diagnostic>,
    num_scalar_locals: usize,
    /// Slot 0 is reserved for the incoming `event` parameter.
    num_event_locals: usize,
    /// Lexical scopes mapping variable name -> `MidiVal`.
    scopes: Vec<HashMap<String, MidiVal<'a>>>,
    /// Mutable `let` scalar locals map: variable name -> scalar local slot id.
    mutable_scalars: Vec<HashMap<String, usize>>,
    /// Mutable `let` event locals map: variable name -> event local slot id.
    mutable_events: Vec<HashMap<String, usize>>,
    call_depth: usize,
    had_error: bool,
}

impl<'m, 'a> MidiLowerer<'m, 'a> {
    fn error(&mut self, offset: u32, message: impl Into<String>) {
        self.error_span(Span::new(offset, offset), None, message);
    }

    fn error_code(&mut self, span: Span, code: &'static str, message: impl Into<String>) {
        self.error_span(span, Some(code), message);
    }

    fn error_span(&mut self, span: Span, code: Option<&'static str>, message: impl Into<String>) {
        self.had_error = true;
        let m = &self.modules[self.module];
        let (line, column) = m.lines.line_col(m.source, span.start);
        let (end_line, end_column) = m.lines.line_col(m.source, span.end);
        self.diags.push(Diagnostic {
            file: m.id.clone(),
            line,
            column,
            end_line,
            end_column,
            start_offset: span.start,
            end_offset: span.end,
            severity: Severity::Error,
            code: code.map(str::to_string),
            message: message.into(),
            related: Vec::new(),
        });
    }

    fn alloc_scalar_local(&mut self) -> usize {
        let id = self.num_scalar_locals;
        self.num_scalar_locals += 1;
        id
    }

    fn alloc_event_local(&mut self) -> usize {
        let id = self.num_event_locals;
        self.num_event_locals += 1;
        id
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.mutable_scalars.push(HashMap::new());
        self.mutable_events.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
        self.mutable_scalars.pop();
        self.mutable_events.pop();
    }

    fn define(&mut self, name: String, val: MidiVal<'a>) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name, val);
        }
    }

    fn lookup(&self, name: &str) -> Option<MidiVal<'a>> {
        for scope in self.scopes.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Some(v.clone());
            }
        }
        None
    }

    fn lookup_mutable_scalar(&self, name: &str) -> Option<usize> {
        for scope in self.mutable_scalars.iter().rev() {
            if let Some(&id) = scope.get(name) {
                return Some(id);
            }
        }
        None
    }

    fn lookup_mutable_event(&self, name: &str) -> Option<usize> {
        for scope in self.mutable_events.iter().rev() {
            if let Some(&id) = scope.get(name) {
                return Some(id);
            }
        }
        None
    }

    fn find_imported_source(&self, mod_idx: usize, local_name: &str) -> Option<(usize, String)> {
        let m = &self.modules[mod_idx];
        for stmt in &m.program.body {
            if let Statement::ImportDeclaration(imp) = stmt
                && let Some(&src_mod) = m.imports.get(imp.source.value.as_str())
                && let Some(specs) = &imp.specifiers
            {
                for spec in specs {
                    if let ImportDeclarationSpecifier::ImportSpecifier(is) = spec
                        && is.local.name.as_str() == local_name
                    {
                        let imported = match &is.imported {
                            ModuleExportName::IdentifierName(id) => id.name.as_str(),
                            ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                            ModuleExportName::StringLiteral(s) => s.value.as_str(),
                        };
                        return Some((src_mod, imported.to_string()));
                    }
                }
            }
        }
        None
    }

    fn resolve_module_fn(&self, mod_idx: usize, name: &str) -> Option<DspTarget<'a>> {
        let mut visited = std::collections::HashSet::new();
        self.resolve_module_fn_inner(mod_idx, name, &mut visited)
    }

    fn resolve_module_fn_inner(
        &self,
        mod_idx: usize,
        name: &str,
        visited: &mut std::collections::HashSet<(usize, String)>,
    ) -> Option<DspTarget<'a>> {
        if !visited.insert((mod_idx, name.to_string())) {
            return None;
        }
        let m = &self.modules[mod_idx];
        for stmt in &m.program.body {
            match stmt {
                Statement::FunctionDeclaration(f) => {
                    if f.id.as_ref().is_some_and(|id| id.name.as_str() == name) {
                        return Some(DspTarget::Func(mod_idx, f, f.span));
                    }
                }
                Statement::ExportDeclaration(exp) => match &exp.declaration {
                    Declaration::FunctionDeclaration(f) => {
                        if f.id.as_ref().is_some_and(|id| id.name.as_str() == name) {
                            return Some(DspTarget::Func(mod_idx, f, f.span));
                        }
                    }
                    Declaration::VariableDeclaration(vd) => {
                        for decl in &vd.declarations {
                            if let BindingPattern::BindingIdentifier(id) = &decl.id
                                && id.name.as_str() == name
                                && let Some(init) = &decl.init
                            {
                                match strip_ts(init) {
                                    Expression::ArrowFunctionExpression(af) => {
                                        return Some(DspTarget::Arrow(mod_idx, af, af.span));
                                    }
                                    Expression::FunctionExpression(fe) => {
                                        return Some(DspTarget::FuncExpr(mod_idx, fe, fe.span));
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ => {}
                },
                Statement::VariableDeclaration(vd) => {
                    for decl in &vd.declarations {
                        if let BindingPattern::BindingIdentifier(id) = &decl.id
                            && id.name.as_str() == name
                            && let Some(init) = &decl.init
                        {
                            match strip_ts(init) {
                                Expression::ArrowFunctionExpression(af) => {
                                    return Some(DspTarget::Arrow(mod_idx, af, af.span));
                                }
                                Expression::FunctionExpression(fe) => {
                                    return Some(DspTarget::FuncExpr(mod_idx, fe, fe.span));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Statement::ExportNamedDeclaration(e) if !e.export_kind.is_type() => {
                    for spec in &e.specifiers {
                        if spec.export_kind.is_type() {
                            continue;
                        }
                        let exported = match &spec.exported {
                            ModuleExportName::IdentifierName(id) => id.name.as_str(),
                            ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                            ModuleExportName::StringLiteral(s) => s.value.as_str(),
                        };
                        if exported == name {
                            let local = match &spec.local {
                                ModuleExportName::IdentifierName(id) => id.name.as_str(),
                                ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                                ModuleExportName::StringLiteral(s) => s.value.as_str(),
                            };
                            if let Some(found) =
                                self.resolve_module_fn_inner(mod_idx, local, visited)
                            {
                                return Some(found);
                            }
                        }
                    }
                }
                Statement::ExportFromDeclaration(e) if !e.export_kind.is_type() => {
                    if let Some(&src_mod) = m.imports.get(e.source.value.as_str()) {
                        for spec in &e.specifiers {
                            if spec.export_kind.is_type() {
                                continue;
                            }
                            let exported = match &spec.exported {
                                ModuleExportName::IdentifierName(id) => id.name.as_str(),
                                ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                                ModuleExportName::StringLiteral(s) => s.value.as_str(),
                            };
                            if exported == name {
                                let imported = match &spec.local {
                                    ModuleExportName::IdentifierName(id) => id.name.as_str(),
                                    ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                                    ModuleExportName::StringLiteral(s) => s.value.as_str(),
                                };
                                if let Some(found) =
                                    self.resolve_module_fn_inner(src_mod, imported, visited)
                                {
                                    return Some(found);
                                }
                            }
                        }
                    }
                }
                Statement::ExportAllDeclaration(e)
                    if !e.export_kind.is_type() && e.exported.is_none() =>
                {
                    if let Some(&src_mod) = m.imports.get(e.source.value.as_str())
                        && let Some(found) = self.resolve_module_fn_inner(src_mod, name, visited)
                    {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        if let Some((target_mod, exported_name)) = self.find_imported_source(mod_idx, name) {
            return self.resolve_module_fn_inner(target_mod, &exported_name, visited);
        }
        None
    }

    fn resolve_module_const(&self, mod_idx: usize, name: &str) -> Option<MidiVal<'a>> {
        let mut visited = std::collections::HashSet::new();
        self.resolve_module_const_inner(mod_idx, name, &mut visited)
    }

    fn resolve_module_const_inner(
        &self,
        mod_idx: usize,
        name: &str,
        visited: &mut std::collections::HashSet<(usize, String)>,
    ) -> Option<MidiVal<'a>> {
        if !visited.insert((mod_idx, name.to_string())) {
            return None;
        }
        let m = &self.modules[mod_idx];
        for stmt in &m.program.body {
            let vd: Option<&VariableDeclaration<'a>> = match stmt {
                Statement::VariableDeclaration(vd) => Some(vd),
                Statement::ExportDeclaration(exp) => match &exp.declaration {
                    Declaration::VariableDeclaration(vd) => Some(vd),
                    _ => None,
                },
                _ => None,
            };
            if let Some(vd) = vd {
                for decl in &vd.declarations {
                    if let BindingPattern::BindingIdentifier(id) = &decl.id
                        && id.name.as_str() == name
                        && let Some(init) = &decl.init
                    {
                        match strip_ts(init) {
                            Expression::NumericLiteral(n) => {
                                return Some(MidiVal::Scalar(MidiExpr::Num(n.value)));
                            }
                            Expression::UnaryExpression(u)
                                if u.operator == UnaryOperator::UnaryNegation =>
                            {
                                if let Expression::NumericLiteral(n) = strip_ts(&u.argument) {
                                    return Some(MidiVal::Scalar(MidiExpr::Num(-n.value)));
                                }
                            }
                            Expression::BooleanLiteral(b) => {
                                return Some(MidiVal::Scalar(MidiExpr::Bool(b.value)));
                            }
                            Expression::StringLiteral(s) => {
                                return Some(MidiVal::Str(s.value.to_string()));
                            }
                            _ => {}
                        }
                    }
                }
            }
            match stmt {
                Statement::ExportNamedDeclaration(e) if !e.export_kind.is_type() => {
                    for spec in &e.specifiers {
                        if spec.export_kind.is_type() {
                            continue;
                        }
                        let exported = match &spec.exported {
                            ModuleExportName::IdentifierName(id) => id.name.as_str(),
                            ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                            ModuleExportName::StringLiteral(s) => s.value.as_str(),
                        };
                        if exported == name {
                            let local = match &spec.local {
                                ModuleExportName::IdentifierName(id) => id.name.as_str(),
                                ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                                ModuleExportName::StringLiteral(s) => s.value.as_str(),
                            };
                            if let Some(found) =
                                self.resolve_module_const_inner(mod_idx, local, visited)
                            {
                                return Some(found);
                            }
                        }
                    }
                }
                Statement::ExportFromDeclaration(e) if !e.export_kind.is_type() => {
                    if let Some(&src_mod) = m.imports.get(e.source.value.as_str()) {
                        for spec in &e.specifiers {
                            if spec.export_kind.is_type() {
                                continue;
                            }
                            let exported = match &spec.exported {
                                ModuleExportName::IdentifierName(id) => id.name.as_str(),
                                ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                                ModuleExportName::StringLiteral(s) => s.value.as_str(),
                            };
                            if exported == name {
                                let imported = match &spec.local {
                                    ModuleExportName::IdentifierName(id) => id.name.as_str(),
                                    ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                                    ModuleExportName::StringLiteral(s) => s.value.as_str(),
                                };
                                if let Some(found) =
                                    self.resolve_module_const_inner(src_mod, imported, visited)
                                {
                                    return Some(found);
                                }
                            }
                        }
                    }
                }
                Statement::ExportAllDeclaration(e)
                    if !e.export_kind.is_type() && e.exported.is_none() =>
                {
                    if let Some(&src_mod) = m.imports.get(e.source.value.as_str())
                        && let Some(found) =
                            self.resolve_module_const_inner(src_mod, name, visited)
                    {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        if let Some((target_mod, exported_name)) = self.find_imported_source(mod_idx, name) {
            return self.resolve_module_const_inner(target_mod, &exported_name, visited);
        }
        None
    }

    fn convert_captured_ui(&mut self, val: &CapturedUiVal<'a>, span: Span) -> MidiVal<'a> {
        match val {
            CapturedUiVal::Param(idx) => MidiVal::ParamHandle(*idx),
            CapturedUiVal::ParamValue(idx) => MidiVal::Scalar(MidiExpr::Slider(*idx)),
            CapturedUiVal::Const(n) => MidiVal::Scalar(MidiExpr::Num(*n)),
            CapturedUiVal::Str(s) => MidiVal::Str(s.clone()),
            CapturedUiVal::Undefined => MidiVal::Undefined,
            CapturedUiVal::DspFn(t) => MidiVal::Fn(*t),
            CapturedUiVal::BoundDspFn(bc) => match bc.kind {
                BoundDspKind::Target(t) => MidiVal::Fn(t),
                BoundDspKind::Expr(_, _, _) => MidiVal::Undefined,
            },
            CapturedUiVal::Object(entries) => {
                let mut map = HashMap::new();
                for (k, v) in entries {
                    map.insert(k.clone(), self.convert_captured_ui(v, span));
                }
                MidiVal::ParamObj(map)
            }
            CapturedUiVal::AudioAsset(_) => MidiVal::ForbiddenUi {
                name: "audioAsset".to_string(),
                reason: "audio assets are not supported inside `useMidi`".to_string(),
            },
            CapturedUiVal::ForbiddenUiState { name, reason } => MidiVal::ForbiddenUi {
                name: name.clone(),
                reason: reason.clone(),
            },
        }
    }

    fn resolve_ident(&mut self, name: &str, span: Span) -> Option<MidiVal<'a>> {
        if let Some(v) = self.lookup(name) {
            if let MidiVal::ForbiddenUi { name, reason } = v {
                self.error_code(
                    span,
                    "midi-ui-state",
                    format!("cannot read UI state `{name}` inside `useMidi` ({reason})"),
                );
                return None;
            }
            return Some(v);
        }
        if name == "undefined" {
            return Some(MidiVal::Undefined);
        }
        if let Some(v) = self.resolve_module_const(self.module, name) {
            return Some(v);
        }
        if let Some(t) = self.resolve_module_fn(self.module, name) {
            return Some(MidiVal::Fn(t));
        }
        if let Some((code, msg)) = crate::builtins::retired_symbol_diagnostic(name) {
            self.error_code(span, code, msg);
            return None;
        }
        self.error(
            span.start,
            format!("unresolved identifier `{name}` in `useMidi`"),
        );
        None
    }

    fn lower_return_expr(
        &mut self,
        expr: &'a Expression<'a>,
        out: &mut Vec<MidiStmt>,
    ) {
        let expr = strip_ts(expr);
        match expr {
            Expression::NullLiteral(_) => {
                out.push(MidiStmt::EmitAndReturn(Vec::new()));
            }
            Expression::Identifier(id) if id.name.as_str() == "undefined" => {
                out.push(MidiStmt::EmitAndReturn(Vec::new()));
            }
            Expression::ConditionalExpression(cond) => {
                let Some(c) = self.lower_scalar(&cond.test, out) else {
                    return;
                };
                let mut then_branch = Vec::new();
                let mut else_branch = Vec::new();
                self.lower_return_expr(&cond.consequent, &mut then_branch);
                self.lower_return_expr(&cond.alternate, &mut else_branch);
                out.push(MidiStmt::If {
                    cond: c,
                    then_branch,
                    else_branch,
                });
            }
            Expression::ArrayExpression(arr) => {
                let mut events = Vec::new();
                for el in &arr.elements {
                    match el {
                        ArrayExpressionElement::SpreadElement(sp) => {
                            let val = self.eval_value(&sp.argument, out);
                            match val {
                                Some(MidiVal::EventList(list)) => events.extend(list),
                                Some(_) => {
                                    self.error(
                                        sp.span.start,
                                        "spread element in `useMidi` return array must be a bounded `MidiEvent[]`",
                                    );
                                    return;
                                }
                                None => return,
                            }
                        }
                        ArrayExpressionElement::Elision(_) => continue,
                        _ => {
                            let Some(e) = el.as_expression() else {
                                continue;
                            };
                            if let Some(ev_val) = self.lower_event_value(e, out) {
                                events.push(ev_val);
                            } else {
                                return;
                            }
                        }
                    }
                }
                if events.len() > MAX_MIDI_FANOUT {
                    self.error_code(
                        arr.span,
                        "midi-fanout-exceeded",
                        format!(
                            "`useMidi` returned {} events, exceeding MAX_MIDI_FANOUT ({MAX_MIDI_FANOUT})",
                            events.len()
                        ),
                    );
                    return;
                }
                out.push(MidiStmt::EmitAndReturn(events));
            }
            Expression::CallExpression(call) => {
                // Support calling a pure local helper function that returns a MidiTransformResult.
                if let Some(target) = self.resolve_helper_target(&call.callee) {
                    self.inline_helper_call(target, call, out, None);
                    return;
                }
                if let Some(ev) = self.lower_event_value(expr, out) {
                    out.push(MidiStmt::EmitAndReturn(vec![ev]));
                }
            }
            _ => match self.eval_value(expr, out) {
                Some(MidiVal::Null | MidiVal::Undefined) => {
                    out.push(MidiStmt::EmitAndReturn(Vec::new()));
                }
                Some(MidiVal::Event(id)) => {
                    out.push(MidiStmt::EmitAndReturn(vec![MidiEventValue::Var(id)]));
                }
                Some(MidiVal::EventList(list)) => {
                    if list.len() > MAX_MIDI_FANOUT {
                        self.error_code(
                            expr.span(),
                            "midi-fanout-exceeded",
                            format!(
                                "`useMidi` returned {} events, exceeding MAX_MIDI_FANOUT ({MAX_MIDI_FANOUT})",
                                list.len()
                            ),
                        );
                        return;
                    }
                    out.push(MidiStmt::EmitAndReturn(list));
                }
                Some(_) => {
                    self.error(
                        expr.span().start,
                        "`useMidi` must return a `MidiEvent`, `null`, or a bounded `MidiEvent[]`",
                    );
                }
                None => {}
            },
        }
    }

    fn lower_event_value(
        &mut self,
        expr: &'a Expression<'a>,
        out: &mut Vec<MidiStmt>,
    ) -> Option<MidiEventValue> {
        let expr = strip_ts(expr);
        match expr {
            Expression::ObjectExpression(obj) => self.lower_event_object(obj, out),
            Expression::ConditionalExpression(cond) => {
                let c = self.lower_scalar(&cond.test, out)?;
                let slot = self.alloc_event_local();
                let mut then_branch = Vec::new();
                let mut else_branch = Vec::new();
                if let Some(v) = self.lower_event_value(&cond.consequent, &mut then_branch) {
                    then_branch.push(MidiStmt::AssignEvent(slot, v));
                }
                if let Some(v) = self.lower_event_value(&cond.alternate, &mut else_branch) {
                    else_branch.push(MidiStmt::AssignEvent(slot, v));
                }
                out.push(MidiStmt::If {
                    cond: c,
                    then_branch,
                    else_branch,
                });
                Some(MidiEventValue::Var(slot))
            }
            _ => match self.eval_value(expr, out)? {
                MidiVal::Event(id) => Some(MidiEventValue::Var(id)),
                _ => {
                    self.error(expr.span().start, "expected a `MidiEvent` value");
                    None
                }
            },
        }
    }

    fn lower_event_object(
        &mut self,
        obj: &'a ObjectExpression<'a>,
        out: &mut Vec<MidiStmt>,
    ) -> Option<MidiEventValue> {
        let mut base: Option<usize> = None;
        let mut kind: Option<MidiKindTag> = None;
        let mut fields: Vec<(MidiEventField, Option<MidiExpr>)> = Vec::new();
        for prop_kind in &obj.properties {
            match prop_kind {
                ObjectPropertyKind::SpreadProperty(sp) => {
                    let spread_val = self.eval_value(&sp.argument, out)?;
                    match spread_val {
                        MidiVal::Event(id) => {
                            base = Some(id);
                        }
                        _ => {
                            self.error(
                                sp.span.start,
                                "spread inside a `MidiEvent` object must spread an existing `MidiEvent`",
                            );
                            return None;
                        }
                    }
                }
                ObjectPropertyKind::ObjectProperty(prop) => {
                    let key = match &prop.key {
                        PropertyKey::StaticIdentifier(id) if !prop.computed => id.name.as_str(),
                        PropertyKey::StringLiteral(s) => s.value.as_str(),
                        _ => {
                            self.error(
                                prop.span.start,
                                "computed keys are not supported in `MidiEvent` literals",
                            );
                            return None;
                        }
                    };
                    if key == "kind" {
                        let val_expr = strip_ts(&prop.value);
                        let Expression::StringLiteral(s) = val_expr else {
                            self.error(
                                prop.span.start,
                                "`MidiEvent.kind` must be a string literal",
                            );
                            return None;
                        };
                        let Some(tag) = MidiKindTag::from_name(s.value.as_str()) else {
                            self.error(
                                prop.span.start,
                                format!("unknown `MidiEvent.kind` literal `{}`", s.value),
                            );
                            return None;
                        };
                        if tag == MidiKindTag::Other && base.is_none() {
                            self.error_code(
                                prop.span,
                                "midi-invalid-other",
                                "opaque `kind: \"other\"` events cannot be constructed from scratch; return the incoming event or `null`",
                            );
                            return None;
                        }
                        kind = Some(tag);
                        continue;
                    }
                    if key == "format" || key == "__gedkOpaqueMidi" {
                        // Opaque metadata is carried by `base` when spreading an `"other"` event.
                        continue;
                    }
                    let Some(field) = MidiEventField::from_name(key) else {
                        self.error(
                            prop.span.start,
                            format!("unknown `MidiEvent` field `{key}`"),
                        );
                        return None;
                    };
                    let val_expr = strip_ts(&prop.value);
                    if matches!(val_expr, Expression::Identifier(id) if id.name.as_str() == "undefined")
                    {
                        if field.is_optional() {
                            fields.push((field, None));
                        } else {
                            self.error(
                                prop.span.start,
                                format!("required `MidiEvent` field `{key}` cannot be `undefined`"),
                            );
                            return None;
                        }
                    } else {
                        let sc = self.lower_scalar(val_expr, out)?;
                        fields.push((field, Some(sc)));
                    }
                }
            }
        }
        if base.is_none() && kind.is_none() {
            self.error(
                obj.span.start,
                "`MidiEvent` literal must specify `kind` or spread an existing `MidiEvent`",
            );
            return None;
        }
        Some(MidiEventValue::Construct { base, kind, fields })
    }

    fn eval_value(
        &mut self,
        expr: &'a Expression<'a>,
        out: &mut Vec<MidiStmt>,
    ) -> Option<MidiVal<'a>> {
        let expr = strip_ts(expr);
        match expr {
            Expression::NullLiteral(_) => Some(MidiVal::Null),
            Expression::StringLiteral(s) => Some(MidiVal::Str(s.value.to_string())),
            Expression::ObjectExpression(obj) => {
                let ev = self.lower_event_object(obj, out)?;
                let slot = self.alloc_event_local();
                out.push(MidiStmt::AssignEvent(slot, ev));
                Some(MidiVal::Event(slot))
            }
            Expression::ArrayExpression(arr) => {
                let mut events = Vec::new();
                for el in &arr.elements {
                    match el {
                        ArrayExpressionElement::SpreadElement(sp) => {
                            let val = self.eval_value(&sp.argument, out)?;
                            match val {
                                MidiVal::EventList(list) => events.extend(list),
                                _ => {
                                    self.error(
                                        sp.span.start,
                                        "spread element must be a bounded `MidiEvent[]`",
                                    );
                                    return None;
                                }
                            }
                        }
                        ArrayExpressionElement::Elision(_) => continue,
                        _ => {
                            if let Some(e) = el.as_expression() {
                                events.push(self.lower_event_value(e, out)?);
                            }
                        }
                    }
                }
                if events.len() > MAX_MIDI_FANOUT {
                    self.error_code(
                        arr.span,
                        "midi-fanout-exceeded",
                        format!(
                            "`useMidi` array has {} events, exceeding MAX_MIDI_FANOUT ({MAX_MIDI_FANOUT})",
                            events.len()
                        ),
                    );
                    return None;
                }
                Some(MidiVal::EventList(events))
            }
            Expression::Identifier(id) => self.resolve_ident(id.name.as_str(), id.span),
            Expression::StaticMemberExpression(mem) => {
                let prop = mem.property.name.as_str();
                if let Expression::Identifier(obj_id) = strip_ts(&mem.object)
                    && obj_id.name.as_str() == "host"
                {
                    if let Some(hf) = MidiHostField::from_name(prop) {
                        return Some(MidiVal::Scalar(MidiExpr::Host(hf)));
                    }
                    self.error(
                        mem.span.start,
                        format!("unknown `host.{prop}` property in `useMidi`"),
                    );
                    return None;
                }
                let base = self.eval_value(&mem.object, out)?;
                match base {
                    MidiVal::ParamObj(map) => match map.get(prop) {
                        Some(v) => Some(v.clone()),
                        None => {
                            self.error(
                                mem.span.start,
                                format!("unknown parameter property `{prop}` in `useMidi`"),
                            );
                            None
                        }
                    },
                    MidiVal::ParamHandle(idx) if prop == "value" => {
                        Some(MidiVal::Scalar(MidiExpr::Slider(idx)))
                    }
                    MidiVal::Event(ev_id) => {
                        if let Some(field) = MidiEventField::from_name(prop) {
                            Some(MidiVal::Scalar(MidiExpr::EventField(ev_id, field)))
                        } else {
                            self.error(
                                mem.span.start,
                                format!("cannot read `{prop}` as a numeric scalar on `MidiEvent`; compare `ev.kind` / `ev.format` against string literals"),
                            );
                            None
                        }
                    }
                    _ => {
                        self.error(
                            mem.span.start,
                            format!("unsupported property access `.{prop}` in `useMidi`"),
                        );
                        None
                    }
                }
            }
            _ => self.lower_scalar(expr, out).map(MidiVal::Scalar),
        }
    }

    fn lower_scalar(
        &mut self,
        expr: &'a Expression<'a>,
        out: &mut Vec<MidiStmt>,
    ) -> Option<MidiExpr> {
        let expr = strip_ts(expr);
        match expr {
            Expression::NumericLiteral(n) => Some(MidiExpr::Num(n.value)),
            Expression::BooleanLiteral(b) => Some(MidiExpr::Bool(b.value)),
            Expression::Identifier(id) => match self.resolve_ident(id.name.as_str(), id.span)? {
                MidiVal::Scalar(e) => Some(e),
                MidiVal::ParamHandle(idx) => Some(MidiExpr::Slider(idx)),
                _ => {
                    self.error(
                        id.span.start,
                        format!("`{}` is not a scalar value in `useMidi`", id.name),
                    );
                    None
                }
            },
            Expression::StaticMemberExpression(mem) => {
                // Handle Math.PI, Math.E, etc.
                if let Expression::Identifier(obj_id) = strip_ts(&mem.object)
                    && obj_id.name.as_str() == "Math"
                {
                    let val = match mem.property.name.as_str() {
                        "PI" => Some(std::f64::consts::PI),
                        "E" => Some(std::f64::consts::E),
                        "LN2" => Some(std::f64::consts::LN_2),
                        "LN10" => Some(std::f64::consts::LN_10),
                        "SQRT2" => Some(std::f64::consts::SQRT_2),
                        _ => None,
                    };
                    if let Some(v) = val {
                        return Some(MidiExpr::Num(v));
                    }
                }
                match self.eval_value(expr, out)? {
                    MidiVal::Scalar(e) => Some(e),
                    _ => {
                        self.error(mem.span.start, "expected a scalar expression in `useMidi`");
                        None
                    }
                }
            }
            Expression::UnaryExpression(u) => {
                let arg = self.lower_scalar(&u.argument, out)?;
                let op = match u.operator {
                    UnaryOperator::UnaryNegation => MidiUnaryOp::Neg,
                    UnaryOperator::UnaryPlus => return Some(arg),
                    UnaryOperator::LogicalNot => MidiUnaryOp::Not,
                    UnaryOperator::BitwiseNot => MidiUnaryOp::BitNot,
                    _ => {
                        self.error(u.span.start, "unsupported unary operator in `useMidi`");
                        return None;
                    }
                };
                Some(MidiExpr::Unary(op, Box::new(arg)))
            }
            Expression::BinaryExpression(b) => {
                // Recognize `ev.kind === "noteOn"`, `ev.format === "sysex"`, `ev.noteId !== undefined`, etc.
                if matches!(
                    b.operator,
                    BinaryOperator::StrictEquality
                        | BinaryOperator::Equality
                        | BinaryOperator::StrictInequality
                        | BinaryOperator::Inequality
                ) {
                    let negate = matches!(
                        b.operator,
                        BinaryOperator::StrictInequality | BinaryOperator::Inequality
                    );
                    if let Some(pred) = self.try_lower_event_tag_cmp(&b.left, &b.right, out)
                        .or_else(|| self.try_lower_event_tag_cmp(&b.right, &b.left, out))
                    {
                        return Some(if negate {
                            MidiExpr::Unary(MidiUnaryOp::Not, Box::new(pred))
                        } else {
                            pred
                        });
                    }
                }
                let lhs = self.lower_scalar(&b.left, out)?;
                let rhs = self.lower_scalar(&b.right, out)?;
                let op = match b.operator {
                    BinaryOperator::Addition => MidiBinaryOp::Add,
                    BinaryOperator::Subtraction => MidiBinaryOp::Sub,
                    BinaryOperator::Multiplication => MidiBinaryOp::Mul,
                    BinaryOperator::Division => MidiBinaryOp::Div,
                    BinaryOperator::Remainder => MidiBinaryOp::Mod,
                    BinaryOperator::StrictEquality | BinaryOperator::Equality => MidiBinaryOp::Eq,
                    BinaryOperator::StrictInequality | BinaryOperator::Inequality => {
                        MidiBinaryOp::Ne
                    }
                    BinaryOperator::LessThan => MidiBinaryOp::Lt,
                    BinaryOperator::LessEqualThan => MidiBinaryOp::Le,
                    BinaryOperator::GreaterThan => MidiBinaryOp::Gt,
                    BinaryOperator::GreaterEqualThan => MidiBinaryOp::Ge,
                    BinaryOperator::BitwiseAnd => MidiBinaryOp::BitAnd,
                    BinaryOperator::BitwiseOR => MidiBinaryOp::BitOr,
                    BinaryOperator::BitwiseXOR => MidiBinaryOp::BitXor,
                    BinaryOperator::ShiftLeft => MidiBinaryOp::Shl,
                    BinaryOperator::ShiftRight | BinaryOperator::ShiftRightZeroFill => {
                        MidiBinaryOp::Shr
                    }
                    _ => {
                        self.error(b.span.start, "unsupported binary operator in `useMidi`");
                        return None;
                    }
                };
                Some(MidiExpr::Binary(op, Box::new(lhs), Box::new(rhs)))
            }
            Expression::LogicalExpression(l) => match l.operator {
                LogicalOperator::And => {
                    let lhs = self.lower_scalar(&l.left, out)?;
                    let rhs = self.lower_scalar(&l.right, out)?;
                    Some(MidiExpr::Binary(MidiBinaryOp::And, Box::new(lhs), Box::new(rhs)))
                }
                LogicalOperator::Or => {
                    let lhs = self.lower_scalar(&l.left, out)?;
                    let rhs = self.lower_scalar(&l.right, out)?;
                    Some(MidiExpr::Binary(MidiBinaryOp::Or, Box::new(lhs), Box::new(rhs)))
                }
                LogicalOperator::Coalesce => {
                    // `ev.group ?? 0`, `ev.bankMsb ?? 0`, etc.
                    if let Some((ev_id, field)) = self.try_as_optional_event_field(&l.left, out) {
                        let fallback = self.lower_scalar(&l.right, out)?;
                        return Some(MidiExpr::Ternary(
                            Box::new(MidiExpr::HasEventField(ev_id, field)),
                            Box::new(MidiExpr::EventField(ev_id, field)),
                            Box::new(fallback),
                        ));
                    }
                    let lhs = self.lower_scalar(&l.left, out)?;
                    Some(lhs)
                }
            },
            Expression::ConditionalExpression(c) => {
                let test = self.lower_scalar(&c.test, out)?;
                let cons = self.lower_scalar(&c.consequent, out)?;
                let alt = self.lower_scalar(&c.alternate, out)?;
                Some(MidiExpr::Ternary(
                    Box::new(test),
                    Box::new(cons),
                    Box::new(alt),
                ))
            }
            Expression::CallExpression(call) => self.lower_scalar_call(call, out),
            _ => {
                self.error(
                    expr.span().start,
                    "unsupported expression in `useMidi`",
                );
                None
            }
        }
    }

    fn try_as_optional_event_field(
        &mut self,
        expr: &'a Expression<'a>,
        out: &mut Vec<MidiStmt>,
    ) -> Option<(usize, MidiEventField)> {
        let Expression::StaticMemberExpression(mem) = strip_ts(expr) else {
            return None;
        };
        let field = MidiEventField::from_name(mem.property.name.as_str())?;
        if !field.is_optional() {
            return None;
        }
        let MidiVal::Event(ev_id) = self.eval_value(&mem.object, out)? else {
            return None;
        };
        Some((ev_id, field))
    }

    fn eval_string_const(&mut self, expr: &'a Expression<'a>, out: &mut Vec<MidiStmt>) -> Option<String> {
        match strip_ts(expr) {
            Expression::StringLiteral(s) => Some(s.value.to_string()),
            other => match self.eval_value(other, out)? {
                MidiVal::Str(s) => Some(s),
                _ => None,
            },
        }
    }

    fn try_lower_event_tag_cmp(
        &mut self,
        lhs: &'a Expression<'a>,
        rhs: &'a Expression<'a>,
        out: &mut Vec<MidiStmt>,
    ) -> Option<MidiExpr> {
        let Expression::StaticMemberExpression(mem) = strip_ts(lhs) else {
            return None;
        };
        let prop = mem.property.name.as_str();
        let rhs_s = strip_ts(rhs);
        if prop == "kind" {
            let s = self.eval_string_const(rhs_s, out)?;
            let MidiVal::Event(ev_id) = self.eval_value(&mem.object, out)? else {
                return None;
            };
            let tag = MidiKindTag::from_name(&s)?;
            return Some(MidiExpr::IsKind(ev_id, tag));
        }
        if prop == "format" {
            let s = self.eval_string_const(rhs_s, out)?;
            let MidiVal::Event(ev_id) = self.eval_value(&mem.object, out)? else {
                return None;
            };
            let tag = MidiFormatTag::from_name(&s)?;
            return Some(MidiExpr::IsFormat(ev_id, tag));
        }
        if matches!(rhs_s, Expression::Identifier(id) if id.name.as_str() == "undefined")
            && let Some(field) = MidiEventField::from_name(prop)
            && field.is_optional()
            && let Some(MidiVal::Event(ev_id)) = self.eval_value(&mem.object, out)
        {
            return Some(MidiExpr::Unary(
                MidiUnaryOp::Not,
                Box::new(MidiExpr::HasEventField(ev_id, field)),
            ));
        }
        None
    }

    fn resolve_helper_target(&mut self, callee: &'a Expression<'a>) -> Option<DspTarget<'a>> {
        let callee = strip_ts(callee);
        if let Expression::Identifier(id) = callee {
            let name = id.name.as_str();
            if FORBIDDEN_IN_MIDI.contains(&name) {
                return None;
            }
            if let Some(MidiVal::Fn(t)) = self.lookup(name) {
                return Some(t);
            }
            return self.resolve_module_fn(self.module, name);
        }
        None
    }

    fn lower_scalar_call(
        &mut self,
        call: &'a CallExpression<'a>,
        out: &mut Vec<MidiStmt>,
    ) -> Option<MidiExpr> {
        let callee = strip_ts(&call.callee);
        if let Expression::Identifier(id) = callee {
            let name = id.name.as_str();
            if FORBIDDEN_IN_MIDI.contains(&name) {
                self.error_code(
                    call.span,
                    "midi-unsupported-primitive",
                    format!("`{name}` is a DSP/UI primitive and cannot be called inside `useMidi`"),
                );
                return None;
            }
            if let Some(target) = self.resolve_helper_target(callee) {
                let slot = self.alloc_scalar_local();
                self.inline_helper_call(target, call, out, Some(slot));
                return Some(MidiExpr::Local(slot));
            }
        }
        if let Expression::StaticMemberExpression(mem) = callee
            && let Expression::Identifier(obj) = strip_ts(&mem.object)
            && obj.name.as_str() == "Math"
        {
            let mname = mem.property.name.as_str();
            let (mfn, arity) = match mname {
                "abs" => (MidiMathFn::Abs, 1),
                "floor" => (MidiMathFn::Floor, 1),
                "ceil" => (MidiMathFn::Ceil, 1),
                "round" => (MidiMathFn::Round, 1),
                "trunc" => (MidiMathFn::Trunc, 1),
                "sign" => (MidiMathFn::Sign, 1),
                "sqrt" => (MidiMathFn::Sqrt, 1),
                "sin" => (MidiMathFn::Sin, 1),
                "cos" => (MidiMathFn::Cos, 1),
                "tan" => (MidiMathFn::Tan, 1),
                "exp" => (MidiMathFn::Exp, 1),
                "log" => (MidiMathFn::Log, 1),
                "log10" => (MidiMathFn::Log10, 1),
                "min" => (MidiMathFn::Min, 2),
                "max" => (MidiMathFn::Max, 2),
                "pow" => (MidiMathFn::Pow, 2),
                _ => {
                    self.error(
                        call.span.start,
                        format!("unsupported `Math.{mname}` call in `useMidi`"),
                    );
                    return None;
                }
            };
            let args = self.lower_call_scalar_args(call, arity, out)?;
            return Some(MidiExpr::CallMath(mfn, args));
        }
        self.error(call.span.start, "unsupported function call in `useMidi`");
        None
    }

    fn lower_call_scalar_args(
        &mut self,
        call: &'a CallExpression<'a>,
        arity: usize,
        out: &mut Vec<MidiStmt>,
    ) -> Option<Vec<MidiExpr>> {
        if call.arguments.len() != arity {
            self.error(
                call.span.start,
                format!("expected {arity} argument(s), got {}", call.arguments.len()),
            );
            return None;
        }
        let mut args = Vec::with_capacity(arity);
        for arg in &call.arguments {
            let Some(e) = arg.as_expression() else {
                self.error(arg.span().start, "spread arguments are not supported");
                return None;
            };
            args.push(self.lower_scalar(e, out)?);
        }
        Some(args)
    }

    fn inline_helper_call(
        &mut self,
        target: DspTarget<'a>,
        call: &'a CallExpression<'a>,
        out: &mut Vec<MidiStmt>,
        scalar_dst: Option<usize>,
    ) {
        if self.call_depth >= MAX_MIDI_CALL_DEPTH {
            self.error(
                call.span.start,
                "maximum helper call depth exceeded in `useMidi` (recursion is not supported)",
            );
            return;
        }
        let mut arg_vals = Vec::with_capacity(call.arguments.len());
        for arg in &call.arguments {
            let Some(e) = arg.as_expression() else {
                self.error(arg.span().start, "spread arguments are not supported");
                return;
            };
            let Some(v) = self.eval_value(e, out) else {
                return;
            };
            arg_vals.push(v);
        }

        let (tmod, params, body_stmts, arrow_expr) = match target {
            DspTarget::Func(m, f, _) | DspTarget::FuncExpr(m, f, _) => {
                let stmts = f.body.as_ref().map(|b| b.statements.as_slice());
                (m, &f.params, stmts, None)
            }
            DspTarget::Arrow(m, af, _) => match &af.body {
                ArrowFunctionBody::FunctionBody(b) => {
                    (m, &af.params, Some(b.statements.as_slice()), None)
                }
                other => (m, &af.params, None, other.as_expression()),
            },
        };

        let saved_mod = self.module;
        self.module = tmod;
        self.call_depth += 1;
        self.push_scope();
        for (idx, param) in params.items.iter().enumerate() {
            let val = arg_vals.get(idx).cloned().unwrap_or(MidiVal::Undefined);
            self.bind_pattern(&param.pattern, val, false, out);
        }
        if let Some(expr) = arrow_expr {
            if let Some(dst) = scalar_dst {
                if let Some(sc) = self.lower_scalar(expr, out) {
                    out.push(MidiStmt::AssignLocal(dst, sc));
                }
            } else {
                self.lower_return_expr(expr, out);
            }
        } else if let Some(stmts) = body_stmts {
            self.lower_stmts(stmts, out, scalar_dst);
        }
        self.pop_scope();
        self.call_depth -= 1;
        self.module = saved_mod;
    }

    fn bind_pattern(
        &mut self,
        pat: &'a BindingPattern<'a>,
        val: MidiVal<'a>,
        is_mutable: bool,
        out: &mut Vec<MidiStmt>,
    ) {
        match pat {
            BindingPattern::BindingIdentifier(id) => {
                let name = id.name.to_string();
                if is_mutable {
                    match val {
                        MidiVal::Scalar(e) => {
                            let slot = self.alloc_scalar_local();
                            out.push(MidiStmt::AssignLocal(slot, e));
                            if let Some(m) = self.mutable_scalars.last_mut() {
                                m.insert(name.clone(), slot);
                            }
                            self.define(name, MidiVal::Scalar(MidiExpr::Local(slot)));
                        }
                        MidiVal::Event(ev_id) => {
                            let slot = self.alloc_event_local();
                            out.push(MidiStmt::AssignEvent(slot, MidiEventValue::Var(ev_id)));
                            if let Some(m) = self.mutable_events.last_mut() {
                                m.insert(name.clone(), slot);
                            }
                            self.define(name, MidiVal::Event(slot));
                        }
                        other => self.define(name, other),
                    }
                } else {
                    // For `const` scalars that are non-trivial, hoist into a scalar local slot
                    // so we evaluate once and avoid code duplication.
                    match val {
                        MidiVal::Scalar(
                            MidiExpr::Num(_)
                            | MidiExpr::Bool(_)
                            | MidiExpr::Local(_)
                            | MidiExpr::Slider(_),
                        ) => self.define(name, val),
                        MidiVal::Scalar(e) => {
                            let slot = self.alloc_scalar_local();
                            out.push(MidiStmt::AssignLocal(slot, e));
                            self.define(name, MidiVal::Scalar(MidiExpr::Local(slot)));
                        }
                        other => self.define(name, other),
                    }
                }
            }
            BindingPattern::ObjectPattern(obj) => {
                for prop in &obj.properties {
                    let key = match &prop.key {
                        PropertyKey::StaticIdentifier(id) if !prop.computed => id.name.as_str(),
                        PropertyKey::StringLiteral(s) => s.value.as_str(),
                        _ => {
                            self.error(
                                prop.span.start,
                                "computed destructuring keys are not supported in `useMidi`",
                            );
                            continue;
                        }
                    };
                    let prop_val = match &val {
                        MidiVal::ParamObj(map) => {
                            map.get(key).cloned().unwrap_or(MidiVal::Undefined)
                        }
                        MidiVal::Event(ev_id) => {
                            if let Some(f) = MidiEventField::from_name(key) {
                                MidiVal::Scalar(MidiExpr::EventField(*ev_id, f))
                            } else {
                                self.error(
                                    prop.span.start,
                                    format!("cannot destructure `{key}` from `MidiEvent`"),
                                );
                                continue;
                            }
                        }
                        _ => MidiVal::Undefined,
                    };
                    self.bind_pattern(&prop.value, prop_val, is_mutable, out);
                }
            }
            BindingPattern::AssignmentPattern(ap) => {
                let effective = match val {
                    MidiVal::Undefined => self.eval_value(&ap.right, out).unwrap_or(MidiVal::Undefined),
                    other => other,
                };
                self.bind_pattern(&ap.left, effective, is_mutable, out);
            }
            _ => {
                self.error(pat.span().start, "unsupported binding pattern in `useMidi`");
            }
        }
    }

    fn lower_stmts(
        &mut self,
        stmts: &'a [Statement<'a>],
        out: &mut Vec<MidiStmt>,
        scalar_return_dst: Option<usize>,
    ) {
        for stmt in stmts {
            self.lower_stmt(stmt, out, scalar_return_dst);
        }
    }

    fn lower_stmt(
        &mut self,
        stmt: &'a Statement<'a>,
        out: &mut Vec<MidiStmt>,
        scalar_return_dst: Option<usize>,
    ) {
        match stmt {
            Statement::EmptyStatement(_) => {}
            Statement::BlockStatement(blk) => {
                self.push_scope();
                self.lower_stmts(&blk.body, out, scalar_return_dst);
                self.pop_scope();
            }
            Statement::VariableDeclaration(vd) => {
                let is_mutable = vd.kind != VariableDeclarationKind::Const;
                for decl in &vd.declarations {
                    let val = match &decl.init {
                        Some(init) => match self.eval_value(init, out) {
                            Some(v) => v,
                            None => continue,
                        },
                        None => MidiVal::Undefined,
                    };
                    self.bind_pattern(&decl.id, val, is_mutable, out);
                }
            }
            Statement::ExpressionStatement(es) => {
                if let Expression::AssignmentExpression(assign) = strip_ts(&es.expression) {
                    if let AssignmentTarget::AssignmentTargetIdentifier(id) = &assign.left {
                        let name = id.name.as_str();
                        if let Some(slot) = self.lookup_mutable_scalar(name) {
                            let Some(rhs) = self.lower_scalar(&assign.right, out) else {
                                return;
                            };
                            let expr = match assign.operator {
                                AssignmentOperator::Assign => rhs,
                                AssignmentOperator::Addition => MidiExpr::Binary(
                                    MidiBinaryOp::Add,
                                    Box::new(MidiExpr::Local(slot)),
                                    Box::new(rhs),
                                ),
                                AssignmentOperator::Subtraction => MidiExpr::Binary(
                                    MidiBinaryOp::Sub,
                                    Box::new(MidiExpr::Local(slot)),
                                    Box::new(rhs),
                                ),
                                AssignmentOperator::Multiplication => MidiExpr::Binary(
                                    MidiBinaryOp::Mul,
                                    Box::new(MidiExpr::Local(slot)),
                                    Box::new(rhs),
                                ),
                                AssignmentOperator::Division => MidiExpr::Binary(
                                    MidiBinaryOp::Div,
                                    Box::new(MidiExpr::Local(slot)),
                                    Box::new(rhs),
                                ),
                                _ => {
                                    self.error(
                                        assign.span.start,
                                        "unsupported compound assignment operator in `useMidi`",
                                    );
                                    return;
                                }
                            };
                            out.push(MidiStmt::AssignLocal(slot, expr));
                            return;
                        }
                        if let Some(slot) = self.lookup_mutable_event(name)
                            && assign.operator == AssignmentOperator::Assign
                        {
                            if let Some(ev) = self.lower_event_value(&assign.right, out) {
                                out.push(MidiStmt::AssignEvent(slot, ev));
                            }
                            return;
                        }
                    }
                    self.error(
                        assign.span.start,
                        "cannot assign to immutable or external binding in `useMidi`",
                    );
                    return;
                }
                // Check for forbidden DSP/UI calls used as bare statements.
                if let Expression::CallExpression(call) = strip_ts(&es.expression)
                    && let Expression::Identifier(id) = strip_ts(&call.callee)
                    && FORBIDDEN_IN_MIDI.contains(&id.name.as_str())
                {
                    self.error_code(
                        call.span,
                        "midi-unsupported-primitive",
                        format!(
                            "`{}` is a DSP/UI primitive and cannot be called inside `useMidi`",
                            id.name
                        ),
                    );
                }
            }
            Statement::IfStatement(ifs) => {
                let Some(cond) = self.lower_scalar(&ifs.test, out) else {
                    return;
                };
                let mut then_branch = Vec::new();
                self.push_scope();
                self.lower_stmt(&ifs.consequent, &mut then_branch, scalar_return_dst);
                self.pop_scope();
                let mut else_branch = Vec::new();
                if let Some(alt) = &ifs.alternate {
                    self.push_scope();
                    self.lower_stmt(alt, &mut else_branch, scalar_return_dst);
                    self.pop_scope();
                }
                out.push(MidiStmt::If {
                    cond,
                    then_branch,
                    else_branch,
                });
            }
            Statement::SwitchStatement(sw) => {
                self.lower_switch(sw, out, scalar_return_dst);
            }
            Statement::ReturnStatement(ret) => {
                if let Some(dst) = scalar_return_dst {
                    match &ret.argument {
                        Some(arg) => {
                            if let Some(sc) = self.lower_scalar(arg, out) {
                                out.push(MidiStmt::AssignLocal(dst, sc));
                            }
                        }
                        None => out.push(MidiStmt::AssignLocal(dst, MidiExpr::Num(0.0))),
                    }
                } else {
                    match &ret.argument {
                        Some(arg) => self.lower_return_expr(arg, out),
                        None => out.push(MidiStmt::EmitAndReturn(Vec::new())),
                    }
                }
            }
            Statement::BreakStatement(_) => {}
            Statement::ForStatement(_)
            | Statement::WhileStatement(_)
            | Statement::DoWhileStatement(_)
            | Statement::ForInStatement(_)
            | Statement::ForOfStatement(_) => {
                self.error_code(
                    stmt.span(),
                    "midi-loop-not-supported",
                    "loops are not supported inside `useMidi`; emit a bounded array of up to 8 events instead",
                );
            }
            _ => {
                self.error(stmt.span().start, "unsupported statement in `useMidi`");
            }
        }
    }

    fn lower_switch(
        &mut self,
        sw: &'a SwitchStatement<'a>,
        out: &mut Vec<MidiStmt>,
        scalar_return_dst: Option<usize>,
    ) {
        enum Discrim {
            EventKind(usize),
            EventFormat(usize),
            Scalar(usize),
        }
        let disc = strip_ts(&sw.discriminant);
        let discrim = if let Expression::StaticMemberExpression(mem) = disc {
            let prop = mem.property.name.as_str();
            if prop == "kind" {
                if let Some(MidiVal::Event(ev_id)) = self.eval_value(&mem.object, out) {
                    Discrim::EventKind(ev_id)
                } else {
                    return;
                }
            } else if prop == "format" {
                if let Some(MidiVal::Event(ev_id)) = self.eval_value(&mem.object, out) {
                    Discrim::EventFormat(ev_id)
                } else {
                    return;
                }
            } else if let Some(sc) = self.lower_scalar(disc, out) {
                let slot = self.alloc_scalar_local();
                out.push(MidiStmt::AssignLocal(slot, sc));
                Discrim::Scalar(slot)
            } else {
                return;
            }
        } else if let Some(sc) = self.lower_scalar(disc, out) {
            let slot = self.alloc_scalar_local();
            out.push(MidiStmt::AssignLocal(slot, sc));
            Discrim::Scalar(slot)
        } else {
            return;
        };

        // Group fallthrough cases (`case A: case B: body`) into `(Option<MidiExpr>, &[Statement])`.
        let mut arms: Vec<(Option<MidiExpr>, &'a [Statement<'a>])> = Vec::new();
        let mut pending_cond: Option<MidiExpr> = None;
        let mut has_default_pending = false;
        for case in &sw.cases {
            if let Some(test_expr) = &case.test {
                let test_cond = match discrim {
                    Discrim::EventKind(ev_id) => {
                        let Expression::StringLiteral(s) = strip_ts(test_expr) else {
                            self.error(
                                test_expr.span().start,
                                "switch on `ev.kind` requires string literal cases",
                            );
                            return;
                        };
                        let Some(tag) = MidiKindTag::from_name(s.value.as_str()) else {
                            self.error(
                                test_expr.span().start,
                                format!("unknown `MidiEvent.kind` case `{}`", s.value),
                            );
                            return;
                        };
                        MidiExpr::IsKind(ev_id, tag)
                    }
                    Discrim::EventFormat(ev_id) => {
                        let Expression::StringLiteral(s) = strip_ts(test_expr) else {
                            self.error(
                                test_expr.span().start,
                                "switch on `ev.format` requires string literal cases",
                            );
                            return;
                        };
                        let Some(tag) = MidiFormatTag::from_name(s.value.as_str()) else {
                            self.error(
                                test_expr.span().start,
                                format!("unknown `MidiOtherEvent.format` case `{}`", s.value),
                            );
                            return;
                        };
                        MidiExpr::IsFormat(ev_id, tag)
                    }
                    Discrim::Scalar(slot) => {
                        let Some(rhs) = self.lower_scalar(test_expr, out) else {
                            return;
                        };
                        MidiExpr::Binary(
                            MidiBinaryOp::Eq,
                            Box::new(MidiExpr::Local(slot)),
                            Box::new(rhs),
                        )
                    }
                };
                pending_cond = Some(match pending_cond {
                    Some(prev) => {
                        MidiExpr::Binary(MidiBinaryOp::Or, Box::new(prev), Box::new(test_cond))
                    }
                    None => test_cond,
                });
            } else {
                has_default_pending = true;
            }
            if !case.consequent.is_empty() {
                let cond = if has_default_pending {
                    None
                } else {
                    pending_cond.take()
                };
                has_default_pending = false;
                pending_cond = None;
                arms.push((cond, case.consequent.as_slice()));
            }
        }

        // Build nested `If` chain from back to front.
        let mut current_else: Vec<MidiStmt> = Vec::new();
        for (cond_opt, stmts) in arms.into_iter().rev() {
            let mut branch = Vec::new();
            self.push_scope();
            self.lower_stmts(stmts, &mut branch, scalar_return_dst);
            self.pop_scope();
            if let Some(cond) = cond_opt {
                let next = vec![MidiStmt::If {
                    cond,
                    then_branch: branch,
                    else_branch: current_else,
                }];
                current_else = next;
            } else {
                current_else = branch;
            }
        }
        out.extend(current_else);
    }
}

fn strip_ts<'a>(mut expr: &'a Expression<'a>) -> &'a Expression<'a> {
    loop {
        match expr {
            Expression::ParenthesizedExpression(p) => expr = &p.expression,
            Expression::TSAsExpression(a) => expr = &a.expression,
            Expression::TSSatisfiesExpression(s) => expr = &s.expression,
            Expression::TSNonNullExpression(n) => expr = &n.expression,
            Expression::TSTypeAssertion(t) => expr = &t.expression,
            _ => return expr,
        }
    }
}

/// Lowers `useMidi(processFn, params?)` into a [`FunctionalMidiProgram`].
#[allow(clippy::too_many_arguments)]
pub fn eval_midi_process_expr<'m, 'a>(
    modules: &'a [ParsedModule<'a>],
    _program: &'m Program,
    module_idx: usize,
    proc_expr: &'a Expression<'a>,
    ui_env: HashMap<String, CapturedUiVal<'a>>,
    params_bindings: Option<Vec<(String, Span, DspParamBinding)>>,
    diags: &'m mut Vec<Diagnostic>,
) -> Option<FunctionalMidiProgram> {
    let span = proc_expr.span();
    let mut lowerer = MidiLowerer {
        modules,
        module: module_idx,
        diags,
        num_scalar_locals: 0,
        num_event_locals: 1, // slot 0 = incoming event
        scopes: Vec::new(),
        mutable_scalars: Vec::new(),
        mutable_events: Vec::new(),
        call_depth: 0,
        had_error: false,
    };

    // Resolve `proc_expr` to a callable target.
    let stripped = strip_ts(proc_expr);
    let target = match stripped {
        Expression::ArrowFunctionExpression(af) => DspTarget::Arrow(module_idx, af, af.span),
        Expression::FunctionExpression(fe) => DspTarget::FuncExpr(module_idx, fe, fe.span),
        Expression::Identifier(id) => {
            let name = id.name.as_str();
            if let Some(captured) = ui_env.get(name) {
                match captured {
                    CapturedUiVal::DspFn(t) => *t,
                    CapturedUiVal::BoundDspFn(bc) => match bc.kind {
                        BoundDspKind::Target(t) => t,
                        BoundDspKind::Expr(_, _, s) => {
                            lowerer.error(
                                s.start,
                                "`useMidi` processor must be a pure function `(event, params?) => MidiTransformResult`",
                            );
                            return None;
                        }
                    },
                    CapturedUiVal::ForbiddenUiState { name, reason } => {
                        lowerer.error_code(
                            id.span,
                            "midi-ui-state",
                            format!("cannot pass UI state `{name}` as `useMidi` processor ({reason})"),
                        );
                        return None;
                    }
                    _ => {
                        lowerer.error(
                            id.span.start,
                            format!("`{name}` is not a callable MIDI processor function"),
                        );
                        return None;
                    }
                }
            } else if let Some(t) = lowerer.resolve_module_fn(module_idx, name) {
                t
            } else {
                lowerer.error(
                    id.span.start,
                    format!("unresolved MIDI processor function `{name}`"),
                );
                return None;
            }
        }
        _ => {
            lowerer.error(
                span.start,
                "`useMidi` expects a function identifier or arrow/function expression",
            );
            return None;
        }
    };

    let (target_mod, target_span, params, body_stmts, arrow_expr) = match target {
        DspTarget::Func(m, f, s) | DspTarget::FuncExpr(m, f, s) => {
            (m, s, &f.params, f.body.as_ref().map(|b| b.statements.as_slice()), None)
        }
        DspTarget::Arrow(m, af, s) => match &af.body {
            ArrowFunctionBody::FunctionBody(b) => {
                (m, s, &af.params, Some(b.statements.as_slice()), None)
            }
            other => (m, s, &af.params, None, other.as_expression()),
        },
    };

    if params.items.is_empty() || params.items.len() > 2 {
        lowerer.error(
            target_span.start,
            "`useMidi` processor function must take 1 or 2 parameters: `(event, params?)`",
        );
        return None;
    }

    // Build root scope from captured UI env (when target is an inline closure in the UI component).
    lowerer.push_scope();
    if target_mod == module_idx {
        let ui_entries: Vec<(String, CapturedUiVal<'a>)> = ui_env.into_iter().collect();
        for (k, v) in ui_entries {
            let mv = lowerer.convert_captured_ui(&v, target_span);
            lowerer.define(k, mv);
        }
    }

    lowerer.module = target_mod;
    let mut body = Vec::new();
    lowerer.push_scope();

    // Bind 1st parameter (`event` -> slot 0).
    lowerer.bind_pattern(&params.items[0].pattern, MidiVal::Event(0), false, &mut body);

    // Bind optional 2nd parameter (`params`).
    if let Some(p_param) = params.items.get(1) {
        let mut pmap = HashMap::new();
        if let Some(bindings) = params_bindings {
            for (k, kspan, b) in bindings {
                match b {
                    DspParamBinding::Slider(idx) => {
                        pmap.insert(k, MidiVal::Scalar(MidiExpr::Slider(idx)));
                    }
                    DspParamBinding::Const(v) => {
                        pmap.insert(k, MidiVal::Scalar(MidiExpr::Num(v)));
                    }
                    DspParamBinding::AudioAsset(_) => {
                        lowerer.error(
                            kspan.start,
                            "audio assets are not supported in `useMidi` params",
                        );
                        return None;
                    }
                }
            }
        }
        lowerer.bind_pattern(&p_param.pattern, MidiVal::ParamObj(pmap), false, &mut body);
    }

    if let Some(expr) = arrow_expr {
        lowerer.lower_return_expr(expr, &mut body);
    } else if let Some(stmts) = body_stmts {
        lowerer.lower_stmts(stmts, &mut body, None);
    }

    lowerer.pop_scope();
    lowerer.pop_scope();

    if lowerer.had_error {
        return None;
    }

    let (line, column) = modules[target_mod]
        .lines
        .line_col(modules[target_mod].source, target_span.start);
    Some(FunctionalMidiProgram {
        midi_loc: Loc {
            module: target_mod,
            line,
            column,
        },
        midi_span: (target_mod, target_span.start, target_span.end),
        num_scalar_locals: lowerer.num_scalar_locals,
        num_event_locals: lowerer.num_event_locals,
        jsfx_mem_base: 0,
        body,
    })
}
