//! symbol_table.rs — global symbol table for function-granularity translation.
//!
//! P0 of the function-granularity architecture:
//!   1. Scan every JS file under data/ (js/, routes/, func/) with oxc.
//!   2. Extract top-level functions (incl. export), top-level consts/lets,
//!      and import bindings (`import { x } from 'SyncPub'`).
//!   3. Resolve each import against the alias → file mapping so every
//!      imported name is bound to a concrete source-file symbol.
//!   4. Assign module-unique names (`sync_diff`, `route104_route_warm_heart`)
//!      that the Rust translator and the per-fn statistics dispatch on.
//!
//! Later phases (P1+) consume this table to translate per-function and to
//! inject Host functions for imports.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use oxc::allocator::Allocator;
use oxc::ast::ast::*;
use oxc::ast_visit::Visit;
use oxc::parser::Parser;
use oxc::span::SourceType;

// ============================================================================
// Data model
// ============================================================================

/// One `import { imported as local } from 'Module'` binding.
#[derive(Debug, Clone)]
pub struct ImportBinding {
    /// Name used inside the importing file (`local`).
    pub local_name: String,
    /// Name exported by the source module (`imported`; same as local when
    /// there is no `as` clause).
    pub imported_name: String,
    /// Raw source string, e.g. `"SyncPub"`.
    pub source_module: String,
    /// Resolved relative path under data/ (e.g. `js/sync.js`); None if the
    /// alias is unknown.
    pub source_file: Option<String>,
}

/// A top-level function in a JS file.
#[derive(Debug, Clone)]
pub struct FnSymbol {
    /// Module-unique snake name: `<module>_<snake(js_name)>`.
    pub unique_name: String,
    /// Module slug, e.g. `sync`, `route104`, `func_create_sms`.
    pub module: String,
    /// Original JS function name, e.g. `routeWarmHeart`.
    pub js_name: String,
    /// Relative path under data/, e.g. `routes/164.js`.
    pub rel_path: String,
    pub is_export: bool,
    pub is_async: bool,
    /// Entry fn (`route` for routes/, `main` for func/).
    pub is_entry: bool,
    /// Raw callee-candidate names collected from this fn's body:
    /// call-callee identifiers, static member property names
    /// (`SyncPub.diff(...)` -> "diff", `obj.getX()` -> "getX") and
    /// identifier arguments passed as callbacks (`run(verify)` -> "verify").
    /// Resolved against same-module fns and import bindings at build time.
    pub callees: Vec<String>,
    /// Resolved callee fn unique_names (same module + import bindings),
    /// self-edges excluded. Empty until `build` runs step 5.
    pub callee_fns: Vec<String>,
    /// Raw written-name candidates: assignment/update targets and mutating
    /// method receivers (`x.push(...)`). Filtered against the file's
    /// top-level bindings at build time into `writes_globals`.
    pub writes: Vec<String>,
    /// True when this fn writes (assigns, updates, or mutates in place) at
    /// least one module-level global (top-level const/let or an import
    /// binding). Read-only global usage does NOT set this.
    pub writes_globals: bool,
}

/// A top-level class declaration (no-extends classes can be modeled as
/// Map + fns later; extends-class bodies are not translated today, so any
/// entry depending on one fails the Rust tier and is dropped).
#[derive(Debug, Clone)]
pub struct ClassSymbol {
    /// Module-unique snake name: `<module>_<snake(js_name)>`.
    pub unique_name: String,
    pub module: String,
    pub js_name: String,
    pub rel_path: String,
    pub is_export: bool,
    pub has_extends: bool,
    /// Method names declared in the class body (instance methods).
    pub methods: Vec<String>,
}

/// Literal value of a simple const declaration (number/string/bool).
#[derive(Debug, Clone)]
pub struct ConstLiteral {
    /// "num" (i64), "str" (String), "bool" (bool), "float" (f64)
    pub kind: String,
    /// Rust literal code, e.g. "86400000", "\"hello\"", "true"
    pub code: String,
}

/// A top-level const / let / var binding.
#[derive(Debug, Clone)]
pub struct ConstSymbol {
    /// Module-unique snake name: `<module>_<snake(js_name)>`.
    pub unique_name: String,
    pub module: String,
    pub js_name: String,
    pub rel_path: String,
    /// let/var → mutable (needs getter + setter + Host state).
    pub is_mutable: bool,
    /// Literal value for simple const initializers (number/string/bool).
    /// None for complex expressions or let/var bindings.
    pub literal: Option<ConstLiteral>,
}

/// Per-file scan result.
#[derive(Debug, Clone)]
pub struct FileEntry {
    /// Relative path under data/, e.g. `routes/104.js`.
    pub rel_path: String,
    /// Module slug, unique across all files.
    pub module: String,
    /// Kind: "routes" | "func" | "js".
    pub dir: String,
    /// Raw file stem (e.g. `104`, `放弃处理`).
    pub stem: String,
    /// Import bindings found at the top level.
    pub imports: Vec<ImportBinding>,
    /// Indices into SymbolTable::fns.
    pub fn_indices: Vec<usize>,
    /// Indices into SymbolTable::consts.
    pub const_indices: Vec<usize>,
    /// Indices into SymbolTable::classes.
    pub class_indices: Vec<usize>,
}

/// The whole-program symbol table.
#[derive(Debug, Default)]
pub struct SymbolTable {
    pub files: Vec<FileEntry>,
    pub fns: Vec<FnSymbol>,
    pub consts: Vec<ConstSymbol>,
    pub classes: Vec<ClassSymbol>,
    /// (rel_path, local_name, source_module) — imports whose alias is
    /// unknown or whose imported name cannot be found in the source module.
    pub unresolved: Vec<(String, String, String)>,
    /// unique_names of fns called at least once by another top-level fn
    /// (self-recursion excluded). The helper/entry classification for
    /// fn_stats: helper = in this set, entry (root) = not in it.
    pub called_fns: HashSet<String>,
    /// Framework module naming (naming::plan_modules over the corpus
    /// file list). Modules and unique_names use the global naming plan from here on.
    pub naming: HashMap<String, String>,
}

impl SymbolTable {
    /// Module name for a rel_path (falls back to the legacy slug for paths
    /// outside the plan, e.g. single-file mode).
    pub fn module_of_path(&self, rel_path: &str) -> Option<String> {
        self.naming.get(rel_path).cloned()
    }

    /// Entry handler fn name for a file: `{module}_{js_entry_fn}`
    /// (decision 5: no `handler_` prefix, no special entry naming).
    /// Falls back to the v1 `handler_{struct}` slug when the file is not
    /// in the naming plan (single-file mode / tests).
    pub fn entry_unique_name(&self, rel_path: &str, entry_js_fn: &str) -> String {
        match self.module_of_path(rel_path) {
            Some(m) => format!("{}_{}", m, snake(entry_js_fn)),
            None => format!(
                "handler_{}",
                crate::projection::sanitize_struct_name(rel_path).to_lowercase()
            ),
        }
    }

    /// Lookup a file entry by rel_path.
    pub fn file(&self, rel_path: &str) -> Option<&FileEntry> {
        self.files.iter().find(|f| f.rel_path == rel_path)
    }

    /// Look up a function symbol by module + js_name.
    pub fn fn_by(&self, module: &str, js_name: &str) -> Option<&FnSymbol> {
        self.fns
            .iter()
            .find(|f| f.module == module && f.js_name == js_name)
    }

    /// Look up a const symbol by module + js_name.
    pub fn const_by(&self, module: &str, js_name: &str) -> Option<&ConstSymbol> {
        self.consts
            .iter()
            .find(|c| c.module == module && c.js_name == js_name)
    }

    /// Look up a class symbol by module + js_name.
    pub fn class_by(&self, module: &str, js_name: &str) -> Option<&ClassSymbol> {
        self.classes
            .iter()
            .find(|c| c.module == module && c.js_name == js_name)
    }
}

// ============================================================================
// Build
// ============================================================================

/// Scan `data_dir` (containing js/, routes/, func/) and build the table.
pub fn build(corpus: &crate::config::CorpusConfig, data_dir: &str) -> SymbolTable {
    let mut table = SymbolTable::default();

    // ---- 1. Collect file list (sorted for deterministic output) ----
    let mut rel_paths: Vec<String> = Vec::new();
    for dir in corpus.scan_dirs() {
        let full = format!("{}/{}", data_dir, dir);
        let Ok(entries) = std::fs::read_dir(&full) else {
            continue;
        };
        let mut js_files: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "js"))
            .filter_map(|e| {
                e.path()
                    .file_name()
                    .map(|n| format!("{}/{}", dir, n.to_string_lossy()))
            })
            .collect();
        js_files.sort();
        rel_paths.extend(js_files);
    }

    // ---- 1.5 Module naming (plan §2.1): one deterministic
    // plan over the whole corpus; every module name below comes from it.
    let naming = crate::naming::plan_modules(&rel_paths);
    let module_of = |p: &str| -> String {
        naming
            .path_to_module
            .get(p)
            .cloned()
            .unwrap_or_else(|| module_slug(p))
    };
    table.naming = naming.path_to_module.clone();

    // ---- 2. Two passes: pass 1 registers modules (so pass-2 import
    //         resolution can bind to any file regardless of order) ----
    let mut parsed: HashMap<String, ParsedFile> = HashMap::new();
    for rel_path in &rel_paths {
        let content =
            std::fs::read_to_string(format!("{}/{}", data_dir, rel_path)).unwrap_or_default();
        let module = module_of(rel_path);
        parsed.insert(
            rel_path.clone(),
            ParsedFile {
                content,
                module,
                imports: Vec::new(),
                fns: Vec::new(),
                consts: Vec::new(),
                classes: Vec::new(),
            },
        );
    }

    // Parse each file once, collecting imports / fns / consts / classes.
    // oxc's Program borrows the arena allocator, so extraction must happen
    // inside `extract_file` (same scope as the allocator).
    let keys: Vec<String> = parsed.keys().cloned().collect();
    for rel_path in &keys {
        let pf = parsed.get_mut(rel_path).unwrap();
        let module = pf.module.clone();
        let dir = rel_path.split('/').next().unwrap_or("").to_string();
        let (imports, mut fns, consts, classes) =
            extract_file(rel_path, &pf.content, &module, &corpus.aliases);

        // Mark entry fns: routes → `route`, func → `main`.
        let entry_name = if dir == "func" { "main" } else { "route" };
        for f in fns.iter_mut() {
            f.is_entry = f.js_name == entry_name;
        }

        pf.imports = imports;
        pf.fns = fns;
        pf.consts = consts;
        pf.classes = classes;
    }

    // ---- 3. Populate the table ----
    for rel_path in &keys {
        let pf = parsed.remove(rel_path).unwrap();
        let dir = rel_path.split('/').next().unwrap_or("").to_string();
        let stem = std::path::Path::new(rel_path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();

        let fn_indices: Vec<usize> = pf
            .fns
            .iter()
            .map(|f| {
                table.fns.push(f.clone());
                table.fns.len() - 1
            })
            .collect();
        let const_indices: Vec<usize> = pf
            .consts
            .iter()
            .map(|c| {
                table.consts.push(c.clone());
                table.consts.len() - 1
            })
            .collect();
        let class_indices: Vec<usize> = pf
            .classes
            .iter()
            .map(|c| {
                table.classes.push(c.clone());
                table.classes.len() - 1
            })
            .collect();

        table.files.push(FileEntry {
            rel_path: rel_path.clone(),
            module: pf.module,
            dir,
            stem,
            imports: pf.imports,
            fn_indices,
            const_indices,
            class_indices,
        });
    }

    // ---- 4. Resolve imports ----
    let files_snapshot: Vec<FileEntry> = table.files.clone();
    for file in &files_snapshot {
        for imp in &file.imports {
            let Some(source_file) = &imp.source_file else {
                table.unresolved.push((
                    file.rel_path.clone(),
                    imp.local_name.clone(),
                    format!("unknown module '{}'", imp.source_module),
                ));
                continue;
            };
            // The binding must exist as a fn / const / class in the source module.
            let target_module = module_of(source_file);
            let found = table.fn_by(&target_module, &imp.imported_name).is_some()
                || table.const_by(&target_module, &imp.imported_name).is_some()
                || table.class_by(&target_module, &imp.imported_name).is_some();
            if !found {
                table.unresolved.push((
                    file.rel_path.clone(),
                    imp.local_name.clone(),
                    format!("'{}' not found in {}", imp.imported_name, source_file),
                ));
            }
        }
    }

    // ---- 5. Call graph + global-write analysis ----
    // helper = called at least once by another fn (self-recursion excluded);
    // entry/root = never called. Resolution per raw callee name:
    // same-module fn name first, then import bindings
    // (local_name -> imported_name in the source module).
    //
    // Phase A: owned lookup maps (avoids borrowing conflicts with the
    // per-fn mutation in phase B).
    let mut fn_by_name: HashMap<(String, String), String> = HashMap::new();
    for f in &table.fns {
        fn_by_name.insert((f.module.clone(), f.js_name.clone()), f.unique_name.clone());
    }
    let mut import_map: HashMap<String, HashMap<String, (String, String)>> = HashMap::new();
    let mut file_globals: HashMap<String, HashSet<String>> = HashMap::new();
    for file in &table.files {
        for imp in &file.imports {
            import_map.entry(file.rel_path.clone()).or_default().insert(
                imp.local_name.clone(),
                (
                    imp.imported_name.clone(),
                    imp.source_file.clone().unwrap_or_default(),
                ),
            );
            // Import bindings count as globals for write analysis: a write
            // through the alias mutates shared module state.
            file_globals
                .entry(file.rel_path.clone())
                .or_default()
                .insert(imp.local_name.clone());
        }
    }
    for c in &table.consts {
        file_globals
            .entry(c.rel_path.clone())
            .or_default()
            .insert(c.js_name.clone());
    }

    // Phase B: resolve each fn's callees + flag global writes.
    for a_idx in 0..table.fns.len() {
        let caller = &table.fns[a_idx];
        let mut callee_fns: Vec<String> = Vec::new();
        for name in &caller.callees {
            let resolved = fn_by_name
                .get(&(caller.module.clone(), name.clone()))
                .cloned()
                .or_else(|| {
                    // Cross-module via import binding (covers plain alias
                    // calls and member calls on the alias: `SyncPub.diff`).
                    import_map
                        .get(&caller.rel_path)
                        .and_then(|m| m.get(name))
                        .and_then(|(imported, source_file)| {
                            if source_file.is_empty() {
                                return None;
                            }
                            fn_by_name
                                .get(&(module_of(source_file), imported.clone()))
                                .cloned()
                        })
                });
            if let Some(u) = resolved {
                if u != caller.unique_name {
                    if !callee_fns.contains(&u) {
                        callee_fns.push(u.clone());
                    }
                    table.called_fns.insert(u);
                }
            }
        }
        callee_fns.sort();
        let writes_globals = caller.writes.iter().any(|w| {
            file_globals
                .get(&caller.rel_path)
                .is_some_and(|g| g.contains(w))
        });
        let f = &mut table.fns[a_idx];
        f.callee_fns = callee_fns;
        f.writes_globals = writes_globals;
    }

    table
}

// ============================================================================
// Helpers
// ============================================================================

struct ParsedFile {
    content: String,
    module: String,
    imports: Vec<ImportBinding>,
    fns: Vec<FnSymbol>,
    consts: Vec<ConstSymbol>,
    classes: Vec<ClassSymbol>,
}

/// Parse one file and extract top-level imports / functions / consts / classes.
/// Must be a single function: oxc's Program borrows the arena allocator.
fn extract_file(
    rel_path: &str,
    content: &str,
    module: &str,
    aliases: &[crate::config::ModuleAlias],
) -> (
    Vec<ImportBinding>,
    Vec<FnSymbol>,
    Vec<ConstSymbol>,
    Vec<ClassSymbol>,
) {
    let mut imports: Vec<ImportBinding> = Vec::new();
    let mut fns: Vec<FnSymbol> = Vec::new();
    let mut consts: Vec<ConstSymbol> = Vec::new();
    let mut classes: Vec<ClassSymbol> = Vec::new();

    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel_path).unwrap_or_default();
    let ret = Parser::new(&allocator, content, source_type).parse();
    if ret.fatal_error || !ret.diagnostics.is_empty() {
        return (imports, fns, consts, classes); // parse failure — reported elsewhere
    }

    // Merge bare + exported duplicates of the same fn name.
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut push_fn = |fd: &Function<'_>, is_export: bool| {
        let Some(id) = &fd.id else { return };
        match seen.get(id.name.as_str()) {
            Some(&idx) => {
                if is_export {
                    fns[idx].is_export = true;
                }
            }
            None => {
                seen.insert(id.name.to_string(), fns.len());
                fns.push(FnSymbol {
                    unique_name: format!("{}_{}", module, snake(&id.name)),
                    module: module.to_string(),
                    js_name: id.name.to_string(),
                    rel_path: rel_path.to_string(),
                    is_export,
                    is_async: fd.r#async,
                    is_entry: false,
                    callees: Vec::new(),
                    callee_fns: Vec::new(),
                    writes: Vec::new(),
                    writes_globals: false,
                });
            }
        }
    };
    let mut push_const =
        |id: &BindingIdentifier, is_mutable: bool, init: Option<&Expression<'_>>| {
            let literal = if is_mutable {
                None
            } else {
                init.and_then(extract_const_literal)
            };
            consts.push(ConstSymbol {
                unique_name: format!("{}_{}", module, snake(&id.name)),
                module: module.to_string(),
                js_name: id.name.to_string(),
                rel_path: rel_path.to_string(),
                is_mutable,
                literal,
            });
        };
    let mut push_class = |cd: &Class<'_>, is_export: bool| {
        let Some(id) = &cd.id else { return };
        let methods: Vec<String> = cd
            .body
            .body
            .iter()
            .filter_map(|el| match el {
                ClassElement::MethodDefinition(md) => md.key.static_name().map(|n| n.to_string()),
                ClassElement::PropertyDefinition(pd) => pd.key.static_name().map(|n| n.to_string()),
                _ => None,
            })
            .collect();
        classes.push(ClassSymbol {
            unique_name: format!("{}_{}", module, snake(&id.name)),
            module: module.to_string(),
            js_name: id.name.to_string(),
            rel_path: rel_path.to_string(),
            is_export,
            has_extends: cd.heritage.is_some(),
            methods,
        });
    };

    // N27: top-level `const X = (…) => …` declarations are functions in
    // all but spelling. They are registered as FnSymbols (in addition to
    // their ConstSymbol) so the helper pass translates them and call sites
    // resolve instead of failing `unknown_call`
    // (func/create_workbench531.js `getBizHallDql`). Registration happens
    // after the statement loop — `push_fn`/`push_const` hold the mutable
    // borrows of `seen`/`fns` while it runs.
    let mut arrow_decls: Vec<(&BindingIdentifier<'_>, &ArrowFunctionExpression<'_>, bool)> =
        Vec::new();

    for stmt in &ret.program.body {
        match stmt {
            Statement::ImportDeclaration(decl) => {
                let source = decl.source.value.to_string();
                let source_file = aliases
                    .iter()
                    .find(|a| a.alias == source)
                    .map(|a| a.path.clone());
                if let Some(specs) = &decl.specifiers {
                    for spec in specs {
                        if let ImportDeclarationSpecifier::ImportSpecifier(is) = spec {
                            let imported_name = match &is.imported {
                                ModuleExportName::IdentifierName(id) => id.name.to_string(),
                                ModuleExportName::IdentifierReference(id) => id.name.to_string(),
                                ModuleExportName::StringLiteral(sl) => sl.value.to_string(),
                            };
                            imports.push(ImportBinding {
                                local_name: is.local.name.to_string(),
                                imported_name,
                                source_module: source.clone(),
                                source_file: source_file.clone(),
                            });
                        }
                        // Default / namespace imports: not present in corpus.
                    }
                }
            }
            Statement::FunctionDeclaration(fd) => push_fn(fd, false),
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::FunctionDeclaration(fd) => push_fn(fd, true),
                Declaration::VariableDeclaration(vd) => {
                    let is_mutable = !matches!(vd.kind, VariableDeclarationKind::Const);
                    for d in &vd.declarations {
                        if let BindingPattern::BindingIdentifier(id) = &d.id {
                            push_const(id, is_mutable, d.init.as_ref());
                            if !is_mutable {
                                if let Some(Expression::ArrowFunctionExpression(arrow)) = &d.init {
                                    arrow_decls.push((id, arrow, true));
                                }
                            }
                        }
                    }
                }
                Declaration::ClassDeclaration(cd) => push_class(cd, true),
                _ => {}
            },
            Statement::ExportDefaultDeclaration(exp) => {
                if let ExportDefaultDeclarationKind::FunctionDeclaration(fd) = &exp.declaration {
                    push_fn(fd, true);
                }
            }
            Statement::ClassDeclaration(cd) => push_class(cd, false),
            Statement::VariableDeclaration(vd) => {
                let is_mutable = !matches!(vd.kind, VariableDeclarationKind::Const);
                for d in &vd.declarations {
                    if let BindingPattern::BindingIdentifier(id) = &d.id {
                        push_const(id, is_mutable, d.init.as_ref());
                        if !is_mutable {
                            if let Some(Expression::ArrowFunctionExpression(arrow)) = &d.init {
                                arrow_decls.push((id, arrow, false));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // N27: register const-arrow fns (same merge semantics as push_fn) and
    // scan their bodies for callee/write candidates. BindingScan/CallScan
    // only visit `Function` nodes, so arrow params are bound manually and
    // block/concise bodies are visited by their concrete kind.
    for (id, arrow, is_export) in &arrow_decls {
        let idx = match seen.get(id.name.as_str()) {
            Some(&idx) => {
                if *is_export {
                    fns[idx].is_export = true;
                }
                idx
            }
            None => {
                seen.insert(id.name.to_string(), fns.len());
                fns.push(FnSymbol {
                    unique_name: format!("{}_{}", module, snake(&id.name)),
                    module: module.to_string(),
                    js_name: id.name.to_string(),
                    rel_path: rel_path.to_string(),
                    is_export: *is_export,
                    is_async: arrow.r#async,
                    is_entry: false,
                    callees: Vec::new(),
                    callee_fns: Vec::new(),
                    writes: Vec::new(),
                    writes_globals: false,
                });
                fns.len() - 1
            }
        };
        let mut bscan = BindingScan {
            names: HashSet::new(),
        };
        bscan.visit_formal_parameters(&arrow.params);
        if let Some(body) = arrow.get_function_body() {
            bscan.visit_function_body(body);
        }
        let mut scan = CallScan {
            names: Vec::new(),
            writes: Vec::new(),
            shadowed: bscan.names,
        };
        if let Some(body) = arrow.get_function_body() {
            scan.visit_function_body(body);
        } else if let Some(expr) = arrow.get_expression() {
            scan.visit_expression(expr);
        }
        scan.names.sort();
        scan.names.dedup();
        scan.writes.sort();
        scan.writes.dedup();
        fns[idx].callees = scan.names;
        fns[idx].writes = scan.writes;
    }

    // Second pass over the same body: collect each top-level fn's raw
    // callee candidates (call targets + callback-reference arguments).
    for stmt in &ret.program.body {
        let fd = match stmt {
            Statement::FunctionDeclaration(fd) => fd,
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::FunctionDeclaration(fd) => fd,
                _ => continue,
            },
            Statement::ExportDefaultDeclaration(exp) => match &exp.declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(fd) => fd,
                _ => continue,
            },
            _ => continue,
        };
        let Some(id) = &fd.id else { continue };
        let Some(&idx) = seen.get(id.name.as_str()) else {
            continue;
        };
        let Some(body) = &fd.body else { continue };
        // Pass 1: every lexical binding inside the fn (params, nested fn
        // ids, let/const/var, catch params) — a name bound here shadows the
        // module-level fn of the same name, so references to it are NOT
        // calls to that fn (e.g. `function setReturnRemark(order, route,
        // message)` in routes/43.js shadows the `route` entry).
        let mut bscan = BindingScan {
            names: HashSet::new(),
        };
        bscan.visit_function(fd, oxc::syntax::scope::ScopeFlags::empty());
        // Pass 2: raw callee candidates, excluding shadowed names.
        let mut scan = CallScan {
            names: Vec::new(),
            writes: Vec::new(),
            shadowed: bscan.names,
        };
        scan.visit_function_body(body);
        scan.names.sort();
        scan.names.dedup();
        scan.writes.sort();
        scan.writes.dedup();
        fns[idx].callees = scan.names;
        fns[idx].writes = scan.writes;
    }

    (imports, fns, consts, classes)
}

/// Collects every lexical binding name inside one fn (params, nested fn
/// ids, let/const/var, catch params) — used to filter shadowed references.
struct BindingScan {
    names: HashSet<String>,
}

impl<'a> Visit<'a> for BindingScan {
    fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
        self.names.insert(it.name.to_string());
    }
}

/// Method names that mutate their receiver in place. A call
/// `x.push(...)` where `x` resolves to a module-level global counts as a
/// global write (the rust translation would need mutable host state).
const MUTATING_METHODS: &[&str] = &[
    "push", "pop", "shift", "unshift", "splice", "sort", "reverse", "fill", "clear", "delete",
    "add", "set", "insert",
];

/// Collects raw callee-candidate names inside one fn body.
///
/// Recorded per call site:
/// - plain callee identifier (`foo(...)` -> "foo")
/// - static member property (`SyncPub.diff(...)` -> "diff", `x.getCount()`
///   -> "getX") — property names that match no fn/import resolve to nothing
/// - callback-reference arguments (`verifyFuncTemplate(verify, req)` ->
///   "verify") — the callee invokes the referenced fn, so it counts as
///   "called by another function"
/// - `new Foo()` callee identifiers
///
/// Write candidates are collected alongside (`writes`): assignment/update
/// targets and mutating-method receivers. Names bound lexically inside the
/// fn (params / locals / nested fns) are skipped for both — they shadow the
/// module-level binding, so a reference to the binding is not a reference
/// to the global/fn of the same name.
struct CallScan {
    names: Vec<String>,
    writes: Vec<String>,
    shadowed: HashSet<String>,
}

impl CallScan {
    fn push_callee(&mut self, name: &str) {
        if !self.shadowed.contains(name) {
            self.names.push(name.to_string());
        }
    }

    fn push_write(&mut self, name: &str) {
        if !self.shadowed.contains(name) {
            self.writes.push(name.to_string());
        }
    }

    fn push_member_write(&mut self, obj: &Expression<'_>) {
        if let Expression::Identifier(id) = obj {
            self.push_write(id.name.as_str());
        }
    }
}

impl<'a> Visit<'a> for CallScan {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        match &it.callee {
            Expression::Identifier(id) => self.push_callee(id.name.as_str()),
            Expression::StaticMemberExpression(m) => {
                self.names.push(m.property.name.to_string());
                if MUTATING_METHODS.contains(&m.property.name.as_str()) {
                    self.push_member_write(&m.object);
                }
            }
            _ => {}
        }
        for a in &it.arguments {
            if let Some(Expression::Identifier(id)) = a.as_expression() {
                self.push_callee(id.name.as_str());
            }
        }
        oxc::ast_visit::walk::walk_call_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        if let Expression::Identifier(id) = &it.callee {
            self.push_callee(id.name.as_str());
        }
        oxc::ast_visit::walk::walk_new_expression(self, it);
    }

    fn visit_simple_assignment_target(&mut self, it: &SimpleAssignmentTarget<'a>) {
        match it {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => {
                self.push_write(id.name.as_str());
            }
            SimpleAssignmentTarget::StaticMemberExpression(m) => {
                self.push_member_write(&m.object);
            }
            SimpleAssignmentTarget::ComputedMemberExpression(c) => {
                self.push_member_write(&c.object);
            }
            _ => {}
        }
        oxc::ast_visit::walk::walk_simple_assignment_target(self, it);
    }
}

/// Extract a literal value from a simple const initializer (number/string/bool).
/// Returns None for complex expressions (function calls, objects, arrays, etc.).
fn extract_const_literal(expr: &Expression<'_>) -> Option<ConstLiteral> {
    match expr {
        Expression::NumericLiteral(n) => {
            let v = n.value;
            if v.fract() == 0.0 && v.is_finite() && v.abs() < 9_007_199_254_740_992.0 {
                Some(ConstLiteral {
                    kind: "num".to_string(),
                    code: format!("{}", v as i64),
                })
            } else {
                Some(ConstLiteral {
                    kind: "float".to_string(),
                    code: format!("{}", v),
                })
            }
        }
        Expression::StringLiteral(s) => Some(ConstLiteral {
            kind: "str".to_string(),
            code: rust_string_lit_simple(s.value.as_str()),
        }),
        Expression::BooleanLiteral(b) => Some(ConstLiteral {
            kind: "bool".to_string(),
            code: b.value.to_string(),
        }),
        // Interpolation-free template literal — the corpus's `const fields =
        // \`handle { ... }\`` GraphQL fragments. Inline as a string literal so
        // helpers in OTHER files can reference the shared const (the entry
        // path special-cases `fields` locally via find_fields_literal, but a
        // helper referencing it hits the free-ident gate without this).
        // A template WITH `${}` interpolations is not a constant — skip.
        Expression::TemplateLiteral(tl) if tl.expressions.is_empty() => {
            let raw: String = tl.quasis.iter().map(|q| q.value.raw.as_str()).collect();
            Some(ConstLiteral {
                kind: "str".to_string(),
                code: rust_string_lit_simple(&raw),
            })
        }
        // L5a: array/object literal consts. All-string arrays inline as a
        // typed `Vec<String>` (`.includes` / `.some` walk the vec);
        // heterogeneous arrays and flat literal objects inline as a
        // `serde_json::json!` Value (member access via the JSON chain).
        Expression::ArrayExpression(arr) => extract_arr_literal(arr),
        Expression::ObjectExpression(obj) => extract_obj_literal(obj),
        // `const s = new Set([...])` at module scope (create_sms.js
        // `qywxTemplates`) — inline as a deduped Vec<String> so a helper in
        // ANY file can reference it (`.has` / `.size` resolve like a local
        // StrSet). Without this the const has no literal and the free-ident
        // gate blocks every helper that touches it.
        Expression::NewExpression(ne) => extract_set_literal(ne),
        // Constant-folded arithmetic: `60 * 60 * 1000` (HOUR_MS in
        // js/sync.js) is a pure-literal binary chain — evaluate at scan
        // time so imports of it inline everywhere.
        Expression::BinaryExpression(b) => fold_const_arith(&b.operator, &b.left, &b.right),
        _ => None,
    }
}

/// `new Set(["a", "b", ...])` (or `new Set()` — the empty set) → a
/// `Vec<String>` code with duplicate string elements collapsed, matching the
/// StrSet lowering in the translator. Anything else (a non-`Set` constructor,
/// a non-literal argument, or duplicate detection needing runtime values)
/// returns None so the const stays unresolved.
fn extract_set_literal(ne: &NewExpression<'_>) -> Option<ConstLiteral> {
    if let Expression::Identifier(id) = &ne.callee {
        if id.name.as_str() != "Set" {
            return None;
        }
    } else {
        return None;
    }
    if ne.arguments.is_empty() {
        return Some(ConstLiteral {
            kind: "str_arr".to_string(),
            code: "Vec::<String>::new()".to_string(),
        });
    }
    let src = ne.arguments.first()?.as_expression()?;
    let Expression::ArrayExpression(arr) = src else {
        return None;
    };
    let mut seen: Vec<String> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    for el in &arr.elements {
        let ArrayExpressionElement::StringLiteral(s) = el else {
            return None;
        };
        let raw = s.value.as_str();
        if seen.iter().any(|x| x == raw) {
            continue;
        }
        seen.push(raw.to_string());
        parts.push(format!("{}.to_string()", rust_string_lit_simple(raw)));
    }
    Some(ConstLiteral {
        kind: "str_arr".to_string(),
        code: format!("vec![{}]", parts.join(", ")),
    })
}

/// Fold a pure numeric-literal binary expression (`60 * 1000`) into a
/// single num/float literal. Returns None the moment anything is non-literal.
fn fold_const_arith(
    op: &oxc::syntax::operator::BinaryOperator,
    left: &Expression<'_>,
    right: &Expression<'_>,
) -> Option<ConstLiteral> {
    use oxc::syntax::operator::BinaryOperator as BO;
    if !matches!(
        op,
        BO::Addition | BO::Subtraction | BO::Multiplication | BO::Division
    ) {
        return None;
    }
    let lv = numeric_literal_value(left)?;
    let rv = numeric_literal_value(right)?;
    let v = match op {
        BO::Addition => lv + rv,
        BO::Subtraction => lv - rv,
        BO::Multiplication => lv * rv,
        BO::Division => {
            if rv == 0.0 {
                return None;
            }
            lv / rv
        }
        _ => unreachable!(),
    };
    if v.fract() == 0.0 && v.is_finite() && v.abs() < 9_007_199_254_740_992.0 {
        Some(ConstLiteral {
            kind: "num".to_string(),
            code: format!("{}", v as i64),
        })
    } else {
        Some(ConstLiteral {
            kind: "float".to_string(),
            code: format!("{}", v),
        })
    }
}

fn numeric_literal_value(expr: &Expression<'_>) -> Option<f64> {
    match expr {
        Expression::NumericLiteral(n) => Some(n.value),
        Expression::UnaryExpression(u)
            if u.operator == oxc::syntax::operator::UnaryOperator::UnaryNegation =>
        {
            match &u.argument {
                Expression::NumericLiteral(n) => Some(-n.value),
                _ => None,
            }
        }
        _ => None,
    }
}

/// JSON-representable scalar/nested literal → a `serde_json::Value`
/// expression. Numbers keep their literal, strings get escaped, bools/null
/// map to Value constructors, nested arrays/objects recurse. Anything else
/// (call, spread, computed) → None.
fn extract_json_scalar_code(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::NumericLiteral(n) => {
            let v = n.value;
            let lit = if v.fract() == 0.0 && v.is_finite() && v.abs() < 9_007_199_254_740_992.0 {
                format!("{}", v as i64)
            } else {
                format!("{}", v)
            };
            Some(format!("serde_json::Value::from({})", lit))
        }
        Expression::StringLiteral(s) => Some(format!(
            "serde_json::Value::from({})",
            rust_string_lit_simple(s.value.as_str())
        )),
        Expression::BooleanLiteral(b) => Some(format!("serde_json::Value::from({})", b.value)),
        Expression::NullLiteral(_) => Some("serde_json::Value::Null".to_string()),
        Expression::ArrayExpression(arr) => arr_json_code(arr),
        Expression::ObjectExpression(obj) => obj_json_code(obj),
        _ => None,
    }
}

/// Same extraction over an array element (oxc INHERIT quirk:
/// `ArrayExpressionElement` re-exports `Expression` variants directly).
fn extract_json_scalar_code_el(el: &ArrayExpressionElement<'_>) -> Option<String> {
    match el {
        ArrayExpressionElement::Elision(_) => Some("serde_json::Value::Null".to_string()),
        ArrayExpressionElement::SpreadElement(_) => None,
        ArrayExpressionElement::NumericLiteral(n) => {
            let v = n.value;
            let lit = if v.fract() == 0.0 && v.is_finite() && v.abs() < 9_007_199_254_740_992.0 {
                format!("{}", v as i64)
            } else {
                format!("{}", v)
            };
            Some(format!("serde_json::Value::from({})", lit))
        }
        ArrayExpressionElement::StringLiteral(s) => Some(format!(
            "serde_json::Value::from({})",
            rust_string_lit_simple(s.value.as_str())
        )),
        ArrayExpressionElement::BooleanLiteral(b) => {
            Some(format!("serde_json::Value::from({})", b.value))
        }
        ArrayExpressionElement::NullLiteral(_) => Some("serde_json::Value::Null".to_string()),
        ArrayExpressionElement::ArrayExpression(arr) => arr_json_code(arr),
        ArrayExpressionElement::ObjectExpression(obj) => obj_json_code(obj),
        _ => None,
    }
}

fn arr_json_code(arr: &ArrayExpression<'_>) -> Option<String> {
    let mut parts = Vec::new();
    for el in &arr.elements {
        parts.push(extract_json_scalar_code_el(el)?);
    }
    Some(format!(
        "serde_json::Value::Array(vec![{}])",
        parts.join(", ")
    ))
}

fn obj_json_code(obj: &ObjectExpression<'_>) -> Option<String> {
    let mut parts = Vec::new();
    for prop in &obj.properties {
        let ObjectPropertyKind::ObjectProperty(p) = prop else {
            return None; // spread property — bail
        };
        if p.kind != PropertyKind::Init || p.method || p.computed {
            return None;
        }
        let key = match &p.key {
            PropertyKey::StaticIdentifier(id) => Some(rust_string_lit_simple(id.name.as_str())),
            PropertyKey::PrivateIdentifier(_) => None,
            _ => match &p.key {
                PropertyKey::StringLiteral(s) => Some(rust_string_lit_simple(s.value.as_str())),
                PropertyKey::NumericLiteral(n) => {
                    // Object keys are strings — stringify numeric keys.
                    Some(format!("\"{}\"", n.value))
                }
                _ => None,
            },
        }?;
        let value = extract_json_scalar_code(&p.value)?;
        parts.push(format!("({}, {})", key, value));
    }
    Some(format!("o([{}])", parts.join(", ")))
}

/// All-string array → typed `Vec<String>` (str_arr); any other pure-literal
/// array → `json!` Value code. Spreads/holes in the non-string path: holes
/// serialize as null, spreads bail (None).
///
/// An all-REGEX array (`const PATTERNS = [/^x/, /^y/]`, control_repeat_ydsource
/// task-164) also lowers to str_arr: the Rust carrying convention for a
/// RegExp is its pattern-source String (the same convention as
/// `let re = /x/` locals — see `rust_translator::expr::regex::pattern_arg`),
/// so `.some(re => re.test(s))` iterates `&String` and `regex::test`
/// compiles. A regex WITH flags (i/m/s/u/y…) cannot lower to a bare
/// pattern String without losing flag semantics — those mixed/flagged
/// shapes stay non-literal (fail-closed downstream).
fn extract_arr_literal(arr: &ArrayExpression<'_>) -> Option<ConstLiteral> {
    use oxc::ast::ast::RegExpFlags;
    let mut all_str = true;
    let mut all_regex = true;
    let mut strs: Vec<String> = Vec::new();
    for el in &arr.elements {
        match el {
            ArrayExpressionElement::StringLiteral(s) => {
                all_regex = false;
                strs.push(rust_string_lit_simple(s.value.as_str()));
            }
            ArrayExpressionElement::RegExpLiteral(l) if l.regex.flags == RegExpFlags::empty() => {
                all_str = false;
                strs.push(rust_string_lit_simple(l.regex.pattern.text.as_str()));
            }
            _ => {
                all_str = false;
                all_regex = false;
            }
        }
    }
    if all_str || (all_regex && !strs.is_empty()) {
        // An EMPTY array is vacuously all-string but carries no element type
        // — `vec![]` alone cannot infer `String` at the use site (it lands in
        // `.iter().any(|s| ..)` where `s` stays ambiguous, E0282). Emit the
        // explicit annotation: `[]` builds an empty string list in JS, and
        // the only corpus uses are `.includes(x)` on such a const.
        if strs.is_empty() {
            return Some(ConstLiteral {
                kind: "str_arr".to_string(),
                code: "Vec::<String>::new()".to_string(),
            });
        }
        let parts: Vec<String> = strs.iter().map(|s| format!("{}.to_string()", s)).collect();
        return Some(ConstLiteral {
            kind: "str_arr".to_string(),
            code: format!("vec![{}]", parts.join(", ")),
        });
    }
    let inner = arr_json_code(arr)?;
    Some(ConstLiteral {
        kind: "json".to_string(),
        code: inner,
    })
}

fn extract_obj_literal(obj: &ObjectExpression<'_>) -> Option<ConstLiteral> {
    let inner = obj_json_code(obj)?;
    Some(ConstLiteral {
        kind: "json".to_string(),
        code: inner,
    })
}

/// Minimal Rust string literal escaper (handles common escapes).
fn rust_string_lit_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Module slug from a relative path:
///   js/sync.js        → sync
///   routes/104.js     → route104
///   routes/放弃处理.js  → route_<hash>  (non-ASCII stems get a stable hash)
///   func/create_sms.js → func_create_sms
pub fn module_slug(rel_path: &str) -> String {
    let path = std::path::Path::new(rel_path);
    let dir = path.parent().and_then(|p| p.to_str()).unwrap_or("");
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    let slug = sanitize_slug(&stem);
    match dir {
        "js" => slug,
        // `route_` prefix already guarantees the ident doesn't start with a
        // digit, so the slug (a number, an ASCII ident, or a `m<hash>`) is a
        // legal tail as-is.
        "routes" => format!("route_{}", slug),
        "func" => format!("func_{}", slug),
        other => format!("{}_{}", sanitize_slug(other), slug),
    }
}

/// Keep only [A-Za-z0-9_]; hash the result into a stable ident when empty or
/// when the original contained non-ASCII characters.
fn sanitize_slug(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if cleaned.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        let mut hasher = DefaultHasher::new();
        s.hash(&mut hasher);
        format!("m{:x}", hasher.finish())
    } else {
        cleaned
    }
}

/// camelCase / PascalCase → snake_case (same convention as the translators).
pub fn snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let chars: Vec<char> = name.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c == '-' || *c == ' ' {
            out.push('_');
        } else if c.is_ascii_uppercase() {
            if i > 0
                && (chars[i - 1].is_ascii_lowercase()
                    || chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase()))
            {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else if *c == '.' {
            out.push('_');
        } else {
            out.push(*c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_module_slug() {
        assert_eq!(module_slug("js/sync.js"), "sync");
        assert_eq!(module_slug("routes/104.js"), "route_104");
        assert_eq!(module_slug("routes/164.js"), "route_164");
        assert_eq!(module_slug("func/create_sms.js"), "func_create_sms");
        // Chinese stem → hashed slug (stable, non-empty).
        let s = module_slug("routes/放弃处理.js");
        assert!(s.starts_with("route_m"));
    }

    #[test]
    fn test_snake() {
        assert_eq!(snake("routeWarmHeart"), "route_warm_heart");
        assert_eq!(snake("diff"), "diff");
        assert_eq!(snake("DAY_MS"), "day_ms");
        assert_eq!(snake("searchAllCard"), "search_all_card");
    }

    #[test]
    fn alias_lookup_resolves_the_project_table() {
        // The alias table is project config; the mechanism is a plain lookup.
        let corpus = crate::config::CorpusConfig {
            root: "data".to_string(),
            translate_dirs: vec!["func".to_string(), "routes".to_string()],
            kinds: Vec::new(),
            aliases: vec![crate::config::ModuleAlias {
                alias: "MyPub".to_string(),
                path: "js/my.js".to_string(),
            }],
            func_kind: "Func".to_string(),
            other_prefix: "Js".to_string(),
            lib_files: Vec::new(),
            ..Default::default()
        };
        // The alias's parent dir is derived into the scan set.
        assert_eq!(corpus.scan_dirs(), ["func", "routes", "js"]);
        assert_eq!(
            corpus
                .aliases
                .iter()
                .find(|a| a.alias == "MyPub")
                .map(|a| a.path.as_str()),
            Some("js/my.js")
        );
    }
}
