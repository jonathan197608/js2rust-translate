//! M1 type gate: the inference verdict that sits BEFORE translation.
//!
//! The pipeline order is now `infer -> gate -> translate`:
//! - `xtranslate infer` (stage B) computes the solved types and derives the
//!   per-function defect list (all nine `ProblemKind` categories plus the
//!   R40 local-only conflict classes, which the gate counts as defects even
//!   though the ticket holds them back from the headline number).
//! - The UNIQUE function names carrying at least one defect form the drop
//!   list: a defective helper is never translated (its callers then fail
//!   the dependency gate and cascade-drop — the existing R2 mechanism), a
//!   defective entry is dropped directly.
//! - `InferMode` selects what happens when defects exist at all:
//!   `Strict` (production) refuses to run the translation step — zero type
//!   defects is a hard precondition; `Loose` (development default) skips
//!   the defective functions and translates the rest.
//!
//! The mode is environment-controlled (`JS2RUST_INFER_STRICT`), never a
//! config-file field: a repo tree must produce the same artifacts for
//! every developer, while production CI opts into the strict gate without
//! touching js2rust.toml.

use std::collections::BTreeMap;

/// Which translation follows the inference step. Read once per run from
/// `JS2RUST_INFER_STRICT` (any of `1`/`true`/`yes`, case-insensitive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferMode {
    /// Production: a non-empty defect list fails the run before translation.
    Strict,
    /// Development default: defective functions are dropped, the rest
    /// translates.
    Loose,
}

impl InferMode {
    /// Resolve the mode from the environment. Absent or unrecognized
    /// values mean `Loose` — the historical behaviour (no gate at all
    /// equals "no defects found", which also translates everything).
    pub fn from_env() -> Self {
        Self::from_env_inner(std::env::var("JS2RUST_INFER_STRICT").ok().as_deref())
    }

    fn from_env_inner(raw: Option<&str>) -> Self {
        match raw {
            // Case-insensitive truth values; anything else (including the
            // unset case) stays Loose — the historical behaviour.
            Some(v) if matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes") => {
                InferMode::Strict
            }
            _ => InferMode::Loose,
        }
    }

    pub fn is_strict(self) -> bool {
        self == InferMode::Strict
    }

    /// Display label for log lines (`strict` / `loose`).
    pub fn label(self) -> &'static str {
        match self {
            InferMode::Strict => "strict",
            InferMode::Loose => "loose",
        }
    }
}

/// A single function's defect summary: the problem categories it carries
/// (kind key -> occurrence count) plus enough of the first detail line for
/// a drop reason that names what the defect actually is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FnDefects {
    /// `ProblemKind` display key ("conflict", "value_conflict", ..) or the
    /// reserved `"local_only_conflict"` -> occurrences.
    pub kinds: BTreeMap<String, usize>,
    /// First defect detail verbatim (the ticket's phrasing, so the WARNING
    /// in the codegen log matches the repair ticket the reader holds).
    pub first_detail: String,
    /// `file:line` of that first defect, when the slot carried one.
    pub first_loc: String,
}

impl FnDefects {
    pub fn record(&mut self, kind: &str, detail: &str, loc: &str) {
        *self.kinds.entry(kind.to_string()).or_insert(0) += 1;
        if self.kinds.values().sum::<usize>() == 1 {
            self.first_detail = detail.to_string();
            self.first_loc = loc.to_string();
        }
    }

    pub fn total(&self) -> usize {
        self.kinds.values().sum()
    }

    /// The drop reason rendered into `untranslated_files` / the fn-tier
    /// report: `type_defect[conflict x2, jsdoc_mismatch x1 @ file:line]`.
    pub fn reason(&self) -> String {
        let parts: Vec<String> = self
            .kinds
            .iter()
            .map(|(k, n)| format!("{k} x{n}"))
            .collect();
        let loc = if self.first_loc.is_empty() {
            String::new()
        } else {
            format!(" @ {}", self.first_loc)
        };
        format!("type_defect[{}{loc}]", parts.join(", "))
    }
}

/// The gate the two driver paths (the CLI `xtranslate codegen` and a
/// corpus `build.rs`) evaluate before calling into translation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeGate {
    pub mode: InferMode,
    /// unique fn name -> defects. Empty means every function is clean and
    /// translation proceeds regardless of the mode.
    pub defects: BTreeMap<String, FnDefects>,
}

impl TypeGate {
    /// Load the gate from the stage-B inference artifact (`type_gate`
    /// section written by `xtranslate infer`). The mode still comes from the
    /// environment: a repo tree must not bake a mode into its artifacts.
    pub fn from_typing_json(path: &std::path::Path) -> Result<Self, String> {
        let raw =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let v: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
        let section = v
            .get("type_gate")
            .and_then(|s| s.as_object())
            .ok_or_else(|| format!("{} has no `type_gate` section", path.display()))?;
        let mut defects = BTreeMap::new();
        for (uniq, d) in section {
            let mut fd = FnDefects::default();
            if let Some(kinds) = d.get("kinds").and_then(|k| k.as_object()) {
                for (k, n) in kinds {
                    fd.kinds.insert(k.clone(), n.as_u64().unwrap_or(0) as usize);
                }
            }
            fd.first_detail = d
                .get("first_detail")
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string();
            fd.first_loc = d
                .get("first_loc")
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string();
            defects.insert(uniq.clone(), fd);
        }
        Ok(Self {
            mode: InferMode::from_env(),
            defects,
        })
    }

    /// A gate with no defects (development convenience / the historical
    /// behaviour of `translate_all_with_base`).
    pub fn clean(mode: InferMode) -> Self {
        Self {
            mode,
            defects: BTreeMap::new(),
        }
    }

    pub fn total_defects(&self) -> usize {
        self.defects.values().map(FnDefects::total).sum()
    }

    /// Convenience label for the driver's log lines.
    pub fn mode_label(&self) -> &'static str {
        self.mode.label()
    }

    /// The strict-mode refusal, rendered for a build failure: every
    /// defective function with its counts and location.
    pub fn strict_refusal(&self) -> String {
        let mut lines = vec![format!(
            "INFER STRICT: {} function(s) carry type defects ({} problem slots) — translation refused",
            self.defects.len(),
            self.total_defects()
        )];
        lines.push("fix the corpus (see docs/CORPUS_REPAIR_TICKET.md) or run with JS2RUST_INFER_STRICT unset for the loose dev mode".to_string());
        for (uniq, d) in &self.defects {
            lines.push(format!("  {uniq}: {}", d.reason()));
        }
        lines.join("\n")
    }

    /// Does `unique_name` carry a defect (helper or entry)?
    pub fn is_defective(&self, unique_name: &str) -> bool {
        self.defects.contains_key(unique_name)
    }

    /// The translated drop reason for `unique_name`, if defective.
    pub fn reason_for(&self, unique_name: &str) -> Option<String> {
        self.defects.get(unique_name).map(FnDefects::reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defects(pairs: &[(&str, usize)]) -> FnDefects {
        let mut d = FnDefects::default();
        for (k, n) in pairs {
            for _ in 0..*n {
                d.record(k, "detail", "js/redis.js:12");
            }
        }
        d
    }

    #[test]
    fn mode_reads_the_env_variable() {
        assert_eq!(InferMode::from_env_inner(None), InferMode::Loose);
        assert_eq!(InferMode::from_env_inner(Some("0")), InferMode::Loose);
        assert_eq!(InferMode::from_env_inner(Some("garbage")), InferMode::Loose);
        assert_eq!(InferMode::from_env_inner(Some("1")), InferMode::Strict);
        assert_eq!(InferMode::from_env_inner(Some("TRUE")), InferMode::Strict);
        assert_eq!(InferMode::from_env_inner(Some(" yes ")), InferMode::Strict);
    }

    #[test]
    fn gate_counts_and_renders() {
        let gate = TypeGate {
            mode: InferMode::Strict,
            defects: BTreeMap::from([(
                "routes_130_get_mobile_param".to_string(),
                defects(&[("conflict", 2), ("jsdoc_mismatch", 1)]),
            )]),
        };
        assert_eq!(gate.total_defects(), 3);
        assert!(gate.is_defective("routes_130_get_mobile_param"));
        let refusal = gate.strict_refusal();
        assert!(refusal.contains("1 function(s)"));
        assert!(refusal.contains("conflict x2, jsdoc_mismatch x1"));
        assert!(refusal.contains("@ js/redis.js:12"));
        let reason = gate.reason_for("routes_130_get_mobile_param").unwrap();
        assert_eq!(
            reason,
            "type_defect[conflict x2, jsdoc_mismatch x1 @ js/redis.js:12]"
        );
    }

    #[test]
    fn first_detail_only_latches_on_first_record() {
        let mut d = FnDefects::default();
        d.record("conflict", "first detail", "a.js:1");
        d.record("conflict", "second detail", "b.js:2");
        assert_eq!(d.total(), 2);
        assert_eq!(d.first_detail, "first detail");
        assert_eq!(d.first_loc, "a.js:1");
    }
}
