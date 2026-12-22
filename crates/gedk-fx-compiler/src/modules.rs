//! Loads the entry module and everything it imports, and parses each one.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Declaration, ImportDeclarationSpecifier, ModuleExportName, Program, Statement,
};
use oxc_parser::Parser;
use oxc_span::SourceType;

use crate::files::{
    fxui_rename_message, has_source_extension, is_fxui_extension, is_legacy_import_extension,
};
use crate::source::{LineIndex, token_end};
use crate::{Diagnostic, ModuleSource, REPO_PREFIX, RelatedLocation, Severity};

/// One parsed module.
pub struct ParsedModule<'a> {
    pub id: String,
    pub source: &'a str,
    pub program: Program<'a>,
    pub lines: LineIndex,
    /// Resolved module index for each import specifier in this module.
    pub imports: HashMap<String, usize>,
}

impl ParsedModule<'_> {
    pub fn diagnostic(
        &self,
        offset: u32,
        severity: Severity,
        message: impl Into<String>,
    ) -> Diagnostic {
        let end = token_end(self.source, offset);
        self.diagnostic_span(offset, end, severity, None, message, Vec::new())
    }

    pub fn diagnostic_span(
        &self,
        start_offset: u32,
        end_offset: u32,
        severity: Severity,
        code: Option<&str>,
        message: impl Into<String>,
        related: Vec<RelatedLocation>,
    ) -> Diagnostic {
        let end = if end_offset > start_offset {
            end_offset.min(self.source.len() as u32)
        } else {
            token_end(self.source, start_offset)
        };
        let (line, column) = self.lines.line_col(self.source, start_offset);
        let (end_line, end_column) = self.lines.line_col(self.source, end);
        Diagnostic {
            file: self.id.clone(),
            line,
            column,
            end_line,
            end_column,
            start_offset,
            end_offset: end,
            severity,
            code: code.map(str::to_owned),
            message: message.into(),
            related,
        }
    }

    pub fn related(
        &self,
        start_offset: u32,
        end_offset: u32,
        message: impl Into<String>,
    ) -> RelatedLocation {
        let end = if end_offset > start_offset {
            end_offset.min(self.source.len() as u32)
        } else {
            token_end(self.source, start_offset)
        };
        let (line, column) = self.lines.line_col(self.source, start_offset);
        let (end_line, end_column) = self.lines.line_col(self.source, end);
        RelatedLocation {
            file: self.id.clone(),
            line,
            column,
            end_line,
            end_column,
            start_offset,
            end_offset: end,
            message: message.into(),
        }
    }
}

/// Recovers a best-effort AST for modules whose parse panicked by parsing the
/// longest valid line prefix before the first syntax error. Byte offsets match
/// the original source verbatim because the parsed text is a strict prefix.
pub fn recover_panicked_modules<'a>(
    allocator: &'a Allocator,
    modules: &mut [ParsedModule<'a>],
    diags: &[Diagnostic],
) {
    for module in modules.iter_mut() {
        if !module.program.body.is_empty() {
            continue;
        }
        let first_err = diags
            .iter()
            .filter(|d| {
                d.file == module.id
                    && matches!(
                        d.code.as_deref(),
                        Some("parse-error" | "angle-bracket-type-assertion")
                    )
            })
            .map(|d| d.start_offset as usize)
            .min();
        let Some(err_offset) = first_err else {
            continue;
        };
        let source = module.source;
        let clamped = err_offset.min(source.len());
        let source_type = SourceType::tsx();

        // Try line boundaries walking backward from the error line.
        let mut cursor = clamped;
        while cursor > 0 && !source.is_char_boundary(cursor) {
            cursor -= 1;
        }
        for _ in 0..64 {
            let cut = match source[..cursor].rfind('\n') {
                Some(nl) => nl + 1,
                None => break,
            };
            if cut == 0 {
                break;
            }
            let prefix = &source[..cut];
            let ret = Parser::new(allocator, prefix, source_type).parse();
            if !ret.panicked && !ret.program.body.is_empty() {
                module.program = ret.program;
                break;
            }
            cursor = cut.saturating_sub(1);
            while cursor > 0 && !source.is_char_boundary(cursor) {
                cursor -= 1;
            }
        }
    }
}

/// Parses the entry module and its imports. Modules come back in dependency
/// order: each module follows every module it imports. The entry is last.
pub fn load_all<'a>(
    allocator: &'a Allocator,
    entry: &str,
    source: &dyn ModuleSource,
    diags: &mut Vec<Diagnostic>,
) -> Vec<ParsedModule<'a>> {
    let mut loader = Loader {
        allocator,
        source,
        folder: source.repository_path(),
        modules: Vec::new(),
        index: HashMap::new(),
        state: HashMap::new(),
        std_needed_submods: HashSet::new(),
        std_load_all: false,
    };
    if !has_source_extension(entry) {
        let message = if is_fxui_extension(entry) {
            fxui_rename_message(entry)
        } else {
            format!("unsupported entry module `{entry}`: use `.gedk`")
        };
        diags.push(Diagnostic {
            file: entry.to_string(),
            line: 1,
            column: 1,
            end_line: 1,
            end_column: 1,
            start_offset: 0,
            end_offset: 0,
            severity: Severity::Error,
            code: Some("unsupported-entry-extension".to_string()),
            message,
            related: Vec::new(),
        });
        return loader.modules;
    }
    match source.load(entry) {
        Some(text) => {
            loader.visit(entry.to_string(), text, diags);
        }
        None => diags.push(Diagnostic {
            file: entry.to_string(),
            line: 1,
            column: 1,
            end_line: 1,
            end_column: 1,
            start_offset: 0,
            end_offset: 0,
            severity: Severity::Error,
            code: Some("entry-not-found".to_string()),
            message: format!("cannot read the entry module `{entry}`"),
            related: Vec::new(),
        }),
    }
    loader.modules
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Visiting,
    Done,
}

/// Pre-indexed export map for the embedded `@gedk/std/index.gedk` barrel module.
///
/// Built once per process so effects that write `import { createPlugin, useDsp, dbToGain } from "gedk/std"`
/// only parse the exact stdlib sub-modules whose exports they actually reference (often zero when
/// only compiler intrinsics are imported), instead of re-parsing all 16 embedded TypeScript files
/// on every compile.
struct StdlibBarrelIndex {
    /// Exported symbol name -> relative sub-module specifier inside `@gedk/std/index.gedk` (e.g. `"./math.gedk"`).
    symbol_to_submod: HashMap<String, &'static str>,
    /// Symbols exported directly from `@gedk/std/index.gedk`, intrinsics, or core/hooks types.
    direct_or_intrinsic: HashSet<String>,
    /// All relative `export *` specifiers declared in `@gedk/std/index.gedk`.
    all_submods: Vec<&'static str>,
}

fn collect_direct_exports(program: &Program<'_>, out: &mut Vec<String>) {
    for stmt in &program.body {
        match stmt {
            Statement::ExportDeclaration(e) => match &e.declaration {
                Declaration::FunctionDeclaration(f) => {
                    if let Some(id) = &f.id {
                        out.push(id.name.to_string());
                    }
                }
                Declaration::VariableDeclaration(v) => {
                    for d in &v.declarations {
                        if let oxc_ast::ast::BindingPattern::BindingIdentifier(id) = &d.id {
                            out.push(id.name.to_string());
                        }
                    }
                }
                Declaration::ClassDeclaration(c) => {
                    if let Some(id) = &c.id {
                        out.push(id.name.to_string());
                    }
                }
                Declaration::TSTypeAliasDeclaration(t) => {
                    out.push(t.id.name.to_string());
                }
                Declaration::TSInterfaceDeclaration(i) => {
                    out.push(i.id.name.to_string());
                }
                Declaration::TSEnumDeclaration(e) => {
                    out.push(e.id.name.to_string());
                }
                _ => {}
            },
            Statement::ExportNamedDeclaration(decl) => {
                for spec in &decl.specifiers {
                    out.push(spec.exported.name().to_string());
                }
            }
            Statement::ExportFromDeclaration(decl) => {
                for spec in &decl.specifiers {
                    out.push(spec.exported.name().to_string());
                }
            }
            _ => {}
        }
    }
}

fn stdlib_barrel_index() -> &'static StdlibBarrelIndex {
    static INDEX: OnceLock<StdlibBarrelIndex> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut symbol_to_submod = HashMap::new();
        let mut direct_or_intrinsic: HashSet<String> = HashSet::new();
        for &name in crate::packages::STD_INTRINSICS
            .iter()
            .chain(crate::packages::CORE_TYPE_EXPORTS.iter())
            .chain(crate::packages::HOOKS_TYPE_EXPORTS.iter())
        {
            direct_or_intrinsic.insert(name.to_string());
        }

        let mut all_submods = Vec::new();
        let Some(index_mod) = crate::packages::resolve_specifier(crate::packages::STD_SPECIFIER)
        else {
            return StdlibBarrelIndex {
                symbol_to_submod,
                direct_or_intrinsic,
                all_submods,
            };
        };

        let allocator = Allocator::default();
        let idx_ret = Parser::new(&allocator, index_mod.source, SourceType::tsx()).parse();
        let mut index_locals = Vec::new();
        collect_direct_exports(&idx_ret.program, &mut index_locals);
        for name in index_locals {
            direct_or_intrinsic.insert(name);
        }

        fn collect_module_exports_recursive(
            allocator: &Allocator,
            mod_id: &str,
            source: &str,
            visited: &mut HashSet<String>,
            out: &mut Vec<String>,
        ) {
            if !visited.insert(mod_id.to_string()) {
                return;
            }
            let ret = Parser::new(allocator, source, SourceType::tsx()).parse();
            collect_direct_exports(&ret.program, out);
            for stmt in &ret.program.body {
                if let Statement::ExportAllDeclaration(e) = stmt {
                    let spec = e.source.value.as_str();
                    let next = if crate::packages::is_builtin_package_specifier(spec) {
                        crate::packages::resolve_specifier(spec)
                    } else {
                        crate::packages::resolve_relative_in_package(mod_id, spec)
                    };
                    if let Some(sub) = next {
                        collect_module_exports_recursive(allocator, sub.id, sub.source, visited, out);
                    }
                }
            }
        }

        for stmt in &idx_ret.program.body {
            if let Statement::ExportAllDeclaration(e) = stmt {
                let spec_str = e.source.value.as_str();
                let Some(sub) =
                    crate::packages::resolve_relative_in_package(index_mod.id, spec_str)
                else {
                    continue;
                };
                let static_spec: &'static str = Box::leak(spec_str.to_string().into_boxed_str());
                all_submods.push(static_spec);
                let mut exports = Vec::new();
                let mut visited = HashSet::new();
                collect_module_exports_recursive(
                    &allocator,
                    sub.id,
                    sub.source,
                    &mut visited,
                    &mut exports,
                );
                for sym in exports {
                    symbol_to_submod.entry(sym).or_insert(static_spec);
                }
            }
        }

        StdlibBarrelIndex {
            symbol_to_submod,
            direct_or_intrinsic,
            all_submods,
        }
    })
}

const STD_INDEX_ID: &str = "@gedk/std/index.gedk";

struct Loader<'a, 's> {
    allocator: &'a Allocator,
    source: &'s dyn ModuleSource,
    /// The source folder's path from its repository folder, when there is one.
    folder: Option<Vec<String>>,
    /// Modules in the order they finish loading.
    modules: Vec<ParsedModule<'a>>,
    index: HashMap<String, usize>,
    state: HashMap<String, State>,
    /// Sub-modules of `@gedk/std/index.gedk` demanded by named imports so far.
    std_needed_submods: HashSet<&'static str>,
    /// Set when any module uses `import * as ... from "gedk/std"`, `export * from "gedk/std"`,
    /// or references an unknown symbol from `"gedk/std"` (preserves exact diagnostics).
    std_load_all: bool,
}

impl<'a> Loader<'a, '_> {
    fn record_std_barrel_import(&mut self, specifiers: Option<&[ImportDeclarationSpecifier<'_>]>) {
        if self.std_load_all {
            return;
        }
        let Some(specs) = specifiers else {
            return;
        };
        let barrel = stdlib_barrel_index();
        for spec in specs {
            match spec {
                ImportDeclarationSpecifier::ImportSpecifier(named) => {
                    let name = match &named.imported {
                        ModuleExportName::IdentifierName(id) => id.name.as_str(),
                        ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                        ModuleExportName::StringLiteral(s) => s.value.as_str(),
                    };
                    if !barrel.direct_or_intrinsic.contains(name) {
                        if let Some(&sub) = barrel.symbol_to_submod.get(name) {
                            self.std_needed_submods.insert(sub);
                        } else {
                            self.std_load_all = true;
                            return;
                        }
                    }
                }
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(_)
                | ImportDeclarationSpecifier::ImportDefaultSpecifier(_) => {
                    self.std_load_all = true;
                    return;
                }
            }
        }
    }

    fn ensure_std_barrel_submods(&mut self, diags: &mut Vec<Diagnostic>) {
        let Some(&std_idx) = self.index.get(STD_INDEX_ID) else {
            return;
        };
        let to_load: Vec<&'static str> = if self.std_load_all {
            stdlib_barrel_index()
                .all_submods
                .iter()
                .copied()
                .filter(|s| !self.modules[std_idx].imports.contains_key(*s))
                .collect()
        } else {
            self.std_needed_submods
                .iter()
                .copied()
                .filter(|s| !self.modules[std_idx].imports.contains_key(*s))
                .collect()
        };
        for spec in to_load {
            if let Some(pkg_mod) =
                crate::packages::resolve_relative_in_package(STD_INDEX_ID, spec)
            {
                let target = pkg_mod.id.to_string();
                if self.state.get(&target).is_none() {
                    self.visit(target.clone(), pkg_mod.source.to_string(), diags);
                }
                if let Some(&sub_idx) = self.index.get(&target) {
                    self.modules[std_idx].imports.insert(spec.to_string(), sub_idx);
                }
            }
        }
    }

    fn visit(&mut self, id: String, text: String, diags: &mut Vec<Diagnostic>) {
        self.state.insert(id.clone(), State::Visiting);
        let text: &'a str = self.allocator.alloc_str(&text);
        let source_type = SourceType::tsx();
        let mut ret = Parser::new(self.allocator, text, source_type).parse();
        let lines = LineIndex::new(text);
        if ret.panicked && ret.program.body.is_empty() {
            let mut cut_offset = ret
                .diagnostics
                .first()
                .and_then(|d| d.labels.first())
                .map(|l| l.offset() as usize)
                .unwrap_or(text.len())
                .min(text.len());
            while cut_offset > 0 && !text.is_char_boundary(cut_offset) {
                cut_offset -= 1;
            }
            let mut prefix_end = text[..cut_offset].rfind('\n').map_or(0, |i| i + 1);
            for _ in 0..4 {
                if prefix_end == 0 {
                    break;
                }
                let candidate =
                    Parser::new(self.allocator, &text[..prefix_end], source_type).parse();
                if !candidate.program.body.is_empty() {
                    ret.program = candidate.program;
                    break;
                }
                prefix_end = text[..prefix_end.saturating_sub(1)]
                    .rfind('\n')
                    .map_or(0, |i| i + 1);
            }
        }
        let mut module = ParsedModule {
            id: id.clone(),
            source: text,
            program: ret.program,
            lines,
            imports: HashMap::new(),
        };

        if !ret.diagnostics.is_empty() {
            let mut emitted_assertion = false;
            for d in ret.diagnostics.iter() {
                let (start, end) = d.labels.first().map_or((0, 0), |l| {
                    let s = l.offset();
                    let e = s.saturating_add(l.len());
                    (s, e)
                });
                let label_offsets: Vec<usize> =
                    d.labels.iter().map(|l| l.offset() as usize).collect();
                let oxc_msg = d.message.to_string();
                let allow_prev_lines = oxc_msg.contains("JSX")
                    || oxc_msg.contains("&rbrace;")
                    || oxc_msg.contains("&gt;");
                if let Some((a_start, a_end, msg)) = detect_angle_bracket_type_assertion(
                    text,
                    &label_offsets,
                    start as usize,
                    allow_prev_lines,
                ) {
                    if !emitted_assertion {
                        emitted_assertion = true;
                        diags.push(module.diagnostic_span(
                            a_start,
                            a_end,
                            Severity::Error,
                            Some("angle-bracket-type-assertion"),
                            msg,
                            Vec::new(),
                        ));
                    }
                    continue;
                }
                if emitted_assertion {
                    continue;
                }
                diags.push(module.diagnostic_span(
                    start,
                    end,
                    Severity::Error,
                    Some("parse-error"),
                    d.message.to_string(),
                    Vec::new(),
                ));
            }
        }

        let mut requests = Vec::new();
        for stmt in &module.program.body {
            match stmt {
                Statement::ImportDeclaration(decl) => {
                    if decl.source.value.as_str() == crate::packages::STD_SPECIFIER {
                        self.record_std_barrel_import(decl.specifiers.as_deref().map(|v| &**v));
                    }
                    requests.push((
                        decl.source.value.to_string(),
                        decl.source.span.start,
                        decl.source.span.end,
                        false,
                    ));
                }
                Statement::ExportAllDeclaration(decl) => {
                    if decl.source.value.as_str() == crate::packages::STD_SPECIFIER {
                        self.std_load_all = true;
                    }
                    requests.push((
                        decl.source.value.to_string(),
                        decl.source.span.start,
                        decl.source.span.end,
                        true,
                    ));
                }
                Statement::ExportFromDeclaration(decl) => {
                    if decl.source.value.as_str() == crate::packages::STD_SPECIFIER {
                        let barrel = stdlib_barrel_index();
                        for spec in &decl.specifiers {
                            let name = match &spec.local {
                                ModuleExportName::IdentifierName(id) => id.name.as_str(),
                                ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                                ModuleExportName::StringLiteral(s) => s.value.as_str(),
                            };
                            if !barrel.direct_or_intrinsic.contains(name) {
                                if let Some(&sub) = barrel.symbol_to_submod.get(name) {
                                    self.std_needed_submods.insert(sub);
                                } else {
                                    self.std_load_all = true;
                                }
                            }
                        }
                    }
                    requests.push((
                        decl.source.value.to_string(),
                        decl.source.span.start,
                        decl.source.span.end,
                        true,
                    ));
                }
                _ => continue,
            }
        }

        let is_std_barrel = id == STD_INDEX_ID;

        for (specifier, start, end, is_reexport) in requests {
            if is_std_barrel
                && is_reexport
                && !self.std_load_all
                && !self.std_needed_submods.contains(specifier.as_str())
            {
                continue;
            }
            // `studio-ui-react`, `studio-tokens`, and `gedk/jsfx` are virtual modules:
            // the compiler lowers their components and live design tokens directly.
            // They have no file in the source folder; `bind_imports` in the lowerer binds their names.
            if matches!(
                specifier.as_str(),
                "studio-ui-react" | "studio-tokens" | "gedk/jsfx"
            ) {
                continue;
            }
            // Embedded built-in packages (`"gedk/core"`, `"gedk/hooks"`, `"gedk/hooks/dsp"`,
            // `"gedk/controls"`, `"gedk/std"`, `"gedk/std/<subpath>"`) and intra-package relative
            // imports between embedded `@gedk/<pkg>/...` modules.
            let builtin_target = if crate::packages::is_builtin_package_specifier(&specifier) {
                match crate::packages::resolve_specifier(&specifier) {
                    Some(pkg_mod) => Some(pkg_mod),
                    None => {
                        diags.push(module.diagnostic_span(
                            start,
                            end,
                            Severity::Error,
                            Some("module-not-found"),
                            format!(
                                "cannot find built-in module `{specifier}`; valid specifiers are {}",
                                crate::packages::valid_specifiers_display()
                            ),
                            Vec::new(),
                        ));
                        continue;
                    }
                }
            } else if crate::packages::is_builtin_module_id(&id)
                && (specifier.starts_with("./") || specifier.starts_with("../"))
            {
                match crate::packages::resolve_relative_in_package(&id, &specifier) {
                    Some(pkg_mod) => Some(pkg_mod),
                    None => {
                        diags.push(module.diagnostic_span(
                            start,
                            end,
                            Severity::Error,
                            Some("module-not-found"),
                            format!(
                                "cannot find embedded built-in module `{specifier}` imported from `{id}`"
                            ),
                            Vec::new(),
                        ));
                        continue;
                    }
                }
            } else {
                None
            };
            if let Some(pkg_mod) = builtin_target {
                let target = pkg_mod.id.to_string();
                match self.state.get(&target) {
                    Some(State::Visiting) => {
                        let (code, msg) = if is_reexport {
                            ("circular-reexport", format!("circular re-export of `{target}`"))
                        } else {
                            ("circular-import", format!("circular import of `{target}`"))
                        };
                        diags.push(module.diagnostic_span(
                            start,
                            end,
                            Severity::Error,
                            Some(code),
                            msg,
                            Vec::new(),
                        ));
                        continue;
                    }
                    Some(State::Done) => {
                        if target == STD_INDEX_ID {
                            self.ensure_std_barrel_submods(diags);
                        }
                    }
                    None => {
                        self.visit(target.clone(), pkg_mod.source.to_string(), diags);
                    }
                }
                if let Some(&i) = self.index.get(&target) {
                    module.imports.insert(specifier, i);
                }
                continue;
            }
            let candidates = match resolve_candidates(&id, &specifier, self.folder.as_deref()) {
                Ok(candidates) => candidates,
                Err(e) => {
                    let (code, message) = match e {
                        ResolveError::Package => (
                            "package-import",
                            format!(
                                "npm package imports are not supported: `{specifier}`. Import a relative path such as `./{specifier}`"
                            ),
                        ),
                        ResolveError::OutsideRoot => (
                            "import-outside-root",
                            format!("`{specifier}` is outside the source folder"),
                        ),
                        ResolveError::OutsideRepo => (
                            "import-outside-repo",
                            format!("`{specifier}` is outside the repository folder"),
                        ),
                        ResolveError::FxuiExtension => {
                            let target = specifier
                                .strip_suffix(".fxui")
                                .map_or_else(|| format!("{specifier}.gedk"), |s| format!("{s}.gedk"));
                            (
                                "legacy-import-extension",
                                format!(
                                    "`.fxui` was removed; change `{specifier}` to `{target}` or omit the extension (or run `scripts/migrate-gedk-extensions`)"
                                ),
                            )
                        }
                        ResolveError::LegacyExtension => (
                            "legacy-import-extension",
                            format!(
                                "legacy import extension in `{specifier}`: use `.gedk`, or omit the extension"
                            ),
                        ),
                    };
                    diags.push(module.diagnostic_span(
                        start,
                        end,
                        Severity::Error,
                        Some(code),
                        message,
                        Vec::new(),
                    ));
                    continue;
                }
            };
            let [only] = candidates.as_slice() else {
                unreachable!()
            };
            let (target, loaded_text) = if self.state.contains_key(only) {
                (only.clone(), None)
            } else {
                match self.source.load(only) {
                    Some(t) => (only.clone(), Some(t)),
                    None => {
                        let fxui_only = (!has_source_extension(&specifier))
                            .then(|| only.strip_suffix(".gedk").map(|s| format!("{s}.fxui")))
                            .flatten()
                            .filter(|fxui_id| self.source.load(fxui_id).is_some());
                        let message = if let Some(fxui_id) = fxui_only {
                            format!(
                                "cannot find module `{specifier}`: found `{fxui_id}`, but `.fxui` was removed; rename `{fxui_id}` to `{only}` (or run `scripts/migrate-gedk-extensions`)"
                            )
                        } else {
                            format!("cannot find module `{specifier}` (looked for `{only}`)")
                        };
                        diags.push(module.diagnostic_span(
                            start,
                            end,
                            Severity::Error,
                            Some("module-not-found"),
                            message,
                            Vec::new(),
                        ));
                        continue;
                    }
                }
            };
            match self.state.get(&target) {
                Some(State::Visiting) => {
                    let (code, msg) = if is_reexport {
                        ("circular-reexport", format!("circular re-export of `{target}`"))
                    } else {
                        ("circular-import", format!("circular import of `{target}`"))
                    };
                    diags.push(module.diagnostic_span(
                        start,
                        end,
                        Severity::Error,
                        Some(code),
                        msg,
                        Vec::new(),
                    ));
                    continue;
                }
                Some(State::Done) => {}
                None => {
                    let text = loaded_text.expect("unvisited resolved module was loaded");
                    self.visit(target.clone(), text, diags);
                }
            }
            if let Some(&i) = self.index.get(&target) {
                module.imports.insert(specifier, i);
            }
        }

        self.state.insert(id.clone(), State::Done);
        self.index.insert(id, self.modules.len());
        self.modules.push(module);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// A bare specifier, such as an npm package name.
    Package,
    /// A relative or `@repo/` path that climbs above the source folder, with no repository folder to reach.
    OutsideRoot,
    /// A relative or `@repo/` path that climbs above the repository folder.
    OutsideRepo,
    /// The removed `.fxui` import extension.
    FxuiExtension,
    /// A legacy `.ts`, `.tsx`, `.js`, or `.jsx` import extension.
    LegacyExtension,
}

/// Resolves an import specifier against the importing module's id into candidate module ids.
/// Explicit `.gedk` paths and extensionless imports resolve to one `.gedk` candidate.
/// Explicit `.fxui`, `.ts`, `.tsx`, `.js`, and `.jsx` imports are rejected.
///
/// `folder` is the source folder's path from its repository folder, when the repository holds
/// a `gedk.map`. Then an import may leave the source folder or start with `@repo/`, without
/// leaving the repository folder. A module outside the source folder gets the id `@repo/` plus
/// its path from the repository folder, so the same module has one id from every source folder.
pub fn resolve_candidates(
    importer: &str,
    specifier: &str,
    folder: Option<&[String]>,
) -> Result<Vec<String>, ResolveError> {
    let (mut parts, rel_spec): (Vec<String>, &str) =
        if let Some(repo_rel) = specifier.strip_prefix(REPO_PREFIX) {
            if folder.is_none() {
                return Err(ResolveError::OutsideRoot);
            }
            (Vec::new(), repo_rel)
        } else if specifier.starts_with("./") || specifier.starts_with("../") {
            // Paths stay relative to the repository folder when there is one, else to the source folder.
            let base = match (folder, importer.strip_prefix(REPO_PREFIX)) {
                (Some(_), Some(from_repo)) => split_dir(from_repo),
                (Some(folder), None) => folder.iter().cloned().chain(split_dir(importer)).collect(),
                (None, _) => split_dir(importer),
            };
            (base, specifier)
        } else {
            return Err(ResolveError::Package);
        };
    for part in rel_spec.split('/') {
        match part {
            "." | "" => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(match folder {
                        Some(_) => ResolveError::OutsideRepo,
                        None => ResolveError::OutsideRoot,
                    });
                }
            }
            p => parts.push(p.to_string()),
        }
    }
    let id = match folder {
        Some(folder) if parts.len() > folder.len() && parts.starts_with(folder) => {
            parts[folder.len()..].join("/")
        }
        Some(_) => format!("{REPO_PREFIX}{}", parts.join("/")),
        None => parts.join("/"),
    };
    if is_fxui_extension(&id) {
        return Err(ResolveError::FxuiExtension);
    }
    if is_legacy_import_extension(&id) {
        return Err(ResolveError::LegacyExtension);
    }
    if has_source_extension(&id) {
        return Ok(vec![id]);
    }
    Ok(vec![format!("{id}.gedk")])
}

/// Resolves a relative audio asset path declared inside `importer` to a canonical
/// module-source asset id (relative to the source root, or `@repo/...` inside a repo).
pub fn resolve_asset_id(
    importer: &str,
    raw_path: &str,
    folder: Option<&[String]>,
) -> Result<String, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("audio asset path cannot be empty".to_string());
    }
    if trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || (trimmed.len() >= 2
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':')
    {
        return Err(format!(
            "audio asset path `{raw_path}` must be relative to the declaring `.gedk` module"
        ));
    }
    let normalized = trimmed.replace('\\', "/");
    let (mut parts, rel_spec): (Vec<String>, &str) =
        if let Some(repo_rel) = normalized.strip_prefix(REPO_PREFIX) {
            if folder.is_none() {
                return Err(format!(
                    "audio asset path `{raw_path}` uses `@repo/` outside a repository with `gedk.map`"
                ));
            }
            (Vec::new(), repo_rel)
        } else {
            let base = match (folder, importer.strip_prefix(REPO_PREFIX)) {
                (Some(_), Some(from_repo)) => split_dir(from_repo),
                (Some(folder), None) => folder.iter().cloned().chain(split_dir(importer)).collect(),
                (None, _) => split_dir(importer),
            };
            (base, normalized.as_str())
        };

    for part in rel_spec.split('/') {
        match part {
            "." | "" => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(match folder {
                        Some(_) => format!(
                            "audio asset path `{raw_path}` escapes the repository folder"
                        ),
                        None => format!("audio asset path `{raw_path}` escapes the source folder"),
                    });
                }
            }
            p => parts.push(p.to_string()),
        }
    }
    if parts.is_empty() {
        return Err(format!("audio asset path `{raw_path}` does not name a file"));
    }
    let id = match folder {
        Some(folder) if parts.len() > folder.len() && parts.starts_with(folder) => {
            parts[folder.len()..].join("/")
        }
        Some(_) => format!("{REPO_PREFIX}{}", parts.join("/")),
        None => parts.join("/"),
    };
    Ok(id)
}

/// Detects an angle-bracket type assertion such as `<number>x` or `<Foo>(a + b)` when Oxc fails
/// to parse a `.gedk` module as TSX, returning its exact byte range and `expr as T` guidance.
fn detect_angle_bracket_type_assertion(
    source: &str,
    label_offsets: &[usize],
    primary_start: usize,
    allow_prev_lines: bool,
) -> Option<(u32, u32, String)> {
    let bytes = source.as_bytes();
    // Candidate `<` positions: label starts first, then scanning backward from the error offset.
    let mut lt_candidates = Vec::new();
    for &off in label_offsets {
        if off < bytes.len() && bytes[off] == b'<' {
            lt_candidates.push(off);
        }
    }
    // Scan backward from the error offset for `<`. Only cross line boundaries when Oxc's error
    // itself is an unclosed-JSX / JSX-text diagnostic (such as `&rbrace;` on a closing brace),
    // so an unrelated syntax error later in the file cannot be hijacked by an earlier `<`.
    let clamped = primary_start.min(bytes.len());
    let mut scan = clamped;
    while scan > 0 {
        scan -= 1;
        if !allow_prev_lines && (bytes[scan] == b'\n' || bytes[scan] == b'\r') {
            break;
        }
        if bytes[scan] == b'<' && !lt_candidates.contains(&scan) {
            lt_candidates.push(scan);
            if lt_candidates.len() >= 16 {
                break;
            }
        }
    }

    for lt in lt_candidates {
        if is_inside_string_or_comment(source, lt) {
            continue;
        }
        if let Some(hit) = match_angle_bracket_assertion_at(source, lt) {
            return Some(hit);
        }
    }
    None
}

/// Returns true when byte offset `target` lies inside a string literal, template literal, or comment.
fn is_inside_string_or_comment(source: &str, target: usize) -> bool {
    let bytes = source.as_bytes();
    let limit = target.min(bytes.len());
    let mut i = 0usize;
    while i < limit {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    if i == limit {
                        return true;
                    }
                    i += 1;
                }
                if limit < i {
                    return true;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                if i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i = bytes.len();
                }
                if limit < i {
                    return true;
                }
            }
            quote @ (b'"' | b'\'' | b'`') => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    if quote != b'`' && (bytes[i] == b'\n' || bytes[i] == b'\r') {
                        break;
                    }
                    i += 1;
                }
                if limit < i {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    false
}

fn match_angle_bracket_assertion_at(source: &str, lt: usize) -> Option<(u32, u32, String)> {
    let bytes = source.as_bytes();
    if lt >= bytes.len() || bytes[lt] != b'<' {
        return None;
    }
    // Reject `</`, `<=`, `<<`, `<>`.
    if matches!(bytes.get(lt + 1), Some(b'/' | b'=' | b'<' | b'>') | None) {
        return None;
    }
    if !is_expression_start_before(source, lt) {
        return None;
    }

    // Find matching `>` on the same line, supporting nested generic types like `Array<number>`.
    let mut depth = 1usize;
    let mut i = lt + 1;
    let mut gt = None;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' | b'\r' => return None,
            b'<' => depth += 1,
            b'>' => {
                // Skip `=>` inside function type annotations.
                if i > lt + 1 && bytes[i - 1] == b'=' {
                    i += 1;
                    continue;
                }
                depth -= 1;
                if depth == 0 {
                    gt = Some(i);
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let gt = gt?;
    // Reject self-closing JSX `<Foo />`.
    if gt > lt + 1 && bytes[gt - 1] == b'/' {
        return None;
    }

    let ty = source[lt + 1..gt].trim();
    if ty.is_empty() || !is_likely_type_expression(ty, &source[gt + 1..]) {
        return None;
    }

    // Must be followed on the same line (ignoring spaces/tabs) by an operand expression.
    let mut expr_start = gt + 1;
    while expr_start < bytes.len() && matches!(bytes[expr_start], b' ' | b'\t') {
        expr_start += 1;
    }
    let expr_end = scan_asserted_operand(source, expr_start)?;
    let expr = source[expr_start..expr_end].trim();
    if expr.is_empty() {
        return None;
    }
    // Generic arrow functions (`<T>(x: T) => ...` or `<T>(x: T): R => ...`) are not
    // angle-bracket type assertions.
    if expr.starts_with('(') {
        let rest = source[expr_end..].trim_start();
        let rest_line = rest.split('\n').next().unwrap_or(rest);
        if rest_line.starts_with("=>") || (rest_line.starts_with(':') && rest_line.contains("=>")) {
            return None;
        }
    }

    Some((
        lt as u32,
        expr_end as u32,
        format!(
            "angle-bracket type assertions (`<{ty}>...`) are not valid in `.gedk` (TSX); write `{expr} as {ty}` instead"
        ),
    ))
}

fn is_expression_start_before(source: &str, pos: usize) -> bool {
    let prefix = source[..pos].trim_end();
    if prefix.is_empty() {
        return true;
    }
    if prefix.ends_with("=>") {
        return true;
    }
    let last = prefix.as_bytes()[prefix.len() - 1];
    if matches!(
        last,
        b'=' | b'(' | b'[' | b'{' | b',' | b';' | b':' | b'?' | b'!' | b'~' | b'+' | b'-' | b'*'
            | b'/' | b'%' | b'&' | b'|' | b'^'
    ) {
        return true;
    }
    // Check for keyword before `<`, e.g. `return <number>x`.
    let kw_start = prefix
        .char_indices()
        .rev()
        .find(|&(_, c)| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .map_or(0, |(i, c)| i + c.len_utf8());
    matches!(
        &prefix[kw_start..],
        "return" | "throw" | "yield" | "await" | "typeof" | "void" | "case" | "in" | "of"
    )
}

fn is_likely_type_expression(ty: &str, after_gt: &str) -> bool {
    // Reject JSX attribute syntax (`prop=val`), except `=>` for function types.
    for (idx, b) in ty.bytes().enumerate() {
        if b == b'=' && ty.as_bytes().get(idx + 1) != Some(&b'>') {
            return false;
        }
    }
    // Built-in TS primitive/special type keywords are never JSX components.
    if matches!(
        ty,
        "number"
            | "string"
            | "boolean"
            | "any"
            | "unknown"
            | "void"
            | "never"
            | "object"
            | "bigint"
            | "symbol"
            | "null"
            | "undefined"
            | "const"
    ) {
        return true;
    }
    // Reject generic JSX tags whose closing tag appears later (e.g. `<Widget<number>>...</Widget>`).
    if let Some((base, _)) = ty.split_once('<') {
        let base = base.trim();
        if !base.is_empty() && after_gt.contains(&format!("</{base}>")) {
            return false;
        }
    }
    // Complex type syntax (arrays, unions, intersections, generics, function types, tuples).
    if ty.contains("[]")
        || ty.contains('|')
        || ty.contains('&')
        || ty.contains("=>")
        || ty.contains('<')
        || ty.starts_with("readonly ")
        || ty.starts_with("keyof ")
    {
        return true;
    }
    // Single identifier type (e.g. `<MyType>x`): must be a valid identifier and
    // must not have a matching closing tag `</Name>` later.
    let mut chars = ty.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let is_ident = (first.is_ascii_alphabetic() || first == '_' || first == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if !is_ident {
        return false;
    }
    let closing_tag = format!("</{ty}>");
    if after_gt.contains(&closing_tag) {
        return false;
    }
    true
}

fn scan_asserted_operand(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    let mut i = start;
    // Allow leading unary operators such as `-x`, `+x`, `!x`, `~x`.
    while i < bytes.len() && matches!(bytes[i], b'-' | b'+' | b'!' | b'~') {
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
    }
    if i >= bytes.len() {
        return None;
    }
    match bytes[i] {
        b'(' | b'[' => {
            i = scan_balanced_group(bytes, i)?;
        }
        b'"' | b'\'' | b'`' => {
            i = scan_quoted(bytes, i)?;
        }
        b if b.is_ascii_digit()
            || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) =>
        {
            i = scan_numeric_literal(bytes, i)?;
        }
        b if b.is_ascii_alphabetic() || b == b'_' || b == b'$' => {
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
        }
        _ => return None,
    }
    // Consume postfix member access, calls, and indexing (e.g. `slider.value`, `fn(a)`, `arr[0]`).
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
                if !bytes
                    .get(i)
                    .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_' || *b == b'$')
                {
                    return None;
                }
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
                {
                    i += 1;
                }
            }
            b'(' | b'[' => {
                i = scan_balanced_group(bytes, i)?;
            }
            _ => break,
        }
    }
    Some(i)
}

fn scan_numeric_literal(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    // Hex, binary, or octal integer literals (`0x...`, `0b...`, `0o...`).
    if bytes.get(i) == Some(&b'0') {
        match bytes.get(i + 1) {
            Some(b'x' | b'X') => {
                i = scan_radix_digits(bytes, i + 2, |b| b.is_ascii_hexdigit())?;
                return reject_trailing_numeric_junk(bytes, i);
            }
            Some(b'b' | b'B') => {
                i = scan_radix_digits(bytes, i + 2, |b| matches!(b, b'0' | b'1'))?;
                return reject_trailing_numeric_junk(bytes, i);
            }
            Some(b'o' | b'O') => {
                i = scan_radix_digits(bytes, i + 2, |b| matches!(b, b'0'..=b'7'))?;
                return reject_trailing_numeric_junk(bytes, i);
            }
            _ => {}
        }
    }
    let has_int = if bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i = scan_radix_digits(bytes, i, |b| b.is_ascii_digit())?;
        true
    } else {
        false
    };
    let mut has_frac = false;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        if bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i = scan_radix_digits(bytes, i, |b| b.is_ascii_digit())?;
            has_frac = true;
        } else if !has_int {
            return None;
        }
    }
    if !has_int && !has_frac {
        return None;
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        i = scan_radix_digits(bytes, i, |b| b.is_ascii_digit())?;
    }
    reject_trailing_numeric_junk(bytes, i)
}

fn scan_radix_digits(bytes: &[u8], start: usize, is_digit: fn(u8) -> bool) -> Option<usize> {
    if !bytes.get(start).copied().is_some_and(is_digit) {
        return None;
    }
    let mut i = start;
    let mut prev_underscore = false;
    while i < bytes.len() {
        let b = bytes[i];
        if is_digit(b) {
            prev_underscore = false;
            i += 1;
        } else if b == b'_' && !prev_underscore {
            prev_underscore = true;
            i += 1;
        } else {
            break;
        }
    }
    if prev_underscore {
        return None;
    }
    Some(i)
}

fn reject_trailing_numeric_junk(bytes: &[u8], end: usize) -> Option<usize> {
    if bytes
        .get(end)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'$')
    {
        return None;
    }
    Some(end)
}

fn scan_balanced_group(bytes: &[u8], start: usize) -> Option<usize> {
    let open = bytes[start];
    let close = if open == b'(' { b')' } else { b']' };
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' | b'\r' => return None,
            b'"' | b'\'' | b'`' => {
                i = scan_quoted(bytes, i)?;
                continue;
            }
            b if b == open => depth += 1,
            b if b == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn scan_quoted(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return Some(i + 1);
        }
        if bytes[i] == b'\n' || bytes[i] == b'\r' {
            return None;
        }
        i += 1;
    }
    None
}

/// The folder parts of a module id: every segment but the file name.
fn split_dir(id: &str) -> Vec<String> {
    let mut parts: Vec<String> = id.split('/').map(str::to_string).collect();
    parts.pop();
    parts
}

/// Resolves an import specifier against the importing module's id (first candidate).
#[cfg(test)]
pub fn resolve(importer: &str, specifier: &str) -> Result<String, ResolveError> {
    resolve_candidates(importer, specifier, None).map(|mut c| c.remove(0))
}

/// Shared canonical module-export resolution across `lower` and `functional::eval`.
pub mod exports {
    use std::collections::{BTreeMap, HashMap, HashSet};

    use oxc_ast::ast::{
        BindingPattern, Declaration, ImportDeclarationSpecifier, ModuleExportName, Statement,
    };
    use oxc_span::Span;

    use super::ParsedModule;
    use crate::{Diagnostic, Severity};

    /// Canonical originating binding of an exported value.
    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub enum ExportTarget {
        /// A local AST declaration inside a loaded module.
        Local {
            /// Index into the loaded `modules` slice where the binding originates.
            module: usize,
            /// Local declaration name inside `module`.
            local_name: String,
        },
        /// A compiler-provided built-in intrinsic owned by a canonical package specifier.
        Intrinsic {
            /// Canonical defining package specifier (e.g. `"gedk/core"` or `"gedk/hooks"`).
            specifier: &'static str,
            /// Canonical exported intrinsic name (e.g. `"createPlugin"`, `"useParam"`, `"z1"`).
            name: &'static str,
        },
    }

    /// One resolved value export entry for a module.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ResolvedExport {
        pub target: ExportTarget,
        /// Source span of the export declaration/specifier in this module.
        pub export_span: Span,
        /// True for local exports and named `export { ... } from "..."` (which disambiguate `export *`).
        pub is_explicit: bool,
    }

    /// Canonical resolved value exports for every loaded module.
    #[derive(Debug, Clone, Default)]
    pub struct ModuleExports {
        /// `modules[m_idx][exported_name] -> ResolvedExport`.
        pub modules: Vec<HashMap<String, ResolvedExport>>,
        /// Names that are genuinely ambiguous via conflicting `export *` in `m_idx`.
        pub ambiguous: Vec<HashMap<String, Vec<ExportTarget>>>,
        /// Type-only exported names (`export type` / `export interface`) per module.
        pub type_exports: Vec<HashSet<String>>,
    }

    impl ModuleExports {
        pub fn resolve(&self, module: usize, name: &str) -> Option<&ResolvedExport> {
            self.modules.get(module)?.get(name)
        }

        pub fn is_ambiguous(&self, module: usize, name: &str) -> bool {
            self.ambiguous
                .get(module)
                .is_some_and(|m| m.contains_key(name))
        }

        pub fn is_type_export(&self, module: usize, name: &str) -> bool {
            self.type_exports
                .get(module)
                .is_some_and(|s| s.contains(name))
        }

        /// Deterministic sorted list of exported value names for `module`.
        pub fn names(&self, module: usize) -> Vec<String> {
            let Some(map) = self.modules.get(module) else {
                return Vec::new();
            };
            let mut out: Vec<String> = map.keys().cloned().collect();
            out.sort();
            out
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum VisitState {
        Unvisited,
        Visiting,
        Done,
    }

    #[derive(Clone)]
    enum ExplicitSource {
        LocalDecl { local_name: String, span: Span },
        LocalList { local_name: String, span: Span },
        ReexportFrom { src_mod: usize, imported_name: String, span: Span },
    }

    struct RawModule {
        local_decls: HashSet<String>,
        local_type_decls: HashSet<String>,
        local_imports: HashMap<String, (usize, String, Span)>,
        virtual_imports: HashSet<String>,
        /// Explicit value exports in declaration order (last wins on duplicate, preserving diagnostics elsewhere).
        explicit: Vec<(String, ExplicitSource)>,
        /// Explicit type-only exports (`export type`, `export interface`, `export type { ... }`).
        explicit_types: HashSet<String>,
        /// Star re-export sources `(src_mod, stmt_span)`.
        star_sources: Vec<(usize, Span)>,
    }

    fn export_name_str<'a>(name: &'a ModuleExportName<'a>) -> &'a str {
        match name {
            ModuleExportName::IdentifierName(n) => n.name.as_str(),
            ModuleExportName::IdentifierReference(r) => r.name.as_str(),
            ModuleExportName::StringLiteral(s) => s.value.as_str(),
        }
    }

    fn collect_binding_names(pat: &BindingPattern<'_>, out: &mut Vec<(String, Span)>) {
        match pat {
            BindingPattern::BindingIdentifier(id) => {
                out.push((id.name.as_str().to_string(), id.span));
            }
            BindingPattern::ObjectPattern(obj) => {
                for prop in &obj.properties {
                    collect_binding_names(&prop.value, out);
                }
                if let Some(rest) = &obj.rest {
                    collect_binding_names(&rest.argument, out);
                }
            }
            BindingPattern::ArrayPattern(arr) => {
                for elem in arr.elements.iter().flatten() {
                    collect_binding_names(elem, out);
                }
                if let Some(rest) = &arr.rest {
                    collect_binding_names(&rest.argument, out);
                }
            }
            BindingPattern::AssignmentPattern(assign) => {
                collect_binding_names(&assign.left, out);
            }
        }
    }

    /// Computes canonical value export surfaces for every module in `modules`.
    pub fn resolve_module_exports(
        modules: &[ParsedModule<'_>],
        diags: &mut Vec<Diagnostic>,
    ) -> ModuleExports {
        let mut raws: Vec<RawModule> = Vec::with_capacity(modules.len());

        for m in modules {
            let mut raw = RawModule {
                local_decls: HashSet::new(),
                local_type_decls: HashSet::new(),
                local_imports: HashMap::new(),
                virtual_imports: HashSet::new(),
                explicit: Vec::new(),
                explicit_types: HashSet::new(),
                star_sources: Vec::new(),
            };

            for stmt in &m.program.body {
                match stmt {
                    Statement::ImportDeclaration(imp) => {
                        if imp.import_kind.is_type() {
                            continue;
                        }
                        let Some(specs) = &imp.specifiers else {
                            continue;
                        };
                        if let Some(&src_mod) = m.imports.get(imp.source.value.as_str()) {
                            for s in specs {
                                if let ImportDeclarationSpecifier::ImportSpecifier(is) = s
                                    && !is.import_kind.is_type()
                                {
                                    raw.local_imports.insert(
                                        is.local.name.as_str().to_string(),
                                        (
                                            src_mod,
                                            export_name_str(&is.imported).to_string(),
                                            is.span,
                                        ),
                                    );
                                }
                            }
                        } else if matches!(
                            imp.source.value.as_str(),
                            "studio-ui-react" | "studio-tokens" | "gedk/jsfx"
                        ) {
                            for s in specs {
                                if let ImportDeclarationSpecifier::ImportSpecifier(is) = s
                                    && !is.import_kind.is_type()
                                {
                                    raw.virtual_imports.insert(is.local.name.as_str().to_string());
                                }
                            }
                        }
                    }
                    Statement::FunctionDeclaration(f) => {
                        if let Some(id) = &f.id {
                            raw.local_decls.insert(id.name.as_str().to_string());
                        }
                    }
                    Statement::ClassDeclaration(c) => {
                        if let Some(id) = &c.id {
                            raw.local_decls.insert(id.name.as_str().to_string());
                        }
                    }
                    Statement::VariableDeclaration(v) => {
                        let mut names = Vec::new();
                        for d in &v.declarations {
                            collect_binding_names(&d.id, &mut names);
                        }
                        for (n, _) in names {
                            raw.local_decls.insert(n);
                        }
                    }
                    Statement::TSTypeAliasDeclaration(t) => {
                        raw.local_type_decls.insert(t.id.name.as_str().to_string());
                    }
                    Statement::TSInterfaceDeclaration(i) => {
                        raw.local_type_decls.insert(i.id.name.as_str().to_string());
                    }
                    Statement::ExportDeclaration(e) => match &e.declaration {
                        Declaration::FunctionDeclaration(f) => {
                            if let Some(id) = &f.id {
                                let n = id.name.as_str().to_string();
                                raw.local_decls.insert(n.clone());
                                raw.explicit.push((
                                    n.clone(),
                                    ExplicitSource::LocalDecl {
                                        local_name: n,
                                        span: id.span,
                                    },
                                ));
                            }
                        }
                        Declaration::ClassDeclaration(c) => {
                            if let Some(id) = &c.id {
                                let n = id.name.as_str().to_string();
                                raw.local_decls.insert(n.clone());
                                raw.explicit.push((
                                    n.clone(),
                                    ExplicitSource::LocalDecl {
                                        local_name: n,
                                        span: id.span,
                                    },
                                ));
                            }
                        }
                        Declaration::VariableDeclaration(v) => {
                            let mut names = Vec::new();
                            for d in &v.declarations {
                                collect_binding_names(&d.id, &mut names);
                            }
                            for (n, span) in names {
                                raw.local_decls.insert(n.clone());
                                raw.explicit.push((
                                    n.clone(),
                                    ExplicitSource::LocalDecl {
                                        local_name: n,
                                        span,
                                    },
                                ));
                            }
                        }
                        Declaration::TSTypeAliasDeclaration(t) => {
                            let n = t.id.name.as_str().to_string();
                            raw.local_type_decls.insert(n.clone());
                            raw.explicit_types.insert(n);
                        }
                        Declaration::TSInterfaceDeclaration(i) => {
                            let n = i.id.name.as_str().to_string();
                            raw.local_type_decls.insert(n.clone());
                            raw.explicit_types.insert(n);
                        }
                        _ => {}
                    },
                    Statement::ExportNamedDeclaration(e) => {
                        if e.export_kind.is_type() {
                            for spec in &e.specifiers {
                                raw.explicit_types
                                    .insert(export_name_str(&spec.exported).to_string());
                            }
                            continue;
                        }
                        for spec in &e.specifiers {
                            let exported = export_name_str(&spec.exported).to_string();
                            if spec.export_kind.is_type() {
                                raw.explicit_types.insert(exported);
                                continue;
                            }
                            let local = export_name_str(&spec.local).to_string();
                            raw.explicit.push((
                                exported,
                                ExplicitSource::LocalList {
                                    local_name: local,
                                    span: spec.span,
                                },
                            ));
                        }
                    }
                    Statement::ExportFromDeclaration(e) => {
                        if e.export_kind.is_type() {
                            for spec in &e.specifiers {
                                raw.explicit_types
                                    .insert(export_name_str(&spec.exported).to_string());
                            }
                            continue;
                        }
                        let Some(&src_mod) = m.imports.get(e.source.value.as_str()) else {
                            continue;
                        };
                        for spec in &e.specifiers {
                            let exported = export_name_str(&spec.exported).to_string();
                            if spec.export_kind.is_type() {
                                raw.explicit_types.insert(exported);
                                continue;
                            }
                            let imported = export_name_str(&spec.local).to_string();
                            raw.explicit.push((
                                exported,
                                ExplicitSource::ReexportFrom {
                                    src_mod,
                                    imported_name: imported,
                                    span: spec.span,
                                },
                            ));
                        }
                    }
                    Statement::ExportAllDeclaration(e) => {
                        if e.export_kind.is_type() {
                            continue;
                        }
                        if e.exported.is_some() {
                            diags.push(m.diagnostic_span(
                                e.span.start,
                                e.span.end,
                                Severity::Error,
                                Some("unsupported-namespace-reexport"),
                                "namespace re-exports (`export * as ...`) are not supported; use named re-exports or `export * from ...`",
                                Vec::new(),
                            ));
                            continue;
                        }
                        if let Some(&src_mod) = m.imports.get(e.source.value.as_str()) {
                            raw.star_sources.push((src_mod, e.span));
                        }
                    }
                    _ => {}
                }
            }

            raws.push(raw);
        }

        struct Resolver<'m, 'a> {
            modules: &'m [ParsedModule<'a>],
            raws: &'m [RawModule],
            state: Vec<VisitState>,
            result: ModuleExports,
            diags: &'m mut Vec<Diagnostic>,
        }

        impl<'m, 'a> Resolver<'m, 'a> {
            fn resolve_module(&mut self, m_idx: usize) {
                match self.state[m_idx] {
                    VisitState::Done => return,
                    VisitState::Visiting => return,
                    VisitState::Unvisited => {}
                }
                self.state[m_idx] = VisitState::Visiting;

                // Seed explicit type exports (AST + package-registry built-in type exports).
                for ty_name in &self.raws[m_idx].explicit_types {
                    self.result.type_exports[m_idx].insert(ty_name.clone());
                }
                for &ty_name in crate::packages::type_exports_for_module_id(&self.modules[m_idx].id)
                {
                    self.result.type_exports[m_idx].insert(ty_name.to_string());
                }

                // 1. Resolve explicit exports (registry intrinsics, local declarations, local export lists, named re-exports).
                let mut explicit_names: HashSet<String> = HashSet::new();
                if let Some((pkg_spec, intrinsics)) =
                    crate::packages::intrinsics_for_module_id(&self.modules[m_idx].id)
                {
                    for &intr_name in intrinsics {
                        explicit_names.insert(intr_name.to_string());
                        self.result.modules[m_idx].insert(
                            intr_name.to_string(),
                            ResolvedExport {
                                target: ExportTarget::Intrinsic {
                                    specifier: pkg_spec,
                                    name: intr_name,
                                },
                                export_span: Span::default(),
                                is_explicit: true,
                            },
                        );
                    }
                }
                let explicit_items = self.raws[m_idx].explicit.clone();
                for (exported_name, src) in explicit_items {
                    match src {
                        ExplicitSource::LocalDecl { local_name, span } => {
                            explicit_names.insert(exported_name.clone());
                            self.result.modules[m_idx].insert(
                                exported_name,
                                ResolvedExport {
                                    target: ExportTarget::Local {
                                        module: m_idx,
                                        local_name,
                                    },
                                    export_span: span,
                                    is_explicit: true,
                                },
                            );
                        }
                        ExplicitSource::LocalList { local_name, span } => {
                            if self.raws[m_idx].local_decls.contains(&local_name)
                                || self.raws[m_idx].virtual_imports.contains(&local_name)
                            {
                                explicit_names.insert(exported_name.clone());
                                self.result.modules[m_idx].insert(
                                    exported_name,
                                    ResolvedExport {
                                        target: ExportTarget::Local {
                                            module: m_idx,
                                            local_name,
                                        },
                                        export_span: span,
                                        is_explicit: true,
                                    },
                                );
                            } else if let Some(&(src_mod, ref imp_name, _)) =
                                self.raws[m_idx].local_imports.get(&local_name)
                            {
                                let imp_name = imp_name.clone();
                                if let Some(target) = self.resolve_reexport_target(
                                    m_idx,
                                    src_mod,
                                    &imp_name,
                                    span,
                                    false,
                                ) {
                                    explicit_names.insert(exported_name.clone());
                                    self.result.modules[m_idx].insert(
                                        exported_name,
                                        ResolvedExport {
                                            target,
                                            export_span: span,
                                            is_explicit: true,
                                        },
                                    );
                                }
                            } else if self.raws[m_idx].local_type_decls.contains(&local_name) {
                                self.result.type_exports[m_idx].insert(exported_name);
                            }
                        }
                        ExplicitSource::ReexportFrom {
                            src_mod,
                            imported_name,
                            span,
                        } => {
                            if let Some(target) = self.resolve_reexport_target(
                                m_idx,
                                src_mod,
                                &imported_name,
                                span,
                                true,
                            ) {
                                explicit_names.insert(exported_name.clone());
                                self.result.modules[m_idx].insert(
                                    exported_name,
                                    ResolvedExport {
                                        target,
                                        export_span: span,
                                        is_explicit: true,
                                    },
                                );
                            } else if self.result.is_type_export(src_mod, &imported_name) {
                                self.result.type_exports[m_idx].insert(exported_name);
                            }
                        }
                    }
                }

                // 2. Resolve star re-exports (`export * from "..."`) with diamond deduplication
                //    and conflict detection.
                let star_sources = self.raws[m_idx].star_sources.clone();
                let mut star_candidates: BTreeMap<String, Vec<(ExportTarget, usize, Span)>> =
                    BTreeMap::new();
                let mut propagated_ambiguous: BTreeMap<String, (Vec<ExportTarget>, Span)> =
                    BTreeMap::new();

                for (src_mod, star_span) in star_sources {
                    if self.state[src_mod] == VisitState::Visiting {
                        let target_id = &self.modules[src_mod].id;
                        self.diags.push(self.modules[m_idx].diagnostic_span(
                            star_span.start,
                            star_span.end,
                            Severity::Error,
                            Some("circular-reexport"),
                            format!("circular re-export of `{target_id}`"),
                            Vec::new(),
                        ));
                        continue;
                    }
                    self.resolve_module(src_mod);

                    // Propagate type-only exports.
                    let src_types: Vec<String> =
                        self.result.type_exports[src_mod].iter().cloned().collect();
                    for ty_name in src_types {
                        self.result.type_exports[m_idx].insert(ty_name);
                    }

                    // Propagate unresolved ambiguities unless explicitly disambiguated in m_idx.
                    let src_ambig: Vec<(String, Vec<ExportTarget>)> = self.result.ambiguous
                        [src_mod]
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    for (name, targets) in src_ambig {
                        if !explicit_names.contains(&name) {
                            propagated_ambiguous
                                .entry(name)
                                .or_insert((targets, star_span));
                        }
                    }

                    // Gather value exports from `src_mod`.
                    let src_exports: Vec<(String, ExportTarget)> = self.result.modules[src_mod]
                        .iter()
                        .map(|(k, v)| (k.clone(), v.target.clone()))
                        .collect();
                    for (name, target) in src_exports {
                        if explicit_names.contains(&name) {
                            continue;
                        }
                        star_candidates
                            .entry(name)
                            .or_default()
                            .push((target, src_mod, star_span));
                    }
                }

                for (name, (targets, _)) in propagated_ambiguous {
                    self.result.ambiguous[m_idx].insert(name, targets);
                }

                for (name, candidates) in star_candidates {
                    if self.result.ambiguous[m_idx].contains_key(&name) {
                        continue;
                    }
                    // Deduplicate by originating `(module, local_name)` so diamond star paths agree.
                    let mut distinct_targets: Vec<ExportTarget> = Vec::new();
                    let mut conflict_span: Option<Span> = None;
                    let first_span = candidates[0].2;
                    for (target, _src_mod, span) in &candidates {
                        if !distinct_targets.contains(target) {
                            distinct_targets.push(target.clone());
                            if distinct_targets.len() == 2 {
                                conflict_span = Some(*span);
                            }
                        }
                    }
                    if distinct_targets.len() == 1 {
                        self.result.modules[m_idx].insert(
                            name,
                            ResolvedExport {
                                target: distinct_targets.into_iter().next().unwrap(),
                                export_span: first_span,
                                is_explicit: false,
                            },
                        );
                    } else {
                        let span = conflict_span.unwrap_or(first_span);
                        let origins = distinct_targets
                            .iter()
                            .map(|t| match t {
                                ExportTarget::Local { module, local_name } => {
                                    format!("`{}` (`{local_name}`)", self.modules[*module].id)
                                }
                                ExportTarget::Intrinsic { specifier, name } => {
                                    format!("`{specifier}` (`{name}`)")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(" and ");
                        self.diags.push(self.modules[m_idx].diagnostic_span(
                            span.start,
                            span.end,
                            Severity::Error,
                            Some("ambiguous-star-export"),
                            format!(
                                "ambiguous star re-export of `{name}` from {origins}; add an explicit `export {{ {name} }} from ...` to disambiguate"
                            ),
                            Vec::new(),
                        ));
                        self.result.ambiguous[m_idx].insert(name, distinct_targets);
                    }
                }

                self.state[m_idx] = VisitState::Done;
            }

            fn resolve_reexport_target(
                &mut self,
                importer_idx: usize,
                src_mod: usize,
                imported_name: &str,
                span: Span,
                report_missing: bool,
            ) -> Option<ExportTarget> {
                if self.state[src_mod] == VisitState::Visiting {
                    let target_id = &self.modules[src_mod].id;
                    self.diags.push(self.modules[importer_idx].diagnostic_span(
                        span.start,
                        span.end,
                        Severity::Error,
                        Some("circular-reexport"),
                        format!("circular re-export of `{imported_name}` via `{target_id}`"),
                        Vec::new(),
                    ));
                    return None;
                }
                self.resolve_module(src_mod);
                if let Some(resolved) = self.result.modules[src_mod].get(imported_name) {
                    return Some(resolved.target.clone());
                }
                if self.result.is_type_export(src_mod, imported_name) {
                    return None;
                }
                if self.result.is_ambiguous(src_mod, imported_name) {
                    if report_missing {
                        let target_id = &self.modules[src_mod].id;
                        self.diags.push(self.modules[importer_idx].diagnostic_span(
                            span.start,
                            span.end,
                            Severity::Error,
                            Some("ambiguous-star-export"),
                            format!(
                                "cannot re-export `{imported_name}` from `{target_id}` because its star re-exports are ambiguous"
                            ),
                            Vec::new(),
                        ));
                    }
                    return None;
                }
                if report_missing {
                    let target_id = &self.modules[src_mod].id;
                    self.diags.push(self.modules[importer_idx].diagnostic_span(
                        span.start,
                        span.end,
                        Severity::Error,
                        Some("missing-reexport"),
                        format!("module `{target_id}` has no export `{imported_name}`"),
                        Vec::new(),
                    ));
                }
                None
            }
        }

        let n = modules.len();
        let mut resolver = Resolver {
            modules,
            raws: &raws,
            state: vec![VisitState::Unvisited; n],
            result: ModuleExports {
                modules: vec![HashMap::new(); n],
                ambiguous: vec![HashMap::new(); n],
                type_exports: vec![HashSet::new(); n],
            },
            diags,
        };
        for m_idx in 0..n {
            resolver.resolve_module(m_idx);
        }
        resolver.result
    }
}

#[cfg(test)]
mod tests {
    use super::{ResolveError, resolve, resolve_candidates};

    #[test]
    fn resolves_relative_specifiers() {
        assert_eq!(resolve("fx/gain.gedk", "./dsp"), Ok("fx/dsp.gedk".to_string()));
        assert_eq!(
            resolve("fx/gain.gedk", "../lib/dsp.gedk"),
            Ok("lib/dsp.gedk".to_string())
        );
        assert_eq!(
            resolve("fx/gain.gedk", "../lib/ui.fxui"),
            Err(ResolveError::FxuiExtension)
        );
        assert_eq!(resolve("gain.gedk", "./a/b"), Ok("a/b.gedk".to_string()));
        assert_eq!(resolve("gain.gedk", "lodash"), Err(ResolveError::Package));
        assert_eq!(resolve("gain.gedk", "../up"), Err(ResolveError::OutsideRoot));
        assert_eq!(
            resolve("gain.gedk", "@repo/shared/x"),
            Err(ResolveError::OutsideRoot)
        );
        for legacy in ["./dsp.ts", "./ui.tsx", "./dsp.js", "./ui.jsx"] {
            assert_eq!(
                resolve("gain.gedk", legacy),
                Err(ResolveError::LegacyExtension),
                "{legacy}"
            );
        }
    }

    #[test]
    fn a_repository_folder_gives_outside_modules_a_repository_id() {
        let folder = ["a".to_string(), "b".to_string()];
        let from = |importer: &str, specifier: &str| {
            resolve_candidates(importer, specifier, Some(&folder)).map(|mut c| c.remove(0))
        };
        assert_eq!(from("fx.gedk", "./dsp"), Ok("dsp.gedk".to_string()));
        assert_eq!(
            from("fx.gedk", "../shared/x"),
            Ok("@repo/a/shared/x.gedk".to_string())
        );
        assert_eq!(
            from("fx.gedk", "../../top.gedk"),
            Ok("@repo/top.gedk".to_string())
        );
        assert_eq!(
            from("@repo/a/shared/x.gedk", "../b/fx"),
            Ok("fx.gedk".to_string())
        );
        assert_eq!(
            from("fx.gedk", "@repo/shared/panel"),
            Ok("@repo/shared/panel.gedk".to_string())
        );
        assert_eq!(
            resolve_candidates("fx.gedk", "@repo/shared/panel", Some(&folder)),
            Ok(vec!["@repo/shared/panel.gedk".to_string()])
        );
        assert_eq!(
            from("fx.gedk", "@repo/a/b/dsp"),
            Ok("dsp.gedk".to_string())
        );
        assert_eq!(
            from("fx.gedk", "@repo/shared/panel.fxui"),
            Err(ResolveError::FxuiExtension)
        );
        assert_eq!(
            from("fx.gedk", "@repo/shared/panel.tsx"),
            Err(ResolveError::LegacyExtension)
        );
        assert_eq!(
            from("fx.gedk", "@repo/../up"),
            Err(ResolveError::OutsideRepo)
        );
        assert_eq!(
            from("fx.gedk", "../../../up"),
            Err(ResolveError::OutsideRepo)
        );
    }

    #[test]
    fn resolves_stdlib_specifiers_and_rejects_unknown_subpath() {
        let mut mem = crate::MemoryModules::new();
        mem.insert(
            "fx.gedk",
            r#"
import { clamp, createPlugin, phasor, safeNum, useDsp } from "gedk/std";
import { identity } from "gedk/std/combinators";
function Fx() {
  useDsp((input: SignalBus<2>) => input.pipe(identity).map((x) => clamp(safeNum(x, 0) + phasor(440) * 0, -1, 1)));
}
export default createPlugin(Fx, { name: "Stdlib", inputs: ["L", "R"], outputs: ["L", "R"] });
"#,
        );
        let checked = crate::check_program("fx.gedk", &mem).expect("stdlib barrel + subpath");
        assert!(checked.emit_jsfx().is_ok());

        let mut bad = crate::MemoryModules::new();
        bad.insert(
            "fx.gedk",
            r#"
import { createPlugin, useDsp } from "gedk/std";
import { foo } from "gedk/std/nonexistent";
function Fx() {
  useDsp((input: SignalBus<1>) => input.map(foo));
}
export default createPlugin(Fx, { name: "Bad", inputs: ["L"], outputs: ["L"] });
"#,
        );
        let diags = crate::check_program("fx.gedk", &bad).unwrap_err();
        assert!(
            diags.iter().any(|d| d.code.as_deref() == Some("module-not-found")
                && d.message.contains("gedk/std/filters")),
            "expected module-not-found listing valid subpaths, got: {diags:?}"
        );
    }

    #[test]
    fn canonical_export_resolver_handles_aliases_diamonds_conflicts_and_cycles() {
        // 1. Aliased re-export + diamond star-export deduplication (same originating binding).
        let mut mem = crate::MemoryModules::new();
        mem.insert("leaf.gedk", "export function addOne(x: Signal): Signal { return x + 1; }\n");
        mem.insert("left.gedk", "export * from \"./leaf\";\nexport { addOne as inc } from \"./leaf\";\n");
        mem.insert("right.gedk", "export * from \"./leaf\";\n");
        mem.insert("barrel.gedk", "export * from \"./left\";\nexport * from \"./right\";\n");
        mem.insert(
            "fx.gedk",
            r#"
import { createPlugin, useDsp } from "gedk/std";
import { addOne, inc } from "./barrel";
function Fx() {
  useDsp((input: SignalBus<2>): SignalBus<2> => bus(addOne(input[0]), inc(input[1])));
}
export default createPlugin(Fx, { name: "Diamond", inputs: ["L", "R"], outputs: ["L", "R"] });
"#,
        );
        crate::check_program("fx.gedk", &mem).expect("diamond + aliased re-export should succeed");

        // 2. Genuine conflicting star-exports (different originating bindings) -> diagnosed.
        let mut conflict = crate::MemoryModules::new();
        conflict.insert("a.gedk", "export function dup(x: Signal): Signal { return x + 1; }\n");
        conflict.insert("b.gedk", "export function dup(x: Signal): Signal { return x + 2; }\n");
        conflict.insert("barrel.gedk", "export * from \"./a\";\nexport * from \"./b\";\n");
        conflict.insert(
            "fx.gedk",
            r#"
import { createPlugin, useDsp } from "gedk/std";
import { dup } from "./barrel";
function Fx() {
  useDsp((input: SignalBus<1>): SignalBus<1> => input.map(dup));
}
export default createPlugin(Fx, { name: "Conflict", inputs: ["L"], outputs: ["L"] });
"#,
        );
        let diags = crate::check_program("fx.gedk", &conflict).unwrap_err();
        assert!(
            diags
                .iter()
                .any(|d| d.code.as_deref() == Some("ambiguous-star-export")),
            "expected ambiguous-star-export, got: {diags:?}"
        );

        // 3. Explicit disambiguation resolves star-export conflict.
        conflict.insert(
            "barrel.gedk",
            "export * from \"./a\";\nexport * from \"./b\";\nexport { dup } from \"./a\";\n",
        );
        crate::check_program("fx.gedk", &conflict)
            .expect("explicit re-export should disambiguate conflict");

        // 4. Circular re-exports -> diagnosed.
        let mut cyc = crate::MemoryModules::new();
        cyc.insert("a.gedk", "export * from \"./b\";\n");
        cyc.insert("b.gedk", "export * from \"./a\";\n");
        cyc.insert(
            "fx.gedk",
            r#"
import { createPlugin, useDsp } from "gedk/std";
import { x } from "./a";
function Fx() {
  useDsp((input: SignalBus<1>): SignalBus<1> => input.map((s) => s + x));
}
export default createPlugin(Fx, { name: "Cyc", inputs: ["L"], outputs: ["L"] });
"#,
        );
        let cyc_diags = crate::check_program("fx.gedk", &cyc).unwrap_err();
        assert!(
            cyc_diags
                .iter()
                .any(|d| d.code.as_deref() == Some("circular-reexport")),
            "expected circular-reexport, got: {cyc_diags:?}"
        );
    }
}
