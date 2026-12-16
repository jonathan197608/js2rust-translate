//! The stage-B pipeline: solve the corpus, run the post-solve passes in
//! their rule order (call propagation -> host/req backfill -> iteration
//! bindings -> typedef match -> entry signature -> weak string), then emit
//! the typing JSON and the four report artifacts. Pure move out of
//! `sv_typing.rs` (Q1b-5a); behaviour frozen.

use super::engine;
use super::*;
pub(crate) fn run_stage_b(
    cfg: &js2rust::TranslateConfig,
    corpus: &std::path::Path,
    files: &[(String, String)],
    cli: &Cli,
) -> Result<std::collections::BTreeMap<String, js2rust::type_gate::FnDefects>, String> {
    // (M1) returns the per-function defect table so the codegen driver can
    // run the type gate in-process; the CLI ignores it.
    let st = js2rust::symbol_table::build(&cfg.corpus, &corpus.to_string_lossy());
    let cfiles: Vec<engine::CorpusFile> = files
        .iter()
        .map(|(rel, src)| engine::CorpusFile {
            rel: rel.clone(),
            src: src.clone(),
        })
        .collect();

    let bounds = dynamic::mark(&st, &cfiles);
    // Projection layer source: the codegen's schema-expanded structs. The
    // path recorded in the artifact is config-RELATIVE so the build.rs seat
    // (absolute manifest dir) and the CLI seat (relative config) emit the
    // same text — `--check` compares byte for byte.
    let types_path = cli
        .types_rs
        .clone()
        .unwrap_or_else(|| PathBuf::from("src/gen/types.rs"));
    let types_path = if types_path.is_absolute() {
        // keep the absolute form for READING (the build seat may not run in
        // the corpus dir) but record the canonical relative spelling via the
        // config-relative base.
        let _ = &types_path;
        types_path
    } else {
        cli.config
            .parent()
            .map(|p| p.join(&types_path))
            .unwrap_or(types_path.clone())
    };
    let types_path_display = cli
        .config
        .parent()
        .map(|base| {
            types_path
                .strip_prefix(base)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| types_path.to_string_lossy().to_string())
        })
        .unwrap_or_else(|| types_path.to_string_lossy().to_string());
    let proj = std::fs::read_to_string(&types_path)
        .map(|s| project::parse_types_rs(&s))
        .unwrap_or_default();

    // GraphQL schema: response root fields of `await graphql(...)` take their
    // types from the query text × schema (E2), never from a hand-written doc.
    let schema = std::fs::read_to_string(corpus.join("schema.graphql"))
        .ok()
        .map(|s| schema::parse(&s))
        .filter(|s| s.is_ready());

    // Type-dictionary typedefs (`@typedef Name` + `@property {T} field` lists,
    // Entity.js is one long dictionary). The corpus's own object vocabulary —
    // the draft generator matches constructed roots against it.
    let mut typedefs: BTreeMap<String, BTreeMap<String, typing::Ty>> = BTreeMap::new();
    for (_rel, src) in files {
        for block in jsdoc_blocks(src) {
            if let Some((name, props)) = jsdoc_typedefs(block) {
                typedefs.entry(name).or_default().extend(props);
            }
        }
    }

    // P3-3c-2 (per-site wires): the toml's host wire forwarders — rows
    // whose spelled sig RETURNS `serde_json::Value` (`golang`, `java`,
    // `funcScript`, …). Their response shape is a function of the endpoint
    // argument, so no call-site unification is honest; the corpus-side fn
    // (js/async.js's forwarder — same js name under the row's source file)
    // is resolved from the symbol table into unique names.
    let wire_rows: Vec<&js2rust::config::NativeFnEntry> = cfg
        .host
        .native_functions
        .iter()
        .filter(|e| {
            e.js_name
                .as_deref()
                .is_some_and(|js| !js.is_empty())
                // The sig's RETURN arm spells the wire: `… -> Result<
                // serde_json::Value, String>`, or the transport generic
                // (`<P: Serialize, R: DeserializeOwned> -> Result<Option<R>,
                // …>`, `ret_transport`) — the A2 flip of the same rows.
                // A Value in a PARAMETER arm (`is_empty(x: &serde_json::Value)
                // -> bool`) is a generic tool, not a wire forwarder — its
                // shape claim is about the input, and per-site unification
                // of tool RESULTS stays.
                && (e.ret_transport
                    || e
                        .sig
                        .as_deref()
                        .and_then(|s| s.rsplit("->").next())
                        .is_some_and(|ret| ret.contains("serde_json::Value")))
        })
        .collect();
    let wire = engine::WireForwarders {
        uniques: wire_rows
            .iter()
            .filter_map(|e| {
                let js = e.js_name.as_deref().expect("checked above");
                st.fns
                    .iter()
                    .find(|f| f.js_name == js && f.rel_path.ends_with(&e.source))
                    .map(|f| f.unique_name.clone())
            })
            .collect(),
        js: wire_rows
            .iter()
            .filter_map(|e| e.js_name.as_deref().map(str::to_string))
            .collect(),
    };
    println!(
        "wire forwarders (per-site, no unification): {}",
        wire.uniques.len()
    );

    let mut res = engine::infer(&st, &cfiles, &bounds.fns, &wire, &proj, schema);
    let mut shapes = res.structs.clone();
    // Equality graph + directed call-result flows (see typing::solve_with_flows):
    // a call result's type flows into the consumer and never back, so a consumer
    // that also holds an object cannot retype the callee's signature.
    let (mut solved, _solve_problems, mut roots, flows_rounds) =
        typing::solve_with_flows(&mut res.slots, &res.eqs, &res.flows, &mut shapes);
    let flows_edges = res.flows.len();

    // ④ Nullability (`??` / `?.` / `== null`, R28/R46): a class marked
    // nullable becomes `Option<inner>` once its inner type is known. An
    // unknown class stays unknown — nullability alone never invents a type.
    let nullable_applied = nullable_sweep(&mut solved, &roots, &res.slots);

    // Directional call-chain propagation: parameters are NOT unified with
    // arguments. A parameter keeps its authoritative type (JSDoc / internal
    // evidence); call sites only contribute candidates. Divergence is a corpus
    // defect (the business allows no variants), so each one becomes a repair
    // item carrying every call site.
    let prop = apply_call_propagation(
        &res.slots,
        &mut solved,
        &roots,
        &res.param_args,
        &mut shapes,
    );

    // R46 follow-up: propagation may type a nullable class AFTER the first
    // sweep — an optionless parameter with no internal evidence (only call
    // sites) was still `Unknown` at the sweep, so the candidate that just
    // landed needs the Option wrap too (redisSet.seconds).
    nullable_sweep(&mut solved, &roots, &res.slots);

    // R32 / N3: host-call reverse inference. A field read off a host result
    // (`res.errmsg` where `res = await golang(...)`) is typed by the SAME
    // field of the SAME callee in every other function: one site's scalar
    // usage (comparison / arithmetic / template) types the response field
    // everywhere. Conflicting evidence keeps the slot at bottom (a contract
    // question, not a majority vote) — it stays visible in the ticket.
    let host_backfill = apply_host_field_backfill(&res, &mut solved);
    println!(
        "host backfill: {} fields typed by cross-site usage, {} conflicting pairs left bottom",
        host_backfill.filled, host_backfill.conflicting
    );

    // P2: entry `req.<…>` fields from cross-function unique evidence (full
    // tail first, then the bare key name). Runs after the host backfill so a
    // gateway field never competes with a contract key.
    let req_backfill = apply_req_field_backfill(&res.slots, &res.fn_index, &mut solved);
    println!(
        "req backfill: {} fields typed by cross-fn unique evidence, {} conflicting keys left bottom",
        req_backfill.filled, req_backfill.conflicting
    );

    // P4: iteration bindings take the element type of a SOLVED container —
    // `for (const city of result.entity_has_86400)` where the container
    // solved to Array(elem) types the binding elem (its member paths then
    // hang off a real element struct); a for-in container types the binding
    // Str unconditionally (for-in yields string keys). Bindings are filled
    // only when still ⊥; D8's "locals need no signature annotation" is
    // untouched — this only supplies evidence for the fields.
    let iter_filled = apply_iter_element_pass(&res.iter_bindings, &mut solved);
    println!("iter bindings: {iter_filled} bindings typed by container elements");

    // R15 gap 3 (second pass): dynamic-key sites the scan-time evidence
    // could not classify — re-decide by the KEY's now-solved type (string ⇒
    // object, numeric ⇒ array; still-bottom keys prove nothing). Runs after
    // the iter pass so keys typed by container elements are already seen.
    let dyn2 = apply_dyn_key_second_pass(
        &res.slots,
        &mut solved,
        &mut res.structs,
        &res.dyn_key_pending,
    );
    println!(
        "dyn-key second pass: {} obj / {} array / {} unresolved",
        dyn2.obj_typed, dyn2.array_typed, dyn2.unresolved
    );

    // P3: a constructed root (`const x = {}` filled field by field) whose
    // field set matches a corpus typedef takes the typedef's FIELD types —
    // matched roots only (the same rule the draft's §2 uses), never a
    // full-dictionary expansion (§11.22 B). Evidence is marked approx:
    // it may type, never accuses — it fills ⊥ slots only, so it cannot
    // create a conflict, and real code evidence always wins.
    let td_stats = apply_typedef_match_injection(&mut res.slots, &mut solved, &typedefs);
    println!(
        "typedef match: {} roots matched, {} fields typed (approx)",
        td_stats.matched_roots, td_stats.filled_fields
    );

    // R30: the weak string, LAST. Everything above has already decided what it
    // can (solve, nullability, call propagation, host/req backfill, iteration
    // bindings, typedef match); whatever is still ⊥ is displayable text by the
    // corpus's own convention, so it is defaulted instead of reported. Entry
    // parameters stay ⊥ — the §4 contract owns them.
    // R29: the entry signature first — `code` is the injected scalar, the
    // payload object is "some object". What is still ⊥ at an entry afterwards
    // is a destructured payload key, which R30 reads as a weak string.
    let entry_typed_slots = apply_entry_signature(cfg, &st, &res, &mut solved);
    let weak = apply_weak_string(&res, &mut solved);
    // P3-3c-2 (cross-owner read propagation): a pass-through wire response
    // takes its read set from the consumer side (return x / an argument) —
    // after the weak default, a bridged wire local replaces its weak Opt(Str)
    // with the consumer's borrowed struct.
    let wire_reads = apply_wire_read_propagation(&mut res, &mut solved, &wire);
    // D-11 (S2B): a JSDoc inline-object `@returns` declares the response
    // struct's fields — a pass-through wire response is read only at its
    // call sites, so the body walk leaves the struct a stub; the
    // declaration completes it (evidence keeps winning on typed paths).
    let jsd = apply_jsdoc_ret_fields(&mut res, &mut solved, &mut shapes);
    // D-12 (S3c): a param whose own field evidence is COMPLETE takes its
    // struct name (Obj(S_<owner>_<param>)) — the ret-side S2A finding
    // mirrored onto params. Evidence wins, one ⊥ member keeps the param
    // dynamic, and only the Param slot itself is touched (no class
    // broadcast: the call-site argument keeps its own propagation name).
    let pns = apply_param_struct_naming(&res.slots, &mut solved);
    // The injected slots join the roots map as their own single-member
    // classes (every pre-existing structure is untouched).
    let slots_len = res.slots.len();
    while roots.len() < slots_len {
        roots.push(roots.len());
    }
    println!(
        "wire read propagation: {} site(s) bridged, {} field(s) injected, {} held closed",
        wire_reads.sites, wire_reads.fields, wire_reads.skipped
    );
    println!(
        "jsdoc ret fields: {} row(s), {} field(s) declared ({} evidential kept, {} mismatch, {} no-struct)",
        jsd.rows, jsd.filled, jsd.kept_evidence, jsd.mismatch, jsd.no_struct
    );
    println!(
        "param naming: {} param(s) took their struct name ({} incomplete held dynamic, {} no field reads)",
        pns.named, pns.incomplete, pns.no_fields
    );
    println!(
        "entry signature: {} injected params (code/payload); weak string: param {} / field {} / ret {} / local {} / global {}",
        entry_typed_slots.len(),
        weak.param,
        weak.field,
        weak.ret,
        weak.local,
        weak.global
    );

    // Problems are re-derived from the FINAL solved types: the weak default is
    // what removes the residual ⊥ classes. R40 (D8): local-only conflict
    // classes are held back from `problems`/`by_kind` (statistics only in
    // `local_only_conflicts`), matching the ticket's long-standing filter.
    let (problems, local_only_conflicts) = problems_with_local_stats(&res.slots, &solved, &roots);
    // M1 gate: the same walk again, holding each local-only class's owner
    // set (cheap — one extra pass over the slot list).
    let local_only_classes = local_only_owner_map(&res.slots, &solved, &roots);

    let (undetermined_items, undet_needs_jsdoc) = undetermined_section(&res, &solved, &roots, &st);
    // Diagnostics: largest equivalence classes. A class spanning many
    // unrelated functions means a constraint edge is wrong (a bad callee
    // resolution, say).
    let mut class_members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, r) in roots.iter().enumerate() {
        class_members.entry(*r).or_default().push(i);
    }
    let largest = largest_classes(&res, &solved, &class_members);
    let dist = type_distribution(&solved);

    // Per-function signature (entries first in the JSON; all fns included).
    // Local variables carry their RHS SOURCE (`await:graphql`, `await:load`,
    // `literal:object`, …) so the draft pipeline and external analysis can tell
    // a schema-backed response from user-built data without re-parsing JS.
    let mut locals_by_owner: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    // S2 wiring: field slots per owner (name is the dotted path from the
    // binding root, e.g. `extra.route`) — the emitter's typed struct
    // generation reads member types from here, not from the name-only
    // registry.
    let mut fields_by_owner: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, s) in res.slots.iter().enumerate() {
        match s.role {
            typing::SlotRole::Local => {
                locals_by_owner.entry(s.owner.as_str()).or_default().push(i);
            }
            typing::SlotRole::Field => {
                fields_by_owner.entry(s.owner.as_str()).or_default().push(i);
            }
            _ => {}
        }
    }
    let mut fns_json: Vec<(String, bool, serde_json::Value)> = Vec::new();
    for (owner, info) in &res.fn_index {
        let params: Vec<serde_json::Value> = info
            .params
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                json!({
                    "name": info.param_names.get(i).cloned().unwrap_or_default(),
                    "ty": solved[s].to_string(),
                })
            })
            .collect();
        let locals: Vec<serde_json::Value> = locals_by_owner
            .get(owner.as_str())
            .map(|v| {
                v.iter()
                    .map(|&i| {
                        json!({
                            "name": res.slots[i].name,
                            "ty": solved[i].to_string(),
                            "source": res.slots[i].source,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let fields: Vec<serde_json::Value> = fields_by_owner
            .get(owner.as_str())
            .map(|v| {
                v.iter()
                    .map(|&i| {
                        json!({
                            "name": res.slots[i].name,
                            "ty": solved[i].to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        // R42 (Q2 gap 8): the function-level can-throw decision — a fn with a
        // `throw` site can throw; the per-form census feeds the emitter's
        // future JsError variant switch (deferred M3, no emission change now).
        let (can_throw, throw_census) = match res.fn_throws.get(owner.as_str()) {
            None => (false, serde_json::Value::Null),
            Some(forms) => {
                let mut census: BTreeMap<&str, usize> = BTreeMap::new();
                for f in forms {
                    *census.entry(f.as_str()).or_insert(0) += 1;
                }
                (true, json!(census))
            }
        };
        fns_json.push((
            owner.clone(),
            info.is_entry,
            json!({
                "fn": owner,
                "entry": info.is_entry,
                "async": info.is_async,
                "params": params,
                "locals": locals,
                "fields": fields,
                "ret": solved[info.ret].to_string(),
                "can_throw": can_throw,
                "throw_forms": throw_census,
            }),
        ));
    }
    fns_json.sort_by(|a, b| a.0.cmp(&b.0));

    let entry_count = fns_json.iter().filter(|f| f.1).count();
    let entry_typed = fns_json
        .iter()
        .filter(|f| f.1)
        .filter(|f| {
            let v = &f.2;
            v["params"]
                .as_array()
                .map(|a| a.iter().all(|p| p["ty"] != "⊥"))
                .unwrap_or(false)
                && v["ret"] != "⊥"
        })
        .count();

    // Conflicts first (they are the actionable ones), then undetermined.
    let mut sample: Vec<serde_json::Value> = problems
        .iter()
        .filter(|p| matches!(p.kind, typing::ProblemKind::Conflict))
        .take(120)
        .map(|p| {
            json!({
                "kind": format!("{:?}", p.kind),
                "slot_id": p.slot,
                "slot": p.label,
                "name": res.slots[p.slot].name,
                "detail": p.detail,
            })
        })
        .collect();
    sample.extend(
        problems
            .iter()
            .filter(|p| matches!(p.kind, typing::ProblemKind::Undetermined))
            .take(80)
            .map(|p| {
                json!({
                    "kind": format!("{:?}", p.kind),
                    "slot_id": p.slot,
                    "slot": p.label,
                    "name": res.slots[p.slot].name,
                    "detail": p.detail,
                })
            }),
    );

    // Gap analysis: where the remaining ⊥ lives, by slot role.
    let mut by_role: BTreeMap<&str, BTreeMap<String, usize>> = BTreeMap::new();
    let mut per_fn_unknown: BTreeMap<String, usize> = BTreeMap::new();
    for (i, slot) in res.slots.iter().enumerate() {
        let role = match slot.role {
            typing::SlotRole::Param(_) => "param",
            typing::SlotRole::Ret => "ret",
            typing::SlotRole::Local => "local",
            typing::SlotRole::Field => "field",
            typing::SlotRole::Global => "global",
        };
        let key = match &solved[i] {
            typing::Ty::Unknown => "⊥".to_string(),
            typing::Ty::Poly(_) => "多态".to_string(),
            typing::Ty::Conflict(_) => "冲突".to_string(),
            other => other.to_string(),
        };
        *by_role.entry(role).or_default().entry(key).or_insert(0) += 1;
        if matches!(solved[i], typing::Ty::Unknown) {
            *per_fn_unknown.entry(slot.owner.clone()).or_insert(0) += 1;
        }
    }
    let mut gap_top: Vec<(String, usize)> = per_fn_unknown.into_iter().collect();
    gap_top.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let top_gap_fns: Vec<serde_json::Value> = gap_top
        .iter()
        .take(12)
        .map(|(k, v)| json!({ "fn": k, "unknown_slots": v }))
        .collect();

    // ---- corpus repair list (the business allows no variants) -------------
    // Every item below is a defect in the JS corpus, not something the
    // translator should accommodate: a parameter called with different types,
    // a JSDoc claim the code contradicts, a union declaration, or a value
    // whose own evidence disagrees with itself.
    // Owner key → corpus location, so every item can name `file:line` without
    // the reader reverse-mapping module slugs. The JS name is carried too:
    // the ticket is read by corpus authors, who search for `getMobileParam`,
    // not for `routes_130_get_mobile_param`.
    let ticket = ticket_parts(&res, &solved, &roots, &st, &class_members, &prop);
    let corpus_fixes = ticket.corpus_fixes;
    let declared_unions = ticket.declared_unions;
    let union_legal_n = ticket.union_legal_n;
    let union_illegal_n = ticket.union_illegal_n;
    let canvas_by_kind = ticket.canvas_by_kind;
    // R39: the complete category picture merges solve-level kinds with the
    // canvas counts; it is assembled here so `problems` and `corpus_fixes`
    // share the exact same source lists.
    let by_kind = problems_by_kind(&problems, &canvas_by_kind);

    // ---- M1 type gate --------------------------------------------------------
    // Assembled from the SAME lists the artifacts render (single source):
    // solve-level problems (conflict / undetermined), the R40 held-back
    // local-only classes, and the ticket's six canvas categories. Every one
    // of the nine ProblemKind families is a defect per the corpus policy.
    // Built BEFORE the json! block moves `corpus_fixes`.
    let gate_map = assemble_gate_map(&res, &roots, &problems, &local_only_classes, &corpus_fixes);

    let out = json!({
        "generated_by": "sv-typing stage B (phase-1 inference, bypass)",
        "symbol_table": {
            "fns": st.fns.len(),
            "files": st.files.len(),
            "module_of_sample": st.module_of_path(&files[0].0),
        },
        "stats": {
            "files": res.stats.files,
            "fns_with_slots": res.stats.fns_with_slots,
            "fns_skipped_no_node": res.stats.fns_skipped_no_node,
            "slots": res.stats.slots,
            "param_slots": res.stats.params,
            "local_slots": res.stats.locals,
            "eq_edges": res.stats.eqs,
            "evidence": res.stats.evidence,
            "jsdoc_slots": res.stats.jsdoc_slots,
            "schema_evidence": res.stats.schema_evidence,
            "entries": entry_count,
            "entries_fully_typed": entry_typed,
        },        "solved_distribution": dist,
        "projection": {
            "types_rs": types_path_display,
            "structs": proj.len(),
            "evidence_injected": res.stats.proj_evidence,
        },
        "gaps": {
            "by_role": by_role,
            "top_unknown_fns": top_gap_fns,
        },
        "structs": {
            "total": shapes.len(),
            "registry": shapes
                .iter()
                .map(|(name, fields)| {
                    json!({ "name": name, "fields": fields.iter().collect::<Vec<_>>() })
                })
                .collect::<Vec<_>>(),
        },
        "align": {
            "note": "S1 corpus-shape vs projection verdicts; inference wins, projection supplements, conflicts reported",
            "witnesses": res.align_candidates.iter().map(|c| json!({
                "fn": c.owner, "infer": c.infer_name, "proj": c.proj_name, "path": c.path
            })).collect::<Vec<_>>(),
        },
        // N7: module-level bindings. Immutable consts are folded to their
        // final literal (N7a); mutable let/var are typed from usage and
        // emitted as `Arc<Mutex<T>>` (N7b).
        "globals": {
            "consts_folded": res.stats.consts_folded,
            "consts_unfoldable": st
                .consts
                .iter()
                .filter(|c| !c.is_mutable)
                .count()
                .saturating_sub(res.stats.consts_folded),
            "mutable": res.globals.len(),
            "items": res.globals.iter().map(|g| {
                let inner = solved[g.slot].to_string();
                // When the inner type is an inferred shape, list its member
                // set so the artifact shows WHAT was inferred — a
                // dynamic-key dictionary legitimately has an empty set.
                let shape_fields = inner_obj_name(&solved[g.slot])
                    .and_then(|n| res.structs.get(n))
                    .map(|fs| fs.iter().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                json!({
                    "module": g.module,
                    "file": g.file,
                    "name": g.js_name,
                    "inner": inner,
                    "wrapped": format!("Arc<Mutex<{inner}>>"),
                    "shape_fields": shape_fields,
                })
            }).collect::<Vec<_>>(),
            "consts": res.folded.iter().map(|((m, n), v)| json!({
                "module": m,
                "name": n,
                "ty": v.ty().to_string(),
                "value": v.render(),
            })).collect::<Vec<_>>(),
        },
        "call_propagation": {
            "params_with_candidates": prop.params_with_candidates,
            "params_typed_by_calls": prop.params_from_calls,
            "polymorphic": prop.polymorphic,
            "arg_mismatch": prop.arg_mismatch,
        },
        "flows": {
            "edges": flows_edges,
            "rounds": flows_rounds,
            "detail": res
                .flows
                .iter()
                .take(400)
                .map(|&(to, from)| {
                    json!({
                        "to": format!("{}::{}", res.slots[to].owner, res.slots[to].name),
                        "from": format!("{}::{}", res.slots[from].owner, res.slots[from].name),
                    })
                })
                .collect::<Vec<_>>(),
        },
        "corpus_fixes": corpus_fixes,
        "declared_unions": {
            "note": "JSDoc-declared unions. R27: only T|null is legal (read as Option<T>); everything else is a JSDoc repair item",
            "total": declared_unions.len(),
            "legal": union_legal_n,
            "illegal": union_illegal_n,
            "items": declared_unions,
        },
        "undetermined": {
            "note": "phase-1 targets still ⊥. needs_jsdoc: nothing to infer from, the corpus must declare it. review: consumed but untyped, or a declaration we could not read — clear the inference side first.",
            "total": undetermined_items.len(),
            "needs_jsdoc": undet_needs_jsdoc,
            "items": undetermined_items,
        },
        "case_typing": {
            "nullability_applied": nullable_applied,
        },
        "weak_string": {
            "note": "R30: the only default — a ⊥ slot in a typed position is Option<String> (a parameter reads Option<&str>); entry params are typed by R29 first, so what lands here at an entry is a destructured payload key",
            "param": weak.param,
            "field": weak.field,
            "ret": weak.ret,
            "local": weak.local,
            "global": weak.global,
        },
        "entry_signature": {
            "note": "R29: the platform signature comes from js2rust.toml ([entry], [[runtime_globals]] kind = param, [route_struct]); `code` is Str and the payload object is AnyObj, matching the emitted `code: &str` / `serde_json::Value`",
            "typed": entry_typed_slots.len(),
            "slots": entry_typed_slots
                .iter()
                .map(|&i| res.slots[i].label())
                .collect::<Vec<_>>(),
        },
        "dynamic_boundaries": {
            "total": bounds.fns.len(),
            "reasons": bounds.reasons,
        },
        // P3-1b: per-site transport-boundary evidence — the argument of
        // every call site into a LIB function (`js_*` owner), solved at the
        // call site. Two recorders, one section: the generic `call_ty` arm
        // records into `param_args` (never rendered per-item until now),
        // and the D7 arm returns before the argument loop, so its sites are
        // recorded into `boundary_sites` directly. Rendered together, the
        // argument candidates stay directional (nothing unified): a `slot`
        // arg is the caller's own local (see its solved type in
        // `functions[].locals`), a `known` arg is the literal expression's
        // shape, `approx` is a projection approximation. The T-row
        // signature derivation consumes this together with the census
        // key-set fingerprints.
        "boundary_sites": {
            "total": res.param_args.iter().filter(|(ps, _, _)| res.slots[*ps].owner.starts_with("js_")).count()
                + res.boundary_sites.len(),
            "items": res
                .param_args
                .iter()
                .filter(|(ps, _, _)| res.slots[*ps].owner.starts_with("js_"))
                .map(|(ps, cand, site)| render_boundary_site(&res.slots[*ps].owner, site, *ps, cand, &res, &solved))
                .chain(
                    res.boundary_sites
                        .iter()
                        .map(|(target, site, ps, cand)| {
                            render_boundary_site(target, site, *ps, cand, &res, &solved)
                        }),
                )
                .collect::<Vec<_>>(),
        },
        "largest_classes": largest,
        "problems": { "by_kind": by_kind, "total": problems.len(), "sample": sample, "local_only_conflicts": local_only_conflicts, "note": "by_kind merges the solve-level kinds (conflict, undetermined) with the R39 canvas categories counted from the same lists the ticket renders; a declared class's conflict is attributed to its declaration defect (R41), so conflict and jsdoc_unions can overlap on the same slot" },
        "type_gate": gate_map
            .iter()
            .map(|(uniq, d)| {
                (
                    uniq.clone(),
                    json!({
                        "kinds": d.kinds,
                        "total": d.total(),
                        "first_detail": d.first_detail,
                        "first_loc": d.first_loc,
                    }),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>(),
        "functions": fns_json.into_iter().map(|(_, _, v)| v).collect::<Vec<_>>(),
    });

    if let Some(parent) = cli.typing_out.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(
        &cli.typing_out,
        serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("write {}: {e}", cli.typing_out.display()))?;

    println!(
        "stage B: {} fns / {} slots / {} eq edges / {} problems ({} entries, {} fully typed) / {} structs ({} field-unions)",
        res.stats.fns_with_slots,
        res.stats.slots,
        res.stats.eqs,
        problems.len(),
        entry_count,
        entry_typed,
        res.structs.len(),
        shapes.len() - res.structs.len()
    );
    println!("typing: {}", cli.typing_out.display());

    if let Some(path) = &cli.ticket_out {
        let baseline = format!(
            "{} fns / {} slots / {} eq edges / {} problems / {} entries ({} fully typed)",
            res.stats.fns_with_slots,
            res.stats.slots,
            res.stats.eqs,
            problems.len(),
            entry_count,
            entry_typed
        );
        let (contract_md, n_contract) = render_contract_section(&res, &solved, &st, &bounds.fns);
        let md = render_ticket(
            &corpus_fixes,
            &out["undetermined"],
            corpus,
            &baseline,
            &contract_md,
            n_contract,
        );
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(path, md).map_err(|e| format!("write {}: {e}", path.display()))?;
        println!("ticket: {}", path.display());
    }

    if let Some(path) = &cli.jsdoc_out {
        let baseline = format!(
            "{} fns / {} slots / {} eq edges / {} problems / {} entries ({} fully typed)",
            res.stats.fns_with_slots,
            res.stats.slots,
            res.stats.eqs,
            problems.len(),
            entry_count,
            entry_typed
        );
        let md =
            render_jsdoc_suggestions(&res, &solved, &st, &baseline, &typedefs, &entry_typed_slots);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(path, md).map_err(|e| format!("write {}: {e}", path.display()))?;
        println!("jsdoc suggestions: {}", path.display());
    }

    if let Some(path) = &cli.roots_out {
        let baseline = format!(
            "{} fns / {} slots / {} eq edges / {} problems / {} entries ({} fully typed) / {} structs",
            res.stats.fns_with_slots,
            res.stats.slots,
            res.stats.eqs,
            problems.len(),
            entry_count,
            entry_typed,
            res.structs.len()
        );
        let md = roots::render(&res, &solved, &roots, &problems, &bounds.reasons, &baseline);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(path, md).map_err(|e| format!("write {}: {e}", path.display()))?;
        println!("roots report: {}", path.display());
    }

    if let Some(path) = &cli.align_out {
        let baseline = format!(
            "{} structs / {} problems / {} align witnesses",
            res.structs.len(),
            problems.len(),
            res.align_candidates.len()
        );
        let rep = align::align(
            &res.structs,
            &proj,
            &res.align_candidates,
            &res.slots,
            &solved,
        );
        let md = render_align(&rep, &baseline, &res, &solved);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(path, md).map_err(|e| format!("write {}: {e}", path.display()))?;
        println!("align report: {}", path.display());
    }

    Ok(gate_map)
}

/// P3-1b: one `boundary_sites` row — the argument a call site passed into
/// a lib function, with the solved type at the site. Directional render
/// only (the candidates were never unified), so the artifact stays an
/// evidence view, not a constraint.
fn render_boundary_site(
    target: &str,
    site: &str,
    param_slot: usize,
    cand: &engine::ArgTy,
    res: &engine::InferResult,
    solved: &[typing::Ty],
) -> serde_json::Value {
    let (arg_ty, arg_kind, arg_slot) = match cand {
        engine::ArgTy::Slot(s) => (solved[*s].to_string(), "slot", res.slots[*s].label()),
        engine::ArgTy::Known(t) => (t.to_string(), "known", String::new()),
        engine::ArgTy::Approx(t) => (t.to_string(), "approx", String::new()),
    };
    json!({
        "target": target,
        "site": site,
        "param": res.slots[param_slot].name,
        "arg_kind": arg_kind,
        "arg": arg_ty,
        "arg_slot": if arg_slot.is_empty() { serde_json::Value::Null } else { json!(arg_slot) },
    })
}

/// The per-function defect table the M1 type gate drops on. Keys are
/// unique fn names (the same namespace as the symbol table's), values the
/// accumulated `FnDefects`.
fn assemble_gate_map(
    res: &engine::InferResult,
    roots: &[usize],
    problems: &[typing::Problem],
    local_only_classes: &std::collections::BTreeMap<String, LocalOnlyClass>,
    corpus_fixes: &serde_json::Value,
) -> std::collections::BTreeMap<String, js2rust::type_gate::FnDefects> {
    use js2rust::type_gate::FnDefects;
    use std::collections::BTreeMap;

    let mut out: BTreeMap<String, FnDefects> = BTreeMap::new();
    let mut record = |owner: &str, kind: &str, detail: &str, file: &str, line: u32| {
        let d = out.entry(owner.to_string()).or_default();
        d.record(kind, detail, &format!("{file}:{line}"));
    };
    let slot_loc = |idx: usize| -> (String, u32) {
        let s = &res.slots[idx];
        (s.file.clone(), s.line)
    };

    // Solve-level problems. A Conflict spans an equivalence class: every
    // member's owner carries the defect (the same ownership rule the
    // ticket's value_conflicts use). An Undetermined anchors on its slot.
    for p in problems {
        match p.kind {
            typing::ProblemKind::Conflict => {
                let members = class_members_of(res, roots, p.slot);
                let (file, line) = slot_loc(p.slot);
                for owner in members {
                    record(&owner, &p.kind.to_string(), &p.detail, &file, line);
                }
            }
            _ => {
                let (file, line) = slot_loc(p.slot);
                record(
                    &res.slots[p.slot].owner,
                    &p.kind.to_string(),
                    &p.detail,
                    &file,
                    line,
                );
            }
        }
    }

    // R40 held-back local-only classes: every owner of the class.
    for class in local_only_classes.values() {
        let anchor_loc = res
            .slots
            .iter()
            .find(|s| class.owners.contains(&s.owner))
            .map(|s| (s.file.clone(), s.line))
            .unwrap_or_default();
        for owner in &class.owners {
            record(
                owner,
                "local_only_conflict",
                &class.detail,
                &anchor_loc.0,
                anchor_loc.1,
            );
        }
    }

    // Ticket canvas categories — the json the ticket renders IS the source.
    let owner_of = |v: &serde_json::Value| -> Vec<String> {
        if let Some(f) = v["fn"].as_str() {
            return vec![f.to_string()];
        }
        if let Some(o) = v["owner"].as_str() {
            return vec![o.to_string()];
        }
        if let Some(t) = v["target"].as_str() {
            return vec![t.to_string()];
        }
        v["owners"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let push_section = |out: &mut BTreeMap<String, FnDefects>, key: &str, kind: &str| {
        if let Some(list) = corpus_fixes[key].as_array() {
            for v in list {
                let owners = owner_of(v);
                if owners.is_empty() {
                    continue;
                }
                let file = v["file"].as_str().unwrap_or("");
                let line = v["line"].as_u64().unwrap_or(0) as u32;
                let detail = v["detail"]
                    .as_str()
                    .or_else(|| v["raw"].as_str())
                    .unwrap_or(kind)
                    .to_string();
                for owner in owners {
                    let d = out.entry(owner).or_default();
                    d.record(kind, &detail, &format!("{file}:{line}"));
                }
            }
        }
    };
    push_section(&mut out, "value_conflicts", "value_conflict");
    push_section(&mut out, "jsdoc_mismatch", "jsdoc_mismatch");
    push_section(&mut out, "jsdoc_unions", "jsdoc_unions");
    push_section(&mut out, "code_sentinels", "code_sentinel");
    push_section(&mut out, "path_conflicts", "path_conflict");
    push_section(&mut out, "param_variants", "param_variant");

    out
}

/// Distinct owners of the equivalence class containing `slot_idx`.
fn class_members_of(res: &engine::InferResult, roots: &[usize], slot_idx: usize) -> Vec<String> {
    let target = roots[slot_idx];
    let mut owners: Vec<String> = res
        .slots
        .iter()
        .enumerate()
        .filter(|(i, _)| roots[*i] == target)
        .map(|(_, s)| s.owner.clone())
        .collect();
    owners.sort();
    owners.dedup();
    owners
}

/// Phase-1 targets (param / ret / field) that stayed bottom after solving, plus
/// the count of the ones that only need a declaration.
fn undetermined_section(
    res: &engine::InferResult,
    solved: &[typing::Ty],
    roots: &[usize],
    st: &js2rust::symbol_table::SymbolTable,
) -> (Vec<serde_json::Value>, usize) {
    // Phase-1 targets (param / ret / field) that stayed ⊥ after solving. The
    // ticket lists them under "needs a JSDoc declaration", but only after the
    // inference side is cleared: `uses` is the non-pass-through use count, so a
    // class with uses > 0 and no evidence is an inference gap, not a corpus
    // gap. `declared_raw` being present means the doc was there but could not
    // be read — also an inference gap.
    let mut undetermined_items: Vec<serde_json::Value> = Vec::new();
    let mut seen_undet: BTreeSet<usize> = BTreeSet::new();
    let entry_of: BTreeMap<&str, bool> = st
        .fns
        .iter()
        .map(|f| (f.unique_name.as_str(), f.is_entry))
        .collect();
    for (i, slot) in res.slots.iter().enumerate() {
        if !matches!(solved[i], typing::Ty::Unknown) {
            continue;
        }
        if matches!(slot.role, typing::SlotRole::Local) {
            continue;
        }
        if !seen_undet.insert(roots[i]) {
            continue;
        }
        let role = match slot.role {
            typing::SlotRole::Param(_) => "param",
            typing::SlotRole::Ret => "ret",
            typing::SlotRole::Field => "field",
            typing::SlotRole::Local => "local",
            typing::SlotRole::Global => "global",
        };
        // A. pure pass-through: nothing to infer from, needs a declaration.
        // B. consumed but no evidence: inference gap to review first.
        // C. declaration present but unreadable: also an inference gap.
        let kind = if slot.declared_raw.is_some() || slot.uses > 0 {
            "review"
        } else {
            "needs_jsdoc"
        };
        undetermined_items.push(json!({
            "kind": kind,
            "role": role,
            "owner": slot.owner,
            "name": slot.name,
            "file": slot.file,
            "line": slot.line,
            "uses": slot.uses,
            "declared": slot.declared_raw,
            // An ENTRY function's parameters are injected by the dispatch
            // layer (`route`/`main` handlers receive `code`, `req`, `remark`
            // from the platform) and typed by the schema contract, so they
            // are not "add a JSDoc" items. Same rule as the roots report's
            // `host_contract` bucket (P0.3).
            "host_injected": matches!(slot.role, typing::SlotRole::Param(_))
                && entry_of.get(slot.owner.as_str()).copied().unwrap_or(false),
        }));
    }
    let undet_needs_jsdoc = undetermined_items
        .iter()
        .filter(|v| v["kind"] == "needs_jsdoc")
        .count();
    (undetermined_items, undet_needs_jsdoc)
}

/// Largest equivalence classes: a class spanning many unrelated functions
/// means a constraint edge is wrong (e.g. a bad callee resolution).
fn largest_classes(
    res: &engine::InferResult,
    solved: &[typing::Ty],
    class_members: &BTreeMap<usize, Vec<usize>>,
) -> Vec<serde_json::Value> {
    let mut biggest: Vec<(usize, Vec<usize>)> = class_members
        .iter()
        .map(|(r, m)| (*r, m.clone()))
        .filter(|(_, m)| m.len() > 8)
        .collect();
    biggest.sort_by_key(|a| std::cmp::Reverse(a.1.len()));
    biggest
        .iter()
        .take(6)
        .map(|(root, members)| {
            json!({
                "size": members.len(),
                "ty": solved[*root].to_string(),
                "members": members.iter().take(60).map(|&m| res.slots[m].label()).collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// Distribution over solved slots.
fn type_distribution(solved: &[typing::Ty]) -> BTreeMap<String, usize> {
    let mut dist: BTreeMap<String, usize> = BTreeMap::new();
    for t in solved {
        let key = if t.is_conflict() {
            "conflict".to_string()
        } else {
            match t {
                typing::Ty::Unknown => "unknown".to_string(),
                other => other.to_string(),
            }
        };
        *dist.entry(key).or_insert(0) += 1;
    }
    dist
}

/// Problem counts by kind. Solve-level kinds (conflict / undetermined) come
/// from the re-derived problem list; the ticket categories (jsdoc_mismatch,
/// jsdoc_unions, arg_mismatch, polymorphic_param, code_sentinel,
/// path_conflict) are merged in from the canvas counts so the artifact
/// carries the complete R39 taxonomy in one place.
fn problems_by_kind(
    problems: &[typing::Problem],
    canvas: &BTreeMap<String, usize>,
) -> BTreeMap<String, usize> {
    let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
    for p in problems {
        *by_kind.entry(p.kind.to_string()).or_insert(0) += 1;
    }
    for (k, n) in canvas {
        // Canvas counts are authoritative for their categories (the solve
        // list never carries them); the merge never overwrites a solve key.
        by_kind.entry(k.clone()).or_insert(0);
        *by_kind.get_mut(k).unwrap() += n;
    }
    by_kind
}

/// The corpus-defect lists the ticket and the typing JSON report: value
/// conflicts, JSDoc mismatches, the sentinel audit, cross-function path
/// conflicts and the declared-union audit.
struct TicketParts {
    corpus_fixes: serde_json::Value,
    declared_unions: Vec<serde_json::Value>,
    union_legal_n: usize,
    union_illegal_n: usize,
    /// R39 canvas categories, counted from the SAME lists the ticket renders
    /// (single source): jsdoc_mismatch / jsdoc_unions / arg_mismatch /
    /// polymorphic_param / code_sentinel / path_conflict / value_conflicts.
    /// Merged into problems.by_kind by the caller.
    canvas_by_kind: BTreeMap<String, usize>,
}

fn ticket_parts(
    res: &engine::InferResult,
    solved: &[typing::Ty],
    roots: &[usize],
    st: &js2rust::symbol_table::SymbolTable,
    class_members: &BTreeMap<usize, Vec<usize>>,
    prop: &PropStats,
) -> TicketParts {
    let js_name_of: BTreeMap<&str, &str> = st
        .fns
        .iter()
        .map(|f| (f.unique_name.as_str(), f.js_name.as_str()))
        .collect();
    let mut owner_loc: BTreeMap<&str, (&str, u32, &str)> = BTreeMap::new();
    for s in res.slots.iter() {
        if !s.file.is_empty() {
            owner_loc.entry(s.owner.as_str()).or_insert((
                s.file.as_str(),
                s.line,
                js_name_of.get(s.owner.as_str()).copied().unwrap_or(""),
            ));
        }
    }
    let mut conflict_items: Vec<serde_json::Value> = Vec::new();
    // D3: a `bool` arm beside one other arm that ONLY the code produced is the
    // value-or-false idiom (`return flag && value`) — neither the lattice nor
    // the defect list decides for upstream, so it goes to the sentinel audit.
    let mut code_sentinels: Vec<serde_json::Value> = Vec::new();
    for (root, members) in class_members {
        let Some(ty) = solved.get(*root) else {
            continue;
        };
        // An honest `Ty::Conflict` carries its own reason. A union that only
        // the CODE produced is a Conflict in solve's eyes (no declaration can
        // absorb it) but `solved` keeps the Union — both reach the ticket,
        // split by shape (sentinel audit vs value conflict).
        let why = match ty {
            typing::Ty::Conflict(why) => why.clone(),
            typing::Ty::Union(arms) if members.iter().all(|&m| res.slots[m].declared.is_none()) => {
                // D8: a class living only in locals is a phase-1 non-target —
                // same rule as the value-conflict branch below.
                if members
                    .iter()
                    .all(|&m| matches!(res.slots[m].role, typing::SlotRole::Local))
                {
                    continue;
                }
                // Propagation is not divergence: a class carrying a doc (even
                // one jsdoc_ty could not read, hence `declared == None`), or a
                // union seen only on LOCAL slots (a callee's two-state value
                // flowing in), is the callee's business — skip.
                if members.iter().any(|&m| res.slots[m].declared_raw.is_some()) {
                    continue;
                }
                let code_made = members.iter().any(|&m| {
                    !matches!(res.slots[m].role, typing::SlotRole::Local)
                        && res.slots[m]
                            .evidence
                            .iter()
                            .any(|t| matches!(t, typing::Ty::Union(_)))
                });
                if !code_made {
                    continue;
                }
                let has_bool = arms.iter().any(|t| matches!(t, typing::Ty::Bool));
                if has_bool && arms.len() == 2 {
                    let anchor = members
                        .iter()
                        .map(|&m| &res.slots[m])
                        .find(|s| !matches!(s.role, typing::SlotRole::Local));
                    let anchor_owner = anchor.map(|s| s.owner.clone()).unwrap_or_default();
                    code_sentinels.push(json!({
                    "kind": "code_sentinel",
                    // M1 gate: every ticket item carries its machine-readable
                    // owner so the type gate aggregates from this same list.
                    "owner": anchor_owner,
                    "detail": format!(
                        "代码证据产生联合 {{{}}}，疑似 value-or-false 哨兵（D3，需上游确认 Option 语义）",
                        arms.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(" | ")
                    ),
                    "file": anchor.map(|s| s.file.clone()).unwrap_or_default(),
                    "line": anchor.map(|s| s.line).unwrap_or(0),
                    "js_name": anchor
                        .and_then(|s| js_name_of.get(s.owner.as_str()).copied())
                        .unwrap_or(""),
                    "member_names": members
                        .iter()
                        .map(|&m| res.slots[m].name.clone())
                        .collect::<Vec<_>>(),
                }));
                    continue;
                }
                format!(
                    "代码证据产生联合 {{{}}}，无声明承接",
                    arms.iter()
                        .map(|t| t.to_string())
                        .collect::<Vec<_>>()
                        .join(" | ")
                )
            }
            _ => continue,
        };
        // D8 makes locals a non-target of phase 1: Rust `let` infers them, so a
        // conflict that lives only in locals is an inference statistic, not an
        // upstream repair item.
        if members
            .iter()
            .all(|&m| matches!(res.slots[m].role, typing::SlotRole::Local))
        {
            continue;
        }
        // R41: a class that carries a JSDoc declaration is already reported as a
        // jsdoc_mismatch — the claim and the code disagree. Listing the same
        // line again as a value conflict would ask upstream to fix it twice
        // (`getAgeFromIDCard` says `@returns {string}` and returns a number).
        if members.iter().any(|&m| {
            res.slots[m]
                .declared
                .as_ref()
                .is_some_and(|d| !matches!(d, typing::Ty::Unknown))
        }) {
            continue;
        }
        let mut evidence: Vec<String> = Vec::new();
        for &m in members {
            let s = &res.slots[m];
            for t in &s.evidence {
                let item = format!("{} @{}::{}", t, s.owner, s.name);
                if !evidence.contains(&item) {
                    evidence.push(item);
                }
            }
        }
        evidence.truncate(10);
        // Members are NOT truncated: verifying that a conflict lives inside
        // one call chain requires seeing every slot the class merged.
        let owners: BTreeSet<&str> = members
            .iter()
            .map(|&m| res.slots[m].owner.as_str())
            .collect();
        // Anchor on a phase-1 member (the local-only class was skipped above),
        // so the ticket points at the function that must actually change.
        let anchor = members
            .iter()
            .map(|&m| &res.slots[m])
            .find(|s| !matches!(s.role, typing::SlotRole::Local));
        conflict_items.push(json!({
            "detail": why,
            "file": anchor.map(|s| s.file.clone()).unwrap_or_default(),
            "line": anchor.map(|s| s.line).unwrap_or(0),
            "js_name": anchor
                .and_then(|s| js_name_of.get(s.owner.as_str()).copied())
                .unwrap_or(""),
            "members": members
                .iter()
                .map(|&m| res.slots[m].label())
                .collect::<Vec<_>>(),
            // `label()` is owner::role; the JS name (a field path such as
            // `order.是否测试环境`) rides separately so the ticket can grep it.
            "member_names": members
                .iter()
                .map(|&m| res.slots[m].name.clone())
                .collect::<Vec<_>>(),
            "distinct_owners": owners.len(),
            "owners": owners.iter().copied().collect::<Vec<_>>(),
            "evidence": evidence,
        }));
    }

    let mut jsdoc_mismatch: Vec<serde_json::Value> = Vec::new();
    for (i, slot) in res.slots.iter().enumerate() {
        let (Some(decl), Some(sol)) = (&slot.declared, solved.get(i)) else {
            continue;
        };
        if matches!(sol, typing::Ty::Unknown) {
            continue;
        }
        if compatible(decl, sol) {
            continue;
        }
        // R27: an illegal union declaration (`T|boolean`, `number|string`, …)
        // is a JSDoc SHAPE defect. It has its own section — reporting it here
        // as a type mismatch would read as "the code is wrong".
        if let typing::Ty::Union(arms) = decl {
            if !typing::is_null_variant(arms) {
                continue;
            }
        }
        // Attach where the contradicting evidence came from: a claim alone
        // cannot decide whether the doc or the code is wrong.
        let mut evidence: Vec<String> = Vec::new();
        if let Some(members) = class_members.get(&roots[i]) {
            for &m in members {
                let s = &res.slots[m];
                for t in &s.evidence {
                    let item = format!("{} @{}::{}", t, s.owner, s.name);
                    if !evidence.contains(&item) {
                        evidence.push(item);
                    }
                }
            }
        }
        evidence.truncate(24);
        // A union declaration that fails to admit one of the evidence types is
        // the most common remaining shape (`@returns {boolean|string}` against
        // a value that can also be null). Naming the missed evidence lets the
        // ticket say WHAT to add instead of leaving upstream to infer it.
        let mut uncovered: Vec<String> = Vec::new();
        if let typing::Ty::Union(arms) = decl {
            if let Some(members) = class_members.get(&roots[i]) {
                for &m in members {
                    for t in &res.slots[m].evidence {
                        if !arms.iter().any(|a| typing::covers(a, t)) {
                            let s = t.to_string();
                            if !uncovered.contains(&s) {
                                uncovered.push(s);
                            }
                        }
                    }
                }
            }
        }
        jsdoc_mismatch.push(json!({
            "fn": slot.owner,
            "name": slot.name,
            "file": slot.file,
            "line": slot.line,
            "js_name": js_name_of.get(slot.owner.as_str()).copied().unwrap_or(""),
            "raw": slot.declared_raw,
            "declared": decl.to_string(),
            "inferred": sol.to_string(),
            "evidence": evidence,
            "uncovered": uncovered,
        }));
    }

    // Cross-function path conflicts (D4/D5): a member path of a PARAMETER
    // root is still ⊥, while the same path carries two or more different
    // types in other functions. The draft refuses to guess there (never a
    // suggestion), so the ticket is where these defects must surface — the
    // JSDoc header counts them and points here.
    // Cross-function member paths are only comparable inside one DATA SOURCE.
    // A path name is not an identity: `resp.q` is an entity query in one
    // function and a Redis `setnx` command in another, and `data.myself` is a
    // submitted form in one module and an order loaded from GraphQL in
    // another. Sites are grouped by the root value they read from, connected
    // only through real transfers (a call argument into a parameter, a value
    // flow into its consumer). A same-named-but-unrelated site can then
    // neither raise a conflict nor drive a JSDoc suggestion.
    let src_group = data_source_groups(&res.slots, &res.param_args, &res.flows);
    let same_group =
        |a: &(String, String), b: &(String, String)| match (src_group.get(a), src_group.get(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        };
    // path -> type identity -> (rendered type, first owner)
    let mut path_tys: BTreeMap<String, BTreeMap<String, (String, String)>> = BTreeMap::new();
    for (i, s) in res.slots.iter().enumerate() {
        if !matches!(s.role, typing::SlotRole::Field) {
            continue;
        }
        // A slot typed only by the R30 weak default (or an iteration pass)
        // carries no evidence at all: its "type" is a guess, not a cross-site
        // fact. The map-valued field `orderData.附件` was exactly this case —
        // the value walking its entries was mistaken for the field's own type.
        if s.evidence.is_empty() {
            continue;
        }
        if let Some(t) = ty_to_jsdoc(&solved[i]) {
            let key = path_type_key(&solved[i]);
            path_tys
                .entry(s.name.clone())
                .or_default()
                .entry(key)
                .or_insert_with(|| (t, s.owner.clone()));
        }
    }
    let mut path_conflict_items: Vec<serde_json::Value> = Vec::new();
    let mut path_seen: BTreeSet<String> = BTreeSet::new();
    for (i, s) in res.slots.iter().enumerate() {
        if !matches!(s.role, typing::SlotRole::Field) || !matches!(solved[i], typing::Ty::Unknown) {
            continue;
        }
        let Some(info) = res.fn_index.get(&s.owner) else {
            continue;
        };
        let root = s.name.split('.').next().unwrap_or("");
        if !info.param_names.iter().any(|n| n == root) {
            continue;
        }
        let Some(tys) = path_tys.get(&s.name) else {
            continue;
        };
        let target = (s.owner.clone(), root.to_string());
        let mut related: BTreeMap<&str, &(String, String)> = BTreeMap::new();
        for (key, shown) in tys {
            let site = (shown.1.clone(), root.to_string());
            if same_group(&target, &site) {
                related.entry(key.as_str()).or_insert(shown);
            }
        }
        if related.len() < 2 || !path_seen.insert(s.name.clone()) {
            continue;
        }
        let sites: Vec<serde_json::Value> = related
            .values()
            .map(|(t, owner)| {
                let (file, line, js_name) = owner_loc
                    .get(owner.as_str())
                    .copied()
                    .unwrap_or(("", 0, ""));
                json!({"ty": t, "fn": owner, "file": file, "line": line, "js_name": js_name})
            })
            .collect();
        // M1 gate: the TARGET function (the one whose param path stayed ⊥)
        // is the defect owner — the evidence sites merely witness the conflict.
        path_conflict_items.push(json!({
            "path": s.name,
            "target": s.owner,
            "sites": sites,
        }));
    }

    // `T|boolean`: the text alone cannot say whether the boolean is the
    // value-or-false sentinel (Option under D3) or a real second state.
    // Listed for upstream confirmation, not silently typed.
    // D4 revised (2026-11-28): a union the JSDoc DECLARES is a legal type the
    // translator supports, so these are NOT repair items. Kept as an audit
    // list: the corpus owner may still want to see which declarations became
    // unions, and a union whose arms the code contradicts shows up as a
    // jsdoc_mismatch instead.
    // R27: a declared union is LEGAL only as `T|null` (read as Option<T>).
    // Everything else is a JSDoc defect to repair upstream, so the ticket has
    // to separate the two cases instead of counting all of them as "supported".
    let decl_of: BTreeMap<(&str, &str), &typing::Ty> = res
        .slots
        .iter()
        .filter_map(|s| {
            s.declared
                .as_ref()
                .map(|d| ((s.owner.as_str(), s.name.as_str()), d))
        })
        .collect();
    let union_legal = |owner: &str, name: &str| -> bool {
        matches!(
            decl_of.get(&(owner, name)),
            Some(typing::Ty::Union(arms)) if typing::is_null_variant(arms)
        )
    };
    let declared_unions: Vec<serde_json::Value> = res
    .union_decls
    .iter()
    .map(|(owner, name, raw)| {
        let (file, line, js_name) =
            owner_loc.get(owner.as_str()).copied().unwrap_or(("", 0, ""));
        let legal = union_legal(owner, name);
        json!({ "kind": "union", "legal": legal, "fn": owner, "name": name, "raw": raw, "file": file, "line": line, "js_name": js_name })
    })
    .chain(res.sentinel_decls.iter().map(|(owner, name, raw)| {
        let (file, line, js_name) =
            owner_loc.get(owner.as_str()).copied().unwrap_or(("", 0, ""));
        json!({ "kind": "sentinel", "legal": false, "fn": owner, "name": name, "raw": raw, "file": file, "line": line, "js_name": js_name })
    }))
    .collect();
    let union_legal_n = declared_unions
        .iter()
        .filter(|v| v["legal"].as_bool() == Some(true))
        .count();
    let union_illegal_n = declared_unions.len() - union_legal_n;
    // The repair list for R27: EVERY union-shaped declaration that is not
    // `T|null` — both the generic ones (`number|string`) and the value-or-false
    // spelling (`T|boolean`, previously audited as "supported").
    let jsdoc_unions: Vec<serde_json::Value> = declared_unions
        .iter()
        .filter(|v| v["legal"].as_bool() == Some(false))
        .cloned()
        .collect();

    // R39 canvas categories, counted from the rendered lists themselves so
    // the problems section and the ticket can never disagree. The KEYS come
    // from the ProblemKind variants (single naming authority); the counts
    // come from the lists the ticket renders. `jsdoc_unions` counts ILLEGAL
    // declarations only (the legal `T|null` ones are types, not defects);
    // value_conflict counts the declared-free classes (a declared class's
    // conflict is attributed to its declaration defect by R41, so it is NOT
    // double-counted here). Lengths FIRST: the json! block below moves the
    // vectors.
    let jsdoc_mismatch_len = jsdoc_mismatch.len();
    let code_sentinels_len = code_sentinels.len();
    let conflict_items_len = conflict_items.len();
    let path_conflict_len = path_conflict_items.len();
    let jsdoc_unions_len = jsdoc_unions.len();
    let corpus_fixes = json!({
        "param_variants": prop.items,
        "value_conflicts": conflict_items,
        "jsdoc_mismatch": jsdoc_mismatch,
        "jsdoc_unions": jsdoc_unions,
        "code_sentinels": code_sentinels,
        "path_conflicts": path_conflict_items,
    });

    let canvas_by_kind: BTreeMap<String, usize> = [
        (typing::ProblemKind::JsdocMismatch, jsdoc_mismatch_len),
        (typing::ProblemKind::IllegalUnion, jsdoc_unions_len),
        (typing::ProblemKind::ArgMismatch, prop.arg_mismatch),
        (typing::ProblemKind::PolymorphicParam, prop.polymorphic),
        (typing::ProblemKind::CodeSentinel, code_sentinels_len),
        (typing::ProblemKind::PathConflict, path_conflict_len),
        (typing::ProblemKind::ValueConflict, conflict_items_len),
    ]
    .into_iter()
    .map(|(k, n)| (k.to_string(), n))
    .collect();

    TicketParts {
        corpus_fixes,
        declared_unions,
        union_legal_n,
        union_illegal_n,
        canvas_by_kind,
    }
}
