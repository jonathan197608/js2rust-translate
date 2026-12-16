//! pipeline.rs — the full translate_all pipeline.
//!
//! This module owns the orchestration behind the `js2rust codegen` CLI and a
//! corpus crate's `build.rs`:
//!
//!   1. load schema (SchemaParser)
//!   2. scan JS files (corpus dirs)
//!   3. gate-check every file (GateChecker)
//!   4. translate gate-passing files with the Rust static tier; a file that
//!      cannot be translated is dropped from the dispatch table (there is no
//!      script fallback)
//!   5. generate output: types.rs / dispatch.rs / per-source modules /
//!      gen.rs / runtime.rs
//!   6. return a TranslateReport
//!
//! The host-function knowledge base (Host trait surface, awaited-call
//! semantics and decls) is read from the project's `[host]`
//! config section and installed process-wide before translation starts — see
//! [`crate::host_table`].

mod codegen;
mod corpus;
mod entry;
mod gen_rs;
mod lib_layer;
mod meta;
mod report;
mod routes_gen;
mod rustfmt;
mod syn_scan;

use codegen::*;
use corpus::*;
use gen_rs::*;
use lib_layer::*;
use report::*;
use routes_gen::*;
use rustfmt::*;
use syn_scan::*;

pub use corpus::install_host_layer;
pub use corpus::load_corpus_inputs;
pub use entry::{translate_all, translate_all_with_base, translate_all_with_infer_type};
pub use lib_layer::{LibModule, translate_lib_layer};
pub use meta::{PassingFile, count_route_params, extract_extra_params, extract_route_name};

/// Write the projection layer (`src/gen/types.rs`) from the JS query
/// selections + schema alone.
///
/// This artifact is an INPUT to the stage-B inference (`engine::infer` seeds
/// its struct registry from it), so it must exist before `xtranslate infer`
/// runs. On a fresh checkout nothing has produced it yet, and an inference
/// that reads a missing file solves a degraded type graph — a cold build
/// would then differ from a warm one. Nothing here depends on translation or
/// inference, so writing it first is safe and keeps the artifact
/// deterministic.
pub fn write_projection_types(
    cfg: &crate::config::TranslateConfig,
    base_dir: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let data_dir = cfg.resolve(base_dir, &cfg.corpus.root);
    let (schema, symtab, js_files) = load_corpus_inputs(cfg, base_dir, &data_dir)?;
    let (_files, _content, _verdict, projection_files, _set, _pass, _fail) =
        gate_scan_corpus(cfg, &data_dir, &schema, &symtab, &js_files);
    let code = generate_types(&projection_files, &schema);
    // S3a (F-1 fix): this pre-translation stage runs with an EMPTY
    // transport-def registry (nothing translated in this process yet).
    // Read the persisted snapshot and stage it into the appendix below,
    // so this render carries the same per-site P payload structs the
    // last full pipeline wrote — otherwise an incremental rebuild (stage
    // 2 fingerprint-skipped) would leave types.rs without them and every
    // flipped call site would hit an unresolved turbofish import (E0432).
    // The read is PURE (never touches the registry): the CLI/build.rs
    // chain runs the full pipeline later in the SAME process, and its
    // registry must stay authoritative. Fresh checkout: no snapshot, no
    // artifact — the appendix is empty either way.
    let staged = crate::boundary_sig::read_transport_defs_snapshot(
        &crate::boundary_sig::transport_defs_snapshot_path(base_dir),
    );
    // P3-3a: the boundary struct definitions (S rows) sit AFTER the
    // projection layer — shared by every types.rs writer (stage 0 here,
    // the codegen main flow in entry.rs, the CLI). See
    // `append_boundary_structs`.
    let code = append_boundary_structs_from(cfg, code, base_dir, staged.as_ref())?;
    let out_dir = cfg.resolve(base_dir, &cfg.output.dir);
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("mkdir {}: {e}", out_dir.display()))?;
    let path = out_dir.join(&cfg.output.types_file);
    write_if_changed(&path, &code).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

/// Write only when the content changed: a byte-identical regeneration
/// leaves the mtime alone, so a no-drift build (codegen fingerprint
/// skip) does not recompile the crate for nothing (the pre-S3a stage-0
/// rewrite bumped the mtime every build and forced a full rustc rework).
pub(crate) fn write_if_changed(path: &std::path::Path, contents: &str) -> Result<(), String> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        if existing == contents {
            return Ok(());
        }
    }
    std::fs::write(path, contents).map_err(|e| format!("{e}"))
}

/// P3-3a: the boundary struct names the flipped S rows declare (`
/// ret_boundary_struct`) — the shared roots list for the types.rs appendix
/// and the per-module import scan.
///
/// P3-3c-2: a transport row (`ret_transport`) contributes its per-site R
/// structs instead — every struct whose artifact local is tagged
/// `await:<js_name>`. Owned strings (the lookups allocate); sorted + deduped.
pub fn boundary_struct_roots(cfg: &crate::config::TranslateConfig) -> Vec<String> {
    let mut roots: Vec<String> = cfg
        .host
        .native_functions
        .iter()
        .filter_map(|f| f.ret_boundary_struct.clone())
        .collect();
    for f in &cfg.host.native_functions {
        if f.ret_transport {
            if let Some(js) = f.js_name.as_deref().filter(|s| !s.is_empty()) {
                roots.extend(crate::boundary_sig::boundary_awaited_structs(js));
            }
        }
    }
    // S3d pilot: the flipped param structs — the appendix renders them and
    // the import scan carries them (a StructRef call site turbofishes its
    // `from_value::<S_..>`; the callee's sig names it too).
    for f in &cfg.host.native_functions {
        roots.extend(f.param_structs.iter().filter(|s| !s.is_empty()).cloned());
    }
    roots.sort();
    roots.dedup();
    roots
}

/// P3-3c-2: every struct name a translated body may name across the
/// boundary — the S-row roots and transport R structs (the types.rs
/// appendix's roots) PLUS the per-site P payload structs and shared
/// empty-R structs registered during translation (bodies turbofish them,
/// so the import scan must see them).
pub fn boundary_import_names(cfg: &crate::config::TranslateConfig) -> Vec<String> {
    let mut names = boundary_struct_roots(cfg);
    let (payloads, empties) = crate::boundary_sig::transport_defs_snapshot();
    names.extend(payloads.into_iter().map(|(n, _)| n));
    names.extend(empties);
    // S2B: nested structs the boundary field extractors turbofish — they
    // ride the same per-module import list (e.g. `S_.._resp_data`).
    names.extend(crate::boundary_sig::nested_field_structs_snapshot());
    names.sort();
    names.dedup();
    names
}

/// P3-3a: append the boundary struct definitions (S rows) to a freshly
/// generated projection-layer `types.rs` code. Roots = every sig row
/// declaring a boundary-struct return; already_emitted = the struct names
/// the projection layer just generated (Facet*/Route* dedup away). A
/// missing/unparsable typing artifact appends nothing (the flip is per-row
/// in the toml — an unflipped corpus stays byte-identical).
///
/// P3-3c-2: the transport defs (per-site P payloads + shared empty-R,
/// registered process-wide during translation) append after the S rows —
/// they need no artifact (their shapes came from the call sites' own
/// translated literals).
pub fn append_boundary_structs(
    cfg: &crate::config::TranslateConfig,
    code: String,
    config_dir: &std::path::Path,
) -> Result<String, String> {
    append_boundary_structs_from(cfg, code, config_dir, None)
}

/// The staged-transport variant. `staged_transport` is the persisted
/// snapshot read (see [`write_projection_types`]): it renders ONLY when
/// the live registry is empty — a full pipeline run's registry is the
/// authority there, and a pre-translation stage reproduces the appendix
/// the last full run wrote. Whatever set the render used is persisted
/// back at the end (the EMPTY set included, so a run that registered
/// nothing legitimately wipes a stale snapshot).
pub fn append_boundary_structs_from(
    cfg: &crate::config::TranslateConfig,
    code: String,
    config_dir: &std::path::Path,
    staged_transport: Option<&crate::boundary_sig::TransportDefSet>,
) -> Result<String, String> {
    // P3-3c-2 (ident payloads): the transport-def section must not
    // duplicate a struct the S section (or the projection layer) already
    // defined — an ident-payload claim registers the ARTIFACT's own struct
    // name, which the inference may have shared with a projection facet
    // (e.g. `Routedf85c012` reused for a nested literal) or an S-root
    // closure member. The skip set is whatever types.rs (up to this point:
    // the projection layer + the S section just appended) already defines.
    let mut already_defined: Vec<String> = code
        .lines()
        .filter_map(|l| {
            l.trim()
                .strip_prefix("pub struct ")
                .and_then(|s| s.split_whitespace().next())
                .map(|s| s.trim_end_matches('{').to_string())
        })
        .collect();
    let boundary_roots = boundary_struct_roots(cfg);
    let (mut payloads, mut empties) = crate::boundary_sig::transport_defs_snapshot();
    if payloads.is_empty() && empties.is_empty() {
        if let Some((p, e)) = staged_transport {
            payloads = p.clone();
            empties = e.clone();
        }
    }
    let snapshot_path = crate::boundary_sig::transport_defs_snapshot_path(config_dir);
    if boundary_roots.is_empty() && payloads.is_empty() && empties.is_empty() {
        // Nothing renders on either axis; keep the snapshot in lockstep
        // with the empty grid (wipes any stale flip leftovers).
        crate::boundary_sig::persist_transport_defs(&snapshot_path, &(Vec::new(), Vec::new()));
        return Ok(code);
    }
    let mut text = String::new();
    if !boundary_roots.is_empty() {
        // The typing artifact lives beside the CONFIG (the infer CLI
        // resolves `.temp/sv_typing.json` against the config's directory).
        let artifact = config_dir.join(".temp").join("sv_typing.json");
        let env = Some(artifact).and_then(|p| {
            std::fs::read(&p).ok().and_then(|raw| {
                serde_json::from_slice::<serde_json::Value>(&raw)
                    .ok()
                    .map(|v| crate::boundary_sig::StructEnv::from_json(&v))
            })
        });
        let Some(env) = env else {
            return Ok(code);
        };
        let already: Vec<String> = code
            .lines()
            .filter_map(|l| {
                l.trim()
                    .strip_prefix("pub struct ")
                    .and_then(|s| s.split_whitespace().next())
                    .map(|s| s.trim_end_matches('{').to_string())
            })
            .collect();
        already_defined.extend(already.iter().cloned());
        // P3-3c-2 (flip): an awaited transport R struct may be INCOMPLETE
        // (`Vec<⊥>` fields the inference never solved) — its SITES already
        // fail closed at `lib_transport_r_incomplete` and its fn falls back
        // to a stub, so nothing names it. Rendering it as a root would
        // abort the whole types.rs appendix (E_UNSTRUCTURED_BOUNDARY) for
        // one fn's local defect — drop those roots here, keep the local
        // failure local.
        let roots: Vec<&str> = boundary_roots
            .iter()
            .filter(|r| env.is_complete(r))
            .map(String::as_str)
            .collect();
        let already: Vec<&str> = already.iter().map(String::as_str).collect();
        match crate::boundary_emit::emit_boundary_structs(&env, &roots, &already) {
            Ok(t) => {
                // S3d pilot: a param struct crosses into `unwrap_or_default`
                // at every flipped call site — it needs `Default`. The
                // surgical text pass adds the derive to exactly the flipped
                // structs' own headers (the appendix's other structs keep
                // their historical derive list byte-identical).
                let mut t = t;
                for f in &cfg.host.native_functions {
                    for name in &f.param_structs {
                        if name.is_empty() || !t.contains(name) {
                            continue;
                        }
                        t = t.replace(
                            &format!("serde::Serialize, serde::Deserialize)]\npub struct {name} "),
                            &format!(
                                "serde::Serialize, serde::Deserialize, Default)]\npub struct \
                                 {name} "
                            ),
                        );
                    }
                }
                // The S section's own definitions join the skip set for the
                // transport-def section below (a payload struct may share a
                // name with an S-root closure member — inferred once, referenced
                // from both sides).
                already_defined.extend(t.lines().filter_map(|l| {
                    l.trim()
                        .strip_prefix("pub struct ")
                        .and_then(|s| s.split_whitespace().next())
                        .map(|s| s.trim_end_matches('{').to_string())
                }));
                text.push_str(&t);
            }
            Err(e) => return Err(format!("boundary struct emission: {}", e.error_string())),
        }
    }
    if !payloads.is_empty() || !empties.is_empty() {
        let skip_refs: Vec<&str> = already_defined.iter().map(String::as_str).collect();
        match crate::boundary_emit::emit_transport_defs(&payloads, &empties, &skip_refs) {
            Ok(t) => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&t);
            }
            Err(e) => return Err(format!("transport def emission: {}", e.error_string())),
        }
    }
    if text.is_empty() {
        // The S section rendered nothing AND no transports staged — persist
        // the (empty) rendered set; a fresh checkout just writes a zero
        // snapshot, a post-unflip run wipes the stale one.
        crate::boundary_sig::persist_transport_defs(
            &snapshot_path,
            &(payloads.clone(), empties.clone()),
        );
        return Ok(code);
    }
    let mut code = code;
    code.push_str("\n// ==== P3 boundary structs (derive from the typing artifact) ====\n\n");
    code.push_str(&text);
    code.push('\n');
    // S3a (F-1 fix): keep the persisted snapshot in lockstep with every
    // render — the next pre-translation stage (build.rs stage 0, an
    // empty registry in the same single-process chain) reproduces this
    // appendix from it. The rendered SET persists (the live registry's
    // view, or the staged one when nothing was live).
    crate::boundary_sig::persist_transport_defs(
        &snapshot_path,
        &(payloads.clone(), empties.clone()),
    );
    Ok(code)
}

/// Write `.temp/rule_hits.md` (batch 3 / D-6): the per-rule fire counts of
/// the run that just finished, plus the zero-hit evaluation list. The hits
/// are read from the process-wide counter, matching what lands in
/// `TranslateReport::rule_hits`.
pub fn write_rule_hits_report(output_dir: &std::path::Path) {
    let hits = crate::rule_hits::snapshot();
    let total: u64 = hits.values().sum();
    let zero = crate::rule_hits::zero_hit_rules(&hits);
    let mut md = String::new();
    md.push_str("# Rule-hit statistics (TRANSLATION_RULES.md, batch 3 / D-6)\n\n");
    md.push_str(&format!("Total rule firings: {total}\n\n"));
    md.push_str("| rule | hits |\n|---|---|\n");
    if hits.is_empty() {
        md.push_str("| (none) | 0 |\n");
    }
    for (rule, n) in &hits {
        md.push_str(&format!("| {rule} | {n} |\n"));
    }
    md.push_str("\n## Zero-hit rules (re-evaluation list: keep / merge / delete)\n\n");
    if zero.is_empty() {
        md.push_str("(none — every rule in the spec table fired this run)\n");
    } else {
        for r in &zero {
            md.push_str(&format!("- {r}\n"));
        }
    }
    // P10's uncovered list: constructs the rule table does not name. Each
    // row is a batch-6 input (write a rule or keep the feature fail-closed).
    let uncovered = crate::rule_hits::uncovered_snapshot();
    md.push_str("\n## Uncovered constructs (P10 — fail-closed; rule or reject)\n\n");
    if uncovered.is_empty() {
        md.push_str("(none this run)\n");
    } else {
        md.push_str("| category::feature | events |\n|---|---|\n");
        for (k, n) in &uncovered {
            md.push_str(&format!("| {k} | {n} |\n"));
        }
    }
    // Same location as the fn-tier report: the corpus package root's
    // `.temp/`, a scratch dir that never enters the generated tree.
    let md_path = std::path::Path::new(output_dir.as_os_str())
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or_else(|| std::path::Path::new("."))
        .join(".temp/rule_hits.md");
    if let Some(dir) = md_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&md_path, &md) {
        eprintln!("warning: rule_hits report not written: {e}");
    } else {
        println!("Generated {}", md_path.display());
    }
}

#[cfg(test)]
mod c1_import_tests {
    use super::*;
    use std::collections::BTreeSet;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn corpus_constants_are_imported_from_identifier_reference() {
        // `5 * MINUTE_MS` is an identifier reference, not a call: the first
        // implementation (call-only scan) missed it and the build failed with
        // E0425 on exactly this shape.
        let body = concat!(
            "pub async fn handler_x(code: &str, host: &dyn Host) -> Result<Route, String> {\n",
            "    if host.diff(&code) > 5 * MINUTE_MS {\n        return Ok(Route::new_delay(3 * DAY_MS));\n    }\n",
            "    Ok(Route::new_route(1, None, false))\n}\n"
        );
        let imports = explicit_handler_imports(
            body,
            &BTreeSet::new(),
            &set(&["MINUTE_MS", "DAY_MS", "to_str"]),
            &[],
            true,
            "Route",
        );
        assert!(imports.contains("MINUTE_MS"), "{imports}");
        assert!(imports.contains("DAY_MS"), "{imports}");
        assert!(
            imports.contains("Host") && imports.contains("Route"),
            "{imports}"
        );
        assert!(
            !imports.contains("to_str"),
            "unused symbol must not be imported: {imports}"
        );
    }

    #[test]
    fn lifetimes_and_raw_strings_do_not_confuse_the_scan() {
        // `&'static` used to be treated as a char literal, swallowing the rest
        // of the body; raw-string content must not be scanned either.
        let body = concat!(
            "pub async fn handler_x(host: &dyn Host) -> Result<Route, String> {\n    let h: &'static dyn Host = host;\n",
            "    let fields = r#\"foo bar json_to_js_string baz\"#;\n    let x = json_to_js_string(&fields);\n",
            "    Ok(Route::new_route(1, None, false))\n}\n"
        );
        let imports = explicit_handler_imports(
            body,
            &BTreeSet::new(),
            &set(&["MINUTE_MS"]),
            &[],
            true,
            "Route",
        );
        assert!(
            imports.contains("use js2rust_bridge::host_bridge::{json_to_js_string};"),
            "{imports}"
        );
        assert!(!imports.contains("MINUTE_MS"), "{imports}");
    }

    #[test]
    fn gen_rs_item_collection() {
        let src = concat!(
            "pub mod types;\npub struct Route { }\npub async fn run_route_by_name(\n    name: &str,\n) {}\n",
            "pub const DAY_MS: i64 = 86400000;\npub fn to_str(raw: &str) -> String {\n    String::new()\n}\n"
        );
        let items = collect_top_level_items(src);
        for n in ["types", "Route", "run_route_by_name", "DAY_MS", "to_str"] {
            assert!(items.contains(n), "missing {n} in {items:?}");
        }
    }
}
