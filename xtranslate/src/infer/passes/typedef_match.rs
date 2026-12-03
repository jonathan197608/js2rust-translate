//! P3 verbatim-typedef match: constructed roots take the typedef field types (approximate evidence only). Pure move out of `sv_typing.rs` (Q1b-3); behaviour frozen.

use std::collections::{BTreeMap, BTreeSet};

use crate::infer::typing;

#[derive(Debug)]
pub(crate) struct TypedefMatchStats {
    pub(crate) matched_roots: usize,
    /// Field slots typed by the matched typedef's property types. All carry
    /// the per-slot approx marker (provenance: corpus typedef, never code).
    pub(crate) filled_fields: usize,
}

/// P3: inject the FIELD TYPES of a corpus typedef into a constructed root's
/// member slots. The match rule is the draft §2 rule verbatim (>= 80 % of the
/// root's fields covered, typedef not narrower than the root), so the two
/// stay reconciled by construction. Matched roots only — a full-dictionary
/// expansion is forbidden (the §11.22 B inflation lesson). Every fill lands
/// on a still-⊥ slot and is marked approx: it types, it never accuses, and
/// code evidence always outvotes it.
pub(crate) fn apply_typedef_match_injection(
    slots: &mut [typing::Slot],
    solved: &mut [typing::Ty],
    typedefs: &BTreeMap<String, BTreeMap<String, crate::infer::typing::Ty>>,
) -> TypedefMatchStats {
    use crate::infer::typing::Ty;

    // (owner, root) -> field name set, from Field slots.
    let mut root_fields: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    // (owner, dotted path) -> slot, for the fills below (owned keys: the
    // fills below mutate `slots`).
    let mut field_idx: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut constructed: BTreeSet<(String, String)> = BTreeSet::new();
    for (i, s) in slots.iter().enumerate() {
        match s.role {
            crate::infer::typing::SlotRole::Field => {
                let Some((root, rest)) = s.name.split_once('.') else {
                    continue;
                };
                let field = rest.split(['.', '[']).next().unwrap_or("");
                if field.is_empty() {
                    continue;
                }
                root_fields
                    .entry((s.owner.clone(), root.to_string()))
                    .or_default()
                    .insert(field.to_string());
                field_idx
                    .entry((s.owner.clone(), s.name.clone()))
                    .or_insert(i);
            }
            crate::infer::typing::SlotRole::Local if s.source == "literal:object" => {
                constructed.insert((s.owner.clone(), s.name.clone()));
            }
            _ => {}
        }
    }

    let mut stats = TypedefMatchStats {
        matched_roots: 0,
        filled_fields: 0,
    };
    for ((owner, root), fields) in &root_fields {
        if !constructed.contains(&(owner.clone(), root.clone())) || fields.is_empty() {
            continue;
        }
        let mut best: Option<(&str, usize)> = None;
        for (name, props) in typedefs {
            let covered = fields
                .iter()
                .filter(|f| props.contains_key(f.as_str()))
                .count();
            if covered * 5 < fields.len() * 4 || props.len() < fields.len() {
                continue;
            }
            match best {
                Some((_, c)) if c >= covered => {}
                _ => best = Some((name.as_str(), covered)),
            }
        }
        let Some((name, _)) = best else {
            continue;
        };
        stats.matched_roots += 1;
        let Some(props) = typedefs.get(name) else {
            continue;
        };
        for field in fields {
            let Some(t) = props.get(field.as_str()) else {
                continue;
            };
            if matches!(t, Ty::Unknown) {
                continue;
            }
            let path = format!("{root}.{field}");
            let Some(&i) = field_idx.get(&(owner.clone(), path)) else {
                continue;
            };
            if !matches!(solved[i], Ty::Unknown) {
                continue;
            }
            solved[i] = t.clone();
            slots[i].mark_approx();
            stats.filled_fields += 1;
        }
    }
    stats
}
