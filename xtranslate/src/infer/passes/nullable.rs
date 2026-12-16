//! The nullability sweep (④, R28 + R46): wrap a class marked nullable in
//! `Option<inner>` once its type is known. A class stays unknown when only
//! nullability is known — it never invents a type.
//!
//! The sweep runs TWICE in the pipeline: right after the solve (evidence and
//! declarations may already carry a concrete type) and again after the
//! directional call propagation — a nullable parameter with no internal
//! evidence was still `Unknown` at the first sweep, so the call-site type
//! that propagation just landed needs the same wrap (redisSet.seconds).

use super::super::typing;

pub(crate) fn nullable_sweep(
    solved: &mut [typing::Ty],
    roots: &[usize],
    slots: &[typing::Slot],
) -> usize {
    let mut class_nullable = vec![false; solved.len()];
    for (i, slot) in slots.iter().enumerate() {
        if slot.nullable {
            let r = roots[i];
            class_nullable[r] = true;
        }
    }
    let mut wrap: Vec<Option<typing::Ty>> = vec![None; solved.len()];
    for (i, ty) in solved.iter().enumerate() {
        let r = roots[i];
        if r != i || !class_nullable[r] || wrap[r].is_some() {
            continue;
        }
        wrap[r] = typing::nullable_of(ty);
    }
    let applied = wrap.iter().filter(|w| w.is_some()).count();
    for i in 0..solved.len() {
        if let Some(Some(t)) = wrap.get(roots[i]).cloned() {
            solved[i] = t;
        }
    }
    applied
}
