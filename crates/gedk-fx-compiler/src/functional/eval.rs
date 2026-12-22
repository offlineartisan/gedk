//! Functional DSP frontend detection, imperative interop guard, and bounded compile-time evaluator.
//!
//! Lowers `dsp` entry points and their reachable pure helpers directly into a raw unhashed,
//! unnormalized [`SignalGraph`] before imperative body lowering runs.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use oxc_ast::ast::*;
use oxc_span::{GetSpan, Span};

use crate::builtins::MAX_MEMORY_LIMIT;
use crate::ir::{Loc, Program};
use crate::modules::ParsedModule;
use crate::{Diagnostic, RelatedLocation, Severity};

use super::{
    BinaryOp, FftWindow, HostVar, MAX_BUS_CHANNELS, MAX_POLY_VOICES, MathFn1, MathFn2, MidiSignal,
    RdTableDef, RecGroup, RecGroupId, SigId, SigNode, SignalGraph, UnaryOp, VoiceMidiField,
    eval_binary, eval_math1, eval_math2, eval_unary, truthy,
};

const MAX_EVAL_STEPS: usize = 500_000;
const MAX_GRAPH_NODES: usize = 100_000;
const MAX_CALL_DEPTH: usize = 64;
const MAX_RDTABLE_SIZE: usize = 4 * 1024 * 1024;
const MAX_DELAY_SAMPLES_HARD: usize = 4 * 1024 * 1024;

/// Functional-only global primitive function names (rejected when reachable from imperative hooks).
const FUNCTIONAL_ONLY_PRIMITIVES: &[&str] = &[
    "bus",
    "z1",
    "delay",
    "feedback",
    "rdtable",
    "audioTable",
    "select",
    "ringBuffer",
    "indexedBuffer",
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
];

const IMPERATIVE_HOOKS: &[&str] = &["init", "slider", "block", "sample", "serialize"];

/// Exported `render` entry point found in the entry module.
#[derive(Clone, Copy)]
pub enum RenderExport<'m, 'a> {
    Func(&'m Function<'a>, Span, Span),
    Arrow(&'m ArrowFunctionExpression<'a>, Span, Span),
    FuncExpr(&'m Function<'a>, Span, Span),
}

impl<'m, 'a> RenderExport<'m, 'a> {
    pub fn decl_span(&self) -> Span {
        match *self {
            Self::Func(_, s, _) | Self::Arrow(_, s, _) | Self::FuncExpr(_, s, _) => s,
        }
    }

    pub fn name_span(&self) -> Span {
        match *self {
            Self::Func(_, _, s) | Self::Arrow(_, _, s) | Self::FuncExpr(_, _, s) => s,
        }
    }
}

/// A DSP callable resolved from `<Dsp process={...}>`.
#[derive(Clone, Copy)]
pub enum DspTarget<'a> {
    Func(usize, &'a Function<'a>, Span),
    Arrow(usize, &'a ArrowFunctionExpression<'a>, Span),
    FuncExpr(usize, &'a Function<'a>, Span),
}

/// AST payload for a UI-captured DSP closure or deferred DSP expression.
#[derive(Clone, Copy)]
pub enum BoundDspKind<'a> {
    Target(DspTarget<'a>),
    Expr(usize, &'a Expression<'a>, Span),
}

/// A DSP closure or expression captured from an immutable lexical UI scope.
#[derive(Clone)]
pub struct BoundDspClosure<'a> {
    pub module: usize,
    pub kind: BoundDspKind<'a>,
    pub env: HashMap<String, CapturedUiVal<'a>>,
}

/// An immutable UI-scope value snapshotted for audio-safe DSP evaluation.
#[derive(Clone)]
pub enum CapturedUiVal<'a> {
    /// `useParam` handle (`0`-based index into `program.sliders`). Requires `.value` in DSP.
    Param(usize),
    /// Direct `param.value` alias (`0`-based index into `program.sliders`). Directly a `Signal`.
    ParamValue(usize),
    /// `useAudioAsset` handle (`0`-based index into `program.audio_assets`).
    AudioAsset(usize),
    /// Compile-time constant number or boolean.
    Const(f64),
    /// Compile-time constant string.
    Str(String),
    /// Omitted / `undefined` value.
    Undefined,
    /// Module-level functional DSP callable.
    DspFn(DspTarget<'a>),
    /// UI-captured DSP closure or deferred DSP expression.
    BoundDspFn(Rc<BoundDspClosure<'a>>),
    /// Static object (e.g. custom hook return object `{ cutoff, stage, withMod, process }`).
    Object(Vec<(String, CapturedUiVal<'a>)>),
    /// Mutable `let`, `useState`, `useRef`, `StateSetter`, `SubscribedScalar`, or runtime UI value.
    ForbiddenUiState { name: String, reason: String },
}

/// One validated parameter binding passed via `<Dsp params={{ key: value }}>`.
#[derive(Debug, Clone)]
pub enum DspParamBinding {
    /// 0-based index into `program.sliders`.
    Slider(usize),
    /// 0-based index into `program.audio_assets`.
    AudioAsset(usize),
    /// Compile-time constant number.
    Const(f64),
}

/// A signal published by a functional DSP function in `{ output, signals }`.
#[derive(Debug, Clone)]
pub enum PublishedSignal {
    Scalar {
        sig: SigId,
        module: usize,
        span: Span,
    },
    Ring {
        sig: SigId,
        length: u64,
        module: usize,
        span: Span,
    },
    Indexed {
        length: u64,
        index: SigId,
        sig: SigId,
        module: usize,
        span: Span,
    },
    FftMagnitude {
        signal: SigId,
        size: usize,
        hop: usize,
        window: FftWindow,
        smoothing: SigId,
        db: bool,
        floor: f64,
        module: usize,
        span: Span,
    },
}

/// Result of evaluating `<Dsp process={...} params={...}>` before `subscribe(...)` taps are attached.
pub struct EvalDspResult {
    pub num_inputs: usize,
    pub num_outputs: usize,
    pub dsp_loc: Loc,
    pub dsp_span: (usize, u32, u32),
    pub graph: SignalGraph,
    pub published_signals: Vec<(String, PublishedSignal)>,
}

/// Returns `true` if the entry module exports a declarative `render` function.
pub fn has_declarative_render_entry(modules: &[ParsedModule<'_>]) -> bool {
    let Some(entry) = modules.last() else {
        return false;
    };
    find_exported_render_in_module(entry).is_some()
}

/// Returns the span of a standalone exported `dsp` in `m`, if any.
pub fn find_exported_dsp_span(m: &ParsedModule<'_>) -> Option<Span> {
    find_exported_named_fn(m, "dsp").map(|e| e.decl_span())
}

/// Finds an exported `render` function (`export function render()`, `export const render = ...`,
/// or `export { render }` / `export { local as render }`) in `m`.
pub fn find_exported_render_in_module<'m, 'a>(
    m: &'m ParsedModule<'a>,
) -> Option<RenderExport<'m, 'a>> {
    find_exported_named_fn(m, "render")
}

/// Checks that a declarative `render()` entry module does not also export `gfx` or imperative hooks.
/// Returns `true` if any mixing error was reported.
pub fn check_render_mode_boundaries(
    modules: &[ParsedModule<'_>],
    diags: &mut Vec<Diagnostic>,
) -> bool {
    let Some(entry_idx) = modules.len().checked_sub(1) else {
        return false;
    };
    let entry = &modules[entry_idx];
    let mut had_error = false;
    let mut check_name = |ename: &str, span: Span| {
        if ename == "gfx" {
            push_error(
                modules,
                diags,
                entry_idx,
                span,
                "retired-section-hook",
                "`gfx()` has been removed; `gedk build` entries have no panel, and a device's panel is a Rust gedk view in `<entry>.panel.rs`".to_string(),
                &[],
            );
            had_error = true;
        } else if ename == "serialize" {
            push_error(
                modules,
                diags,
                entry_idx,
                span,
                "retired-section-hook",
                "`serialize()` has been removed; store non-automatable UI state with `usePersistedState(key, initial)` from `\"gedk/std\"`".to_string(),
                &[],
            );
            had_error = true;
        } else if IMPERATIVE_HOOKS.contains(&ename) {
            push_error(
                modules,
                diags,
                entry_idx,
                span,
                "retired-section-hook",
                format!(
                    "imperative section hook `{ename}()` has been removed; bind pure functional DSP with `useDsp(processFn, params)` or MIDI with `useMidi(midiFn, params)` inside a `createPlugin(...)` component"
                ),
                &[],
            );
            had_error = true;
        }
    };
    for stmt in &entry.program.body {
        match stmt {
            Statement::ExportDeclaration(e) => match &e.declaration {
                Declaration::FunctionDeclaration(f) => {
                    if let Some(id) = &f.id {
                        check_name(id.name.as_str(), f.span);
                    }
                }
                Declaration::VariableDeclaration(v) => {
                    for d in &v.declarations {
                        if let BindingPattern::BindingIdentifier(id) = &d.id {
                            check_name(id.name.as_str(), d.span);
                        }
                    }
                }
                _ => {}
            },
            Statement::ExportNamedDeclaration(e) => {
                for spec in &e.specifiers {
                    check_name(export_name_str(&spec.exported), spec.span);
                }
            }
            _ => {}
        }
    }
    had_error
}

/// Returns `true` if a function declaration in a shared module uses functional-only type
/// signatures (e.g. `Signal`, `SignalBus<...>`) or returns an arrow function (higher-order stage
/// factory), or is a custom UI hook (`use[A-Z]*`), so imperative effects importing pure helpers
/// from the same shared module don't fail on it.
pub fn is_functional_signature_or_factory(func: &Function<'_>) -> bool {
    let empty = HashSet::new();
    is_functional_signature_or_factory_with_bindings(func, &empty, &empty, &empty)
}

/// Like [`is_functional_signature_or_factory`], but also consults resolved module import bindings
/// (`prim_aliases` for aliased functional primitives such as `import { z1 as unitDelay } from "gedk/core"`,
/// `host_aliases` for aliased `host`, and `module_shadowed` for non-primitive bindings shadowing bare
/// primitive names) while respecting lexical parameter and local variable shadowing inside `func`.
pub fn is_functional_signature_or_factory_with_bindings(
    func: &Function<'_>,
    prim_aliases: &HashSet<String>,
    host_aliases: &HashSet<String>,
    module_shadowed: &HashSet<String>,
) -> bool {
    if let Some(id) = &func.id {
        let name = id.name.as_str();
        if name.starts_with("use")
            && name.as_bytes().get(3).is_some_and(u8::is_ascii_uppercase)
        {
            return true;
        }
    }
    if func.params.rest.is_some() {
        return true;
    }
    let mut shadowed = HashSet::new();
    // Check parameter or return type annotations for functional types, and collect parameter bindings.
    for param in &func.params.items {
        if let Some(ta) = &param.type_annotation
            && ts_type_mentions_functional(&ta.type_annotation)
        {
            return true;
        }
        if !matches!(param.pattern, BindingPattern::BindingIdentifier(_)) {
            return true;
        }
        collect_pattern_binding_names(&param.pattern, &mut shadowed);
    }
    if let Some(rt) = &func.return_type
        && ts_type_mentions_functional(&rt.type_annotation)
    {
        return true;
    }
    if func.type_parameters.is_some() {
        return true;
    }
    let ctx = FunctionalClassifierCtx {
        prim_aliases,
        host_aliases,
        module_shadowed,
    };
    if let Some(body) = &func.body {
        for stmt in &body.statements {
            if let Statement::ReturnStatement(ret) = stmt
                && let Some(arg) = &ret.argument
                && matches!(
                    arg,
                    Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_)
                )
            {
                return true;
            }
            if stmt_mentions_functional_primitive(stmt, &ctx, &mut shadowed) {
                return true;
            }
        }
    }
    false
}

struct FunctionalClassifierCtx<'s> {
    prim_aliases: &'s HashSet<String>,
    host_aliases: &'s HashSet<String>,
    module_shadowed: &'s HashSet<String>,
}

fn collect_pattern_binding_names(pat: &BindingPattern<'_>, out: &mut HashSet<String>) {
    match pat {
        BindingPattern::BindingIdentifier(id) => {
            out.insert(id.name.as_str().to_string());
        }
        BindingPattern::ObjectPattern(obj) => {
            for p in &obj.properties {
                collect_pattern_binding_names(&p.value, out);
            }
            if let Some(rest) = &obj.rest {
                collect_pattern_binding_names(&rest.argument, out);
            }
        }
        BindingPattern::ArrayPattern(arr) => {
            for elem in arr.elements.iter().flatten() {
                collect_pattern_binding_names(elem, out);
            }
            if let Some(rest) = &arr.rest {
                collect_pattern_binding_names(&rest.argument, out);
            }
        }
        BindingPattern::AssignmentPattern(assign) => {
            collect_pattern_binding_names(&assign.left, out);
        }
    }
}

fn stmt_mentions_functional_primitive(
    stmt: &Statement<'_>,
    ctx: &FunctionalClassifierCtx<'_>,
    shadowed: &mut HashSet<String>,
) -> bool {
    match stmt {
        Statement::BlockStatement(b) => {
            let mut inner = shadowed.clone();
            b.body
                .iter()
                .any(|s| stmt_mentions_functional_primitive(s, ctx, &mut inner))
        }
        Statement::ReturnStatement(r) => r
            .argument
            .as_ref()
            .is_some_and(|e| expr_mentions_functional_primitive(e, ctx, shadowed)),
        Statement::ExpressionStatement(e) => {
            expr_mentions_functional_primitive(&e.expression, ctx, shadowed)
        }
        Statement::VariableDeclaration(v) => {
            for d in &v.declarations {
                if d.init
                    .as_ref()
                    .is_some_and(|e| expr_mentions_functional_primitive(e, ctx, shadowed))
                {
                    return true;
                }
                collect_pattern_binding_names(&d.id, shadowed);
            }
            false
        }
        Statement::FunctionDeclaration(f) => {
            if let Some(id) = &f.id {
                shadowed.insert(id.name.as_str().to_string());
            }
            false
        }
        Statement::IfStatement(i) => {
            if expr_mentions_functional_primitive(&i.test, ctx, shadowed) {
                return true;
            }
            let mut cons_shadowed = shadowed.clone();
            if stmt_mentions_functional_primitive(&i.consequent, ctx, &mut cons_shadowed) {
                return true;
            }
            if let Some(alt) = &i.alternate {
                let mut alt_shadowed = shadowed.clone();
                if stmt_mentions_functional_primitive(alt, ctx, &mut alt_shadowed) {
                    return true;
                }
            }
            false
        }
        Statement::ForStatement(f) => {
            let mut loop_shadowed = shadowed.clone();
            if let Some(init) = &f.init {
                match init {
                    ForStatementInit::VariableDeclaration(v) => {
                        for d in &v.declarations {
                            if d.init.as_ref().is_some_and(|e| {
                                expr_mentions_functional_primitive(e, ctx, &loop_shadowed)
                            }) {
                                return true;
                            }
                            collect_pattern_binding_names(&d.id, &mut loop_shadowed);
                        }
                    }
                    _ => {
                        if let Some(e) = init.as_expression()
                            && expr_mentions_functional_primitive(e, ctx, &loop_shadowed)
                        {
                            return true;
                        }
                    }
                }
            }
            f.test
                .as_ref()
                .is_some_and(|e| expr_mentions_functional_primitive(e, ctx, &loop_shadowed))
                || f.update
                    .as_ref()
                    .is_some_and(|e| expr_mentions_functional_primitive(e, ctx, &loop_shadowed))
                || stmt_mentions_functional_primitive(&f.body, ctx, &mut loop_shadowed)
        }
        Statement::WhileStatement(w) => {
            if expr_mentions_functional_primitive(&w.test, ctx, shadowed) {
                return true;
            }
            let mut body_shadowed = shadowed.clone();
            stmt_mentions_functional_primitive(&w.body, ctx, &mut body_shadowed)
        }
        _ => false,
    }
}

fn expr_mentions_functional_primitive(
    expr: &Expression<'_>,
    ctx: &FunctionalClassifierCtx<'_>,
    shadowed: &HashSet<String>,
) -> bool {
    match strip_ts_expr(expr) {
        Expression::CallExpression(c) => {
            if let Expression::Identifier(id) = strip_ts_expr(&c.callee) {
                let name = id.name.as_str();
                if !shadowed.contains(name)
                    && (ctx.prim_aliases.contains(name)
                        || (!ctx.module_shadowed.contains(name)
                            && is_functional_only_primitive(name)))
                {
                    return true;
                }
            }
            expr_mentions_functional_primitive(&c.callee, ctx, shadowed)
                || c.arguments.iter().any(|a| {
                    a.as_expression()
                        .is_some_and(|e| expr_mentions_functional_primitive(e, ctx, shadowed))
                })
        }
        Expression::BinaryExpression(b) => {
            expr_mentions_functional_primitive(&b.left, ctx, shadowed)
                || expr_mentions_functional_primitive(&b.right, ctx, shadowed)
        }
        Expression::LogicalExpression(l) => {
            expr_mentions_functional_primitive(&l.left, ctx, shadowed)
                || expr_mentions_functional_primitive(&l.right, ctx, shadowed)
        }
        Expression::UnaryExpression(u) => {
            expr_mentions_functional_primitive(&u.argument, ctx, shadowed)
        }
        Expression::ConditionalExpression(c) => {
            expr_mentions_functional_primitive(&c.test, ctx, shadowed)
                || expr_mentions_functional_primitive(&c.consequent, ctx, shadowed)
                || expr_mentions_functional_primitive(&c.alternate, ctx, shadowed)
        }
        Expression::ArrayExpression(a) => a.elements.iter().any(|e| {
            e.as_expression()
                .is_some_and(|ex| expr_mentions_functional_primitive(ex, ctx, shadowed))
        }),
        Expression::ObjectExpression(_) => true,
        Expression::StaticMemberExpression(m) => {
            if let Expression::Identifier(id) = strip_ts_expr(&m.object) {
                let name = id.name.as_str();
                if !shadowed.contains(name)
                    && (ctx.host_aliases.contains(name)
                        || (!ctx.module_shadowed.contains(name) && name == "host"))
                {
                    return true;
                }
            }
            expr_mentions_functional_primitive(&m.object, ctx, shadowed)
        }
        Expression::ComputedMemberExpression(m) => {
            expr_mentions_functional_primitive(&m.object, ctx, shadowed)
                || expr_mentions_functional_primitive(&m.expression, ctx, shadowed)
        }
        Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => true,
        _ => false,
    }
}

/// Returns `true` when `name` is a functional-only global primitive.
pub fn is_functional_only_primitive(name: &str) -> bool {
    FUNCTIONAL_ONLY_PRIMITIVES.contains(&name)
}

fn ts_type_mentions_functional(ty: &TSType<'_>) -> bool {
    match ty {
        TSType::TSTypeReference(r) => {
            if let TSTypeName::IdentifierReference(id) = &r.type_name {
                let n = id.name.as_str();
                if matches!(
                    n,
                    "Signal"
                        | "SignalBus"
                        | "SignalChain"
                        | "SignalBuffer"
                        | "SubscribedBuffer"
                        | "AudioAsset"
                        | "AudioAssetOptions"
                        | "FftMagnitudeOptions"
                        | "FftWindow"
                        | "HostContext"
                        | "HostReport"
                        | "MidiBuffer"
                        | "MidiEvent"
                        | "MidiOutBuffer"
                        | "MidiSignals"
                        | "DspStage"
                        | "DspProcessor"
                        | "DspOutput"
                        | "VoiceSignals"
                        | "FilterMod"
                        | "DistortionMod"
                        | "SynthMod"
                        | "Param"
                ) {
                    return true;
                }
            }
            if let Some(args) = &r.type_arguments {
                return args.params.iter().any(ts_type_mentions_functional);
            }
            false
        }
        TSType::TSFunctionType(_) => true,
        TSType::TSTupleType(_) => true,
        TSType::TSTypeLiteral(_) => true,
        TSType::TSParenthesizedType(p) => ts_type_mentions_functional(&p.type_annotation),
        TSType::TSUnionType(u) => u.types.iter().any(ts_type_mentions_functional),
        TSType::TSIntersectionType(i) => i.types.iter().any(ts_type_mentions_functional),
        _ => false,
    }
}

/// Checks if a module-level variable initializer is a functional helper arrow/closure
/// (for skipping imperative lowering on functional modules or unused shared helpers).
pub fn is_functional_var_init(init: &Expression<'_>) -> bool {
    matches!(
        strip_ts_expr(init),
        Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_)
    )
}

fn export_name_str<'a>(name: &'a ModuleExportName<'a>) -> &'a str {
    match name {
        ModuleExportName::IdentifierName(n) => n.name.as_str(),
        ModuleExportName::IdentifierReference(r) => r.name.as_str(),
        ModuleExportName::StringLiteral(s) => s.value.as_str(),
    }
}

fn find_exported_named_fn<'m, 'a>(
    m: &'m ParsedModule<'a>,
    target_export: &str,
) -> Option<RenderExport<'m, 'a>> {
    for stmt in &m.program.body {
        match stmt {
            Statement::ExportDeclaration(e) => {
                if let Some(found) = extract_named_fn_from_decl(&e.declaration, target_export) {
                    return Some(found);
                }
            }
            Statement::ExportNamedDeclaration(e) => {
                for spec in &e.specifiers {
                    if export_name_str(&spec.exported) == target_export {
                        let local = export_name_str(&spec.local);
                        if let Some(found) = find_local_fn_in_module(m, local) {
                            return Some(found);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn find_local_fn_in_module<'m, 'a>(
    m: &'m ParsedModule<'a>,
    target: &str,
) -> Option<RenderExport<'m, 'a>> {
    for stmt in &m.program.body {
        match stmt {
            Statement::FunctionDeclaration(f) => {
                if let Some(id) = &f.id
                    && id.name.as_str() == target
                {
                    return Some(RenderExport::Func(f, f.span, id.span));
                }
            }
            Statement::VariableDeclaration(v) => {
                for d in &v.declarations {
                    if let BindingPattern::BindingIdentifier(id) = &d.id
                        && id.name.as_str() == target
                        && let Some(init) = &d.init
                    {
                        match strip_ts_expr(init) {
                            Expression::ArrowFunctionExpression(a) => {
                                return Some(RenderExport::Arrow(a, d.span, id.span));
                            }
                            Expression::FunctionExpression(f) => {
                                return Some(RenderExport::FuncExpr(f, d.span, id.span));
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_named_fn_from_decl<'m, 'a>(
    decl: &'m Declaration<'a>,
    target: &str,
) -> Option<RenderExport<'m, 'a>> {
    match decl {
        Declaration::FunctionDeclaration(f) => {
            if let Some(id) = &f.id
                && id.name.as_str() == target
            {
                return Some(RenderExport::Func(f, f.span, id.span));
            }
            None
        }
        Declaration::VariableDeclaration(v) => {
            for d in &v.declarations {
                if let BindingPattern::BindingIdentifier(id) = &d.id
                    && id.name.as_str() == target
                    && let Some(init) = &d.init
                {
                    match strip_ts_expr(init) {
                        Expression::ArrowFunctionExpression(a) => {
                            return Some(RenderExport::Arrow(a, d.span, id.span));
                        }
                        Expression::FunctionExpression(f) => {
                            return Some(RenderExport::FuncExpr(f, d.span, id.span));
                        }
                        _ => {}
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn strip_ts_expr<'m, 'a>(mut expr: &'m Expression<'a>) -> &'m Expression<'a> {
    loop {
        match expr {
            Expression::ParenthesizedExpression(p) => expr = &p.expression,
            Expression::TSAsExpression(a) => expr = &a.expression,
            Expression::TSSatisfiesExpression(s) => expr = &s.expression,
            Expression::TSNonNullExpression(n) => expr = &n.expression,
            Expression::TSTypeAssertion(a) => expr = &a.expression,
            _ => return expr,
        }
    }
}

// ---------------------------------------------------------------------------
// Bounded compile-time evaluator for functional `dsp`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum SignalBufferVal {
    Ring {
        signal: SigId,
        length: u64,
    },
    Indexed {
        length: u64,
        index: SigId,
        value: SigId,
    },
    FftMagnitude {
        signal: SigId,
        size: usize,
        hop: usize,
        window: FftWindow,
        smoothing: SigId,
        db: bool,
        floor: f64,
    },
}

#[derive(Clone)]
enum Val<'a> {
    Sig(SigId),
    Bus(Vec<SigId>),
    Tuple(Vec<Val<'a>>),
    Object(Vec<(String, usize, Span, Val<'a>)>),
    SignalBuffer(SignalBufferVal),
    /// Parameter handle from `useParam` (0-based slider index); requires `.value` to read as a `Signal`.
    Param(usize),
    /// Audio asset handle from `useAudioAsset` (0-based index into `program.audio_assets`).
    AudioAsset(usize),
    Closure(Rc<Closure<'a>>),
    /// Deferred UI-captured DSP expression (evaluated on demand when read).
    DeferredExpr(Rc<BoundDspClosure<'a>>),
    /// Immutable compile-time string value (for constant equality/truthiness; rejected in numeric ops).
    Str(String),
    /// Forbidden UI-only or mutable binding captured from `render()` / custom UI hook.
    ForbiddenUiState { name: String, reason: String },
    /// Read-only `host` context object imported from `"gedk/std"`.
    HostContext,
    /// Internal sentinel for invalid non-numeric values (like null) to report clear diagnostics.
    NonNumeric(&'static str),
    Undefined,
}

#[derive(Clone, Copy)]
enum ClosureBody<'a> {
    Func(&'a Function<'a>),
    Arrow(&'a ArrowFunctionExpression<'a>),
}

impl<'a> ClosureBody<'a> {
    fn span(&self) -> Span {
        match *self {
            Self::Func(f) => f.span,
            Self::Arrow(a) => a.span,
        }
    }
}

struct Closure<'a> {
    module: usize,
    name: Option<String>,
    body: ClosureBody<'a>,
    captured: HashMap<String, Binding<'a>>,
}

#[derive(Clone)]
struct Binding<'a> {
    val: Val<'a>,
    #[allow(dead_code)]
    mutable: bool,
    /// True if bound to a module-level `let` variable (forbidden to read/write in `dsp`).
    is_mutable_global: bool,
}

#[derive(Clone, Copy)]
enum ModuleItem<'a> {
    Func(&'a Function<'a>),
    Var(&'a VariableDeclarator<'a>, bool), // (declarator, is_const)
    Class(Span),
}

struct Eval<'a, 'p> {
    modules: &'a [ParsedModule<'a>],
    #[allow(dead_code)]
    program: &'p Program,
    diags: &'p mut Vec<Diagnostic>,
    graph: SignalGraph,
    /// Module-level AST declarations indexed by `(module_idx, name)`.
    module_decls: Vec<HashMap<String, ModuleItem<'a>>>,
    /// Module-level imports `(module_idx, local_name) -> (source_module_idx, exported_name)`.
    module_imports: Vec<HashMap<String, (usize, String)>>,
    /// Virtual built-in imports from `"gedk/std"` `(module_idx, local_name) -> canonical_name`.
    std_builtins: Vec<HashMap<String, &'static str>>,
    /// Shared canonical module exports table.
    module_exports: crate::modules::exports::ModuleExports,
    /// Cached evaluated module-level bindings `(module_idx, name)`.
    module_cache: HashMap<(usize, String), Binding<'a>>,
    /// Currently evaluating module-level bindings (cycle guard).
    module_evaluating: HashSet<(usize, String)>,
    /// Current call stack for related locations on cross-module / helper errors.
    call_stack: Vec<(usize, Span, String)>,
    /// Budget counters.
    steps: usize,
    budget_hit: bool,
    /// Active `rdtable` initializer restriction (when `Some(table_id)`, only `TableIndex`,
    /// constants, and `srate` are allowed).
    in_rdtable_init: Option<usize>,
    /// Memoized `try_const_value` results per `SigId` to avoid exponential DAG re-traversal.
    const_cache: std::cell::RefCell<HashMap<SigId, Option<f64>>>,
    /// Memoized `BoundDspClosure` materializations keyed by `Rc::as_ptr` to avoid exponential env cloning.
    bound_cache: HashMap<usize, Rc<Closure<'a>>>,
}

/// Evaluates a `<Dsp process={expr} params={params}>` component into an [`EvalDspResult`].
///
/// `process_expr` is evaluated in `process_module` seeded with `ui_env` (an immutable snapshot of
/// the enclosing `render()` / UI component lexical scope), producing a `Val::Closure`, and then
/// validated with all `#468` entry checks (arity, channel counts, `params`, and `signals`).
pub fn eval_dsp_process_expr<'a, 'p>(
    modules: &'a [ParsedModule<'a>],
    program: &'p Program,
    process_module: usize,
    process_expr: &'a Expression<'a>,
    ui_env: HashMap<String, CapturedUiVal<'a>>,
    params: Option<Vec<(String, Span, DspParamBinding)>>,
    diags: &'p mut Vec<Diagnostic>,
) -> Option<EvalDspResult> {
    let entry_idx = modules.len().checked_sub(1)?;

    // 1. Resolve flat input/output channel counts from plugin metadata (stereo default).
    let (num_inputs, num_outputs) = resolve_functional_arity(program);

    // 2. Build cross-module AST lookup tables and seed `render()`'s immutable captured env.
    let mut eval = Eval::new(modules, program, diags);
    eval.index_modules();

    let mut root_env = eval.materialize_captured_env(process_module, process_expr.span(), &ui_env);
    let proc_val = eval.eval_expr(process_module, process_expr, &mut root_env)?;
    let proc_val = eval.force_val(process_module, process_expr.span(), proc_val)?;
    let Val::Closure(closure) = proc_val else {
        eval.error_code(
            process_module,
            process_expr.span(),
            "functional-invalid-signature",
            "prop `process` on `<Dsp>` must be a functional DSP function",
        );
        return None;
    };

    let target_mod = closure.module;
    let dsp_span = closure.body.span();
    let dsp_params = match closure.body {
        ClosureBody::Func(f) => &f.params,
        ClosureBody::Arrow(a) => &a.params,
    };
    let dsp_body = closure.body;

    // 4. Check `process` parameter arity and bind `input: SignalBus<N>` + optional `params`.
    let mut env = closure.captured.clone();
    if dsp_params.rest.is_some() {
        eval.error_code(
            target_mod,
            dsp_params.span,
            "functional-invalid-signature",
            "rest parameters are not supported on `<Dsp process={...}>`",
        );
        return None;
    }

    let input_sigs: Vec<SigId> = (0..num_inputs)
        .map(|ch| eval.push_node(SigNode::Input(ch)))
        .collect();

    let params_val = params.map(|bindings| {
        let fields = bindings
            .into_iter()
            .map(|(key, span, binding)| {
                let val = match binding {
                    DspParamBinding::Slider(idx) => Val::Sig(eval.push_node(SigNode::Slider(idx))),
                    DspParamBinding::AudioAsset(aid) => Val::AudioAsset(aid),
                    DspParamBinding::Const(v) => Val::Sig(eval.push_node(SigNode::Const(v))),
                };
                (key, entry_idx, span, val)
            })
            .collect();
        Val::Object(fields)
    });

    let bind_input_param = |eval: &mut Eval<'a, 'p>,
                            p: &'a FormalParameter<'a>,
                            sigs: Vec<SigId>,
                            env: &mut HashMap<String, Binding<'a>>|
     -> bool {
        if let Some(ta) = &p.type_annotation
            && let Some(annotated_n) = extract_signal_bus_width(&ta.type_annotation)
            && annotated_n != num_inputs
        {
            eval.error_code(
                target_mod,
                ta.span,
                "functional-arity-mismatch",
                format!(
                    "`process` parameter expects `SignalBus<{annotated_n}>`, but effect declares {num_inputs} input channels"
                ),
            );
            return false;
        }
        eval.bind_pattern(target_mod, &p.pattern, Val::Bus(sigs), false, env)
    };

    match (dsp_params.items.len(), params_val) {
        (0, None) => {
            if num_inputs != 0 {
                eval.error_code(
                    target_mod,
                    dsp_span,
                    "functional-arity-mismatch",
                    format!(
                        "`process` takes 0 parameters, but effect declares {num_inputs} input channels"
                    ),
                );
                return None;
            }
        }
        (1, None) => {
            if !bind_input_param(&mut eval, &dsp_params.items[0], input_sigs, &mut env) {
                return None;
            }
        }
        (2, Some(p_val)) => {
            if !bind_input_param(&mut eval, &dsp_params.items[0], input_sigs, &mut env) {
                return None;
            }
            if !eval.bind_pattern(target_mod, &dsp_params.items[1].pattern, p_val, false, &mut env)
            {
                return None;
            }
        }
        (n, None) => {
            eval.error_code(
                target_mod,
                dsp_params.span,
                "functional-arity-mismatch",
                format!(
                    "`process` takes {n} parameters, but `<Dsp>` did not pass `params`"
                ),
            );
            return None;
        }
        (n, Some(_)) => {
            eval.error_code(
                target_mod,
                dsp_params.span,
                "functional-arity-mismatch",
                format!(
                    "`<Dsp params={{...}}>` requires `process(input, params)` taking 2 parameters, found {n}"
                ),
            );
            return None;
        }
    }

    // 5. Evaluate `process` body in `target_mod`.
    let ret_val = match dsp_body {
        ClosureBody::Func(f) => {
            let Some(body) = &f.body else {
                eval.error_code(
                    target_mod,
                    f.span,
                    "functional-invalid-signature",
                    "`process` must have a function body",
                );
                return None;
            };
            eval.eval_block(target_mod, &body.statements, &mut env)?
        }
        ClosureBody::Arrow(a) => match &a.body {
            ArrowFunctionBody::FunctionBody(b) => {
                eval.eval_block(target_mod, &b.statements, &mut env)?
            }
            other => {
                if let Some(e) = other.as_expression() {
                    eval.eval_expr(target_mod, e, &mut env)?
                } else {
                    Val::Undefined
                }
            }
        },
    };

    // 6. Validate return value: `SignalBus<M>`, mono `Signal`, or `{ output, signals? }`.
    let mut published_signals: Vec<(String, PublishedSignal)> = Vec::new();
    let outputs = match ret_val {
        Val::Bus(sigs) => {
            if sigs.len() != num_outputs {
                eval.error_code(
                    target_mod,
                    dsp_span,
                    "functional-arity-mismatch",
                    format!(
                        "`process` returns `SignalBus<{}>`, but effect declares {num_outputs} output channels",
                        sigs.len()
                    ),
                );
                return None;
            }
            sigs
        }
        Val::Sig(s) => {
            if num_outputs != 1 {
                eval.error_code(
                    target_mod,
                    dsp_span,
                    "functional-arity-mismatch",
                    format!(
                        "`process` returns a single `Signal`, but effect declares {num_outputs} output channels"
                    ),
                );
                return None;
            }
            vec![s]
        }
        Val::Object(fields) => {
            let mut output_val: Option<(usize, Span, Val<'a>)> = None;
            let mut signals_val: Option<(usize, Span, Val<'a>)> = None;
            let mut report_val: Option<(usize, Span, Val<'a>)> = None;
            for (k, fm, fspan, v) in fields {
                match k.as_str() {
                    "output" => output_val = Some((fm, fspan, v)),
                    "signals" => signals_val = Some((fm, fspan, v)),
                    "report" => report_val = Some((fm, fspan, v)),
                    _ => {
                        eval.error_code(
                            fm,
                            fspan,
                            "functional-invalid-return-key",
                            format!(
                                "unknown key `{k}` on DSP return object; only `output`, optional `signals`, and optional `report` are allowed"
                            ),
                        );
                        return None;
                    }
                }
            }
            if let Some((rm, rspan, rv)) = report_val {
                let rv = eval.force_val(rm, rspan, rv)?;
                match rv {
                    Val::Undefined => {}
                    Val::Object(rfields) => {
                        for (rk, rfm, rfspan, rfval) in rfields {
                            let rfval = eval.force_val(rfm, rfspan, rfval)?;
                            let rloc = eval.loc(rfm, rfspan.start);
                            match rk.as_str() {
                                "latencySamples" => match rfval {
                                    Val::Undefined => {}
                                    Val::Sig(sig) => {
                                        eval.graph.report.latency_samples = Some((sig, rloc));
                                    }
                                    _ => {
                                        eval.error_code(
                                            rfm,
                                            rfspan,
                                            "functional-invalid-report",
                                            "`report.latencySamples` must be a scalar `Const`/`Init`-rate `Signal`",
                                        );
                                        return None;
                                    }
                                },
                                "tailSamples" => match rfval {
                                    Val::Undefined => {}
                                    Val::Str(s) if s == "none" => {
                                        eval.graph.report.tail_samples =
                                            Some((super::TailReportIr::None, rloc));
                                    }
                                    Val::Str(s) if s == "infinite" => {
                                        eval.graph.report.tail_samples =
                                            Some((super::TailReportIr::Infinite, rloc));
                                    }
                                    Val::Sig(sig) => {
                                        eval.graph.report.tail_samples =
                                            Some((super::TailReportIr::Samples(sig), rloc));
                                    }
                                    _ => {
                                        eval.error_code(
                                            rfm,
                                            rfspan,
                                            "functional-invalid-report",
                                            "`report.tailSamples` must be a `Const`/`Init`-rate `Signal`, `\"none\"`, or `\"infinite\"`",
                                        );
                                        return None;
                                    }
                                },
                                "gainReductionDb" => match rfval {
                                    Val::Undefined => {}
                                    Val::Sig(sig) => {
                                        eval.graph.report.gain_reduction_db = Some((sig, rloc));
                                    }
                                    _ => {
                                        eval.error_code(
                                            rfm,
                                            rfspan,
                                            "functional-invalid-report",
                                            "`report.gainReductionDb` must be a scalar `Signal`",
                                        );
                                        return None;
                                    }
                                },
                                _ => {
                                    eval.error_code(
                                        rfm,
                                        rfspan,
                                        "functional-invalid-return-key",
                                        format!(
                                            "unknown key `{rk}` on `report`; only `latencySamples`, `tailSamples`, and `gainReductionDb` are supported"
                                        ),
                                    );
                                    return None;
                                }
                            }
                        }
                    }
                    _ => {
                        eval.error_code(
                            rm,
                            rspan,
                            "functional-invalid-return-key",
                            "`report` must be an object literal `{ latencySamples?, tailSamples?, gainReductionDb? }`",
                        );
                        return None;
                    }
                }
            }
            let Some((om, ospan, out_v)) = output_val else {
                eval.error_code(
                    target_mod,
                    dsp_span,
                    "functional-arity-mismatch",
                    "`<Dsp process>` return object must contain an `output` property",
                );
                return None;
            };
            let outs = match out_v {
                Val::Bus(sigs) => {
                    if sigs.len() != num_outputs {
                        eval.error_code(
                            om,
                            ospan,
                            "functional-arity-mismatch",
                            format!(
                                "`output` is `SignalBus<{}>`, but effect declares {num_outputs} output channels",
                                sigs.len()
                            ),
                        );
                        return None;
                    }
                    sigs
                }
                Val::Sig(s) => {
                    if num_outputs != 1 {
                        eval.error_code(
                            om,
                            ospan,
                            "functional-arity-mismatch",
                            format!(
                                "`output` is a single `Signal`, but effect declares {num_outputs} output channels"
                            ),
                        );
                        return None;
                    }
                    vec![s]
                }
                _ => {
                    eval.error_code(
                        om,
                        ospan,
                        "functional-arity-mismatch",
                        "`output` must be a `SignalBus<M>` (or a single `Signal` for mono output)",
                    );
                    return None;
                }
            };
            if let Some((sm, sspan, sig_v)) = signals_val {
                let Val::Object(sig_fields) = sig_v else {
                    eval.error_code(
                        sm,
                        sspan,
                        "functional-invalid-signals",
                        "`signals` must be an object mapping signal keys to scalar `Signal` or `ringBuffer(...)` / `indexedBuffer(...)` values",
                    );
                    return None;
                };
                for (key, km, kspan, val) in sig_fields {
                    match val {
                        Val::Sig(sig) => {
                            published_signals.push((
                                key,
                                PublishedSignal::Scalar {
                                    sig,
                                    module: km,
                                    span: kspan,
                                },
                            ));
                        }
                        Val::SignalBuffer(SignalBufferVal::Ring { signal, length }) => {
                            published_signals.push((
                                key,
                                PublishedSignal::Ring {
                                    sig: signal,
                                    length,
                                    module: km,
                                    span: kspan,
                                },
                            ));
                        }
                        Val::SignalBuffer(SignalBufferVal::Indexed {
                            length,
                            index,
                            value,
                        }) => {
                            published_signals.push((
                                key,
                                PublishedSignal::Indexed {
                                    length,
                                    index,
                                    sig: value,
                                    module: km,
                                    span: kspan,
                                },
                            ));
                        }
                        Val::SignalBuffer(SignalBufferVal::FftMagnitude {
                            signal,
                            size,
                            hop,
                            window,
                            smoothing,
                            db,
                            floor,
                        }) => {
                            published_signals.push((
                                key,
                                PublishedSignal::FftMagnitude {
                                    signal,
                                    size,
                                    hop,
                                    window,
                                    smoothing,
                                    db,
                                    floor,
                                    module: km,
                                    span: kspan,
                                },
                            ));
                        }
                        Val::Bus(b) => {
                            eval.error_code(
                                km,
                                kspan,
                                "functional-signal-bus-in-signals",
                                format!(
                                    "cannot publish multichannel `SignalBus<{}>` directly under `signals.{key}`; reduce it to a scalar `Signal` or wrap it in `ringBuffer(...)` / `indexedBuffer(...)`",
                                    b.len()
                                ),
                            );
                            return None;
                        }
                        _ => {
                            eval.error_code(
                                km,
                                kspan,
                                "functional-invalid-signals",
                                format!(
                                    "`signals.{key}` must be a scalar `Signal`, `ringBuffer(...)`, or `indexedBuffer(...)`"
                                ),
                            );
                            return None;
                        }
                    }
                }
            }
            outs
        }
        _ => {
            eval.error_code(
                target_mod,
                dsp_span,
                "functional-arity-mismatch",
                "`process` must return a `SignalBus<M>`, a mono `Signal`, or `{ output, signals? }`",
            );
            return None;
        }
    };

    eval.graph.outputs = outputs;

    let target_module = &modules[target_mod];
    let (line, column) = target_module
        .lines
        .line_col(target_module.source, dsp_span.start);
    let dsp_loc = Loc {
        module: target_mod,
        line,
        column,
    };

    Some(EvalDspResult {
        num_inputs,
        num_outputs,
        dsp_loc,
        dsp_span: (target_mod, dsp_span.start, dsp_span.end),
        graph: eval.graph,
        published_signals,
    })
}

pub(crate) fn resolve_functional_arity(program: &Program) -> (usize, usize) {
    let num_inputs = if let Some(buses) = &program.meta.buses
        && let Some(in_buses) = &buses.inputs
    {
        in_buses.iter().map(|b| b.channels.len()).sum()
    } else if let Some(pins) = &program.meta.inputs {
        pins.len()
    } else {
        2
    };

    let num_outputs = if let Some(buses) = &program.meta.buses
        && let Some(out_buses) = &buses.outputs
    {
        out_buses.iter().map(|b| b.channels.len()).sum()
    } else if let Some(pins) = &program.meta.outputs {
        pins.len()
    } else {
        2
    };

    (num_inputs, num_outputs)
}

fn extract_signal_bus_width(ty: &TSType<'_>) -> Option<usize> {
    if let TSType::TSTypeReference(r) = ty
        && let TSTypeName::IdentifierReference(id) = &r.type_name
        && id.name.as_str() == "SignalBus"
        && let Some(args) = &r.type_arguments
        && let Some(TSType::TSLiteralType(lit)) = args.params.first()
        && let TSLiteral::NumericLiteral(num) = &lit.literal
        && num.value >= 0.0
        && num.value.fract() == 0.0
    {
        return Some(num.value as usize);
    }
    None
}

fn push_error(
    modules: &[ParsedModule<'_>],
    diags: &mut Vec<Diagnostic>,
    m_idx: usize,
    span: Span,
    code: &str,
    message: String,
    call_stack: &[(usize, Span, String)],
) {
    let m = &modules[m_idx];
    let (line, column) = m.lines.line_col(m.source, span.start);
    let (end_line, end_column) = m.lines.line_col(m.source, span.end);
    let related = call_stack
        .iter()
        .rev()
        .map(|(cm, cspan, cmsg)| {
            let cm_mod = &modules[*cm];
            let (rl, rc) = cm_mod.lines.line_col(cm_mod.source, cspan.start);
            let (rel, rec) = cm_mod.lines.line_col(cm_mod.source, cspan.end);
            RelatedLocation {
                file: cm_mod.id.clone(),
                line: rl,
                column: rc,
                end_line: rel,
                end_column: rec,
                start_offset: cspan.start,
                end_offset: cspan.end,
                message: cmsg.clone(),
            }
        })
        .collect();
    diags.push(Diagnostic {
        file: m.id.clone(),
        line,
        column,
        end_line,
        end_column,
        start_offset: span.start,
        end_offset: span.end,
        severity: Severity::Error,
        code: Some(code.to_string()),
        message,
        related,
    });
}

impl<'a, 'p> Eval<'a, 'p> {
    fn new(
        modules: &'a [ParsedModule<'a>],
        program: &'p Program,
        diags: &'p mut Vec<Diagnostic>,
    ) -> Self {
        Self {
            modules,
            program,
            diags,
            graph: SignalGraph::default(),
            module_decls: vec![HashMap::new(); modules.len()],
            module_imports: vec![HashMap::new(); modules.len()],
            std_builtins: vec![HashMap::new(); modules.len()],
            module_exports: crate::modules::exports::resolve_module_exports(
                modules,
                &mut Vec::new(),
            ),
            module_cache: HashMap::new(),
            module_evaluating: HashSet::new(),
            call_stack: Vec::new(),
            steps: 0,
            budget_hit: false,
            in_rdtable_init: None,
            const_cache: std::cell::RefCell::new(HashMap::new()),
            bound_cache: HashMap::new(),
        }
    }

    fn index_modules(&mut self) {
        for (m_idx, m) in self.modules.iter().enumerate() {
            for stmt in &m.program.body {
                match stmt {
                    Statement::ImportDeclaration(imp) => {
                        if imp.import_kind.is_type() {
                            continue;
                        }
                        if let Some(&src_mod) = m.imports.get(imp.source.value.as_str())
                            && let Some(specs) = &imp.specifiers
                        {
                            for s in specs {
                                if let ImportDeclarationSpecifier::ImportSpecifier(is) = s
                                    && !is.import_kind.is_type()
                                {
                                    let imported = is.imported.name().as_str();
                                    let local = is.local.name.as_str().to_string();
                                    if let Some(resolved) =
                                        self.module_exports.resolve(src_mod, imported)
                                        && let crate::modules::exports::ExportTarget::Intrinsic {
                                            name: canon,
                                            ..
                                        } = resolved.target
                                        && matches!(
                                            canon,
                                            "host"
                                                | "bus"
                                                | "z1"
                                                | "delay"
                                                | "feedback"
                                                | "rdtable"
                                                | "select"
                                                | "ringBuffer"
                                                | "indexedBuffer"
                                        )
                                    {
                                        self.std_builtins[m_idx].insert(local, canon);
                                        continue;
                                    }
                                    self.module_imports[m_idx]
                                        .insert(local, (src_mod, imported.to_string()));
                                }
                            }
                        }
                    }
                    Statement::FunctionDeclaration(f) => {
                        if let Some(id) = &f.id {
                            self.module_decls[m_idx]
                                .insert(id.name.as_str().to_string(), ModuleItem::Func(f));
                        }
                    }
                    Statement::VariableDeclaration(v) => {
                        let is_const = v.kind == VariableDeclarationKind::Const;
                        for d in &v.declarations {
                            if let BindingPattern::BindingIdentifier(id) = &d.id {
                                self.module_decls[m_idx].insert(
                                    id.name.as_str().to_string(),
                                    ModuleItem::Var(d, is_const),
                                );
                            }
                        }
                    }
                    Statement::ClassDeclaration(c) => {
                        if let Some(id) = &c.id {
                            self.module_decls[m_idx]
                                .insert(id.name.as_str().to_string(), ModuleItem::Class(c.span));
                        }
                    }
                    Statement::ExportDeclaration(e) => match &e.declaration {
                        Declaration::FunctionDeclaration(f) => {
                            if let Some(id) = &f.id {
                                let n = id.name.as_str().to_string();
                                self.module_decls[m_idx].insert(n, ModuleItem::Func(f));
                            }
                        }
                        Declaration::VariableDeclaration(v) => {
                            let is_const = v.kind == VariableDeclarationKind::Const;
                            for d in &v.declarations {
                                if let BindingPattern::BindingIdentifier(id) = &d.id {
                                    let n = id.name.as_str().to_string();
                                    self.module_decls[m_idx]
                                        .insert(n, ModuleItem::Var(d, is_const));
                                }
                            }
                        }
                        Declaration::ClassDeclaration(c) => {
                            if let Some(id) = &c.id {
                                let n = id.name.as_str().to_string();
                                self.module_decls[m_idx]
                                    .insert(n, ModuleItem::Class(c.span));
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    }

    fn loc(&self, m_idx: usize, offset: u32) -> Loc {
        let m = &self.modules[m_idx];
        let (line, column) = m.lines.line_col(m.source, offset);
        Loc {
            module: m_idx,
            line,
            column,
        }
    }

    fn error_code(&mut self, m_idx: usize, span: Span, code: &str, message: impl Into<String>) {
        push_error(
            self.modules,
            self.diags,
            m_idx,
            span,
            code,
            message.into(),
            &self.call_stack,
        );
    }

    fn tick(&mut self, m_idx: usize, span: Span) -> bool {
        self.steps += 1;
        if self.steps > MAX_EVAL_STEPS {
            if !self.budget_hit {
                self.budget_hit = true;
                self.error_code(
                    m_idx,
                    span,
                    "functional-budget-exceeded",
                    format!(
                        "functional DSP compile-time evaluation exceeded step budget ({MAX_EVAL_STEPS} steps)"
                    ),
                );
            }
            return false;
        }
        if self.graph.nodes.len() > MAX_GRAPH_NODES {
            if !self.budget_hit {
                self.budget_hit = true;
                self.error_code(
                    m_idx,
                    span,
                    "functional-budget-exceeded",
                    format!(
                        "functional DSP signal graph exceeded node budget ({MAX_GRAPH_NODES} nodes)"
                    ),
                );
            }
            return false;
        }
        true
    }

    fn push_node(&mut self, node: SigNode) -> SigId {
        self.graph.push(node)
    }

    fn materialize_captured_env(
        &mut self,
        m_idx: usize,
        span: Span,
        ui_env: &HashMap<String, CapturedUiVal<'a>>,
    ) -> HashMap<String, Binding<'a>> {
        let mut out = HashMap::with_capacity(ui_env.len());
        for (k, v) in ui_env {
            let val = self.materialize_captured_val(m_idx, span, v);
            out.insert(
                k.clone(),
                Binding {
                    val,
                    mutable: false,
                    is_mutable_global: false,
                },
            );
        }
        out
    }

    fn materialize_captured_val(
        &mut self,
        m_idx: usize,
        span: Span,
        val: &CapturedUiVal<'a>,
    ) -> Val<'a> {
        match val {
            CapturedUiVal::Param(idx) => Val::Param(*idx),
            CapturedUiVal::ParamValue(idx) => Val::Sig(self.push_node(SigNode::Slider(*idx))),
            CapturedUiVal::AudioAsset(aid) => Val::AudioAsset(*aid),
            CapturedUiVal::Const(v) => Val::Sig(self.push_node(SigNode::Const(*v))),
            CapturedUiVal::Str(s) => Val::Str(s.clone()),
            CapturedUiVal::Undefined => Val::Undefined,
            CapturedUiVal::DspFn(target) => {
                let (tm, name, body) = match *target {
                    DspTarget::Func(m, f, _) => (
                        m,
                        f.id.as_ref().map(|i| i.name.as_str().to_string()),
                        ClosureBody::Func(f),
                    ),
                    DspTarget::Arrow(m, a, _) => (m, None, ClosureBody::Arrow(a)),
                    DspTarget::FuncExpr(m, f, _) => (
                        m,
                        f.id.as_ref().map(|i| i.name.as_str().to_string()),
                        ClosureBody::Func(f),
                    ),
                };
                Val::Closure(Rc::new(Closure {
                    module: tm,
                    name,
                    body,
                    captured: HashMap::new(),
                }))
            }
            CapturedUiVal::BoundDspFn(bound) => match bound.kind {
                BoundDspKind::Target(target) => {
                    let key = Rc::as_ptr(bound) as usize;
                    if let Some(cached) = self.bound_cache.get(&key) {
                        return Val::Closure(Rc::clone(cached));
                    }
                    let captured = self.materialize_captured_env(bound.module, span, &bound.env);
                    let (tm, name, body) = match target {
                        DspTarget::Func(m, f, _) => (
                            m,
                            f.id.as_ref().map(|i| i.name.as_str().to_string()),
                            ClosureBody::Func(f),
                        ),
                        DspTarget::Arrow(m, a, _) => (m, None, ClosureBody::Arrow(a)),
                        DspTarget::FuncExpr(m, f, _) => (
                            m,
                            f.id.as_ref().map(|i| i.name.as_str().to_string()),
                            ClosureBody::Func(f),
                        ),
                    };
                    let closure = Rc::new(Closure {
                        module: tm,
                        name,
                        body,
                        captured,
                    });
                    self.bound_cache.insert(key, Rc::clone(&closure));
                    Val::Closure(closure)
                }
                BoundDspKind::Expr(_, _, _) => Val::DeferredExpr(bound.clone()),
            },
            CapturedUiVal::Object(fields) => {
                let mat = fields
                    .iter()
                    .map(|(k, v)| (k.clone(), m_idx, span, self.materialize_captured_val(m_idx, span, v)))
                    .collect();
                Val::Object(mat)
            }
            CapturedUiVal::ForbiddenUiState { name, reason } => Val::ForbiddenUiState {
                name: name.clone(),
                reason: reason.clone(),
            },
        }
    }

    fn force_val(&mut self, m_idx: usize, span: Span, val: Val<'a>) -> Option<Val<'a>> {
        match val {
            Val::ForbiddenUiState { name, reason } => {
                let code = if reason.contains("usePersistedState") {
                    "persisted-state-in-dsp-params"
                } else {
                    "dsp-param-not-automatable"
                };
                self.error_code(
                    m_idx,
                    span,
                    code,
                    format!(
                        "cannot capture {reason} `{name}` inside functional DSP; use `useParam(...)`, `config.value`, or a compile-time `const`"
                    ),
                );
                None
            }
            Val::DeferredExpr(bound) => match bound.kind {
                BoundDspKind::Expr(em, expr, espan) => {
                    let mut env = self.materialize_captured_env(em, espan, &bound.env);
                    let res = self.eval_expr(em, expr, &mut env)?;
                    self.force_val(em, espan, res)
                }
                BoundDspKind::Target(_) => Some(self.materialize_captured_val(
                    m_idx,
                    span,
                    &CapturedUiVal::BoundDspFn(bound),
                )),
            },
            other => Some(other),
        }
    }

    fn try_const_truthy(&self, val: &Val<'a>) -> Option<bool> {
        match val {
            Val::Sig(id) => self.try_const_value(*id).map(truthy),
            Val::Undefined | Val::NonNumeric("null") => Some(false),
            Val::Str(s) => Some(!s.is_empty()),
            Val::Object(_)
            | Val::Tuple(_)
            | Val::Bus(_)
            | Val::Closure(_)
            | Val::Param(_)
            | Val::AudioAsset(_) => {
                Some(true)
            }
            _ => None,
        }
    }

    /// Evaluates a pure constant subtree on demand (ONLY for compile-time structural values like
    /// `.split(M)`, `.merge(M)`, `maxSamples`, `rdtable` size, compile-time `if`, tuple indices)
    /// without mutating or folding `self.graph` (so `Unoptimized` stays completely unnormalized).
    fn try_const_value(&self, id: SigId) -> Option<f64> {
        self.try_const_value_depth(id, 0)
    }

    fn try_const_value_depth(&self, id: SigId, depth: usize) -> Option<f64> {
        if let Some(&cached) = self.const_cache.borrow().get(&id) {
            return cached;
        }
        if depth > 64 {
            return None;
        }
        let res = match self.graph.node(id) {
            SigNode::Const(v) => Some(*v),
            SigNode::Unary(op, a) => self
                .try_const_value_depth(*a, depth + 1)
                .map(|v| eval_unary(*op, v)),
            SigNode::Binary(op, a, b) => self
                .try_const_value_depth(*a, depth + 1)
                .and_then(|va| self.try_const_value_depth(*b, depth + 1).map(|vb| eval_binary(*op, va, vb))),
            SigNode::Math1(f, a) => self
                .try_const_value_depth(*a, depth + 1)
                .map(|v| eval_math1(*f, v)),
            SigNode::Math2(f, a, b) => self
                .try_const_value_depth(*a, depth + 1)
                .and_then(|va| self.try_const_value_depth(*b, depth + 1).map(|vb| eval_math2(*f, va, vb))),
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => self.try_const_value_depth(*cond, depth + 1).and_then(|c| {
                if truthy(c) {
                    self.try_const_value_depth(*when_true, depth + 1)
                } else {
                    self.try_const_value_depth(*when_false, depth + 1)
                }
            }),
            _ => None,
        };
        self.const_cache.borrow_mut().insert(id, res);
        res
    }

    fn stateful_checkpoint(&self) -> (usize, usize, usize) {
        let delay_count = self
            .graph
            .nodes
            .iter()
            .filter(|n| matches!(n, SigNode::Delay { .. }))
            .count();
        (
            delay_count,
            self.graph.rec_groups.len(),
            self.graph.taps.len(),
        )
    }

    fn resolve_export_target(&self, m_idx: usize, name: &str) -> Option<(usize, String)> {
        self.module_exports.resolve(m_idx, name).and_then(|r| match &r.target {
            crate::modules::exports::ExportTarget::Local { module, local_name } => {
                Some((*module, local_name.clone()))
            }
            crate::modules::exports::ExportTarget::Intrinsic { .. } => None,
        })
    }

    fn lookup_module_binding(
        &mut self,
        m_idx: usize,
        name: &str,
        span: Span,
    ) -> Option<Binding<'a>> {
        // Resolve import first if imported.
        if let Some((src_mod, exp_name)) = self.module_imports[m_idx].get(name).cloned() {
            if let Some((target_m, target_name)) = self.resolve_export_target(src_mod, &exp_name) {
                if matches!(
                    self.modules[target_m].id.as_str(),
                    "@gedk/hooks/index.gedk" | "@gedk/std/index.gedk"
                ) && target_name == "useAudioAsset"
                {
                    self.error_code(
                        m_idx,
                        span,
                        "use-audio-asset-in-dsp",
                        "`useAudioAsset` cannot be called inside functional DSP; call `useAudioAsset(...)` in your component and pass the handle via `useDsp` params",
                    );
                    return None;
                }
                return self.lookup_module_binding(target_m, &target_name, span);
            }
            return None;
        }

        let key = (m_idx, name.to_string());
        if let Some(b) = self.module_cache.get(&key) {
            return Some(b.clone());
        }

        // Module-level function or variable declaration.
        let item = match self.module_decls[m_idx].get(name) {
            Some(ModuleItem::Func(f)) => Some(ModuleItem::Func(*f)),
            Some(ModuleItem::Var(d, is_const)) => Some(ModuleItem::Var(*d, *is_const)),
            Some(ModuleItem::Class(s)) => Some(ModuleItem::Class(*s)),
            None => None,
        }?;

        match item {
            ModuleItem::Func(f) => {
                let c = Rc::new(Closure {
                    module: m_idx,
                    name: Some(name.to_string()),
                    body: ClosureBody::Func(f),
                    captured: HashMap::new(),
                });
                let b = Binding {
                    val: Val::Closure(c),
                    mutable: false,
                    is_mutable_global: false,
                };
                self.module_cache.insert(key, b.clone());
                Some(b)
            }
            ModuleItem::Class(_) => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-impure-call",
                    format!("class `{name}` cannot be used inside functional `dsp`"),
                );
                None
            }
            ModuleItem::Var(d, is_const) => {
                if !is_const {
                    return Some(Binding {
                        val: Val::Undefined,
                        mutable: true,
                        is_mutable_global: true,
                    });
                }
                let Some(init) = &d.init else {
                    return None;
                };
                if !self.module_evaluating.insert(key.clone()) {
                    self.error_code(
                        m_idx,
                        span,
                        "functional-cyclic-const",
                        format!("cyclic module constant `{name}`"),
                    );
                    return None;
                }
                let mut empty_env = HashMap::new();
                let val = self.eval_expr(m_idx, init, &mut empty_env);
                self.module_evaluating.remove(&key);
                let val = val?;
                let b = Binding {
                    val,
                    mutable: false,
                    is_mutable_global: false,
                };
                // Only cache non-slider/non-rdtable pure closures or constants if not inside rdtable_init.
                if self.in_rdtable_init.is_none() {
                    self.module_cache.insert(key, b.clone());
                }
                Some(b)
            }
        }
    }

    fn bind_pattern(
        &mut self,
        m_idx: usize,
        pat: &'a BindingPattern<'a>,
        val: Val<'a>,
        mutable: bool,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> bool {
        match pat {
            BindingPattern::BindingIdentifier(id) => {
                env.insert(
                    id.name.as_str().to_string(),
                    Binding {
                        val,
                        mutable,
                        is_mutable_global: false,
                    },
                );
                true
            }
            BindingPattern::ArrayPattern(arr) => {
                let elems: Vec<Val<'a>> = match val {
                    Val::Bus(sigs) => sigs.into_iter().map(Val::Sig).collect(),
                    Val::Tuple(items) => items,
                    _ => {
                        self.error_code(
                            m_idx,
                            arr.span,
                            "functional-destructure-mismatch",
                            "array destructuring expects a `SignalBus<N>` or tuple",
                        );
                        return false;
                    }
                };
                if arr.rest.is_some() {
                    self.error_code(
                        m_idx,
                        arr.span,
                        "functional-destructure-mismatch",
                        "rest elements in array destructuring are not supported in functional `dsp`",
                    );
                    return false;
                }
                if arr.elements.len() > elems.len() {
                    self.error_code(
                        m_idx,
                        arr.span,
                        "functional-destructure-mismatch",
                        format!(
                            "cannot destructure {} elements from a bus/tuple of length {}",
                            arr.elements.len(),
                            elems.len()
                        ),
                    );
                    return false;
                }
                for (i, slot) in arr.elements.iter().enumerate() {
                    if let Some(sub_pat) = slot
                        && !self.bind_pattern(m_idx, sub_pat, elems[i].clone(), mutable, env)
                    {
                        return false;
                    }
                }
                true
            }
            BindingPattern::ObjectPattern(obj) => {
                let Val::Object(fields) = val else {
                    self.error_code(
                        m_idx,
                        obj.span,
                        "functional-destructure-mismatch",
                        "object destructuring expects an object value",
                    );
                    return false;
                };
                if obj.rest.is_some() {
                    self.error_code(
                        m_idx,
                        obj.span,
                        "functional-destructure-mismatch",
                        "rest properties in object destructuring are not supported in functional DSP",
                    );
                    return false;
                }
                for prop in &obj.properties {
                    let key = match &prop.key {
                        PropertyKey::StaticIdentifier(id) if !prop.computed => id.name.as_str(),
                        PropertyKey::StringLiteral(s) => s.value.as_str(),
                        _ => {
                            self.error_code(
                                m_idx,
                                prop.span,
                                "functional-destructure-mismatch",
                                "computed property keys are not supported in object destructuring",
                            );
                            return false;
                        }
                    };
                    let prop_val = match fields.iter().find(|(k, _, _, _)| k == key) {
                        Some((_, _, _, v)) => {
                            let Some(fv) = self.force_val(m_idx, prop.span, v.clone()) else {
                                return false;
                            };
                            fv
                        }
                        None => {
                            if matches!(prop.value, BindingPattern::AssignmentPattern(_)) {
                                Val::Undefined
                            } else {
                                self.error_code(
                                    m_idx,
                                    prop.span,
                                    "functional-missing-param",
                                    format!("missing property `{key}` on parameter object"),
                                );
                                return false;
                            }
                        }
                    };
                    if !self.bind_pattern(m_idx, &prop.value, prop_val, mutable, env) {
                        return false;
                    }
                }
                true
            }
            BindingPattern::AssignmentPattern(ap) => {
                let v = match val {
                    Val::Undefined => {
                        let Some(def) = self.eval_expr(m_idx, &ap.right, env) else {
                            return false;
                        };
                        def
                    }
                    other => other,
                };
                self.bind_pattern(m_idx, &ap.left, v, mutable, env)
            }
        }
    }

    fn eval_block(
        &mut self,
        m_idx: usize,
        stmts: &'a [Statement<'a>],
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        let mut local_env = env.clone();
        for stmt in stmts {
            if !self.tick(m_idx, stmt.span()) {
                return None;
            }
            match stmt {
                Statement::EmptyStatement(_) => {}
                Statement::VariableDeclaration(v) => {
                    let is_const = v.kind == VariableDeclarationKind::Const;
                    if v.kind == VariableDeclarationKind::Var {
                        self.error_code(
                            m_idx,
                            v.span,
                            "functional-mutation",
                            "`var` declarations are not allowed in functional `dsp`; use `const`",
                        );
                        return None;
                    }
                    for d in &v.declarations {
                        let Some(init) = &d.init else {
                            self.error_code(
                                m_idx,
                                d.span,
                                "functional-mutation",
                                "uninitialized `let` bindings are not allowed in functional `dsp`; use `const`",
                            );
                            return None;
                        };
                        let val = self.eval_expr(m_idx, init, &mut local_env)?;
                        if !self.bind_pattern(m_idx, &d.id, val, !is_const, &mut local_env) {
                            return None;
                        }
                    }
                }
                Statement::ReturnStatement(r) => {
                    return match &r.argument {
                        Some(arg) => self.eval_expr(m_idx, arg, &mut local_env),
                        None => Some(Val::Undefined),
                    };
                }
                Statement::ExpressionStatement(es) => {
                    // Evaluate for compliance checks (e.g. standalone `stereo.map(() => "x")`,
                    // assignments, mutations, disallowed calls).
                    let _ = self.eval_expr(m_idx, &es.expression, &mut local_env)?;
                }
                Statement::IfStatement(i) => {
                    let test_val = self.eval_expr(m_idx, &i.test, &mut local_env)?;
                    let Some(known) = self.try_const_truthy(&test_val) else {
                        let _ = self.expect_sig(m_idx, i.test.span(), test_val)?;
                        self.error_code(
                            m_idx,
                            i.span,
                            "functional-runtime-branch",
                            "runtime `if`/`else` statements are not allowed in functional `dsp`; use `select` / `.select()` or a stateless ternary `?:`",
                        );
                        return None;
                    };
                    let branch = if known {
                        Some(&i.consequent)
                    } else {
                        i.alternate.as_ref()
                    };
                    if let Some(b) = branch
                        && let Some(ret) = self.eval_stmt_branch(m_idx, b, &mut local_env)?
                    {
                        return Some(ret);
                    }
                }
                Statement::BlockStatement(b) => {
                    if let Some(ret) = self.eval_block_opt(m_idx, &b.body, &mut local_env)? {
                        return Some(ret);
                    }
                }
                Statement::ForStatement(_)
                | Statement::WhileStatement(_)
                | Statement::DoWhileStatement(_)
                | Statement::ForInStatement(_)
                | Statement::ForOfStatement(_) => {
                    self.error_code(
                        m_idx,
                        stmt.span(),
                        "functional-runtime-loop",
                        "loops (`for`/`while`/`do`) are not allowed in functional `dsp`; use `SignalBus` combinators (`.split`, `.map`, `.merge`, `.feedback`)",
                    );
                    return None;
                }
                Statement::FunctionDeclaration(f) => {
                    if let Some(id) = &f.id {
                        let c = Rc::new(Closure {
                            module: m_idx,
                            name: Some(id.name.as_str().to_string()),
                            body: ClosureBody::Func(f),
                            captured: local_env.clone(),
                        });
                        local_env.insert(
                            id.name.as_str().to_string(),
                            Binding {
                                val: Val::Closure(c),
                                mutable: false,
                                is_mutable_global: false,
                            },
                        );
                    }
                }
                other => {
                    self.error_code(
                        m_idx,
                        other.span(),
                        "functional-unsupported-stmt",
                        "unsupported statement inside functional `dsp`",
                    );
                    return None;
                }
            }
        }
        Some(Val::Undefined)
    }

    fn eval_block_opt(
        &mut self,
        m_idx: usize,
        stmts: &'a [Statement<'a>],
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Option<Val<'a>>> {
        let mut local_env = env.clone();
        for stmt in stmts {
            if !self.tick(m_idx, stmt.span()) {
                return None;
            }
            match stmt {
                Statement::ReturnStatement(r) => {
                    let v = match &r.argument {
                        Some(arg) => self.eval_expr(m_idx, arg, &mut local_env)?,
                        None => Val::Undefined,
                    };
                    return Some(Some(v));
                }
                Statement::IfStatement(i) => {
                    let test_val = self.eval_expr(m_idx, &i.test, &mut local_env)?;
                    let Some(known) = self.try_const_truthy(&test_val) else {
                        let _ = self.expect_sig(m_idx, i.test.span(), test_val)?;
                        self.error_code(
                            m_idx,
                            i.span,
                            "functional-runtime-branch",
                            "runtime `if`/`else` statements are not allowed in functional `dsp`; use `select` / `.select()` or a stateless ternary `?:`",
                        );
                        return None;
                    };
                    let branch = if known {
                        Some(&i.consequent)
                    } else {
                        i.alternate.as_ref()
                    };
                    if let Some(b) = branch
                        && let Some(ret) = self.eval_stmt_branch(m_idx, b, &mut local_env)?
                    {
                        return Some(Some(ret));
                    }
                }
                _ => {
                    // Run single non-returning statement.
                    let slice = std::slice::from_ref(stmt);
                    let res = self.eval_block_single(m_idx, slice, &mut local_env)?;
                    if res.is_some() {
                        return Some(res);
                    }
                }
            }
        }
        Some(None)
    }

    fn eval_block_single(
        &mut self,
        m_idx: usize,
        stmts: &'a [Statement<'a>],
        local_env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Option<Val<'a>>> {
        for stmt in stmts {
            match stmt {
                Statement::EmptyStatement(_) => {}
                Statement::VariableDeclaration(v) => {
                    let is_const = v.kind == VariableDeclarationKind::Const;
                    if v.kind == VariableDeclarationKind::Var {
                        self.error_code(
                            m_idx,
                            v.span,
                            "functional-mutation",
                            "`var` declarations are not allowed in functional `dsp`; use `const`",
                        );
                        return None;
                    }
                    for d in &v.declarations {
                        let Some(init) = &d.init else {
                            self.error_code(
                                m_idx,
                                d.span,
                                "functional-mutation",
                                "uninitialized `let` bindings are not allowed in functional `dsp`; use `const`",
                            );
                            return None;
                        };
                        let val = self.eval_expr(m_idx, init, local_env)?;
                        if !self.bind_pattern(m_idx, &d.id, val, !is_const, local_env) {
                            return None;
                        }
                    }
                }
                Statement::ExpressionStatement(es) => {
                    let _ = self.eval_expr(m_idx, &es.expression, local_env)?;
                }
                Statement::BlockStatement(b) => {
                    if let Some(ret) = self.eval_block_opt(m_idx, &b.body, local_env)? {
                        return Some(Some(ret));
                    }
                }
                Statement::ForStatement(_)
                | Statement::WhileStatement(_)
                | Statement::DoWhileStatement(_)
                | Statement::ForInStatement(_)
                | Statement::ForOfStatement(_) => {
                    self.error_code(
                        m_idx,
                        stmt.span(),
                        "functional-runtime-loop",
                        "loops (`for`/`while`/`do`) are not allowed in functional `dsp`",
                    );
                    return None;
                }
                other => {
                    self.error_code(
                        m_idx,
                        other.span(),
                        "functional-unsupported-stmt",
                        "unsupported statement inside functional `dsp`",
                    );
                    return None;
                }
            }
        }
        Some(None)
    }

    fn eval_stmt_branch(
        &mut self,
        m_idx: usize,
        stmt: &'a Statement<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Option<Val<'a>>> {
        match stmt {
            Statement::BlockStatement(b) => self.eval_block_opt(m_idx, &b.body, env),
            Statement::ReturnStatement(r) => {
                let v = match &r.argument {
                    Some(arg) => self.eval_expr(m_idx, arg, env)?,
                    None => Val::Undefined,
                };
                Some(Some(v))
            }
            other => self.eval_block_single(m_idx, std::slice::from_ref(other), env),
        }
    }

    fn eval_expr(
        &mut self,
        m_idx: usize,
        expr: &'a Expression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if !self.tick(m_idx, expr.span()) {
            return None;
        }
        let expr = strip_ts_expr(expr);
        match expr {
            Expression::NumericLiteral(n) => Some(Val::Sig(self.push_node(SigNode::Const(n.value)))),
            Expression::BooleanLiteral(b) => Some(Val::Sig(
                self.push_node(SigNode::Const(if b.value { 1.0 } else { 0.0 })),
            )),
            Expression::StringLiteral(s) => Some(Val::Str(s.value.as_str().to_string())),
            Expression::TemplateLiteral(_) => Some(Val::NonNumeric("string")),
            Expression::NullLiteral(_) => Some(Val::NonNumeric("null")),
            Expression::Identifier(id) => self.eval_ident(m_idx, id.name.as_str(), id.span, env),
            Expression::UnaryExpression(u) => self.eval_unary_expr(m_idx, u, env),
            Expression::BinaryExpression(b) => self.eval_binary_expr(m_idx, b, env),
            Expression::LogicalExpression(l) => self.eval_logical_expr(m_idx, l, env),
            Expression::ConditionalExpression(c) => self.eval_cond_expr(m_idx, c, env),
            Expression::CallExpression(call) => self.eval_call_expr(m_idx, call, env),
            Expression::ChainExpression(chain) => {
                let (val, _) = self.eval_chain_element(m_idx, &chain.expression, env)?;
                Some(val)
            }
            Expression::StaticMemberExpression(mem) => {
                self.eval_static_member_opt(m_idx, mem, env, false)
            }
            Expression::ComputedMemberExpression(mem) => self.eval_computed_member(m_idx, mem, env),
            Expression::ArrayExpression(arr) => {
                let mut items = Vec::with_capacity(arr.elements.len());
                for el in &arr.elements {
                    match el {
                        ArrayExpressionElement::SpreadElement(sp) => {
                            let v = self.eval_expr(m_idx, &sp.argument, env)?;
                            match v {
                                Val::Bus(sigs) => items.extend(sigs.into_iter().map(Val::Sig)),
                                Val::Tuple(vs) => items.extend(vs),
                                _ => {
                                    self.error_code(
                                        m_idx,
                                        sp.span,
                                        "functional-unsupported-expr",
                                        "spread expects a `SignalBus<N>` or tuple",
                                    );
                                    return None;
                                }
                            }
                        }
                        _ => {
                            let Some(e) = el.as_expression() else {
                                self.error_code(
                                    m_idx,
                                    arr.span,
                                    "functional-unsupported-expr",
                                    "sparse array literals are not supported in functional `dsp`",
                                );
                                return None;
                            };
                            items.push(self.eval_expr(m_idx, e, env)?);
                        }
                    }
                }
                Some(Val::Tuple(items))
            }
            Expression::ArrowFunctionExpression(a) => Some(Val::Closure(Rc::new(Closure {
                module: m_idx,
                name: None,
                body: ClosureBody::Arrow(a),
                captured: env.clone(),
            }))),
            Expression::FunctionExpression(f) => Some(Val::Closure(Rc::new(Closure {
                module: m_idx,
                name: f.id.as_ref().map(|i| i.name.as_str().to_string()),
                body: ClosureBody::Func(f),
                captured: env.clone(),
            }))),
            Expression::ObjectExpression(obj) => {
                let mut fields: Vec<(String, usize, Span, Val<'a>)> =
                    Vec::with_capacity(obj.properties.len());
                for prop_kind in &obj.properties {
                    match prop_kind {
                        ObjectPropertyKind::SpreadProperty(sp) => {
                            let sv = self.eval_expr(m_idx, &sp.argument, env)?;
                            let sv = self.force_val(m_idx, sp.span, sv)?;
                            let Val::Object(src_fields) = sv else {
                                self.error_code(
                                    m_idx,
                                    sp.span,
                                    "functional-unsupported-expr",
                                    "object spread requires an object value in functional DSP",
                                );
                                return None;
                            };
                            for (key, fm, fspan, val) in src_fields {
                                if let Some(existing) = fields.iter_mut().find(|(k, _, _, _)| k == &key)
                                {
                                    *existing = (key, fm, fspan, val);
                                } else {
                                    fields.push((key, fm, fspan, val));
                                }
                            }
                        }
                        ObjectPropertyKind::ObjectProperty(prop) => {
                            let (key, key_span) = match &prop.key {
                                PropertyKey::StaticIdentifier(id) if !prop.computed => {
                                    (id.name.as_str().to_string(), id.span)
                                }
                                PropertyKey::StringLiteral(s) => {
                                    (s.value.as_str().to_string(), s.span)
                                }
                                _ => {
                                    self.error_code(
                                        m_idx,
                                        prop.span,
                                        "functional-unsupported-expr",
                                        "computed object property keys are not supported in functional DSP",
                                    );
                                    return None;
                                }
                            };
                            let val = self.eval_expr(m_idx, &prop.value, env)?;
                            if let Some(existing) = fields.iter_mut().find(|(k, _, _, _)| k == &key) {
                                *existing = (key, m_idx, key_span, val);
                            } else {
                                fields.push((key, m_idx, key_span, val));
                            }
                        }
                    }
                }
                Some(Val::Object(fields))
            }
            Expression::AssignmentExpression(a) => {
                self.error_code(
                    m_idx,
                    a.span,
                    "functional-mutation",
                    "mutable assignment is not allowed in functional `dsp`; use immutable `const` bindings and `feedback` for state",
                );
                None
            }
            Expression::UpdateExpression(u) => {
                self.error_code(
                    m_idx,
                    u.span,
                    "functional-mutation",
                    "mutable increment/decrement (`++`/`--`) is not allowed in functional `dsp`",
                );
                None
            }
            Expression::NewExpression(n) => {
                self.error_code(
                    m_idx,
                    n.span,
                    "functional-impure-call",
                    "constructing class instances with `new` is not allowed in functional `dsp`",
                );
                None
            }
            other => {
                self.error_code(
                    m_idx,
                    other.span(),
                    "functional-unsupported-expr",
                    "unsupported expression in functional `dsp`",
                );
                None
            }
        }
    }

    fn eval_ident(
        &mut self,
        m_idx: usize,
        name: &str,
        span: Span,
        env: &HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if let Some(b) = env.get(name) {
            return self.force_val(m_idx, span, b.val.clone());
        }
        if name == "undefined" {
            return Some(Val::Undefined);
        }
        if name == "Infinity" {
            return Some(Val::Sig(self.push_node(SigNode::Const(f64::INFINITY))));
        }
        if name == "NaN" {
            return Some(Val::Sig(self.push_node(SigNode::Const(f64::NAN))));
        }
        // Read-only `host` context object imported from `"gedk/core"` or `"gedk/std"` (or unshadowed `host`).
        if self.std_builtins[m_idx].get(name) == Some(&"host")
            || (name == "host"
                && !self.module_decls[m_idx].contains_key(name)
                && !self.module_imports[m_idx].contains_key(name))
        {
            return Some(Val::HostContext);
        }
        // Check module-level bindings & imports before retired globals so user symbols shadow cleanly.
        if let Some(b) = self.lookup_module_binding(m_idx, name, span) {
            if b.is_mutable_global {
                self.error_code(
                    m_idx,
                    span,
                    "functional-mutable-global",
                    format!(
                        "mutable global `{name}` cannot be accessed in functional `dsp`; use `const` or `feedback`"
                    ),
                );
                return None;
            }
            return Some(b.val);
        }
        // Check retired imperative globals/functions.
        if let Some((code, msg)) = crate::builtins::retired_symbol_diagnostic(name) {
            self.error_code(m_idx, span, code, msg);
            return None;
        }
        if is_forbidden_imperative_global(name) {
            self.error_code(
                m_idx,
                span,
                "functional-impure-access",
                format!(
                    "`{name}` is an imperative global and cannot be used inside functional `dsp`"
                ),
            );
            return None;
        }
        let file = &self.modules[m_idx].id;
        let already_unknown = self.diags.iter().any(|d| {
            d.file == *file
                && d.start_offset == span.start
                && d.end_offset == span.end
                && d.code.as_deref() == Some("unknown-name")
        });
        if !already_unknown {
            self.error_code(
                m_idx,
                span,
                "functional-unknown-ident",
                format!("unknown identifier `{name}` in functional `dsp`"),
            );
        }
        None
    }

    fn expect_sig(&mut self, m_idx: usize, span: Span, val: Val<'a>) -> Option<SigId> {
        let val = self.force_val(m_idx, span, val)?;
        match val {
            Val::Sig(s) => Some(s),
            Val::Param(_) => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-type-error",
                    "read a `Param` handle's value with `.value`",
                );
                None
            }
            Val::AudioAsset(_) => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-type-error",
                    "read an `AudioAsset` sample with `audioTable(asset, frame, channel?)` or metadata via `.length`, `.sampleRate`, or `.channels`",
                );
                None
            }
            Val::Str(_) => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-type-error",
                    "expected a numeric `Signal`, found string",
                );
                None
            }
            Val::SignalBuffer(_) => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-type-error",
                    "cannot use a `SignalBuffer` as a scalar `Signal`",
                );
                None
            }
            Val::Object(_) => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-type-error",
                    "expected a scalar `Signal`, found an object",
                );
                None
            }
            Val::NonNumeric(kind) => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-type-error",
                    format!("expected a numeric `Signal`, found {kind}"),
                );
                None
            }
            Val::Bus(b) => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-type-error",
                    format!(
                        "expected a scalar `Signal`, found `SignalBus<{}>` (use `.value()` for mono or `.map(...)`)",
                        b.len()
                    ),
                );
                None
            }
            _ => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-type-error",
                    "expected a numeric `Signal`",
                );
                None
            }
        }
    }

    fn expect_bus(&mut self, m_idx: usize, span: Span, val: Val<'a>) -> Option<Vec<SigId>> {
        match val {
            Val::Bus(sigs) => Some(sigs),
            _ => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-type-error",
                    "expected a `SignalBus<N>`",
                );
                None
            }
        }
    }

    fn expect_const_usize(
        &mut self,
        m_idx: usize,
        span: Span,
        val: Val<'a>,
        what: &str,
        allow_zero: bool,
    ) -> Option<usize> {
        let sig = self.expect_sig(m_idx, span, val)?;
        let Some(v) = self.try_const_value(sig) else {
            self.error_code(
                m_idx,
                span,
                "functional-non-constant",
                format!("{what} must be a compile-time constant integer"),
            );
            return None;
        };
        if !v.is_finite() || v.fract() != 0.0 || v < 0.0 || (!allow_zero && v == 0.0) {
            self.error_code(
                m_idx,
                span,
                "functional-invalid-size",
                format!(
                    "{what} must be a {} compile-time integer, found {v}",
                    if allow_zero { "non-negative" } else { "positive" }
                ),
            );
            return None;
        }
        if v > (usize::MAX as f64) {
            self.error_code(
                m_idx,
                span,
                "functional-invalid-size",
                format!("{what} overflows integer limits"),
            );
            return None;
        }
        Some(v as usize)
    }

    fn eval_unary_expr(
        &mut self,
        m_idx: usize,
        u: &'a UnaryExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        let arg = self.eval_expr(m_idx, &u.argument, env)?;
        if u.operator == UnaryOperator::Typeof {
            let arg = self.force_val(m_idx, u.argument.span(), arg)?;
            let ty = match arg {
                Val::Undefined => "undefined",
                Val::Str(_) => "string",
                Val::Closure(_) => "function",
                Val::Sig(_) => "number",
                Val::Bus(_)
                | Val::Tuple(_)
                | Val::Object(_)
                | Val::SignalBuffer(_)
                | Val::Param(_)
                | Val::AudioAsset(_)
                | Val::HostContext
                | Val::NonNumeric(_) => "object",
                Val::DeferredExpr(_) | Val::ForbiddenUiState { .. } => {
                    unreachable!("force_val resolves DeferredExpr and rejects ForbiddenUiState")
                }
            };
            return Some(Val::Str(ty.to_string()));
        }
        if u.operator == UnaryOperator::LogicalNot
            && let Some(t) = self.try_const_truthy(&arg)
            && !matches!(arg, Val::Sig(_))
        {
            return Some(Val::Sig(
                self.push_node(SigNode::Const(if t { 0.0 } else { 1.0 })),
            ));
        }
        let sig = self.expect_sig(m_idx, u.argument.span(), arg)?;
        let node = match u.operator {
            UnaryOperator::UnaryNegation => SigNode::Unary(UnaryOp::Neg, sig),
            UnaryOperator::UnaryPlus => return Some(Val::Sig(sig)),
            UnaryOperator::LogicalNot => SigNode::Unary(UnaryOp::Not, sig),
            UnaryOperator::BitwiseNot => SigNode::Unary(UnaryOp::BitNot, sig),
            _ => {
                self.error_code(
                    m_idx,
                    u.span,
                    "functional-unsupported-expr",
                    "unsupported unary operator in functional `dsp`",
                );
                return None;
            }
        };
        Some(Val::Sig(self.push_node(node)))
    }

    fn eval_binary_expr(
        &mut self,
        m_idx: usize,
        b: &'a BinaryExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        let lhs = self.eval_expr(m_idx, &b.left, env)?;
        let rhs = self.eval_expr(m_idx, &b.right, env)?;
        if matches!(
            b.operator,
            BinaryOperator::Equality
                | BinaryOperator::StrictEquality
                | BinaryOperator::Inequality
                | BinaryOperator::StrictInequality
        ) {
            let eq = match (&lhs, &rhs) {
                (Val::Str(a), Val::Str(c)) => Some(a == c),
                (Val::Undefined, Val::Undefined) => Some(true),
                (Val::Undefined, _) | (_, Val::Undefined) => Some(false),
                (Val::NonNumeric("null"), Val::NonNumeric("null")) => Some(true),
                (Val::NonNumeric("null"), _) | (_, Val::NonNumeric("null")) => Some(false),
                _ => None,
            };
            if let Some(is_eq) = eq {
                let res = matches!(
                    b.operator,
                    BinaryOperator::Equality | BinaryOperator::StrictEquality
                ) == is_eq;
                return Some(Val::Sig(
                    self.push_node(SigNode::Const(if res { 1.0 } else { 0.0 })),
                ));
            }
        }
        let l = self.expect_sig(m_idx, b.left.span(), lhs)?;
        let r = self.expect_sig(m_idx, b.right.span(), rhs)?;
        let op = match b.operator {
            BinaryOperator::Addition => BinaryOp::Add,
            BinaryOperator::Subtraction => BinaryOp::Sub,
            BinaryOperator::Multiplication => BinaryOp::Mul,
            BinaryOperator::Division => BinaryOp::Div,
            BinaryOperator::Remainder => BinaryOp::Mod,
            BinaryOperator::Exponential => BinaryOp::Pow,
            BinaryOperator::Equality | BinaryOperator::StrictEquality => BinaryOp::Eq,
            BinaryOperator::Inequality | BinaryOperator::StrictInequality => BinaryOp::Ne,
            BinaryOperator::LessThan => BinaryOp::Lt,
            BinaryOperator::LessEqualThan => BinaryOp::Le,
            BinaryOperator::GreaterThan => BinaryOp::Gt,
            BinaryOperator::GreaterEqualThan => BinaryOp::Ge,
            BinaryOperator::BitwiseAnd => BinaryOp::BitAnd,
            BinaryOperator::BitwiseOR => BinaryOp::BitOr,
            BinaryOperator::BitwiseXOR => BinaryOp::BitXor,
            BinaryOperator::ShiftLeft => BinaryOp::Shl,
            BinaryOperator::ShiftRight => BinaryOp::Shr,
            _ => {
                self.error_code(
                    m_idx,
                    b.span,
                    "functional-unsupported-expr",
                    "unsupported binary operator in functional `dsp`",
                );
                return None;
            }
        };
        Some(Val::Sig(self.push_node(SigNode::Binary(op, l, r))))
    }

    fn eval_logical_expr(
        &mut self,
        m_idx: usize,
        l: &'a LogicalExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        let lhs_val = self.eval_expr(m_idx, &l.left, env)?;
        if l.operator == LogicalOperator::Coalesce {
            return match lhs_val {
                Val::Undefined | Val::NonNumeric("null") => self.eval_expr(m_idx, &l.right, env),
                other => Some(other),
            };
        }
        if let Some(known) = self.try_const_truthy(&lhs_val) {
            match l.operator {
                LogicalOperator::And => {
                    return if known {
                        self.eval_expr(m_idx, &l.right, env)
                    } else {
                        Some(lhs_val)
                    };
                }
                LogicalOperator::Or => {
                    return if known {
                        Some(lhs_val)
                    } else {
                        self.eval_expr(m_idx, &l.right, env)
                    };
                }
                LogicalOperator::Coalesce => unreachable!(),
            }
        }
        let lhs = self.expect_sig(m_idx, l.left.span(), lhs_val)?;
        let before = self.stateful_checkpoint();
        let rhs_val = self.eval_expr(m_idx, &l.right, env)?;
        let after = self.stateful_checkpoint();
        if after != before {
            self.error_code(
                m_idx,
                l.span,
                "functional-stateful-branch",
                "stateful primitives (`z1`, `delay`, `feedback`, taps) cannot appear inside non-strict `&&`/`||`; use `select` / `.select()`",
            );
            return None;
        }
        let rhs = self.expect_sig(m_idx, l.right.span(), rhs_val)?;
        let node = match l.operator {
            LogicalOperator::And => SigNode::Select {
                cond: lhs,
                when_true: rhs,
                when_false: lhs,
            },
            LogicalOperator::Or => SigNode::Select {
                cond: lhs,
                when_true: lhs,
                when_false: rhs,
            },
            LogicalOperator::Coalesce => unreachable!(),
        };
        Some(Val::Sig(self.push_node(node)))
    }

    fn eval_cond_expr(
        &mut self,
        m_idx: usize,
        c: &'a ConditionalExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        let test_val = self.eval_expr(m_idx, &c.test, env)?;
        if let Some(known) = self.try_const_truthy(&test_val) {
            return if known {
                self.eval_expr(m_idx, &c.consequent, env)
            } else {
                self.eval_expr(m_idx, &c.alternate, env)
            };
        }
        let test_sig = self.expect_sig(m_idx, c.test.span(), test_val)?;
        let before = self.stateful_checkpoint();
        let t_val = self.eval_expr(m_idx, &c.consequent, env)?;
        let f_val = self.eval_expr(m_idx, &c.alternate, env)?;
        let after = self.stateful_checkpoint();
        if after != before {
            self.error_code(
                m_idx,
                c.span,
                "functional-stateful-branch",
                "stateful primitives (`z1`, `delay`, `feedback`, taps) cannot appear inside non-strict `?:`; use `select` / `.select()`",
            );
            return None;
        }
        self.build_select(m_idx, c.span, test_sig, t_val, f_val)
    }

    fn build_select(
        &mut self,
        m_idx: usize,
        span: Span,
        cond: SigId,
        t_val: Val<'a>,
        f_val: Val<'a>,
    ) -> Option<Val<'a>> {
        match (t_val, f_val) {
            (Val::Sig(t), Val::Sig(f)) => Some(Val::Sig(self.push_node(SigNode::Select {
                cond,
                when_true: t,
                when_false: f,
            }))),
            (Val::Bus(ts), Val::Bus(fs)) => {
                if ts.len() != fs.len() {
                    self.error_code(
                        m_idx,
                        span,
                        "functional-invalid-bus-op",
                        format!(
                            "`select` branches must have matching channel counts ({} vs {})",
                            ts.len(),
                            fs.len()
                        ),
                    );
                    return None;
                }
                let out = ts
                    .into_iter()
                    .zip(fs)
                    .map(|(t, f)| {
                        self.push_node(SigNode::Select {
                            cond,
                            when_true: t,
                            when_false: f,
                        })
                    })
                    .collect();
                Some(Val::Bus(out))
            }
            _ => {
                self.error_code(
                    m_idx,
                    span,
                    "functional-type-error",
                    "`select` / `?:` branches must both be `Signal` or matching `SignalBus<N>`",
                );
                None
            }
        }
    }

    fn eval_chain_element(
        &mut self,
        m_idx: usize,
        elem: &'a ChainElement<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<(Val<'a>, bool)> {
        match elem {
            ChainElement::TSNonNullExpression(nn) => {
                self.eval_chain_inner_expr(m_idx, &nn.expression, env)
            }
            ChainElement::StaticMemberExpression(mem) => {
                let (obj, short) = self.eval_chain_inner_expr(m_idx, &mem.object, env)?;
                if short {
                    return Some((Val::Undefined, true));
                }
                if mem.optional && matches!(obj, Val::Undefined | Val::NonNumeric("null")) {
                    return Some((Val::Undefined, true));
                }
                let val = self.eval_static_member_on_val(m_idx, obj, mem, true)?;
                Some((val, false))
            }
            ChainElement::ComputedMemberExpression(mem) => {
                let (obj, short) = self.eval_chain_inner_expr(m_idx, &mem.object, env)?;
                if short {
                    return Some((Val::Undefined, true));
                }
                if mem.optional && matches!(obj, Val::Undefined | Val::NonNumeric("null")) {
                    return Some((Val::Undefined, true));
                }
                let idx_val = self.eval_expr(m_idx, &mem.expression, env)?;
                let val = self.eval_computed_member_on_val(m_idx, obj, idx_val, mem)?;
                Some((val, false))
            }
            ChainElement::CallExpression(call) => {
                let (callee_val, short) = self.eval_chain_inner_expr(m_idx, &call.callee, env)?;
                if short {
                    return Some((Val::Undefined, true));
                }
                if call.optional && matches!(callee_val, Val::Undefined | Val::NonNumeric("null")) {
                    return Some((Val::Undefined, true));
                }
                let callee_val = self.force_val(m_idx, call.span, callee_val)?;
                let Val::Closure(closure) = callee_val else {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-impure-call",
                        "callee is not a callable pure function in functional `dsp`",
                    );
                    return None;
                };
                let args = self.eval_call_args(m_idx, call, env)?;
                let res = self.invoke_closure(m_idx, call.span, &closure, args)?;
                Some((res, false))
            }
            ChainElement::PrivateFieldExpression(pf) => {
                self.error_code(
                    m_idx,
                    pf.span,
                    "functional-unsupported-expr",
                    "private fields are not supported in functional `dsp`",
                );
                None
            }
        }
    }

    fn eval_chain_inner_expr(
        &mut self,
        m_idx: usize,
        expr: &'a Expression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<(Val<'a>, bool)> {
        let expr = strip_ts_expr(expr);
        match expr {
            Expression::StaticMemberExpression(mem) => {
                let (obj, short) = self.eval_chain_inner_expr(m_idx, &mem.object, env)?;
                if short {
                    return Some((Val::Undefined, true));
                }
                if mem.optional && matches!(obj, Val::Undefined | Val::NonNumeric("null")) {
                    return Some((Val::Undefined, true));
                }
                let val = self.eval_static_member_on_val(m_idx, obj, mem, mem.optional)?;
                Some((val, false))
            }
            Expression::ComputedMemberExpression(mem) => {
                let (obj, short) = self.eval_chain_inner_expr(m_idx, &mem.object, env)?;
                if short {
                    return Some((Val::Undefined, true));
                }
                if mem.optional && matches!(obj, Val::Undefined | Val::NonNumeric("null")) {
                    return Some((Val::Undefined, true));
                }
                let idx_val = self.eval_expr(m_idx, &mem.expression, env)?;
                let val = self.eval_computed_member_on_val(m_idx, obj, idx_val, mem)?;
                Some((val, false))
            }
            Expression::ChainExpression(c) => self.eval_chain_element(m_idx, &c.expression, env),
            other => {
                let val = self.eval_expr(m_idx, other, env)?;
                Some((val, false))
            }
        }
    }

    fn eval_static_member_opt(
        &mut self,
        m_idx: usize,
        mem: &'a StaticMemberExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
        optional_missing: bool,
    ) -> Option<Val<'a>> {
        let prop = mem.property.name.as_str();
        if let Expression::Identifier(obj_id) = strip_ts_expr(&mem.object) {
            match obj_id.name.as_str() {
                "Math" => {
                    let c = match prop {
                        "PI" => std::f64::consts::PI,
                        "E" => std::f64::consts::E,
                        "LN2" => std::f64::consts::LN_2,
                        "LN10" => std::f64::consts::LN_10,
                        "LOG2E" => std::f64::consts::LOG2_E,
                        "LOG10E" => std::f64::consts::LOG10_E,
                        "SQRT2" => std::f64::consts::SQRT_2,
                        "SQRT1_2" => std::f64::consts::FRAC_1_SQRT_2,
                        _ => {
                            self.error_code(
                                m_idx,
                                mem.span,
                                "functional-disallowed-builtin",
                                format!("`Math.{prop}` is not in the functional DSP pure-math allowlist"),
                            );
                            return None;
                        }
                    };
                    return Some(Val::Sig(self.push_node(SigNode::Const(c))));
                }
                "_global" => {
                    let (code, msg) = crate::builtins::retired_symbol_diagnostic("_global").unwrap();
                    self.error_code(m_idx, mem.span, code, msg);
                    return None;
                }
                _ => {}
            }
        }
        let obj = self.eval_expr(m_idx, &mem.object, env)?;
        self.eval_static_member_on_val(m_idx, obj, mem, optional_missing || mem.optional)
    }

    fn eval_static_member_on_val(
        &mut self,
        m_idx: usize,
        obj: Val<'a>,
        mem: &'a StaticMemberExpression<'a>,
        optional_missing: bool,
    ) -> Option<Val<'a>> {
        let obj = self.force_val(m_idx, mem.object.span(), obj)?;
        let prop = mem.property.name.as_str();
        match (obj, prop) {
            (Val::HostContext, prop) => {
                let hv = match prop {
                    "sampleRate" => HostVar::Srate,
                    "blockSize" => HostVar::SamplesBlock,
                    "tempo" => HostVar::Tempo,
                    "playState" => HostVar::PlayState,
                    "playPosition" => HostVar::PlayPosition,
                    "beatPosition" => HostVar::BeatPosition,
                    "timeSigNum" => HostVar::TsNum,
                    "timeSigDenom" => HostVar::TsDenom,
                    _ => {
                        self.error_code(
                            m_idx,
                            mem.property.span,
                            "unknown-host-property",
                            format!(
                                "`host` has no property `{prop}`; supported properties are `sampleRate`, `blockSize`, `tempo`, `playState`, `playPosition`, `beatPosition`, `timeSigNum`, `timeSigDenom`"
                            ),
                        );
                        return None;
                    }
                };
                if self.in_rdtable_init.is_some() && hv != HostVar::Srate {
                    self.error_code(
                        m_idx,
                        mem.span,
                        "functional-rdtable-impure-init",
                        format!(
                            "`rdtable` initializer cannot read `host.{prop}`; only the table index, constants, config items, and `host.sampleRate` are allowed"
                        ),
                    );
                    return None;
                }
                Some(Val::Sig(self.push_node(SigNode::Host(hv))))
            }
            (Val::Object(fields), prop) => {
                if let Some((_, _, _, v)) = fields.into_iter().find(|(k, _, _, _)| k == prop) {
                    self.force_val(m_idx, mem.property.span, v)
                } else if optional_missing {
                    Some(Val::Undefined)
                } else {
                    self.error_code(
                        m_idx,
                        mem.property.span,
                        "functional-missing-param",
                        format!("property `{prop}` does not exist on parameter object"),
                    );
                    None
                }
            }
            (Val::Param(idx), "value") => {
                Some(Val::Sig(self.push_node(SigNode::Slider(idx))))
            }
            (Val::AudioAsset(aid), "length") => {
                let frames = self.program.audio_assets[aid].frames as f64;
                Some(Val::Sig(self.push_node(SigNode::Const(frames))))
            }
            (Val::AudioAsset(aid), "sampleRate") => {
                let sr = self.program.audio_assets[aid].sample_rate as f64;
                Some(Val::Sig(self.push_node(SigNode::Const(sr))))
            }
            (Val::AudioAsset(aid), "channels") => {
                let ch = self.program.audio_assets[aid].channels as f64;
                Some(Val::Sig(self.push_node(SigNode::Const(ch))))
            }
            (Val::AudioAsset(_), _) => {
                self.error_code(
                    m_idx,
                    mem.span,
                    "functional-unsupported-expr",
                    format!(
                        "`AudioAsset` has no property `.{prop}`; use `.length`, `.sampleRate`, `.channels`, or `audioTable(asset, frame, channel?)`"
                    ),
                );
                None
            }
            (Val::Bus(sigs), "length") => {
                Some(Val::Sig(self.push_node(SigNode::Const(sigs.len() as f64))))
            }
            (Val::Tuple(items), "length") => {
                Some(Val::Sig(self.push_node(SigNode::Const(items.len() as f64))))
            }
            _ => {
                self.error_code(
                    m_idx,
                    mem.span,
                    "functional-unsupported-expr",
                    format!("unsupported property access `.{prop}` in functional `dsp`"),
                );
                None
            }
        }
    }

    fn eval_computed_member(
        &mut self,
        m_idx: usize,
        mem: &'a ComputedMemberExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        let obj = self.eval_expr(m_idx, &mem.object, env)?;
        let idx_val = self.eval_expr(m_idx, &mem.expression, env)?;
        self.eval_computed_member_on_val(m_idx, obj, idx_val, mem)
    }

    fn eval_computed_member_on_val(
        &mut self,
        m_idx: usize,
        obj: Val<'a>,
        idx_val: Val<'a>,
        mem: &'a ComputedMemberExpression<'a>,
    ) -> Option<Val<'a>> {
        let obj = self.force_val(m_idx, mem.object.span(), obj)?;
        match obj {
            Val::Bus(sigs) => {
                let i = self.expect_const_usize(
                    m_idx,
                    mem.expression.span(),
                    idx_val,
                    "SignalBus index",
                    true,
                )?;
                if i >= sigs.len() {
                    self.error_code(
                        m_idx,
                        mem.span,
                        "functional-index-out-of-bounds",
                        format!("SignalBus index {i} out of bounds for width {}", sigs.len()),
                    );
                    return None;
                }
                Some(Val::Sig(sigs[i]))
            }
            Val::Tuple(items) => {
                let i = self.expect_const_usize(
                    m_idx,
                    mem.expression.span(),
                    idx_val,
                    "tuple index",
                    true,
                )?;
                if i >= items.len() {
                    self.error_code(
                        m_idx,
                        mem.span,
                        "functional-index-out-of-bounds",
                        format!("tuple index {i} out of bounds for length {}", items.len()),
                    );
                    return None;
                }
                self.force_val(m_idx, mem.span, items[i].clone())
            }
            _ => {
                self.error_code(
                    m_idx,
                    mem.span,
                    "functional-unsupported-expr",
                    "indexing is only supported on `SignalBus<N>` and tuples in functional `dsp`",
                );
                None
            }
        }
    }

    fn eval_call_expr(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        let callee = strip_ts_expr(&call.callee);

        // 1. `Math.<fn>(...)`
        if let Expression::StaticMemberExpression(mem) = callee
            && let Expression::Identifier(obj_id) = strip_ts_expr(&mem.object)
            && obj_id.name.as_str() == "Math"
        {
            return self.eval_math_call(m_idx, mem.property.name.as_str(), call, env);
        }

        // 2. Method calls on `SignalBus<N>` or callable members on static `Val::Object`
        if let Expression::StaticMemberExpression(mem) = callee {
            let receiver = self.eval_expr(m_idx, &mem.object, env)?;
            let receiver = self.force_val(m_idx, mem.object.span(), receiver)?;
            let method = mem.property.name.as_str();
            return match receiver {
                Val::Bus(sigs) => self.eval_bus_method(m_idx, sigs, method, call, env),
                Val::Object(fields) => {
                    if let Some((_, _, _, v)) = fields.into_iter().find(|(k, _, _, _)| k == method)
                    {
                        let v = self.force_val(m_idx, mem.property.span, v)?;
                        match v {
                            Val::Closure(closure) => {
                                let args = self.eval_call_args(m_idx, call, env)?;
                                self.invoke_closure(m_idx, call.span, &closure, args)
                            }
                            _ => {
                                self.error_code(
                                    m_idx,
                                    call.span,
                                    "functional-impure-call",
                                    format!(
                                        "property `.{method}` is not a callable pure function in functional `dsp`"
                                    ),
                                );
                                None
                            }
                        }
                    } else {
                        self.error_code(
                            m_idx,
                            mem.property.span,
                            "functional-missing-param",
                            format!("property `{method}` does not exist on object"),
                        );
                        None
                    }
                }
                _ => {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-impure-call",
                        format!("unsupported method call `.{method}()` in functional `dsp`"),
                    );
                    None
                }
            };
        }

        // 3. Builtin functional primitives & bare pure math functions
        if let Expression::Identifier(id) = callee {
            let name = id.name.as_str();
            let builtin_name = if !env.contains_key(name) {
                self.std_builtins[m_idx].get(name).copied().or_else(|| {
                    (!self.module_decls[m_idx].contains_key(name)
                        && !self.module_imports[m_idx].contains_key(name))
                    .then_some(name)
                })
            } else {
                None
            };
            if let Some(name) = builtin_name {
                let res = match name {
                    "bus" => Some(self.eval_prim_bus(m_idx, call, env)),
                    "z1" => Some(self.eval_prim_z1(m_idx, call, env)),
                    "delay" => Some(self.eval_prim_delay(m_idx, call, env)),
                    "feedback" => Some(self.eval_prim_feedback(m_idx, call, env)),
                    "rdtable" => Some(self.eval_prim_rdtable(m_idx, call, env)),
                    "audioTable" => Some(self.eval_prim_audio_table(m_idx, call, env)),
                    "select" => Some(self.eval_prim_select(m_idx, call, env)),
                    "ringBuffer" => Some(self.eval_prim_ring_buffer(m_idx, call, env)),
                    "indexedBuffer" => Some(self.eval_prim_indexed_buffer(m_idx, call, env)),
                    "midiGate" => Some(self.eval_prim_midi0(m_idx, call, name, MidiSignal::MonoGate)),
                    "midiNote" => Some(self.eval_prim_midi0(m_idx, call, name, MidiSignal::MonoNote)),
                    "midiFreq" => Some(self.eval_prim_midi0(m_idx, call, name, MidiSignal::MonoFreq)),
                    "midiVelocity" => {
                        Some(self.eval_prim_midi0(m_idx, call, name, MidiSignal::MonoVelocity))
                    }
                    "midiTrigger" => {
                        Some(self.eval_prim_midi0(m_idx, call, name, MidiSignal::MonoTrigger))
                    }
                    "midiBend" => Some(self.eval_prim_midi0(m_idx, call, name, MidiSignal::Bend)),
                    "midiAftertouch" => {
                        Some(self.eval_prim_midi0(m_idx, call, name, MidiSignal::Aftertouch))
                    }
                    "midiModWheel" => Some(self.eval_prim_midi0(m_idx, call, name, MidiSignal::Cc(1))),
                    "midiCc" => Some(self.eval_prim_midi_cc(m_idx, call, env)),
                    "midiVoiceGate" => {
                        Some(self.eval_prim_midi_voice(m_idx, call, env, name, VoiceMidiField::Gate))
                    }
                    "midiVoiceNote" => {
                        Some(self.eval_prim_midi_voice(m_idx, call, env, name, VoiceMidiField::Note))
                    }
                    "midiVoiceFreq" => {
                        Some(self.eval_prim_midi_voice(m_idx, call, env, name, VoiceMidiField::Freq))
                    }
                    "midiVoiceVelocity" => Some(self.eval_prim_midi_voice(
                        m_idx,
                        call,
                        env,
                        name,
                        VoiceMidiField::Velocity,
                    )),
                    "midiVoiceTrigger" => Some(self.eval_prim_midi_voice(
                        m_idx,
                        call,
                        env,
                        name,
                        VoiceMidiField::Trigger,
                    )),
                    _ => None,
                };
                if let Some(val) = res {
                    return val;
                }
                if let Some((code, msg)) = crate::builtins::retired_symbol_diagnostic(name) {
                    self.error_code(m_idx, call.span, code, msg);
                    return None;
                }
                self.error_code(
                    m_idx,
                    call.span,
                    "functional-disallowed-builtin",
                    format!(
                        "`{name}` is not allowed inside functional `dsp` (outside the closed pure-math allowlist)"
                    ),
                );
                return None;
            }
        }

        // 4. User closure / helper function call
        let fn_val = self.eval_expr(m_idx, callee, env)?;
        let fn_val = self.force_val(m_idx, call.span, fn_val)?;
        let Val::Closure(closure) = fn_val else {
            self.error_code(
                m_idx,
                call.span,
                "functional-impure-call",
                "callee is not a callable pure function in functional `dsp`",
            );
            return None;
        };
        let closure_mod_id = self.modules[closure.module].id.as_str();
        if matches!(closure_mod_id, "@gedk/core/index.gedk" | "@gedk/std/index.gedk") {
            match closure.name.as_deref() {
                Some("fftMagnitude") => return self.eval_prim_fft_magnitude(m_idx, call, env),
                Some("audioTable") => return self.eval_prim_audio_table(m_idx, call, env),
                _ => {}
            }
        }
        if matches!(closure_mod_id, "@gedk/hooks/index.gedk" | "@gedk/std/index.gedk")
            && closure.name.as_deref() == Some("useAudioAsset")
        {
            self.error_code(
                m_idx,
                call.span,
                "use-audio-asset-in-dsp",
                "`useAudioAsset` cannot be called inside functional DSP; call `useAudioAsset(...)` in your component and pass the handle via `useDsp` params",
            );
            return None;
        }
        let args = self.eval_call_args(m_idx, call, env)?;
        self.invoke_closure(m_idx, call.span, &closure, args)
    }

    fn eval_call_args(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Vec<Val<'a>>> {
        let mut args = Vec::with_capacity(call.arguments.len());
        for a in &call.arguments {
            match a {
                Argument::SpreadElement(sp) => {
                    let v = self.eval_expr(m_idx, &sp.argument, env)?;
                    let v = self.force_val(m_idx, sp.span, v)?;
                    match v {
                        Val::Tuple(items) => args.extend(items),
                        Val::Bus(sigs) => args.extend(sigs.into_iter().map(Val::Sig)),
                        _ => {
                            self.error_code(
                                m_idx,
                                sp.span,
                                "functional-unsupported-expr",
                                "spread argument expects a tuple or `SignalBus<N>`",
                            );
                            return None;
                        }
                    }
                }
                _ => {
                    let e = a.as_expression()?;
                    args.push(self.eval_expr(m_idx, e, env)?);
                }
            }
        }
        Some(args)
    }

    fn invoke_closure(
        &mut self,
        call_m: usize,
        call_span: Span,
        closure: &Rc<Closure<'a>>,
        args: Vec<Val<'a>>,
    ) -> Option<Val<'a>> {
        if self.call_stack.len() >= MAX_CALL_DEPTH {
            self.error_code(
                call_m,
                call_span,
                "functional-budget-exceeded",
                format!("functional DSP call recursion exceeded limit ({MAX_CALL_DEPTH})"),
            );
            return None;
        }
        let closure_mod_id = self.modules[closure.module].id.as_str();
        if matches!(closure_mod_id, "@gedk/core/index.gedk" | "@gedk/std/index.gedk") {
            match closure.name.as_deref() {
                Some("fftMagnitude") => {
                    return self.eval_prim_fft_magnitude_vals(call_m, call_span, args);
                }
                Some("audioTable") => {
                    return self.eval_prim_audio_table_vals(call_m, call_span, args);
                }
                _ => {}
            }
        }
        if matches!(closure_mod_id, "@gedk/hooks/index.gedk" | "@gedk/std/index.gedk")
            && closure.name.as_deref() == Some("useAudioAsset")
        {
            self.error_code(
                call_m,
                call_span,
                "use-audio-asset-in-dsp",
                "`useAudioAsset` cannot be called inside functional DSP; call `useAudioAsset(...)` in your component and pass the handle via `useDsp` params",
            );
            return None;
        }
        let label = closure
            .name
            .as_deref()
            .map(|n| format!("called `{n}` here"))
            .unwrap_or_else(|| "called closure here".to_string());
        self.call_stack.push((call_m, call_span, label));

        let mut env = closure.captured.clone();
        if let Some(self_name) = &closure.name {
            env.entry(self_name.clone()).or_insert_with(|| Binding {
                val: Val::Closure(Rc::clone(closure)),
                mutable: false,
                is_mutable_global: false,
            });
        }
        let params = match closure.body {
            ClosureBody::Func(f) => &f.params,
            ClosureBody::Arrow(a) => &a.params,
        };
        for (i, p) in params.items.iter().enumerate() {
            let mut v = args.get(i).cloned().unwrap_or(Val::Undefined);
            if matches!(v, Val::Undefined)
                && let Some(init) = &p.initializer
            {
                let Some(def) = self.eval_expr(closure.module, init, &mut env) else {
                    self.call_stack.pop();
                    return None;
                };
                v = def;
            }
            if !self.bind_pattern(closure.module, &p.pattern, v, false, &mut env) {
                self.call_stack.pop();
                return None;
            }
        }
        if let Some(rest) = &params.rest {
            let rest_vals = if args.len() > params.items.len() {
                args[params.items.len()..].to_vec()
            } else {
                Vec::new()
            };
            if !self.bind_pattern(
                closure.module,
                &rest.rest.argument,
                Val::Tuple(rest_vals),
                false,
                &mut env,
            ) {
                self.call_stack.pop();
                return None;
            }
        }

        let res = match closure.body {
            ClosureBody::Func(f) => {
                if let Some(body) = &f.body {
                    self.eval_block(closure.module, &body.statements, &mut env)
                } else {
                    Some(Val::Undefined)
                }
            }
            ClosureBody::Arrow(a) => match &a.body {
                ArrowFunctionBody::FunctionBody(b) => {
                    self.eval_block(closure.module, &b.statements, &mut env)
                }
                other => {
                    if let Some(e) = other.as_expression() {
                        self.eval_expr(closure.module, e, &mut env)
                    } else {
                        Some(Val::Undefined)
                    }
                }
            },
        };
        self.call_stack.pop();
        res
    }

    fn eval_math_call(
        &mut self,
        m_idx: usize,
        name: &str,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if let Some(f1) = MathFn1::from_name(name) {
            if call.arguments.len() != 1 {
                self.error_code(
                    m_idx,
                    call.span,
                    "functional-arity-mismatch",
                    format!("`{name}` takes 1 argument"),
                );
                return None;
            }
            let e = call.arguments[0].as_expression()?;
            let v = self.eval_expr(m_idx, e, env)?;
            let s = self.expect_sig(m_idx, e.span(), v)?;
            return Some(Val::Sig(self.push_node(SigNode::Math1(f1, s))));
        }
        if let Some(f2) = MathFn2::from_name(name) {
            // Support multi-arg Math.min / Math.max by folding left-to-right.
            if matches!(f2, MathFn2::Min | MathFn2::Max) && call.arguments.len() >= 2 {
                let mut acc: Option<SigId> = None;
                for arg in &call.arguments {
                    let e = arg.as_expression()?;
                    let v = self.eval_expr(m_idx, e, env)?;
                    let s = self.expect_sig(m_idx, e.span(), v)?;
                    acc = Some(match acc {
                        None => s,
                        Some(prev) => self.push_node(SigNode::Math2(f2, prev, s)),
                    });
                }
                return Some(Val::Sig(acc?));
            }
            if call.arguments.len() != 2 {
                self.error_code(
                    m_idx,
                    call.span,
                    "functional-arity-mismatch",
                    format!("`{name}` takes 2 arguments"),
                );
                return None;
            }
            let e0 = call.arguments[0].as_expression()?;
            let e1 = call.arguments[1].as_expression()?;
            let v0 = self.eval_expr(m_idx, e0, env)?;
            let v1 = self.eval_expr(m_idx, e1, env)?;
            let s0 = self.expect_sig(m_idx, e0.span(), v0)?;
            let s1 = self.expect_sig(m_idx, e1.span(), v1)?;
            return Some(Val::Sig(self.push_node(SigNode::Math2(f2, s0, s1))));
        }
        self.error_code(
            m_idx,
            call.span,
            "functional-disallowed-builtin",
            format!(
                "`Math.{name}` is not allowed inside functional `dsp` (outside the closed pure-math allowlist)"
            ),
        );
        None
    }

    fn eval_prim_bus(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        let mut sigs = Vec::new();
        for arg in &call.arguments {
            match arg {
                Argument::SpreadElement(sp) => {
                    let v = self.eval_expr(m_idx, &sp.argument, env)?;
                    match v {
                        Val::Bus(bs) => sigs.extend(bs),
                        Val::Tuple(ts) => {
                            for item in ts {
                                sigs.push(self.expect_sig(m_idx, sp.span, item)?);
                            }
                        }
                        _ => {
                            self.error_code(
                                m_idx,
                                sp.span,
                                "functional-invalid-bus-op",
                                "spread in `bus(...)` expects a `SignalBus<N>` or tuple",
                            );
                            return None;
                        }
                    }
                }
                _ => {
                    let e = arg.as_expression()?;
                    let v = self.eval_expr(m_idx, e, env)?;
                    sigs.push(self.expect_sig(m_idx, e.span(), v)?);
                }
            }
        }
        if sigs.len() > MAX_BUS_CHANNELS {
            self.error_code(
                m_idx,
                call.span,
                "functional-invalid-bus-op",
                format!(
                    "`SignalBus` width {} exceeds the {MAX_BUS_CHANNELS}-channel ceiling",
                    sigs.len()
                ),
            );
            return None;
        }
        Some(Val::Bus(sigs))
    }

    fn eval_prim_z1(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                "`z1` cannot be used inside an `rdtable` initializer",
            );
            return None;
        }
        if call.arguments.len() != 1 {
            self.error_code(m_idx, call.span, "functional-arity-mismatch", "`z1` takes 1 argument");
            return None;
        }
        let e = call.arguments[0].as_expression()?;
        let v = self.eval_expr(m_idx, e, env)?;
        let s = self.expect_sig(m_idx, e.span(), v)?;
        let one = self.push_node(SigNode::Const(1.0));
        let loc = self.loc(m_idx, call.span.start);
        Some(Val::Sig(self.push_node(SigNode::Delay {
            input: s,
            delay: one,
            max_samples: Some(1),
            pre_saturated: false,
            loc,
        })))
    }

    fn eval_prim_delay(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                "`delay` cannot be used inside an `rdtable` initializer",
            );
            return None;
        }
        if !(2..=3).contains(&call.arguments.len()) {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                "`delay` takes 2 or 3 arguments: `delay(x, samples, maxSamples?)`",
            );
            return None;
        }
        let e_in = call.arguments[0].as_expression()?;
        let e_del = call.arguments[1].as_expression()?;
        let v_in = self.eval_expr(m_idx, e_in, env)?;
        let v_del = self.eval_expr(m_idx, e_del, env)?;
        let s_in = self.expect_sig(m_idx, e_in.span(), v_in)?;
        let s_del = self.expect_sig(m_idx, e_del.span(), v_del)?;
        let max_samples = if let Some(arg2) = call.arguments.get(2) {
            let e_max = arg2.as_expression()?;
            let v_max = self.eval_expr(m_idx, e_max, env)?;
            if matches!(v_max, Val::Undefined) {
                None
            } else {
                let m = self.expect_const_usize(m_idx, e_max.span(), v_max, "delay maxSamples", true)?;
                if m > MAX_DELAY_SAMPLES_HARD {
                    self.error_code(
                        m_idx,
                        e_max.span(),
                        "functional-invalid-size",
                        format!("delay `maxSamples` ({m}) exceeds compiler limit ({MAX_DELAY_SAMPLES_HARD})"),
                    );
                    return None;
                }
                Some(m)
            }
        } else {
            None
        };
        let loc = self.loc(m_idx, call.span.start);
        Some(Val::Sig(self.push_node(SigNode::Delay {
            input: s_in,
            delay: s_del,
            max_samples,
            pre_saturated: false,
            loc,
        })))
    }

    fn eval_prim_midi0(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        name: &str,
        sig: MidiSignal,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                format!("`{name}` cannot be used inside an `rdtable` initializer"),
            );
            return None;
        }
        if !call.arguments.is_empty() {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                format!("`{name}` takes 0 arguments"),
            );
            return None;
        }
        Some(Val::Sig(self.push_node(SigNode::Midi(sig))))
    }

    fn eval_prim_midi_cc(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                "`midiCc` cannot be used inside an `rdtable` initializer",
            );
            return None;
        }
        if call.arguments.len() != 1 {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                "`midiCc` takes 1 argument: `midiCc(cc)`",
            );
            return None;
        }
        let e_cc = call.arguments[0].as_expression()?;
        let v_cc = self.eval_expr(m_idx, e_cc, env)?;
        let cc = self.expect_const_usize(m_idx, e_cc.span(), v_cc, "midiCc controller number", true)?;
        if cc > 127 {
            self.error_code(
                m_idx,
                e_cc.span(),
                "invalid-midi-cc",
                format!("`midiCc` controller number ({cc}) must be an integer in 0..=127"),
            );
            return None;
        }
        Some(Val::Sig(self.push_node(SigNode::Midi(MidiSignal::Cc(cc as u8)))))
    }

    fn eval_prim_midi_voice(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
        name: &str,
        field: VoiceMidiField,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                format!("`{name}` cannot be used inside an `rdtable` initializer"),
            );
            return None;
        }
        if call.arguments.len() != 2 {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                format!("`{name}` takes 2 arguments: `{name}(voice, voices)`"),
            );
            return None;
        }
        let e_voice = call.arguments[0].as_expression()?;
        let e_voices = call.arguments[1].as_expression()?;
        let v_voice = self.eval_expr(m_idx, e_voice, env)?;
        let v_voices = self.eval_expr(m_idx, e_voices, env)?;
        let voice = self.expect_const_usize(m_idx, e_voice.span(), v_voice, "MIDI voice index", true)?;
        let voices =
            self.expect_const_usize(m_idx, e_voices.span(), v_voices, "MIDI voice count", false)?;
        if voices == 0 || voices > MAX_POLY_VOICES {
            self.error_code(
                m_idx,
                e_voices.span(),
                "invalid-midi-voice",
                format!(
                    "`{name}` voice pool size ({voices}) must be an integer in 1..={MAX_POLY_VOICES}"
                ),
            );
            return None;
        }
        if voice >= voices {
            self.error_code(
                m_idx,
                e_voice.span(),
                "invalid-midi-voice",
                format!(
                    "`{name}` voice index ({voice}) must be in 0..{voices}"
                ),
            );
            return None;
        }
        if let Some(prev) = self.graph.poly_voice_count {
            if prev != voices {
                self.error_code(
                    m_idx,
                    e_voices.span(),
                    "conflicting-poly-voice-count",
                    format!(
                        "conflicting polyphonic voice pool sizes in one graph: previously declared {prev}, now {voices}"
                    ),
                );
                return None;
            }
        } else {
            self.graph.poly_voice_count = Some(voices);
        }
        Some(Val::Sig(self.push_node(SigNode::Midi(MidiSignal::Voice {
            voice: voice as u8,
            field,
        }))))
    }

    fn eval_prim_feedback(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                "`feedback` cannot be used inside an `rdtable` initializer",
            );
            return None;
        }
        if call.arguments.len() != 1 {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                "`feedback` takes 1 callback argument: `feedback((prev) => next)`",
            );
            return None;
        }
        let e = call.arguments[0].as_expression()?;
        let step_val = self.eval_expr(m_idx, e, env)?;
        let Val::Closure(step) = step_val else {
            self.error_code(
                m_idx,
                e.span(),
                "functional-type-error",
                "`feedback` expects a callback function",
            );
            return None;
        };
        // Determine feedback width: check explicit type annotation `feedback<N>` or param pattern/annotation.
        let bus_width = call
            .type_arguments
            .as_ref()
            .and_then(|ta| ta.params.first())
            .and_then(|t| match t {
                TSType::TSLiteralType(lit) => match &lit.literal {
                    TSLiteral::NumericLiteral(n) if n.value >= 1.0 && n.value.fract() == 0.0 => {
                        Some(n.value as usize)
                    }
                    _ => None,
                },
                _ => None,
            })
            .or_else(|| {
                let params = match step.body {
                    ClosureBody::Func(f) => &f.params,
                    ClosureBody::Arrow(a) => &a.params,
                };
                params.items.first().and_then(|p| {
                    if let Some(ta) = &p.type_annotation
                        && let Some(w) = extract_signal_bus_width(&ta.type_annotation)
                    {
                        return Some(w);
                    }
                    if let BindingPattern::ArrayPattern(arr) = &p.pattern {
                        return Some(arr.elements.len());
                    }
                    None
                })
            });

        let group_id = RecGroupId(self.graph.rec_groups.len());
        let loc = self.loc(m_idx, call.span.start);

        if let Some(width) = bus_width {
            if width == 0 || width > MAX_BUS_CHANNELS {
                self.error_code(
                    m_idx,
                    call.span,
                    "functional-invalid-bus-op",
                    format!("`feedback` bus width must be in 1..={MAX_BUS_CHANNELS}, found {width}"),
                );
                return None;
            }
            self.graph.rec_groups.push(RecGroup {
                id: group_id,
                width,
                next: Vec::new(),
                loc,
            });
            let prev_sigs: Vec<SigId> = (0..width)
                .map(|lane| self.push_node(SigNode::RecPrev { group: group_id, lane }))
                .collect();
            let next_val = self.invoke_closure(m_idx, call.span, &step, vec![Val::Bus(prev_sigs)])?;
            let next_sigs = self.expect_bus(m_idx, call.span, next_val)?;
            if next_sigs.len() != width {
                self.error_code(
                    m_idx,
                    call.span,
                    "functional-arity-mismatch",
                    format!(
                        "`feedback` callback returned `SignalBus<{}>`, expected `SignalBus<{width}>`",
                        next_sigs.len()
                    ),
                );
                return None;
            }
            self.graph.rec_groups[group_id.0].next = next_sigs.clone();
            Some(Val::Bus(next_sigs))
        } else {
            // Scalar feedback: width = 1
            self.graph.rec_groups.push(RecGroup {
                id: group_id,
                width: 1,
                next: Vec::new(),
                loc,
            });
            let prev = self.push_node(SigNode::RecPrev {
                group: group_id,
                lane: 0,
            });
            let next_val = self.invoke_closure(m_idx, call.span, &step, vec![Val::Sig(prev)])?;
            let next_sig = self.expect_sig(m_idx, call.span, next_val)?;
            self.graph.rec_groups[group_id.0].next = vec![next_sig];
            Some(Val::Sig(next_sig))
        }
    }

    fn eval_prim_rdtable(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                "nested `rdtable` is not allowed inside an `rdtable` initializer",
            );
            return None;
        }
        if call.arguments.len() != 3 {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                "`rdtable` takes 3 arguments: `rdtable(size, init, index)`",
            );
            return None;
        }
        let e_size = call.arguments[0].as_expression()?;
        let e_init = call.arguments[1].as_expression()?;
        let e_idx = call.arguments[2].as_expression()?;
        let v_size = self.eval_expr(m_idx, e_size, env)?;
        let size = self.expect_const_usize(m_idx, e_size.span(), v_size, "`rdtable` size", false)?;
        if size > MAX_RDTABLE_SIZE {
            self.error_code(
                m_idx,
                e_size.span(),
                "functional-invalid-size",
                format!("`rdtable` size ({size}) exceeds compiler limit ({MAX_RDTABLE_SIZE})"),
            );
            return None;
        }
        let v_init = self.eval_expr(m_idx, e_init, env)?;
        let Val::Closure(init_fn) = v_init else {
            self.error_code(
                m_idx,
                e_init.span(),
                "functional-type-error",
                "`rdtable` second argument must be an initializer function `(index) => Signal`",
            );
            return None;
        };

        // Evaluate `init(TableIndex(table_id))` under strict table-init purity guards.
        let table_id = self.graph.tables.len();
        let loc = self.loc(m_idx, call.span.start);
        let idx_node = self.push_node(SigNode::TableIndex(table_id));
        let prev_guard = self.in_rdtable_init.replace(table_id);
        let before = self.stateful_checkpoint();
        let init_val = self.invoke_closure(m_idx, e_init.span(), &init_fn, vec![Val::Sig(idx_node)]);
        let after = self.stateful_checkpoint();
        self.in_rdtable_init = prev_guard;
        let init_val = init_val?;
        if after != before {
            self.error_code(
                m_idx,
                e_init.span(),
                "functional-rdtable-impure-init",
                "`rdtable` initializer cannot contain stateful primitives or panel taps",
            );
            return None;
        }
        let init_sig = self.expect_sig(m_idx, e_init.span(), init_val)?;
        // Also walk the constructed `init_sig` DAG to catch any captured audio input / slider /
        // transport / stateful signal that was closed over from an outer `const` binding!
        if let Some(offender) = self.find_impure_rdtable_capture(init_sig) {
            self.error_code(
                m_idx,
                e_init.span(),
                "functional-rdtable-impure-init",
                format!(
                    "`rdtable` initializer captured {offender}; only the table index, constants, config items, and `srate` are allowed"
                ),
            );
            return None;
        }

        self.graph.tables.push(RdTableDef {
            size,
            init_expr: init_sig,
            loc,
        });

        let v_idx = self.eval_expr(m_idx, e_idx, env)?;
        let s_idx = self.expect_sig(m_idx, e_idx.span(), v_idx)?;
        Some(Val::Sig(self.push_node(SigNode::RdTable {
            table: table_id,
            index: s_idx,
            loc,
        })))
    }

    fn find_impure_rdtable_capture(&self, root: SigId) -> Option<&'static str> {
        let mut stack = vec![root];
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            match self.graph.node(id) {
                SigNode::Const(_) | SigNode::TableIndex(_) => {}
                SigNode::Host(HostVar::Srate) => {}
                SigNode::Host(_) => return Some("a transport/host variable"),
                SigNode::Input(_) => return Some("an audio input"),
                SigNode::Slider(_) => return Some("a slider"),
                SigNode::Delay { .. } => return Some("a `delay`/`z1`"),
                SigNode::Midi(_) => return Some("a MIDI signal"),
                SigNode::RecPrev { .. } => return Some("a `feedback` state"),
                SigNode::RdTable { .. } => return Some("another `rdtable`"),
                SigNode::AudioTable { .. } => return Some("an `audioTable` lookup"),
                SigNode::Unary(_, a) | SigNode::Math1(_, a) => stack.push(*a),
                SigNode::Binary(_, a, b) | SigNode::Math2(_, a, b) => {
                    stack.push(*a);
                    stack.push(*b);
                }
                SigNode::Select {
                    cond,
                    when_true,
                    when_false,
                } => {
                    stack.push(*cond);
                    stack.push(*when_true);
                    stack.push(*when_false);
                }
            }
        }
        None
    }

    fn eval_prim_select(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if call.arguments.len() != 3 {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                "`select` takes 3 arguments: `select(cond, whenTrue, whenFalse)`",
            );
            return None;
        }
        let e_c = call.arguments[0].as_expression()?;
        let e_t = call.arguments[1].as_expression()?;
        let e_f = call.arguments[2].as_expression()?;
        let v_c = self.eval_expr(m_idx, e_c, env)?;
        let s_c = self.expect_sig(m_idx, e_c.span(), v_c)?;
        let v_t = self.eval_expr(m_idx, e_t, env)?;
        let v_f = self.eval_expr(m_idx, e_f, env)?;
        self.build_select(m_idx, call.span, s_c, v_t, v_f)
    }

    fn eval_bus_method(
        &mut self,
        m_idx: usize,
        sigs: Vec<SigId>,
        method: &str,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        let n = sigs.len();
        match method {
            "map" => {
                if call.arguments.len() != 1 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-arity-mismatch",
                        "`.map()` takes 1 callback argument",
                    );
                    return None;
                }
                let e = call.arguments[0].as_expression()?;
                let fval = self.eval_expr(m_idx, e, env)?;
                let Val::Closure(f) = fval else {
                    self.error_code(
                        m_idx,
                        e.span(),
                        "functional-type-error",
                        "`.map()` expects a callback function `(ch, index) => Signal`",
                    );
                    return None;
                };
                let mut out = Vec::with_capacity(n);
                for (i, ch) in sigs.into_iter().enumerate() {
                    let idx_sig = self.push_node(SigNode::Const(i as f64));
                    let res = self.invoke_closure(
                        m_idx,
                        call.span,
                        &f,
                        vec![Val::Sig(ch), Val::Sig(idx_sig)],
                    )?;
                    match res {
                        Val::Sig(s) => out.push(s),
                        _ => {
                            self.error_code(
                                m_idx,
                                call.span,
                                "functional-non-numeric-map",
                                "`SignalBus.map()` callback must return a numeric `Signal`",
                            );
                            return None;
                        }
                    }
                }
                Some(Val::Bus(out))
            }
            "pipe" => {
                if call.arguments.len() != 1 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-arity-mismatch",
                        "`.pipe()` takes 1 stage function argument",
                    );
                    return None;
                }
                let e = call.arguments[0].as_expression()?;
                let fval = self.eval_expr(m_idx, e, env)?;
                let Val::Closure(f) = fval else {
                    self.error_code(
                        m_idx,
                        e.span(),
                        "functional-type-error",
                        "`.pipe()` expects a stage function `(bus) => SignalBus<M>`",
                    );
                    return None;
                };
                let res = self.invoke_closure(m_idx, call.span, &f, vec![Val::Bus(sigs)])?;
                let out = self.expect_bus(m_idx, call.span, res)?;
                Some(Val::Bus(out))
            }
            "split" => {
                if call.arguments.len() != 1 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-arity-mismatch",
                        "`.split()` takes 1 channel-count argument",
                    );
                    return None;
                }
                let e = call.arguments[0].as_expression()?;
                let v = self.eval_expr(m_idx, e, env)?;
                let m = self.expect_const_usize(m_idx, e.span(), v, "`.split()` channel count", false)?;
                if n == 0 || m > MAX_BUS_CHANNELS || m % n != 0 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-invalid-bus-op",
                        format!(
                            "cannot `.split({m})` from `SignalBus<{n}>`: target width must be a positive multiple of {n} up to {MAX_BUS_CHANNELS}"
                        ),
                    );
                    return None;
                }
                let out: Vec<SigId> = (0..m).map(|j| sigs[j % n]).collect();
                Some(Val::Bus(out))
            }
            "merge" => {
                if call.arguments.len() != 1 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-arity-mismatch",
                        "`.merge()` takes 1 channel-count argument",
                    );
                    return None;
                }
                let e = call.arguments[0].as_expression()?;
                let v = self.eval_expr(m_idx, e, env)?;
                let m = self.expect_const_usize(m_idx, e.span(), v, "`.merge()` channel count", false)?;
                if n == 0 || m > MAX_BUS_CHANNELS || n % m != 0 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-invalid-bus-op",
                        format!(
                            "cannot `.merge({m})` from `SignalBus<{n}>`: input width {n} must be a positive multiple of {m}"
                        ),
                    );
                    return None;
                }
                let groups = n / m;
                let mut out = Vec::with_capacity(m);
                for j in 0..m {
                    let mut acc = sigs[j];
                    for k in 1..groups {
                        acc = self.push_node(SigNode::Binary(BinaryOp::Add, acc, sigs[j + k * m]));
                    }
                    out.push(acc);
                }
                Some(Val::Bus(out))
            }
            "sum" => {
                if !call.arguments.is_empty() {
                    self.error_code(m_idx, call.span, "functional-arity-mismatch", "`.sum()` takes 0 arguments");
                    return None;
                }
                if n == 0 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-invalid-bus-op",
                        "cannot call `.sum()` on `SignalBus<0>`",
                    );
                    return None;
                }
                let mut acc = sigs[0];
                for &s in &sigs[1..] {
                    acc = self.push_node(SigNode::Binary(BinaryOp::Add, acc, s));
                }
                Some(Val::Bus(vec![acc]))
            }
            "concat" => {
                if call.arguments.len() != 1 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-arity-mismatch",
                        "`.concat()` takes 1 `SignalBus` argument",
                    );
                    return None;
                }
                let e = call.arguments[0].as_expression()?;
                let v = self.eval_expr(m_idx, e, env)?;
                let other = self.expect_bus(m_idx, e.span(), v)?;
                if n + other.len() > MAX_BUS_CHANNELS {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-invalid-bus-op",
                        format!(
                            "`.concat()` produces {} channels, exceeding the {MAX_BUS_CHANNELS}-channel ceiling",
                            n + other.len()
                        ),
                    );
                    return None;
                }
                let mut out = sigs;
                out.extend(other);
                Some(Val::Bus(out))
            }
            "zip" => {
                if call.arguments.len() != 2 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-arity-mismatch",
                        "`.zip()` takes 2 arguments: `(other, fn)`",
                    );
                    return None;
                }
                let e_other = call.arguments[0].as_expression()?;
                let e_fn = call.arguments[1].as_expression()?;
                let v_other = self.eval_expr(m_idx, e_other, env)?;
                let other = self.expect_bus(m_idx, e_other.span(), v_other)?;
                if other.len() != n {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-invalid-bus-op",
                        format!(
                            "`.zip()` width mismatch: `SignalBus<{n}>` vs `SignalBus<{}>`",
                            other.len()
                        ),
                    );
                    return None;
                }
                let v_fn = self.eval_expr(m_idx, e_fn, env)?;
                let Val::Closure(f) = v_fn else {
                    self.error_code(
                        m_idx,
                        e_fn.span(),
                        "functional-type-error",
                        "`.zip()` second argument must be a callback `(a, b, index) => Signal`",
                    );
                    return None;
                };
                let mut out = Vec::with_capacity(n);
                for (i, (a, b)) in sigs.into_iter().zip(other).enumerate() {
                    let idx_sig = self.push_node(SigNode::Const(i as f64));
                    let res = self.invoke_closure(
                        m_idx,
                        call.span,
                        &f,
                        vec![Val::Sig(a), Val::Sig(b), Val::Sig(idx_sig)],
                    )?;
                    out.push(self.expect_sig(m_idx, call.span, res)?);
                }
                Some(Val::Bus(out))
            }
            "swap" => {
                if !call.arguments.is_empty() {
                    self.error_code(m_idx, call.span, "functional-arity-mismatch", "`.swap()` takes 0 arguments");
                    return None;
                }
                if n != 2 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-invalid-bus-op",
                        format!("`.swap()` is only valid on stereo `SignalBus<2>`, found `SignalBus<{n}>`"),
                    );
                    return None;
                }
                Some(Val::Bus(vec![sigs[1], sigs[0]]))
            }
            "pan" => {
                if call.arguments.len() != 1 {
                    self.error_code(m_idx, call.span, "functional-arity-mismatch", "`.pan()` takes 1 position argument");
                    return None;
                }
                if n != 1 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-invalid-bus-op",
                        format!("`.pan()` is only valid on mono `SignalBus<1>`, found `SignalBus<{n}>`"),
                    );
                    return None;
                }
                let e_pos = call.arguments[0].as_expression()?;
                let v_pos = self.eval_expr(m_idx, e_pos, env)?;
                let pos = self.expect_sig(m_idx, e_pos.span(), v_pos)?;
                // Documented equal-power pan law identical across Rust & JSFX:
                //   angle = (min(max(pos, -1.0), 1.0) + 1.0) * (PI * 0.25)
                //   left  = x * cos(angle)
                //   right = x * sin(angle)
                let neg_one = self.push_node(SigNode::Const(-1.0));
                let pos_one = self.push_node(SigNode::Const(1.0));
                let clamped_lo = self.push_node(SigNode::Math2(MathFn2::Max, pos, neg_one));
                let clamped = self.push_node(SigNode::Math2(MathFn2::Min, clamped_lo, pos_one));
                let shifted = self.push_node(SigNode::Binary(BinaryOp::Add, clamped, pos_one));
                let quarter_pi = self.push_node(SigNode::Const(std::f64::consts::FRAC_PI_4));
                let angle = self.push_node(SigNode::Binary(BinaryOp::Mul, shifted, quarter_pi));
                let gl = self.push_node(SigNode::Math1(MathFn1::Cos, angle));
                let gr = self.push_node(SigNode::Math1(MathFn1::Sin, angle));
                let left = self.push_node(SigNode::Binary(BinaryOp::Mul, sigs[0], gl));
                let right = self.push_node(SigNode::Binary(BinaryOp::Mul, sigs[0], gr));
                Some(Val::Bus(vec![left, right]))
            }
            "value" => {
                if !call.arguments.is_empty() {
                    self.error_code(m_idx, call.span, "functional-arity-mismatch", "`.value()` takes 0 arguments");
                    return None;
                }
                if n != 1 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-invalid-bus-op",
                        format!("`.value()` is only valid on mono `SignalBus<1>`, found `SignalBus<{n}>`"),
                    );
                    return None;
                }
                Some(Val::Sig(sigs[0]))
            }
            "z1" => {
                if self.in_rdtable_init.is_some() {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-rdtable-impure-init",
                        "`.z1()` cannot be used inside an `rdtable` initializer",
                    );
                    return None;
                }
                if !call.arguments.is_empty() {
                    self.error_code(m_idx, call.span, "functional-arity-mismatch", "`.z1()` takes 0 arguments");
                    return None;
                }
                let loc = self.loc(m_idx, call.span.start);
                let out = sigs
                    .into_iter()
                    .map(|ch| {
                        let one = self.push_node(SigNode::Const(1.0));
                        self.push_node(SigNode::Delay {
                            input: ch,
                            delay: one,
                            max_samples: Some(1),
                            pre_saturated: false,
                            loc,
                        })
                    })
                    .collect();
                Some(Val::Bus(out))
            }
            "delay" => {
                if self.in_rdtable_init.is_some() {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-rdtable-impure-init",
                        "`.delay()` cannot be used inside an `rdtable` initializer",
                    );
                    return None;
                }
                if !(1..=2).contains(&call.arguments.len()) {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-arity-mismatch",
                        "`.delay()` takes 1 or 2 arguments: `(samples, maxSamples?)`",
                    );
                    return None;
                }
                let e_del = call.arguments[0].as_expression()?;
                let v_del = self.eval_expr(m_idx, e_del, env)?;
                let s_del = self.expect_sig(m_idx, e_del.span(), v_del)?;
                let max_samples = if let Some(arg1) = call.arguments.get(1) {
                    let e_max = arg1.as_expression()?;
                    let v_max = self.eval_expr(m_idx, e_max, env)?;
                    if matches!(v_max, Val::Undefined) {
                        None
                    } else {
                        let m = self.expect_const_usize(
                            m_idx,
                            e_max.span(),
                            v_max,
                            "delay maxSamples",
                            true,
                        )?;
                        if m > MAX_DELAY_SAMPLES_HARD {
                            self.error_code(
                                m_idx,
                                e_max.span(),
                                "functional-invalid-size",
                                format!("delay `maxSamples` ({m}) exceeds compiler limit ({MAX_DELAY_SAMPLES_HARD})"),
                            );
                            return None;
                        }
                        Some(m)
                    }
                } else {
                    None
                };
                let loc = self.loc(m_idx, call.span.start);
                let out = sigs
                    .into_iter()
                    .map(|ch| {
                        self.push_node(SigNode::Delay {
                            input: ch,
                            delay: s_del,
                            max_samples,
                            pre_saturated: false,
                            loc,
                        })
                    })
                    .collect();
                Some(Val::Bus(out))
            }
            "feedback" => {
                if self.in_rdtable_init.is_some() {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-rdtable-impure-init",
                        "`.feedback()` cannot be used inside an `rdtable` initializer",
                    );
                    return None;
                }
                if call.arguments.len() != 1 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-arity-mismatch",
                        "`.feedback()` takes 1 callback argument: `(prev, input) => next`",
                    );
                    return None;
                }
                if n == 0 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-invalid-bus-op",
                        "cannot call `.feedback()` on `SignalBus<0>`",
                    );
                    return None;
                }
                let e = call.arguments[0].as_expression()?;
                let v = self.eval_expr(m_idx, e, env)?;
                let Val::Closure(step) = v else {
                    self.error_code(
                        m_idx,
                        e.span(),
                        "functional-type-error",
                        "`.feedback()` expects a callback `(prev, input) => SignalBus<N>`",
                    );
                    return None;
                };
                let group_id = RecGroupId(self.graph.rec_groups.len());
                let loc = self.loc(m_idx, call.span.start);
                self.graph.rec_groups.push(RecGroup {
                    id: group_id,
                    width: n,
                    next: Vec::new(),
                    loc,
                });
                let prev_sigs: Vec<SigId> = (0..n)
                    .map(|lane| self.push_node(SigNode::RecPrev { group: group_id, lane }))
                    .collect();
                let next_val = self.invoke_closure(
                    m_idx,
                    call.span,
                    &step,
                    vec![Val::Bus(prev_sigs), Val::Bus(sigs)],
                )?;
                let next_sigs = self.expect_bus(m_idx, call.span, next_val)?;
                if next_sigs.len() != n {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-arity-mismatch",
                        format!(
                            "`.feedback()` callback returned `SignalBus<{}>`, expected `SignalBus<{n}>`",
                            next_sigs.len()
                        ),
                    );
                    return None;
                }
                self.graph.rec_groups[group_id.0].next = next_sigs.clone();
                Some(Val::Bus(next_sigs))
            }
            "select" => {
                if call.arguments.len() != 2 {
                    self.error_code(
                        m_idx,
                        call.span,
                        "functional-arity-mismatch",
                        "`.select()` takes 2 arguments: `(cond, whenFalse)`",
                    );
                    return None;
                }
                let e_c = call.arguments[0].as_expression()?;
                let e_f = call.arguments[1].as_expression()?;
                let v_c = self.eval_expr(m_idx, e_c, env)?;
                let s_c = self.expect_sig(m_idx, e_c.span(), v_c)?;
                let v_f = self.eval_expr(m_idx, e_f, env)?;
                self.build_select(m_idx, call.span, s_c, Val::Bus(sigs), v_f)
            }
            "tapMeter" | "tapDisplayRing" | "tapDisplay" => {
                self.error_code(
                    m_idx,
                    call.span,
                    "functional-removed-tap-method",
                    format!(
                        "`.{method}()` has been removed; return `{{ output, signals: {{ ... }} }}` from `<Dsp process={{...}}>` and read signals with `subscribe(...)`"
                    ),
                );
                None
            }
            other => {
                self.error_code(
                    m_idx,
                    call.span,
                    "functional-invalid-bus-op",
                    format!("unknown `SignalBus` method `.{other}()`"),
                );
                None
            }
        }
    }

    fn eval_prim_ring_buffer(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                "`ringBuffer()` cannot be called inside an `rdtable` initializer",
            );
            return None;
        }
        if call.arguments.len() != 2 {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                "`ringBuffer()` takes 2 arguments: `(signal, length)`",
            );
            return None;
        }
        let e_sig = call.arguments[0].as_expression()?;
        let e_len = call.arguments[1].as_expression()?;
        let v_sig = self.eval_expr(m_idx, e_sig, env)?;
        let signal = self.expect_sig(m_idx, e_sig.span(), v_sig)?;
        let v_len = self.eval_expr(m_idx, e_len, env)?;
        let len = self.expect_const_usize(
            m_idx,
            e_len.span(),
            v_len,
            "`ringBuffer()` length",
            false,
        )?;
        if len == 0 || (len as u64) > MAX_MEMORY_LIMIT {
            self.error_code(
                m_idx,
                e_len.span(),
                "functional-invalid-buffer-length",
                format!(
                    "`ringBuffer()` length must be a positive whole number up to {MAX_MEMORY_LIMIT}"
                ),
            );
            return None;
        }
        Some(Val::SignalBuffer(SignalBufferVal::Ring {
            signal,
            length: len as u64,
        }))
    }

    fn eval_prim_indexed_buffer(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                "`indexedBuffer()` cannot be called inside an `rdtable` initializer",
            );
            return None;
        }
        if call.arguments.len() != 3 {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                "`indexedBuffer()` takes 3 arguments: `(length, index, value)`",
            );
            return None;
        }
        let e_len = call.arguments[0].as_expression()?;
        let e_idx = call.arguments[1].as_expression()?;
        let e_val = call.arguments[2].as_expression()?;
        let v_len = self.eval_expr(m_idx, e_len, env)?;
        let len = self.expect_const_usize(
            m_idx,
            e_len.span(),
            v_len,
            "`indexedBuffer()` length",
            false,
        )?;
        if len == 0 || (len as u64) > MAX_MEMORY_LIMIT {
            self.error_code(
                m_idx,
                e_len.span(),
                "functional-invalid-buffer-length",
                format!(
                    "`indexedBuffer()` length must be a positive whole number up to {MAX_MEMORY_LIMIT}"
                ),
            );
            return None;
        }
        let v_idx = self.eval_expr(m_idx, e_idx, env)?;
        let index = self.expect_sig(m_idx, e_idx.span(), v_idx)?;
        let v_val = self.eval_expr(m_idx, e_val, env)?;
        let value = self.expect_sig(m_idx, e_val.span(), v_val)?;
        Some(Val::SignalBuffer(SignalBufferVal::Indexed {
            length: len as u64,
            index,
            value,
        }))
    }

    fn sig_is_sample_rate(&self, root: SigId) -> bool {
        let mut stack = vec![root];
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            match self.graph.node(id) {
                SigNode::Input(_)
                | SigNode::Midi(_)
                | SigNode::Delay { .. }
                | SigNode::RecPrev { .. } => return true,
                SigNode::Const(_)
                | SigNode::Slider(_)
                | SigNode::Host(_)
                | SigNode::TableIndex(_) => {}
                SigNode::Unary(_, a) | SigNode::Math1(_, a) | SigNode::RdTable { index: a, .. } => {
                    stack.push(*a);
                }
                SigNode::Binary(_, a, b)
                | SigNode::Math2(_, a, b)
                | SigNode::AudioTable {
                    frame: a,
                    channel: b,
                    ..
                } => {
                    stack.push(*a);
                    stack.push(*b);
                }
                SigNode::Select {
                    cond,
                    when_true,
                    when_false,
                } => {
                    stack.push(*cond);
                    stack.push(*when_true);
                    stack.push(*when_false);
                }
            }
        }
        false
    }

    fn eval_prim_fft_magnitude(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                "`fftMagnitude()` cannot be called inside an `rdtable` initializer",
            );
            return None;
        }
        if call.arguments.len() != 2 {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                "`fftMagnitude()` takes 2 arguments: `(signal, opts)`",
            );
            return None;
        }
        let e_sig = call.arguments[0].as_expression()?;
        let e_opts = call.arguments[1].as_expression()?;
        let v_sig = self.eval_expr(m_idx, e_sig, env)?;
        let signal = self.expect_sig(m_idx, e_sig.span(), v_sig)?;
        let v_opts = self.eval_expr(m_idx, e_opts, env)?;
        let v_opts = self.force_val(m_idx, e_opts.span(), v_opts)?;
        self.build_fft_magnitude(m_idx, e_opts.span(), signal, v_opts)
    }

    fn eval_prim_fft_magnitude_vals(
        &mut self,
        m_idx: usize,
        span: Span,
        args: Vec<Val<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                span,
                "functional-rdtable-impure-init",
                "`fftMagnitude()` cannot be called inside an `rdtable` initializer",
            );
            return None;
        }
        if args.len() != 2 {
            self.error_code(
                m_idx,
                span,
                "functional-arity-mismatch",
                "`fftMagnitude()` takes 2 arguments: `(signal, opts)`",
            );
            return None;
        }
        let mut it = args.into_iter();
        let v_sig = it.next().unwrap();
        let v_opts = it.next().unwrap();
        let signal = self.expect_sig(m_idx, span, v_sig)?;
        let v_opts = self.force_val(m_idx, span, v_opts)?;
        self.build_fft_magnitude(m_idx, span, signal, v_opts)
    }

    fn build_fft_magnitude(
        &mut self,
        m_idx: usize,
        opts_span: Span,
        signal: SigId,
        v_opts: Val<'a>,
    ) -> Option<Val<'a>> {
        let Val::Object(fields) = v_opts else {
            self.error_code(
                m_idx,
                opts_span,
                "functional-fft-invalid-options",
                "`fftMagnitude()` options must be an object `{ size, hop?, window?, smoothing?, db?, floor? }`",
            );
            return None;
        };

        let mut size: Option<usize> = None;
        let mut hop: Option<(usize, usize, Span)> = None;
        let mut window = FftWindow::Hann;
        let mut smoothing: Option<SigId> = None;
        let mut db = false;
        let mut floor = -120.0_f64;

        for (key, km, kspan, val) in fields {
            let val = self.force_val(km, kspan, val)?;
            match key.as_str() {
                "size" => {
                    let s = self.expect_const_usize(km, kspan, val, "`fftMagnitude()` `size`", false)?;
                    if !(gedk_fx_spec::limits::FFT_MIN_SIZE..=gedk_fx_spec::limits::FFT_MAX_SIZE).contains(&s)
                        || !s.is_power_of_two()
                    {
                        self.error_code(
                            km,
                            kspan,
                            "functional-fft-invalid-size",
                            format!(
                                "`fftMagnitude()` `size` must be a compile-time power of two in {}..={} (got {s})",
                                gedk_fx_spec::limits::FFT_MIN_SIZE,
                                gedk_fx_spec::limits::FFT_MAX_SIZE,
                            ),
                        );
                        return None;
                    }
                    size = Some(s);
                }
                "hop" => {
                    if matches!(val, Val::Undefined) {
                        continue;
                    }
                    let h = self.expect_const_usize(km, kspan, val, "`fftMagnitude()` `hop`", false)?;
                    if h == 0 {
                        self.error_code(
                            km,
                            kspan,
                            "functional-fft-invalid-hop",
                            "`fftMagnitude()` `hop` must be a positive whole number <= `size`",
                        );
                        return None;
                    }
                    hop = Some((h, km, kspan));
                }
                "window" => {
                    if matches!(val, Val::Undefined) {
                        continue;
                    }
                    match val {
                        Val::Str(ref s) => match FftWindow::from_name(s) {
                            Some(w) => window = w,
                            None => {
                                self.error_code(
                                    km,
                                    kspan,
                                    "functional-fft-invalid-window",
                                    format!(
                                        "`fftMagnitude()` `window` must be \"hann\", \"hamming\", \"blackman\", or \"rect\" (got \"{s}\")"
                                    ),
                                );
                                return None;
                            }
                        },
                        _ => {
                            self.error_code(
                                km,
                                kspan,
                                "functional-fft-invalid-window",
                                "`fftMagnitude()` `window` must be a compile-time string: \"hann\", \"hamming\", \"blackman\", or \"rect\"",
                            );
                            return None;
                        }
                    }
                }
                "smoothing" => {
                    if matches!(val, Val::Undefined) {
                        continue;
                    }
                    let sm = self.expect_sig(km, kspan, val)?;
                    if self.sig_is_sample_rate(sm) {
                        self.error_code(
                            km,
                            kspan,
                            "functional-fft-sample-rate-smoothing",
                            "`fftMagnitude()` `smoothing` must be a `Const`, `Init`, or `Block`-rate signal (sample-rate smoothing is not supported)",
                        );
                        return None;
                    }
                    smoothing = Some(sm);
                }
                "db" => {
                    if matches!(val, Val::Undefined) {
                        continue;
                    }
                    let sig = self.expect_sig(km, kspan, val)?;
                    match self.try_const_value(sig) {
                        Some(v) if v == 0.0 || v == 1.0 => db = v != 0.0,
                        _ => {
                            self.error_code(
                                km,
                                kspan,
                                "functional-fft-invalid-options",
                                "`fftMagnitude()` `db` must be a compile-time boolean (`true` or `false`)",
                            );
                            return None;
                        }
                    }
                }
                "floor" => {
                    if matches!(val, Val::Undefined) {
                        continue;
                    }
                    let sig = self.expect_sig(km, kspan, val)?;
                    match self.try_const_value(sig) {
                        Some(v) if v.is_finite() => floor = v,
                        _ => {
                            self.error_code(
                                km,
                                kspan,
                                "functional-fft-invalid-options",
                                "`fftMagnitude()` `floor` must be a compile-time finite number",
                            );
                            return None;
                        }
                    }
                }
                other => {
                    self.error_code(
                        km,
                        kspan,
                        "functional-fft-invalid-options",
                        format!(
                            "unknown option `{other}` in `fftMagnitude()`; supported options are `size`, `hop`, `window`, `smoothing`, `db`, and `floor`"
                        ),
                    );
                    return None;
                }
            }
        }

        let Some(size) = size else {
            self.error_code(
                m_idx,
                opts_span,
                "functional-fft-invalid-size",
                format!(
                    "`fftMagnitude()` requires a compile-time power-of-two `size` option in {}..={}",
                    gedk_fx_spec::limits::FFT_MIN_SIZE,
                    gedk_fx_spec::limits::FFT_MAX_SIZE,
                ),
            );
            return None;
        };

        let hop = match hop {
            Some((h, hm, hspan)) => {
                if h > size {
                    self.error_code(
                        hm,
                        hspan,
                        "functional-fft-invalid-hop",
                        format!(
                            "`fftMagnitude()` `hop` ({h}) cannot exceed `size` ({size})"
                        ),
                    );
                    return None;
                }
                h
            }
            None => size / 2,
        };

        let smoothing = smoothing.unwrap_or_else(|| self.push_node(SigNode::Const(0.0)));
        Some(Val::SignalBuffer(SignalBufferVal::FftMagnitude {
            signal,
            size,
            hop,
            window,
            smoothing,
            db,
            floor,
        }))
    }

    fn eval_prim_audio_table(
        &mut self,
        m_idx: usize,
        call: &'a CallExpression<'a>,
        env: &mut HashMap<String, Binding<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                call.span,
                "functional-rdtable-impure-init",
                "`audioTable()` cannot be called inside an `rdtable` initializer",
            );
            return None;
        }
        if call.arguments.len() < 2 || call.arguments.len() > 3 {
            self.error_code(
                m_idx,
                call.span,
                "functional-arity-mismatch",
                "`audioTable()` takes 2 or 3 arguments: `(asset, frame, channel?)`",
            );
            return None;
        }
        let e_asset = call.arguments[0].as_expression()?;
        let e_frame = call.arguments[1].as_expression()?;
        let v_asset = self.eval_expr(m_idx, e_asset, env)?;
        let v_asset = self.force_val(m_idx, e_asset.span(), v_asset)?;
        let Val::AudioAsset(asset) = v_asset else {
            self.error_code(
                m_idx,
                e_asset.span(),
                "functional-type-error",
                "first argument to `audioTable()` must be an `AudioAsset` from `useAudioAsset(...)`",
            );
            return None;
        };
        let v_frame = self.eval_expr(m_idx, e_frame, env)?;
        let frame = self.expect_sig(m_idx, e_frame.span(), v_frame)?;
        let channel = if let Some(a_ch) = call.arguments.get(2) {
            let e_ch = a_ch.as_expression()?;
            let v_ch = self.eval_expr(m_idx, e_ch, env)?;
            let v_ch = self.force_val(m_idx, e_ch.span(), v_ch)?;
            if matches!(v_ch, Val::Undefined) {
                self.push_node(SigNode::Const(0.0))
            } else {
                self.expect_sig(m_idx, e_ch.span(), v_ch)?
            }
        } else {
            self.push_node(SigNode::Const(0.0))
        };
        let loc = self.loc(m_idx, call.span.start);
        Some(Val::Sig(self.push_node(SigNode::AudioTable {
            asset,
            frame,
            channel,
            loc,
        })))
    }

    fn eval_prim_audio_table_vals(
        &mut self,
        m_idx: usize,
        span: Span,
        args: Vec<Val<'a>>,
    ) -> Option<Val<'a>> {
        if self.in_rdtable_init.is_some() {
            self.error_code(
                m_idx,
                span,
                "functional-rdtable-impure-init",
                "`audioTable()` cannot be called inside an `rdtable` initializer",
            );
            return None;
        }
        if args.len() < 2 || args.len() > 3 {
            self.error_code(
                m_idx,
                span,
                "functional-arity-mismatch",
                "`audioTable()` takes 2 or 3 arguments: `(asset, frame, channel?)`",
            );
            return None;
        }
        let mut it = args.into_iter();
        let v_asset = self.force_val(m_idx, span, it.next().unwrap())?;
        let Val::AudioAsset(asset) = v_asset else {
            self.error_code(
                m_idx,
                span,
                "functional-type-error",
                "first argument to `audioTable()` must be an `AudioAsset` from `useAudioAsset(...)`",
            );
            return None;
        };
        let frame = self.expect_sig(m_idx, span, it.next().unwrap())?;
        let channel = match it.next() {
            Some(v_ch) => {
                let v_ch = self.force_val(m_idx, span, v_ch)?;
                if matches!(v_ch, Val::Undefined) {
                    self.push_node(SigNode::Const(0.0))
                } else {
                    self.expect_sig(m_idx, span, v_ch)?
                }
            }
            None => self.push_node(SigNode::Const(0.0)),
        };
        let loc = self.loc(m_idx, span.start);
        Some(Val::Sig(self.push_node(SigNode::AudioTable {
            asset,
            frame,
            channel,
            loc,
        })))
    }
}

fn is_forbidden_imperative_global(name: &str) -> bool {
    if matches!(
        name,
        "gmem" | "_global" | "sliders" | "samples" | "trigger" | "midi_bus" | "ext_midi_bus"
    ) {
        return true;
    }
    if let Some(rest) = name.strip_prefix("spl")
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    if let Some(rest) = name.strip_prefix("reg")
        && rest.len() == 2
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    false
}
