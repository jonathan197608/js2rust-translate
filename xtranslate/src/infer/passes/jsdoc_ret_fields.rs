//! D-11 (S2B): a JSDoc inline-object `@returns` declares the response
//! struct's field shapes.
//!
//! A pass-through lib response (`const resp = await golang(..); if
//! (!resp?.code) return null; return resp`) is read only at its call
//! sites, downstream — the body walk therefore records no field facts
//! beyond the guard's own read, and the ret struct stays a stub
//! (`S_.._resp {code}`) while every caller reads a dozen more fields.
//! The `@returns {Promise<{a: string, …}|null>}` text declares the full
//! shape; this pass, running POST-solve, fills the declared fields into
//! the ret's struct:
//!
//! * the ret must already solve to `Option<Obj(S_<owner>_<root>)>` —
//!   the declaration completes an evidenced struct, it never invents
//!   one (a ret with no Obj shape is counted and skipped; that flip
//!   belongs to the ret-declaration batch, not this one);
//! * the struct name must carry the OWNING fn's prefix — a borrowed
//!   foreign struct (the 14/N propagation shapes) is left alone;
//! * an evidential field's type always wins; the declaration only
//!   fills Unknown slots and mints new field paths. A declared type
//!   that disagrees with solved evidence is counted (doc-vs-code
//!   mismatch surface), never applied;
//! * a nested inline object mints `S_<owner>_<path with _>` and
//!   recurses — the field's type is the nested struct's name.
//!
//! Pure declaration-driven fill: no slot the body typed ever changes,
//! so every previously-solved class is untouched by construction.

use std::collections::{BTreeMap, BTreeSet};

use crate::infer::engine::{InferResult, jsdoc_ret_object_fields};
use crate::infer::typing::{Slot, SlotRole, Ty};

#[derive(Debug, Default)]
pub(crate) struct JsdRetFieldStats {
    /// Ret slots whose declaration applied (struct found, fields read).
    pub(crate) rows: usize,
    /// Declared fields minted or typed (Unknown slots filled included).
    pub(crate) filled: usize,
    /// Declared fields whose path already carries a solved evidential
    /// type — kept as-is, evidence wins.
    pub(crate) kept_evidence: usize,
    /// Of the kept: the declared type DISAGREED with the evidence — the
    /// doc-vs-code mismatch surface (the ticket's territory).
    pub(crate) mismatch: usize,
    /// Rets with an inline-object declaration but no ownable struct.
    pub(crate) no_struct: usize,
}

pub(crate) fn apply_jsdoc_ret_fields(
    res: &mut InferResult,
    solved: &mut Vec<Ty>,
    shapes: &mut BTreeMap<String, BTreeSet<String>>,
) -> JsdRetFieldStats {
    let mut stats = JsdRetFieldStats::default();
    // (owner, path) -> slot for every existing Field slot — the declared
    // paths must reuse them (the body's own reads), not fork twins.
    let mut field_idx: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (i, s) in res.slots.iter().enumerate() {
        if matches!(s.role, SlotRole::Field) {
            field_idx.insert((s.owner.clone(), s.name.clone()), i);
        }
    }
    // The ret rows to process, snapshotted before mutation.
    let rets: Vec<(usize, String, String)> = res
        .slots
        .iter()
        .enumerate()
        .filter(|(_, s)| matches!(s.role, SlotRole::Ret))
        .filter_map(|(i, s)| {
            s.declared_raw
                .as_ref()
                .map(|raw| (i, s.owner.clone(), raw.clone()))
        })
        .collect();
    for (i, owner, raw) in rets {
        let Some(declared) = jsdoc_ret_object_fields(&raw) else {
            continue;
        };
        // The ret's struct: unwrap Option<…> (nested Opts do not occur on
        // rets, but the loop is still the honest shape).
        let mut core = solved[i].clone();
        while let Ty::Opt(inner) = core {
            core = *inner;
        }
        let Some(struct_name) = obj_name(&core) else {
            stats.no_struct += 1;
            continue;
        };
        let prefix = format!("S_{owner}_");
        if !struct_name.starts_with(&prefix) {
            // A borrowed foreign struct (14/N propagation) — not ours to
            // complete; the declaration stays inert.
            stats.no_struct += 1;
            continue;
        }
        let root = struct_name[prefix.len()..].to_string();
        stats.rows += 1;
        for (field, ty_text) in declared {
            declare_field(
                res,
                solved,
                shapes,
                &mut field_idx,
                &mut stats,
                &owner,
                &root,
                &field,
                &ty_text,
            );
        }
    }
    stats
}

/// The struct name an `Obj(..)` type carries.
fn obj_name(t: &Ty) -> Option<String> {
    match t {
        Ty::Obj(n) => Some(n.clone()),
        _ => None,
    }
}

/// Declare one field (recursively for nested inline objects).
#[allow(clippy::too_many_arguments)]
fn declare_field(
    res: &mut InferResult,
    solved: &mut Vec<Ty>,
    shapes: &mut BTreeMap<String, BTreeSet<String>>,
    field_idx: &mut BTreeMap<(String, String), usize>,
    stats: &mut JsdRetFieldStats,
    owner: &str,
    root: &str,
    name: &str,
    ty_text: &str,
) {
    use crate::infer::engine::jsdoc_inline_fields;
    use crate::infer::engine::jsdoc_ty;
    let path = format!("{root}.{name}");
    // A `null`/`undefined`-typed field (payCreate `signUrl: null`, payMerge's
    // `znSignNo: null` family): the doc says the field is ALWAYS absent —
    // nothing typed to carry and no Rust field worth declaring. Registered
    // only as the doc's null-literal (no Ty derives), it would poison the
    // struct's completeness (an un-derivable evidence demotes the whole
    // shape via the recursive gate). Skip it entirely: the call sites that
    // read such a field are reading a documented-constant `undefined`.
    let l = ty_text.trim().to_ascii_lowercase();
    if l == "null" || l == "undefined" {
        return;
    }
    // The declared type: a nested inline object mints its own struct and
    // takes that name; any other text goes through jsdoc_ty (an Unknown
    // result — a JSDoc shape grammar we do not read — stays undeclared).
    let ty = if ty_text.trim_start().starts_with('{') {
        let nested = format!("S_{owner}_{}", path.replace('.', "_"));
        res.structs.entry(nested.clone()).or_default();
        shapes.entry(nested.clone()).or_default();
        let Some(nested_fields) = jsdoc_inline_fields(ty_text.trim()) else {
            return;
        };
        for (n, t) in nested_fields {
            declare_field(res, solved, shapes, field_idx, stats, owner, &path, &n, &t);
        }
        // The nested shape is OPTIONAL at the boundary: the extraction of
        // a nested struct out of a Value leaf is inherently Option-shaped
        // (a missing/subtly-mismatched leaf has no default), so the
        // required spelling has no faithful emission (field_typed_expr
        // fails closed on it). The JSDoc grammar has no required/optional
        // marker — Option<Obj(..)> is the honest boundary for nested
        // declared shapes.
        Ty::Opt(Box::new(Ty::Obj(nested)))
    } else {
        let t = jsdoc_ty(ty_text);
        if matches!(t, Ty::Unknown) {
            return;
        }
        t
    };
    // Evidence wins: an existing SOLVED field keeps its type (a mismatch
    // is counted, never applied); an Unknown slot takes the declared
    // type; a missing path mints its slot with it.
    match field_idx.get(&(owner.to_string(), path.clone())) {
        Some(&j) => {
            if matches!(solved[j], Ty::Unknown) {
                solved[j] = ty;
                stats.filled += 1;
            } else {
                stats.kept_evidence += 1;
                if solved[j] != ty {
                    stats.mismatch += 1;
                }
            }
        }
        None => {
            let slot = Slot::new(owner.to_string(), SlotRole::Field, path.clone());
            let j = res.slots.len();
            res.slots.push(slot);
            solved.push(ty);
            field_idx.insert((owner.to_string(), path), j);
            stats.filled += 1;
        }
    }
    // The parent's registry set gains the field's own name (the first
    // segment after the root — nested names live on the nested struct).
    // The root normalizes dots the same way the nested mints do
    // ("resp.result" → S_.._resp_result). Mirrored into BOTH registries:
    // res.structs (the pipeline's internal view) and shapes (the registry
    // the artifact emits — its list is what the translate-side StructEnv
    // treats as the authoritative field set).
    let parent = format!("S_{owner}_{}", root.replace('.', "_"));
    res.structs
        .entry(parent.clone())
        .or_default()
        .insert(name.to_string());
    shapes.entry(parent).or_default().insert(name.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn base(owner: &str, raw: &str, ret_ty: Ty) -> (InferResult, Vec<Ty>) {
        let mut res = empty_result();
        let i = res.slots.len();
        res.slots.push(Slot::new(owner, SlotRole::Ret, "f"));
        res.slots[i].declared_raw = Some(raw.to_string());
        res.structs
            .insert("S_f_resp".to_string(), BTreeSet::from(["code".to_string()]));
        let solved = vec![ret_ty];
        (res, solved)
    }

    fn empty_result() -> InferResult {
        InferResult {
            slots: vec![],
            eqs: vec![],
            stats: Default::default(),
            fn_index: Default::default(),
            structs: Default::default(),
            param_args: vec![],
            boundary_sites: vec![],
            flows: vec![],
            union_decls: vec![],
            sentinel_decls: vec![],
            iter_bindings: vec![],
            dyn_key_pending: vec![],
            fn_throws: Default::default(),
            align_candidates: vec![],
            globals: vec![],
            folded: Default::default(),
        }
    }

    fn field_tys(res: &InferResult, solved: &[Ty]) -> BTreeMap<String, Ty> {
        res.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| matches!(s.role, SlotRole::Field))
            .map(|(i, s)| (s.name.clone(), solved[i].clone()))
            .collect()
    }

    #[test]
    fn declared_fields_complete_the_ret_struct() {
        // WXTSQryOrderState's real shape: the body read only `Code`, the
        // JSDoc declares the full flat shape including OrderState/OrderNo.
        let (mut res, mut solved) = base(
            "f",
            "Promise<{AcceptTime: string, Code: string, OrderNo: string, OrderState: string}|null>",
            Ty::Opt(Box::new(Ty::Obj("S_f_resp".to_string()))),
        );
        let mut shapes = BTreeMap::new();
        shapes.insert("S_f_resp".to_string(), BTreeSet::from(["code".to_string()]));
        let stats = apply_jsdoc_ret_fields(&mut res, &mut solved, &mut shapes);
        assert_eq!((stats.rows, stats.filled), (1, 4));
        let by_path = field_tys(&res, &solved);
        assert_eq!(by_path.get("resp.OrderState"), Some(&Ty::Str));
        assert_eq!(by_path.get("resp.OrderNo"), Some(&Ty::Str));
        assert!(res.structs["S_f_resp"].contains("OrderState"));
        assert!(res.structs["S_f_resp"].contains("AcceptTime"));
        // The emitted registry (shapes) mirrors the field set.
        assert!(shapes["S_f_resp"].contains("OrderState"));
    }

    #[test]
    fn nested_object_mints_its_own_struct() {
        // payPay's real shape: `msg`, plus the nested `result` object.
        let (mut res, mut solved) = base(
            "f",
            "Promise<{msg: string, result: {timeStamp: string, package: string}}|null>",
            Ty::Opt(Box::new(Ty::Obj("S_f_resp".to_string()))),
        );
        let mut shapes = BTreeMap::new();
        shapes.insert("S_f_resp".to_string(), BTreeSet::from(["msg".to_string()]));
        let stats = apply_jsdoc_ret_fields(&mut res, &mut solved, &mut shapes);
        assert_eq!(stats.rows, 1);
        let by_path = field_tys(&res, &solved);
        assert_eq!(
            by_path.get("resp.result"),
            Some(&Ty::Opt(Box::new(Ty::Obj("S_f_resp_result".to_string()))))
        );
        assert_eq!(by_path.get("resp.result.timeStamp"), Some(&Ty::Str));
        assert!(res.structs.contains_key("S_f_resp_result"));
        assert!(res.structs["S_f_resp_result"].contains("package"));
        assert!(res.structs["S_f_resp"].contains("result"));
    }

    #[test]
    fn evidence_wins_and_foreign_structs_stay_untouched() {
        // An evidential field (resp.code, solved i64) against a declared
        // `number`: kept, counted as a mismatch.
        let mut res = empty_result();
        let i = res.slots.len();
        res.slots.push(Slot::new("f", SlotRole::Ret, "f"));
        res.slots[i].declared_raw = Some("Promise<{code: string, extra: string}|null>".into());
        let j = res.slots.len();
        res.slots.push(Slot::new("f", SlotRole::Field, "resp.code"));
        res.structs
            .insert("S_f_resp".to_string(), BTreeSet::from(["code".to_string()]));
        let mut solved = vec![Ty::Opt(Box::new(Ty::Obj("S_f_resp".to_string()))), Ty::I64];
        let mut shapes = BTreeMap::new();
        shapes.insert("S_f_resp".to_string(), BTreeSet::from(["code".to_string()]));
        let stats = apply_jsdoc_ret_fields(&mut res, &mut solved, &mut shapes);
        assert_eq!((stats.kept_evidence, stats.mismatch), (1, 1));
        assert_eq!(solved[j], Ty::I64, "the evidential type stays");
        assert_eq!(stats.filled, 1, "only extra is filled");

        // A ret solving to a FOREIGN struct (14/N borrow): the declaration
        // must not complete another owner's shape.
        let (mut res2, mut solved2) = base(
            "f",
            "Promise<{a: string}|null>",
            Ty::Opt(Box::new(Ty::Obj("S_other_owner_resp".to_string()))),
        );
        let mut shapes2 = BTreeMap::new();
        shapes2.insert(
            "S_other_owner_resp".to_string(),
            BTreeSet::from(["a".to_string()]),
        );
        let stats2 = apply_jsdoc_ret_fields(&mut res2, &mut solved2, &mut shapes2);
        assert_eq!(stats2.no_struct, 1);
        assert!(res2.slots.iter().all(|s| !s.name.starts_with("resp.")));
        // The foreign registry row is untouched.
        assert_eq!(shapes2["S_other_owner_resp"].len(), 1);
    }
}
