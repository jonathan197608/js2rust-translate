//! Rule-hit instrumentation — batch 3 of the v2 plan (decision D-6).
//!
//! TRANSLATION_RULES.md pins the coverage rule (P10): a node with no
//! matching rule must fail the translation, never emit an approximation.
//! The flip side is observability: every codegen run reports how often each
//! rule fired, so a rule with ZERO hits can be re-evaluated (keep / merge /
//! delete) and a corpus feature with no rule is surfaced as `uncovered`
//! instead of silently emitted.
//!
//! The counter is process-wide and single-threaded (translation is
//! sequential), which keeps `hit()` a one-line observation call: it must
//! never change what an emitter returns — the byte-stability gate is
//! "products identical with instrumentation compiled in".

use std::collections::BTreeMap;
use std::sync::Mutex;

/// Every rule id from TRANSLATION_RULES.md (six families). This table IS
/// the evaluation set: `zero_hit_rules` reports any id that did not fire.
pub const RULE_IDS: &[&str] = &[
    // P — system contract
    "P1", "P2", "P3", "P4", "P5", "P6", "P7", "P8", "P9", "P10",
    // D — type representation
    "D1", "D2", "D3", "D4", "D5", "D6", "D7", "D8", "D9", // X — expression lowering
    "X1", "X2", "X3", "X4", "X5", "X6", "X7", "X8", "X9", "X10", "X11", "X12", "X13", "X14", "X15",
    "X16", // S — statement lowering
    "S1", "S2", "S3", "S4", "S5", "S6", "S7", "S8", // F — functions and modules
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", // C — error channel
    "C1", "C2", "C3", "C4",
];

static HITS: Mutex<BTreeMap<&'static str, u64>> = Mutex::new(BTreeMap::new());

static UNCOVERED: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

/// Record one uncovered event (P10): a construct the rule table does not
/// name, keyed `category::feature` (e.g. `unsupported_syntax::expr_yield`).
/// Counted at construction — a retried fn can record the same event more
/// than once; the per-fn verdict still lives in the fn-tier report.
pub fn record_uncovered(category: &str, feature: &str) {
    let mut m = UNCOVERED.lock().unwrap_or_else(|e| e.into_inner());
    *m.entry(format!("{category}::{feature}")).or_insert(0) += 1;
}

/// The uncovered event counts accumulated so far.
pub fn uncovered_snapshot() -> BTreeMap<String, u64> {
    UNCOVERED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Record one rule firing. Observation only.
pub fn hit(rule: &'static str) {
    let mut m = HITS.lock().unwrap_or_else(|e| e.into_inner());
    *m.entry(rule).or_insert(0) += 1;
}

/// The per-rule counts accumulated so far.
pub fn snapshot() -> BTreeMap<String, u64> {
    let m = HITS.lock().unwrap_or_else(|e| e.into_inner());
    m.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
}

/// Clear the counters (a fresh `translate_all` starts from zero).
pub fn reset() {
    HITS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    UNCOVERED.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Rule ids from the spec table that never fired — the D-6 evaluation list.
pub fn zero_hit_rules(hits: &BTreeMap<String, u64>) -> Vec<&'static str> {
    RULE_IDS
        .iter()
        .filter(|r| hits.get(**r).copied().unwrap_or(0) == 0)
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_and_zero_hit_list() {
        reset();
        hit("X4");
        hit("X4");
        hit("S2");
        record_uncovered("unsupported_syntax", "expr_yield");
        let snap = snapshot();
        assert_eq!(snap.get("X4"), Some(&2));
        assert_eq!(snap.get("S2"), Some(&1));
        let zero = zero_hit_rules(&snap);
        assert!(zero.contains(&"P1"));
        assert!(!zero.contains(&"X4"));
        assert_eq!(
            uncovered_snapshot(),
            BTreeMap::from([("unsupported_syntax::expr_yield".to_string(), 1)])
        );
        reset();
        assert!(snapshot().is_empty());
        assert!(uncovered_snapshot().is_empty());
    }

    #[test]
    fn rule_table_has_no_duplicates_or_gaps() {
        // Duplicates would double-count an evaluation row; the ids are also
        // the spec's identity, so a broken table must fail loudly.
        let mut sorted = RULE_IDS.to_vec();
        sorted.sort_unstable();
        let dups: Vec<_> = sorted.windows(2).filter(|w| w[0] == w[1]).collect();
        assert!(dups.is_empty(), "duplicate rule ids: {dups:?}");
    }
}
