//! S1 type alignment: corpus-side shapes ↔ schema-side projection structs.
//!
//! Ruling (requirements side, 2026-11-29): when the corpus shape and the
//! projection describe the SAME runtime value,
//! - both field sets agree, or the corpus set is a subset — the shape maps
//!   to the projection name (the projection supplements the fields);
//! - the corpus shape carries fields the projection lacks — the inference
//!   side WINS (its shape is emitted as-is) and the mismatch is reported as
//!   a conflict, never silently dropped;
//! - no projection counterpart — the corpus shape is new and the emitter
//!   must create it.
//!
//! Pairing witnesses (never guessed):
//! 1. `AlignCandidate` — an EXACT projection resolution of a known path in
//!    the file (`data.a` resolving to `FacetX` pairs `S_o_data_a ↔ FacetX`);
//! 2. a local slot whose SOLVED type already IS a projection struct — the
//!    inferred shape of that local (registry) describes the same value the
//!    projection just typed (`order`, the `load()` result).
//!
//! `S_u_*` field-union names are join artifacts, not source shapes: S1
//! counts them and resolves the subset-checkable ones, and reports the rest
//! as "unfold with their members" — the emitter sees the joined Ty anyway.

use std::collections::{BTreeMap, BTreeSet};

use super::engine::AlignCandidate;
use super::project::Projections;
use super::typing::{Slot, SlotRole, Ty};

/// What one corpus shape ended up as.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Fields are covered by the projection — safe to reuse its name.
    Aligned,
    /// Fields exceed the projection — inference WINS, mismatch reported.
    Conflict(Vec<String>),
    /// No projection counterpart — the emitter must create this shape.
    New,
    /// `S_u_*` join artifact: its members' verdicts carry the decision. The
    /// bool says a single projection struct covers the union field set
    /// (so the join maps there too); `None` fields = open.
    Join(bool),
}

pub struct Report {
    /// shape name → (verdict, proj name when Aligned/Conflict, witnesses).
    pub shapes: BTreeMap<String, (Verdict, Option<String>, Vec<String>)>,
    /// Projection-native registry entries (no `S_` prefix: injected names).
    pub native: usize,
    /// How many SOLVED slots hold `Obj(S_…)` per verdict family — the
    /// emitter's consumption surface for each column.
    pub slot_refs: BTreeMap<&'static str, usize>,
}

/// The struct name inside a struct-typed Ty (`Obj`, `Opt<Obj>`, `Vec<Obj>`).
fn obj_name(t: &Ty) -> Option<&str> {
    match t {
        Ty::Obj(n) => Some(n),
        Ty::Opt(inner) | Ty::Array(inner) => obj_name(inner),
        _ => None,
    }
}

/// Corpus-shape registry name for an (owner, local) — struct_name's rule.
fn shape_name(owner: &str, local: &str) -> String {
    format!("S_{}_{}", owner, local)
}

pub fn align(
    registry: &BTreeMap<String, BTreeSet<String>>,
    proj: &Projections,
    candidates: &[AlignCandidate],
    slots: &[Slot],
    solved: &[Ty],
) -> Report {
    // owner + local -> proj struct, proven by the SOLVED type of the local.
    let mut root_pairs: BTreeMap<(String, String), String> = BTreeMap::new();
    for (i, s) in slots.iter().enumerate() {
        if !matches!(s.role, SlotRole::Local) {
            continue;
        }
        if let Some(p) = obj_name(&solved[i]).filter(|n| !n.starts_with("S_")) {
            root_pairs
                .entry((s.owner.clone(), s.name.clone()))
                .or_insert_with(|| p.to_string());
        }
    }

    // shape -> {proj candidates}, each with the witness text.
    let mut pairs: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for owner in candidates {
        let witness = format!("resolve `{}`", owner.path);
        pairs
            .entry(owner.infer_name.clone())
            .or_default()
            .entry(owner.proj_name.clone())
            .or_default()
            .push(witness);
    }
    // Root witnesses: the local's own solved type, keyed by its shape name.
    let mut root_witnesses: Vec<(String, String, String)> = Vec::new();
    for ((owner, local), proj_name) in &root_pairs {
        let name = shape_name(owner, local);
        if registry.contains_key(&name) && !name.starts_with("S_u_") {
            let witness = format!("solved local `{local}` = {}", proj_name);
            root_witnesses.push((name, proj_name.clone(), witness));
        }
    }
    for (name, proj_name, witness) in root_witnesses {
        pairs
            .entry(name)
            .or_default()
            .entry(proj_name)
            .or_default()
            .push(witness);
    }

    let mut shapes: BTreeMap<String, (Verdict, Option<String>, Vec<String>)> = BTreeMap::new();
    let mut native = 0usize;
    for (name, fields) in registry {
        if !name.starts_with("S_") {
            native += 1;
            continue;
        }
        let is_join = name.starts_with("S_u_");
        let Some(mut cands) = pairs.remove(name) else {
            if is_join {
                // Subset-checkable against exactly one projection?
                let hits: Vec<&String> = proj
                    .iter()
                    .filter(|(_, pf)| {
                        fields
                            .iter()
                            .all(|f| pf.iter().any(|(pfname, _)| pfname == f))
                    })
                    .map(|(pn, _)| pn)
                    .collect();
                let covered = hits.len() == 1;
                shapes.insert(
                    name.clone(),
                    (
                        Verdict::Join(covered),
                        covered.then(|| hits[0].clone()),
                        vec![],
                    ),
                );
            } else {
                shapes.insert(name.clone(), (Verdict::New, None, vec![]));
            }
            continue;
        };
        if is_join {
            // A join artifact WITH witnesses: the members already decided;
            // reusing the witness decision keeps one truth.
            cands.clear();
            shapes.insert(name.clone(), (Verdict::Join(false), None, vec![]));
            continue;
        }
        // Decide against EVERY witnessed projection: agreeing on all of
        // them is `Aligned`; ANY corpus field missing from a witnessed
        // projection is a conflict (inference wins, reported).
        let mut conflict: Option<Vec<String>> = None;
        let mut aligned_to: Option<String> = None;
        let mut witnesses: Vec<String> = Vec::new();
        let mut cands: Vec<(String, Vec<String>)> = cands.into_iter().collect();
        cands.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
        for (pname, ws) in &cands {
            witnesses.extend(ws.iter().cloned());
            let pfields: BTreeSet<&str> = proj
                .get(pname)
                .map(|pf| pf.iter().map(|(f, _)| f.as_str()).collect())
                .unwrap_or_default();
            let missing: Vec<String> = fields
                .iter()
                .filter(|f| !pfields.contains(f.as_str()))
                .cloned()
                .collect();
            if !missing.is_empty() {
                conflict.get_or_insert_with(Vec::new).extend(missing);
            } else if aligned_to.is_none() {
                aligned_to = Some(pname.clone());
            }
        }
        if let Some(mut missing) = conflict {
            missing.sort();
            missing.dedup();
            shapes.insert(
                name.clone(),
                (
                    Verdict::Conflict(missing),
                    cands.first().map(|(p, _)| p.clone()),
                    witnesses,
                ),
            );
        } else {
            shapes.insert(name.clone(), (Verdict::Aligned, aligned_to, witnesses));
        }
    }

    // Remaining pair targets are shapes no longer in the registry (canonical
    // merge folded them away): nothing to emit for them.

    // Slot consumption: how many solved slots hold each verdict family.
    let mut slot_refs: BTreeMap<&'static str, usize> = BTreeMap::new();
    let families: BTreeMap<&str, &'static str> = [
        ("aligned", "aligned"),
        ("conflict", "conflict"),
        ("new", "new"),
        ("join", "join (open or member-decided)"),
    ]
    .into_iter()
    .collect();
    for ty in solved {
        let Some(n) = obj_name(ty) else { continue };
        if !n.starts_with("S_") {
            continue;
        }
        let fam = match shapes.get(n).map(|(v, _, _)| v) {
            Some(Verdict::Aligned) => "aligned",
            Some(Verdict::Conflict(_)) => "conflict",
            Some(Verdict::New) => "new",
            Some(Verdict::Join(_)) => "join",
            None => "unregistered",
        };
        if let Some(label) = families.get(fam) {
            *slot_refs.entry(label).or_default() += 1;
        }
    }
    Report {
        shapes,
        native,
        slot_refs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infer::typing::Ty;
    use std::collections::BTreeMap;

    fn registry(rows: &[(&str, &[&str])]) -> BTreeMap<String, BTreeSet<String>> {
        rows.iter()
            .map(|(n, fs)| {
                (
                    n.to_string(),
                    fs.iter().map(|f| f.to_string()).collect::<BTreeSet<_>>(),
                )
            })
            .collect()
    }

    fn proj(rows: &[(&str, &[&str])]) -> Projections {
        rows.iter()
            .map(|(n, fs)| {
                (
                    n.to_string(),
                    fs.iter()
                        .map(|f| (f.to_string(), "Option<String>".to_string()))
                        .collect::<Vec<_>>(),
                )
            })
            .collect()
    }

    fn slot(owner: &str, name: &str, role: SlotRole) -> Slot {
        Slot::new(owner.to_string(), role, name)
    }

    /// Subset fields map to the projection; the witness is an exact resolve.
    #[test]
    fn subset_shape_aligns_to_the_witnessed_projection() {
        let reg = registry(&[("S_f_main_data", &["a", "b"])]);
        let pr = proj(&[("FuncAiGen", &["a", "b", "c"])]);
        let cands = vec![AlignCandidate {
            owner: "f_main".into(),
            infer_name: "S_f_main_data".into(),
            proj_name: "FuncAiGen".into(),
            path: "data.a".into(),
        }];
        let rep = align(&reg, &pr, &cands, &[], &[]);
        let (v, p, w) = &rep.shapes["S_f_main_data"];
        assert_eq!(v, &Verdict::Aligned);
        assert_eq!(p.as_deref(), Some("FuncAiGen"));
        assert_eq!(w.len(), 1);
    }

    /// A corpus field the projection lacks is a conflict, never a silent
    /// subset: inference wins and every missing field is reported.
    #[test]
    fn extra_corpus_field_is_a_conflict_inference_wins() {
        let reg = registry(&[("S_f_main_data", &["a", "x"])]);
        let pr = proj(&[("FuncAiGen", &["a", "b"])]);
        let cands = vec![AlignCandidate {
            owner: "f_main".into(),
            infer_name: "S_f_main_data".into(),
            proj_name: "FuncAiGen".into(),
            path: "data.a".into(),
        }];
        let rep = align(&reg, &pr, &cands, &[], &[]);
        let (v, _, _) = &rep.shapes["S_f_main_data"];
        assert_eq!(v, &Verdict::Conflict(vec!["x".to_string()]));
    }

    /// A local whose SOLVED type is a projection struct is a root witness:
    /// its registry shape pairs with that struct — the `await load()` case.
    #[test]
    fn solved_projection_local_pairs_its_root_shape() {
        let reg = registry(&[("S_routes_1_route_order", &["code"])]);
        let pr = proj(&[("Route1", &["code", "name"])]);
        let slots = vec![slot("routes_1_route", "order", SlotRole::Local)];
        let solved = vec![Ty::Obj("Route1".into())];
        let rep = align(&reg, &pr, &[], &slots, &solved);
        let (v, p, _) = &rep.shapes["S_routes_1_route_order"];
        assert_eq!(v, &Verdict::Aligned);
        assert_eq!(p.as_deref(), Some("Route1"));
    }

    /// No witness at all → New; a join artifact without a unique covering
    /// projection stays open (its members decide later).
    #[test]
    fn no_witness_is_new_and_open_join_stays_open() {
        let reg = registry(&[
            ("S_f_other_x", &["a"]),
            ("S_u_code_name", &["code", "name"]),
        ]);
        let pr = proj(&[("A", &["code"]), ("B", &["name"])]);
        let rep = align(&reg, &pr, &[], &[], &[]);
        assert_eq!(rep.shapes["S_f_other_x"].0, Verdict::New);
        assert_eq!(rep.shapes["S_u_code_name"].0, Verdict::Join(false));
    }

    /// A join union covered by exactly ONE projection maps there.
    #[test]
    fn join_covered_by_one_projection_maps_to_it() {
        let reg = registry(&[("S_u_code_name", &["code", "name"])]);
        let pr = proj(&[("A", &["code"]), ("B", &["code", "name"])]);
        let rep = align(&reg, &pr, &[], &[], &[]);
        assert_eq!(rep.shapes["S_u_code_name"].0, Verdict::Join(true));
        assert_eq!(rep.shapes["S_u_code_name"].1.as_deref(), Some("B"));
    }

    /// Conflict across witnesses dedups the missing fields; slot refs
    /// classify solved slots by the verdict of the shape they reference.
    #[test]
    fn conflict_dedups_and_slot_refs_classify() {
        let reg = registry(&[("S_f_main_data", &["a", "x"])]);
        let pr = proj(&[("A", &["a"]), ("B", &["a"])]);
        let cands = vec![
            AlignCandidate {
                owner: "f_main".into(),
                infer_name: "S_f_main_data".into(),
                proj_name: "A".into(),
                path: "data.a".into(),
            },
            AlignCandidate {
                owner: "f_main".into(),
                infer_name: "S_f_main_data".into(),
                proj_name: "B".into(),
                path: "data.b".into(),
            },
        ];
        let solved = vec![Ty::Obj("S_f_main_data".into()), Ty::Obj("Native".into())];
        let rep = align(&reg, &pr, &cands, &[], &solved);
        assert_eq!(
            rep.shapes["S_f_main_data"].0,
            Verdict::Conflict(vec!["x".to_string()])
        );
        assert_eq!(rep.slot_refs["conflict"], 1);
        // native-named solved slots are not S_* consumption; not counted.
        assert_eq!(rep.slot_refs.get("aligned"), None);
    }
}
