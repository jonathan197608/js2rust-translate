//! naming.rs — module-name determination (plan §2.1).
//!
//! Deterministic pipeline: rel_path → module name, so the same corpus input
//! always yields the same `PATH_TO_MODULE` table. Three consumers:
//!   - FN_TO_MODULE  (fn_name → module_name, module_of reverse lookup)
//!   - MODULE_TO_PATH (FILE_ASTS construction at startup)
//!   - PATH_TO_MODULE (codegen rename mapping)
//!
//! Pipeline (plan §2.1, refined by the P1 audit round):
//!   Step 1  strip the `.js` extension; segment the path on '/'; delete the
//!           longest common *complete-segment* directory prefix shared by
//!           every file (never consumes a filename segment).
//!   Step 2  per segment:
//!           2.1 non-ASCII handling — keep the ASCII runs, drop the rest,
//!               and if the original segment contained any non-ASCII char
//!               the file is flagged NEED_HASH (decision 9: uniform hash
//!               suffix; "175活体成功" keeps its digits → 175).
//!           2.2 camelCase / snake word splitting (shared `snake` logic).
//!           2.3 non-[a-z0-9] chars → '_'.
//!   Step 3  normalize: join with '_', merge consecutive '_', trim '_';
//!           an empty result falls back to "m".
//!   Step 4  conflict resolution: after the whole table is built, every
//!             raw-name group with more than one file gets a short path
//!             hash appended to ALL members (uniform within the group),
//!             `raw_<5 hex>`; the full table is then re-checked for
//!             uniqueness (assert-style, enforced by the caller).

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::symbol_table::snake;

/// The full naming plan for one corpus file list.
#[derive(Debug, Default, Clone)]
pub struct NamingPlan {
    /// rel_path → module name (final, post-conflict-resolution).
    pub path_to_module: HashMap<String, String>,
    /// Raw name groups that required hash resolution, sorted (audit output).
    pub conflict_groups: Vec<(String, Vec<String>)>,
}

/// Build the module naming plan for a corpus file list (relative paths,
/// e.g. `routes/104.js`). Deterministic: same input, same output.
pub fn plan_modules(rel_paths: &[String]) -> NamingPlan {
    let mut raw_names: HashMap<String, String> = HashMap::new();
    let mut needs_hash: HashMap<String, bool> = HashMap::new();

    // ---- Step 1: segment + common directory prefix deletion ----
    let segments: Vec<(String, Vec<String>)> = rel_paths
        .iter()
        .map(|p| (p.clone(), segments_of(p)))
        .collect();
    let prefix_len = common_prefix_len(&segments);

    for (path, segs) in &segments {
        // ---- Step 2: per-segment conversion ----
        let mut parts: Vec<String> = Vec::new();
        let mut need_hash = false;
        for seg in &segs[prefix_len..] {
            // 2.1 non-ASCII: keep ASCII runs, flag the file.
            if !seg.is_ascii() {
                need_hash = true;
            }
            let ascii: String = seg.chars().filter(|c| c.is_ascii()).collect();
            if ascii.is_empty() {
                continue; // whole segment was non-ASCII; hash suffix carries identity
            }
            // 2.2/2.3 camelCase split + non-identifier chars.
            let s: String = snake(&ascii)
                .chars()
                .map(|c| {
                    if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            if !s.is_empty() {
                parts.push(s);
            }
        }

        // ---- Step 3: normalize ----
        let mut raw = parts.join("_");
        raw = collapse_underscores(&raw);
        if raw.is_empty() {
            raw = "m".to_string();
        }
        raw_names.insert(path.clone(), raw);
        needs_hash.insert(path.clone(), need_hash);
    }

    // ---- Step 4: conflict resolution (uniform hash within a group) ----
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    for (path, raw) in &raw_names {
        groups.entry(raw.clone()).or_default().push(path.clone());
    }
    let mut conflict_groups: Vec<(String, Vec<String>)> = Vec::new();
    let mut path_to_module = HashMap::with_capacity(rel_paths.len());
    for (raw, mut paths) in groups {
        paths.sort();
        let conflicted = paths.len() > 1;
        if conflicted {
            conflict_groups.push((raw.clone(), paths.clone()));
        }
        for path in &paths {
            let name = if conflicted || needs_hash[path] {
                format!("{}_{}", raw, short_path_hash(path))
            } else {
                raw.clone()
            };
            path_to_module.insert(path.clone(), name);
        }
    }
    conflict_groups.sort();

    NamingPlan {
        path_to_module,
        conflict_groups,
    }
}

/// Assert-level uniqueness check over a finished plan (§2.1 Step 4.2).
/// Returns duplicate module names, if any — the caller turns these into a
/// hard error (hash collisions are theoretically possible).
pub fn duplicates(plan: &NamingPlan) -> Vec<String> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut dup: Vec<String> = Vec::new();
    for m in plan.path_to_module.values() {
        let c = seen.entry(m.as_str()).or_default();
        *c += 1;
        if *c == 2 {
            dup.push(m.clone());
        }
    }
    dup.sort();
    dup
}

/// Path → segments with the `.js` extension stripped from the last one.
fn segments_of(rel_path: &str) -> Vec<String> {
    let path = std::path::Path::new(rel_path);
    let base = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut segs: Vec<String> = path
        .parent()
        .map(|p| {
            p.components()
                .filter_map(|c| c.as_os_str().to_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    segs.push(base);
    segs.retain(|s| !s.is_empty() && *s != "." && *s != "..");
    segs
}

/// Longest common *complete-segment* prefix shared by every file, bounded so
/// it never consumes any file's last (filename) segment. 0 when the first
/// segments already differ.
fn common_prefix_len(segments: &[(String, Vec<String>)]) -> usize {
    // §2.1 Step 1.2: deletion requires at least two files — a single-file
    // corpus has no redundant prefix.
    if segments.len() < 2 {
        return 0;
    }
    let bound = segments.iter().map(|(_, s)| s.len() - 1).min().unwrap_or(0);
    let first = &segments[0].1;
    let mut k = 0;
    while k < bound {
        let seg = &first[k];
        if segments.iter().all(|(_, s)| s.get(k) == Some(seg)) {
            k += 1;
        } else {
            break;
        }
    }
    k
}

/// Collapse runs of '_', trim leading/trailing '_'.
fn collapse_underscores(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_us = false;
    for c in s.chars() {
        if c == '_' {
            if !prev_us {
                out.push('_');
            }
            prev_us = true;
        } else {
            out.push(c);
            prev_us = false;
        }
    }
    out.trim_matches('_').to_string()
}

/// Short deterministic path hash (5 hex chars) — decision 9 suffix. Built on
/// `DefaultHasher` like the existing v1 `sanitize_slug`, so it is stable for
/// a fixed toolchain; the full table is re-checked by `duplicates`.
fn short_path_hash(path: &str) -> String {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    format!("{:05x}", (hasher.finish() & 0xfffff) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(paths: &[&str]) -> NamingPlan {
        let v: Vec<String> = paths.iter().map(|s| s.to_string()).collect();
        plan_modules(&v)
    }

    #[test]
    fn plan_examples_from_design_doc() {
        let p = plan(&[
            "routes/118.js",
            "func/controlCrmRiskCustomer.js",
            "js/util.js",
        ]);
        assert_eq!(p.path_to_module["routes/118.js"], "routes_118");
        assert_eq!(
            p.path_to_module["func/controlCrmRiskCustomer.js"],
            "func_control_crm_risk_customer"
        );
        assert_eq!(p.path_to_module["js/util.js"], "js_util");
        assert!(p.conflict_groups.is_empty());
        assert!(duplicates(&p).is_empty());
    }

    #[test]
    fn mixed_nonascii_keeps_ascii_runs_and_flags_hash() {
        // Corpus must span dirs, otherwise `routes/` looks like a shared
        // prefix and gets deleted (same condition as production input).
        let p = plan(&["routes/175活体成功.js", "js/sync.js", "func/main.js"]);
        let m = &p.path_to_module["routes/175活体成功.js"];
        // digits survive, non-ASCII flags the uniform hash suffix
        assert!(m.starts_with("routes_175_"), "got {m}");
        assert_eq!(m.len(), "routes_175_".len() + 5);
    }

    #[test]
    fn all_nonascii_stem_falls_back_to_dir_plus_hash() {
        let p = plan(&["routes/放弃处理.js", "js/sync.js", "func/main.js"]);
        let m = &p.path_to_module["routes/放弃处理.js"];
        assert!(m.starts_with("routes_"), "got {m}");
        assert_eq!(m.len(), "routes_".len() + 5);
    }

    #[test]
    fn same_numeric_prefix_chinese_names_conflict_and_hash() {
        // 119撤单修改信息.js and 119整单作废.js both reduce to routes_119
        let p = plan(&[
            "routes/119撤单修改信息.js",
            "routes/119整单作废.js",
            "js/sync.js",
            "func/main.js",
        ]);
        let a = &p.path_to_module["routes/119撤单修改信息.js"];
        let b = &p.path_to_module["routes/119整单作废.js"];
        assert_ne!(a, b, "conflict must be resolved");
        assert!(a.starts_with("routes_119_") && a.len() == "routes_119_".len() + 5);
        assert_eq!(p.conflict_groups.len(), 1);
        assert_eq!(p.conflict_groups[0].0, "routes_119");
    }

    #[test]
    fn cross_dir_same_stem_conflicts() {
        let p = plan(&["a/x.js", "b/x.js"]);
        let a = &p.path_to_module["a/x.js"];
        let b = &p.path_to_module["b/x.js"];
        assert_ne!(a, b);
        // Dir segments differ, so raw names a_x / b_x are already unique —
        // no hash needed.
        assert_eq!(a, "a_x");
        assert_eq!(b, "b_x");
        assert!(p.conflict_groups.is_empty());
    }

    #[test]
    fn common_dir_prefix_is_deleted() {
        // Every file sits under data/… — the shared "data" segment must
        // vanish so the name is routes_*, not data_routes_*.
        let p = plan(&["data/routes/118.js", "data/js/util.js", "data/func/main.js"]);
        assert_eq!(p.path_to_module["data/routes/118.js"], "routes_118");
        assert_eq!(p.path_to_module["data/js/util.js"], "js_util");
    }

    #[test]
    fn prefix_never_consumes_filenames() {
        // A corpus entirely within one dir: the shared dir segment IS the
        // common prefix and gets deleted; filenames stay intact.
        let p = plan(&["js/sync.js", "js/util.js"]);
        assert_eq!(p.path_to_module["js/sync.js"], "sync");
        assert_eq!(p.path_to_module["js/util.js"], "util");
        // The real corpus spans js/ + routes/ + func/, so nothing is common
        // and dir segments survive.
        let p = plan(&["js/sync.js", "routes/104.js"]);
        assert_eq!(p.path_to_module["js/sync.js"], "js_sync");
    }

    #[test]
    fn determinism_same_input_same_output() {
        let paths = ["routes/104.js", "js/sync.js", "func/ai_gen.js"];
        let a = plan(&paths);
        let b = plan(&paths);
        assert_eq!(a.path_to_module, b.path_to_module);
    }

    #[test]
    fn snake_only_names_pass_through_with_dir() {
        let p = plan(&["func/create_sms.js", "js/sync.js", "routes/104.js"]);
        assert_eq!(p.path_to_module["func/create_sms.js"], "func_create_sms");
    }
}
