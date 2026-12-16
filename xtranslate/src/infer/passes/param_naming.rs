//! D-12 (S3c): a parameter whose field evidence is complete takes its
//! struct NAME — the ret-side S2A finding, mirrored onto params.
//!
//! The body reads of `extra.remark`, `extra.operator` solve Field slots
//! under the parameter's root, and the struct registry mints
//! `S_<owner>_<param>` from those paths — but the Param slot itself stays
//! `AnyObj` ("Object" in the artifact): the solve never had a rule that
//! names a parameter from its OWN field evidence (the 33 already-named
//! params got their names from call-site propagation, a different
//! channel; a text-bus param whose callers pass strings never sees it).
//!
//! Post-solve (D-11's slot), this pass upgrades the Param slot's type:
//!
//! * the param must currently solve to `Unknown` or `AnyObj` — evidence
//!   (a scalar, a borrowed struct name, a solved union) always wins;
//! * the owner must have at least one Field slot rooted at the param's
//!   name — no reads, no shape, nothing to name (a stub struct would
//!   only pollute the completeness gate);
//! * EVERY such field must be solved (not ⊥, no conflict) — one
//!   unresolved member demotes the whole shape and the param keeps
//!   `AnyObj` (fail-closed; the incomplete count is reported).
//! * the upgrade touches ONLY the Param slot — no class broadcast. The
//!   call-site argument slots stay as solved (their own names, possibly
//!   one of the borrowed-propagation structs); renaming them to the
//!   callee's param name would invert the borrowing direction.
//!
//! Zero ABI effect by construction: a `sig`-carrying row still maps
//! `Obj(..)` through the same value-shaped branch as `Object`
//! (`kinds_from_sig`, value_shaped), and `rust_param_ty` keeps the
//! `&Value` carrier until the param-struct marshalling channel exists
//! (the S3c archived gap: call-site struct marshalling + in-body param
//! binding).

use std::collections::BTreeMap;

use crate::infer::typing::{Slot, SlotRole, Ty};

#[derive(Debug, Default)]
pub(crate) struct ParamNamingStats {
    /// Params upgraded to `Obj(S_<owner>_<param>)`.
    pub(crate) named: usize,
    /// AnyObj/Unknown params whose field evidence exists but is not all
    /// solved — kept dynamic, counted here.
    pub(crate) incomplete: usize,
    /// Params with no own field reads at all (nothing to name).
    pub(crate) no_fields: usize,
}

pub(crate) fn apply_param_struct_naming(slots: &[Slot], solved: &mut [Ty]) -> ParamNamingStats {
    let mut stats = ParamNamingStats::default();
    // (owner, param root) -> the Field slots under it.
    let mut fields: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (i, s) in slots.iter().enumerate() {
        if !matches!(s.role, SlotRole::Field) {
            continue;
        }
        let Some((root, _rest)) = s.name.split_once('.') else {
            continue;
        };
        fields
            .entry((s.owner.clone(), root.to_string()))
            .or_default()
            .push(i);
    }
    for (i, s) in slots.iter().enumerate() {
        // A destructured param binds several names per position — every
        // bound name is its own root here, which is exactly the shape the
        // Field slots carry.
        let SlotRole::Param(_) = s.role else {
            continue;
        };
        if !matches!(solved[i], Ty::Unknown | Ty::AnyObj) {
            // Evidence (scalar, named struct via propagation, solved
            // union) owns the slot — never overwritten.
            continue;
        }
        let Some(fs) = fields.get(&(s.owner.clone(), s.name.clone())) else {
            stats.no_fields += 1;
            continue;
        };
        if fs
            .iter()
            .any(|&j| matches!(solved[j], Ty::Unknown) || solved[j].is_conflict())
        {
            stats.incomplete += 1;
            continue;
        }
        solved[i] = Ty::Obj(format!("S_{}_{}", s.owner, s.name));
        stats.named += 1;
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_field_evidence_names_the_param() {
        let slots = vec![
            Slot::new("js_a_f", SlotRole::Param(0), "extra"),
            Slot::new("js_a_f", SlotRole::Field, "extra.remark"),
            Slot::new("js_a_f", SlotRole::Field, "extra.operator"),
        ];
        let mut solved = vec![Ty::AnyObj, Ty::Str, Ty::Str];
        let stats = apply_param_struct_naming(&slots, &mut solved);
        assert_eq!(stats.named, 1);
        assert_eq!(
            solved[0],
            Ty::Obj("S_js_a_f_extra".to_string()),
            "the param takes its own struct's name"
        );
    }

    #[test]
    fn one_bottom_member_keeps_the_param_dynamic() {
        let slots = vec![
            Slot::new("js_a_f", SlotRole::Param(0), "extra"),
            Slot::new("js_a_f", SlotRole::Field, "extra.remark"),
            Slot::new("js_a_f", SlotRole::Field, "extra.dynamic"),
        ];
        let mut solved = vec![Ty::AnyObj, Ty::Str, Ty::Unknown];
        let stats = apply_param_struct_naming(&slots, &mut solved);
        assert_eq!((stats.named, stats.incomplete), (0, 1));
        assert_eq!(solved[0], Ty::AnyObj, "fail-closed: no half-named shape");
    }

    #[test]
    fn evidence_and_no_field_params_are_untouched() {
        let slots = vec![
            // A propagated struct name: evidence wins.
            Slot::new("js_a_f", SlotRole::Param(0), "one"),
            // No field reads: nothing to name.
            Slot::new("js_a_f", SlotRole::Param(1), "two"),
            // A scalar-solved param: not in scope.
            Slot::new("js_a_f", SlotRole::Param(2), "three"),
            // Field slots of ANOTHER owner must not leak across fns.
            Slot::new("js_b_g", SlotRole::Field, "two.x"),
        ];
        let mut solved = vec![
            Ty::Obj("S_other_caller".into()),
            Ty::AnyObj,
            Ty::Str,
            Ty::Str,
        ];
        let stats = apply_param_struct_naming(&slots, &mut solved);
        // `two` (owner js_a_f) sees js_b_g's field — different owner, no
        // match. The evidence-owned slots (one/three) exit before the
        // census, so only `two` is counted.
        assert_eq!((stats.named, stats.no_fields), (0, 1));
        assert_eq!(solved[0], Ty::Obj("S_other_caller".into()));
        assert_eq!(solved[1], Ty::AnyObj);
        assert_eq!(solved[2], Ty::Str);
    }

    #[test]
    fn unknown_params_with_complete_fields_also_names() {
        // A param the body never typed itself (⊥) but whose every field
        // read solved — e.g. a JSDoc-member-declared shape
        // (`@param {string} extra.remark`).
        let slots = vec![
            Slot::new("js_a_f", SlotRole::Param(0), "p"),
            Slot::new("js_a_f", SlotRole::Field, "p.a"),
        ];
        let mut solved = vec![Ty::Unknown, Ty::I64];
        let stats = apply_param_struct_naming(&slots, &mut solved);
        assert_eq!(stats.named, 1);
        assert_eq!(solved[0], Ty::Obj("S_js_a_f_p".to_string()));
    }
}
