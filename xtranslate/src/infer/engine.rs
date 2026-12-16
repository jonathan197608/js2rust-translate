//! M1 stage B: slot collection + constraint generation over the corpus.
//!
//! Scope boundary: only TOP-LEVEL functions reported by `symbol_table::build`
//! (declarations, `const f = function`, `const f = () =>`) get slots. Nested
//! closures are skipped — their captures belong to stage C, where the struct /
//! closure story is settled.
//!
//! Evidence flows three ways (PLAN §8):
//!   * assignment / declaration initialiser → Eq(local, expr)
//!   * call argument → Eq(callee param, arg)
//!   * `return expr` → Eq(fn ret, expr)
//!
//! plus direct evidence from literals and JSDoc annotations.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use oxc::ast::ast::*;
use oxc::ast_visit::Visit;

use js2rust::symbol_table::SymbolTable;

use super::consteval::Val;
use super::project::Projections;
use super::schema;
use super::shape;
use super::typing::{self, Slot, SlotRole, Ty, number_literal_to_ty};

// Submodules: model types, JSDoc reading, AST helpers, the builder's
// inherent impls, the body walker, the corpus scan and the entry point.
// The bin root loads this file through `#[path]`, which pins the submodule
// search directory to `src/bin/sv_typing/`, so keep the `infer/` prefix here.
#[path = "infer_inner/model.rs"]
mod model;

pub use self::model::{
    AlignCandidate, ArgTy, CorpusFile, FnSlotInfo, GlobalBinding, InferResult, InferStats,
};
// `ExprTy` stays infer-internal: children reach it as `super::ExprTy`.
use self::model::ExprTy;

/// P3-3c-2 (per-site wires): the toml rows whose sig RETURNS
/// `serde_json::Value` — host wire forwarders (`golang`, `java`,
/// `funcScript`, the eop wrappers, …). The response shape is a function of
/// the ENDPOINT (a runtime string), never of the corpus, so no call-site
/// unification or same-field-set name merge is honest. Two views of one
/// fact: `uniques` keys the corpus fn symbols (call_ty's short-circuit);
/// `js` keys the `await:<js>` rhs-source labels (the wire-root struct
/// marking in the shape scan, and the canon skip).
#[derive(Default, Clone, Debug)]
pub(crate) struct WireForwarders {
    pub uniques: HashSet<String>,
    pub js: HashSet<String>,
}

#[path = "infer_inner/jsdoc.rs"]
mod jsdoc;
use self::jsdoc::*;
// Read by `sv_typing.rs` for the repair-ticket union/sentinel audit.
pub(super) use self::jsdoc::jsdoc_ty;
// Read by `passes/jsdoc_ret_fields.rs` (D-11, S2B): the inline-object
// `@returns` declaration readers.
pub(super) use self::jsdoc::{jsdoc_inline_fields, jsdoc_ret_object_fields};

#[path = "infer_inner/helpers.rs"]
mod helpers;
use self::helpers::*;
// Shared with `dynamic.rs`, which resolves callees through `super::infer`.
pub(crate) use self::helpers::resolve_callee_in;

#[path = "infer_inner/builder/mod.rs"]
mod builder;

#[path = "infer_inner/visit.rs"]
mod visit;

#[path = "infer_inner/scan.rs"]
mod scan;
use self::scan::*;
pub(super) use self::scan::{FnNode, collect_top_level};
// Binding-name collection is also called from `shape.rs`.
pub(crate) use self::scan::collect_binding_names;

#[path = "infer_inner/entry.rs"]
mod entry;
use self::entry::const_literal_ty;
pub(super) use self::entry::infer;

#[cfg(test)]
#[path = "infer_inner/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "infer_inner/d7_tests.rs"]
mod d7_tests;

struct Builder<'a> {
    st: &'a SymbolTable,
    module: String,
    imports: HashMap<String, (String, String)>, // local -> (module, imported)
    local_fns: HashMap<String, String>,         // js_name -> unique_name (same module)
    /// Same-file top-level consts (js_name -> Ty from the literal), for R33.
    file_consts: HashMap<String, Ty>,
    slots: Vec<Slot>,
    eqs: Vec<(usize, usize)>,
    stats: InferStats,
    fn_index: BTreeMap<String, FnSlotInfo>,
    /// Fns that call one of their own parameters (golang/graphql-style
    /// wrappers). Their return type is a function of the callback, so it must
    /// NOT be unified with any call site — doing so chains every `await
    /// golang(...)` into one giant class.
    combinators: HashSet<String>,
    /// D7 dynamic boundaries: their ret is never unified with a call site.
    dynamic: HashSet<String>,
    /// P3-3c-2 (per-site wires): host wire forwarders — js/async.js
    /// `golang`/`java`/`funcScript`/…, the toml rows whose sig RETURNS
    /// `serde_json::Value`. The response shape is a function of the
    /// ENDPOINT (the first argument, a runtime string), never of the
    /// corpus — every call site's local must stay its own class, or all
    /// 239 golang sites solve into ONE giant join (the shared-name
    /// conflicts the 7/N gate kept demoting). A call there returns ⊥ and
    /// the site's own read set (owner-scoped struct) owns the type.
    wire: WireForwarders,
    /// P3-3c-2: the shape structs whose ROOT is a wire-forwarder response
    /// (`await golang(...)`'s local and its member/elem paths). Never
    /// canonicalized onto another fn's same-field-set struct — equal
    /// field NAMES are not an equal WIRE (eop014 and eop019 both say
    /// Results, one is an array of objects and the other a string).
    wire_structs: HashSet<String>,
    /// Directional arg→param candidates: (param slot, argument type, site).
    param_args: Vec<(usize, ArgTy, String)>,
    /// P3-1b: per-site transport-boundary evidence — call sites into D7
    /// boundary functions, `(callee unique, site, param slot, arg
    /// candidate)`. The D7 arm of `call_ty` returns before the generic
    /// argument loop, so `param_args` never sees these; the T-row
    /// monomorphization (`BOUNDARY_STATIC_PLAN.md`) consumes this.
    pub(crate) boundary_sites: Vec<(String, String, usize, ArgTy)>,
    /// Directed call-result flows: (consumer slot, callee ret slot).
    flows: Vec<(usize, usize)>,
    /// Corpus file being scanned and its line index (for `rel:line` labels).
    cur_file: String,
    lines: typing::LineIndex,
    /// JSDoc declarations that name a union (`{string|number}`) — each is a
    /// defect: the business never allows a value to be two types.
    pub(crate) union_decls: Vec<(String, String, String)>, // (owner, name, raw)
    pub(crate) sentinel_decls: Vec<(String, String, String)>,
    /// P4: for-of / for-in bindings — (binding slot, container slot, for-in?).
    pub(crate) iter_bindings: Vec<(usize, usize, bool)>,
    /// R42 (Q2 gap 8): per-FUNCTION throw-site forms, in body order. Owner is
    /// `self.owner` at the time; cleared in `begin_fn` (see builder). Feeds
    /// the function-level can-throw decision and the variant census.
    pub(crate) throw_forms: Vec<String>,
    /// R42: owner -> the drained per-fn throw forms (begin_fn collects them
    /// here after the body walk so the census survives into InferResult).
    pub(crate) fn_throws: std::collections::BTreeMap<String, Vec<String>>,
    /// R15 second-pass candidates: `x[k]` sites unresolved at scan time,
    /// `(container path (with []), key local name)`. Keyed by NAME, not
    /// slot id — the key's slot may be created after the site in body order;
    /// the pass re-resolves (owner, Local, name) at solve time.
    pub(crate) dyn_key_pending: Vec<(String, String)>,
    /// S1 alignment candidates (see [`AlignCandidate`]).
    pub(crate) align_candidates: Vec<AlignCandidate>,
    /// Projection evidence injected this body: (slot, evidence index, root
    /// name). After the body walk, an entry whose ROOT value solved to an
    /// approximation (`const r = await hostCall(); r.f`) is downgraded to
    /// approximate evidence too — the member type is a guess riding on a
    /// guess and must never be reported as a corpus defect.
    pub(crate) proj_evs: Vec<(usize, usize, String)>,
    /// N7b: module-level `let`/`var` bindings, one slot per binding shared
    /// by every function in the file (emitted as `Arc<Mutex<T>>`).
    pub(crate) globals: Vec<GlobalBinding>,
    /// N7a: folded module `const` values, keyed (module, js name).
    folded: &'a BTreeMap<(String, String), Val>,
    /// N7b: `module:name` -> root slot of a mutable module binding.
    global_slots: HashMap<String, usize>,
    /// N7b: `module|path` -> slot of a member path on a mutable binding.
    global_paths: HashMap<String, usize>,
    /// Projection layer: schema-expanded structs (codegen ground truth).
    proj: Projections,
    /// GraphQL schema: response root fields of `await graphql(...)` get their
    /// types from the query text × schema, not from a hand-written JSDoc.
    schema: Option<schema::Schema>,
    /// Global fallback: field name → types seen anywhere (unambiguous only).
    global: BTreeMap<String, Vec<Ty>>,
    /// Projection root of the file being scanned (`func/ai_gen.js` → `FuncAiGen`).
    proj_root: Option<String>,
    /// stage C: dotted path → slot (struct member slots, lazily created).
    path_slots: HashMap<String, usize>,
    /// stage C: struct registry accumulated across all fns.
    structs: BTreeMap<String, BTreeSet<String>>,
    /// Current function context.
    owner: String,
    /// 1-based declaration line of the current function (repair-ticket
    /// positioning); slots created while it is set inherit it.
    cur_fn_line: u32,
    param_slots: Vec<usize>,
    locals: HashMap<String, usize>,
    ret_slot: Option<usize>,
    /// Did the CURRENT function execute a `return`? Reset per function in
    /// scan_body; nested function bodies are never descended into, so an
    /// inner `return` cannot dirty this.
    saw_return: bool,
}
