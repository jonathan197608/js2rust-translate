//! `js2rust init` — bootstrap a first-draft `js2rust.toml` from the corpus,
//! or reconcile an existing config against corpus drift.
//!
//! Design: `crates/docs/archive/PLAN_init_jsdoc.md`. Two sources, three modes of truth:
//!
//! - **corpus surface** (call-site scan, full coverage) decides *what rows
//!   exist* — declared-without-body names are hosts, module fns with bodies
//!   are lib candidates, called-but-undefined names are REVIEW(dsl);
//! - **JSDoc** (`host_decl` parsing, ~20% of rows in the wild) supplies the
//!   type facts — args/ret/async/params — for the rows it documents;
//! - **the existing toml** is the human's marshalling record: reconcile
//!   never rewrites an existing row, it only reports.
//!
//! REVIEW marker categories (calibrated on the five decision comments the
//! the corpus project's toml still carries):
//!
//! | marker | meaning |
//! |---|---|
//! | `REVIEW(no-jsdoc)` | no `@function` JSDoc — spell args/ret by hand |
//! | `REVIEW(ambiguous-type)` | `{Object}`/`{*}`/union — confirm the marshalling |
//! | `REVIEW(host-inject)` | sig draft's `host: &dyn Host` first param needs confirming |
//! | `REVIEW(dsl)` | called but undefined, no declaration — DSL constructor? |
//!
//! Modes: **bootstrap** (no config file) writes a full draft; **reconcile**
//! (config exists) only reports by default, and `--write` appends `# DRAFT:`
//! comment rows into the matching `[[host.helper_group]]` (idempotent: a
//! second run recognizes existing drafts, it does not duplicate them).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use oxc::allocator::Allocator;
use oxc::ast::ast::{
    AwaitExpression, CallExpression, Expression, Function, FunctionType, ImportDeclaration,
    ImportDeclarationSpecifier, VariableDeclarator,
};
use oxc::ast_visit::{Visit, walk};
use oxc::parser::Parser;
use oxc::span::SourceType;

use crate::host_decl::{self, HostRow};

// ============================================================================
// Surface collection
// ============================================================================

/// One distinct callee: which files call it, and whether any call is awaited.
#[derive(Debug, Default, Clone)]
pub struct CallInfo {
    pub files: BTreeSet<String>,
    pub awaited: bool,
}

impl CallInfo {
    fn record(&mut self, file: &str, awaited: bool) {
        self.files.insert(file.to_string());
        self.awaited |= awaited;
    }
}

/// Everything one file contributes to the surface.
#[derive(Debug, Default)]
struct FileScan {
    /// Top-level fn names with a body (function declarations + `const x = (…) =>`).
    defined: BTreeSet<String>,
    /// Identifier callees: name → awaited.
    calls: Vec<(String, bool)>,
    /// `Mod.f` static-member callees: path → awaited.
    member_calls: Vec<(String, bool)>,
    /// `import * as N from "M"` — namespace alias local names.
    ns_aliases: BTreeSet<String>,
    /// `@function` JSDoc rows this file documents (hosts *and* self-documented lib fns).
    jsdoc_rows: Vec<HostRow>,
    /// JSDoc-declared names with no body in this file (host declarations).
    decl_names: BTreeSet<String>,
    /// JSDoc-declared names that DO have a body here (self-documented lib fns).
    shadowed_names: BTreeSet<String>,
    parse_error: Option<String>,
}

struct CallScanner {
    awaited_depth: usize,
    scan: FileScan,
}

impl<'a> Visit<'a> for CallScanner {
    fn visit_await_expression(&mut self, it: &AwaitExpression<'a>) {
        self.awaited_depth += 1;
        self.visit_expression(&it.argument);
        self.awaited_depth -= 1;
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let awaited = self.awaited_depth > 0;
        match &it.callee {
            Expression::Identifier(id) => {
                self.scan.calls.push((id.name.to_string(), awaited));
            }
            Expression::StaticMemberExpression(m) => {
                if let Expression::Identifier(obj) = &m.object {
                    let path = format!("{}.{}", obj.name, m.property.name);
                    self.scan.member_calls.push((path, awaited));
                }
            }
            _ => {}
        }
        // Walk the arguments with the awaited flag cleared: `await f(g())`
        // must not mark `g` awaited. A nested `await` inside the argument
        // re-raises the flag through its own visit_await_expression.
        let saved = self.awaited_depth;
        if awaited {
            self.awaited_depth = 0;
        }
        walk::walk_call_expression(self, it);
        self.awaited_depth = saved;
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: oxc::semantic::ScopeFlags) {
        if it.r#type == FunctionType::FunctionDeclaration {
            if let Some(id) = &it.id {
                self.scan.defined.insert(id.name.to_string());
            }
        }
        walk::walk_function(self, it, flags);
    }

    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        if let Some(specs) = &it.specifiers {
            for spec in specs {
                if let ImportDeclarationSpecifier::ImportNamespaceSpecifier(ns) = spec {
                    self.scan.ns_aliases.insert(ns.local.name.to_string());
                }
            }
        }
        walk::walk_import_declaration(self, it);
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let Some(name) = it.id.get_identifier_name() {
            let is_fn = matches!(
                &it.init,
                Some(Expression::ArrowFunctionExpression(_))
                    | Some(Expression::FunctionExpression(_))
            );
            if is_fn {
                self.scan.defined.insert(name.to_string());
            }
        }
        walk::walk_variable_declarator(self, it);
    }
}

fn scan_file(file: &str, source: &str) -> FileScan {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(file).unwrap_or_default();
    let ret = Parser::new(&allocator, source, source_type).parse();
    if ret.fatal_error || !ret.diagnostics.is_empty() {
        return FileScan {
            parse_error: Some(
                ret.diagnostics
                    .first()
                    .map(|d| d.message.to_string())
                    .unwrap_or_else(|| "fatal parse error".to_string()),
            ),
            ..FileScan::default()
        };
    }
    let mut scanner = CallScanner {
        awaited_depth: 0,
        scan: FileScan::default(),
    };
    scanner.visit_program(&ret.program);
    // Split the file's JSDoc blocks into decl (no body) vs shadowed (has body).
    for row in host_decl::parse_blocks(source) {
        if host_decl::has_body(source, &row.0.name) {
            scanner.scan.shadowed_names.insert(row.0.name.clone());
        } else {
            scanner.scan.decl_names.insert(row.0.name.clone());
        }
        scanner.scan.jsdoc_rows.push(host_decl::row(&row.0, &row.1));
    }
    scanner.scan
}

fn walk_js_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "js") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// The whole corpus surface, merged across files.
#[derive(Debug, Default)]
pub struct CorpusSurface {
    /// JSDoc host declarations: (source file, row).
    pub decl_rows: Vec<(String, HostRow)>,
    /// Files that carry only JSDoc declarations (no function bodies) — the
    /// bootstrap rule for "this is a decl file".
    pub decl_only_files: BTreeSet<String>,
    /// Module fns with a body.
    pub lib_fns: Vec<LibFn>,
    /// Called but never defined anywhere (host/primitive candidates).
    pub free_calls: BTreeMap<String, CallInfo>,
    /// All names awaited at some call site.
    pub awaited: BTreeSet<String>,
    /// `Mod.f` member calls across the corpus.
    pub member_calls: BTreeMap<String, CallInfo>,
    /// `import * as N` aliases seen anywhere — the only member-call prefixes
    /// that become call_mappings drafts.
    pub ns_aliases: BTreeSet<String>,
    pub parse_errors: Vec<String>,
}

/// A defined module fn (lib candidate).
#[derive(Debug, Clone)]
pub struct LibFn {
    pub file: String,
    pub name: String,
    /// JSDoc row when the fn self-documents.
    pub jsdoc: Option<HostRow>,
    pub called_from_other_files: bool,
}

pub fn collect_surface(base: &Path, corpus_root: &str) -> CorpusSurface {
    let mut surface = CorpusSurface::default();
    let mut defined_owners: BTreeMap<String, String> = BTreeMap::new();
    let mut file_scans: Vec<(String, FileScan)> = Vec::new();

    for path in walk_js_files(&base.join(corpus_root)) {
        // Relative to the corpus ROOT (not the base) — toml `source =`/
        // `lib_files`/`decl_files` spell paths like `js/async.js`.
        let rel = path
            .strip_prefix(base.join(corpus_root))
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(source) = std::fs::read_to_string(&path) else {
            continue;
        };
        let scan = scan_file(&rel, &source);
        if let Some(err) = &scan.parse_error {
            surface.parse_errors.push(format!("{rel}: {err}"));
        }
        for name in &scan.defined {
            defined_owners
                .entry(name.clone())
                .or_insert_with(|| rel.clone());
        }
        file_scans.push((rel, scan));
    }

    let all_defined: BTreeSet<String> = defined_owners.keys().cloned().collect();

    // Merge call info across files; classify calls.
    let mut call_map: BTreeMap<String, CallInfo> = BTreeMap::new();
    let mut member_map: BTreeMap<String, CallInfo> = BTreeMap::new();
    for (file, scan) in &file_scans {
        for (name, awaited) in &scan.calls {
            call_map
                .entry(name.clone())
                .or_default()
                .record(file, *awaited);
        }
        for (path, awaited) in &scan.member_calls {
            member_map
                .entry(path.clone())
                .or_default()
                .record(file, *awaited);
        }
    }
    surface.awaited = call_map
        .iter()
        .filter(|(_, info)| info.awaited)
        .map(|(name, _)| name.clone())
        .collect();
    surface.member_calls = member_map;
    surface.ns_aliases = file_scans
        .iter()
        .flat_map(|(_, s)| s.ns_aliases.iter().cloned())
        .collect();
    surface.decl_only_files = file_scans
        .iter()
        .filter(|(_, s)| s.defined.is_empty() && !s.jsdoc_rows.is_empty())
        .map(|(f, _)| f.clone())
        .collect();

    // Decl rows + lib fns.
    for (file, scan) in &file_scans {
        for row in &scan.jsdoc_rows {
            if scan.decl_names.contains(&row.js_name) {
                surface.decl_rows.push((file.clone(), row.clone()));
            }
        }
        for name in &scan.defined {
            // Skip names a JSDoc decl also documents with a body here —
            // those are lib fns; `defined` may also hold nested fns, which
            // we keep: they are lib candidates too (the translator treats
            // nested fns as helpers).
            if scan.decl_names.contains(name) {
                continue;
            }
            let jsdoc = scan
                .jsdoc_rows
                .iter()
                .find(|r| &r.js_name == name && scan.shadowed_names.contains(name))
                .cloned();
            let external = call_map
                .get(name)
                .is_some_and(|info| info.files.iter().any(|f| f != file));
            surface.lib_fns.push(LibFn {
                file: file.clone(),
                name: name.clone(),
                jsdoc,
                called_from_other_files: external,
            });
        }
    }

    // Free calls: invoked but defined nowhere and not JSDoc-declared.
    let declared: BTreeSet<String> = surface
        .decl_rows
        .iter()
        .map(|(_, r)| r.js_name.clone())
        .collect();
    for (name, info) in call_map {
        if !all_defined.contains(&name) && !declared.contains(&name) {
            surface.free_calls.insert(name, info);
        }
    }
    surface
}

// ============================================================================
// Draft rendering (bootstrap)
// ============================================================================

/// Rust type for a sig draft, from a marshalling kind.
fn kind_to_rust(kind: &str) -> &'static str {
    match kind {
        "Str" => "&str",
        "Num" => "i64",
        "Bool" => "bool",
        "Json" => "&serde_json::Value",
        "VecStr" => "&[String]",
        "OptStr" => "Option<&str>",
        "OptNum" => "Option<i64>",
        "OptBool" => "Option<bool>",
        "OptJson" => "Option<&serde_json::Value>",
        _ => "&serde_json::Value",
    }
}

fn kind_to_rust_ret(kind: &str) -> &'static str {
    match kind {
        "Str" => "String",
        "Num" => "i64",
        "Bool" => "bool",
        "Json" | "OptJson" => "serde_json::Value",
        "VecStr" => "Vec<String>",
        _ => "serde_json::Value",
    }
}

/// A sig draft from a JSDoc row: `(host: &dyn Host, p: T, …) -> Result<R, String>`.
/// Always a suggestion — the host-inject decision is not derivable, so the
/// draft line is emitted as a comment.
fn sig_draft(row: &HostRow) -> String {
    let params: Vec<String> = row
        .params
        .iter()
        .zip(row.args.iter())
        .map(|(p, k)| format!("{}: {}", p, kind_to_rust(k)))
        .collect();
    let ret = kind_to_rust_ret(&row.ret);
    if row.is_async {
        format!(
            "(host: &dyn Host{}) -> Result<{ret}, String>",
            if params.is_empty() {
                String::new()
            } else {
                format!(", {}", params.join(", "))
            }
        )
    } else {
        format!(
            "(host: &dyn Host{}) -> {ret}",
            if params.is_empty() {
                String::new()
            } else {
                format!(", {}", params.join(", "))
            }
        )
    }
}

/// Render one JSDoc-derived row. Returns (toml_line, review_notes).
fn render_jsdoc_row(row: &HostRow) -> (String, Vec<String>) {
    let mut notes = Vec::new();
    if row.args.iter().any(|a| a == "Json") {
        notes.push(
            "REVIEW(ambiguous-type): JSDoc says {Object}/{*} — confirm JsonLit vs Json vs JsonProj"
                .to_string(),
        );
    }
    let mut fields = vec![format!("name = \"{}\"", row.js_name)];
    if !row.args.is_empty() {
        let args: Vec<String> = row.args.iter().map(|a| format!("\"{a}\"")).collect();
        fields.push(format!("args = [{}]", args.join(", ")));
    }
    fields.push(format!("ret = \"{}\"", row.ret));
    if row.is_async {
        fields.push("async = true".to_string());
    }
    if !row.params.is_empty() {
        let params: Vec<String> = row.params.iter().map(|p| format!("\"{p}\"")).collect();
        fields.push(format!("params = [{}]", params.join(", ")));
    }
    (format!("    {{ {} }},", fields.join(", ")), notes)
}

/// Render one fn with no JSDoc: a commented placeholder.
fn render_no_jsdoc_row(name: &str) -> String {
    format!(
        "    # REVIEW(no-jsdoc): no @function JSDoc for `{name}` — spell args/ret, then uncomment\n    # {{ name = \"{name}\", args = [], ret = \"Unit\" }},"
    )
}

/// Full bootstrap draft of a js2rust.toml. `translate_dirs` names the dirs
/// whose files the translator consumes directly (entries/helpers) — their fns
/// are never native-row candidates.
pub fn bootstrap_draft(surface: &CorpusSurface, translate_dirs: &[String]) -> String {
    let is_translate_file = |file: &str| {
        translate_dirs
            .iter()
            .any(|d| file.starts_with(&format!("{d}/")))
    };
    let mut out = String::new();
    out.push_str("# js2rust.toml — js2rust init draft.\n");
    out.push_str("# Field semantics: CONFIG_GUIDE.md (js2rust repo, crates/docs/). REVIEW markers: PLAN_init_jsdoc.md §5.2 (crates/docs/archive/).\n\n");

    // lib_files: files whose fns are called from other files, excluding the
    // translator's own dirs.
    let mut lib_files: BTreeSet<String> = BTreeSet::new();
    for f in &surface.lib_fns {
        if f.called_from_other_files && !is_translate_file(&f.file) {
            lib_files.insert(f.file.clone());
        }
    }
    out.push_str("[corpus]\n");
    if lib_files.is_empty() {
        out.push_str("# REVIEW: no cross-file lib fns detected — fill lib_files manually\n");
    } else {
        out.push_str("lib_files = [\n");
        for f in &lib_files {
            out.push_str(&format!("    \"{f}\",\n"));
        }
        out.push_str("]\n");
    }
    out.push('\n');

    // [host]: awaited + decl_files are both HostConfig fields — they must sit
    // under `[host]` or the loader silently drops them (serde defaults).
    if !surface.awaited.is_empty() || !surface.decl_only_files.is_empty() {
        out.push_str("[host]\n");
        if !surface.awaited.is_empty() {
            out.push_str("awaited = [\n");
            for name in &surface.awaited {
                out.push_str(&format!("    \"{name}\",\n"));
            }
            out.push_str("]\n");
        }
        if !surface.decl_only_files.is_empty() {
            let list: Vec<String> = surface
                .decl_only_files
                .iter()
                .map(|f| format!("\"{f}\""))
                .collect();
            out.push_str(&format!("decl_files = [{}]\n", list.join(", ")));
        }
        out.push('\n');
    }

    // native groups: decl files first, then lib files, then free calls.
    let mut group_blocks: Vec<(String, Vec<String>)> = Vec::new();
    for file in &surface.decl_only_files {
        let rows: Vec<String> = surface
            .decl_rows
            .iter()
            .filter(|(f, _)| f == file)
            .map(|(_, r)| render_jsdoc_row(r).0)
            .collect();
        if !rows.is_empty() {
            group_blocks.push((file.clone(), rows));
        }
    }
    // lib fns by file — only lib_files members are drafted.
    let mut lib_by_file: BTreeMap<String, Vec<&LibFn>> = BTreeMap::new();
    for f in &surface.lib_fns {
        if lib_files.contains(&f.file) {
            lib_by_file.entry(f.file.clone()).or_default().push(f);
        }
    }
    for (file, fns) in &lib_by_file {
        let mut lines = Vec::new();
        let mut doc_free: Vec<&LibFn> = Vec::new();
        for f in fns {
            match &f.jsdoc {
                Some(row) => {
                    let (line, notes) = render_jsdoc_row(row);
                    for n in notes {
                        lines.push(format!("    # {n}"));
                    }
                    lines.push(format!(
                        "    # REVIEW(host-inject): sig draft — # sig = \"{}\"",
                        sig_draft(row)
                    ));
                    lines.push(line);
                }
                None => doc_free.push(f),
            }
        }
        if !doc_free.is_empty() {
            lines.push("    # --- fns without JSDoc (P1 sig drafts unavailable) ---".to_string());
            for f in doc_free {
                lines.push(render_no_jsdoc_row(&f.name));
            }
        }
        group_blocks.push((file.clone(), lines));
    }
    // free calls → runtime group, REVIEW(dsl)
    if !surface.free_calls.is_empty() {
        let mut lines = Vec::new();
        for name in surface.free_calls.keys() {
            lines.push(format!(
                concat!(
                    "    # REVIEW(dsl): `{name}` is called but never defined or declared —\n",
                    "    # DSL constructor? primitive? spell its row, then uncomment\n",
                    "    # {{ name = \"{name}\", args = [], ret = \"Unit\" }},"
                ),
                name = name
            ));
        }
        group_blocks.push(("runtime".to_string(), lines));
    }

    for (source, lines) in &group_blocks {
        out.push_str(&format!(
            "[[host.helper_group]]\nsource = \"{source}\"\nfunctions = [\n"
        ));
        for l in lines {
            out.push_str(l);
            out.push('\n');
        }
        out.push_str("]\n\n");
    }

    // member calls → call_mappings drafts (commented: kind/target needs a
    // decision). Only namespace-alias prefixes (`import * as N`) — a bare
    // `obj.method()` is ordinary JS, not a module dispatch.
    let ns_member_calls: Vec<(&String, &CallInfo)> = surface
        .member_calls
        .iter()
        .filter(|(path, _)| {
            path.split('.')
                .next()
                .is_some_and(|p| surface.ns_aliases.contains(p))
        })
        .collect();
    if !ns_member_calls.is_empty() {
        out.push_str(
            "# Namespace member calls seen in the corpus. Each needs either a native row\n",
        );
        out.push_str(
            "# of the method's own name (kind/target inherit) or explicit kind/target here.\n",
        );
        for (path, _) in ns_member_calls {
            out.push_str(&format!("# [[host.call_mappings]]\n# name = \"{path}\"\n"));
        }
    }
    out
}

// ============================================================================
// Reconcile
// ============================================================================

/// Structured reconcile result.
#[derive(Debug, Default)]
pub struct ReconcileDiff {
    /// Surface rows missing from the toml: (name, source, note).
    pub additions: Vec<(String, String, String)>,
    /// Toml rows with no surface evidence: (name, source).
    pub stale: Vec<(String, String)>,
    /// JSDoc↔toml disagreements: (name, detail).
    pub drift: Vec<(String, String)>,
}

/// Which files count as native-row surface for reconcile. Rows outside these
/// roles (translator entries/helpers in `translate_dirs`) are the
/// translator's domain, never native-row candidates.
#[derive(Debug, Clone)]
pub struct SurfaceRoles<'a> {
    pub decl_files: &'a [String],
    pub lib_files: &'a [String],
    /// DSL route-constructor JS names — they live in `[route_constructors]`,
    /// never as native rows.
    pub ctor_names: &'a [String],
}

pub fn reconcile_diff(
    native_functions: &[crate::config::NativeFnEntry],
    surface: &CorpusSurface,
    roles: &SurfaceRoles<'_>,
) -> ReconcileDiff {
    let mut diff = ReconcileDiff::default();
    let toml_names: BTreeSet<&str> = native_functions
        .iter()
        .filter_map(|e| e.js_name.as_deref())
        .collect();

    // Additions.
    for (file, row) in &surface.decl_rows {
        if roles.decl_files.contains(file) && !toml_names.contains(row.js_name.as_str()) {
            diff.additions.push((
                row.js_name.clone(),
                file.clone(),
                format!(
                    "JSDoc decl: args={:?}, ret={}, async={}",
                    row.args, row.ret, row.is_async
                ),
            ));
        }
    }
    for f in &surface.lib_fns {
        if roles.lib_files.contains(&f.file)
            && !roles.ctor_names.contains(&f.name)
            && !toml_names.contains(f.name.as_str())
        {
            let note = match &f.jsdoc {
                Some(r) => format!(
                    "JSDoc: args={:?}, ret={}, async={}",
                    r.args, r.ret, r.is_async
                ),
                None => "REVIEW(no-jsdoc): no JSDoc".to_string(),
            };
            diff.additions.push((f.name.clone(), f.file.clone(), note));
        }
    }
    for name in surface.free_calls.keys() {
        if !toml_names.contains(name.as_str()) && !roles.ctor_names.contains(name) {
            diff.additions.push((
                name.clone(),
                "runtime".to_string(),
                "REVIEW(dsl): called, undefined".to_string(),
            ));
        }
    }

    // Stale: toml rows with no surface evidence.
    let surface_names: BTreeSet<String> = surface
        .decl_rows
        .iter()
        .filter(|(f, _)| roles.decl_files.contains(f))
        .map(|(_, r)| r.js_name.clone())
        .chain(
            surface
                .lib_fns
                .iter()
                .filter(|f| roles.lib_files.contains(&f.file))
                .map(|f| f.name.clone()),
        )
        .chain(surface.free_calls.keys().cloned())
        .collect();
    for e in native_functions {
        if let Some(js) = &e.js_name {
            // jsrt builtins and scheduling primitives are never called from
            // JS (the translator emits them) — no surface evidence is
            // expected, so they can never be stale.
            let jsrt = e.layer.as_deref() == Some("jsrt");
            let primitive = e.layer.is_none() && e.sig.is_none();
            if !jsrt && !primitive && !surface_names.contains(js) {
                diff.stale.push((js.clone(), e.source.clone()));
            }
        }
    }

    // Drift: JSDoc vs toml row, for names present in both.
    for f in &surface.lib_fns {
        let Some(row) = &f.jsdoc else { continue };
        let Some(entry) = native_functions
            .iter()
            .find(|e| e.js_name.as_deref() == Some(f.name.as_str()))
        else {
            continue;
        };
        if !row.args.is_empty() && !entry.args.is_empty() && row.args.len() != entry.args.len() {
            diff.drift.push((
                f.name.clone(),
                format!(
                    "JSDoc has {} @param(s), toml row has {} args ({:?})",
                    row.args.len(),
                    entry.args.len(),
                    entry.args
                ),
            ));
        }
        if row.is_async != entry.r#async {
            diff.drift.push((
                f.name.clone(),
                format!(
                    "JSDoc async={}, toml row async={}",
                    row.is_async, entry.r#async
                ),
            ));
        }
    }
    diff
}

fn format_diff(diff: &ReconcileDiff) -> String {
    let mut out = String::new();
    if diff.additions.is_empty() && diff.stale.is_empty() && diff.drift.is_empty() {
        out.push_str("no differences — toml matches the corpus surface\n");
        return out;
    }
    if !diff.additions.is_empty() {
        out.push_str(&format!("+ additions ({}):\n", diff.additions.len()));
        for (name, source, note) in &diff.additions {
            out.push_str(&format!("    {name} ({source}) — {note}\n"));
        }
    }
    if !diff.stale.is_empty() {
        out.push_str(&format!("- stale ({}):\n", diff.stale.len()));
        for (name, source) in &diff.stale {
            out.push_str(&format!(
                "    {name} ({source}) — no definition/declaration/call site in the corpus\n"
            ));
        }
    }
    if !diff.drift.is_empty() {
        out.push_str(&format!("~ drift ({}):\n", diff.drift.len()));
        for (name, detail) in &diff.drift {
            out.push_str(&format!("    {name}: {detail}\n"));
        }
    }
    out
}

/// Reconcile `--write`: append `# DRAFT:` rows into the matching native group.
/// Idempotent — a group that already carries `# DRAFT:` lines is left alone
/// (its previous draft is still awaiting human confirmation), and a source
/// whose draft text is already present anywhere in the file is not repeated.
fn insert_draft_rows(toml_text: &str, drafts: &[(String, Vec<String>)]) -> String {
    let lines: Vec<&str> = lines_of(toml_text);
    let mut out: Vec<String> = Vec::new();
    let mut inserted: BTreeSet<String> = BTreeSet::new();

    // Group boundaries: header line, its `source = "…"`, then the `functions = [`
    // array up to its closing `]`.
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim_start() == "[[host.helper_group]]" {
            // find source
            let mut j = i + 1;
            let mut source = String::new();
            while j < lines.len() && !lines[j].trim_start().starts_with('[') {
                if let Some(rest) = lines[j].trim().strip_prefix("source =") {
                    source = rest.trim().trim_matches('"').to_string();
                }
                if lines[j].trim_start().starts_with("functions") {
                    break;
                }
                j += 1;
            }
            // copy header + fields + `functions = [`
            while i <= j && i < lines.len() {
                out.push(lines[i].to_string());
                i += 1;
            }
            // array body until closing `]`
            let mut has_draft = false;
            while i < lines.len() && lines[i].trim_start() != "]" {
                if lines[i].trim_start().starts_with("# DRAFT:") {
                    has_draft = true;
                }
                out.push(lines[i].to_string());
                i += 1;
            }
            // insert drafts for this source before the closing bracket
            if let Some((_, rows)) = drafts.iter().find(|(s, _)| *s == source) {
                if !rows.is_empty() && !has_draft {
                    out.push("    # DRAFT: js2rust init — review, then uncomment".to_string());
                    for r in rows {
                        out.push(format!("    # DRAFT: {r}"));
                        inserted.insert(source.clone());
                    }
                }
            }
            if i < lines.len() {
                out.push(lines[i].to_string()); // the `]`
                i += 1;
            }
        } else {
            out.push(line.to_string());
            i += 1;
        }
    }
    // New sources: append whole groups at EOF, unless already inserted above
    // or the exact draft text is already present (previous run).
    let joined = out.join("\n");
    for (source, rows) in drafts {
        if rows.is_empty() || inserted.contains(source) {
            continue;
        }
        let marker = format!("# DRAFT: {{ name = \"{}\"", first_name(rows));
        if joined.contains(&marker) {
            continue;
        }
        out.push(String::new());
        out.push("[[host.helper_group]]".to_string());
        out.push(format!("source = \"{source}\""));
        out.push("functions = [".to_string());
        out.push("    # DRAFT: js2rust init — review, then uncomment".to_string());
        for r in rows {
            out.push(format!("    # DRAFT: {r}"));
        }
        out.push("]".to_string());
    }
    let mut text = out.join("\n");
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// The `name = "…"` of a draft row list's first entry, for idempotency checks.
fn first_name(rows: &[String]) -> String {
    rows.first()
        .and_then(|r| {
            let idx = r.find("name = \"")?;
            let rest = &r[idx + "name = \"".len()..];
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        })
        .unwrap_or_default()
}

fn lines_of(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// Draft rows (uncommented form) for reconcile additions, grouped by source.
fn draft_rows_for(diff: &ReconcileDiff, surface: &CorpusSurface) -> Vec<(String, Vec<String>)> {
    let mut by_source: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, source, note) in &diff.additions {
        let row = {
            let mut found: Option<&HostRow> = surface
                .decl_rows
                .iter()
                .map(|(_, r)| r)
                .find(|r| &r.js_name == name);
            if found.is_none() {
                found = surface
                    .lib_fns
                    .iter()
                    .filter_map(|f| f.jsdoc.as_ref())
                    .find(|r| &r.js_name == name);
            }
            match found {
                Some(r) => render_jsdoc_row(r).0.trim().to_string(),
                None => format!("{{ name = \"{name}\", args = [], ret = \"Unit\" }},"),
            }
        };
        by_source
            .entry(source.clone())
            .or_default()
            .push(format!("{row}  # {note}"));
    }
    by_source.into_iter().collect()
}

// ============================================================================
// Entry point
// ============================================================================

/// Run init. Returns the human-readable report (also printed by the CLI).
pub fn run(config: &Path, write: bool, force: bool) -> Result<String, String> {
    // `--force` means "re-bootstrap": blow away an existing config and write
    // a fresh draft (the CLI's documented semantics). Without it an existing
    // toml always reconciles — a machine must never overwrite human rows.
    if config.exists() && !force {
        reconcile(config, write)
    } else {
        bootstrap(config, write, force)
    }
}

fn corpus_root_of(cfg: &crate::config::TranslateConfig) -> String {
    if cfg.corpus.root.is_empty() {
        "data".to_string()
    } else {
        cfg.corpus.root.clone()
    }
}

/// Corpus preparation before `collect_surface` enumerates it. The legacy N50
/// zip restore only runs when `[corpus] restore_archive = true`; the default
/// is the fail-closed presence check (missing/emptied corpus = hard error).
fn restore_corpus_if_needed(
    base: &Path,
    corpus_root: &str,
    restore_archive: bool,
) -> Result<(), String> {
    match crate::corpus_archive::prepare_corpus(
        &base.join(corpus_root),
        corpus_root,
        restore_archive,
    ) {
        Ok(Some(restored)) => {
            eprintln!(
                "corpus restore: {} files from {}",
                restored.files,
                restored.zip.display()
            );
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(e) => Err(format!("corpus prepare: {e}")),
    }
}

fn bootstrap(config: &Path, write: bool, force: bool) -> Result<String, String> {
    let base = config.parent().unwrap_or_else(|| Path::new("."));
    // Bootstrap explores a NOT-yet-configured project — the corpus may well
    // not exist yet (that is the point of the draft). The fail-closed
    // presence check is a reconcile-time contract; here an absent corpus
    // just yields an empty surface. Only the legacy zip restore (if opted
    // in via the environment's own config, unreachable in bootstrap where
    // none exists) would extract anything - so bootstrap never restores.
    let surface = collect_surface(base, "data");
    let mut report = String::from("=== js2rust init — bootstrap (no existing config) ===\n");
    report.push_str(&format!(
        "surface: {} decl rows / {} lib fns / {} free calls / {} member calls\n",
        surface.decl_rows.len(),
        surface.lib_fns.len(),
        surface.free_calls.len(),
        surface.member_calls.len()
    ));
    for err in &surface.parse_errors {
        report.push_str(&format!("  parse error: {err}\n"));
    }
    let draft = bootstrap_draft(&surface, &["func".to_string(), "routes".to_string()]);
    if write {
        if config.exists() && !force {
            return Err(format!(
                "{} already exists — use --force to overwrite",
                config.display()
            ));
        }
        std::fs::write(config, &draft).map_err(|e| format!("write {}: {e}", config.display()))?;
        report.push_str(&format!("\ndraft written to {}\n", config.display()));
    } else {
        report.push_str("\n---- draft (not written; pass --write) ----\n");
        report.push_str(&draft);
    }
    Ok(report)
}

fn reconcile(config: &Path, write: bool) -> Result<String, String> {
    let cfg = crate::config::TranslateConfig::load(config)?;
    let base = config.parent().unwrap_or_else(|| Path::new("."));
    restore_corpus_if_needed(base, &corpus_root_of(&cfg), cfg.corpus.restore_archive)?;
    let surface = collect_surface(base, &corpus_root_of(&cfg));
    let ctor_names: Vec<String> = cfg
        .route_constructors
        .constructors
        .iter()
        .map(|c| c.js_name.clone())
        .collect();
    let roles = SurfaceRoles {
        decl_files: &cfg.host.decl_files,
        lib_files: &cfg.corpus.lib_files,
        ctor_names: &ctor_names,
    };
    let diff = reconcile_diff(&cfg.host.native_functions, &surface, &roles);
    let mut report = String::from("=== js2rust init — reconcile ===\n");
    report.push_str(&format!(
        "surface: {} decl rows / {} lib fns / {} free calls / {} member calls\n",
        surface.decl_rows.len(),
        surface.lib_fns.len(),
        surface.free_calls.len(),
        surface.member_calls.len()
    ));
    for err in &surface.parse_errors {
        report.push_str(&format!("  parse error: {err}\n"));
    }
    report.push_str(&format_diff(&diff));

    if write {
        if diff.additions.is_empty() {
            report.push_str("\nnothing to write\n");
        } else {
            let drafts = draft_rows_for(&diff, &surface);
            let text = std::fs::read_to_string(config)
                .map_err(|e| format!("read {}: {e}", config.display()))?;
            let updated = insert_draft_rows(&text, &drafts);
            std::fs::write(config, &updated)
                .map_err(|e| format!("write {}: {e}", config.display()))?;
            report.push_str(&format!(
                "\n{} DRAFT row(s) appended to {}\n",
                diff.additions.len(),
                config.display()
            ));
        }
    }
    Ok(report)
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_decl::HostRow;

    fn row_of(name: &str, args: &[&str], ret: &str, is_async: bool) -> HostRow {
        HostRow {
            js_name: name.to_string(),
            rust_name: name.to_string(),
            args: args.iter().map(|s| s.to_string()).collect(),
            ret: ret.to_string(),
            is_async,
            doc: Vec::new(),
            params: args.iter().map(|s| s.to_string()).collect(),
            states_return: ret != "Unit",
        }
    }

    #[test]
    fn scanner_collects_calls_awaited_members_defined() {
        let src = r#"
            async function main(req) {
                await save('a', 'b');
                const r = toStr(v);
                await UtilPub.orderFail(e);
                const h = { y: g() };
            }
            function save(a, b) { return true; }
            const helper = (x) => x;
        "#;
        let scan = scan_file("t.js", src);
        assert!(scan.defined.contains("main"));
        assert!(scan.defined.contains("save"));
        assert!(
            scan.defined.contains("helper"),
            "const arrow fn counts as defined"
        );

        let save_awaited = scan.calls.iter().find(|(n, _)| n == "save").unwrap().1;
        assert!(save_awaited, "await save(...) flags awaited");
        let tostr_awaited = scan.calls.iter().find(|(n, _)| n == "toStr").unwrap().1;
        assert!(!tostr_awaited);
        let g_awaited = scan.calls.iter().find(|(n, _)| n == "g").unwrap().1;
        assert!(
            !g_awaited,
            "call inside an awaited call's args is NOT awaited"
        );

        assert!(
            scan.member_calls
                .iter()
                .any(|(p, a)| p == "UtilPub.orderFail" && *a)
        );
    }

    #[test]
    fn scanner_splits_decl_and_shadowed_jsdoc() {
        let src = "/** @function gql\n * @param {string} q\n * @returns {Promise<string>}\n */\n\
                   /**\n * @function toUpper\n * @param {string} s\n * @returns {string}\n */\n\
                   function toUpper(s) { return s; }\n";
        let scan = scan_file("js/x.js", src);
        assert_eq!(scan.decl_names, BTreeSet::from(["gql".to_string()]));
        assert_eq!(scan.shadowed_names, BTreeSet::from(["toUpper".to_string()]));
        assert_eq!(scan.jsdoc_rows.len(), 2);
    }

    #[test]
    fn bootstrap_draft_renders_groups_and_reviews() {
        let mut surface = CorpusSurface::default();
        surface.decl_only_files.insert("js/rust.js".to_string());
        surface.decl_rows.push((
            "js/rust.js".to_string(),
            row_of("gql", &["Str"], "Str", true),
        ));
        surface.ns_aliases.insert("UtilPub".to_string());
        surface.lib_fns.push(LibFn {
            file: "js/util.js".to_string(),
            name: "orderFail".to_string(),
            jsdoc: Some(row_of("orderFail", &["Json"], "Unit", false)),
            called_from_other_files: true,
        });
        surface.lib_fns.push(LibFn {
            file: "js/util.js".to_string(),
            name: "undocumented".to_string(),
            jsdoc: None,
            called_from_other_files: true,
        });
        surface
            .free_calls
            .entry("newRoute".to_string())
            .or_default()
            .record("routes/10.js", false);
        surface.awaited.insert("gql".to_string());
        surface
            .member_calls
            .entry("UtilPub.orderFail".to_string())
            .or_default()
            .record("routes/84.js", false);

        let draft = bootstrap_draft(&surface, &["func".to_string(), "routes".to_string()]);
        assert!(draft.contains("source = \"js/rust.js\""));
        assert!(draft.contains("source = \"js/util.js\""));
        assert!(draft.contains("source = \"runtime\""));
        assert!(draft.contains(
            "{ name = \"gql\", args = [\"Str\"], ret = \"Str\", async = true, params = [\"Str\"] }"
        ));
        assert!(
            draft.contains("REVIEW(no-jsdoc)"),
            "undocumented fn gets a marker"
        );
        assert!(draft.contains("REVIEW(dsl)"), "free call gets a marker");
        assert!(
            draft.contains("REVIEW(ambiguous-type)"),
            "Json arg gets a marker"
        );
        assert!(
            draft.contains("REVIEW(host-inject)"),
            "sig draft carries a marker"
        );
        assert!(
            draft.contains("# name = \"UtilPub.orderFail\""),
            "member call becomes a commented cm draft"
        );
        assert!(draft.contains("decl_files = [\"js/rust.js\"]"));
        assert!(draft.contains("lib_files = [\n    \"js/util.js\","));
    }

    #[test]
    fn reconcile_diff_reports_additions_stale_drift() {
        let mut surface = CorpusSurface::default();
        surface.decl_rows.push((
            "js/rust.js".to_string(),
            row_of("newHost", &["Str"], "Str", true),
        ));
        // NOTE: "gone" exists only in the toml below — no surface evidence.

        let native: Vec<crate::config::NativeFnEntry> = vec![
            crate::config::NativeFnEntry {
                js_name: Some("gone".to_string()),
                rust_name: "gone".to_string(),
                source: "js/util.js".to_string(),
                args: vec![],
                ret: "Unit".to_string(),
                r#async: false,
                async_deferred: false,
                ret_boundary_struct: None,
                ret_transport: false,
                section: None,
                doc: vec![],
                params: vec![],
                is_host: true,
                layer: Some("lib".to_string()),
                jsrt_path: None,
                tz_offset_sec: None,
                sig: None,
                absent_sentinels: Default::default(),
                param_structs: Vec::new(),
            },
            crate::config::NativeFnEntry {
                js_name: Some("drifted".to_string()),
                rust_name: "drifted".to_string(),
                source: "js/util.js".to_string(),
                args: vec!["Str".to_string(), "Str".to_string()],
                ret: "Bool".to_string(),
                r#async: false,
                async_deferred: false,
                ret_boundary_struct: None,
                ret_transport: false,
                section: None,
                doc: vec![],
                params: vec![],
                is_host: true,
                layer: None,
                jsrt_path: None,
                tz_offset_sec: None,
                sig: None,
                absent_sentinels: Default::default(),
                param_structs: Vec::new(),
            },
        ];
        // `drifted` exists in the toml AND has JSDoc saying 1 param + async.
        surface.lib_fns.push(LibFn {
            file: "js/util.js".to_string(),
            name: "drifted".to_string(),
            jsdoc: Some(row_of("drifted", &["Str"], "Bool", true)),
            called_from_other_files: true,
        });

        let diff = reconcile_diff(
            &native,
            &surface,
            &SurfaceRoles {
                decl_files: &["js/rust.js".to_string()],
                lib_files: &["js/util.js".to_string()],
                ctor_names: &[],
            },
        );
        assert!(diff.additions.iter().any(|(n, _, _)| n == "newHost"));
        assert!(diff.stale.iter().any(|(n, _)| n == "gone"));
        assert_eq!(diff.drift.len(), 2, "param count + async disagree");
        let report = format_diff(&diff);
        assert!(report.contains("+ additions (1)"));
        assert!(report.contains("- stale (1)"));
        assert!(report.contains("~ drift (2)"));
    }

    #[test]
    fn insert_draft_rows_appends_into_matching_group_and_is_idempotent() {
        let toml = "[[host.helper_group]]\nsource = \"js/util.js\"\nfunctions = [\n    { name = \"orderFail\", args = [], ret = \"Unit\" },\n]\n";
        let drafts = vec![(
            "js/util.js".to_string(),
            vec!["{ name = \"newFn\", args = [\"Str\"], ret = \"Str\" },".to_string()],
        )];
        let once = insert_draft_rows(toml, &drafts);
        assert!(once.contains("# DRAFT: { name = \"newFn\""));
        assert!(once.contains("orderFail"), "existing rows stay untouched");

        let twice = insert_draft_rows(&once, &drafts);
        assert_eq!(
            once, twice,
            "a group that already carries DRAFT lines is skipped"
        );
    }

    #[test]
    fn insert_draft_rows_appends_new_group_at_eof_idempotently() {
        let toml = "[[host.helper_group]]\nsource = \"js/other.js\"\nfunctions = [\n    { name = \"x\", args = [], ret = \"Unit\" },\n]\n";
        let drafts = vec![(
            "js/rust.js".to_string(),
            vec!["{ name = \"fresh\", args = [], ret = \"Unit\" },".to_string()],
        )];
        let once = insert_draft_rows(toml, &drafts);
        assert!(once.contains("source = \"js/rust.js\""));
        assert!(once.contains("# DRAFT: { name = \"fresh\""));

        let twice = insert_draft_rows(&once, &drafts);
        assert_eq!(once, twice, "existing DRAFT text is not repeated");
    }

    // ========================================================================
    // E2E: `run()` on a synthetic corpus (bootstrap three-state + draft shape)
    // ========================================================================

    /// A throwaway corpus directory: `data/js` (decl + lib files) and
    /// `data/routes` (call sites). Removed first if a previous run leaked it.
    fn synthetic_corpus(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("js2rust_init_e2e_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data/js")).unwrap();
        std::fs::create_dir_all(dir.join("data/routes")).unwrap();

        std::fs::write(
            dir.join("data/js/rust.js"),
            "/** @function gql\n *  @param {string} q\n *  @returns {Promise<string>}\n */\n\
             /** @function uuid\n *  @returns {string}\n */\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("data/js/util.js"),
            "/** @function orderFail\n *  @param {string} code\n *  @returns {boolean}\n */\n\
             function orderFail(code) { return true; }\n\
             function undocumentedHelper(x) { return x; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("data/routes/10.js"),
            "import * as Util from 'util';\n\
             async function main(req) {\n  \
                 const a = await gql('q');\n  \
                 const b = uuid();\n  \
                 await orderFail(newRoute('x'));\n  \
                 const c = Util.tag(e);\n\
             }\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn bootstrap_e2e_report_mode_writes_nothing() {
        let dir = synthetic_corpus("report");
        let cfg = dir.join("js2rust.toml");
        let report = run(&cfg, false, false).expect("bootstrap runs");
        assert!(
            report.contains("=== js2rust init — bootstrap (no existing config) ==="),
            "no toml must bootstrap, report was:/n{report}"
        );
        assert!(!cfg.exists(), "REPORT mode must not write the draft");
        assert!(report.contains("# REVIEW(dsl)"), "newRoute is a free call");
        assert!(
            report.contains("# REVIEW(no-jsdoc)"),
            "undocumentedHelper has no JSDoc"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bootstrap_e2e_write_overwrite_guard_and_draft_shape() {
        let dir = synthetic_corpus("write");
        let cfg = dir.join("js2rust.toml");

        // --write creates the file (bootstrap, no toml yet).
        run(&cfg, true, false).expect("first write");
        assert!(cfg.exists());
        let first = std::fs::read_to_string(&cfg).unwrap();

        // A second plain --write now RECONCILES (toml exists): the draft rows
        // are appended as comments and the original draft rows stay intact.
        let report = run(&cfg, true, false).expect("reconcile write");
        assert!(report.contains("=== js2rust init — reconcile ==="));
        let reconciled = std::fs::read_to_string(&cfg).unwrap();
        // Reconcile inserts `# DRAFT:` lines before a group's closing
        // bracket; every pre-existing line must survive untouched and in
        // order — filtering the insertions out must reproduce the original
        // (modulo the trailing blank line, which insert normalizes).
        fn trim_trailing_blanks(mut v: Vec<&str>) -> Vec<&str> {
            while v.last().is_some_and(|l| l.is_empty()) {
                v.pop();
            }
            v
        }
        let without_drafts = trim_trailing_blanks(
            reconciled
                .lines()
                .filter(|l| !l.contains("# DRAFT:"))
                .collect(),
        );
        assert_eq!(
            without_drafts,
            trim_trailing_blanks(first.lines().collect()),
            "reconcile must never rewrite existing rows"
        );
        assert!(reconciled.contains("# DRAFT: {"));
        // Reconcile --write is idempotent at the file level: a second pass
        // appends nothing (the group already carries DRAFT lines).
        run(&cfg, true, false).expect("second reconcile write");
        let reconciled_again = std::fs::read_to_string(&cfg).unwrap();
        assert_eq!(reconciled, reconciled_again, "reconcile --write idempotent");

        // --force re-bootstraps: the existing config is replaced by a fresh
        // draft, byte-identical to the first (deterministic generator).
        run(&cfg, true, true).expect("forced re-bootstrap");
        let second = std::fs::read_to_string(&cfg).unwrap();
        assert_eq!(first, second, "bootstrap draft must be deterministic");

        // The draft must be valid TOML with the expected structure.
        let v: toml::Value = toml::from_str(&first).expect("draft parses as TOML");
        let awaited = v["host"]["awaited"].as_array().expect("awaited list");
        assert!(
            awaited.iter().any(|x| x.as_str() == Some("gql")),
            "awaited gql missing: {awaited:?}"
        );
        assert!(
            !awaited.iter().any(|x| x.as_str() == Some("uuid")),
            "uuid is never awaited"
        );
        let lib_files = v["corpus"]["lib_files"].as_array().expect("lib_files");
        assert!(
            lib_files.iter().any(|x| x.as_str() == Some("js/util.js")),
            "util.js is called cross-file: {lib_files:?}"
        );
        let decl_files = v["host"]["decl_files"].as_array().expect("decl_files");
        assert!(
            decl_files.iter().any(|x| x.as_str() == Some("js/rust.js")),
            "rust.js is a JSDoc-only decl file: {decl_files:?}"
        );
        let groups = v["host"]["helper_group"].as_array().expect("helper_group");
        let sources: Vec<&str> = groups.iter().filter_map(|g| g["source"].as_str()).collect();
        assert!(
            sources.contains(&"js/rust.js") && sources.contains(&"js/util.js"),
            "decl + lib groups present: {sources:?}"
        );
        // Namespace member call → commented call_mappings draft.
        assert!(
            first.contains("# [[host.call_mappings]]") && first.contains("Util.tag"),
            "member call must draft a commented cm row"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconcile_e2e_precision_and_write_idempotency() {
        let dir = synthetic_corpus("reconcile");
        let cfg_path = dir.join("js2rust.toml");
        // A hand-written starting point with three seeded defects: `ghostRow`
        // has no corpus evidence (stale), `orderFail` disagrees with its
        // JSDoc on arity and await (drift), and `uuid` /
        // `undocumentedHelper` / `newRoute` are missing (additions).
        std::fs::write(
            &cfg_path,
            r#"[corpus]
root = "data"
lib_files = ["js/util.js"]

[host]
decl_files = ["js/rust.js"]

[[host.helper_group]]
source = "js/util.js"
functions = [
  { name = "orderFail", args = ["Str", "Str"], ret = "Bool", async = true },
  { name = "ghostRow", sig = "(code: &str) -> bool" },
]
"#,
        )
        .unwrap();

        let report = run(&cfg_path, false, false).expect("reconcile runs");
        assert!(
            report.contains("- stale (1)") && report.contains("ghostRow"),
            "ghostRow must be the only stale row:/n{report}"
        );
        assert!(
            report.contains("~ drift (2)")
                && report.contains("orderFail: JSDoc has 1 @param(s), toml row has 2 args")
                && report.contains("orderFail: JSDoc async=false, toml row async=true"),
            "orderFail must produce exactly arity+async drift:/n{report}"
        );
        assert!(
            report.contains("+ additions (4)")
                && report.contains("gql (js/rust.js)")
                && report.contains("uuid (js/rust.js)")
                && report.contains("undocumentedHelper (js/util.js)")
                && report.contains("newRoute (runtime)"),
            "the four missing names must be the only additions:/n{report}"
        );
        assert!(
            !report.contains("orderFail (js/util.js)"),
            "orderFail exists in the toml — it must not be an addition:/n{report}"
        );

        // --write appends DRAFT rows without touching existing ones; a
        // second --write changes nothing (idempotent); stale rows are
        // reported but never auto-removed.
        let before = std::fs::read_to_string(&cfg_path).unwrap();
        run(&cfg_path, true, false).expect("reconcile --write");
        let after1 = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(after1.contains("# DRAFT:"), "draft rows appended");
        for line in before.lines() {
            assert!(
                after1.contains(line),
                "existing row lost/rewritten by --write: {line:?}"
            );
        }
        run(&cfg_path, true, false).expect("reconcile --write again");
        let after2 = std::fs::read_to_string(&cfg_path).unwrap();
        assert_eq!(after1, after2, "reconcile --write must be idempotent");
        assert!(
            after2.contains("ghostRow"),
            "stale rows are reported, never auto-removed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_paths_return_err_not_panic() {
        let dir = synthetic_corpus("errors");

        // Unparsable toml → Err naming the file, never a panic.
        let bad = dir.join("bad.toml");
        std::fs::write(&bad, "[corpus\nroot = ").unwrap();
        let err = run(&bad, false, false).unwrap_err();
        assert!(err.contains("bad.toml"), "error must name the file: {err}");

        // Toml whose corpus dir does not exist → fail-closed Err naming
        // the configured root (2026-12-05: the silent empty-surface
        // pass-through was replaced by corpus_present_check — a typo'd
        // root must be loud, and a stray <root>.zip must never restore).
        let empty = dir.join("empty.toml");
        std::fs::write(
            &empty,
            "[corpus]\nroot = \"no_such_dir\"\n\n[host]\ndecl_files = []\n\n\
             [[host.helper_group]]\nsource = \"x.js\"\nfunctions = [\n  \
             { name = \"lonely\", sig = \"() -> bool\" },\n]\n",
        )
        .unwrap();
        let err =
            run(&empty, false, false).expect_err("missing corpus dir must be fatal (fail-closed)");
        assert!(
            err.contains("no_such_dir") && err.contains("does not exist"),
            "error must name the configured root: {err}"
        );

        // Writing into a directory that does not exist → Err, no panic.
        let deep = dir.join("no/such/dir/js2rust.toml");
        let err = run(&deep, true, false).unwrap_err();
        assert!(err.contains("write"), "write failure must surface: {err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
