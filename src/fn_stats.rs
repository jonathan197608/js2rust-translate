//! fn_stats.rs — function-granularity translation statistics.
//!
//! Answers "how much of the corpus executes as compiled Rust?" at the
//! FUNCTION level (the file-level `final_tier` map hides helper detail):
//!
//! - Every top-level fn in every corpus file (routes/ + func/) gets a
//!   `FnTierRecord` built from the symbol table + two collection points in
//!   `translate_all_with_base`:
//!     1. P5a helper pass  — per-helper Rust success/failure
//!     2. section 3.5 loop — per-file entry Rust outcome (`rust` / dropped)
//!
//! Role classification (call-graph based, from `SymbolTable::called_fns`):
//!   - helper : the fn is called at least once by another top-level fn
//!     (self-recursion excluded)
//!   - entry  : the fn is never called by another fn (a root — including
//!     the file's dispatch entry `route`/`main` and dead, never-called fns)
//!
//! Tier rules (there is no script fallback, so there are exactly two):
//!   - entry  -> `rust` when its file compiled, else `none` (dropped from
//!     the dispatch table).
//!   - helper -> `rust` when it has a P5a Rust translation (reached through
//!     the gen.rs `has_rust_helper` / `run_rust_fn` dispatcher, which is
//!     pure Rust→Rust), otherwise `none`.
//!
//! Output: stdout summary, `fn_tier_report.md`, and a `function_stats`
//! object merged into manifest.json.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use crate::symbol_table::SymbolTable;

/// The tier a function actually executes on at runtime.
///
/// Two values, not three: there is no script fallback, so a fn either exists
/// as compiled Rust or does not exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FnTier {
    /// Compiled into the Rust handler binary.
    Rust,
    /// No handler generated — the file was dropped from the dispatch table.
    None,
}

impl FnTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            FnTier::Rust => "rust",
            FnTier::None => "none",
        }
    }
}

/// One function's translation outcome.
#[derive(Debug, Clone)]
pub struct FnTierRecord {
    /// Module-unique snake name (symbol table).
    pub unique_name: String,
    /// Relative corpus path, e.g. `routes/164.js`.
    pub rel_path: String,
    /// Original JS function name.
    pub js_name: String,
    /// True for the file's dispatch entry fn (`route` / `main`) — the
    /// pipeline's name-based flag, kept for failure attribution.
    pub is_entry: bool,
    /// Call-graph role: true when the fn is called at least once by another
    /// top-level fn (self-recursion excluded); false = entry/root.
    pub is_helper: bool,
    /// Top-level directory: `routes` / `func`.
    pub dir: String,
    pub tier: FnTier,
    /// Why the RUST translation attempt failed (category from
    /// `TranslateError::category()`), when one was attempted and failed.
    pub fail_category: Option<String>,
    /// Feature-level tag (`feature_name()` — e.g. `await_expression_position`).
    pub fail_feature: Option<String>,
    /// Full display message (includes line + snippet).
    pub fail_detail: Option<String>,
}

/// Aggregate counters for one (tier × role) cell.
#[derive(Debug, Clone, Copy, Default)]
struct Cell {
    entry: usize,
    helper: usize,
}

impl Cell {
    fn total(&self) -> usize {
        self.entry + self.helper
    }
}

/// Build + summarize function-tier statistics.
pub struct FnTierReport {
    pub records: Vec<FnTierRecord>,
}

impl FnTierReport {
    /// Build records from the symbol table + pipeline collection maps.
    ///
    /// - `corpus_files` — rel_paths of every corpus file considered
    ///   (routes/ + func/, gate-pass and gate-fail alike).
    /// - `final_tier` — per-file outcome from the 3.5/3.7 loops.
    /// - `rust_helpers` — unique_name -> rust_fn for P5a-translated helpers.
    /// - `helper_fails` — unique_name -> (category, feature, detail).
    /// - `entry_fails` — rel_path -> (category, feature, detail) of the
    ///   Rust-tier attempt on the file's entry fn.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        symtab: &SymbolTable,
        corpus_files: &[String],
        final_tier: &HashMap<String, &'static str>,
        rust_helpers: &HashMap<String, String>,
        helper_fails: &HashMap<String, (String, String, String)>,
        entry_fails: &HashMap<String, (String, String, String)>,
    ) -> Self {
        let mut records = Vec::new();
        for rel in corpus_files {
            let Some(file_entry) = symtab.file(rel) else {
                continue;
            };
            let file_tier = final_tier.get(rel).copied().unwrap_or("none");
            let dir = rel.split('/').next().unwrap_or("?").to_string();
            for &fidx in &file_entry.fn_indices {
                let fsym = &symtab.fns[fidx];
                // Call-graph role: helper = called by another top-level fn.
                let is_helper = symtab.called_fns.contains(&fsym.unique_name);
                let (tier, fail) = match file_tier {
                    // Entry/root fns travel with the file's tier; helpers with
                    // a successful P5a Rust translation execute as Rust (a
                    // same-tier direct call, or the gen.rs `run_rust_fn`
                    // dispatcher, which is pure Rust→Rust).
                    "rust" => {
                        if !is_helper || rust_helpers.contains_key(&fsym.unique_name) {
                            (FnTier::Rust, None)
                        } else {
                            // No Rust translation and no fallback left: the
                            // helper exists only in the dropped script.
                            let f = helper_fails.get(&fsym.unique_name);
                            (FnTier::None, f)
                        }
                    }
                    // The file was dropped from dispatch (a file the Rust
                    // tier cannot translate has no fallback at all). Its
                    // helpers may still
                    // carry a successful P5a Rust translation, and those stay
                    // reachable through the gen.rs `has_rust_helper` /
                    // `run_rust_fn` dispatcher — so they really do execute as
                    // Rust and must be counted as such.
                    "none" => {
                        if rust_helpers.contains_key(&fsym.unique_name) {
                            (FnTier::Rust, None)
                        } else {
                            (FnTier::None, None)
                        }
                    }
                    _ => (FnTier::None, None),
                };
                // The file's dispatch entry fn records the Rust attempt's
                // failure reason (that failure is what pushed the file down).
                let fail = if fsym.is_entry && file_tier != "rust" {
                    entry_fails.get(rel).or(fail)
                } else {
                    fail
                };
                let (fail_category, fail_feature, fail_detail) = match fail {
                    Some((c, f, d)) => (Some(c.clone()), Some(f.clone()), Some(d.clone())),
                    None => (None, None, None),
                };
                records.push(FnTierRecord {
                    unique_name: fsym.unique_name.clone(),
                    rel_path: rel.clone(),
                    js_name: fsym.js_name.clone(),
                    is_entry: fsym.is_entry,
                    is_helper,
                    dir: dir.clone(),
                    tier,
                    fail_category,
                    fail_feature,
                    fail_detail,
                });
            }
        }
        FnTierReport { records }
    }

    /// Tier × role counters.
    fn cells(&self) -> BTreeMap<&'static str, Cell> {
        let mut cells: BTreeMap<&'static str, Cell> = BTreeMap::new();
        for r in &self.records {
            let c = cells.entry(r.tier.as_str()).or_default();
            if r.is_helper {
                c.helper += 1;
            } else {
                c.entry += 1;
            }
        }
        cells
    }

    /// Failure histogram: (category, feature) -> (count, example records).
    fn fail_histogram(&self) -> Vec<((String, String), usize, Vec<&FnTierRecord>)> {
        let mut map: BTreeMap<(String, String), (usize, Vec<&FnTierRecord>)> = BTreeMap::new();
        for r in &self.records {
            let (Some(cat), Some(feat)) = (&r.fail_category, &r.fail_feature) else {
                continue;
            };
            let e = map
                .entry((cat.clone(), feat.clone()))
                .or_insert((0, Vec::new()));
            e.0 += 1;
            if e.1.len() < 3 {
                e.1.push(r);
            }
        }
        let mut v: Vec<_> = map.into_iter().map(|(k, (n, ex))| (k, n, ex)).collect();
        // Descending by count — `sort_by_key` needs a reversed key.
        v.sort_by_key(|t| std::cmp::Reverse(t.1));
        v
    }

    /// Print the stdout summary.
    pub fn print(&self) {
        let total = self.records.len();
        if total == 0 {
            println!("Function stats: no corpus functions found");
            return;
        }
        let cells = self.cells();
        let rust = cells.get("rust").map(|c| c.total()).unwrap_or(0);
        println!("\n=== Function-Level Translation Stats ===");
        println!("  Total fns: {total}");
        for (tier, c) in &cells {
            println!(
                "  {:>5}: {:>4} (entry {}, helper {}) — {:.1}%",
                tier,
                c.total(),
                c.entry,
                c.helper,
                c.total() as f64 / total as f64 * 100.0
            );
        }
        println!("  Rust ratio: {:.1}%", rust as f64 / total as f64 * 100.0);

        // Per-directory (routes / func) breakdown.
        for dir in ["routes", "func"] {
            let in_dir: Vec<_> = self.records.iter().filter(|r| r.dir == dir).collect();
            if in_dir.is_empty() {
                continue;
            }
            let n = in_dir.len();
            let r = in_dir.iter().filter(|r| r.tier == FnTier::Rust).count();
            let e = in_dir.iter().filter(|r| r.is_entry).count();
            let er = in_dir
                .iter()
                .filter(|r| r.is_entry && r.tier == FnTier::Rust)
                .count();
            println!(
                "  {dir}: {r}/{n} Rust ({:.1}%), entry {er}/{e}",
                r as f64 / n as f64 * 100.0
            );
        }

        let hist = self.fail_histogram();
        if !hist.is_empty() {
            println!("  Rust-attempt failures (category::feature):");
            for ((cat, feat), n, _) in hist.iter().take(15) {
                println!("    {cat}::{feat}: {n}");
            }
        }
    }

    /// Generate the markdown report.
    pub fn markdown(&self) -> String {
        let mut out = String::new();
        let total = self.records.len();
        out.push_str("# Function-Level Translation Report\n\n");
        out.push_str(concat!(
            "Per-function tier statistics. Roles are call-graph based: helper = called at least once by another top-level fn ",
            "(self-recursion excluded); entry = never called by another fn (the file's `route`/`main` root, and dead never-called fns).\n\n"
        ));

        // -- summary -------------------------------------------------------
        out.push_str("## Summary\n\n");
        out.push_str("| Tier | Entry | Helper | Total | Ratio |\n|---|---:|---:|---:|---:|\n");
        let cells = self.cells();
        for (tier, c) in &cells {
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {:.1}% |",
                tier,
                c.entry,
                c.helper,
                c.total(),
                c.total() as f64 / total.max(1) as f64 * 100.0
            );
        }
        let rust = cells.get("rust").map(|c| c.total()).unwrap_or(0);
        let _ = writeln!(
            out,
            "\n**Rust ratio: {:.1}%** ({rust}/{total} fns)\n",
            rust as f64 / total.max(1) as f64 * 100.0
        );

        // -- per-directory ---------------------------------------------------
        out.push_str("## By directory\n\n");
        out.push_str("| dir | fns | Rust | None | Rust ratio |\n|---|---:|---:|---:|---:|\n");
        let mut dirs: BTreeMap<&str, [usize; 3]> = BTreeMap::new();
        for r in &self.records {
            let d = dirs.entry(r.dir.as_str()).or_default();
            d[0] += 1;
            match r.tier {
                FnTier::Rust => d[1] += 1,
                FnTier::None => d[2] += 1,
            }
        }
        for (dir, d) in &dirs {
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {:.1}% |",
                dir,
                d[0],
                d[1],
                d[2],
                d[1] as f64 / d[0].max(1) as f64 * 100.0
            );
        }
        out.push('\n');

        // -- failure histogram ------------------------------------------------
        let hist = self.fail_histogram();
        if !hist.is_empty() {
            out.push_str("## Rust-attempt failure histogram (category × feature)\n\n");
            out.push_str("| category::feature | count | examples |\n|---|---:|---|\n");
            for ((cat, feat), n, examples) in &hist {
                let ex = examples
                    .iter()
                    .map(|r| format!("{}::{}", r.rel_path, r.js_name))
                    .collect::<Vec<_>>()
                    .join("<br>");
                let _ = writeln!(out, "| {cat}::{feat} | {n} | {ex} |");
            }
            out.push('\n');

            out.push_str("## Failure details (one line per failing fn)\n\n");
            out.push_str("```\n");
            for r in self.records.iter().filter(|r| r.fail_detail.is_some()) {
                let _ = writeln!(
                    out,
                    "{}::{} [{}::{}] {}",
                    r.rel_path,
                    r.js_name,
                    r.fail_category.as_deref().unwrap_or("?"),
                    r.fail_feature.as_deref().unwrap_or("?"),
                    r.fail_detail.as_deref().unwrap_or("")
                );
            }
            out.push_str("```\n\n");
        }

        // -- per-file table ----------------------------------------------------
        out.push_str("## Per-file breakdown\n\n");
        out.push_str("| file | fns | rust | none |\n|---|---:|---:|---:|\n");
        let mut files: BTreeMap<&str, [usize; 3]> = BTreeMap::new();
        for r in &self.records {
            let d = files.entry(r.rel_path.as_str()).or_default();
            d[0] += 1;
            match r.tier {
                FnTier::Rust => d[1] += 1,
                FnTier::None => d[2] += 1,
            }
        }
        for (f, d) in &files {
            let _ = writeln!(out, "| {} | {} | {} | {} |", f, d[0], d[1], d[2]);
        }
        out
    }

    /// The `function_stats` object embedded into manifest.json.
    pub fn manifest_stats(&self) -> serde_json::Value {
        let total = self.records.len();
        let cells = self.cells();
        let tier_obj = |t: &str| {
            let c = cells.get(t).copied().unwrap_or_default();
            serde_json::json!({ "entry": c.entry, "helper": c.helper, "total": c.total() })
        };
        let rust = cells.get("rust").map(|c| c.total()).unwrap_or(0);
        let hist = self.fail_histogram();
        serde_json::json!({
            "version": 1,
            "total_fns": total,
            "rust_ratio": if total > 0 { rust as f64 / total as f64 } else { 0.0 },
            "tiers": {
                "rust": tier_obj("rust"),
                "none": tier_obj("none"),
            },
            "fail_histogram": hist.iter().map(|((cat, feat), n, examples)| {
                serde_json::json!({
                    "category": cat,
                    "feature": feat,
                    "count": n,
                    "examples": examples.iter().map(|r| format!("{}::{}", r.rel_path, r.js_name)).collect::<Vec<_>>(),
                })
            }).collect::<Vec<_>>(),
        })
    }
}

// ============================================================================
// Entry rust-readiness under helper gate (estimate)
// ============================================================================

/// Helper gate policy (two-tier world: an entry is either `rust` or `none`):
///   R1 helper: a helper is rust-tier when its own body translates; a helper
///              without a Rust translation is `none` and every caller that
///              needs it is demoted with it (no carrier script, no
///              second-form fallback).
///   R2 entry : the entry's Rust translation is attempted only when every
///              helper it calls — transitively — has a Rust translation
///              (imported js/-module fns count as rust: they are native
///              Host functions), and the entry only READS globals
///              (no assignment / update / in-place mutation of a
///              module-level binding).
///   R3 entry : once the gate passes, the entry body is translated to Rust;
///              if the body's syntax is not translatable yet the entry is
///              `none` — its remaining blocker is entry-body syntax, not
///              the gate. Expression-level gaps inside a translatable body
///              are handled by expression fallback, not by demoting the fn.
#[derive(Debug, Default)]
pub struct EntryPolicyStats {
    /// Entries in the corpus (one per file: `route` / `main`).
    pub total_entries: usize,
    /// Entries whose file is rust-tier today (body translates + gate passed).
    pub rust_today: usize,
    /// Entries that pass the gate AND are rust-tier today.
    pub gate_ready: usize,
    /// rust-today entries blocked by at least one helper without a rust
    /// translation in the transitive closure.
    pub blocked_helpers: usize,
    /// rust-today entries that write globals.
    pub blocked_globals: usize,
    /// `none`-tier entries that would pass both gate conditions — their only
    /// remaining blocker is entry-body syntax.
    pub syntax_blocked_passing_gate: usize,
    /// Human-readable examples for the blocked buckets.
    pub examples: Vec<String>,
}

impl EntryPolicyStats {
    /// Entry rust ratio today (rust-tier entries / entries).
    pub fn ratio_today(&self) -> f64 {
        self.rust_today as f64 / self.total_entries.max(1) as f64 * 100.0
    }

    /// Estimated entry rust ratio under the gate policy.
    pub fn ratio_gate(&self) -> f64 {
        self.gate_ready as f64 / self.total_entries.max(1) as f64 * 100.0
    }

    pub fn print(&self) {
        println!("\n=== Entry Rust-Readiness under helper gate (estimate) ===");
        println!("  Entries: {}", self.total_entries);
        println!(
            "  Rust today: {} ({:.1}%)",
            self.rust_today,
            self.ratio_today()
        );
        println!(
            "  Rust under gate: {} ({:.1}%)",
            self.gate_ready,
            self.ratio_gate()
        );
        println!(
            "  Demoted by gate: helpers {} + globals {} = {}",
            self.blocked_helpers,
            self.blocked_globals,
            self.blocked_helpers + self.blocked_globals
        );
        println!(
            "  none-tier entries already passing both gates (syntax-blocked only): {}",
            self.syntax_blocked_passing_gate
        );
        for e in self.examples.iter().take(10) {
            println!("    {e}");
        }
    }

    pub fn markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("## Entry rust-readiness under helper gate (estimate)\n\n");
        out.push_str(concat!(
            "Rules: R1 a helper is rust-tier when its own body translates (a helper with no Rust translation is `none`, ",
            "and every caller needing it is demoted with it); ",
            "R2 entry attempts rust only when every transitively-called helper has a rust translation ",
            "(imported js/-module fns count as rust Host fns) and the entry only reads globals; ",
            "R3 once the gate passes the entry body is translated to Rust — a `none` entry that already passes both gates ",
            "is blocked by entry-body syntax only (its expression-level gaps go through expression fallback, not demotion).\n\n"
        ));
        out.push_str("| metric | count | ratio |\n|---|---:|---:|\n");
        let _ = writeln!(out, "| entries | {} | — |", self.total_entries);
        let _ = writeln!(
            out,
            "| rust today | {} | {:.1}% |",
            self.rust_today,
            self.ratio_today()
        );
        let _ = writeln!(
            out,
            "| rust under gate (estimate) | {} | {:.1}% |",
            self.gate_ready,
            self.ratio_gate()
        );
        let _ = writeln!(
            out,
            "| demoted: helper without rust translation | {} | — |",
            self.blocked_helpers
        );
        let _ = writeln!(
            out,
            "| demoted: writes globals | {} | — |",
            self.blocked_globals
        );
        let _ = writeln!(
            out,
            "| none-tier entries passing both gates (syntax-blocked only) | {} | — |",
            self.syntax_blocked_passing_gate
        );
        if !self.examples.is_empty() {
            out.push_str("\nBlocked examples:\n\n```\n");
            for e in &self.examples {
                let _ = writeln!(out, "{e}");
            }
            out.push_str("```\n");
        }
        out
    }
}

/// R2 policy gate (helper gate policy): a file may attempt the Rust tier for
/// its entry only when
///   1. every transitively-called corpus helper has a Rust translation
///      (native Host fns outside the corpus don't block), and
///   2. the entry itself only reads mutable globals (no writes).
///
/// `Ok(())` = gate passed, Rust attempt allowed. `Err(reason)` = gate
/// blocked; the reason is recorded as the entry's failure attribution.
pub fn entry_gate(
    symtab: &SymbolTable,
    rust_helpers: &HashMap<String, String>,
    rel_path: &str,
    corpus_files: &[String],
) -> Result<(), String> {
    entry_gate_detail(
        symtab,
        rust_helpers,
        &HashSet::new(),
        rel_path,
        corpus_files,
    )
    .map_err(|(why, _)| why)
}

/// Full-detail variant of [`entry_gate`]: on failure returns the human
/// why-string AND the complete list of untranslated symbols blocking the
/// entry (the decision-14 purity audit consumes the full list — the
/// why-string alone truncates to 6).
pub fn entry_gate_detail(
    symtab: &SymbolTable,
    rust_helpers: &HashMap<String, String>,
    inlined_helpers: &HashSet<String>,
    rel_path: &str,
    corpus_files: &[String],
) -> Result<(), (String, Vec<String>)> {
    let Some(fe) = symtab.file(rel_path) else {
        return Ok(());
    };
    let Some(&eidx) = fe.fn_indices.iter().find(|&&i| symtab.fns[i].is_entry) else {
        return Ok(());
    };
    let fsym = &symtab.fns[eidx];

    let fn_index: HashMap<&str, usize> = symtab
        .fns
        .iter()
        .enumerate()
        .map(|(i, f)| (f.unique_name.as_str(), i))
        .collect();
    let corpus_set: HashSet<&str> = corpus_files.iter().map(|s| s.as_str()).collect();

    // Transitive helper closure (self-edges already excluded).
    let mut seen: HashSet<&str> = HashSet::new();
    let mut queue: Vec<&str> = fsym.callee_fns.iter().map(|s| s.as_str()).collect();
    while let Some(u) = queue.pop() {
        if !seen.insert(u) {
            continue;
        }
        if let Some(&i) = fn_index.get(u) {
            for c in &symtab.fns[i].callee_fns {
                queue.push(c.as_str());
            }
        }
    }

    let mut missing: Vec<&str> = seen
        .iter()
        .filter(|u| {
            if rust_helpers.contains_key(**u) {
                return false;
            }
            // N19: a thunk combinator has no Rust body — its call sites are
            // folded, so it is not a missing helper.
            if inlined_helpers.contains(**u) {
                return false;
            }
            match fn_index.get(**u) {
                Some(&i) => {
                    let callee = &symtab.fns[i];
                    if corpus_set.contains(callee.rel_path.as_str()) {
                        // Corpus helper without a Rust translation.
                        true
                    } else {
                        // N16 fail-closed: an imported js/ module fn (lib
                        // layer) counts as rust ONLY when it actually
                        // translated this run — the handwritten fallback
                        // module is gone, so an untranslated lib fn is a
                        // hard blocker named after the callee.
                        crate::host_table::is_untranslated_lib_callee(&callee.js_name)
                    }
                }
                None => false, // unknown fn: treated as native Host fn
            }
        })
        .copied()
        .collect();
    missing.sort_unstable();

    let mut why = Vec::new();
    if !missing.is_empty() {
        let shown: Vec<&str> = missing.iter().take(6).copied().collect();
        why.push(format!(
            "helpers missing rust translation: {}{}",
            shown.join(", "),
            if missing.len() > 6 {
                format!(" (+{} more)", missing.len() - 6)
            } else {
                String::new()
            }
        ));
    }
    if fsym.writes_globals {
        why.push("entry writes mutable globals".to_string());
    }
    if why.is_empty() {
        Ok(())
    } else {
        let full_missing: Vec<String> = missing.iter().map(|s| s.to_string()).collect();
        Err((why.join("; "), full_missing))
    }
}

/// Estimate the entry rust ratio under the helper gate policy.
///
/// The gate is applied to the CURRENT per-file tier outcome: an entry
/// counts as gate-ready when its file is rust-tier today and it passes the
/// gate (all transitive helpers rust-translated or native Host fns; no
/// global writes). `none`-tier entries stay below rust — their blockers
/// are entry-body syntax gaps, which the gate policy does not change — but
/// those already passing both gates are counted separately as the
/// syntax-blocked headroom.
pub fn entry_policy_estimate(
    symtab: &SymbolTable,
    corpus_files: &[String],
    final_tier: &HashMap<String, &'static str>,
    rust_helpers: &HashMap<String, String>,
    inlined_helpers: &HashSet<String>,
) -> EntryPolicyStats {
    // unique_name -> fn index, for closure traversal.
    let fn_index: HashMap<&str, usize> = symtab
        .fns
        .iter()
        .enumerate()
        .map(|(i, f)| (f.unique_name.as_str(), i))
        .collect();
    // Corpus rel_paths: a callee OUTSIDE the corpus is an imported js/
    // module fn — a native Host function (rust) by construction.
    let corpus_set: HashSet<&str> = corpus_files.iter().map(|s| s.as_str()).collect();

    let mut stats = EntryPolicyStats::default();
    for rel in corpus_files {
        let Some(fe) = symtab.file(rel) else {
            continue;
        };
        let file_tier = final_tier.get(rel).copied().unwrap_or("none");
        for &fidx in &fe.fn_indices {
            let fsym = &symtab.fns[fidx];
            if !fsym.is_entry {
                continue;
            }
            stats.total_entries += 1;
            if file_tier == "rust" {
                stats.rust_today += 1;
            }

            // Transitive helper closure (self-edges already excluded).
            let mut seen: HashSet<&str> = HashSet::new();
            let mut queue: Vec<&str> = fsym.callee_fns.iter().map(|s| s.as_str()).collect();
            while let Some(u) = queue.pop() {
                if !seen.insert(u) {
                    continue;
                }
                if let Some(&i) = fn_index.get(u) {
                    for c in &symtab.fns[i].callee_fns {
                        queue.push(c.as_str());
                    }
                }
            }

            // Gate 1: every closure helper has a rust translation, or is a
            // native Host fn (outside the corpus).
            let missing: Vec<&str> = seen
                .iter()
                .filter(|u| {
                    if rust_helpers.contains_key(**u) {
                        return false;
                    }
                    // N19: a thunk combinator has no Rust body — its call
                    // sites are folded, so it is not a missing helper.
                    if inlined_helpers.contains(**u) {
                        return false;
                    }
                    match fn_index.get(**u) {
                        Some(&i) => {
                            let callee = &symtab.fns[i];
                            if corpus_set.contains(callee.rel_path.as_str()) {
                                true
                            } else {
                                // N16 fail-closed: same lib-layer rule as
                                // `entry_gate_detail`.
                                crate::host_table::is_untranslated_lib_callee(&callee.js_name)
                            }
                        }
                        None => false, // unknown fn: treat as non-blocking
                    }
                })
                .copied()
                .collect();
            // Gate 2: entry only reads globals.
            let writes_globals = fsym.writes_globals;

            let gate_ok = missing.is_empty() && !writes_globals;
            match file_tier {
                "rust" => {
                    if gate_ok {
                        stats.gate_ready += 1;
                    } else {
                        let mut why = String::new();
                        if !missing.is_empty() {
                            stats.blocked_helpers += 1;
                            why.push_str(&format!(
                                "missing rust: {}",
                                missing
                                    .iter()
                                    .take(4)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ));
                        }
                        if writes_globals {
                            stats.blocked_globals += 1;
                            if !why.is_empty() {
                                why.push_str("; ");
                            }
                            why.push_str("writes globals");
                        }
                        stats
                            .examples
                            .push(format!("{}::{} — {}", rel, fsym.js_name, why));
                    }
                }
                _ if gate_ok => {
                    stats.syntax_blocked_passing_gate += 1;
                }
                _ => {}
            }
        }
    }
    stats
}
