// Reporting phases: dispatch coverage, fn stats, gate diagnostic, manifest, purity audit and the rustfmt post-pass. Moved verbatim from pipeline.rs.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

use crate::config::TranslateConfig;
use crate::schema_parser::Schema;

use super::*;

pub(in crate::pipeline) fn enforce_dispatch_coverage(
    all_files: &[PassingFile],
    rust_helper_locs: &HashMap<String, String>,
    translated_bodies: &mut HashMap<String, String>,
    final_tier: &mut HashMap<String, &'static str>,
    entry_fail_map: &mut HashMap<String, (String, String, String)>,
    untranslated_files: &mut Vec<(String, String)>,
) {
    {
        let mut dangling_drops: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        loop {
            let mut rust_dispatch_names: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();
            for (unique, rel) in rust_helper_locs {
                let has_body = all_files.iter().any(|f| {
                    &f.rel_path == rel && translated_bodies.contains_key(&f.entry_fn_name)
                });
                if has_body {
                    rust_dispatch_names.insert(unique.clone());
                }
            }
            let mut hits: std::collections::BTreeMap<String, String> =
                std::collections::BTreeMap::new();
            for (fn_name, body) in translated_bodies.iter() {
                let dangling = {
                    let mut rest = body.as_str();
                    let mut found: Option<String> = None;
                    while let Some(i) = rest.find("run_fn_dyn(\"") {
                        let after = &rest[i + 12..];
                        let Some(j) = after.find('"') else { break };
                        let target = &after[..j];
                        if !rust_dispatch_names.contains(target) {
                            found = Some(target.to_string());
                            break;
                        }
                        rest = &after[j..];
                    }
                    found
                };
                if let Some(target) = dangling {
                    hits.insert(fn_name.clone(), target);
                }
            }
            if hits.is_empty() {
                break;
            }
            for (caller, target) in hits {
                translated_bodies.remove(&caller);
                dangling_drops.insert(caller, target);
            }
        }
        if !dangling_drops.is_empty() {
            println!(
                "  WARNING: {} body/bodies dropped — dangling helper dispatch \
    (no Rust implementation, no fallback):",
                dangling_drops.len()
            );
            for (caller, target) in &dangling_drops {
                println!("    WARNING: {caller} -> {target}");
            }
            // Measurement integrity: the 3.9 gate removed the body, so the
            // product has no handler for this file — but `final_tier` (and
            // therefore fn_tier_report / manifest_stats) was filled before the
            // gate ran. Leaving it at "rust" makes the report claim a body
            // that is not emitted (the exact inverse of the "first error"
            // trap: a counting gain with no product change).
            for (caller, target) in &dangling_drops {
                if let Some(f) = all_files.iter().find(|f| &f.entry_fn_name == caller) {
                    final_tier.insert(f.rel_path.clone(), "none");
                    entry_fail_map.insert(
                        f.rel_path.clone(),
                        (
                            "unsupported_syntax".to_string(),
                            "dangling_helper_dispatch".to_string(),
                            format!("dangling helper dispatch: {target}"),
                        ),
                    );
                    untranslated_files.push((
                        f.rel_path.clone(),
                        format!("dangling helper dispatch: {target}"),
                    ));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::pipeline) fn write_fn_stats_report(
    symtab: &crate::symbol_table::SymbolTable,
    all_files: &[PassingFile],
    final_tier: &HashMap<String, &'static str>,
    entry_fail_map: &HashMap<String, (String, String, String)>,
    rust_helpers: &HashMap<String, String>,
    inlined_helpers: &HashSet<String>,
    helper_fail_map: &HashMap<String, (String, String, String)>,
    output_dir: &Path,
) -> crate::fn_stats::FnTierReport {
    let fn_stats_report = {
        let corpus_files: Vec<String> = all_files.iter().map(|f| f.rel_path.clone()).collect();
        let report = crate::fn_stats::FnTierReport::build(
            symtab,
            &corpus_files,
            final_tier,
            rust_helpers,
            helper_fail_map,
            entry_fail_map,
        );
        report.print();
        // 3.76 Entry rust-readiness estimate under the helper gate.
        let entry_policy = crate::fn_stats::entry_policy_estimate(
            symtab,
            &corpus_files,
            final_tier,
            rust_helpers,
            inlined_helpers,
        );
        entry_policy.print();
        let mut md = report.markdown();
        md.push_str(&entry_policy.markdown());
        // Written to the corpus package root's `.temp/` (a local scratch dir,
        // not `src/gen/`): the report is a review artifact, not a build output.
        let md_path = std::path::Path::new(output_dir.as_os_str())
            .parent()
            .and_then(|p| p.parent())
            .unwrap_or(std::path::Path::new("."))
            .join(".temp/fn_tier_report.md");
        if let Some(dir) = md_path.parent() {
            fs::create_dir_all(dir).expect("Failed to create .temp dir");
        }
        fs::write(&md_path, md).expect("Failed to write fn_tier_report.md");
        println!("Generated {}", md_path.display());
        report
    };
    fn_stats_report
}

pub(in crate::pipeline) fn print_gate_diagnostic(
    final_tier: &HashMap<String, &'static str>,
    gate_verdict: &HashMap<String, (bool, Vec<String>)>,
) {
    {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for t in final_tier.values() {
            *counts.entry(*t).or_default() += 1;
        }
        let rust_n = *counts.get("rust").unwrap_or(&0);
        let none_n = *counts.get("none").unwrap_or(&0);
        println!(
            "Translation (Rust static tier only): {} Rust, {} uncovered",
            rust_n, none_n
        );
        let mut gp: HashMap<&str, usize> = HashMap::new();
        let mut gf: HashMap<&str, usize> = HashMap::new();
        for (rel, tier) in final_tier {
            let passed = gate_verdict.get(rel).map(|(p, _)| *p).unwrap_or(false);
            let bucket = if passed { &mut gp } else { &mut gf };
            *bucket.entry(*tier).or_default() += 1;
        }
        println!("  Gate diagnostic (verdict -> final tier):");
        println!(
            "    gate-pass -> rust: {}, uncovered: {}",
            gp.get("rust").copied().unwrap_or(0),
            gp.get("none").copied().unwrap_or(0)
        );
        println!(
            "    gate-fail -> rust: {} (promoted), uncovered: {}",
            gf.get("rust").copied().unwrap_or(0),
            gf.get("none").copied().unwrap_or(0)
        );
        let mut rule_freq: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for (passed, rules) in gate_verdict.values() {
            if !passed {
                for r in rules {
                    *rule_freq.entry(r.clone()).or_default() += 1;
                }
            }
        }
        if !rule_freq.is_empty() {
            let parts: Vec<String> = rule_freq
                .iter()
                .map(|(r, n)| format!("{}: {}", r, n))
                .collect();
            println!("  Failed-rule frequency: {}", parts.join(", "));
        }
    }
}

pub(in crate::pipeline) fn write_manifest_json(
    cfg: &TranslateConfig,
    output_dir: &Path,
    _schema: &Schema,
    translated_files: &[PassingFile],
    final_tier: &HashMap<String, &'static str>,
    fn_stats_report: &crate::fn_stats::FnTierReport,
) -> std::path::PathBuf {
    let manifest_path = output_dir.join("manifest.json");
    {
        let mut handlers = Vec::with_capacity(translated_files.len());
        for f in translated_files {
            let tier = final_tier.get(&f.rel_path).copied().unwrap_or("none");
            // The kind name is the configured one (`[[corpus.kinds]] kind`).
            let kind = cfg.corpus.kind_name_of(&f.rel_path).unwrap_or_default();
            handlers.push(serde_json::json!({
            "source": f.rel_path,
            "route_name": f.route_name,
            "kind": kind,
            "tier": tier,
            "handler": f.entry_fn_name,
            "struct_name": f.struct_name,
            }));
        }
        let mut tiers: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
        for t in final_tier.values() {
            *tiers.entry(t).or_default() += 1;
        }
        let manifest = serde_json::json!({
        "version": 1,
        "generator": "js2rust",
        "output_dir": cfg.output.dir,
        "tiers": tiers,
        "handlers": handlers,
        "function_stats": fn_stats_report.manifest_stats(),
        });
        let manifest_json =
            serde_json::to_string_pretty(&manifest).expect("serialize manifest.json");
        fs::write(&manifest_path, &manifest_json).expect("Failed to write manifest.json");
        println!(
            "Generated manifest.json: {} handlers (bridge! contract, schema v1)",
            translated_files.len()
        );
    }
    manifest_path
}

pub(in crate::pipeline) fn write_purity_audit_report(
    purity_audit: &HashMap<String, Vec<String>>,
    helper_fail_map: &HashMap<String, (String, String, String)>,
    output_dir: &Path,
) {
    if !purity_audit.is_empty() {
        let mut blocker_count: HashMap<&str, usize> = HashMap::new();
        for missing in purity_audit.values() {
            for sym in missing {
                *blocker_count.entry(sym.as_str()).or_default() += 1;
            }
        }
        let mut blockers: Vec<(&str, usize)> = blocker_count.into_iter().collect();
        blockers.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));

        let mut report = String::new();
        report.push_str("# Decision-14 purity audit (dependency_gate)\n");
        report.push_str(&format!(
            "# entries blocked from the Rust tier: {}\n",
            purity_audit.len()
        ));
        report.push_str(&format!(
            "# distinct blocking symbols: {}\n\n",
            blockers.len()
        ));
        report.push_str("== Blocker frequency (symbol -> #entries it blocks) ==\n");
        for (sym, n) in &blockers {
            report.push_str(&format!("{n}\t{sym}\n"));
        }
        report.push_str("\n== Helper Rust-translation failure categories (blocking helpers) ==\n");
        let mut cat_count: HashMap<(&str, &str), usize> = HashMap::new();
        let mut cat_syms: HashMap<(&str, &str), Vec<(&str, &str)>> = HashMap::new();
        for missing in purity_audit.values() {
            for sym in missing {
                if let Some((cat, feat, detail)) = helper_fail_map.get(sym) {
                    *cat_count.entry((cat.as_str(), feat.as_str())).or_default() += 1;
                    let syms = cat_syms.entry((cat.as_str(), feat.as_str())).or_default();
                    if !syms.iter().any(|(s, _)| s == sym) {
                        syms.push((sym.as_str(), detail.as_str()));
                    }
                }
            }
        }
        // Deterministic order everywhere: counting must not depend on the
        // (unordered) `purity_audit` iteration order.
        for syms in cat_syms.values_mut() {
            syms.sort_unstable();
        }
        let mut cats: Vec<((&str, &str), usize)> = cat_count.into_iter().collect();
        cats.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for ((cat, feat), n) in &cats {
            let syms = &cat_syms[&(*cat, *feat)];
            // Enough samples to locate every blocked helper of the small
            // categories (the batches work bucket by bucket); large categories
            // stay truncated so the report remains readable.
            const SAMPLES: usize = 8;
            let examples = syms
                .iter()
                .take(SAMPLES)
                .map(|(s, d)| {
                    if d.is_empty() {
                        s.to_string()
                    } else {
                        format!("{s} [{d}]")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            let more = if syms.len() > SAMPLES {
                format!(" (+{} more)", syms.len() - SAMPLES)
            } else {
                String::new()
            };
            report.push_str(&format!("{n}\t{cat}\t{feat}\t{examples}{more}\n"));
        }
        report.push_str("\n== Per-entry blocker chains ==\n");
        let mut entries: Vec<(&String, &Vec<String>)> = purity_audit.iter().collect();
        entries.sort();
        for (rel, missing) in &entries {
            report.push_str(&format!("{}: {}\n", rel, missing.join(", ")));
        }
        let audit_path = std::path::Path::new(output_dir.as_os_str())
            .parent()
            .and_then(|p| p.parent())
            .unwrap_or(std::path::Path::new("."))
            .join(".temp/purity_audit.txt");
        if let Some(dir) = audit_path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(&audit_path, &report);
        println!(
            "Purity audit: {} entries blocked by {} distinct untranslated symbols -> {}",
            purity_audit.len(),
            blockers.len(),
            audit_path.display()
        );
    }
}

pub(in crate::pipeline) fn rustfmt_post_pass(cfg: &TranslateConfig, output_dir: &Path) {
    if cfg.output.rustfmt {
        const FRAMEWORK_FILES: [&str; 3] = ["gen.rs", "dispatch.rs", "runtime.rs"];
        let mut rs_files: Vec<std::path::PathBuf> = WalkDir::new(output_dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "rs"))
            .map(|e| e.path().to_path_buf())
            .collect();
        rs_files.sort();
        // The hand-written helpers file lives in the output dir but is
        // maintained by humans — leave its formatting alone.
        if let Some(handlers) = &cfg.output.handlers_file {
            rs_files.retain(|p| !p.ends_with(handlers.as_str()));
        }
        match run_rustfmt(&rs_files) {
            Ok(n) => println!("rustfmt: formatted {} generated .rs file(s)", n),
            Err(e) => println!("rustfmt: skipped ({e})"),
        }
        // Framework products are formatted above like everything else; the
        // parse check stays as a cheap structural assertion on the
        // quote/prettyplease output.
        for name in FRAMEWORK_FILES {
            let path = output_dir.join(name);
            if !path.exists() {
                continue;
            }
            match fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|c| syn::parse_file(&c).map(|_| ()).map_err(|e| e.to_string()))
            {
                Ok(()) => println!("framework check: {name} parses"),
                Err(e) => println!("framework check: WARNING {name} failed to parse: {e}"),
            }
        }

        // Reserved-name gate (DESIGN_json_chain_access §6.10): generated code
        // imports the chain primitives as bare `g`/`go`/…/`K`/`X`, so a local
        // or parameter with one of those names would silently turn a call into
        // "call a Value". `rust_ident` renames them, but any emitter that
        // bypasses it must fail HERE, at codegen, not at `cargo build`.
        let mut reserved_hits: Vec<String> = Vec::new();
        for path in WalkDir::new(output_dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "rs"))
            .map(|e| e.path().to_path_buf())
        {
            let Ok(src) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(file) = syn::parse_file(&src) else {
                continue;
            };
            if let Some(name) = find_reserved_binding(&file) {
                reserved_hits.push(format!("{}: `{name}`", path.display()));
            }
        }
        if !reserved_hits.is_empty() {
            reserved_hits.sort();
            panic!(
                "reserved chain-primitive name(s) bound in generated code ({} file(s)):\n  {}",
                reserved_hits.len(),
                reserved_hits.join("\n  ")
            );
        }
    }
}
