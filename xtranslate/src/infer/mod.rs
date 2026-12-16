//! `xtranslate infer` - the phase-1 BYPASS analyzer (formerly the
//! `sv-typing` binary, T-1/M1).
//!
//! Reads the corpus exactly like `survey`/`codegen` (same config + archive
//! restore + js/routes/func enumeration) but never writes into the emission
//! pipeline: it only parses, inventories and infers static types, then dumps
//! the analysis artifacts. `gen` stays byte-identical by construction.
//!
//! Stage A: AST inventory (functions + JSDoc, computed keys, throw forms,
//!   call sites). Stage B (`infer/`): the slot/constraint graph over the
//!   translator's own symbol table, solved with the join lattice, then the
//!   signature report + problem list. Still bypass: no emission.
//!
//! Usage:
//!   cargo xtranslate infer --config <corpus>/js2rust.toml \
//!       --typing-out <corpus>/docs/sv_typing.json \
//!       --ticket-out <corpus>/docs/CORPUS_REPAIR_TICKET.md

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use clap::Parser;

use oxc::allocator::Allocator;
use oxc::ast_visit::Visit;
use oxc::parser::Parser as OxcParser;
use oxc::span::SourceType;
use serde_json::json;

#[path = "cli.rs"]
mod cli;
pub use cli::Cli;

#[path = "align.rs"]
mod align;
#[path = "consteval.rs"]
mod consteval;
#[path = "dynamic.rs"]
mod dynamic;
#[path = "engine.rs"]
mod engine;
#[path = "project.rs"]
mod project;
#[path = "roots.rs"]
mod roots;
#[path = "schema.rs"]
mod schema;
#[path = "shape.rs"]
mod shape;
#[path = "typing.rs"]
mod typing;

#[path = "jsdoc_text.rs"]
mod jsdoc_text;
use self::jsdoc_text::*;

#[path = "visitor.rs"]
mod visitor;
use self::visitor::*;

mod passes {
    pub(crate) mod call_propagation;
    pub(crate) mod dyn_key_second;
    pub(crate) mod entry_signature;
    pub(crate) mod host_field;
    pub(crate) mod iter_element;
    pub(crate) mod jsdoc_ret_fields;
    pub(crate) mod nullable;
    pub(crate) mod param_naming;
    pub(crate) mod problems;
    pub(crate) mod req_field;
    pub(crate) mod typedef_match;
    pub(crate) mod weak_string;
    pub(crate) mod wire_read_propagation;

    pub(crate) use call_propagation::*;
    pub(crate) use dyn_key_second::*;
    pub(crate) use entry_signature::*;
    pub(crate) use host_field::*;
    pub(crate) use iter_element::*;
    pub(crate) use jsdoc_ret_fields::*;
    pub(crate) use nullable::*;
    pub(crate) use param_naming::*;
    pub(crate) use problems::*;
    pub(crate) use req_field::*;
    pub(crate) use typedef_match::*;
    pub(crate) use weak_string::*;
    pub(crate) use wire_read_propagation::*;
}
pub(crate) use passes::*;

mod render {
    pub(crate) mod align;
    pub(crate) mod common;
    pub(crate) mod contract;
    pub(crate) mod jsdoc;
    pub(crate) mod ticket;
}
pub(crate) use render::align::*;
pub(crate) use render::common::*;
pub(crate) use render::contract::*;
pub(crate) use render::jsdoc::*;
pub(crate) use render::ticket::*;

/// The query-transport wrapper family of the corpus lib (js/async.js):
/// `graphql`/`load`/`golang`/… Their response shape is determined by the
/// CALLER's query text or `fields` selection — per-callsite, not per-callee —
/// so the invoking file's projection root is the honest shape for their
/// results (R36 scoping) and the ticket labels them as platform gateways.
/// This is corpus vocabulary (what async.js exports), like `JSON.parse` is
/// JS vocabulary — NOT a type block read from the config (R34).
pub(crate) const TRANSPORT_FNS: &[&str] = &[
    "graphql",
    "graphqlThrow",
    "gql",
    "gql_complete",
    "golang",
    "golangThrow",
    "golangComplete",
    "load",
    "funcScript",
    "java",
    "order_touch",
    "push_log",
];

pub fn main_try(rest: &[String]) -> Result<(), String> {
    let cli = Cli::try_parse_from(
        std::iter::once("xtranslate infer").chain(rest.iter().map(String::as_str)),
    )
    .map_err(|e| e.to_string())?;
    run(&cli)
}

/// Gate mode bookkeeping: snapshot every artifact target before the run and
/// restore them afterwards, so `--check` never leaves drift in the tree.
fn artifact_targets(cli: &Cli) -> Vec<PathBuf> {
    let mut v = vec![cli.out.clone(), cli.typing_out.clone()];
    for p in [
        &cli.report,
        &cli.ticket_out,
        &cli.jsdoc_out,
        &cli.roots_out,
        &cli.align_out,
    ]
    .into_iter()
    .flatten()
    {
        v.push(p.clone());
    }
    v
}

pub fn run(cli: &Cli) -> Result<(), String> {
    // --check: remember what each target looks like now; after the run we
    // compare and restore, so a failing check leaves the tree untouched.
    let snapshots: Vec<(PathBuf, Option<Vec<u8>>)> = if cli.check {
        artifact_targets(cli)
            .into_iter()
            .map(|p| {
                let cur = std::fs::read(&p).ok();
                (p, cur)
            })
            .collect()
    } else {
        Vec::new()
    };
    let outcome = run_inner(cli);
    if cli.check {
        let mut drift: Vec<String> = Vec::new();
        for (path, before) in &snapshots {
            match (before, std::fs::read(path).ok()) {
                (Some(b), Some(a)) => {
                    if &a != b {
                        drift.push(path.display().to_string());
                    }
                    let _ = std::fs::write(path, b);
                }
                (None, after) => {
                    if after.is_some() {
                        drift.push(format!("{} (newly created)", path.display()));
                        let _ = std::fs::remove_file(path);
                    }
                }
                (Some(b), None) => {
                    // Existed before, missing after the run: restore and report.
                    drift.push(format!("{} (deleted by the run)", path.display()));
                    if let Err(e) = std::fs::write(path, b) {
                        return Err(format!("restore {}: {e}", path.display()));
                    }
                }
            }
        }
        if !drift.is_empty() {
            return Err(format!(
                "artifact drift in {} file(s): {}",
                drift.len(),
                drift.join(", ")
            ));
        }
        println!("check: all artifacts up to date");
    }
    outcome
}

pub(crate) fn run_inner(cli: &Cli) -> Result<(), String> {
    let cfg =
        js2rust::TranslateConfig::load(&cli.config).map_err(|e| format!("config error: {e}"))?;
    let base_dir = cli
        .config
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let corpus = cfg.resolve(&base_dir, &cfg.corpus.root);
    if let Some(restored) = js2rust::corpus_archive::prepare_corpus(
        &corpus,
        &cfg.corpus.root,
        cfg.corpus.restore_archive,
    )
    .map_err(|e| format!("corpus prepare: {e}"))?
    {
        println!(
            "corpus restore: {} files from {}",
            restored.files,
            restored.zip.display()
        );
    }

    let mut files: Vec<(String, String)> = Vec::new();
    for dir in ["js", "routes", "func"] {
        let full = corpus.join(dir);
        let Ok(entries) = std::fs::read_dir(&full) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("js") {
                continue;
            }
            let Some(name) = e.file_name().to_str().map(|s| s.to_string()) else {
                continue;
            };
            let rel = format!("{dir}/{name}");
            let src =
                std::fs::read_to_string(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
            files.push((rel, src));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    println!("corpus files: {}", files.len());

    let mut functions: Vec<FnInfo> = Vec::new();
    let mut dyn_keys: Vec<DynKey> = Vec::new();
    let mut obj_statics: Vec<ObjStatic> = Vec::new();
    let mut throws: Vec<ThrowSite> = Vec::new();
    let mut calls: BTreeMap<String, usize> = BTreeMap::new();
    let mut static_keys = 0usize;
    let mut parse_fail: Vec<String> = Vec::new();

    for (rel, src) in &files {
        let allocator = Allocator::default();
        let st = SourceType::from_path(rel).unwrap_or_default();
        let ret = OxcParser::new(&allocator, src, st).parse();
        if ret.fatal_error {
            parse_fail.push(rel.clone());
            continue;
        }
        let mut v = TypingVisitor::new(src, rel);
        v.visit_program(&ret.program);
        functions.extend(v.functions);
        dyn_keys.extend(v.dynamic_keys);
        obj_statics.extend(v.object_statics);
        throws.extend(v.throws);
        for (k, n) in v.calls {
            *calls.entry(k).or_insert(0) += n;
        }
        static_keys += v.static_keys;
    }

    // -------- aggregates --------
    let fn_total = functions.len();
    let fn_with_jsdoc = functions
        .iter()
        .filter(|f| f.params.iter().any(|(_, t)| t.is_some()) || f.jsdoc_returns.is_some())
        .count();
    let param_slots: usize = functions.iter().map(|f| f.params.len()).sum();
    let param_typed: usize = functions
        .iter()
        .map(|f| f.params.iter().filter(|(_, t)| t.is_some()).count())
        .sum();
    let with_ret_doc = functions
        .iter()
        .filter(|f| f.jsdoc_returns.is_some())
        .count();

    let mut throw_forms: BTreeMap<&str, usize> = BTreeMap::new();
    for t in &throws {
        *throw_forms.entry(t.form).or_insert(0) += 1;
    }
    let mut dyn_guess: BTreeMap<&str, usize> = BTreeMap::new();
    for d in &dyn_keys {
        *dyn_guess.entry(d.guess).or_insert(0) += 1;
    }
    let mut dyn_expr: BTreeMap<&str, usize> = BTreeMap::new();
    for d in &dyn_keys {
        *dyn_expr.entry(d.expr_kind).or_insert(0) += 1;
    }
    let mut static_kind: BTreeMap<&str, usize> = BTreeMap::new();
    for s in &obj_statics {
        *static_kind.entry(s.kind).or_insert(0) += 1;
    }

    let inventory = json!({
        "generated_by": "sv-typing (T-1 M1 stage A)",
        "corpus": { "files": files.len(), "parse_fail": parse_fail },
        "functions": {
            "total": fn_total,
            "with_any_jsdoc": fn_with_jsdoc,
            "params": { "slots": param_slots, "typed": param_typed },
            "with_returns_doc": with_ret_doc,
        },
        "throws": { "total": throws.len(), "by_form": throw_forms, "sites": throws.iter().map(|t| json!({"file": t.file, "line": t.line, "form": t.form})).collect::<Vec<_>>() },
        "dynamic_keys": {
            "total": dyn_keys.len(),
            "by_guess": dyn_guess,
            "by_expr": dyn_expr,
            "sites": dyn_keys.iter().map(|d| json!({"file": d.file, "line": d.line, "object": d.object, "key": d.key, "expr": d.expr_kind, "guess": d.guess})).collect::<Vec<_>>()
        },
        "static_keys": static_keys,
        "object_statics": {
            "by_kind": static_kind,
            "sites": obj_statics.iter().map(|s| json!({"file": s.file, "line": s.line, "kind": s.kind, "arg": s.arg})).collect::<Vec<_>>()
        },
        "calls_by_callee": calls,
        "functions_detail": functions.iter().map(|f| json!({
            "file": f.file, "name": f.name, "line": f.line,
            "params": f.params, "returns_doc": f.jsdoc_returns,
            "returns": f.returns, "throws": f.throws, "has_await": f.has_await
        })).collect::<Vec<_>>(),
    });

    if let Some(parent) = cli.out.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(
        &cli.out,
        serde_json::to_string_pretty(&inventory).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("write {}: {e}", cli.out.display()))?;

    // -------- markdown report --------
    let mut md = String::new();
    md.push_str("# sv-typing inventory (T-1 M1 stage A)\n\n");
    md.push_str(&format!(
        "- corpus files: {}（parse fail: {}）\n- functions: {}（有任一 JSDoc: {}）\n- params: {}/{} 带 @param 类型\n- @returns 文档: {}/{}\n- throw: {}（{:?}）\n- 动态键: {}（guess: {:?}，expr: {:?}）\n- 静态字面键站点: {}\n- Object.values/entries: {}（{:?}）\n\n",
        files.len(),
        parse_fail.len(),
        fn_total,
        fn_with_jsdoc,
        param_typed,
        param_slots,
        with_ret_doc,
        fn_total,
        throws.len(),
        throw_forms,
        dyn_keys.len(),
        dyn_guess,
        dyn_expr,
        static_keys,
        obj_statics.len(),
        static_kind
    ));
    md.push_str("## 未带任何 JSDoc 的函数（前 40）\n\n");
    for f in functions
        .iter()
        .filter(|f| f.params.iter().all(|(_, t)| t.is_none()) && f.jsdoc_returns.is_none())
        .take(40)
    {
        md.push_str(&format!(
            "- {}:{} `{}` params={}\n",
            f.file,
            f.line,
            f.name,
            f.params.len()
        ));
    }
    md.push_str("\n## 动态键站点样本（前 40）\n\n");
    for d in dyn_keys.iter().take(40) {
        md.push_str(&format!(
            "- {}:{} `{}[{}]` → {}\n",
            d.file, d.line, d.object, d.key, d.guess
        ));
    }
    md.push_str("\n## Object.values / entries 站点\n\n");
    for s in &obj_statics {
        md.push_str(&format!(
            "- {}:{} `Object.{}` arg=`{}`\n",
            s.file, s.line, s.kind, s.arg
        ));
    }
    md.push_str("\n## throw 形态\n\n");
    for (form, n) in &throw_forms {
        md.push_str(&format!("- {form}: {n}\n"));
    }

    match &cli.report {
        Some(p) => {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            std::fs::write(p, md).map_err(|e| format!("write {}: {e}", p.display()))?;
            println!("report: {}", p.display());
        }
        None => print!("{md}"),
    }
    println!("inventory: {}", cli.out.display());

    if cli.stage.contains('b') {
        run_stage_b(&cfg, &corpus, &files, cli)?;
    }
    Ok(())
}

#[path = "pipeline.rs"]
mod pipeline;
use self::pipeline::run_stage_b;
