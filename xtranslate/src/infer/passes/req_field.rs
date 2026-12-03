//! P2 entry request-field backfill from cross-function unique evidence. Pure move out of `sv_typing.rs` (Q1b-3); behaviour frozen.

use std::collections::BTreeMap;

use crate::infer::typing;

pub(crate) struct ReqBackfillStats {
    /// `req.<…>` field slots typed by cross-function evidence.
    pub(crate) filled: usize,
    /// Paths with 2+ distinct evidence types — left at bottom.
    pub(crate) conflicting: usize,
}

impl std::fmt::Debug for ReqBackfillStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ReqBackfillStats {{ filled: {}, conflicting: {} }}",
            self.filled, self.conflicting
        )
    }
}

/// P2: the entry `req` is host-injected, so its member paths carry no code
/// evidence of their own — but the same keys are read with types elsewhere in
/// the corpus. Two layers of evidence, both strictly unique (`P2` plan: 全语料
/// 唯一且无冲突，冲突即弃):
///
/// 1. the FULL tail (`req.a.b` ← another entry's solved `req.a.b`);
/// 2. the LAST key segment (`req.订单编码` ← any solved field named `订单编码`)
///    — the plan's "中文业务键在别处大多只出现一种类型".
///
/// A key with two or more distinct types stays bottom and is counted (the
/// ledger): it is a contract question, never a majority vote — the same rule
/// as the host backfill above.
pub(crate) fn apply_req_field_backfill(
    slots: &[typing::Slot],
    fn_index: &BTreeMap<String, crate::infer::engine::FnSlotInfo>,
    solved: &mut [typing::Ty],
) -> ReqBackfillStats {
    use crate::infer::typing::Ty;

    let is_entry = |owner: &str| fn_index.get(owner).map(|i| i.is_entry).unwrap_or(false);

    // Layer 1: full tail, entry `req` fields only.
    let mut tail_tys: BTreeMap<String, BTreeMap<String, Ty>> = BTreeMap::new();
    // Layer 2: last key segment over every solved field slot, any root.
    let mut key_tys: BTreeMap<String, BTreeMap<String, Ty>> = BTreeMap::new();
    for (i, s) in slots.iter().enumerate() {
        if matches!(solved[i], Ty::Unknown | Ty::Conflict(_)) {
            continue;
        }
        if !matches!(s.role, crate::infer::typing::SlotRole::Field) {
            continue;
        }
        if let Some(tail) = s.name.strip_prefix("req.") {
            if is_entry(&s.owner) {
                tail_tys
                    .entry(tail.to_string())
                    .or_default()
                    .insert(format!("{:?}", solved[i]), solved[i].clone());
            }
        }
        let last = s
            .name
            .rsplit('.')
            .next()
            .unwrap_or("")
            .trim_end_matches("[]");
        if !last.is_empty() {
            key_tys
                .entry(last.to_string())
                .or_default()
                .insert(format!("{:?}", solved[i]), solved[i].clone());
        }
    }

    let mut stats = ReqBackfillStats {
        filled: 0,
        conflicting: 0,
    };
    for (i, s) in slots.iter().enumerate() {
        if !matches!(s.role, crate::infer::typing::SlotRole::Field)
            || !matches!(solved[i], Ty::Unknown)
        {
            continue;
        }
        let Some(tail) = s.name.strip_prefix("req.") else {
            continue;
        };
        if !is_entry(&s.owner) {
            continue;
        }
        // Layer 1 first: an exact tail match is much stronger than a bare
        // key-name match.
        let found = tail_tys
            .get(tail)
            .or_else(|| key_tys.get(tail.rsplit('.').next().unwrap_or("").trim_end_matches("[]")));
        let Some(tys) = found else {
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

#[cfg(test)]
mod req_backfill_tests {
    use super::*;
    use crate::infer::passes::call_propagation::data_source_groups;
    use crate::infer::passes::iter_element::apply_iter_element_pass;
    use crate::infer::typing::{Slot, SlotRole, Ty};

    fn slot(owner: &str, name: &str, role: SlotRole) -> Slot {
        Slot::new(owner, role, name)
    }

    #[test]
    fn path_identity_follows_the_data_source_not_the_name() {
        // `verify` owns a local `resp` and passes it into `fn_a(resp)`; `fn_b`
        // has its own unrelated `resp`. Same text, different sources.
        let slots = vec![
            slot("verify", "resp", SlotRole::Local),
            slot("fn_a", "resp", SlotRole::Param(0)),
            slot("fn_b", "resp", SlotRole::Local),
        ];
        let param_args = vec![(
            1usize,
            crate::infer::engine::ArgTy::Slot(0),
            "x:1:fn_a".to_string(),
        )];
        let groups = data_source_groups(&slots, &param_args, &[]);
        let a = groups
            .get(&("verify".to_string(), "resp".to_string()))
            .copied();
        let b = groups
            .get(&("fn_a".to_string(), "resp".to_string()))
            .copied();
        let c = groups
            .get(&("fn_b".to_string(), "resp".to_string()))
            .copied();
        assert!(a.is_some(), "every root has a component");
        assert_eq!(
            a, b,
            "a call argument links the callee root to the caller's"
        );
        assert_ne!(a, c, "a same-named unrelated local stays in its own group");
    }

    #[test]
    fn unique_evidence_only_never_a_majority_vote() {
        // fn A (entry): `req.订单编码` still ⊥, `req.orderCode` still ⊥.
        // Elsewhere: `订单编码` has ONE solved String evidence (layer-2 key
        // match); `orderCode` has TWO (String and i64) → conflict, stays ⊥.
        let slots = vec![
            slot("entry_a", "req.订单编码", SlotRole::Field),
            slot("entry_a", "req.orderCode", SlotRole::Field),
            slot("entry_a", "req.address", SlotRole::Field),
            slot("entry_b", "order.订单编码", SlotRole::Field),
            slot("fn_a", "x.orderCode", SlotRole::Field),
            slot("fn_b", "y.orderCode", SlotRole::Field),
            // Layer-1 tail match wins over the bare key: `req.a.b` typed
            // from another entry's solved `req.a.b` even though the bare key
            // `b` is ambiguous.
            slot("entry_a", "req.a.b", SlotRole::Field),
            slot("entry_b", "req.a.b", SlotRole::Field),
            slot("fn_c", "z.b", SlotRole::Field),
            slot("fn_d", "w.b", SlotRole::Field),
        ];
        let mut fn_index = BTreeMap::new();
        for e in ["entry_a", "entry_b"] {
            fn_index.insert(
                e.to_string(),
                crate::infer::engine::FnSlotInfo {
                    is_entry: true,
                    is_async: true,
                    params: Vec::new(),
                    ret: 0,
                    param_names: Vec::new(),
                    param_pos: Vec::new(),
                },
            );
        }
        let mut solved = vec![
            Ty::Unknown,                // req.订单编码 → filled String
            Ty::Unknown,                // req.orderCode → conflict, stays ⊥
            Ty::Unknown,                // req.address → no evidence at all
            Ty::Str,                    // order.订单编码 (layer-2 evidence)
            Ty::Str,                    // x.orderCode
            Ty::I64,                    // y.orderCode (contradicts x.orderCode)
            Ty::Unknown,                // req.a.b entry_a → filled via layer 1
            Ty::Opt(Box::new(Ty::I64)), // req.a.b entry_b (solved elsewhere)
            Ty::Str,                    // z.b (bare key b ambiguous)
            Ty::Bool,                   // w.b
        ];
        let stats = apply_req_field_backfill(&slots, &fn_index, &mut solved);
        assert_eq!(stats.filled, 2, "{stats:?}");
        assert_eq!(stats.conflicting, 1, "{stats:?}");
        assert_eq!(solved[0], Ty::Str, "unique key evidence fills the slot");
        assert!(matches!(solved[1], Ty::Unknown), "two types = no vote");
        assert!(matches!(solved[2], Ty::Unknown), "no evidence = no guess");
        assert_eq!(
            solved[6],
            Ty::Opt(Box::new(Ty::I64)),
            "layer-1 tail beats the ambiguous bare key"
        );
    }

    #[test]
    fn non_entry_owners_are_untouched() {
        let slots = vec![
            slot("route_x", "req.a", SlotRole::Field),
            slot("fn_y", "req.a", SlotRole::Field),
            slot("fn_z", "q.a", SlotRole::Field),
        ];
        // No entry fn in the index at all → nothing may be filled.
        let mut solved = vec![Ty::Unknown, Ty::Unknown, Ty::Str];
        let stats = apply_req_field_backfill(&slots, &BTreeMap::new(), &mut solved);
        assert_eq!(stats.filled, 0);
        assert!(matches!(solved[0], Ty::Unknown));
        assert!(matches!(solved[1], Ty::Unknown));
    }

    #[test]
    fn iteration_bindings_take_the_container_element() {
        use crate::infer::typing::Ty;
        // (binding, container, for_in)
        let pairs = vec![
            (0, 3, false), // Array(i64) -> i64
            (1, 4, false), // Array(Unknown) -> no claim
            (2, 5, false), // Str container -> Str chars
            (6, 7, true),  // for-in over a known object -> Str keys
            (8, 9, true),  // for-in over an unknown -> nothing
        ];
        let mut solved = vec![
            Ty::Unknown,
            Ty::Unknown,
            Ty::Unknown,
            Ty::Array(Box::new(Ty::I64)),     // 3: the typed container
            Ty::Array(Box::new(Ty::Unknown)), // 4
            Ty::Str,                          // 5
            Ty::Unknown,
            Ty::Obj("S_o".into()), // 7
            Ty::Unknown,
            Ty::Unknown, // 9
        ];
        assert_eq!(apply_iter_element_pass(&pairs, &mut solved), 3);
        assert_eq!(solved[0], Ty::I64, "element propagates to the binding");
        assert!(
            matches!(solved[1], Ty::Unknown),
            "unknown element is no guess"
        );
        assert_eq!(solved[2], Ty::Str);
        assert_eq!(solved[6], Ty::Str, "for-in yields string keys");
        assert!(matches!(solved[8], Ty::Unknown));
    }
}
