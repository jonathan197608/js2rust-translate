//! Problem extraction from the solved slot types (conflicts and undetermined slots for the ticket). Pure move out of `sv_typing.rs` (Q1b-3); behaviour frozen.

use std::collections::BTreeSet;

use crate::infer::typing;

/// Re-derive the problem list from the final solved types (one entry per
/// equivalence class, reported at its first member).
pub(crate) fn problems_from_solved(
    slots: &[typing::Slot],
    solved: &[typing::Ty],
    roots: &[usize],
) -> Vec<typing::Problem> {
    use crate::infer::typing::{Problem, ProblemKind};
    let mut seen: BTreeSet<usize> = BTreeSet::new();
    let mut out = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        let r = roots[i];
        if !seen.insert(r) {
            continue;
        }
        match &solved[i] {
            crate::infer::typing::Ty::Conflict(why) => out.push(Problem {
                kind: ProblemKind::Conflict,
                slot: i,
                label: slot.label(),
                detail: why.clone(),
            }),
            crate::infer::typing::Ty::Unknown => out.push(Problem {
                kind: ProblemKind::Undetermined,
                slot: i,
                label: slot.label(),
                detail: "no evidence reached this slot".into(),
            }),
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Stage B: slot/constraint graph + join-lattice solve (phase-1 inference)
// ---------------------------------------------------------------------------
