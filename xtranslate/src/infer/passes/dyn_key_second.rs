//! R15 second pass: classify scan-time-unresolved dynamic-key sites by the
//! KEY's post-solve type. Pure addition (Q2 gap 3); sites already resolved by
//! scan-time evidence are not re-processed.

use crate::infer::typing::{SlotRole, Ty};

pub(crate) struct DynKeySecondStats {
    /// Containers typed object (key solved to string).
    pub(crate) obj_typed: usize,
    /// Containers typed array (key solved to i64/f64).
    pub(crate) array_typed: usize,
    /// Sites where the key stayed bottom / conflicted: no guess.
    pub(crate) unresolved: usize,
}

/// R15 gap-3: re-decide `x[k]` sites the shape probe could not classify.
///
/// The scan-time rule reads only evidence collected in the same body BEFORE
/// the whole walk finishes (`numeric_names`, `string_paths`), so a key typed
/// by later machinery — an iteration binding over a string array
/// (`for (const type of mobileTypes) … orderData[type]`, R13's element
/// backfill) or a call-result flow — reads as unresolved and its container
/// falls to the weak string. Here, AFTER solve + iter element pass, the key's
/// slot is re-read: `Str` ⇒ the container is an object (nested-struct
/// evidence, the same reading `finish()` gives scan-time string keys);
/// `I64`/`F64` ⇒ an array. A still-bottom key proves nothing — no guess.
///
/// Evidence is injected only into STILL-BOTTOM container slots: a container
/// with real evidence keeps it (approximation-yields discipline, R22③).
pub(crate) fn apply_dyn_key_second_pass(
    slots: &[crate::infer::typing::Slot],
    solved: &mut [Ty],
    structs: &mut std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    pending: &[(String, String)],
) -> DynKeySecondStats {
    let mut stats = DynKeySecondStats {
        obj_typed: 0,
        array_typed: 0,
        unresolved: 0,
    };
    // (owner, key local name) -> solved key type. A key local of the same
    // name in one fn is one slot (first use), so the last hit wins; keys are
    // per-function scopes and sites are grouped per fn anyway.
    let mut key_tys: std::collections::HashMap<(&str, &str), Ty> = std::collections::HashMap::new();
    for (i, s) in slots.iter().enumerate() {
        if matches!(s.role, SlotRole::Local) {
            key_tys.insert((s.owner.as_str(), s.name.as_str()), solved[i].clone());
        }
    }
    // Decide first, write after: key_tys and solved must not alias-borrow.
    let mut writes: Vec<(usize, Ty)> = Vec::new();
    for (container, key) in pending {
        let mut matched = None;
        let mut owner_key_ty = None;
        for (i, s) in slots.iter().enumerate() {
            if s.name == *container && matches!(solved[i], Ty::Unknown) {
                if let Some(kty) = key_tys.get(&(s.owner.as_str(), key.as_str())) {
                    matched = Some(i);
                    owner_key_ty = Some(kty.clone());
                    break;
                }
            }
        }
        let (Some(slot), Some(kty)) = (matched, owner_key_ty) else {
            // No (container-slot, key) pair in the same fn with the container
            // still bottom: either already typed (nothing to do) or the key
            // never got a slot (no guess).
            stats.unresolved += 1;
            continue;
        };
        match kty {
            Ty::Str => {
                // Same reading as finish()'s string-key branch: nested object
                // evidence, struct registered with the shape probe's field
                // set for that path (empty is fine — subset join).
                let mut name = container.clone();
                name = name.replace('.', "_").replace("[]", "_elem");
                let name = format!("S_dyn_{}", name.trim_matches('_'));
                structs.entry(name.clone()).or_default();
                writes.push((slot, Ty::Obj(name)));
                stats.obj_typed += 1;
            }
            Ty::I64 | Ty::F64 => {
                writes.push((slot, Ty::Array(Box::new(Ty::Unknown))));
                stats.array_typed += 1;
            }
            // Bottom / conflict / anything else: no guess (R15 "未定不猜").
            _ => stats.unresolved += 1,
        }
    }
    for (slot, ty) in writes {
        solved[slot] = ty;
    }
    stats
}
