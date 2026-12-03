//! R42 entry signatures: code is the injected scalar, the payload object is a plain object. Pure move out of `sv_typing.rs` (Q1b-3); behaviour frozen.

use std::collections::{BTreeMap, BTreeSet};

use crate::infer::typing;

/// R42 (2026-12-02): the entry signature is PLATFORM CONTRACT, not a gap.
///
/// The user's statement, verified against the emitted code: every `route` is
/// called as `(code: &str, payload: &str) -> Route` and every `main` as
/// `(req: &str) -> Value`, and the three shapes that follow are what the
/// translator already emits:
///
///   `code`                      → `let code: &str`       → `Str`
///   the payload object          → `serde_json::Value`    → `AnyObj`
///   a destructured payload key  → `Option<String>`       → R41 weak string
///
/// Only the first two need a rule here; the third IS the weak default, so a
/// payload key without a declaration falls through to R41 instead of being
/// reported as a missing declaration.
///
/// The names are NOT hardcoded: `[entry] route_name`/`func_name` decide the
/// family, `[[runtime_globals]]` with `kind = "param"` names the injected
/// scalar (`code`), and the payload is the sole binding at position 1 of a
/// `route` / position 0 of a `main`. A destructuring pattern binds several
/// names at one position, which is exactly how the payload object is told
/// apart from its keys.
///
/// Returns the slots it typed, so the JSDoc draft can skip them: asking the
/// corpus owner to annotate the platform signature would ask for a line that
/// changes nothing (measured: this is the whole 159-item §4 contract chapter).
pub(crate) fn apply_entry_signature(
    cfg: &js2rust::TranslateConfig,
    st: &js2rust::symbol_table::SymbolTable,
    res: &crate::infer::engine::InferResult,
    solved: &mut [typing::Ty],
) -> BTreeSet<usize> {
    use crate::infer::typing::{SlotRole, Ty};
    let js_name_of: BTreeMap<&str, &str> = st
        .fns
        .iter()
        .map(|f| (f.unique_name.as_str(), f.js_name.as_str()))
        .collect();
    let injected: BTreeSet<&str> = cfg
        .runtime_globals
        .globals
        .iter()
        .filter(|g| g.kind == "param")
        .map(|g| g.js_name.as_str())
        .collect();
    // (owner, position) → how many names that argument binds.
    let mut bindings: BTreeMap<(&str, usize), usize> = BTreeMap::new();
    for s in &res.slots {
        if let SlotRole::Param(pos) = s.role {
            *bindings.entry((s.owner.as_str(), pos)).or_insert(0) += 1;
        }
    }

    let mut typed: BTreeSet<usize> = BTreeSet::new();
    for (i, slot) in res.slots.iter().enumerate() {
        let SlotRole::Param(pos) = slot.role else {
            continue;
        };
        // A type the corpus already proved (JSDoc, code evidence) wins.
        if !matches!(solved[i], Ty::Unknown) {
            continue;
        }
        if !res
            .fn_index
            .get(&slot.owner)
            .map(|f| f.is_entry)
            .unwrap_or(false)
        {
            continue;
        }
        let js = js_name_of.get(slot.owner.as_str()).copied().unwrap_or("");
        let sole_binding = bindings
            .get(&(slot.owner.as_str(), pos))
            .copied()
            .unwrap_or(1)
            == 1;
        let payload_pos = if js == cfg.entry.route_name {
            1
        } else if js == cfg.entry.func_name {
            0
        } else {
            usize::MAX
        };
        solved[i] = if injected.contains(slot.name.as_str()) {
            // The injected scalar is always present and always a string: the
            // emitted signature is `code: &str`.
            Ty::Str
        } else if sole_binding && pos == payload_pos {
            // The payload object arrives as JSON and is read through dynamic
            // getters, so "some object" is the honest reading.
            Ty::AnyObj
        } else {
            continue;
        };
        typed.insert(i);
    }
    typed
}
