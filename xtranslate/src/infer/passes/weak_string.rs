//! R30 weak string: whatever is left at a non-entry slot is displayable text by corpus convention. Pure move out of `sv_typing.rs` (Q1b-3); behaviour frozen.

use crate::infer::typing;

/// R30 (2026-12-02): the ONE default mechanism — a weak `String`.
///
/// A JS value nothing could prove anything about is displayable text: that is
/// why `JSON.stringify` needs no annotation, and why 64% of the corpus's
/// already-typed parameters are strings. So the weak type is
/// `Option<String>` — a parameter reads `Option<&str>` — and EVERY slot a value
/// can flow through gets it: parameter, struct field, return value, local.
///
/// This replaces the three passes that used to do the same job with three
/// different triggers (⑥ uses-based fallback, residual default, interpolation
/// interpolation fill). One rule, one place: no priority question remains
/// between them, and no "no use case at all" branch has to be explained.
///
/// Priority is guaranteed by POSITION, not by a lattice flag: this runs after
/// solve, nullability, call propagation and every backfill, and it only touches
/// ⊥. A call-site argument, a projection, a JSDoc declaration or any code
/// evidence has already decided the slot by then. Applying the weak type at the
/// lattice bottom instead would make `apply_call_propagation` treat it as
/// authoritative and report every numeric argument as `String ⊔ i64`.
///
/// Entry parameters are no longer special-cased here: R29 types the injected
/// scalar and the payload object first, and what R30 still sees at an entry is
/// a destructured payload key — which the emitter already binds as
/// `Option<String>`.
#[derive(Default, Debug)]
pub(crate) struct WeakStringStats {
    pub(crate) param: usize,
    pub(crate) field: usize,
    pub(crate) ret: usize,
    pub(crate) local: usize,
    pub(crate) global: usize,
}

pub(crate) fn apply_weak_string(
    res: &crate::infer::engine::InferResult,
    solved: &mut [typing::Ty],
) -> WeakStringStats {
    use crate::infer::typing::{SlotRole, Ty};
    let mut st = WeakStringStats::default();
    for (i, ty) in solved.iter_mut().enumerate() {
        if !matches!(ty, Ty::Unknown) {
            continue;
        }
        let slot = &res.slots[i];
        match slot.role {
            SlotRole::Param(_) => st.param += 1,
            SlotRole::Field => st.field += 1,
            SlotRole::Ret => st.ret += 1,
            SlotRole::Local => st.local += 1,
            // A module-level binding is shared by every function in the file:
            // no evidence means nobody proved anything about it, the same
            // "displayable text" default as a local.
            SlotRole::Global => st.global += 1,
        }
        *ty = Ty::Opt(Box::new(Ty::Str));
    }
    st
}
