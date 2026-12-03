//! Directional call propagation: parameters keep their own type, call sites only contribute candidates. Pure move out of `sv_typing.rs` (Q1b-3); behaviour frozen.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::infer::typing;

#[derive(Default)]
pub(crate) struct PropStats {
    pub(crate) params_with_candidates: usize,
    /// Parameters with no authoritative type, typed by their call sites.
    pub(crate) params_from_calls: usize,
    /// Parameters receiving different types through different call sites.
    /// NOT normal: the business allows no variants, so every one of these is a
    /// corpus defect with its call sites listed for upstream repair.
    pub(crate) polymorphic: usize,
    /// Authoritative type (JSDoc/internal evidence) disagrees with some call
    /// site — the same defect, seen from the other side.
    pub(crate) arg_mismatch: usize,
    /// Repair items: (owner, param name, kinds, sites).
    pub(crate) items: Vec<serde_json::Value>,
}

/// Type identity for cross-site member comparison.
///
/// Nullability is a USE property (`?.` / `??` / `== null`), not a second type,
/// and every object shape is the same "object" when the question is only
/// whether two sites disagree. Without this, one `annex == null` check turned
/// the same map into `Object|null` at one site and `Object` at another and
/// was reported as a corpus conflict.
pub(crate) fn path_type_key(t: &crate::infer::typing::Ty) -> String {
    let mut cur = t;
    while let crate::infer::typing::Ty::Opt(inner) = cur {
        cur = inner;
    }
    match cur {
        crate::infer::typing::Ty::Obj(_) | crate::infer::typing::Ty::AnyObj => "Object".to_string(),
        other => other.to_string(),
    }
}

/// Root-level data-source components for cross-function member comparison.
///
/// A member path (`resp.q`) names a VALUE, not a variable: the same text in
/// two functions can read from two unrelated sources. Roots are therefore
/// grouped by the transfers that actually move a value — a call argument into
/// a parameter, and a value flow into its consumer — and a cross-function
/// comparison is only valid inside one group.
pub(crate) fn data_source_groups(
    slots: &[typing::Slot],
    param_args: &[(usize, crate::infer::engine::ArgTy, String)],
    flows: &[(usize, usize)],
) -> BTreeMap<(String, String), usize> {
    fn key_of(s: &crate::infer::typing::Slot) -> (String, String) {
        let root = s.name.split('.').next().unwrap_or("").to_string();
        (s.owner.clone(), root)
    }
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let keys: BTreeSet<(String, String)> = slots.iter().map(key_of).collect();
    let key_list: Vec<(String, String)> = keys.iter().cloned().collect();
    let index: BTreeMap<(String, String), usize> = key_list
        .iter()
        .enumerate()
        .map(|(i, k)| (k.clone(), i))
        .collect();
    let mut parent: Vec<usize> = (0..key_list.len()).collect();
    let link = |a: (String, String), b: (String, String), parent: &mut Vec<usize>| {
        if let (Some(&ia), Some(&ib)) = (index.get(&a), index.get(&b)) {
            let ra = find(parent, ia);
            let rb = find(parent, ib);
            if ra != rb {
                parent[ra] = rb;
            }
        }
    };
    for (ps, at, _) in param_args {
        if let crate::infer::engine::ArgTy::Slot(src) = at {
            if let (Some(a), Some(b)) = (slots.get(*ps), slots.get(*src)) {
                link(key_of(a), key_of(b), &mut parent);
            }
        }
    }
    for &(to, from) in flows {
        if let (Some(a), Some(b)) = (slots.get(to), slots.get(from)) {
            link(key_of(a), key_of(b), &mut parent);
        }
    }
    key_list
        .into_iter()
        .enumerate()
        .map(|(i, k)| (k, find(&mut parent, i)))
        .collect()
}

/// Resolve arg→param candidates after the base solve.
///
/// Order of authority: JSDoc / internal evidence first; only when a parameter
/// has no evidence of its own do call sites type it. Divergent call-site types
/// are NOT a legitimate polymorphism to accommodate: they are a corpus defect.
/// The parameter keeps whatever is provable and the divergence is recorded as
/// an upstream repair item, with every call site attached.
pub(crate) fn apply_call_propagation(
    slots: &[typing::Slot],
    solved: &mut [typing::Ty],
    roots: &[usize],
    param_args: &[(usize, crate::infer::engine::ArgTy, String)],
    shapes: &mut BTreeMap<String, BTreeSet<String>>,
) -> PropStats {
    use crate::infer::typing::Ty;
    /// One call-site candidate: (type, `file:line`, argument slot, approx).
    type Cand = (Ty, String, Option<usize>, bool);
    let mut stats = PropStats::default();
    let mut buckets: BTreeMap<usize, Vec<Cand>> = BTreeMap::new();
    for (ps, at, site) in param_args {
        let (t, origin_slot, approx) = match at {
            crate::infer::engine::ArgTy::Known(t) => (t.clone(), None, false),
            // Projection approximation: types, never accuses.
            crate::infer::engine::ArgTy::Approx(t) => (t.clone(), None, true),
            crate::infer::engine::ArgTy::Slot(s) => (
                solved.get(*s).cloned().unwrap_or(Ty::Unknown),
                Some(*s),
                slots[*s].approx,
            ),
        };
        if matches!(t, Ty::Unknown) || t.is_conflict() {
            continue;
        }
        buckets
            .entry(*ps)
            .or_default()
            .push((t, site.clone(), origin_slot, approx));
    }
    stats.params_with_candidates = buckets.len();

    for (&slot_id, cands) in &buckets {
        let auth = solved[slot_id].clone();
        let authoritative = !matches!(auth, Ty::Unknown | Ty::Conflict(_) | Ty::Poly(_));
        let root = roots[slot_id];
        let slot = &slots[slot_id];

        let sites_of = |keep: &dyn Fn(&Ty) -> bool| -> Vec<serde_json::Value> {
            cands
                .iter()
                .filter(|(t, _, _, _)| keep(t))
                .map(|(t, site, _, _)| json!({ "at": site, "ty": t.to_string() }))
                .collect()
        };

        let new_ty = if authoritative {
            let mut bad: Vec<&(Ty, String, Option<usize>, bool)> = Vec::new();
            for c in cands.iter() {
                if matches!(c.0, Ty::Unknown | Ty::Poly(_)) || c.3 {
                    continue;
                }
                if crate::infer::typing::join_shapes(&auth, &c.0, shapes).is_conflict() {
                    bad.push(c);
                }
            }
            if !bad.is_empty() {
                stats.arg_mismatch += 1;
                if stats.items.len() < 200 {
                    stats.items.push(json!({
                        "kind": "arg_mismatch",
                        "fn": slot.owner,
                        "param": slot.name,
                        "declared": auth.to_string(),
                        "sites": bad
                            .iter()
                            .map(|(t, s, origin, _)| {
                                let origin_json = origin.map(|sid| {
                                    let sl = &slots[sid];
                                    json!({
                                        "owner": sl.owner,
                                        "name": sl.name,
                                        "evidence": sl.evidence.iter().map(|e| e.to_string()).collect::<Vec<_>>(),
                                    })
                                });
                                json!({ "at": s, "ty": t.to_string(), "origin": origin_json })
                            })
                            .collect::<Vec<_>>(),
                    }));
                }
            }
            None
        } else {
            let mut acc = Ty::Unknown;
            let mut conflicted = false;
            for (c, _, _, _) in cands.iter() {
                if matches!(c, Ty::Unknown) {
                    continue;
                }
                let j = crate::infer::typing::join_shapes(&acc, c, shapes);
                if j.is_conflict() {
                    conflicted = true;
                    break;
                }
                acc = j;
            }
            if conflicted {
                let mut set: Vec<Ty> = Vec::new();
                for (c, _, _, approx) in cands.iter() {
                    if matches!(c, Ty::Unknown)
                        || c.is_conflict()
                        || matches!(c, Ty::Poly(_))
                        || *approx
                    {
                        continue;
                    }
                    if !set.iter().any(|u| u == c) {
                        set.push(c.clone());
                    }
                }
                stats.polymorphic += 1;
                if stats.items.len() < 200 {
                    stats.items.push(json!({
                        "kind": "polymorphic_param",
                        "fn": slot.owner,
                        "param": slot.name,
                        "kinds": set.iter().map(|t| t.to_string()).collect::<Vec<_>>(),
                        "sites": sites_of(&|t: &Ty| !matches!(t, Ty::Unknown | Ty::Poly(_))),
                    }));
                }
                Some(Ty::Poly(set))
            } else if matches!(acc, Ty::Unknown) {
                None
            } else {
                stats.params_from_calls += 1;
                Some(acc)
            }
        };

        if let Some(t) = new_ty {
            // Update every member of the class so later references agree.
            for (i, r) in roots.iter().enumerate() {
                if *r == root {
                    solved[i] = t.clone();
                }
            }
        }
    }
    stats
}

/// Can two types describe the same value? Used only to compare a JSDoc claim
/// with the inferred type — deliberately free of struct registration.
pub(crate) fn compatible(a: &crate::infer::typing::Ty, b: &crate::infer::typing::Ty) -> bool {
    use crate::infer::typing::Ty::*;
    match (a, b) {
        (Unknown, _) | (_, Unknown) => true,
        (Opt(x), Opt(y)) => compatible(x, y),
        (Opt(x), y) => compatible(x, y),
        (x, Opt(y)) => compatible(x, y),
        (Array(x), Array(y)) => compatible(x, y),
        (Obj(p), Obj(q)) => p == q,
        // A declared union is satisfied when every arm on the other side is
        // covered by some declared arm.
        (Union(xs), Union(ys)) => ys
            .iter()
            .all(|y| xs.iter().any(|x| crate::infer::typing::covers(x, y))),
        (Union(xs), y) => xs.iter().any(|x| crate::infer::typing::covers(x, y)),
        (x, Union(ys)) => ys.iter().any(|y| crate::infer::typing::covers(x, y)),
        // AnyObj / f64-over-i64 / Array<未知> are covering, not joining:
        // join would call them conflicts even though the declaration permits.
        _ => crate::infer::typing::covers(a, b) || !typing::join(a, b).is_conflict(),
    }
}
