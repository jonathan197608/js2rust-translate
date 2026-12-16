//! Inference model: the corpus/result types the builder produces and the
//! expression-typing view it consumes. Pure move out of `infer.rs` (Q1a-1);
//! behaviour frozen.

use super::*;

/// Caller-provided view of the corpus (already read from disk by the bin).
pub struct CorpusFile {
    pub rel: String,
    pub src: String,
}

#[derive(Default, Debug)]
pub struct InferStats {
    pub files: usize,
    pub fns_with_slots: usize,
    pub fns_skipped_no_node: usize,
    pub slots: usize,
    pub params: usize,
    pub locals: usize,
    pub eqs: usize,
    pub evidence: usize,
    pub jsdoc_slots: usize,
    /// Type evidences injected by the projection layer.
    pub proj_evidence: usize,
    /// Response root fields typed from the query text × schema.
    pub schema_evidence: usize,
    /// N7b: module-level mutable bindings registered as global roots.
    pub globals: usize,
    /// N7a: module consts folded to their final literal value.
    pub consts_folded: usize,
}

pub struct InferResult {
    pub slots: Vec<Slot>,
    pub eqs: Vec<(usize, usize)>,
    pub stats: InferStats,
    /// owner key → (param slots, ret slot, param names)
    pub fn_index: BTreeMap<String, FnSlotInfo>,
    /// struct registry (stage C): name → member names, from access chains +
    /// literals, one struct per (fn, path prefix).
    pub structs: BTreeMap<String, BTreeSet<String>>,
    /// Directional arg→param candidates, resolved after solving.
    pub param_args: Vec<(usize, ArgTy, String)>,
    /// P3-1b: per-site transport-boundary evidence — every call site into
    /// a D7 boundary function, as `(callee unique name, site, param slot,
    /// arg candidate)`. The D7 arm of `call_ty` returns before the
    /// generic argument loop, so `param_args` never sees these; the T-row
    /// signature derivation (BOUNDARY_STATIC_PLAN.md) monomorphizes from
    /// this evidence plus the census fingerprints. The ret direction is
    /// NOT recorded here: D7 callers take the projection approximation
    /// (`S1`/`Approx`), visible in the caller-local solved types.
    pub boundary_sites: Vec<(String, String, usize, ArgTy)>,
    /// Directed call-result flows: (consumer slot, callee ret slot). The
    /// callee's type flows into the consumer, never the other way.
    pub flows: Vec<(usize, usize)>,
    /// JSDoc union declarations (`{owner, name, raw}`) — corpus defects.
    pub union_decls: Vec<(String, String, String)>,
    /// JSDoc `T|boolean` unions — sentinel-SUSPECT: maybe the value-or-false
    /// idiom (Option under D3), maybe a real two-state return. Upstream must
    /// confirm; neither the type lattice nor the defect list decides for them.
    pub sentinel_decls: Vec<(String, String, String)>,
    /// P4: for-of / for-in head bindings — (binding slot, container slot,
    /// is for-in). Recorded only when BOTH slots already exist (the binding
    /// via an earlier use or declaration, the container via an access chain
    /// in the shape scan): never a phantom slot for an unused binding.
    pub iter_bindings: Vec<(usize, usize, bool)>,
    /// R15 second pass candidates — `x[k]` sites the scan-time evidence
    /// could not classify, as `(container path with trailing [], key local
    /// name)`. The post-solve pass reads the KEY's solved slot: string ⇒
    /// the container is an object, numeric ⇒ an array. Sites whose container
    /// path never got a slot (no other evidence) are dropped.
    pub dyn_key_pending: Vec<(String, String)>,
    /// R42 (Q2 gap 8): owner -> per-fn throw-site forms (business /
    /// business_err / rethrow / host / other, one entry per `throw`). An
    /// owner present here IS the function-level can-throw decision; the
    /// emission-side variant switch stays with the emitter (deferred M3).
    pub fn_throws: BTreeMap<String, Vec<String>>,
    /// S1 alignment candidates, recorded where the projection layer already
    /// resolves a path against the file's own schema-expanded root: one row
    /// per (EXACT resolution, struct-typed leaf). Exact root resolution
    /// only: the global same-name fallback resolves the LEAF FIELD by name
    /// and so says nothing about the enclosing shape's schema identity.
    pub align_candidates: Vec<AlignCandidate>,
    /// N7b: module-level `let`/`var` bindings, one slot per binding shared
    /// by every function in the file (emitted as `Arc<Mutex<T>>`).
    pub globals: Vec<GlobalBinding>,
    /// N7a: folded module `const` values, keyed (module, js name) — the final
    /// literal the emitter may inline.
    pub folded: BTreeMap<(String, String), Val>,
}

/// One module-level mutable binding (`let`/`var` at the top level).
#[derive(Clone, Debug)]
pub struct GlobalBinding {
    pub module: String,
    pub js_name: String,
    pub file: String,
    pub slot: usize,
}

/// One S1 corpus-shape ↔ projection-struct pairing witness.
#[derive(Clone, Debug)]
pub struct AlignCandidate {
    /// fn unique name the shape was discovered in (struct_name's owner).
    pub owner: String,
    /// Corpus-side shape name (canonicalized in `infer`).
    pub infer_name: String,
    /// Schema-side projection struct that resolves to the same value.
    pub proj_name: String,
    /// The known-path whose exact resolution produced the witness.
    pub path: String,
}

/// A resolved argument type candidate for a parameter slot.
#[derive(Clone, Debug)]
pub enum ArgTy {
    Known(Ty),
    /// Projection approximation (D7 structure boundary): may type the
    /// parameter, never accuses the corpus.
    Approx(Ty),
    Slot(usize),
}

#[derive(Clone, Debug)]
pub struct FnSlotInfo {
    pub is_entry: bool,
    pub is_async: bool,
    /// One slot per bound NAME: a destructured parameter contributes one slot
    /// per field it binds (`route(code, {preview})` → `code`, `preview`).
    pub params: Vec<usize>,
    pub param_names: Vec<String>,
    /// Positional index of each slot in `params` (same length). Call sites
    /// pass ONE value per position, so propagation only feeds a position that
    /// binds a single name.
    pub param_pos: Vec<usize>,
    pub ret: usize,
}

/// What an expression evaluates to: a literal type, a slot whose type is only
/// known after solving, or the RETURN slot of a corpus function this call
/// resolves to.
///
/// `CallRet` is distinguished from `Slot` on purpose: `x = f()` and `return f()`
/// both mention f's return value, but only the first is an equality (same
/// value). `return f()` makes the caller's return a CONSUMER of f's type — if a
/// caller has another branch returning an object, the object must not flow back
/// into f's signature.
#[derive(Clone, Debug)]
pub(super) enum ExprTy {
    Known(Ty),
    /// A projection-layer APPROXIMATION (D7 structure-returning boundary).
    /// Typed like any evidence, but the slot is marked `approx` so it is
    /// never used as evidence of a corpus defect.
    Approx(Ty),
    Slot(usize),
    CallRet(usize),
}

impl ExprTy {
    pub(super) fn known(&self) -> Option<&Ty> {
        match self {
            ExprTy::Known(t) | ExprTy::Approx(t) => Some(t),
            ExprTy::Slot(_) | ExprTy::CallRet(_) => None,
        }
    }
}
