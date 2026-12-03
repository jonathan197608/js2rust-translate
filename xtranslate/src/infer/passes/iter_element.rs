//! P4 iteration bindings take the element type of the solved container. Pure move out of `sv_typing.rs` (Q1b-3); behaviour frozen.

use crate::infer::typing;

/// P4: iteration bindings take their type from a SOLVED container.
///
/// `for (const city of result.entity_has_86400)` — when the container class
/// solved to `Array(elem)`, the binding is `elem`. A for-in container yields
/// string keys regardless of the value type (`for (const k in o)` gives `k:
/// string`), so the binding becomes `Str` once the container is known to be
/// anything. Bindings already solved keep their own evidence; a ⊥ container
/// says nothing.
pub(crate) fn apply_iter_element_pass(
    iter_bindings: &[(usize, usize, bool)],
    solved: &mut [typing::Ty],
) -> usize {
    use crate::infer::typing::Ty;
    let mut filled = 0;
    for &(binding, container, for_in) in iter_bindings {
        if !matches!(solved[binding], Ty::Unknown) {
            continue;
        }
        let cty = &solved[container];
        if for_in {
            // for-in yields string keys whatever the values are; a ⊥ or
            // conflict container says nothing.
            if matches!(cty, Ty::Unknown | Ty::Conflict(_) | Ty::Void) {
                continue;
            }
            solved[binding] = Ty::Str;
            filled += 1;
            continue;
        }
        let elem = match cty {
            Ty::Array(elem) if !matches!(**elem, Ty::Unknown | Ty::Conflict(_)) => (**elem).clone(),
            // Iterating a string yields its characters.
            Ty::Str => Ty::Str,
            _ => continue,
        };
        solved[binding] = elem;
        filled += 1;
    }
    filled
}
