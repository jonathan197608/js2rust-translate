//! P3-3c-2 (cross-owner read propagation): a wire-forwarder response that a
//! corpus fn PASSES THROUGH carries its read set at the CONSUMER's side.
//!
//! `query_b2x` is `const resp = await golang(..); return resp` — the wire
//! short-circuit (11/N) keeps ITS local ⊥ and the fn's own body never reads
//! a member, so no per-site struct ever forms. The read set lives in the
//! CALLER: `const b2x_resp = await query_b2x(..); b2x_resp.errmsg` solved to
//! a complete struct long ago. Same for an argument pass-through
//! (`parseEopParam(mapping, respJson)`: the callee's parameter walks give
//! `respJson.ErrMsg`, the wire local itself stays ⊥).
//!
//! This pass bridges the recorded graph edges (`return x` is an eq, a call
//! result is a flow, an argument is a param_args entry) and copies the
//! CONSUMER-side field slots back onto the wire local. The struct names are
//! BORROWED from the consuming side — never minted here — so the borrowed
//! shape is already complete and registered; the callee's artifact record
//! then points at it (`(callee, resp) -> Option<Obj(S_..)>, await:<row>`),
//! which is exactly the (owner, var) evidence the transport R resolution
//! consults.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::infer::engine::{ArgTy, InferResult, WireForwarders};
use crate::infer::typing::{self, SlotRole, Ty};

#[derive(Default, Debug)]
pub(crate) struct WireReadStats {
    /// Wire locals that received a consumer read set.
    pub(crate) sites: usize,
    /// Field slots injected.
    pub(crate) fields: usize,
    /// Pass-through sites held closed (no consumer typed its local, or two
    /// consumers disagreed about the shape — the caller-side read set never
    /// formed a single honest struct).
    pub(crate) skipped: usize,
}

/// The Obj struct name at a solved ty's core (through any Option wrapper).
fn obj_core(t: &Ty) -> Option<&String> {
    match t {
        Ty::Obj(name) => Some(name),
        Ty::Opt(inner) => obj_core(inner),
        _ => None,
    }
}

/// The per-site registry spelling of a path inside an owner (`S_<owner>_
/// <path snake>` — Builder::struct_name's rule).
fn per_site_name(owner: &str, path: &str) -> String {
    let norm = path.replace('.', "_").replace("[]", "_elem");
    format!("S_{owner}_{norm}")
}

/// Whether slot `i` is a wire-local of this corpus: a Local whose source is
/// `await:<row>` with the row a registered wire forwarder.
fn is_wire_local(res: &InferResult, i: usize, wire: &WireForwarders) -> bool {
    let s = &res.slots[i];
    if s.role != SlotRole::Local {
        return false;
    }
    match s.source.strip_prefix("await:") {
        Some(row) => wire.js.contains(row),
        None => false,
    }
}

pub(crate) fn apply_wire_read_propagation(
    res: &mut InferResult,
    solved: &mut Vec<Ty>,
    wire: &WireForwarders,
) -> WireReadStats {
    let mut stats = WireReadStats::default();

    // ---- collect the (owner, name) keys that already exist (dedup) -----
    // Rebuilt once; injections append within the same pass only against
    // this snapshot (a borrowed name set never collides with itself —
    // same consumer, same struct — but a W receiving two consumer views
    // must not double-inject a field).
    let mut existing: HashSet<(String, String)> = res
        .slots
        .iter()
        .map(|s| (s.owner.clone(), s.name.clone()))
        .collect();

    // -- helper: inject every deep slot of one consumer root onto a wire
    // local, borrowing the consumer's own names ---------------------------
    // `slots` and `solved` are appended inside; only the pre-pass snapshot
    // of the consumer's deep slots is walked.
    let inject_deep = |res: &mut InferResult,
                       solved: &mut Vec<Ty>,
                       existing: &mut HashSet<(String, String)>,
                       consumer_root: usize,
                       wire_local: usize,
                       stats: &mut WireReadStats|
     -> Option<Ty> {
        let root_name = res.slots[consumer_root].name.clone();
        let root_owner = res.slots[consumer_root].owner.clone();
        let target_root = res.slots[wire_local].name.clone();
        let target_owner = res.slots[wire_local].owner.clone();
        let mut root_ty: Option<Ty> = None;
        for i in 0..res.slots.len() {
            if res.slots[i].owner != root_owner || i == consumer_root {
                continue;
            }
            let (field, slot_file, slot_line) = {
                let s = &res.slots[i];
                let field: &str = s
                    .name
                    .strip_prefix(root_name.as_str())
                    .and_then(|rest| {
                        // `.f` chains and `[]` element paths both belong to the
                        // root's tree; an unrelated longer name that merely
                        // shares the prefix (`resp2` after `resp`) does not.
                        rest.starts_with(['.', '[']).then_some(rest)
                    })
                    .unwrap_or("");
                (field.to_string(), s.file.clone(), s.line)
            };
            if field.is_empty() {
                continue;
            }
            if res.slots[i].role == SlotRole::Local && !field.starts_with('[') {
                // A nested binding with the same name prefix (shadowing or
                // a sibling local) is not this root's member; only Field
                // slots (`resp.f`, `resp[].f`, `resp[]`) are.
                continue;
            }
            let new_name = format!("{target_root}{field}");
            if existing.contains(&(target_owner.clone(), new_name.clone())) {
                continue;
            }
            existing.insert((target_owner.clone(), new_name.clone()));
            let mut slot = typing::Slot::new(target_owner.clone(), SlotRole::Field, new_name);
            slot.file = slot_file;
            slot.line = slot_line;
            res.slots.push(slot);
            solved.push(solved[i].clone());
            stats.fields += 1;
            if root_ty.is_none() && !field.starts_with('[') {
                // The parent of the shallowest injected field is the wire
                // local itself; the consumer ROOT's own type is what the
                // pass-through carries.
                root_ty = Some(solved[consumer_root].clone());
            }
        }
        root_ty
    };

    // ---- Channel A: `return <wire-ident>` pass-through ------------------
    // eq (ret, W) with W a same-owner wire local; flows (L, ret) give the
    // consumers. Every consumer solved to the SAME struct may lend it; two
    // different structs is a real disagreement and stays closed.
    let ret_owner: HashMap<usize, String> = res
        .fn_index
        .iter()
        .map(|(k, v)| (v.ret, k.clone()))
        .collect();
    let mut by_ret: HashMap<usize, Vec<usize>> = HashMap::new();
    for &(a, b) in &res.eqs {
        for (x, y) in [(a, b), (b, a)] {
            if let Some(owner) = ret_owner.get(&x) {
                if res.slots[y].role == SlotRole::Local
                    && &res.slots[y].owner == owner
                    && is_wire_local(res, y, wire)
                {
                    by_ret.entry(x).or_default().push(y);
                }
            }
        }
    }
    for (ret_c, wire_locals) in by_ret {
        let callers: Vec<usize> = res
            .flows
            .iter()
            .filter(|&&(_, src)| src == ret_c)
            .map(|&(l, _)| l)
            .filter(|&l| res.slots[l].role == SlotRole::Local)
            .collect();
        // The struct every typed consumer agrees on.
        let mut names: Vec<String> = callers
            .iter()
            .filter_map(|&l| obj_core(&solved[l]).cloned())
            .collect();
        names.sort();
        names.dedup();
        let lender: Option<usize> = match names.len() {
            1 => callers
                .iter()
                .copied()
                .find(|&l| obj_core(&solved[l]).map(String::as_str) == Some(names[0].as_str())),
            _ => None,
        };
        for &w in &wire_locals {
            if obj_core(&solved[w]).is_some() {
                continue; // the site's own read set already formed
            }
            let Some(l) = lender else {
                stats.skipped += 1;
                continue;
            };
            if let Some(ty) = inject_deep(res, solved, &mut existing, l, w, &mut stats) {
                solved[w] = ty;
                stats.sites += 1;
            } else {
                stats.skipped += 1;
            }
        }
    }

    // ---- Channel B: wire local passed as an ARGUMENT ---------------------
    // `parseEopParam(mapping, respJson)`: the callee's parameter walks give
    // the wire local its read set. The struct borrowed is the parameter's
    // own per-site shape (registered here when the parameter itself never
    // formed one — the field set is the parameter's deep tree).
    let param_args = res.param_args.clone();
    for &(p, ref cand, _) in &param_args {
        let w = match cand {
            ArgTy::Slot(w) => *w,
            _ => continue,
        };
        if !is_wire_local(res, w, wire) || obj_core(&solved[w]).is_some() {
            continue;
        }
        let p_name = res.slots[p].name.clone();
        let p_owner = res.slots[p].owner.clone();
        // The parameter's deep Field slots.
        let deep: Vec<usize> = (0..res.slots.len())
            .filter(|&i| {
                res.slots[i].owner == p_owner
                    && i != p
                    && res.slots[i].role == SlotRole::Field
                    && res.slots[i]
                        .name
                        .strip_prefix(p_name.as_str())
                        .is_some_and(|rest| rest.starts_with(['.', '[']) && !rest.starts_with("[]"))
            })
            .collect();
        if deep.is_empty() {
            continue;
        }
        // Borrow the parameter's struct when one formed; else register the
        // per-site name with the first level of the deep tree.
        let s_name = obj_core(&solved[p])
            .cloned()
            .unwrap_or_else(|| per_site_name(&p_owner, &p_name));
        if !res.structs.contains_key(&s_name) {
            let mut fields = BTreeSet::new();
            for &i in &deep {
                if let Some(rest) = res.slots[i].name.strip_prefix(p_name.as_str()) {
                    if rest.starts_with('.') {
                        if let Some(first) = rest.strip_prefix('.') {
                            // only the first segment belongs to THIS struct
                            let seg = first.split(['.', '[']).next().unwrap_or(first);
                            fields.insert(seg.to_string());
                            continue;
                        }
                    }
                    fields.insert("__elem".to_string()); // `p[].f` element paths
                }
            }
            res.structs.insert(s_name.clone(), fields);
        }
        let root_ty = Ty::Opt(Box::new(Ty::Obj(s_name)));
        let _ = inject_deep(res, solved, &mut existing, p, w, &mut stats);
        solved[w] = root_ty;
        stats.sites += 1;
    }

    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infer::typing::Slot;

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

    fn add(res: &mut InferResult, owner: &str, role: SlotRole, name: &str, source: &str) -> usize {
        let mut s = Slot::new(owner, role, name);
        s.source = source.to_string();
        res.slots.push(s);
        res.slots.len() - 1
    }

    fn wire() -> WireForwarders {
        WireForwarders {
            uniques: ["js_async_golang".to_string()].into_iter().collect(),
            js: ["golang".to_string()].into_iter().collect(),
        }
    }

    fn index(res: &mut InferResult, owner: &str, ret: usize) {
        res.fn_index.insert(
            owner.to_string(),
            crate::infer::engine::FnSlotInfo {
                is_entry: false,
                is_async: true,
                params: vec![],
                param_names: vec![],
                param_pos: vec![],
                ret,
            },
        );
    }

    /// Channel A: the query_b2x shape (return of the wire local) — the
    /// caller's read walks formed its struct long ago; the wire
    /// local must borrow it verbatim, with the same field slots injected
    /// under the callee's owner.
    #[test]
    fn return_pass_through_lends_the_caller_read_set() {
        let mut res = empty_result();
        let cal_ret = add(
            &mut res,
            "routes_72_route_query_b2x",
            SlotRole::Ret,
            "query_b2x",
            "",
        );
        let cal_w = add(
            &mut res,
            "routes_72_route_query_b2x",
            SlotRole::Local,
            "resp",
            "await:golang",
        );
        res.eqs.push((cal_ret, cal_w));
        let caller_l = add(
            &mut res,
            "routes_72_route",
            SlotRole::Local,
            "b2x_resp",
            "await:query_b2x",
        );
        let caller_f1 = add(
            &mut res,
            "routes_72_route",
            SlotRole::Field,
            "b2x_resp.errmsg",
            "",
        );
        let caller_f2 = add(
            &mut res,
            "routes_72_route",
            SlotRole::Field,
            "b2x_resp.biz",
            "",
        );
        let caller_f3 = add(
            &mut res,
            "routes_72_route",
            SlotRole::Field,
            "b2x_resp.biz.statusCode",
            "",
        );
        res.flows.push((caller_l, cal_ret));
        index(&mut res, "routes_72_route_query_b2x", cal_ret);

        let mut solved = vec![Ty::Unknown; res.slots.len()];
        solved[caller_l] = Ty::Opt(Box::new(Ty::Obj("S_routes_72_route_b2x_resp".into())));
        solved[caller_f1] = Ty::Opt(Box::new(Ty::Str));
        solved[caller_f2] = Ty::Opt(Box::new(Ty::Obj("S_routes_72_route_b2x_resp_biz".into())));
        solved[caller_f3] = Ty::Opt(Box::new(Ty::Str));
        solved[cal_w] = Ty::Opt(Box::new(Ty::Str));

        let stats = apply_wire_read_propagation(&mut res, &mut solved, &wire());
        assert_eq!(
            stats.sites, 1,
            "the pass-through site must bridge: {stats:?}"
        );
        assert_eq!(
            stats.fields, 3,
            "errmsg/biz/biz.statusCode inject: {stats:?}"
        );
        assert_eq!(
            solved[cal_w].to_string(),
            "Option<Obj(S_routes_72_route_b2x_resp)>"
        );
        for want in ["resp.errmsg", "resp.biz", "resp.biz.statusCode"] {
            assert!(
                res.slots
                    .iter()
                    .any(|s| s.owner == "routes_72_route_query_b2x" && s.name == want),
                "injected slot {want} missing"
            );
        }
    }

    /// Two consumers solved the same pass-through to DIFFERENT structs — a
    /// real disagreement about the wire; nothing may lend.
    #[test]
    fn disagreeing_consumers_lend_nothing() {
        let mut res = empty_result();
        let cal_ret = add(&mut res, "callee", SlotRole::Ret, "f", "");
        let cal_w = add(&mut res, "callee", SlotRole::Local, "resp", "await:golang");
        res.eqs.push((cal_ret, cal_w));
        let l1 = add(&mut res, "a_route", SlotRole::Local, "x", "await:f");
        let f1 = add(&mut res, "a_route", SlotRole::Field, "x.code", "");
        let l2 = add(&mut res, "b_route", SlotRole::Local, "y", "await:f");
        let f2 = add(&mut res, "b_route", SlotRole::Field, "y.data", "");
        res.flows.push((l1, cal_ret));
        res.flows.push((l2, cal_ret));
        index(&mut res, "callee", cal_ret);

        let mut solved = vec![Ty::Unknown; res.slots.len()];
        solved[l1] = Ty::Opt(Box::new(Ty::Obj("S_a_resp".into())));
        solved[f1] = Ty::Opt(Box::new(Ty::Str));
        solved[l2] = Ty::Opt(Box::new(Ty::Obj("S_b_resp".into())));
        solved[f2] = Ty::Opt(Box::new(Ty::Str));
        solved[cal_w] = Ty::Opt(Box::new(Ty::Str));

        let stats = apply_wire_read_propagation(&mut res, &mut solved, &wire());
        assert_eq!(stats.sites, 0, "a disagreement must not lend: {stats:?}");
        assert_eq!(stats.skipped, 1, "the site is held closed: {stats:?}");
        assert_eq!(solved[cal_w].to_string(), "Option<String>");
    }

    /// Channel B: the func019 shape (the wire local as an argument) — the callee parameter's
    /// walks lend the wire local its read set (func019's shape); the struct
    /// borrows the parameter's per-site name and is registered here.
    #[test]
    fn argument_pass_through_lends_the_parameter_reads() {
        let mut res = empty_result();
        let w = add(
            &mut res,
            "func019",
            SlotRole::Local,
            "respJson",
            "await:golang",
        );
        let p = add(&mut res, "parse_eop_param", SlotRole::Param(0), "resp", "");
        let pf1 = add(
            &mut res,
            "parse_eop_param",
            SlotRole::Field,
            "resp.ErrMsg",
            "",
        );
        let pf2 = add(
            &mut res,
            "parse_eop_param",
            SlotRole::Field,
            "resp.Results",
            "",
        );
        res.param_args.push((p, ArgTy::Slot(w), "site".to_string()));

        let mut solved = vec![Ty::Unknown; res.slots.len()];
        solved[pf1] = Ty::Opt(Box::new(Ty::Str));
        solved[pf2] = Ty::Opt(Box::new(Ty::Str));
        solved[w] = Ty::Opt(Box::new(Ty::Str));

        let stats = apply_wire_read_propagation(&mut res, &mut solved, &wire());
        assert_eq!(stats.sites, 1, "the argument site must bridge: {stats:?}");
        assert_eq!(solved[w].to_string(), "Option<Obj(S_parse_eop_param_resp)>");
        for want in ["respJson.ErrMsg", "respJson.Results"] {
            assert!(
                res.slots
                    .iter()
                    .any(|s| s.owner == "func019" && s.name == want),
                "injected slot {want} missing"
            );
        }
        let reg = res
            .structs
            .get("S_parse_eop_param_resp")
            .expect("registered");
        assert!(reg.contains("ErrMsg") && reg.contains("Results"), "{reg:?}");
    }
}
