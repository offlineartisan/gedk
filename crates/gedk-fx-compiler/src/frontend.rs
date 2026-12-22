//! Spec-driven declarative front-end for `gedk`.
//!
//! Parses `export default createPlugin(Root, { name, ... }, options?)`, evaluates the static
//! component/hook tree (`useParam`, `useScope`, `<Namespace>`, `usePersistedState`,
//! `useAudioAsset`, custom `use[A-Z]*` hooks, `useDsp`, `useSignal`, `useMidi`),
//! enforces core/dsp/midi language diagnostics per `spec/language.md`, and hands off
//! DSP and MIDI callbacks directly to `crate::functional`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use oxc_ast::ast::*;
use oxc_span::{GetSpan, Span};

use crate::audio_asset::decode_audio_asset;
use crate::builtins::retired_symbol_diagnostic;
use crate::functional::eval::{
    BoundDspClosure, BoundDspKind, CapturedUiVal, DspParamBinding, DspTarget, EvalDspResult,
    PublishedSignal, eval_dsp_process_expr,
};
use crate::functional::midi::eval_midi_process_expr;
use crate::functional::{FunctionalProgram, TapKind, TapSink};
use crate::ir::{
    AudioAssetDef, AudioBusSpec, AudioBuses, Buffer, Curve, DisplayBufferDecl, Global, Loc,
    MeterDecl, PersistedStateDecl, PersistedStateKind, PluginMeta, Program, Slider,
    derive_param_id_slug, hash_param_id, is_reserved_vst3_wire_id, is_valid_scope_segment,
    param_group_from_id, parse_font_features,
};
use crate::memory::Memory;
use crate::modules::exports::{ExportTarget, ModuleExports, resolve_module_exports};
use crate::modules::{ParsedModule, resolve_asset_id};
use crate::packages;
use crate::{Diagnostic, ModuleSource, Severity};

use gedk_fx_spec::limits::MAX_PERSISTED_STATE_KEY_BYTES;

/// Lowers a parsed module graph (with the entry module last) into a checked [`Program`].
pub(crate) fn lower_entry<'a>(
    modules: &'a [ParsedModule<'a>],
    source: Option<&dyn ModuleSource>,
    diags: &mut Vec<Diagnostic>,
) -> Program {
    let mut program = Program::default();
    program.module_ids = modules.iter().map(|m| m.id.clone()).collect();
    let Some(entry_idx) = modules.len().checked_sub(1) else {
        return program;
    };

    let module_exports = resolve_module_exports(modules, diags);
    if diags.iter().any(|d| d.severity == Severity::Error) {
        return program;
    }

    let mut fe = Frontend {
        modules,
        source,
        entry_idx,
        module_exports,
        diags,
        program,
        memory: Memory::default(),
        namespace_stack: Vec::new(),
        in_dynamic_context: false,
        hook_call_stack: Vec::new(),
        component_call_stack: Vec::new(),
        param_ids_seen: HashSet::new(),
        param_wire_ids_seen: HashMap::new(),
        persisted_keys_seen: HashSet::new(),
        eval_dsp: None,
        has_use_dsp: false,
        has_use_midi: false,
        signal_subscriptions: HashMap::new(),
        module_consts_cache: HashMap::new(),
        evaluating_consts: HashSet::new(),
    };

    fe.run();
    fe.finish()
}

#[derive(Clone)]
enum UiVal<'a> {
    Num(f64),
    Bool(bool),
    Str(String),
    Undefined,
    Null,
    Param(usize),
    ParamValue(usize),
    AudioAsset(usize),
    Scope(Vec<String>),
    SignalRef(String),
    SubscribedScalar,
    SubscribedBuffer(usize),
    UiState { name: String, kind: &'static str },
    PersistedState { key: String },
    Fn(Rc<BoundDspClosure<'a>>),
    Obj(Vec<(String, UiVal<'a>)>),
    Arr(Vec<UiVal<'a>>),
    Jsx,
}

#[derive(Clone)]
enum ResolvedSymbol<'a> {
    Intrinsic(&'static str),
    ModuleFn {
        module: usize,
        name: String,
        target: DspTarget<'a>,
    },
    ModuleConst {
        module: usize,
        decl_span: Span,
        expr: &'a Expression<'a>,
    },
    VirtualUi,
    VirtualJsfx,
    VirtualToken,
    Retired(&'static str, String),
    Unknown,
}

#[derive(Clone)]
enum SignalSubEntry {
    Scalar {
        name: String,
        min: f64,
        max: f64,
    },
    Buffer {
        display_idx: usize,
        name: String,
    },
}

enum StmtFlow<'a> {
    Fallthrough,
    Returned(UiVal<'a>),
    PartialReturn,
}

struct Frontend<'a, 'd> {
    modules: &'a [ParsedModule<'a>],
    source: Option<&'d dyn ModuleSource>,
    entry_idx: usize,
    module_exports: ModuleExports,
    diags: &'d mut Vec<Diagnostic>,
    program: Program,
    memory: Memory,
    namespace_stack: Vec<String>,
    in_dynamic_context: bool,
    hook_call_stack: Vec<(usize, String)>,
    component_call_stack: Vec<(usize, String)>,
    param_ids_seen: HashSet<String>,
    param_wire_ids_seen: HashMap<u32, String>,
    persisted_keys_seen: HashSet<String>,
    eval_dsp: Option<EvalDspResult>,
    has_use_dsp: bool,
    has_use_midi: bool,
    signal_subscriptions: HashMap<String, SignalSubEntry>,
    module_consts_cache: HashMap<(usize, u32, u32), UiVal<'a>>,
    evaluating_consts: HashSet<(usize, u32, u32)>,
}

impl<'a, 'd> Frontend<'a, 'd> {
    fn error(&mut self, module: usize, span: Span, code: Option<&str>, msg: impl Into<String>) {
        let m = &self.modules[module];
        self.diags.push(m.diagnostic_span(
            span.start,
            span.end,
            Severity::Error,
            code,
            msg,
            Vec::new(),
        ));
    }

    fn warn(&mut self, module: usize, span: Span, code: Option<&str>, msg: impl Into<String>) {
        let m = &self.modules[module];
        self.diags.push(m.diagnostic_span(
            span.start,
            span.end,
            Severity::Warning,
            code,
            msg,
            Vec::new(),
        ));
    }

    fn loc(&self, module: usize, span: Span) -> Loc {
        let m = &self.modules[module];
        let (line, column) = m.lines.line_col(m.source, span.start);
        Loc {
            module,
            line,
            column,
        }
    }

    fn run(&mut self) {
        // 1. Scan all non-builtin modules for retired declarations (`class`, legacy section hooks).
        for (m_idx, m) in self.modules.iter().enumerate() {
            if packages::is_builtin_module_id(&m.id) {
                continue;
            }
            for stmt in &m.program.body {
                self.check_retired_top_level_stmt(m_idx, stmt);
            }
            self.warn_jsx_panels(m_idx);
        }

        // 2. Inspect entry module for `export default createPlugin(Root, { ... }, opts?)`
        //    and legacy entry constructs (`export function render`, `export default defineEffect`).
        let entry_mod = &self.modules[self.entry_idx];
        let mut create_plugin_call: Option<&'a CallExpression<'a>> = None;
        let mut render_export_span: Option<Span> = None;
        let mut saw_retired_entry = false;

        for stmt in &entry_mod.program.body {
            match stmt {
                Statement::ExportDeclaration(exp) => match &exp.declaration {
                    Declaration::FunctionDeclaration(f) => {
                        if let Some(id) = &f.id {
                            let name = id.name.as_str();
                            if name == "render" {
                                render_export_span = Some(f.span);
                            } else if matches!(
                                name,
                                "init" | "slider" | "block" | "sample" | "serialize" | "gfx"
                            ) {
                                saw_retired_entry = true;
                                self.error(
                                    self.entry_idx,
                                    f.span,
                                    Some("retired-section-hook"),
                                    format!(
                                        "imperative JSFX section hook `export function {name}()` has been removed; use `export default createPlugin(Root, {{ name: ... }})` with `useDsp`"
                                    ),
                                );
                            }
                        }
                    }
                    Declaration::VariableDeclaration(vd) => {
                        for d in &vd.declarations {
                            if let BindingPattern::BindingIdentifier(id) = &d.id
                                && id.name.as_str() == "render"
                            {
                                render_export_span = Some(d.span);
                            }
                        }
                    }
                    _ => {}
                },
                Statement::ExportDefaultDeclaration(exp) => {
                    if let Some(expr) = exp.declaration.as_expression() {
                        let stripped = strip_ts(expr);
                        if let Expression::CallExpression(call) = stripped {
                            if let Some(callee_name) = ident_name(&call.callee) {
                                if matches!(
                                    self.resolve_symbol(self.entry_idx, callee_name),
                                    ResolvedSymbol::Intrinsic("createPlugin")
                                ) {
                                    create_plugin_call = Some(call);
                                } else if let Some((code, msg)) =
                                    retired_symbol_diagnostic(callee_name)
                                {
                                    saw_retired_entry = true;
                                    self.error(self.entry_idx, call.span, Some(code), msg);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if let Some(r_span) = render_export_span {
            if create_plugin_call.is_some() {
                self.error(
                    self.entry_idx,
                    r_span,
                    Some("create-plugin-with-render"),
                    "cannot combine `createPlugin(...)` with retired `export function render()`",
                );
            } else {
                self.error(
                    self.entry_idx,
                    r_span,
                    Some("retired-render-export"),
                    "`export function render()` has been removed; default-export `createPlugin(Root, { name: ... })` from `\"gedk/std\"`",
                );
            }
            return;
        }

        let Some(call) = create_plugin_call else {
            if !saw_retired_entry && !self.diags.iter().any(|d| d.severity == Severity::Error) {
                self.error(
                    self.entry_idx,
                    Span::new(0, 0),
                    Some("entry-requires-create-plugin"),
                    "entry module must default-export `createPlugin(Root, { name: ... })` imported from `\"gedk/std\"`",
                );
            }
            return;
        };

        self.program.is_create_plugin = true;
        self.program.meta.is_create_plugin = true;
        self.program.meta.retina = true;

        // Two call forms:
        // - `createPlugin(Root, { name, inputs, ... }, options?)`, where the object is both the
        //   plug-in metadata and the props passed to `Root`.
        // - Deprecated: `createPlugin(<Root name=... />, options?)`.
        let Some(root_arg) = call.arguments.first().and_then(|a| a.as_expression()) else {
            self.error(
                self.entry_idx,
                call.span,
                Some("create-plugin-root-must-be-component"),
                "`createPlugin` requires a root component: `createPlugin(Root, { name: ... })`",
            );
            return;
        };
        let root_arg = strip_ts(root_arg);
        let jsx_root = matches!(root_arg, Expression::JSXElement(_));
        let options_index = if jsx_root { 1 } else { 2 };

        // Parse optional options argument `{ refreshHz?, fontFeatures? }`.
        if let Some(opts_arg) = call.arguments.get(options_index)
            && let Some(opts_expr) = opts_arg.as_expression()
        {
            self.apply_plugin_options(opts_expr);
        }

        let (root_tag, root_span, props) = match root_arg {
            Expression::JSXElement(root_el) => {
                let Some(root_tag) = jsx_element_name(&root_el.opening_element.name) else {
                    self.error(
                        self.entry_idx,
                        root_el.span,
                        Some("create-plugin-root-must-be-component"),
                        "`createPlugin` root element must be a user-defined component",
                    );
                    return;
                };
                self.warn(
                    self.entry_idx,
                    root_el.opening_element.span,
                    Some("jsx-deprecated"),
                    format!(
                        "`createPlugin(<{root_tag} ... />)` is deprecated; write `createPlugin({root_tag}, {{ name: ... }})` and pass the props as an object"
                    ),
                );
                let empty_env = HashMap::new();
                let props = self.eval_jsx_attrs(
                    self.entry_idx,
                    &root_el.opening_element.attributes,
                    &empty_env,
                );
                (root_tag, root_el.opening_element.span, props)
            }
            Expression::Identifier(id) => {
                let Some(props_expr) = call.arguments.get(1).and_then(|a| a.as_expression())
                else {
                    self.error(
                        self.entry_idx,
                        call.span,
                        Some("missing-plugin-name"),
                        format!(
                            "`createPlugin({})` requires a props object with a `name`: `createPlugin({}, {{ name: ... }})`",
                            id.name, id.name
                        ),
                    );
                    return;
                };
                let empty_env = HashMap::new();
                let props = match self.eval_expr(self.entry_idx, props_expr, &empty_env) {
                    UiVal::Obj(fields) => fields,
                    _ => {
                        self.error(
                            self.entry_idx,
                            props_expr.span(),
                            Some("create-plugin-props-must-be-object"),
                            "the second argument of `createPlugin` must be an object literal of plug-in props",
                        );
                        return;
                    }
                };
                (id.name.to_string(), id.span, props)
            }
            other => {
                self.error(
                    self.entry_idx,
                    other.span(),
                    Some("create-plugin-root-must-be-component"),
                    "`createPlugin` root must name a component function: `createPlugin(Root, { name: ... })`",
                );
                return;
            }
        };

        if root_tag == "JSFXPanel"
            || root_tag == "Namespace"
            || root_tag.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        {
            self.error(
                self.entry_idx,
                root_span,
                Some("create-plugin-root-must-be-component"),
                format!(
                    "`createPlugin` root `{root_tag}` must be a user-defined component, not a built-in layout primitive"
                ),
            );
            return;
        }

        self.extract_plugin_meta(&props, root_span);

        // Resolve `Root` to a component function and evaluate it statically.
        match self.resolve_symbol(self.entry_idx, &root_tag) {
            ResolvedSymbol::ModuleFn {
                module,
                name,
                target,
            } => {
                let returned_jsx =
                    self.eval_component_call(module, &name, target, UiVal::Obj(props), true);
                let _ = returned_jsx;
            }
            _ => {
                self.error(
                    self.entry_idx,
                    root_span,
                    Some("create-plugin-root-must-be-component"),
                    format!("unresolved root component `{root_tag}` passed to `createPlugin`"),
                );
            }
        }
    }

    /// Applies the `createPlugin` options object `{ refreshHz?, fontFeatures? }`.
    fn apply_plugin_options(&mut self, opts_expr: &'a Expression<'a>) {
        let empty_env = HashMap::new();
        let val = self.eval_expr(self.entry_idx, opts_expr, &empty_env);
        if let UiVal::Obj(fields) = val {
            for (k, v) in fields {
                match k.as_str() {
                    "refreshHz" => {
                        if let UiVal::Num(n) = v
                            && n.is_finite()
                            && n > 0.0
                        {
                            self.program.options.gfx_hz = Some(n.round() as u32);
                        }
                    }
                    "fontFeatures" => match v {
                        UiVal::Str(s) => match parse_font_features(&s) {
                            Ok(ff) => self.program.meta.font_features = ff,
                            Err(e) => self.error(self.entry_idx, opts_expr.span(), None, e),
                        },
                        UiVal::Arr(arr) => {
                            let joined: Vec<String> = arr
                                .into_iter()
                                .filter_map(|x| match x {
                                    UiVal::Str(s) => Some(s),
                                    _ => None,
                                })
                                .collect();
                            match parse_font_features(&joined.join(", ")) {
                                Ok(ff) => self.program.meta.font_features = ff,
                                Err(e) => self.error(self.entry_idx, opts_expr.span(), None, e),
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    }

    fn finish(mut self) -> Program {
        if let Some(mut eval_dsp) = self.eval_dsp.take() {
            // Compile and validate the functional Signal Graph IR (rates, delay bounds, etc.).
            let compiled = crate::functional::opt::compile_optimized(
                &eval_dsp.graph,
                &self.program,
                true,
                crate::functional::DEFAULT_CHUNK_SIZE,
                self.diags,
            );
            self.program.functional = Some(FunctionalProgram {
                num_inputs: eval_dsp.num_inputs,
                num_outputs: eval_dsp.num_outputs,
                dsp_loc: eval_dsp.dsp_loc,
                dsp_span: eval_dsp.dsp_span,
                raw: std::mem::take(&mut eval_dsp.graph),
                compiled_default: compiled,
            });
        }
        if let Some(midi) = &mut self.program.functional_midi {
            midi.jsfx_mem_base = self.memory.used();
        }
        self.program
    }

    /// Warns once per module that JSX panels are deprecated.
    fn warn_jsx_panels(&mut self, module: usize) {
        let spans = crate::jsx_scan::panel_jsx_spans(&self.modules[module].program);
        let Some(first) = spans.first().copied() else {
            return;
        };
        let count = spans.len();
        let more = if count > 1 {
            format!(" (this module has {count} JSX expressions)")
        } else {
            String::new()
        };
        self.warn(
            module,
            first,
            Some("jsx-deprecated"),
            format!(
                "JSX panels are deprecated{more}: `gedk build` ignores them, and a device's panel is a Rust gedk view in `<entry>.panel.rs`"
            ),
        );
    }

    fn check_retired_top_level_stmt(&mut self, module: usize, stmt: &'a Statement<'a>) {
        match stmt {
            Statement::ClassDeclaration(c) => {
                self.error(
                    module,
                    c.span,
                    Some("retired-class"),
                    "`class` declarations have been removed; use pure functional DSP functions with `z1`/`feedback`/`delay` and declarative components with hooks",
                );
            }
            Statement::ExportDeclaration(exp) => {
                if let Declaration::ClassDeclaration(c) = &exp.declaration {
                    self.error(
                        module,
                        c.span,
                        Some("retired-class"),
                        "`class` declarations have been removed; use pure functional DSP functions with `z1`/`feedback`/`delay` and declarative components with hooks",
                    );
                }
            }
            Statement::ExportDefaultDeclaration(exp) => {
                if let ExportDefaultDeclarationKind::ClassDeclaration(c) = &exp.declaration {
                    self.error(
                        module,
                        c.span,
                        Some("retired-class"),
                        "`class` declarations have been removed; use pure functional DSP functions with `z1`/`feedback`/`delay` and declarative components with hooks",
                    );
                }
            }
            _ => {}
        }
    }

    fn extract_plugin_meta(&mut self, props: &[(String, UiVal<'a>)], span: Span) {
        let mut saw_name = false;
        let mut saw_inputs_or_outputs = false;
        let mut saw_buses = false;
        for (k, v) in props {
            match k.as_str() {
                "name" => {
                    if let UiVal::Str(s) = v
                        && !s.is_empty()
                    {
                        self.program.meta.name = Some(s.clone());
                        saw_name = true;
                    }
                }
                "description" => {
                    if let UiVal::Str(s) = v {
                        self.program.meta.description = Some(s.clone());
                    }
                }
                "version" => {
                    if let UiVal::Str(s) = v {
                        self.program
                            .meta
                            .reapack
                            .push(("version".to_string(), vec![s.clone()], false));
                    }
                }
                "author" => {
                    if let UiVal::Str(s) = v {
                        self.program
                            .meta
                            .reapack
                            .push(("author".to_string(), vec![s.clone()], false));
                    }
                }
                "tags" => {
                    if let UiVal::Arr(arr) = v {
                        self.program.meta.tags = arr
                            .iter()
                            .filter_map(|x| match x {
                                UiVal::Str(s) => Some(s.clone()),
                                _ => None,
                            })
                            .collect();
                    }
                }
                "inputs" => {
                    saw_inputs_or_outputs = true;
                    if let UiVal::Arr(arr) = v {
                        let (names, ports) = parse_port_decl_list(
                            arr,
                            gedk_fx_spec::PortKind::Audio,
                            gedk_fx_spec::SignalPolarity::Bipolar,
                            0.0,
                        );
                        self.program.meta.inputs = Some(names);
                        self.program.meta.input_ports = Some(ports);
                    }
                }
                "outputs" => {
                    saw_inputs_or_outputs = true;
                    if let UiVal::Arr(arr) = v {
                        let (names, ports) = parse_port_decl_list(
                            arr,
                            gedk_fx_spec::PortKind::Audio,
                            gedk_fx_spec::SignalPolarity::Bipolar,
                            0.0,
                        );
                        self.program.meta.outputs = Some(names);
                        self.program.meta.output_ports = Some(ports);
                    }
                }
                "buses" => {
                    saw_buses = true;
                    if let UiVal::Obj(b_fields) = v {
                        let mut ab = AudioBuses::default();
                        let mut in_list = Vec::new();
                        let mut out_list = Vec::new();
                        for (bk, bv) in b_fields {
                            match bk.as_str() {
                                "main" => {
                                    if let UiVal::Obj(mf) = bv {
                                        for (mk, mv) in mf {
                                            if mk == "inputs"
                                                && let UiVal::Arr(ch) = mv
                                            {
                                                let (channels, ports) = parse_port_decl_list(
                                                    ch,
                                                    gedk_fx_spec::PortKind::Audio,
                                                    gedk_fx_spec::SignalPolarity::Bipolar,
                                                    0.0,
                                                );
                                                in_list.push(AudioBusSpec {
                                                    name: "Main".to_string(),
                                                    channels,
                                                    is_main: true,
                                                    optional: false,
                                                    kind: gedk_fx_spec::PortKind::Audio,
                                                    polarity: gedk_fx_spec::SignalPolarity::Bipolar,
                                                    normal_voltage: 0.0,
                                                    ports,
                                                });
                                            }
                                            if mk == "outputs"
                                                && let UiVal::Arr(ch) = mv
                                            {
                                                let (channels, ports) = parse_port_decl_list(
                                                    ch,
                                                    gedk_fx_spec::PortKind::Audio,
                                                    gedk_fx_spec::SignalPolarity::Bipolar,
                                                    0.0,
                                                );
                                                out_list.push(AudioBusSpec {
                                                    name: "Main".to_string(),
                                                    channels,
                                                    is_main: true,
                                                    optional: false,
                                                    kind: gedk_fx_spec::PortKind::Audio,
                                                    polarity: gedk_fx_spec::SignalPolarity::Bipolar,
                                                    normal_voltage: 0.0,
                                                    ports,
                                                });
                                            }
                                        }
                                    }
                                }
                                "auxInputs" => {
                                    if let UiVal::Arr(items) = bv {
                                        for item in items {
                                            if let Some(spec) = parse_aux_bus(item) {
                                                in_list.push(spec);
                                            }
                                        }
                                    }
                                }
                                "auxOutputs" => {
                                    if let UiVal::Arr(items) = bv {
                                        for item in items {
                                            if let Some(spec) = parse_aux_bus(item) {
                                                out_list.push(spec);
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        if !in_list.is_empty() {
                            ab.inputs = Some(in_list);
                        }
                        if !out_list.is_empty() {
                            ab.outputs = Some(out_list);
                        }
                        self.program.meta.buses = Some(ab);
                    }
                }
                "plugin" => {
                    if let UiVal::Obj(pf) = v {
                        let mut pm = PluginMeta::default();
                        for (pk, pv) in pf {
                            let UiVal::Str(s) = pv else { continue };
                            match pk.as_str() {
                                "id" => pm.id = Some(s.clone()),
                                "vst3Fuid" => pm.vst3_fuid = Some(s.clone()),
                                "auManufacturer" => pm.au_manufacturer = Some(s.clone()),
                                "auSubtype" => pm.au_subtype = Some(s.clone()),
                                "lv2Uri" => pm.lv2_uri = Some(s.clone()),
                                "vendor" => pm.vendor = Some(s.clone()),
                                _ => {}
                            }
                        }
                        self.program.meta.plugin = pm;
                    }
                }
                _ => {}
            }
        }
        if !saw_name {
            self.error(
                self.entry_idx,
                span,
                Some("missing-plugin-name"),
                "root component passed to `createPlugin` is missing required `name` prop",
            );
        }
        if saw_inputs_or_outputs && saw_buses {
            self.error(
                self.entry_idx,
                span,
                Some("conflicting-audio-layout"),
                "`inputs`/`outputs` and `buses` cannot be combined on the `createPlugin` root component",
            );
        }
    }

    // -----------------------------------------------------------------------
    // Cross-module symbol resolution
    // -----------------------------------------------------------------------

    fn resolve_symbol(&self, module: usize, name: &str) -> ResolvedSymbol<'a> {
        let m = &self.modules[module];

        // 1. Check local top-level declarations in this module.
        if let Some(found) = find_local_decl(module, m, name) {
            return found;
        }

        // 2. Check imports in this module.
        for stmt in &m.program.body {
            let Statement::ImportDeclaration(imp) = stmt else {
                continue;
            };
            let Some(specifiers) = &imp.specifiers else {
                continue;
            };
            let source_spec = imp.source.value.as_str();
            for sp in specifiers {
                let ImportDeclarationSpecifier::ImportSpecifier(named) = sp else {
                    continue;
                };
                if named.local.name.as_str() != name {
                    continue;
                }
                let imported_name = named.imported.name().as_str();
                match source_spec {
                    "studio-ui-react" => {
                        return ResolvedSymbol::VirtualUi;
                    }
                    "studio-tokens" => {
                        return ResolvedSymbol::VirtualToken;
                    }
                    "gedk/jsfx" => {
                        return ResolvedSymbol::VirtualJsfx;
                    }
                    _ => {}
                }
                if let Some(&target_mod) = m.imports.get(source_spec)
                    && let Some(resolved) = self.module_exports.resolve(target_mod, imported_name)
                {
                    match &resolved.target {
                        ExportTarget::Intrinsic { name: intr, .. } => {
                            return ResolvedSymbol::Intrinsic(intr);
                        }
                        ExportTarget::Local {
                            module: def_mod,
                            local_name,
                        } => {
                            if let Some(found) =
                                find_local_decl(*def_mod, &self.modules[*def_mod], local_name)
                            {
                                return found;
                            }
                        }
                    }
                }
            }
        }

        // 3. Ambient intrinsics only inside built-in package modules (e.g. `@gedk/std/hooks.gedk`
        //    calling `useScope`). User modules must explicitly import intrinsics from `gedk/std`,
        //    `gedk/core`, or `gedk/hooks`.
        if packages::is_builtin_module_id(&m.id) {
            match name {
                "useScope" => return ResolvedSymbol::Intrinsic("useScope"),
                "useParam" => return ResolvedSymbol::Intrinsic("useParam"),
                "usePersistedState" => return ResolvedSymbol::Intrinsic("usePersistedState"),
                "useState" => return ResolvedSymbol::Intrinsic("useState"),
                "useRef" => return ResolvedSymbol::Intrinsic("useRef"),
                "useMemo" => return ResolvedSymbol::Intrinsic("useMemo"),
                "useDsp" => return ResolvedSymbol::Intrinsic("useDsp"),
                "useMidi" => return ResolvedSymbol::Intrinsic("useMidi"),
                "useSignal" => return ResolvedSymbol::Intrinsic("useSignal"),
                "useHostState" => return ResolvedSymbol::Intrinsic("useHostState"),
                "useAudioAsset" => return ResolvedSymbol::Intrinsic("useAudioAsset"),
                "host" => return ResolvedSymbol::Intrinsic("host"),
                "createPlugin" => return ResolvedSymbol::Intrinsic("createPlugin"),
                "Namespace" => return ResolvedSymbol::Intrinsic("Namespace"),
                _ => {}
            }
        }

        // 4. Retired imperative symbols.
        if let Some((code, msg)) = retired_symbol_diagnostic(name) {
            return ResolvedSymbol::Retired(code, msg);
        }

        ResolvedSymbol::Unknown
    }

    // -----------------------------------------------------------------------
    // Component & custom hook evaluation
    // -----------------------------------------------------------------------

    fn eval_component_call(
        &mut self,
        module: usize,
        name: &str,
        target: DspTarget<'a>,
        props: UiVal<'a>,
        is_root: bool,
    ) -> UiVal<'a> {
        let key = (module, name.to_string());
        if self.component_call_stack.contains(&key) {
            return UiVal::Undefined;
        }
        self.component_call_stack.push(key);
        let res = self.eval_fn_body(module, target, &[props], is_root, HashMap::new());
        self.component_call_stack.pop();
        res
    }

    fn eval_custom_hook_call(
        &mut self,
        module: usize,
        name: &str,
        target: DspTarget<'a>,
        args: &[UiVal<'a>],
        call_span: Span,
        caller_module: usize,
    ) -> UiVal<'a> {
        let key = (module, name.to_string());
        if self.hook_call_stack.contains(&key) {
            self.error(
                caller_module,
                call_span,
                Some("recursive-ui-hook"),
                format!("recursive custom hook `{name}` is not allowed"),
            );
            return UiVal::Undefined;
        }
        self.hook_call_stack.push(key);
        let res = self.eval_fn_body(module, target, args, false, HashMap::new());
        self.hook_call_stack.pop();
        res
    }

    fn eval_fn_body(
        &mut self,
        module: usize,
        target: DspTarget<'a>,
        args: &[UiVal<'a>],
        is_root_component: bool,
        captured: HashMap<String, UiVal<'a>>,
    ) -> UiVal<'a> {
        let (params, stmts, arrow_expr) = match target {
            DspTarget::Func(_, f, _) | DspTarget::FuncExpr(_, f, _) => {
                (&f.params, f.body.as_ref().map(|b| b.statements.as_slice()), None)
            }
            DspTarget::Arrow(_, af, _) => match &af.body {
                ArrowFunctionBody::FunctionBody(b) => {
                    (&af.params, Some(b.statements.as_slice()), None)
                }
                other => (&af.params, None, other.as_expression()),
            },
        };

        let mut env = captured;
        for (idx, param) in params.items.iter().enumerate() {
            let val = args.get(idx).cloned().unwrap_or(UiVal::Undefined);
            self.bind_pattern(module, &param.pattern, val, &mut env);
        }

        if let Some(expr) = arrow_expr {
            if is_root_component {
                self.inspect_root_jsx(module, expr, &env);
            }
            return self.eval_expr(module, expr, &env);
        }

        if let Some(stmts) = stmts {
            return match self.eval_stmts(module, stmts, &mut env, is_root_component) {
                StmtFlow::Returned(v) => v,
                StmtFlow::Fallthrough | StmtFlow::PartialReturn => UiVal::Undefined,
            };
        }

        UiVal::Undefined
    }

    fn eval_stmts(
        &mut self,
        module: usize,
        stmts: &'a [Statement<'a>],
        env: &mut HashMap<String, UiVal<'a>>,
        is_root_component: bool,
    ) -> StmtFlow<'a> {
        let saved_dyn = self.in_dynamic_context;
        let mut saw_partial_return = false;

        for stmt in stmts {
            match stmt {
                Statement::VariableDeclaration(vd) => {
                    for decl in &vd.declarations {
                        let val = decl
                            .init
                            .as_ref()
                            .map(|e| self.eval_expr(module, e, env))
                            .unwrap_or(UiVal::Undefined);
                        self.bind_pattern(module, &decl.id, val, env);
                    }
                }
                Statement::ExpressionStatement(es) => {
                    let _ = self.eval_expr(module, &es.expression, env);
                }
                Statement::ReturnStatement(ret) => {
                    let val = if let Some(arg) = &ret.argument {
                        if is_root_component && !self.in_dynamic_context {
                            self.inspect_root_jsx(module, arg, env);
                        }
                        self.eval_expr(module, arg, env)
                    } else {
                        UiVal::Undefined
                    };
                    self.in_dynamic_context = saved_dyn;
                    return StmtFlow::Returned(val);
                }
                Statement::BlockStatement(bs) => {
                    let mut inner = env.clone();
                    match self.eval_stmts(module, &bs.body, &mut inner, is_root_component) {
                        StmtFlow::Returned(v) => {
                            self.in_dynamic_context = saved_dyn;
                            return StmtFlow::Returned(v);
                        }
                        StmtFlow::PartialReturn => {
                            self.in_dynamic_context = true;
                            saw_partial_return = true;
                        }
                        StmtFlow::Fallthrough => {}
                    }
                }
                Statement::IfStatement(ifs) => {
                    let cond = self.eval_expr(module, &ifs.test, env);
                    match const_truthy(&cond) {
                        Some(true) => {
                            match self.eval_single_stmt(
                                module,
                                &ifs.consequent,
                                env,
                                is_root_component,
                            ) {
                                StmtFlow::Returned(v) => {
                                    self.in_dynamic_context = saved_dyn;
                                    return StmtFlow::Returned(v);
                                }
                                StmtFlow::PartialReturn => {
                                    self.in_dynamic_context = true;
                                    saw_partial_return = true;
                                }
                                StmtFlow::Fallthrough => {}
                            }
                        }
                        Some(false) => {
                            if let Some(alt) = &ifs.alternate {
                                match self.eval_single_stmt(module, alt, env, is_root_component) {
                                    StmtFlow::Returned(v) => {
                                        self.in_dynamic_context = saved_dyn;
                                        return StmtFlow::Returned(v);
                                    }
                                    StmtFlow::PartialReturn => {
                                        self.in_dynamic_context = true;
                                        saw_partial_return = true;
                                    }
                                    StmtFlow::Fallthrough => {}
                                }
                            }
                        }
                        None => {
                            let prev = self.in_dynamic_context;
                            self.in_dynamic_context = true;
                            let mut then_env = env.clone();
                            let then_flow = self.eval_single_stmt(
                                module,
                                &ifs.consequent,
                                &mut then_env,
                                is_root_component,
                            );
                            let alt_flow = if let Some(alt) = &ifs.alternate {
                                let mut alt_env = env.clone();
                                self.eval_single_stmt(module, alt, &mut alt_env, is_root_component)
                            } else {
                                StmtFlow::Fallthrough
                            };
                            self.in_dynamic_context = prev;

                            match (then_flow, alt_flow) {
                                (StmtFlow::Returned(_), StmtFlow::Returned(_)) => {
                                    self.in_dynamic_context = saved_dyn;
                                    return StmtFlow::Returned(UiVal::Undefined);
                                }
                                (StmtFlow::Fallthrough, StmtFlow::Fallthrough) => {}
                                _ => {
                                    // Runtime early return on one path makes the continuation dynamic.
                                    self.in_dynamic_context = true;
                                    saw_partial_return = true;
                                }
                            }
                        }
                    }
                }
                Statement::ForStatement(fs) => {
                    let prev = self.in_dynamic_context;
                    self.in_dynamic_context = true;
                    let mut loop_env = env.clone();
                    let flow = self.eval_single_stmt(module, &fs.body, &mut loop_env, false);
                    self.in_dynamic_context = prev;
                    if !matches!(flow, StmtFlow::Fallthrough) {
                        self.in_dynamic_context = true;
                        saw_partial_return = true;
                    }
                }
                Statement::WhileStatement(ws) => {
                    let prev = self.in_dynamic_context;
                    self.in_dynamic_context = true;
                    let mut loop_env = env.clone();
                    let flow = self.eval_single_stmt(module, &ws.body, &mut loop_env, false);
                    self.in_dynamic_context = prev;
                    if !matches!(flow, StmtFlow::Fallthrough) {
                        self.in_dynamic_context = true;
                        saw_partial_return = true;
                    }
                }
                Statement::DoWhileStatement(dw) => {
                    self.error(
                        module,
                        dw.span,
                        Some("do-while-not-supported"),
                        "`do { ... } while (...)` is not supported",
                    );
                }
                Statement::FunctionDeclaration(f) => {
                    if let Some(id) = &f.id {
                        let bc = Rc::new(BoundDspClosure {
                            module,
                            kind: BoundDspKind::Target(DspTarget::Func(module, f, f.span)),
                            env: self.capture_ui_env(env),
                        });
                        env.insert(id.name.to_string(), UiVal::Fn(bc));
                    }
                }
                Statement::ClassDeclaration(c) => {
                    self.error(
                        module,
                        c.span,
                        Some("retired-class"),
                        "`class` declarations have been removed",
                    );
                }
                _ => {}
            }
        }
        self.in_dynamic_context = saved_dyn;
        if saw_partial_return {
            StmtFlow::PartialReturn
        } else {
            StmtFlow::Fallthrough
        }
    }

    fn eval_single_stmt(
        &mut self,
        module: usize,
        stmt: &'a Statement<'a>,
        env: &mut HashMap<String, UiVal<'a>>,
        is_root_component: bool,
    ) -> StmtFlow<'a> {
        self.eval_stmts(module, std::slice::from_ref(stmt), env, is_root_component)
    }

    fn bind_pattern(
        &mut self,
        module: usize,
        pat: &'a BindingPattern<'a>,
        val: UiVal<'a>,
        env: &mut HashMap<String, UiVal<'a>>,
    ) {
        match pat {
            BindingPattern::BindingIdentifier(id) => {
                let name = id.name.to_string();
                let tagged = match val {
                    UiVal::UiState { kind, .. } => UiVal::UiState {
                        name: name.clone(),
                        kind,
                    },
                    other => other,
                };
                env.insert(name, tagged);
            }
            BindingPattern::AssignmentPattern(ap) => {
                let effective = match val {
                    UiVal::Undefined => self.eval_expr(module, &ap.right, env),
                    other => other,
                };
                self.bind_pattern(module, &ap.left, effective, env);
            }
            BindingPattern::ArrayPattern(arr) => {
                let runtime_src = is_runtime_val(&val);
                let items = match val {
                    UiVal::Arr(v) => v,
                    _ => Vec::new(),
                };
                for (i, elem) in arr.elements.iter().enumerate() {
                    if let Some(p) = elem {
                        let v = if runtime_src {
                            dynamic_expr_val()
                        } else {
                            items.get(i).cloned().unwrap_or(UiVal::Undefined)
                        };
                        self.bind_pattern(module, p, v, env);
                    }
                }
            }
            BindingPattern::ObjectPattern(obj) => {
                for prop in &obj.properties {
                    let key = if prop.computed {
                        prop.key
                            .as_expression()
                            .and_then(|e| match self.eval_expr(module, e, env) {
                                UiVal::Str(s) => Some(s),
                                UiVal::Num(n) => Some(format!("{n}")),
                                _ => None,
                            })
                    } else {
                        prop_key_name(&prop.key)
                    };
                    if let Some(key) = key {
                        let v = self.lookup_named_property(&val, &key);
                        self.bind_pattern(module, &prop.value, v, env);
                    } else if is_runtime_val(&val) {
                        self.bind_pattern(module, &prop.value, dynamic_expr_val(), env);
                    }
                }
            }
        }
    }

    fn inspect_root_jsx(
        &mut self,
        module: usize,
        expr: &'a Expression<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) {
        let Expression::JSXElement(el) = strip_ts(expr) else {
            return;
        };
        let Some(tag) = jsx_element_name(&el.opening_element.name) else {
            return;
        };
        if matches!(
            tag.as_str(),
            "Box" | "Column" | "Row" | "Stack" | "Card"
        ) {
            let attrs = self.eval_jsx_attrs(module, &el.opening_element.attributes, env);
            let mut w = None;
            let mut h = None;
            for (k, v) in attrs {
                if k == "width"
                    && let UiVal::Num(n) = v
                    && n.is_finite()
                    && n >= 0.0
                {
                    w = Some(n.round() as u32);
                }
                if k == "height"
                    && let UiVal::Num(n) = v
                    && n.is_finite()
                    && n >= 0.0
                {
                    h = Some(n.round() as u32);
                }
            }
            if let (Some(w), Some(h)) = (w, h) {
                self.program.meta.gfx = Some((w, h));
            }
        }
    }

    // -----------------------------------------------------------------------
    // Expression & JSX evaluation
    // -----------------------------------------------------------------------

    fn eval_expr(
        &mut self,
        module: usize,
        expr: &'a Expression<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) -> UiVal<'a> {
        let expr = strip_ts(expr);
        match expr {
            Expression::NumericLiteral(n) => UiVal::Num(n.value),
            Expression::BooleanLiteral(b) => UiVal::Bool(b.value),
            Expression::StringLiteral(s) => UiVal::Str(s.value.to_string()),
            Expression::NullLiteral(_) => UiVal::Null,
            Expression::TemplateLiteral(tl) => {
                let mut out = String::new();
                let mut has_runtime = false;
                for (i, q) in tl.quasis.iter().enumerate() {
                    if let Some(cooked) = &q.value.cooked {
                        out.push_str(cooked.as_str());
                    } else {
                        out.push_str(q.value.raw.as_str());
                    }
                    if let Some(sub) = tl.expressions.get(i) {
                        let v = self.eval_expr(module, sub, env);
                        if is_runtime_val(&v) {
                            has_runtime = true;
                        } else {
                            match v {
                                UiVal::Str(s) => out.push_str(&s),
                                UiVal::Num(n) => out.push_str(&format!("{n}")),
                                UiVal::Bool(b) => out.push_str(if b { "true" } else { "false" }),
                                _ => {}
                            }
                        }
                    }
                }
                if has_runtime {
                    dynamic_expr_val()
                } else {
                    UiVal::Str(out)
                }
            }
            Expression::Identifier(id) => {
                let name = id.name.as_str();
                if name == "undefined" {
                    return UiVal::Undefined;
                }
                if let Some(v) = env.get(name) {
                    return v.clone();
                }
                match self.resolve_symbol(module, name) {
                    ResolvedSymbol::Intrinsic("host") => {
                        self.error(
                            module,
                            id.span,
                            Some("host-context-in-ui"),
                            "reading `host.*` directly in UI code is not allowed; publish via `useDsp` `signals` and `useSignal`",
                        );
                        UiVal::Undefined
                    }
                    ResolvedSymbol::ModuleFn {
                        module: f_mod,
                        target,
                        ..
                    } => UiVal::Fn(Rc::new(BoundDspClosure {
                        module: f_mod,
                        kind: BoundDspKind::Target(target),
                        env: HashMap::new(),
                    })),
                    ResolvedSymbol::ModuleConst {
                        module: c_mod,
                        decl_span,
                        expr: c_expr,
                    } => {
                        let key = (c_mod, decl_span.start, decl_span.end);
                        if let Some(cached) = self.module_consts_cache.get(&key) {
                            return cached.clone();
                        }
                        if !self.evaluating_consts.insert(key) {
                            return UiVal::Undefined;
                        }
                        let empty = HashMap::new();
                        let val = self.eval_expr(c_mod, c_expr, &empty);
                        self.evaluating_consts.remove(&key);
                        self.module_consts_cache.insert(key, val.clone());
                        val
                    }
                    ResolvedSymbol::Retired(code, msg) => {
                        self.error(module, id.span, Some(code), msg);
                        UiVal::Undefined
                    }
                    _ => UiVal::Undefined,
                }
            }
            Expression::UnaryExpression(u) => {
                let v = self.eval_expr(module, &u.argument, env);
                match u.operator {
                    UnaryOperator::UnaryNegation => match v {
                        UiVal::Num(n) => UiVal::Num(-n),
                        _ if is_runtime_val(&v) => dynamic_expr_val(),
                        _ => UiVal::Undefined,
                    },
                    UnaryOperator::UnaryPlus => match v {
                        UiVal::Num(n) => UiVal::Num(n),
                        _ if is_runtime_val(&v) => dynamic_expr_val(),
                        _ => UiVal::Undefined,
                    },
                    UnaryOperator::BitwiseNot => match v {
                        UiVal::Num(n) => UiVal::Num((!(n as i32)) as f64),
                        _ if is_runtime_val(&v) => dynamic_expr_val(),
                        _ => UiVal::Undefined,
                    },
                    UnaryOperator::LogicalNot => match const_truthy(&v) {
                        Some(b) => UiVal::Bool(!b),
                        None => dynamic_expr_val(),
                    },
                    UnaryOperator::Void => UiVal::Undefined,
                    _ => {
                        if is_runtime_val(&v) {
                            dynamic_expr_val()
                        } else {
                            UiVal::Undefined
                        }
                    }
                }
            }
            Expression::BinaryExpression(b) => {
                let l = self.eval_expr(module, &b.left, env);
                let r = self.eval_expr(module, &b.right, env);
                eval_binary_ui(b.operator, &l, &r)
            }
            Expression::LogicalExpression(l) => {
                let left = self.eval_expr(module, &l.left, env);
                match l.operator {
                    LogicalOperator::Coalesce => match left {
                        UiVal::Undefined | UiVal::Null => self.eval_expr(module, &l.right, env),
                        ref other if is_runtime_val(other) => {
                            let prev = self.in_dynamic_context;
                            self.in_dynamic_context = true;
                            let _ = self.eval_expr(module, &l.right, env);
                            self.in_dynamic_context = prev;
                            dynamic_expr_val()
                        }
                        other => other,
                    },
                    LogicalOperator::And => match const_truthy(&left) {
                        Some(false) => left,
                        Some(true) => self.eval_expr(module, &l.right, env),
                        None => {
                            let prev = self.in_dynamic_context;
                            self.in_dynamic_context = true;
                            let _ = self.eval_expr(module, &l.right, env);
                            self.in_dynamic_context = prev;
                            UiVal::UiState {
                                name: "<cond>".to_string(),
                                kind: "expr",
                            }
                        }
                    },
                    LogicalOperator::Or => match const_truthy(&left) {
                        Some(true) => left,
                        Some(false) => self.eval_expr(module, &l.right, env),
                        None => {
                            let prev = self.in_dynamic_context;
                            self.in_dynamic_context = true;
                            let _ = self.eval_expr(module, &l.right, env);
                            self.in_dynamic_context = prev;
                            UiVal::UiState {
                                name: "<cond>".to_string(),
                                kind: "expr",
                            }
                        }
                    },
                }
            }
            Expression::ConditionalExpression(c) => {
                let test = self.eval_expr(module, &c.test, env);
                match const_truthy(&test) {
                    Some(true) => self.eval_expr(module, &c.consequent, env),
                    Some(false) => self.eval_expr(module, &c.alternate, env),
                    None => {
                        let prev = self.in_dynamic_context;
                        self.in_dynamic_context = true;
                        let _ = self.eval_expr(module, &c.consequent, env);
                        let _ = self.eval_expr(module, &c.alternate, env);
                        self.in_dynamic_context = prev;
                        UiVal::UiState {
                            name: "<cond>".to_string(),
                            kind: "expr",
                        }
                    }
                }
            }
            Expression::ObjectExpression(obj) => {
                let mut fields = Vec::new();
                for prop in &obj.properties {
                    match prop {
                        ObjectPropertyKind::ObjectProperty(p) => {
                            if let Some(k) = prop_key_name(&p.key) {
                                let v = self.eval_expr(module, &p.value, env);
                                if let Some(slot) = fields.iter_mut().find(|(ek, _)| ek == &k) {
                                    slot.1 = v;
                                } else {
                                    fields.push((k, v));
                                }
                            }
                        }
                        ObjectPropertyKind::SpreadProperty(sp) => {
                            if let UiVal::Obj(inner) = self.eval_expr(module, &sp.argument, env) {
                                for (k, v) in inner {
                                    if let Some(slot) = fields.iter_mut().find(|(ek, _)| ek == &k) {
                                        slot.1 = v;
                                    } else {
                                        fields.push((k, v));
                                    }
                                }
                            }
                        }
                    }
                }
                UiVal::Obj(fields)
            }
            Expression::ArrayExpression(arr) => {
                let mut items = Vec::new();
                for el in &arr.elements {
                    match el {
                        ArrayExpressionElement::SpreadElement(sp) => {
                            if let UiVal::Arr(v) = self.eval_expr(module, &sp.argument, env) {
                                items.extend(v);
                            }
                        }
                        _ => {
                            if let Some(e) = el.as_expression() {
                                items.push(self.eval_expr(module, e, env));
                            }
                        }
                    }
                }
                UiVal::Arr(items)
            }
            Expression::ChainExpression(ch) => match &ch.expression {
                ChainElement::StaticMemberExpression(sm) => {
                    self.eval_static_member(module, sm, env)
                }
                ChainElement::ComputedMemberExpression(cm) => {
                    self.eval_computed_member(module, cm, env)
                }
                ChainElement::CallExpression(call) => self.eval_call(module, call, env),
                _ => UiVal::Undefined,
            },
            Expression::StaticMemberExpression(sm) => self.eval_static_member(module, sm, env),
            Expression::ComputedMemberExpression(cm) => self.eval_computed_member(module, cm, env),
            Expression::ArrowFunctionExpression(af) => UiVal::Fn(Rc::new(BoundDspClosure {
                module,
                kind: BoundDspKind::Target(DspTarget::Arrow(module, af, af.span)),
                env: self.capture_ui_env(env),
            })),
            Expression::FunctionExpression(fe) => UiVal::Fn(Rc::new(BoundDspClosure {
                module,
                kind: BoundDspKind::Target(DspTarget::FuncExpr(module, fe, fe.span)),
                env: self.capture_ui_env(env),
            })),
            Expression::CallExpression(call) => self.eval_call(module, call, env),
            Expression::NewExpression(ne) => {
                self.error(
                    module,
                    ne.span,
                    Some("retired-class"),
                    "`new` expressions and classes have been removed",
                );
                UiVal::Undefined
            }
            Expression::JSXElement(el) => {
                self.eval_jsx_element(module, el, env);
                UiVal::Jsx
            }
            Expression::JSXFragment(frag) => {
                for ch in &frag.children {
                    self.eval_jsx_child(module, ch, env);
                }
                UiVal::Jsx
            }
            _ => UiVal::Undefined,
        }
    }

    fn eval_static_member(
        &mut self,
        module: usize,
        sm: &'a StaticMemberExpression<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) -> UiVal<'a> {
        let prop = sm.property.name.as_str();
        // Check `host.*` in UI context.
        if let Some("host") = ident_name(&sm.object)
            && !env.contains_key("host")
            && matches!(
                self.resolve_symbol(module, "host"),
                ResolvedSymbol::Intrinsic("host")
            )
        {
            self.error(
                module,
                sm.span,
                Some("host-context-in-ui"),
                format!(
                    "reading `host.{prop}` directly in UI code is not allowed; publish via `useDsp` `signals` and `useSignal`"
                ),
            );
            return UiVal::Undefined;
        }
        // Check `Math.*` constants.
        if let Some("Math") = ident_name(&sm.object)
            && !env.contains_key("Math")
            && let Some(c) = gedk_fx_spec::math::const_value(prop)
        {
            return UiVal::Num(c);
        }
        let obj = self.eval_expr(module, &sm.object, env);
        self.lookup_named_property(&obj, prop)
    }

    fn eval_computed_member(
        &mut self,
        module: usize,
        cm: &'a ComputedMemberExpression<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) -> UiVal<'a> {
        let obj = self.eval_expr(module, &cm.object, env);
        let idx = self.eval_expr(module, &cm.expression, env);
        if is_runtime_val(&idx) {
            return dynamic_expr_val();
        }
        match (&obj, &idx) {
            (UiVal::Arr(v), UiVal::Num(n)) if *n >= 0.0 => {
                v.get(*n as usize).cloned().unwrap_or(UiVal::Undefined)
            }
            (_, UiVal::Str(k)) => self.lookup_named_property(&obj, k),
            _ if is_runtime_val(&obj) => dynamic_expr_val(),
            _ => UiVal::Undefined,
        }
    }

    fn lookup_named_property(&self, obj: &UiVal<'a>, prop: &str) -> UiVal<'a> {
        match obj {
            UiVal::Undefined | UiVal::Null => UiVal::Undefined,
            UiVal::Param(idx) if prop == "value" => UiVal::ParamValue(*idx),
            UiVal::AudioAsset(aid) => {
                let def = &self.program.audio_assets[*aid];
                match prop {
                    "length" => UiVal::Num(def.frames as f64),
                    "sampleRate" => UiVal::Num(def.sample_rate as f64),
                    "channels" => UiVal::Num(def.channels as f64),
                    _ => UiVal::Undefined,
                }
            }
            UiVal::Obj(fields) => fields
                .iter()
                .find(|(k, _)| k == prop)
                .map(|(_, v)| v.clone())
                .unwrap_or(UiVal::Undefined),
            UiVal::Arr(arr) if prop == "length" => UiVal::Num(arr.len() as f64),
            UiVal::Str(s) if prop == "length" => UiVal::Num(s.chars().count() as f64),
            UiVal::SubscribedBuffer(idx) if prop == "length" => {
                UiVal::Num(self.program.display_buffer_decls[*idx].length as f64)
            }
            other if is_runtime_val(other) => dynamic_expr_val(),
            _ => UiVal::Undefined,
        }
    }

    fn eval_call(
        &mut self,
        module: usize,
        call: &'a CallExpression<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) -> UiVal<'a> {
        let callee = strip_ts(&call.callee);

        // 1. Scoped method calls: `scope.useParam(...)`, `scope.usePersistedState(...)`, `scope.useScope(...)`,
        //    or `Math.<fn>(...)`.
        if let Expression::StaticMemberExpression(sm) = callee {
            let prop = sm.property.name.as_str();
            if let Some("Math") = ident_name(&sm.object)
                && !env.contains_key("Math")
            {
                let args: Vec<UiVal<'a>> = call
                    .arguments
                    .iter()
                    .filter_map(|a| a.as_expression())
                    .map(|e| self.eval_expr(module, e, env))
                    .collect();
                return eval_math_call(prop, &args);
            }
            let obj = self.eval_expr(module, &sm.object, env);
            if let UiVal::Scope(scope_segs) = obj {
                return match prop {
                    "useParam" => self.handle_use_param(module, call, env, Some(&scope_segs)),
                    "usePersistedState" => {
                        self.handle_use_persisted_state(module, call, env, Some(&scope_segs))
                    }
                    "useScope" => self.handle_use_scope(module, call, env, Some(&scope_segs)),
                    _ => UiVal::Undefined,
                };
            }
            if is_runtime_val(&obj) {
                return dynamic_expr_val();
            }
            return UiVal::Undefined;
        }

        // 2. Direct identifier call.
        let Some(name) = ident_name(callee) else {
            return UiVal::Undefined;
        };

        // Check local closure binding first.
        if let Some(UiVal::Fn(_)) = env.get(name) {
            return UiVal::Undefined;
        }

        match self.resolve_symbol(module, name) {
            ResolvedSymbol::Intrinsic("useParam") => self.handle_use_param(module, call, env, None),
            ResolvedSymbol::Intrinsic("useScope") => self.handle_use_scope(module, call, env, None),
            ResolvedSymbol::Intrinsic("usePersistedState") => {
                self.handle_use_persisted_state(module, call, env, None)
            }
            ResolvedSymbol::Intrinsic("useState") => {
                if self.in_dynamic_context {
                    self.error(
                        module,
                        call.span,
                        Some("use-param-in-dynamic-context"),
                        "`useState` cannot be called inside runtime conditionals or loops",
                    );
                }
                UiVal::Arr(vec![
                    UiVal::UiState {
                        name: "useState".to_string(),
                        kind: "useState",
                    },
                    UiVal::Undefined,
                ])
            }
            ResolvedSymbol::Intrinsic("useRef") => UiVal::Obj(vec![(
                "current".to_string(),
                UiVal::UiState {
                    name: "useRef".to_string(),
                    kind: "useRef",
                },
            )]),
            ResolvedSymbol::Intrinsic("useHostState") => UiVal::UiState {
                name: "useHostState".to_string(),
                kind: "useHostState",
            },
            ResolvedSymbol::Intrinsic("useMemo") => UiVal::UiState {
                name: "useMemo".to_string(),
                kind: "useMemo",
            },
            ResolvedSymbol::Intrinsic("useAudioAsset") => {
                self.handle_use_audio_asset(module, call, env)
            }
            ResolvedSymbol::Intrinsic("useDsp") => self.handle_use_dsp(module, call, env),
            ResolvedSymbol::Intrinsic("useMidi") => self.handle_use_midi(module, call, env),
            ResolvedSymbol::Intrinsic("useSignal") => self.handle_use_signal(module, call, env),
            ResolvedSymbol::ModuleFn {
                module: f_mod,
                name: f_name,
                target,
            } => {
                // `useAudioAsset` shim defined in `@gedk/std/index.gedk` / `@gedk/hooks/index.gedk`.
                if f_name == "useAudioAsset" && packages::is_builtin_module_id(&self.modules[f_mod].id)
                {
                    return self.handle_use_audio_asset(module, call, env);
                }
                let args: Vec<UiVal<'a>> = call
                    .arguments
                    .iter()
                    .filter_map(|a| a.as_expression())
                    .map(|e| self.eval_expr(module, e, env))
                    .collect();
                if is_custom_hook_name(&f_name) {
                    self.eval_custom_hook_call(f_mod, &f_name, target, &args, call.span, module)
                } else {
                    self.eval_fn_body(f_mod, target, &args, false, HashMap::new())
                }
            }
            ResolvedSymbol::Retired(code, msg) => {
                self.error(module, call.span, Some(code), msg);
                UiVal::Undefined
            }
            _ => UiVal::Undefined,
        }
    }

    // -----------------------------------------------------------------------
    // Built-in hooks
    // -----------------------------------------------------------------------

    fn handle_use_scope(
        &mut self,
        module: usize,
        call: &'a CallExpression<'a>,
        env: &HashMap<String, UiVal<'a>>,
        parent_override: Option<&[String]>,
    ) -> UiVal<'a> {
        let id_arg = call
            .arguments
            .first()
            .and_then(|a| a.as_expression())
            .map(|e| (e.span(), self.eval_expr(module, e, env)));
        let parent_arg = call
            .arguments
            .get(1)
            .and_then(|a| a.as_expression())
            .map(|e| (e.span(), self.eval_expr(module, e, env)));

        let mut segs = if let Some(p) = parent_override {
            p.to_vec()
        } else if let Some((pspan, pval)) = parent_arg {
            match pval {
                UiVal::Scope(s) => s,
                UiVal::Undefined | UiVal::Null => self.namespace_stack.clone(),
                _ => {
                    self.error(
                        module,
                        pspan,
                        Some("invalid-scope-parent"),
                        "invalid `parent` passed to `useScope`",
                    );
                    self.namespace_stack.clone()
                }
            }
        } else {
            self.namespace_stack.clone()
        };

        if let Some((ispan, ival)) = id_arg {
            match ival {
                UiVal::Str(s) => {
                    if !is_valid_scope_segment(&s) {
                        self.error(
                            module,
                            ispan,
                            Some("invalid-scope-segment"),
                            format!(
                                "invalid scope segment `{s}`: must match `^[a-zA-Z0-9_-]+$` (1..=64 chars)"
                            ),
                        );
                    } else {
                        segs.push(s);
                    }
                }
                UiVal::Undefined | UiVal::Null => {}
                _ => {
                    self.error(
                        module,
                        ispan,
                        Some("dynamic-scope-id"),
                        "`useScope(id)` requires a compile-time constant string",
                    );
                }
            }
        }

        UiVal::Scope(segs)
    }

    fn handle_use_param(
        &mut self,
        module: usize,
        call: &'a CallExpression<'a>,
        env: &HashMap<String, UiVal<'a>>,
        scope_override: Option<&[String]>,
    ) -> UiVal<'a> {
        if self.in_dynamic_context {
            self.error(
                module,
                call.span,
                Some("use-param-in-dynamic-context"),
                "`useParam` cannot be called inside runtime conditionals or loops",
            );
        }

        let Some(arg_expr) = call.arguments.first().and_then(|a| a.as_expression()) else {
            self.error(module, call.span, None, "`useParam` requires an options object");
            return UiVal::Undefined;
        };
        let UiVal::Obj(fields) = self.eval_expr(module, arg_expr, env) else {
            self.error(
                module,
                arg_expr.span(),
                None,
                "`useParam` argument must be a compile-time options object",
            );
            return UiVal::Undefined;
        };

        let mut id_opt: Option<String> = None;
        let mut name: Option<String> = None;
        let mut unit: Option<String> = None;
        let mut default: Option<f64> = None;
        let mut min: Option<f64> = None;
        let mut max: Option<f64> = None;
        let mut step: Option<f64> = None;
        let mut hidden = false;
        let mut choices: Vec<String> = Vec::new();
        let mut scale: Option<String> = None;
        let mut center: Option<f64> = None;
        let mut exponent: Option<f64> = None;

        for (k, v) in fields {
            match k.as_str() {
                "id" => {
                    if let UiVal::Str(s) = v {
                        id_opt = Some(s);
                    }
                }
                "name" => {
                    if let UiVal::Str(s) = v {
                        name = Some(s);
                    }
                }
                "unit" => {
                    if let UiVal::Str(s) = v {
                        unit = Some(s);
                    }
                }
                "default" => {
                    if let UiVal::Num(n) = v {
                        default = Some(n);
                    } else if let UiVal::Bool(b) = v {
                        default = Some(if b { 1.0 } else { 0.0 });
                    }
                }
                "min" => {
                    if let UiVal::Num(n) = v {
                        min = Some(n);
                    }
                }
                "max" => {
                    if let UiVal::Num(n) = v {
                        max = Some(n);
                    }
                }
                "step" => {
                    if let UiVal::Num(n) = v {
                        step = Some(n);
                    }
                }
                "hidden" => {
                    if let UiVal::Bool(b) = v {
                        hidden = b;
                    }
                }
                "choices" => {
                    if let UiVal::Arr(arr) = v {
                        choices = str_vec(&arr);
                    }
                }
                "scale" => {
                    if let UiVal::Str(s) = v {
                        scale = Some(s);
                    }
                }
                "center" => {
                    if let UiVal::Num(n) = v {
                        center = Some(n);
                    }
                }
                "exponent" => {
                    if let UiVal::Num(n) = v {
                        exponent = Some(n);
                    }
                }
                _ => {}
            }
        }

        let display_name = name.unwrap_or_else(|| format!("Param {}", self.program.sliders.len() + 1));
        let (id_leaf, id_explicit) = if let Some(explicit) = id_opt {
            if !is_valid_scope_segment(&explicit) {
                self.error(
                    module,
                    call.span,
                    Some("invalid-scope-segment"),
                    format!(
                        "invalid parameter id segment `{explicit}`: must match `^[a-zA-Z0-9_-]+$` (1..=64 chars)"
                    ),
                );
            }
            (explicit, true)
        } else {
            match derive_param_id_slug(&display_name) {
                Some(slug) => (slug, false),
                None => {
                    self.error(
                        module,
                        call.span,
                        Some("empty-derived-param-id"),
                        format!(
                            "parameter `{display_name}` produced an empty ASCII slug; pass an explicit `id`"
                        ),
                    );
                    (format!("s{}", self.program.sliders.len() + 1), false)
                }
            }
        };

        let prefix_segs = scope_override.unwrap_or(&self.namespace_stack);
        let full_id = if prefix_segs.is_empty() {
            id_leaf.clone()
        } else {
            format!("{}.{id_leaf}", prefix_segs.join("."))
        };

        if !self.param_ids_seen.insert(full_id.clone()) {
            self.error(
                module,
                call.span,
                None,
                format!("duplicate parameter id `{full_id}`"),
            );
        }
        let wire_id = hash_param_id(&full_id);
        if is_reserved_vst3_wire_id(wire_id) {
            self.error(
                module,
                call.span,
                Some("param-wire-id-reserved"),
                format!("31-bit wire ID hash ({wire_id}) of `{full_id}` falls in VST3's reserved MIDI CC range"),
            );
        }
        if let Some(prev) = self.param_wire_ids_seen.insert(wire_id, full_id.clone())
            && prev != full_id
        {
            self.error(
                module,
                call.span,
                None,
                format!("31-bit wire ID hash collision between `{prev}` and `{full_id}`"),
            );
        }

        let (lo, hi, st) = if !choices.is_empty() {
            (0.0, (choices.len().saturating_sub(1)) as f64, 1.0)
        } else {
            (
                min.unwrap_or(0.0),
                max.unwrap_or(1.0),
                step.unwrap_or(0.0),
            )
        };
        let def = default.unwrap_or(lo);
        let curve = match scale.as_deref() {
            Some("log") => Curve::Log(center),
            Some("sqr") => Curve::Sqr(exponent),
            _ => Curve::Linear,
        };

        let idx = self.program.sliders.len();
        let group = param_group_from_id(&full_id);
        self.program.sliders.push(Slider {
            number: idx + 1,
            id: full_id,
            id_leaf,
            id_explicit,
            options_span: Some((arg_expr.span().start, arg_expr.span().end)),
            group,
            from_use_param: true,
            name: display_name,
            unit,
            default: def,
            min: lo,
            max: hi,
            min_across_configs: lo.min(hi),
            max_across_configs: lo.max(hi),
            step: st,
            choices,
            hidden,
            curve,
            file: None,
            loc: self.loc(module, call.span),
        });
        UiVal::Param(idx)
    }

    fn handle_use_persisted_state(
        &mut self,
        module: usize,
        call: &'a CallExpression<'a>,
        env: &HashMap<String, UiVal<'a>>,
        scope_override: Option<&[String]>,
    ) -> UiVal<'a> {
        if self.in_dynamic_context {
            self.error(
                module,
                call.span,
                Some("persisted-state-in-dynamic-context"),
                "`usePersistedState` cannot be called inside runtime conditionals or loops",
            );
        }

        let Some(key_expr) = call.arguments.first().and_then(|a| a.as_expression()) else {
            self.error(module, call.span, None, "`usePersistedState` requires a key");
            return UiVal::Undefined;
        };
        let Some(init_expr) = call.arguments.get(1).and_then(|a| a.as_expression()) else {
            self.error(
                module,
                call.span,
                None,
                "`usePersistedState` requires an initial value",
            );
            return UiVal::Undefined;
        };

        let UiVal::Str(key_seg) = self.eval_expr(module, key_expr, env) else {
            self.error(
                module,
                key_expr.span(),
                Some("invalid-scope-segment"),
                "`usePersistedState` key must be a compile-time constant string",
            );
            return UiVal::Undefined;
        };
        if !is_valid_scope_segment(&key_seg) {
            self.error(
                module,
                key_expr.span(),
                Some("invalid-scope-segment"),
                format!("invalid persisted state key segment `{key_seg}`"),
            );
        }

        let prefix_segs = scope_override.unwrap_or(&self.namespace_stack);
        let full_key = if prefix_segs.is_empty() {
            key_seg
        } else {
            format!("{}.{key_seg}", prefix_segs.join("."))
        };

        if full_key.len() > MAX_PERSISTED_STATE_KEY_BYTES {
            self.error(
                module,
                key_expr.span(),
                Some("persisted-state-key-too-long"),
                format!(
                    "resolved `usePersistedState` key `{full_key}` exceeds {MAX_PERSISTED_STATE_KEY_BYTES} bytes"
                ),
            );
        }
        if !self.persisted_keys_seen.insert(full_key.clone()) {
            self.error(
                module,
                key_expr.span(),
                None,
                format!("duplicate `usePersistedState` key `{full_key}`"),
            );
        }

        let init_val = self.eval_expr(module, init_expr, env);
        let kind = match init_val {
            UiVal::Num(n) => {
                let gid = self.alloc_global(format!("__ps_{}", self.program.persisted_states.len()), false);
                PersistedStateKind::Number {
                    default: n,
                    global_id: gid,
                }
            }
            UiVal::Bool(b) => {
                let gid = self.alloc_global(format!("__ps_{}", self.program.persisted_states.len()), false);
                PersistedStateKind::Boolean {
                    default: b,
                    global_id: gid,
                }
            }
            UiVal::Str(s) => {
                let gid = self.alloc_global(format!("__ps_{}", self.program.persisted_states.len()), true);
                PersistedStateKind::String {
                    default: s,
                    global_id: gid,
                }
            }
            UiVal::Arr(arr) => {
                let mut defaults = Vec::with_capacity(arr.len());
                for item in arr {
                    if let UiVal::Num(n) = item {
                        defaults.push(n);
                    } else {
                        self.error(
                            module,
                            init_expr.span(),
                            Some("invalid-persisted-state-initial"),
                            "persisted state array must contain numeric constants",
                        );
                        break;
                    }
                }
                let bid = self.alloc_buffer(
                    format!("__ps_buf_{}", self.program.persisted_states.len()),
                    defaults.len() as u64,
                    module,
                    init_expr.span(),
                );
                PersistedStateKind::NumberArray {
                    defaults,
                    buffer_id: bid,
                }
            }
            _ => {
                self.error(
                    module,
                    init_expr.span(),
                    Some("invalid-persisted-state-initial"),
                    "unsupported initial value type for `usePersistedState`",
                );
                let gid = self.alloc_global(format!("__ps_{}", self.program.persisted_states.len()), false);
                PersistedStateKind::Number {
                    default: 0.0,
                    global_id: gid,
                }
            }
        };

        self.program.persisted_states.push(PersistedStateDecl {
            key: full_key.clone(),
            kind,
            loc: self.loc(module, call.span),
        });

        UiVal::Arr(vec![
            UiVal::PersistedState { key: full_key },
            UiVal::Undefined,
        ])
    }

    fn handle_use_audio_asset(
        &mut self,
        module: usize,
        call: &'a CallExpression<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) -> UiVal<'a> {
        if self.in_dynamic_context {
            self.error(
                module,
                call.span,
                Some("use-audio-asset-in-dynamic-context"),
                "`useAudioAsset` cannot be called inside runtime conditionals or loops",
            );
        }
        let Some(path_expr) = call.arguments.first().and_then(|a| a.as_expression()) else {
            self.error(
                module,
                call.span,
                Some("audio-asset-invalid-args"),
                "`useAudioAsset` requires a path argument",
            );
            return UiVal::Undefined;
        };
        let UiVal::Str(rel_path) = self.eval_expr(module, path_expr, env) else {
            self.error(
                module,
                path_expr.span(),
                Some("audio-asset-invalid-path"),
                "`useAudioAsset` path must be a compile-time string literal",
            );
            return UiVal::Undefined;
        };

        let mut max_frames: Option<usize> = None;
        let mut truncate = false;
        if let Some(opts_expr) = call.arguments.get(1).and_then(|a| a.as_expression()) {
            let UiVal::Obj(fields) = self.eval_expr(module, opts_expr, env) else {
                self.error(
                    module,
                    opts_expr.span(),
                    Some("audio-asset-invalid-options"),
                    "`useAudioAsset` options must be an object literal",
                );
                return UiVal::Undefined;
            };
            for (k, v) in fields {
                match k.as_str() {
                    "maxFrames" => {
                        if let UiVal::Num(n) = v
                            && n.is_finite()
                            && n >= 1.0
                        {
                            max_frames = Some(n as usize);
                        }
                    }
                    "truncate" => {
                        if let UiVal::Bool(b) = v {
                            truncate = b;
                        }
                    }
                    _ => {}
                }
            }
        }

        let importer_id = &self.modules[module].id;
        let repo_path = self.source.and_then(|s| s.repository_path());
        let asset_id = match resolve_asset_id(importer_id, &rel_path, repo_path.as_deref()) {
            Ok(id) => id,
            Err(e) => {
                self.error(
                    module,
                    path_expr.span(),
                    Some("audio-asset-not-found"),
                    format!("could not resolve audio asset `{rel_path}`: {e}"),
                );
                return UiVal::Undefined;
            }
        };

        let Some(bytes) = self.source.and_then(|s| s.load_bytes(&asset_id)) else {
            self.error(
                module,
                path_expr.span(),
                Some("audio-asset-not-found"),
                format!("audio asset `{asset_id}` could not be loaded"),
            );
            return UiVal::Undefined;
        };

        match decode_audio_asset(&bytes, max_frames, truncate) {
            Ok(decoded) => {
                let idx = self.program.audio_assets.len();
                self.program.audio_assets.push(AudioAssetDef {
                    asset_id,
                    frames: decoded.frames,
                    channels: decoded.channels,
                    sample_rate: decoded.sample_rate,
                    samples: decoded.samples,
                    loc: self.loc(module, call.span),
                });
                UiVal::AudioAsset(idx)
            }
            Err(e) => {
                self.error(module, path_expr.span(), Some(e.code), e.message);
                UiVal::Undefined
            }
        }
    }

    fn handle_use_dsp(
        &mut self,
        module: usize,
        call: &'a CallExpression<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) -> UiVal<'a> {
        if self.in_dynamic_context {
            self.error(
                module,
                call.span,
                Some("dsp-in-dynamic-context"),
                "`useDsp` cannot be called inside runtime conditionals or loops",
            );
        }
        if self.has_use_dsp {
            self.error(
                module,
                call.span,
                Some("multiple-use-dsp"),
                "a plug-in may register at most one `useDsp` processor",
            );
            return UiVal::Undefined;
        }
        self.has_use_dsp = true;

        let Some(proc_expr) = call.arguments.first().and_then(|a| a.as_expression()) else {
            self.error(module, call.span, None, "`useDsp` requires a processor function");
            return UiVal::Undefined;
        };

        let params = if let Some(params_expr) = call.arguments.get(1).and_then(|a| a.as_expression())
        {
            match self.eval_dsp_params_arg(module, params_expr, env, false) {
                Some(p) => Some(p),
                None => return UiVal::Undefined,
            }
        } else {
            None
        };

        let ui_env = self.capture_ui_env(env);
        let Some(res) = eval_dsp_process_expr(
            self.modules,
            &self.program,
            module,
            proc_expr,
            ui_env,
            params,
            self.diags,
        ) else {
            return UiVal::Undefined;
        };

        let signal_obj: Vec<(String, UiVal<'a>)> = res
            .published_signals
            .iter()
            .map(|(k, _)| (k.clone(), UiVal::SignalRef(k.clone())))
            .collect();
        self.eval_dsp = Some(res);
        UiVal::Obj(signal_obj)
    }

    fn handle_use_midi(
        &mut self,
        module: usize,
        call: &'a CallExpression<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) -> UiVal<'a> {
        if self.in_dynamic_context {
            self.error(
                module,
                call.span,
                Some("midi-in-dynamic-context"),
                "`useMidi` cannot be called inside runtime conditionals or loops",
            );
        }
        if self.has_use_midi {
            self.error(
                module,
                call.span,
                Some("multiple-use-midi"),
                "a plug-in may register at most one `useMidi` processor",
            );
            return UiVal::Undefined;
        }
        self.has_use_midi = true;

        let Some(proc_expr) = call.arguments.first().and_then(|a| a.as_expression()) else {
            self.error(module, call.span, None, "`useMidi` requires a processor function");
            return UiVal::Undefined;
        };

        let params = if let Some(params_expr) = call.arguments.get(1).and_then(|a| a.as_expression())
        {
            match self.eval_dsp_params_arg(module, params_expr, env, true) {
                Some(p) => Some(p),
                None => return UiVal::Undefined,
            }
        } else {
            None
        };

        let ui_env = self.capture_ui_env(env);
        if let Some(midi_prog) = eval_midi_process_expr(
            self.modules,
            &self.program,
            module,
            proc_expr,
            ui_env,
            params,
            self.diags,
        ) {
            self.program.functional_midi = Some(midi_prog);
        }
        UiVal::Undefined
    }

    fn handle_use_signal(
        &mut self,
        module: usize,
        call: &'a CallExpression<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) -> UiVal<'a> {
        if !self.has_use_dsp || self.eval_dsp.is_none() {
            self.error(
                module,
                call.span,
                Some("use-signal-without-dsp"),
                "`useSignal` requires an active `useDsp` processor",
            );
            return UiVal::Undefined;
        }
        let Some(ref_expr) = call.arguments.first().and_then(|a| a.as_expression()) else {
            self.error(
                module,
                call.span,
                Some("invalid-signal-ref"),
                "`useSignal` requires a `SignalRef` argument",
            );
            return UiVal::Undefined;
        };
        let UiVal::SignalRef(key) = self.eval_expr(module, ref_expr, env) else {
            self.error(
                module,
                ref_expr.span(),
                Some("invalid-signal-ref"),
                "argument to `useSignal` is not a valid `SignalRef`",
            );
            return UiVal::Undefined;
        };

        let mut opt_name: Option<String> = None;
        let mut opt_min: Option<f64> = None;
        let mut opt_max: Option<f64> = None;
        if let Some(opts_expr) = call.arguments.get(1).and_then(|a| a.as_expression()) {
            let UiVal::Obj(fields) = self.eval_expr(module, opts_expr, env) else {
                self.error(
                    module,
                    opts_expr.span(),
                    Some("invalid-subscribe-option"),
                    "`useSignal` options must be an object literal",
                );
                return UiVal::Undefined;
            };
            for (k, v) in fields {
                match k.as_str() {
                    "name" => {
                        if let UiVal::Str(s) = v {
                            opt_name = Some(s);
                        }
                    }
                    "min" => {
                        if let UiVal::Num(n) = v {
                            opt_min = Some(n);
                        }
                    }
                    "max" => {
                        if let UiVal::Num(n) = v {
                            opt_max = Some(n);
                        }
                    }
                    _ => {}
                }
            }
        }

        // Reuse existing subscription if already subscribed.
        if let Some(existing) = self.signal_subscriptions.get(&key).cloned() {
            match existing {
                SignalSubEntry::Scalar {
                    name,
                    min,
                    max,
                } => {
                    if opt_name.as_ref().is_some_and(|n| n != &name)
                        || opt_min.is_some_and(|v| v != min)
                        || opt_max.is_some_and(|v| v != max)
                    {
                        self.error(
                            module,
                            call.span,
                            Some("invalid-subscribe-option"),
                            format!("conflicting `useSignal` options for `{key}`"),
                        );
                    }
                    return UiVal::SubscribedScalar;
                }
                SignalSubEntry::Buffer { display_idx, name } => {
                    if opt_name.as_ref().is_some_and(|n| n != &name) {
                        self.error(
                            module,
                            call.span,
                            Some("invalid-subscribe-option"),
                            format!("conflicting `useSignal` options for `{key}`"),
                        );
                    }
                    return UiVal::SubscribedBuffer(display_idx);
                }
            }
        }

        let published = self
            .eval_dsp
            .as_ref()
            .and_then(|d| {
                d.published_signals
                    .iter()
                    .find(|(k, _)| k == &key)
                    .map(|(_, ps)| ps.clone())
            });
        let Some(published) = published else {
            self.error(
                module,
                ref_expr.span(),
                Some("unknown-dsp-signal"),
                format!("signal `{key}` is not published by `useDsp`"),
            );
            return UiVal::Undefined;
        };

        let display_name = opt_name.unwrap_or_else(|| key.clone());
        let loc = self.loc(module, call.span);

        match published {
            PublishedSignal::Scalar { sig, .. } => {
                let min = opt_min.unwrap_or(0.0);
                let max = opt_max.unwrap_or(1.0);
                let meter_idx = self.program.meter_decls.len();
                let global_id = self.alloc_global(format!("__meter_{meter_idx}"), false);
                self.program.meter_decls.push(MeterDecl {
                    var_name: key.clone(),
                    name: display_name.clone(),
                    min,
                    max,
                    global_id,
                    loc,
                });
                if let Some(dsp) = &mut self.eval_dsp {
                    dsp.graph.taps.push(TapSink {
                        kind: TapKind::Meter {
                            meter_decl_idx: meter_idx,
                            global_id,
                            signal: sig,
                        },
                        loc,
                    });
                }
                self.signal_subscriptions.insert(
                    key,
                    SignalSubEntry::Scalar {
                        name: display_name,
                        min,
                        max,
                    },
                );
                UiVal::SubscribedScalar
            }
            PublishedSignal::Ring { sig, length, .. } => {
                let display_idx = self.program.display_buffer_decls.len();
                let buffer_id =
                    self.alloc_buffer(format!("__disp_{display_idx}"), length, module, call.span);
                self.program.display_buffer_decls.push(DisplayBufferDecl {
                    name: display_name.clone(),
                    buffer_id,
                    length,
                    loc,
                });
                if let Some(dsp) = &mut self.eval_dsp {
                    dsp.graph.taps.push(TapSink {
                        kind: TapKind::DisplayRing {
                            display_decl_idx: display_idx,
                            buffer_id,
                            length,
                            signal: sig,
                        },
                        loc,
                    });
                }
                self.signal_subscriptions.insert(
                    key,
                    SignalSubEntry::Buffer {
                        display_idx,
                        name: display_name,
                    },
                );
                UiVal::SubscribedBuffer(display_idx)
            }
            PublishedSignal::Indexed {
                length, index, sig, ..
            } => {
                let display_idx = self.program.display_buffer_decls.len();
                let buffer_id =
                    self.alloc_buffer(format!("__disp_{display_idx}"), length, module, call.span);
                self.program.display_buffer_decls.push(DisplayBufferDecl {
                    name: display_name.clone(),
                    buffer_id,
                    length,
                    loc,
                });
                if let Some(dsp) = &mut self.eval_dsp {
                    dsp.graph.taps.push(TapSink {
                        kind: TapKind::DisplayIndexed {
                            display_decl_idx: display_idx,
                            buffer_id,
                            length,
                            index,
                            signal: sig,
                        },
                        loc,
                    });
                }
                self.signal_subscriptions.insert(
                    key,
                    SignalSubEntry::Buffer {
                        display_idx,
                        name: display_name,
                    },
                );
                UiVal::SubscribedBuffer(display_idx)
            }
            PublishedSignal::FftMagnitude {
                signal,
                size,
                hop,
                window,
                smoothing,
                db,
                floor,
                ..
            } => {
                let length = (size / 2) as u64;
                let display_idx = self.program.display_buffer_decls.len();
                let buffer_id =
                    self.alloc_buffer(format!("__disp_{display_idx}"), length, module, call.span);
                self.program.display_buffer_decls.push(DisplayBufferDecl {
                    name: display_name.clone(),
                    buffer_id,
                    length,
                    loc,
                });
                if let Some(dsp) = &mut self.eval_dsp {
                    dsp.graph.taps.push(TapSink {
                        kind: TapKind::DisplayFftMagnitude {
                            display_decl_idx: display_idx,
                            buffer_id,
                            size,
                            hop,
                            window,
                            signal,
                            smoothing,
                            db,
                            floor,
                        },
                        loc,
                    });
                }
                self.signal_subscriptions.insert(
                    key,
                    SignalSubEntry::Buffer {
                        display_idx,
                        name: display_name,
                    },
                );
                UiVal::SubscribedBuffer(display_idx)
            }
        }
    }

    fn eval_dsp_params_arg(
        &mut self,
        module: usize,
        expr: &'a Expression<'a>,
        env: &HashMap<String, UiVal<'a>>,
        is_midi: bool,
    ) -> Option<Vec<(String, Span, DspParamBinding)>> {
        let stripped = strip_ts(expr);
        let mut out = Vec::new();
        let mut had_err = false;
        let obj_fields: Vec<(String, Span, UiVal<'a>)> = match stripped {
            Expression::ObjectExpression(obj) => {
                let mut pairs = Vec::new();
                for prop in &obj.properties {
                    if let ObjectPropertyKind::ObjectProperty(p) = prop
                        && let Some(k) = prop_key_name(&p.key)
                    {
                        let v = self.eval_expr(module, &p.value, env);
                        pairs.push((k, p.value.span(), v));
                    }
                }
                pairs
            }
            _ => match self.eval_expr(module, stripped, env) {
                UiVal::Obj(fields) => fields
                    .into_iter()
                    .map(|(k, v)| (k, stripped.span(), v))
                    .collect(),
                _ => {
                    self.error(
                        module,
                        stripped.span(),
                        None,
                        "params argument must be an object mapping parameter keys to `useParam` handles or constants",
                    );
                    return None;
                }
            },
        };

        for (k, sp, v) in obj_fields {
            match v {
                UiVal::Param(idx) | UiVal::ParamValue(idx) => {
                    out.push((k, sp, DspParamBinding::Slider(idx)));
                }
                UiVal::AudioAsset(aid) => {
                    out.push((k, sp, DspParamBinding::AudioAsset(aid)));
                }
                UiVal::Num(n) => {
                    out.push((k, sp, DspParamBinding::Const(n)));
                }
                UiVal::Bool(b) => {
                    out.push((k, sp, DspParamBinding::Const(if b { 1.0 } else { 0.0 })));
                }
                UiVal::PersistedState { key } => {
                    had_err = true;
                    let code = if is_midi {
                        "midi-ui-state"
                    } else {
                        "persisted-state-in-dsp-params"
                    };
                    self.error(
                        module,
                        sp,
                        Some(code),
                        format!(
                            "`usePersistedState` value `{key}` cannot be passed into `params`; use `useParam` for automatable DSP controls"
                        ),
                    );
                }
                UiVal::UiState { name, kind } => {
                    had_err = true;
                    let code = if is_midi {
                        "midi-ui-state"
                    } else {
                        "dsp-param-not-automatable"
                    };
                    self.error(
                        module,
                        sp,
                        Some(code),
                        format!(
                            "non-automatable `{kind}` value `{name}` cannot be passed into `params`; use `useParam`"
                        ),
                    );
                }
                UiVal::SubscribedScalar | UiVal::SubscribedBuffer(_) => {
                    had_err = true;
                    let code = if is_midi {
                        "midi-ui-state"
                    } else {
                        "dsp-param-not-automatable"
                    };
                    self.error(
                        module,
                        sp,
                        Some(code),
                        "`useSignal` values cannot be passed back into `params`",
                    );
                }
                _ => {
                    had_err = true;
                    let code = if is_midi {
                        "midi-ui-state"
                    } else {
                        "dsp-param-not-automatable"
                    };
                    self.error(
                        module,
                        sp,
                        Some(code),
                        format!("invalid parameter binding `{k}` passed to `params`"),
                    );
                }
            }
        }
        if had_err { None } else { Some(out) }
    }

    // -----------------------------------------------------------------------
    // Lightweight JSX traversal (Namespace, user components, dynamic checks)
    // -----------------------------------------------------------------------

    fn eval_jsx_attrs(
        &mut self,
        module: usize,
        attrs: &'a [JSXAttributeItem<'a>],
        env: &HashMap<String, UiVal<'a>>,
    ) -> Vec<(String, UiVal<'a>)> {
        let mut out = Vec::new();
        for attr in attrs {
            match attr {
                JSXAttributeItem::Attribute(a) => {
                    let JSXAttributeName::Identifier(id) = &a.name else {
                        continue;
                    };
                    let key = id.name.to_string();
                    let val = match &a.value {
                        None => UiVal::Bool(true),
                        Some(JSXAttributeValue::StringLiteral(s)) => {
                            UiVal::Str(s.value.to_string())
                        }
                        Some(JSXAttributeValue::ExpressionContainer(ec)) => ec
                            .expression
                            .as_expression()
                            .map(|e| self.eval_expr(module, e, env))
                            .unwrap_or(UiVal::Undefined),
                        Some(JSXAttributeValue::Element(el)) => {
                            self.eval_jsx_element(module, el, env);
                            UiVal::Jsx
                        }
                        Some(JSXAttributeValue::Fragment(frag)) => {
                            for ch in &frag.children {
                                self.eval_jsx_child(module, ch, env);
                            }
                            UiVal::Jsx
                        }
                    };
                    out.push((key, val));
                }
                JSXAttributeItem::SpreadAttribute(sp) => {
                    if let UiVal::Obj(fields) = self.eval_expr(module, &sp.argument, env) {
                        out.extend(fields);
                    }
                }
            }
        }
        out
    }

    fn eval_jsx_element(
        &mut self,
        module: usize,
        el: &'a JSXElement<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) {
        let Some(tag) = jsx_element_name(&el.opening_element.name) else {
            return;
        };

        // Evaluate attributes (also checks for `host.*` or retired symbols in JSX props).
        let attrs = self.eval_jsx_attrs(module, &el.opening_element.attributes, env);

        // `<Namespace id="...">...</Namespace>`
        if matches!(
            self.resolve_symbol(module, &tag),
            ResolvedSymbol::Intrinsic("Namespace")
        ) {
            let id_val = attrs.iter().find(|(k, _)| k == "id").map(|(_, v)| v.clone());
            let mut pushed = false;
            match id_val {
                Some(UiVal::Str(seg)) => {
                    if !is_valid_scope_segment(&seg) {
                        self.error(
                            module,
                            el.opening_element.span,
                            Some("invalid-scope-segment"),
                            format!("invalid `<Namespace id>` segment `{seg}`"),
                        );
                    } else {
                        self.namespace_stack.push(seg);
                        pushed = true;
                    }
                }
                _ => {
                    self.error(
                        module,
                        el.opening_element.span,
                        Some("dynamic-scope-id"),
                        "`<Namespace id>` requires a compile-time constant string",
                    );
                }
            }
            for ch in &el.children {
                self.eval_jsx_child(module, ch, env);
            }
            if pushed {
                self.namespace_stack.pop();
            }
            return;
        }

        // User-defined component `<Child ... />`
        if tag.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && let ResolvedSymbol::ModuleFn {
                module: c_mod,
                name: c_name,
                target,
            } = self.resolve_symbol(module, &tag)
        {
            self.eval_component_call(c_mod, &c_name, target, UiVal::Obj(attrs), false);
            for ch in &el.children {
                self.eval_jsx_child(module, ch, env);
            }
            return;
        }

        for ch in &el.children {
            self.eval_jsx_child(module, ch, env);
        }
    }

    fn eval_jsx_child(
        &mut self,
        module: usize,
        ch: &'a JSXChild<'a>,
        env: &HashMap<String, UiVal<'a>>,
    ) {
        match ch {
            JSXChild::Element(el) => self.eval_jsx_element(module, el, env),
            JSXChild::Fragment(frag) => {
                for c in &frag.children {
                    self.eval_jsx_child(module, c, env);
                }
            }
            JSXChild::ExpressionContainer(ec) => {
                if let Some(expr) = ec.expression.as_expression() {
                    let _ = self.eval_expr(module, expr, env);
                }
            }
            JSXChild::Spread(sp) => {
                let _ = self.eval_expr(module, &sp.expression, env);
            }
            JSXChild::Text(_) => {}
        }
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn capture_ui_env(&self, env: &HashMap<String, UiVal<'a>>) -> HashMap<String, CapturedUiVal<'a>> {
        env.iter()
            .map(|(k, v)| (k.clone(), ui_val_to_captured(v)))
            .collect()
    }

    fn alloc_global(&mut self, name: String, string: bool) -> usize {
        let id = self.program.globals.len();
        self.program.globals.push(Global { name, string });
        id
    }

    fn alloc_buffer(&mut self, name: String, length: u64, module: usize, span: Span) -> usize {
        let offset = self
            .memory
            .place(length, crate::builtins::MAX_MEMORY_LIMIT)
            .unwrap_or(self.memory.used());
        let id = self.program.buffers.len();
        self.program.buffers.push(Buffer {
            name,
            length,
            offset,
            loc: self.loc(module, span),
        });
        id
    }
}

fn ui_val_to_captured<'a>(v: &UiVal<'a>) -> CapturedUiVal<'a> {
    match v {
        UiVal::Param(idx) => CapturedUiVal::Param(*idx),
        UiVal::ParamValue(idx) => CapturedUiVal::ParamValue(*idx),
        UiVal::AudioAsset(aid) => CapturedUiVal::AudioAsset(*aid),
        UiVal::Num(n) => CapturedUiVal::Const(*n),
        UiVal::Bool(b) => CapturedUiVal::Const(if *b { 1.0 } else { 0.0 }),
        UiVal::Str(s) => CapturedUiVal::Str(s.clone()),
        UiVal::Undefined | UiVal::Null | UiVal::Jsx | UiVal::Scope(_) | UiVal::SignalRef(_) => {
            CapturedUiVal::Undefined
        }
        UiVal::Fn(bc) => CapturedUiVal::BoundDspFn(Rc::clone(bc)),
        UiVal::Obj(fields) => CapturedUiVal::Object(
            fields
                .iter()
                .map(|(k, fv)| (k.clone(), ui_val_to_captured(fv)))
                .collect(),
        ),
        UiVal::Arr(_) => CapturedUiVal::Undefined,
        UiVal::UiState { name, kind } => CapturedUiVal::ForbiddenUiState {
            name: name.clone(),
            reason: format!("`{kind}` is non-automatable UI state"),
        },
        UiVal::PersistedState { key } => CapturedUiVal::ForbiddenUiState {
            name: key.clone(),
            reason: "`usePersistedState` is UI state".to_string(),
        },
        UiVal::SubscribedScalar | UiVal::SubscribedBuffer(_) => CapturedUiVal::ForbiddenUiState {
            name: "useSignal".to_string(),
            reason: "`useSignal` values cannot be captured by DSP".to_string(),
        },
    }
}

fn find_local_decl<'a>(
    module: usize,
    m: &'a ParsedModule<'a>,
    name: &str,
) -> Option<ResolvedSymbol<'a>> {
    for stmt in &m.program.body {
        let decl = match stmt {
            Statement::FunctionDeclaration(f) => {
                if f.id.as_ref().is_some_and(|id| id.name.as_str() == name) {
                    return Some(ResolvedSymbol::ModuleFn {
                        module,
                        name: name.to_string(),
                        target: DspTarget::Func(module, f, f.span),
                    });
                }
                continue;
            }
            Statement::VariableDeclaration(vd) => Some(vd.as_ref()),
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::FunctionDeclaration(f) => {
                    if f.id.as_ref().is_some_and(|id| id.name.as_str() == name) {
                        return Some(ResolvedSymbol::ModuleFn {
                            module,
                            name: name.to_string(),
                            target: DspTarget::Func(module, f, f.span),
                        });
                    }
                    None
                }
                Declaration::VariableDeclaration(vd) => Some(vd.as_ref()),
                _ => None,
            },
            _ => None,
        };
        if let Some(vd) = decl {
            for d in &vd.declarations {
                if let BindingPattern::BindingIdentifier(id) = &d.id
                    && id.name.as_str() == name
                    && let Some(init) = &d.init
                {
                    let stripped = strip_ts(init);
                    match stripped {
                        Expression::ArrowFunctionExpression(af) => {
                            return Some(ResolvedSymbol::ModuleFn {
                                module,
                                name: name.to_string(),
                                target: DspTarget::Arrow(module, af, af.span),
                            });
                        }
                        Expression::FunctionExpression(fe) => {
                            return Some(ResolvedSymbol::ModuleFn {
                                module,
                                name: name.to_string(),
                                target: DspTarget::FuncExpr(module, fe, fe.span),
                            });
                        }
                        _ => {
                            return Some(ResolvedSymbol::ModuleConst {
                                module,
                                decl_span: d.span,
                                expr: stripped,
                            });
                        }
                    }
                }
            }
        }
    }
    None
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

fn ident_name<'a>(expr: &'a Expression<'a>) -> Option<&'a str> {
    match strip_ts(expr) {
        Expression::Identifier(id) => Some(id.name.as_str()),
        _ => None,
    }
}

fn jsx_element_name(name: &JSXElementName<'_>) -> Option<String> {
    match name {
        JSXElementName::Identifier(id) => Some(id.name.to_string()),
        JSXElementName::IdentifierReference(id) => Some(id.name.to_string()),
        JSXElementName::MemberExpression(me) => {
            let obj = jsx_member_obj(&me.object)?;
            Some(format!("{obj}.{}", me.property.name))
        }
        _ => None,
    }
}

fn jsx_member_obj(obj: &JSXMemberExpressionObject<'_>) -> Option<String> {
    match obj {
        JSXMemberExpressionObject::IdentifierReference(id) => Some(id.name.to_string()),
        JSXMemberExpressionObject::MemberExpression(me) => {
            Some(format!("{}.{}", jsx_member_obj(&me.object)?, me.property.name))
        }
        JSXMemberExpressionObject::ThisExpression(_) => None,
    }
}

fn prop_key_name(key: &PropertyKey<'_>) -> Option<String> {
    match key {
        PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
        PropertyKey::StringLiteral(s) => Some(s.value.to_string()),
        PropertyKey::NumericLiteral(n) => Some(format!("{}", n.value)),
        _ => None,
    }
}

fn is_custom_hook_name(name: &str) -> bool {
    name.starts_with("use")
        && name.len() > 3
        && name
            .as_bytes()
            .get(3)
            .is_some_and(|b| b.is_ascii_uppercase())
}

fn is_runtime_val(v: &UiVal<'_>) -> bool {
    matches!(
        v,
        UiVal::ParamValue(_)
            | UiVal::UiState { .. }
            | UiVal::PersistedState { .. }
            | UiVal::SubscribedScalar
            | UiVal::SubscribedBuffer(_)
            | UiVal::SignalRef(_)
    )
}

fn dynamic_expr_val<'a>() -> UiVal<'a> {
    UiVal::UiState {
        name: "<expr>".to_string(),
        kind: "expr",
    }
}

fn const_truthy(v: &UiVal<'_>) -> Option<bool> {
    match v {
        UiVal::Bool(b) => Some(*b),
        UiVal::Num(n) => Some(*n != 0.0 && !n.is_nan()),
        UiVal::Str(s) => Some(!s.is_empty()),
        UiVal::Undefined | UiVal::Null => Some(false),
        UiVal::Obj(_) | UiVal::Arr(_) | UiVal::Param(_) | UiVal::AudioAsset(_) | UiVal::Scope(_) => {
            Some(true)
        }
        _ => None,
    }
}

fn eval_binary_ui<'a>(op: BinaryOperator, l: &UiVal<'a>, r: &UiVal<'a>) -> UiVal<'a> {
    if is_runtime_val(l) || is_runtime_val(r) {
        return dynamic_expr_val();
    }
    match (l, r) {
        (UiVal::Num(a), UiVal::Num(b)) => match op {
            BinaryOperator::Addition => UiVal::Num(a + b),
            BinaryOperator::Subtraction => UiVal::Num(a - b),
            BinaryOperator::Multiplication => UiVal::Num(a * b),
            BinaryOperator::Division => UiVal::Num(if *b == 0.0 { 0.0 } else { a / b }),
            BinaryOperator::Remainder => UiVal::Num(if *b == 0.0 { 0.0 } else { a % b }),
            BinaryOperator::Exponential => UiVal::Num(a.powf(*b)),
            BinaryOperator::LessThan => UiVal::Bool(a < b),
            BinaryOperator::LessEqualThan => UiVal::Bool(a <= b),
            BinaryOperator::GreaterThan => UiVal::Bool(a > b),
            BinaryOperator::GreaterEqualThan => UiVal::Bool(a >= b),
            BinaryOperator::Equality | BinaryOperator::StrictEquality => UiVal::Bool(a == b),
            BinaryOperator::Inequality | BinaryOperator::StrictInequality => UiVal::Bool(a != b),
            _ => UiVal::Undefined,
        },
        (UiVal::Str(a), UiVal::Str(b)) => match op {
            BinaryOperator::Addition => UiVal::Str(format!("{a}{b}")),
            BinaryOperator::Equality | BinaryOperator::StrictEquality => UiVal::Bool(a == b),
            BinaryOperator::Inequality | BinaryOperator::StrictInequality => UiVal::Bool(a != b),
            _ => UiVal::Undefined,
        },
        (UiVal::Bool(a), UiVal::Bool(b)) => match op {
            BinaryOperator::Equality | BinaryOperator::StrictEquality => UiVal::Bool(a == b),
            BinaryOperator::Inequality | BinaryOperator::StrictInequality => UiVal::Bool(a != b),
            _ => UiVal::Undefined,
        },
        _ => UiVal::Undefined,
    }
}

fn eval_math_call<'a>(name: &str, args: &[UiVal<'a>]) -> UiVal<'a> {
    if args.iter().any(is_runtime_val) {
        return dynamic_expr_val();
    }
    let n0 = match args.first() {
        Some(UiVal::Num(n)) => *n,
        _ => return UiVal::Undefined,
    };
    let n1 = match args.get(1) {
        Some(UiVal::Num(n)) => Some(*n),
        _ => None,
    };
    let res = match name {
        "abs" => n0.abs(),
        "floor" => n0.floor(),
        "ceil" => n0.ceil(),
        "round" => n0.round(),
        "trunc" => n0.trunc(),
        "sqrt" => if n0 < 0.0 { 0.0 } else { n0.sqrt() },
        "sin" => n0.sin(),
        "cos" => n0.cos(),
        "tan" => n0.tan(),
        "exp" => n0.exp(),
        "log" => if n0 <= 0.0 { 0.0 } else { n0.ln() },
        "log10" => if n0 <= 0.0 { 0.0 } else { n0.log10() },
        "log2" => if n0 <= 0.0 { 0.0 } else { n0.log2() },
        "min" => n1.map_or(n0, |b| n0.min(b)),
        "max" => n1.map_or(n0, |b| n0.max(b)),
        "pow" => n1.map_or(n0, |b| n0.powf(b)),
        _ => return UiVal::Undefined,
    };
    UiVal::Num(res)
}

fn str_vec(arr: &[UiVal<'_>]) -> Vec<String> {
    arr.iter()
        .filter_map(|x| match x {
            UiVal::Str(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

fn parse_port_decl_list(
    arr: &[UiVal<'_>],
    default_kind: gedk_fx_spec::PortKind,
    default_polarity: gedk_fx_spec::SignalPolarity,
    default_normal: f64,
) -> (Vec<String>, Vec<gedk_fx_spec::PortMeta>) {
    let mut names = Vec::with_capacity(arr.len());
    let mut ports = Vec::with_capacity(arr.len());
    for item in arr {
        match item {
            UiVal::Str(s) => {
                names.push(s.clone());
                ports.push(gedk_fx_spec::PortMeta::new(
                    s.clone(),
                    default_kind,
                    default_polarity,
                    default_normal,
                ));
            }
            UiVal::Obj(fields) => {
                let mut name = String::new();
                let mut kind = default_kind;
                let mut kind_explicit = false;
                let mut polarity = default_polarity;
                let mut polarity_explicit = false;
                let mut normal_voltage = default_normal;
                for (k, fv) in fields {
                    match k.as_str() {
                        "name" => {
                            if let UiVal::Str(s) = fv {
                                name = s.clone();
                            }
                        }
                        "kind" => {
                            if let UiVal::Str(s) = fv
                                && let Some(pk) = gedk_fx_spec::PortKind::from_spec_str(s)
                            {
                                kind = pk;
                                kind_explicit = true;
                            }
                        }
                        "polarity" => {
                            if let UiVal::Str(s) = fv
                                && let Some(sp) = gedk_fx_spec::SignalPolarity::from_spec_str(s)
                            {
                                polarity = sp;
                                polarity_explicit = true;
                            }
                        }
                        "normalVoltage" | "normal_voltage" => {
                            if let UiVal::Num(n) = fv {
                                normal_voltage = *n;
                            }
                        }
                        _ => {}
                    }
                }
                if kind_explicit && !polarity_explicit {
                    polarity = kind.default_polarity();
                }
                if !name.is_empty() {
                    names.push(name.clone());
                    ports.push(gedk_fx_spec::PortMeta::new(name, kind, polarity, normal_voltage));
                }
            }
            _ => {}
        }
    }
    (names, ports)
}

fn parse_aux_bus(v: &UiVal<'_>) -> Option<AudioBusSpec> {
    let UiVal::Obj(fields) = v else { return None };
    let mut name = String::new();
    let mut raw_channels: Option<&[UiVal<'_>]> = None;
    let mut optional = true;
    let mut kind = gedk_fx_spec::PortKind::Audio;
    let mut kind_explicit = false;
    let mut polarity = gedk_fx_spec::SignalPolarity::Bipolar;
    let mut polarity_explicit = false;
    let mut normal_voltage = 0.0_f64;
    for (k, fv) in fields {
        match k.as_str() {
            "name" => {
                if let UiVal::Str(s) = fv {
                    name = s.clone();
                }
            }
            "channels" => {
                if let UiVal::Arr(arr) = fv {
                    raw_channels = Some(arr);
                }
            }
            "optional" => {
                if let UiVal::Bool(b) = fv {
                    optional = *b;
                }
            }
            "kind" => {
                if let UiVal::Str(s) = fv
                    && let Some(pk) = gedk_fx_spec::PortKind::from_spec_str(s)
                {
                    kind = pk;
                    kind_explicit = true;
                }
            }
            "polarity" => {
                if let UiVal::Str(s) = fv
                    && let Some(sp) = gedk_fx_spec::SignalPolarity::from_spec_str(s)
                {
                    polarity = sp;
                    polarity_explicit = true;
                }
            }
            "normalVoltage" | "normal_voltage" => {
                if let UiVal::Num(n) = fv {
                    normal_voltage = *n;
                }
            }
            _ => {}
        }
    }
    if kind_explicit && !polarity_explicit {
        polarity = kind.default_polarity();
    }
    let (channels, ports) = match raw_channels {
        Some(arr) => parse_port_decl_list(arr, kind, polarity, normal_voltage),
        None => (Vec::new(), Vec::new()),
    };
    if name.is_empty() && channels.is_empty() {
        return None;
    }
    Some(AudioBusSpec {
        name,
        channels,
        is_main: false,
        optional,
        kind,
        polarity,
        normal_voltage,
        ports,
    })
}
