//! R21/N3 host-call reverse inference: a field read off a host result is typed by the scalar use seen at every other site. Pure move out of `sv_typing.rs` (Q1b-3); behaviour frozen.

use std::collections::BTreeMap;

use crate::infer::typing;

/// R21 / N3: host-call reverse inference over response FIELDS.
///
/// `const res = await golang(...); res.errmsg` — the field path after the
/// root, keyed by the CALLEE, is a single response-field with a single type
/// across the whole corpus. Fields that already solved (from scalar usage at
/// their own site, R8/R10 evidence) type the still-bottom same-field slots at
/// every other call site of the same callee. Conflicting evidence (two types
/// for one (callee, path)) keeps every one of them at bottom — a contract
/// question, never a majority vote — and is counted as `conflicting`.
///
/// Only `await:X` / `call:X` roots participate: corpus-function returns are
/// already covered by the directional propagation, and unknown roots say
/// nothing about a shared shape.
pub(crate) struct HostBackfillStats {
    /// Field slots typed by cross-site evidence.
    pub(crate) filled: usize,
    /// (callee, path) keys with 2+ distinct types — left at bottom.
    pub(crate) conflicting: usize,
}

pub(crate) fn apply_host_field_backfill(
    res: &crate::infer::engine::InferResult,
    solved: &mut [typing::Ty],
) -> HostBackfillStats {
    use crate::infer::typing::Ty;

    // owner -> (local name -> callee) for host-sourced roots.
    let mut host_roots: BTreeMap<&str, BTreeMap<&str, &str>> = BTreeMap::new();
    for s in &res.slots {
        if !matches!(s.role, crate::infer::typing::SlotRole::Local) {
            continue;
        }
        if let Some(callee) = s
            .source
            .strip_prefix("await:")
            .or_else(|| s.source.strip_prefix("call:"))
        {
            host_roots
                .entry(s.owner.as_str())
                .or_default()
                .insert(s.name.as_str(), callee);
        }
    }

    // (callee, path-after-root) -> distinct solved types.
    let mut evidence: BTreeMap<(&str, &str), BTreeMap<String, Ty>> = BTreeMap::new();
    for (i, s) in res.slots.iter().enumerate() {
        if !matches!(s.role, crate::infer::typing::SlotRole::Field) {
            continue;
        }
        let (Some(roots_map), Some((root, path))) =
            (host_roots.get(s.owner.as_str()), s.name.split_once('.'))
        else {
            continue;
        };
        let Some(callee) = roots_map.get(root) else {
            continue;
        };
        if matches!(solved[i], Ty::Unknown | Ty::Conflict(_)) {
            continue;
        }
        // The Ty string is the identity key (two spellings of one shape are
        // one canonical name, R18); the value keeps the Ty itself.
        evidence
            .entry((*callee, path))
            .or_default()
            .insert(format!("{:?}", solved[i]), solved[i].clone());
    }

    let mut stats = HostBackfillStats {
        filled: 0,
        conflicting: 0,
    };
    for (i, s) in res.slots.iter().enumerate() {
        if !matches!(s.role, crate::infer::typing::SlotRole::Field)
            || !matches!(solved[i], Ty::Unknown)
        {
            continue;
        }
        let (Some(roots_map), Some((root, path))) =
            (host_roots.get(s.owner.as_str()), s.name.split_once('.'))
        else {
            continue;
        };
        let Some(callee) = roots_map.get(root) else {
            continue;
        };
        let Some(tys) = evidence.get(&(*callee, path)) else {
            continue;
        };
        if tys.len() > 1 {
            stats.conflicting += 1;
            continue;
        }
        if let Some((_, t)) = tys.iter().next() {
            solved[i] = t.clone();
            stats.filled += 1;
        }
    }
    stats
}
