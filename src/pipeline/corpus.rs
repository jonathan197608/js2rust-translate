// Corpus phases: load, gate scan, host install and the helper translate passes (plus the combinator-name scan). Moved verbatim from pipeline.rs.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

use crate::SchemaParser;
use crate::config::FileKind;
use crate::config::TranslateConfig;
use crate::gate::GateChecker;
use crate::host_table::install_from_config;
use crate::js_parser::JsFileInfo;
use crate::projection::{SelectionParser, sanitize_struct_name};
use crate::rust_translator::TranslateOutcome;
use crate::schema_parser::Schema;

use super::*;

/// Translate every top-level function of every `[corpus] lib_files` source.
///
/// Unlike entries there is no gate and no file-level verdict: each function is
/// its own unit, so one unsupported construct costs exactly one function. A
/// fn that fails is UNAVAILABLE (N16 fail-closed): its call sites gate out
/// via [`crate::host_table::is_untranslated_lib_callee`] and sibling lib fns
/// that call it are demoted by the cascade below — there is no handwritten
/// fallback module anymore.
/// N19: the JS names of the thunk COMBINATORS declared in a source file.
///
/// A combinator's body calls a thunk parameter, so it has no Rust spelling;
/// the helper pass skips it and the call sites fold the call instead.
fn combinator_js_names_of(content: &str) -> HashSet<String> {
    use oxc::allocator::Allocator;
    use oxc::parser::Parser;
    use oxc::span::SourceType;
    let allocator = Allocator::default();
    let source_type = SourceType::from_path("probe.js").unwrap_or_default();
    let ret = Parser::new(&allocator, content, source_type).parse();
    if !ret.diagnostics.is_empty() {
        return HashSet::new();
    }
    crate::rust_translator::nested_fn::scan_thunk_combinators(&ret.program)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// pub: integration tests (p33c_transport) rebuild the real (schema,
/// symbol table, files) triple so a lib-body translation that shadows a
/// same-file helper (`graphql` in js/async.js) resolves exactly as the
/// driver resolves it.
pub fn load_corpus_inputs(
    cfg: &TranslateConfig,
    base_dir: &Path,
    data_dir: &Path,
) -> Result<
    (
        Schema,
        crate::symbol_table::SymbolTable,
        Vec<std::path::PathBuf>,
    ),
    String,
> {
    let schema_path = cfg.resolve(base_dir, &cfg.schema.path);
    let schema_content = fs::read_to_string(&schema_path)
        .map_err(|e| format!("Failed to read schema at {}: {}", schema_path.display(), e))?;
    let schema = SchemaParser::parse(&schema_content);
    println!("Loaded schema with {} types", schema.types.len());

    // Build the global symbol table for function-granularity translation (P1b).
    let symtab = crate::symbol_table::build(&cfg.corpus, &data_dir.to_string_lossy());
    println!(
        "Built symbol table: {} fns, {} consts, {} classes, {} imports",
        symtab.fns.len(),
        symtab.consts.len(),
        symtab.classes.len(),
        symtab.files.iter().map(|f| f.imports.len()).sum::<usize>()
    );

    // 2. Collect all JS files (translate dirs + host-lib dirs)
    let scan_dirs = cfg.corpus.scan_dirs();
    let mut js_files: Vec<std::path::PathBuf> = Vec::new();
    for sub in scan_dirs {
        let dir = data_dir.join(sub);
        if !Path::new(&dir).exists() {
            continue;
        }
        for entry in WalkDir::new(&dir)
            .follow_links(true) // corpus subdirs may be symlinks to a live tree
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if entry.file_type().is_file()
                && entry.path().extension().is_some_and(|ext| ext == "js")
            {
                js_files.push(entry.path().to_path_buf());
            }
        }
    }
    js_files.sort();
    println!("Found {} JS files total", js_files.len());
    Ok((schema, symtab, js_files))
}

#[allow(clippy::type_complexity)]
pub(in crate::pipeline) fn gate_scan_corpus(
    cfg: &TranslateConfig,
    data_dir: &Path,
    schema: &Schema,
    symtab: &crate::symbol_table::SymbolTable,
    js_files: &[std::path::PathBuf],
) -> (
    Vec<PassingFile>,
    HashMap<String, String>,
    HashMap<String, (bool, Vec<String>)>,
    Vec<(String, String)>,
    HashSet<String>,
    usize,
    usize,
) {
    let checker = GateChecker::with_config(cfg.gate.clone());
    let mut all_files: Vec<PassingFile> = Vec::new();
    let mut file_content: HashMap<String, String> = HashMap::new();
    let mut gate_verdict: HashMap<String, (bool, Vec<String>)> = HashMap::new();
    // Files whose `const fields` produce a non-empty projection tree —
    // the ground-truth arbiter for struct_name availability.
    let mut projection_files: Vec<(String, String)> = Vec::new();
    let mut projection_set: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut gate_pass_count = 0usize;
    let mut gate_fail_count = 0usize;

    for file_path in js_files {
        let content = match fs::read_to_string(file_path) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let rel_path = file_path
            .strip_prefix(data_dir)
            .unwrap_or(file_path)
            .to_string_lossy()
            .to_string()
            .replace('\\', "/");

        // Host-lib dirs (js/) are scanned but never gate-checked/translated.
        if cfg.corpus.kind_of(&rel_path).is_none() {
            continue;
        }

        let info = JsFileInfo::parse(&rel_path, &content);
        let result = checker.check_file(&info);
        let has_fields = !info.fields_declarations.is_empty();

        // P5d: projection availability = can we expand at least one fields
        // declaration into a non-empty struct tree? This replaces the
        // gate's G1/G2 verdict as the struct-availability arbiter.
        let has_projection = has_fields
            && info.fields_declarations.iter().any(|(_, fs)| {
                let sels = SelectionParser::parse(fs);
                !sels.is_empty()
                    && !crate::projection::expand_selection(&sels, "Event", schema).is_empty()
            });

        let route_name = extract_route_name(&rel_path);
        let struct_name = sanitize_struct_name(&rel_path);
        let extra_params = extract_extra_params(&info);
        // Entry fn name: `{module}_{js_entry_fn}` (decision 5). The
        // symbol table carries the naming plan (P1.2).
        let entry_js_fn = if cfg.corpus.kind_of(&rel_path) == Some(FileKind::Func) {
            &cfg.entry.func_name
        } else {
            &cfg.entry.route_name
        };
        let entry_fn_name = symtab.entry_unique_name(&rel_path, entry_js_fn);
        all_files.push(PassingFile {
            rel_path: rel_path.clone(),
            route_name,
            struct_name: struct_name.clone(),
            has_fields,
            extra_params,
            entry_fn_name,
        });
        file_content.insert(rel_path.clone(), content.clone());
        gate_verdict.insert(
            rel_path.clone(),
            (result.passed, result.failed_rules.clone()),
        );
        if result.passed {
            gate_pass_count += 1;
        } else {
            gate_fail_count += 1;
        }
        if has_projection {
            projection_files.push((rel_path.clone(), content.clone()));
            projection_set.insert(rel_path.clone());
        }
    }

    println!(
        "Gate (diagnostic): {} pass / {} fail; {} files with a valid projection (of {} corpus files)",
        gate_pass_count,
        gate_fail_count,
        projection_files.len(),
        all_files.len()
    );
    (
        all_files,
        file_content,
        gate_verdict,
        projection_files,
        projection_set,
        gate_pass_count,
        gate_fail_count,
    )
}

/// pub: integration tests (p33a_smoke) reinstall the process-wide host
/// table before direct `translate_lib_fn` calls — without it every await
/// of a host fn fails as `await_expression_position`.
pub fn install_host_layer(
    cfg: &TranslateConfig,
    base_dir: &Path,
) -> &'static [crate::host_table::NativeFn] {
    let decl_text = cfg.decl_sources(base_dir).map(|s| s.join("\n")).ok();
    let host_fns =
        install_from_config(&cfg.host, &cfg.route_struct.name, decl_text.as_deref()).fns();
    // P3-3b: install the boundary field tables process-wide — call-site
    // consumption (`x?.field` on an `Option<S_..>` local) resolves field
    // types through them. Loaded from the SAME typing artifact the lib
    // layer reads (beside the config); a missing artifact installs
    // nothing and every boundary chain fails closed.
    if let Some(env) = crate::boundary_sig::load_struct_env(base_dir) {
        crate::boundary_sig::install_boundary_fields(&env);
    }

    // H7: the host surface is *declared* by the corpus (`js/rust.js`'s
    // `@function` blocks), not inferred from where a name is called. Report
    // both directions of disagreement: a declared name the trait lacks, and
    // a trait row the corpus never declared (the latter is the host-layer
    // inflation this design exists to remove).
    match cfg.host_declaration_mismatches(base_dir) {
        Err(e) => println!("Host declarations: {e}"),
        Ok(ms) if ms.is_empty() => {
            let n = cfg
                .declared_host_fns(base_dir)
                .map(|s| s.hosts.len())
                .unwrap_or(0);
            println!("Host declarations: {n} body-less @function names, table agrees");
        }
        Ok(ms) => {
            println!("Host declarations: {} mismatch(es)", ms.len());
            for m in &ms {
                println!("  - {}", m.describe());
            }
        }
    }
    // P2 (PLAN_init_jsdoc.md §7): JSDoc is a *type contract*, not just init
    // scaffolding — wherever a documented name also has a project table row,
    // the two must agree on arity, await semantics and parameter labels.
    match cfg.jsdoc_consistency_drifts(base_dir) {
        Err(e) => println!("JSDoc ⇄ table consistency: {e}"),
        Ok(drifts) if drifts.is_empty() => println!("JSDoc ⇄ table consistency: agree"),
        Ok(drifts) => {
            println!("JSDoc ⇄ table consistency: {} drift(s)", drifts.len());
            for d in &drifts {
                println!("  - {}", d.describe());
            }
        }
    }
    // `[runtime_globals]` + `[constants]` are project data too — install them
    // for the low-level translators, which take no config.
    crate::runtime_globals::install_from_config(cfg);
    // `[inline_libraries]` — the inline emitters (stmt.rs / expr.rs)
    // query it by JS name, also without config.
    crate::inline_libraries::install_from_config(cfg);
    // `[route_constructors]` + the `[route_struct]` domain constants — the
    // constructor ladder and the `delay_inline` literal read them by name.
    crate::route_ctors::install_from_config(cfg);
    // `[template_builder]` — the stateless template-builder class. Installed
    // as `Option`: an absent/incomplete section disables the lowering.
    crate::template_builder::install_from_config(cfg);
    // `[[corpus.kinds]]` — the struct-name prefix table `sanitize_struct_name`
    // reads without a config in hand.
    crate::corpus_kinds::install_from_config(&cfg.corpus);
    host_fns
}

#[allow(clippy::type_complexity)]
pub(in crate::pipeline) fn translate_helper_passes(
    cfg: &TranslateConfig,
    data_dir: &Path,
    schema: &Schema,
    symtab: &crate::symbol_table::SymbolTable,
    all_files: &[PassingFile],
    gate: &crate::type_gate::TypeGate,
) -> (
    HashMap<String, String>,
    HashSet<String>,
    HashMap<String, String>,
    HashMap<String, String>,
    HashMap<String, Vec<(String, crate::rust_translator::env::FreeKind)>>,
    HashMap<String, Vec<usize>>,
    HashMap<String, (String, String, String)>,
) {
    let mut rust_helpers: HashMap<String, String> = HashMap::new();
    // N19: helpers whose call sites are folded (thunk combinators) — they
    // have no Rust body, so the dependency gate must not call them missing.
    let mut inlined_helpers: HashSet<String> = HashSet::new();
    let mut rust_helper_code: HashMap<String, String> = HashMap::new();
    // Stranded-helper wiring: unique_name -> source rel_path, so the gen.rs
    // dispatch can route `Host::run_fn_dyn` calls to the Rust helper even
    // when the caller's own module does not inline it (helpers live in the
    // file's per-source module next to their entry).
    let mut rust_helper_locs: HashMap<String, String> = HashMap::new();
    // Batch 10 (cross-fn captures): unique_name -> [(js name, kind)] of the
    // entry-scope variables each TRANSLATED helper closes over. Entry call
    // sites append these (marshalled per kind) to the helper's `args`.
    let mut helper_captures: HashMap<String, Vec<(String, crate::rust_translator::env::FreeKind)>> =
        HashMap::new();
    // Batch3 write-through: unique_name -> JS param indexes the translated
    // helper mutates through member writes. Populated ONLY for helpers that
    // made it through translation (pass C) — the return-array contract and
    // the table stay in lockstep: an untranslated helper keeps the plain
    // Value return and stays off the list (its callers dispatch by name).
    let mut helper_writebacks: HashMap<String, Vec<usize>> = HashMap::new();
    let mut helper_fail_samples: Vec<String> = Vec::new();
    // fn_stats: every helper Rust-translation failure — (category, feature, detail).
    let mut helper_fail_map: HashMap<String, (String, String, String)> = HashMap::new();
    {
        use crate::rust_translator::env::FreeKind;

        let helper_files: Vec<&str> = all_files.iter().map(|f| f.rel_path.as_str()).collect();
        let mut helper_try = 0usize;
        let mut helper_ok_count = 0usize;

        // ---- Pass A: scan every non-entry helper for entry-scope captures.
        struct ScanEntry {
            direct: Vec<String>,
            bound: std::collections::HashSet<String>,
            kinds: HashMap<String, FreeKind>,
        }
        let mut scans: HashMap<String, ScanEntry> = HashMap::new();
        // Per-file: js helper name -> unique_name (for scan resolution).
        let mut file_content_by_rel: HashMap<String, String> = HashMap::new();
        for rel in &helper_files {
            if cfg.corpus.kind_of(rel).is_none() {
                continue;
            }
            let Some(file_entry) = symtab.file(rel) else {
                continue;
            };
            let Ok(content) = fs::read_to_string(data_dir.join(rel)) else {
                continue;
            };
            for &fidx in &file_entry.fn_indices {
                let fsym = &symtab.fns[fidx];
                if fsym.is_entry {
                    continue;
                }
                if let Ok(s) = crate::rust_translator::helper_capture_scan(
                    rel,
                    &content,
                    &fsym.js_name,
                    Some(symtab),
                ) {
                    scans.insert(
                        fsym.unique_name.clone(),
                        ScanEntry {
                            direct: s.direct,
                            bound: s.bound,
                            kinds: s.kinds,
                        },
                    );
                } // else: real translation (pass C) reports the error
            }
            file_content_by_rel.insert(rel.to_string(), content);
        }

        // ---- Pass B: fixed point
        // captures(H) = direct(H) ∪ ⋃ captures(callee) − bound(H).
        // Callee edges come from the symbol table (`callee_fns`, unique
        // names); only callees that are themselves scanned helpers extend
        // the set. Kinds: direct captures keep the scan's kind; forwarded
        // captures keep the callee's kind (definition-site agreement).
        let mut captures: HashMap<String, Vec<(String, FreeKind)>> = HashMap::new();
        for (unique, s) in &scans {
            captures.insert(
                unique.clone(),
                s.direct
                    .iter()
                    .map(|n| (n.clone(), s.kinds.get(n).copied().unwrap_or(FreeKind::Str)))
                    .collect(),
            );
        }
        loop {
            let mut changed = false;
            for (unique, s) in &scans {
                let Some(fsym) = symtab.fns.iter().find(|f| &f.unique_name == unique) else {
                    continue;
                };
                let mut cur = captures.get(unique).cloned().unwrap_or_default();
                for callee in &fsym.callee_fns {
                    let Some(callee_caps) = captures.get(callee) else {
                        continue;
                    };
                    for (n, k) in callee_caps {
                        if s.bound.contains(n) || cur.iter().any(|(m, _)| m == n) {
                            continue;
                        }
                        cur.push((n.clone(), *k));
                        changed = true;
                    }
                }
                cur.sort_by(|a, b| a.0.cmp(&b.0));
                captures.insert(unique.clone(), cur);
            }
            if !changed {
                break;
            }
        }

        // ---- Pass C: real translation with the capture list attached.
        // (Iterate `helper_files`, not the HashMap — iteration order must be
        // deterministic or the fail-sample report flips between runs.)
        for rel in &helper_files {
            let Some(content) = file_content_by_rel.get(*rel) else {
                continue;
            };
            let Some(file_entry) = symtab.file(rel) else {
                continue;
            };
            // N19: a thunk COMBINATOR helper is never materialised — its
            // body calls a thunk parameter, which has no Rust spelling;
            // the call sites fold the call into an `if` / `map` block
            // instead. Record it as INLINED so the dependency gate does
            // not name it as a missing helper.
            let combinator_names = combinator_js_names_of(content);
            for &fidx in &file_entry.fn_indices {
                let fsym = &symtab.fns[fidx];
                if fsym.is_entry {
                    continue;
                }
                if combinator_names.contains(fsym.js_name.as_str()) {
                    inlined_helpers.insert(fsym.unique_name.clone());
                    continue;
                }
                // M1 type gate: a helper carrying inference defects never
                // translates. Its callers then fail the R2 dependency gate
                // (entry_gate_detail names the missing helper) and are
                // dropped with it — the existing cascade mechanism, now
                // fed by the inference verdict as well.
                if let Some(reason) = gate.reason_for(&fsym.unique_name) {
                    helper_fail_map.insert(
                        fsym.unique_name.clone(),
                        (
                            "gate".to_string(),
                            "type_defect".to_string(),
                            reason.clone(),
                        ),
                    );
                    let cap = std::env::var("JS2RUST_P5A_SAMPLES")
                        .ok()
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(25);
                    if cap == 0 || helper_fail_samples.len() < cap {
                        helper_fail_samples.push(format!(
                            "  {}::{} — type gate: {}",
                            rel, fsym.js_name, reason
                        ));
                    }
                    continue;
                }
                helper_try += 1;
                let caps = captures.get(&fsym.unique_name).cloned().unwrap_or_default();
                match crate::rust_translator::translate_helper_fn(
                    rel,
                    content,
                    Some(schema),
                    Some(symtab),
                    &fsym.js_name,
                    &caps,
                    Some(&captures),
                    cfg.emission.js_error_channel,
                ) {
                    TranslateOutcome::Translated(code) => {
                        let rust_fn =
                            crate::rust_translator::helper_rust_fn_name(&fsym.unique_name);
                        rust_helpers.insert(fsym.unique_name.clone(), rust_fn);
                        rust_helper_code.insert(fsym.unique_name.clone(), code);
                        rust_helper_locs.insert(fsym.unique_name.clone(), rel.to_string());
                        // Batch3 write-through table: only TRANSLATED helpers
                        // enter it — the scan must agree with the suffix the
                        // translator mounted for the same fn.
                        if let Some(wbs) = crate::rust_translator::helper_writeback_scan(
                            rel,
                            content,
                            &fsym.js_name,
                        ) {
                            helper_writebacks.insert(fsym.unique_name.clone(), wbs);
                        }
                        if !caps.is_empty() {
                            helper_captures.insert(fsym.unique_name.clone(), caps);
                        }
                        helper_ok_count += 1;
                    }
                    TranslateOutcome::Failed(e) => {
                        if std::env::var("JS2RUST_HELPER_DEBUG").is_ok() {
                            eprintln!("HELPER FAIL {}: {}", fsym.unique_name, e);
                        }
                        helper_fail_map.insert(
                            fsym.unique_name.clone(),
                            (
                                e.category().to_string(),
                                e.feature_name().to_string(),
                                e.to_string(),
                            ),
                        );
                        // Sample cap is configurable so a triage run can see
                        // every failing helper (`JS2RUST_P5A_SAMPLES=0` = no
                        // cap), while the default keeps codegen output short.
                        let cap = std::env::var("JS2RUST_P5A_SAMPLES")
                            .ok()
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(25);
                        if cap == 0 || helper_fail_samples.len() < cap {
                            helper_fail_samples
                                .push(format!("  {}::{} — {:?}", rel, fsym.js_name, e));
                        }
                    }
                }
            }
        }
        println!(
            "P5a helpers: {} / {} Rust-translated (the rest gate out their callers); {} capture entries",
            helper_ok_count,
            helper_try,
            helper_captures.len()
        );
        for s in &helper_fail_samples {
            println!("{}", s);
        }
    }
    (
        rust_helpers,
        inlined_helpers,
        rust_helper_code,
        rust_helper_locs,
        helper_captures,
        helper_writebacks,
        helper_fail_map,
    )
}
