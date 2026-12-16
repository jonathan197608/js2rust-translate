//! Problem extraction from the solved slot types (conflicts and undetermined slots for the ticket). Pure move out of `sv_typing.rs` (Q1b-3); behaviour frozen.

use std::collections::BTreeSet;

use crate::infer::typing;

/// Re-derive the problem list from the final solved types (one entry per
/// equivalence class, reported at its first member), holding back R40's
/// local-only conflict classes. Callers that need the held-back counter use
/// [`problems_with_local_stats`].
///
/// R40 (D8): a class whose EVERY member is a `Local` slot needs no signature
/// annotation — its conflict is a statistic, not an upstream repair item. Such
/// classes are excluded from the returned problem list, matching what the
/// ticket and the undetermined section already do. A class with any non-Local
/// member (param/ret/field/global) keeps its problem: the annotation position
/// is real.
#[allow(dead_code)]
pub(crate) fn problems_from_solved(
    slots: &[typing::Slot],
    solved: &[typing::Ty],
    roots: &[usize],
) -> Vec<typing::Problem> {
    local_aware_problems(slots, solved, roots).0
}

/// Same walk, also returning how many local-only conflict classes were held
/// back (R40 counters for the JSON artifact).
pub(crate) fn problems_with_local_stats(
    slots: &[typing::Slot],
    solved: &[typing::Ty],
    roots: &[usize],
) -> (Vec<typing::Problem>, usize) {
    let (out, local_only, _) = local_aware_problems(slots, solved, roots);
    (out, local_only)
}

/// The M1 type-gate view: every held-back local-only class with the
/// DISTINCT owner set of its members — the gate drops each of those
/// functions, because the corpus-wide defect policy counts local-only
/// conflicts as defects too (they block the strict gate even though R40
/// keeps them out of the ticket's repair list).
pub(crate) fn local_only_owner_map(
    slots: &[typing::Slot],
    solved: &[typing::Ty],
    roots: &[usize],
) -> std::collections::BTreeMap<String, LocalOnlyClass> {
    local_aware_problems(slots, solved, roots).2
}

/// One local-only conflict class as the gate sees it: the owners whose
/// locals converged on contradictory types, plus the conflict's reason.
#[derive(Clone, Debug, Default)]
pub(crate) struct LocalOnlyClass {
    pub(crate) owners: Vec<String>,
    pub(crate) detail: String,
}

type ProblemsWalk = (
    Vec<typing::Problem>,
    usize,
    std::collections::BTreeMap<String, LocalOnlyClass>,
);

fn local_aware_problems(
    slots: &[typing::Slot],
    solved: &[typing::Ty],
    roots: &[usize],
) -> ProblemsWalk {
    use crate::infer::typing::{Problem, ProblemKind, SlotRole};
    // An equivalence class is "local-only" when no member is a param/ret/
    // field/global slot. Field members join a root with an annotation
    // position (the struct's own path context), so they keep the problem.
    let mut class_has_non_local: BTreeSet<usize> = BTreeSet::new();
    let mut class_members: std::collections::BTreeMap<usize, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (i, slot) in slots.iter().enumerate() {
        class_members.entry(roots[i]).or_default().push(i);
        if !matches!(slot.role, SlotRole::Local) {
            class_has_non_local.insert(roots[i]);
        }
    }
    let mut seen: BTreeSet<usize> = BTreeSet::new();
    let mut out = Vec::new();
    let mut local_only_conflicts = 0usize;
    let mut local_only_owner_map: std::collections::BTreeMap<String, LocalOnlyClass> =
        std::collections::BTreeMap::new();
    for (i, slot) in slots.iter().enumerate() {
        let r = roots[i];
        if !seen.insert(r) {
            continue;
        }
        match &solved[i] {
            crate::infer::typing::Ty::Conflict(why) => {
                if !class_has_non_local.contains(&r) {
                    // R40: statistics only — D8 exempts locals from the
                    // signature requirement, so this conflict drives no
                    // repair. The M1 type gate still counts it as a
                    // defect (every owner of the class is blocked).
                    local_only_conflicts += 1;
                    let mut owners: Vec<String> = class_members[&r]
                        .iter()
                        .map(|&m| slots[m].owner.clone())
                        .collect();
                    owners.sort();
                    owners.dedup();
                    local_only_owner_map
                        .entry(format!("class#{r}"))
                        .or_insert(LocalOnlyClass {
                            owners,
                            detail: why.clone(),
                        });
                    continue;
                }
                out.push(Problem {
                    kind: ProblemKind::Conflict,
                    slot: i,
                    label: slot.label(),
                    detail: why.clone(),
                })
            }
            crate::infer::typing::Ty::Unknown => out.push(Problem {
                kind: ProblemKind::Undetermined,
                slot: i,
                label: slot.label(),
                detail: "no evidence reached this slot".into(),
            }),
            _ => {}
        }
    }
    (out, local_only_conflicts, local_only_owner_map)
}

// ---------------------------------------------------------------------------
// Stage B: slot/constraint graph + join-lattice solve (phase-1 inference)
// ---------------------------------------------------------------------------
