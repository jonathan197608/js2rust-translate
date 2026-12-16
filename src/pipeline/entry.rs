// Pipeline entry points: translate_all_with_base, translate_all and the schema gap helper. Moved verbatim from pipeline.rs.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use crate::SchemaParser;
use crate::config::{TranslateConfig, TranslateReport};
use crate::js_parser::JsFileInfo;
use crate::projection::{Selection, SelectionParser};
use crate::rust_translator::{TranslateOutcome, translate_route_fn_with_entry};
use crate::schema_parser::Schema;

use super::*;

// ============================================================================
// translate_all — the full pipeline
// ============================================================================

/// Run the full pipeline: scan → gate → translate → generate.
///
/// `base_dir` is the directory against which all relative config paths
/// (corpus.root, schema.path, output.dir) are resolved.
///
/// Historical entry (no type gate): identical to the pre-M1 behaviour.
/// The type-gated driver paths use [`translate_all_with_infer_type`].
pub fn translate_all_with_base(
    cfg: &TranslateConfig,
    base_dir: &Path,
) -> Result<TranslateReport, String> {
    translate_all_with_infer_type(
        cfg,
        base_dir,
        &crate::type_gate::TypeGate::clean(crate::type_gate::InferMode::Loose),
    )
}

/// M1 type-gated pipeline: infer → gate → translate → generate.
///
/// The gate is now read from the inference artifact (`type_gate` section), so
/// the source of the drop list is a file, not a cross-crate hook. Its defect
/// list (unique fn names) drops defective helpers before translation — their
/// callers cascade-drop through the R2 dependency gate — and defective
/// entries directly. A Strict-mode gate with a non-empty list is expected to
/// be refused by the driver BEFORE this fn runs (the responsibility of the
/// callers); here a strict gate defensively fails fast as well, so no driver
/// path could ever translate half the corpus past a strict refusal.
pub fn translate_all_with_infer_type(
    cfg: &TranslateConfig,
    base_dir: &Path,
    gate: &crate::type_gate::TypeGate,
) -> Result<TranslateReport, String> {
    if gate.mode.is_strict() && !gate.defects.is_empty() {
        return Err(format!(
            "translate_all_with_infer_type: refused — {}",
            gate.strict_refusal()
        ));
    }
    crate::rule_hits::reset();
    let data_dir = cfg.resolve(base_dir, &cfg.corpus.root);
    // [corpus] restore_archive defaults to false (fail-closed presence
    // check); the legacy N50 zip restore only runs when opted in.
    if let Some(restored) = crate::corpus_archive::prepare_corpus(
        &data_dir,
        &cfg.corpus.root,
        cfg.corpus.restore_archive,
    )? {
        println!(
            "  corpus restore: {} files / {} bytes from {}",
            restored.files,
            restored.bytes,
            restored.zip.display()
        );
    }
    let output_dir = cfg.resolve(base_dir, &cfg.output.dir);
    fs::create_dir_all(&output_dir)
        .map_err(|e| format!("Failed to create output directory: {e}"))?;

    // 1. Load schema
    let (schema, symtab, js_files) = load_corpus_inputs(cfg, base_dir, &data_dir)?;

    // 3. Run gate checks (P5d: diagnostic only — the gate no longer routes
    //    files; every corpus file takes the same Rust path below).
    //    Projection struct availability is decided by ground-truth projection
    //    (can the file's `const fields` expand to a non-empty struct tree?),
    //    not by the gate verdict — so gate-fail files whose fields still
    //    project cleanly can reach the Rust tier, and files with dynamic /
    //    non-static fields stay struct_name=None as before.
    let (
        all_files,
        file_content,
        gate_verdict,
        projection_files,
        projection_set,
        gate_pass_count,
        gate_fail_count,
    ) = gate_scan_corpus(cfg, &data_dir, &schema, &symtab, &js_files);

    // Install the project's host knowledge base (host_fns + awaited-call
    // semantics + decls) and read its Host trait surface. The install is
    // process-wide: the translator queries (`is_host_fn`, `awaited_host_call`,
    // `host_fn_arities`) all read it.
    // M2b: the primitive rows are DERIVED from the declaration file's
    // `@function` blocks, so its text is the install input.
    let host_fns = install_host_layer(cfg, base_dir);

    // B1 lib layer: translate `[corpus] lib_files` BEFORE route bodies
    // translate — the call-site prefix (`js::<mod>::` vs `fallback::`) is
    // decided by which lib fns made it through, and route emission happens
    // after this point. The modules are WRITTEN later (write_lib_modules,
    // once the gen.rs item set is known), only translated here; the
    // translated-lib registry is installed inside `translate_lib_layer`.
    let lib_modules = translate_lib_layer(cfg, &data_dir, base_dir, &schema, &symtab, gate);

    // 3.5 Translate every gate-passing route through the Rust translator.
    let mut translated_bodies: HashMap<String, String> = HashMap::new();
    let mut translate_failures: Vec<(String, String)> = Vec::new();
    // fn_stats: per-file Rust-tier entry failure — (category, feature, detail).
    let mut entry_fail_map: HashMap<String, (String, String, String)> = HashMap::new();
    // Files the Rust tier could not translate (dropped from dispatch, §13).
    let mut untranslated_files: Vec<(String, String)> = Vec::new();

    // The legacy script-output dir (`rhai/`) is removed and never recreated:
    // every script tier is retired, so no script containers are emitted.
    let legacy_script_dir = output_dir.join("rhai");
    if Path::new(&legacy_script_dir).exists() {
        fs::remove_dir_all(&legacy_script_dir).expect("Failed to clean legacy script output dir");
    }

    // P5a pass 1: try to Rust-translate every non-entry helper of every
    // corpus file (gate-pass and gate-fail). Helpers that translate become
    // same-tier direct-call targets (fn_lookup.rust_fn) for their file's
    // entry — no by-name `Host::run_fn_dyn` lookup, no engine. A helper that
    // fails to translate has no Rust form, so every entry that transitively
    // needs it fails the helper gate (R2) and is dropped from the dispatch
    // table with it.
    let (
        mut rust_helpers,
        inlined_helpers,
        mut rust_helper_code,
        mut rust_helper_locs,
        mut helper_captures,
        mut helper_writebacks,
        mut helper_fail_map,
    ) = translate_helper_passes(cfg, &data_dir, &schema, &symtab, &all_files, gate);

    // 3.5 Uniform translation (P5d): every corpus file takes the same path
    // (Rust entry only). Projection struct availability is decided
    // by ground-truth projection (projection_set), not by the gate verdict,
    // so gate-fail files whose `const fields` still project cleanly can reach
    // the Rust tier. final_tier records each file's outcome for the report.
    let mut final_tier: HashMap<String, &'static str> = HashMap::new();

    // R2 policy gate (helper gate policy): only attempt the Rust tier when the
    // entry's transitive helper closure is fully Rust-translated and the
    // entry writes no mutable globals. Gate-blocked files skip the Rust
    // attempt entirely and are dropped from the dispatch table with the
    // policy reason recorded as the entry's failure attribution (there is no
    // whole-file fallback).
    let corpus_rel_paths: Vec<String> = all_files.iter().map(|f| f.rel_path.clone()).collect();
    // Decision-14 purity audit: rel_path -> full list of symbols without a
    // Rust translation blocking the Rust tier for that entry (see purity
    // report below).
    let mut purity_audit: HashMap<String, Vec<String>> = HashMap::new();

    // Batch 10 guard: a CAPTURING helper's Rust form takes its entry-scope
    // captures as TRAILING args, and those are appended only at same-tier
    // direct-call sites (`append_capture_args`). The helper's body is emitted
    // only inside its own file's handler module (`append_local_helpers` runs
    // for translated files only), so once that file falls out of the Rust
    // tier the body is never emitted and no call site can supply the tail
    // args. Demote such helpers out of `rust_helpers` and re-run the tier
    // pass (bounded rounds) so neither the fn-tier report nor the by-name
    // dispatcher claims a helper that cannot be called.
    let mut guard_round = 0usize;

    loop {
        if guard_round > 0 {
            translated_bodies.clear();
            translate_failures.clear();
            entry_fail_map.clear();
            untranslated_files.clear();
            purity_audit.clear();
            final_tier.clear();
        }
        for file in &all_files {
            let Some(content) = file_content.get(&file.rel_path) else {
                continue;
            };
            let is_func = cfg.corpus.is_func(&file.rel_path);
            let fn_name = file.entry_fn_name.clone();
            let struct_name = if projection_set.contains(&file.rel_path) {
                Some(file.struct_name.clone())
            } else {
                None
            };
            // Route files: entry `route(code[, extra])` -> Result<the route
            // struct, String>.
            // Func files: entry `main(req)` -> Result<serde_json::Value, String>.
            // (Before the func branch existed, func files were attempted with the
            // route entry name and ALL of them failed with no_route_function.)
            let outcome = if let Some(reason) = gate.reason_for(&fn_name) {
                // M1 type gate: the entry itself carries inference defects.
                // Same drop shape as any other Rust-tier failure — the file
                // leaves the dispatch table with the defect as its reason,
                // so the fn-tier report and the WARNING block name it.
                TranslateOutcome::Failed(
                    crate::rust_translator::error::TranslateError::unsupported(
                        "type_defect",
                        reason,
                    ),
                )
            } else if let Err((why, missing)) = crate::fn_stats::entry_gate_detail(
                &symtab,
                &rust_helpers,
                &inlined_helpers,
                &file.rel_path,
                &corpus_rel_paths,
            ) {
                purity_audit.insert(file.rel_path.clone(), missing);
                TranslateOutcome::Failed(
                    crate::rust_translator::error::TranslateError::unsupported(
                        "dependency_gate",
                        why,
                    ),
                )
            } else if is_func {
                crate::rust_translator::translate_func_fn(
                    &file.rel_path,
                    content,
                    Some(&schema),
                    Some(&symtab),
                    &cfg.entry.func_name,
                    Some(&rust_helpers),
                    Some(&helper_captures),
                    Some(&helper_writebacks),
                    cfg.emission.js_error_channel,
                )
            } else {
                // S2 gray-release: this route's `[typed_entries]` spec, when
                // the config names it (keyed by the entry's unique fn name).
                let typed = cfg.typed_entries.get(fn_name.as_str());
                translate_route_fn_with_entry(
                    &file.rel_path,
                    content,
                    struct_name.as_deref(),
                    Some(&schema),
                    &cfg.entry.route_name,
                    Some(&symtab),
                    Some(&rust_helpers),
                    Some(&helper_captures),
                    Some(&helper_writebacks),
                    typed,
                    cfg.emission.js_error_channel,
                )
            };
            match outcome {
                TranslateOutcome::Translated(code) => {
                    // P5a: append this file's Rust-translated helpers to the same
                    // handler module — direct callees live next to their caller.
                    let mut full = code;
                    append_local_helpers(&mut full, &file.rel_path, &symtab, &rust_helper_code);
                    translated_bodies.insert(fn_name.clone(), full);
                    final_tier.insert(file.rel_path.clone(), "rust");
                }
                TranslateOutcome::Failed(e) => {
                    entry_fail_map.insert(
                        file.rel_path.clone(),
                        (
                            e.category().to_string(),
                            e.feature_name().to_string(),
                            e.to_string(),
                        ),
                    );
                    translate_failures.push((file.rel_path.clone(), e.to_string()));
                    // A file the Rust tier cannot translate is dropped from
                    // the dispatch table (reported as a WARNING below): no
                    // whole-file fallback, no helper carrier, no cross-tier
                    // hop.
                    untranslated_files.push((file.rel_path.clone(), e.to_string()));
                    final_tier.insert(file.rel_path.clone(), "none");
                }
            }
        }

        // Guard pass: demote capturing helpers whose own entry stayed
        // non-Rust, then re-run the whole tier pass with the reduced
        // rust_helpers set.
        let violated: Vec<String> = rust_helper_locs
            .iter()
            .filter(|(unique, rel)| {
                helper_captures.contains_key(*unique) && final_tier.get(*rel) != Some(&"rust")
            })
            .map(|(unique, _)| unique.clone())
            .collect();
        if violated.is_empty() || guard_round >= 8 {
            break;
        }
        // Debuggability: the demotion loop clears `entry_fail_map`, so the
        // final report names the demoted helper instead of the entry's real
        // first-round failure. Dump round-0 failures to stderr on demand.
        if std::env::var("JS2RUST_GUARD_DEBUG").is_ok() && guard_round == 0 {
            for (rel, reason) in &translate_failures {
                eprintln!("ENTRY ROUND0 FAIL {}: {}", rel, reason);
            }
        }
        for v in &violated {
            rust_helpers.remove(v);
            rust_helper_code.remove(v);
            rust_helper_locs.remove(v);
            helper_captures.remove(v);
            // Batch3: the demoted helper is no longer a direct-call target —
            // drop its write-back entry with the rest (its callers dispatch
            // by name and its body was never emitted).
            helper_writebacks.remove(v);
            helper_fail_map.insert(
                v.clone(),
                (
                    "guard".to_string(),
                    "helper_free_ident".to_string(),
                    "capturing helper demoted from the Rust tier: its own file's entry stayed non-Rust"
                        .to_string(),
                ),
            );
        }
        guard_round += 1;
    }

    // (3.6 merged into 3.5 above — the gate no longer partitions files into
    // separate code paths.)

    // 3.65 — L3 deferred expression units (§13.2 R3').
    //
    // 3.7 — files the Rust tier could not translate are DROPPED from the
    // dispatch table: with no script backend there is nothing behind them. Each one is reported as a warning so the gap
    // stays visible; the upstream caller receives an explicit "route not
    // compiled" error instead of executing raw JS.
    let untranslated: Vec<&(String, String)> = untranslated_files
        .iter()
        .filter(|(rel_path, _)| cfg.corpus.kind_of(rel_path).is_some())
        .collect();
    if !untranslated.is_empty() {
        println!(
            "  WARNING: {} file(s) could not be translated to Rust and are NOT compiled:",
            untranslated.len()
        );
        for (rel_path, reason) in &untranslated {
            println!("    WARNING: {} dropped — {}", rel_path, reason);
        }
    }

    // 3.9 Helper-dispatch coverage (no script backend) — HARD GATE.
    // The Rust tier emits `host.run_fn_dyn("<unique>", ...)` where it calls a
    // helper it did not inline into its own module. There is no Rhai backend
    // behind that call any more: it resolves ONLY through the generated Rust
    // dispatch table (`has_rust_helper` / `run_rust_fn`). A target outside that
    // table has no implementation at all, so emitting the caller would compile
    // fine and then fail on the first request ("unknown function" at runtime).
    // Drop such bodies instead, iterated to a fixed point: removing a helper
    // can strand the entries that call it.
    enforce_dispatch_coverage(
        &all_files,
        &rust_helper_locs,
        &mut translated_bodies,
        &mut final_tier,
        &mut entry_fail_map,
        &mut untranslated_files,
    );

    // 3.75 Function-level translation stats (per-fn tier records).
    let fn_stats_report = write_fn_stats_report(
        &symtab,
        &all_files,
        &final_tier,
        &entry_fail_map,
        &rust_helpers,
        &inlined_helpers,
        &helper_fail_map,
        &output_dir,
    );

    // 3.76b Rule-hit report (batch 3 / D-6): per-rule fire counts and the
    // zero-hit evaluation list, beside the fn-tier report in `.temp/`.
    crate::pipeline::write_rule_hits_report(&output_dir);

    // 3.8 Diagnostic report (P5d): the gate no longer routes files — report
    // how its verdicts correlate with the final tier outcomes, plus the
    // failed-rule frequency across gate-fail files. This is the gate's only
    // remaining role.
    print_gate_diagnostic(&final_tier, &gate_verdict);

    // 7.6 runtime.rs: the Rhai expression tier is retired — the generated
    // file only carries the NoopHost stub the probe suites use.
    let noop = crate::host_table::gen_host_noop_impl(host_fns, &cfg.route_struct.name);
    // The route struct is imported ONLY when the stub's signatures actually
    // name it (a host fn returning Route) — an unconditional import was
    // rustc unused_imports on the generated output whenever no primitive
    // host method returns the struct.
    let struct_import = if noop.contains(&cfg.route_struct.name) {
        format!("use super::{{Host, {}}};", cfg.route_struct.name)
    } else {
        "use super::Host;".to_string()
    };
    let runtime_code = format!(
        "// runtime.rs — AUTO-GENERATED.\n\
         // The Rhai expression tier is retired; this file only carries the\n\
         // NoopHost stub used by the probe suites.\n\
         {}\n\n{}\n",
        struct_import, noop,
    );
    let runtime_path = output_dir.join("runtime.rs");
    fs::write(&runtime_path, &runtime_code).expect("Failed to write runtime.rs");
    println!(
        "Generated runtime.rs: {:.1} KB (NoopHost stub)",
        runtime_code.len() as f64 / 1024.0
    );

    // 4. Generate types.rs
    let types_code = generate_types(&projection_files, &schema);
    // P3-3a: append the boundary struct definitions (S rows) — the same
    // shared writer the stage-0 `write_projection_types` uses. Without this
    // the main-flow generate_types would overwrite the stage-0 file and drop
    // the boundary section (stage-2 overwrite bug).
    let types_code = append_boundary_structs(cfg, types_code, base_dir)?;
    let types_path = output_dir.join(&cfg.output.types_file);
    // S3a: write only on change — an identical regeneration leaves the
    // mtime alone (a no-drift build must not recompile the crate).
    super::write_if_changed(&types_path, &types_code).expect("Failed to write types.rs");
    let types_structs = types_code.matches("pub struct ").count();
    println!(
        "Generated types.rs: {:.1} KB, {} structs",
        types_code.len() as f64 / 1024.0,
        types_structs
    );

    // 5. Generate dispatch.rs
    // P5d: with the uniform loop, every corpus file appears at most once;
    // translated_files is simply the subset that got a handler body.
    let translated_files: Vec<PassingFile> = all_files
        .iter()
        .filter(|f| translated_bodies.contains_key(&f.entry_fn_name))
        .cloned()
        .collect();
    let dispatch_code = generate_dispatch(&cfg.corpus, &translated_files);
    let dispatch_path = output_dir.join(&cfg.output.dispatch_file);
    fs::write(&dispatch_path, &dispatch_code).expect("Failed to write dispatch.rs");
    let route_count = translated_files
        .iter()
        .filter(|f| cfg.corpus.is_route(&f.rel_path))
        .count();
    let func_count_total = translated_files
        .iter()
        .filter(|f| cfg.corpus.is_func(&f.rel_path))
        .count();
    println!(
        "Generated dispatch.rs: {:.1} KB, {} routes + {} func handlers (translated only)",
        dispatch_code.len() as f64 / 1024.0,
        route_count,
        func_count_total
    );

    // C1: parse the handwritten handlers.rs pub items once so gen.rs can
    // re-export them explicitly (no glob) and per-source modules can import
    // them by name.
    // C1/M2: the handwritten handlers.rs pub items + the items gen.rs
    // exposes (parsed back from the emitted text) drive the explicit
    // per-file import lists of the generated handler modules.
    let handlers_defs = parse_pub_item_names(&output_dir.join("handlers.rs"));

    // 7. Generate gen.rs
    // Stranded-helper dispatch list: helpers translated to Rust whose file
    // also got a handler body (helpers live in the same per-source module as
    // their entry). unique_name -> module qualifier, used by gen.rs to route
    // `Host::run_fn_dyn` calls to Rust helpers directly (the translation work
    // already exists — this is pure wiring). Helpers whose file produced no
    // body are excluded: nothing emits them.
    let mut rust_helper_dispatch: Vec<(String, String)> = Vec::new();
    for (unique, rel) in &rust_helper_locs {
        if let Some(f) = translated_files.iter().find(|f| &f.rel_path == rel) {
            let module = cfg.corpus.module_of(rel).unwrap_or("routes");
            rust_helper_dispatch.push((unique.clone(), format!("{}::{}", module, f.entry_fn_name)));
        }
    }
    rust_helper_dispatch.sort();
    // B1 lib layer: translated ABOVE (before route bodies) so the
    // translated-lib registry drives the call-site prefixes; the modules
    // are WRITTEN here, once the gen.rs item set is known (their import
    // headers come from it).
    let gen_code = generate_gen_rs(
        &cfg.corpus,
        cfg.host.call_mappings.iter().any(|m| m.kind == "lib"),
        output_dir
            .parent()
            .map(|p| p.join("fallback.rs").is_file())
            .unwrap_or(false),
        !cfg.corpus.lib_files.is_empty(),
        &cfg.route_struct,
        host_fns,
        &translated_files,
        &translated_bodies,
        &rust_helper_dispatch,
        &handlers_defs,
        cfg.emission.js_error_channel,
    );
    // C1/M2: the top-level items gen.rs exposes (corpus constants included).
    let gen_items = collect_top_level_items(&gen_code);
    let gen_path = output_dir.join(&cfg.output.gen_file);
    fs::write(&gen_path, &gen_code).expect("Failed to write gen.rs");
    println!(
        "Generated gen.rs: {:.1} KB (handlers in per-source modules)",
        gen_code.len() as f64 / 1024.0
    );

    // 7. Generate per-source route modules — explicit imports (M2) need
    //    the gen.rs item set computed above.
    // P3-3a: bodies that name a boundary struct (S row) import it from
    // types.rs directly. P3-3c-2: the transport P/R names ride the same
    // list (turbofish positions name them just the same).
    let boundary_imports = boundary_import_names(cfg);
    let _module_count = generate_route_modules(
        &translated_files,
        &translated_bodies,
        output_dir.to_str().unwrap_or(""),
        &handlers_defs,
        &gen_items,
        &boundary_imports,
        &cfg.route_struct.name,
    );
    let _lib_module_count = write_lib_modules(
        &lib_modules,
        output_dir.to_str().unwrap_or(""),
        &handlers_defs,
        &gen_items,
        &boundary_imports,
        &cfg.route_struct.name,
    );

    // 7.5 Generate manifest.json (P-A2): the stable contract between the
    // offline codegen and the js2rust-bridge-macro `bridge!` wiring macro.
    // The macro reads it at expansion time for validation and re-emits it
    // as an include_bytes! sentinel so rustc rebuilds when codegen reruns.
    let manifest_path = write_manifest_json(
        cfg,
        &output_dir,
        &schema,
        &translated_files,
        &final_tier,
        &fn_stats_report,
    );

    // 7.5b Decision-14 purity audit report: which entries are blocked from
    // the Rust tier by helper dependencies that have no Rust translation,
    // with the FULL blocker list per entry and a corpus-wide blocker
    // frequency table (the ranked input for the next helper-translation
    // batch).
    write_purity_audit_report(&purity_audit, &helper_fail_map, &output_dir);

    // 8. Schema gaps
    let mut all_unknown: HashSet<(String, String)> = HashSet::new();
    for (rel_path, content) in &projection_files {
        let info = JsFileInfo::parse(rel_path, content);
        for (_line, fields_str) in &info.fields_declarations {
            let selections = SelectionParser::parse(fields_str);
            let unknowns = find_unknown_fields(&selections, "Event", &schema);
            for (parent, field) in unknowns {
                all_unknown.insert((parent, field));
            }
        }
    }
    let mut schema_gaps: Vec<(String, String)> = all_unknown.iter().cloned().collect();
    schema_gaps.sort();
    if !schema_gaps.is_empty() {
        println!("\n=== Schema Gaps ===");
        for (parent, field) in &schema_gaps {
            println!("  {}.{}", parent, field);
        }
    }

    // 9. S5/M4: rustfmt post-pass — normalize the formatting of every
    // generated .rs file (bodies are string-concatenated with ad-hoc
    // indentation). Non-fatal: a missing rustfmt binary only prints a note.
    //
    // M4 originally left the quote/prettyplease framework products
    // (gen.rs, dispatch.rs, runtime.rs) alone, on the theory that
    // prettyplease owned their layout. The corpus project now has a
    // `src/lib.rs` crate root (so the IDE can follow the generated module
    // tree), which puts those files inside a cargo target — and
    // `cargo fmt --all` then rewrites them, fighting prettyplease on every
    // gate run. They are formatted here as well, so codegen output and
    // `cargo fmt --all` agree byte for byte.
    rustfmt_post_pass(cfg, &output_dir);

    // Build report
    let generated_files = vec![
        types_path.to_string_lossy().to_string(),
        dispatch_path.to_string_lossy().to_string(),
        gen_path.to_string_lossy().to_string(),
        runtime_path.to_string_lossy().to_string(),
        manifest_path.to_string_lossy().to_string(),
    ];

    Ok(TranslateReport {
        total_js_files: js_files.len(),
        gate_pass: gate_pass_count,
        gate_fail: gate_fail_count,
        rust_translated: translated_bodies.len(),
        untranslated: untranslated_files.len(),
        types_structs,
        dispatch_routes: route_count,
        dispatch_funcs: func_count_total,
        generated_files,
        schema_gaps,
        rule_hits: crate::rule_hits::snapshot(),
    })
}

/// Run `translate_all` using the current working directory as the base.
pub fn translate_all(cfg: &TranslateConfig) -> Result<TranslateReport, String> {
    let base = std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());
    translate_all_with_base(cfg, &base)
}

// ============================================================================
// Schema gap helper
// ============================================================================

fn find_unknown_fields(
    selections: &[Selection],
    parent_type: &str,
    schema: &Schema,
) -> Vec<(String, String)> {
    let mut unknowns = Vec::new();
    for sel in selections {
        if let Some(field) = SchemaParser::lookup_field(schema, parent_type, &sel.name) {
            if let Some(ref subs) = sel.sub_selection {
                let mut sub = find_unknown_fields(subs, &field.base_type, schema);
                unknowns.append(&mut sub);
            }
        } else {
            unknowns.push((parent_type.to_string(), sel.name.clone()));
        }
    }
    unknowns
}
