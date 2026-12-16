//! M1 stage B: the type lattice and the constraint solver.
//!
//! Deliberately free of oxc/IO dependencies so the lattice rules can be unit
//! tested in isolation: `infer.rs` feeds slots + equality edges in, this module
//! returns one solved type per slot plus the problem list.
//!
//! Model (PLAN_static_typing §3.5/§8): every equality edge (assignment,
//! argument→parameter, return→R) merges slots into one equivalence class; the
//! solved type of a class is the join of every type evidence attached to any
//! of its members. This is the minimal fixpoint of a monotone lattice, so a
//! worklist is not required — union-find plus one join pass is equivalent and
//! handles recursion (self/mutual) for free.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Types phase 1 reasons about today. `Obj` carries a struct name that stage C
/// fills from the object-literal/field-access registry; until then it only
/// distinguishes "some object" from scalars.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    /// No evidence yet (⊥).
    Unknown,
    I64,
    F64,
    Str,
    Bool,
    /// `return;` / no-expression return.
    Void,
    Null,
    Undefined,
    Array(Box<Ty>),
    Opt(Box<Ty>),
    Obj(String),
    /// Multiple distinct types reaching the same parameter through different
    /// call chains. NORMAL for a shared JS function: per the
    /// requirements-side ruling (2026-11-28), parameters must not be merged
    /// blindly — polymorphic uses are reported, never turned into conflicts.
    Poly(Vec<Ty>),
    /// A union the JSDoc DECLARED (D4 revised, 2026-11-28): the corpus owner
    /// says the value really is one of these arms, so the class takes this
    /// type instead of reporting a conflict. Only declarations produce this;
    /// a union appearing from evidence alone is still a defect.
    Union(Vec<Ty>),
    /// A JSDoc `{…}` literal: "some object". The projection layer owns the
    /// concrete shape, so this arm covers any `Obj`.
    AnyObj,
    /// An M-boundary dictionary (BOUNDARY_STATIC_PLAN.md): the KEYS are
    /// computed at run time, the VALUES share one statically typed shape.
    /// Rendered `Map<String, T>`. No inference rule PRODUCES this yet — the
    /// value-unification producer lands together with its first real
    /// consumer (the dynamic-key corpus repairs, e.g. campOn's array
    /// leaf); the variant exists so the lattice, the artifact and the
    /// config-side reader round-trip the type the moment it does. Adding
    /// it without a producer keeps every existing solve unchanged (the
    /// `allow` below is exactly this scaffolding and dies with the
    /// producer batch).
    #[allow(dead_code)]
    Map(Box<Ty>),
    /// A callback the JSDoc declares as a function type
    /// (`function(numberCard:NumberCard,phoneType:String)`), carrying the
    /// declared parameter types (empty when the signature is bare). Callbacks
    /// are bridge-layer citizens (scripts call back into Rust async fns), so
    /// they are a legitimate phase-1 type, not a gap.
    Callback(Vec<Ty>),
    /// Join failure; the string says which two sides disagreed.
    Conflict(String),
}

impl Ty {
    pub fn is_conflict(&self) -> bool {
        matches!(self, Ty::Conflict(_))
    }

    /// True for the numeric part of the lattice (N-pref only applies here).
    pub fn is_numeric(&self) -> bool {
        matches!(self, Ty::I64 | Ty::F64)
    }

    /// Scalars whose type does not depend on WHICH query produced them
    /// (`new_id` is a String no matter which file calls `newID()`), unlike
    /// structures whose field set follows the caller's own query.
    pub fn is_scalar(&self) -> bool {
        match self {
            Ty::Str | Ty::I64 | Ty::F64 | Ty::Bool => true,
            Ty::Opt(t) => t.is_scalar(),
            _ => false,
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Unknown => f.write_str("⊥"),
            Ty::I64 => f.write_str("i64"),
            Ty::F64 => f.write_str("f64"),
            Ty::Str => f.write_str("String"),
            Ty::Bool => f.write_str("bool"),
            Ty::Void => f.write_str("()"),
            Ty::Null => f.write_str("null"),
            Ty::Undefined => f.write_str("undefined"),
            Ty::Array(t) => write!(f, "Vec<{t}>"),
            Ty::Opt(t) => write!(f, "Option<{t}>"),
            Ty::Obj(n) => write!(f, "Obj({n})"),
            Ty::Poly(ts) => {
                let inner = ts
                    .iter()
                    .map(|t| t.to_string())
                    .collect::<Vec<_>>()
                    .join(" | ");
                write!(f, "多态{{{inner}}}")
            }
            Ty::Union(ts) => {
                let inner = ts
                    .iter()
                    .map(|t| t.to_string())
                    .collect::<Vec<_>>()
                    .join(" | ");
                write!(f, "联合{{{inner}}}")
            }
            Ty::AnyObj => f.write_str("Object"),
            Ty::Map(t) => write!(f, "Map<String, {t}>"),
            Ty::Callback(ts) => {
                let inner = ts
                    .iter()
                    .map(|t| t.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(f, "回调({inner})")
            }
            Ty::Conflict(why) => write!(f, "冲突({why})"),
        }
    }
}

fn conflict(a: &Ty, b: &Ty) -> Ty {
    Ty::Conflict(format!("{a} ⊔ {b}"))
}

/// True when the declared arm `arm` admits `t`.
///
/// A COVERING relation, not equality: a JSDoc `{…}` (AnyObj) admits any
/// projected `Obj` because the projection layer owns the shape; `F64` admits
/// `i64` (numeric preference); an Option arm admits the null/undefined that
/// made it optional; `Array<未知>` admits any array (the element type was not
/// resolvable from the doc, but "it is an array" is still known).
/// A JS two-operand value (`a && b` / `a || b`): the result IS one of the
/// operands, so a pair that join cannot merge is a legal two-state value, not
/// a hard conflict. Solve decides the verdict — a declared union admits it
/// (D4 revised), an un-declared one stays a corpus defect.
pub fn union_of(a: &Ty, b: &Ty) -> Ty {
    if a == b {
        return a.clone();
    }
    let mut arms: Vec<Ty> = Vec::new();
    for t in [a, b] {
        match t {
            Ty::Union(ts) => {
                for x in ts {
                    if !arms.contains(x) {
                        arms.push(x.clone());
                    }
                }
            }
            other => {
                if !arms.contains(other) {
                    arms.push(other.clone());
                }
            }
        }
    }
    Ty::Union(arms)
}

/// R27 (2026-12-01): the ONLY legal variant shape is `T | null` (or
/// `T | undefined`), which this phase reads as `Option<T>`. Any other union —
/// `T | boolean`, `number | string`, … — is a JSDoc defect to repair upstream,
/// never a type the lattice adopts: the business does not allow a value to be
/// two types, and a `boolean` sentinel beside a payload hides the real
/// contract (`Option<T>`) behind an ad-hoc union.
pub fn is_null_variant(arms: &[Ty]) -> bool {
    let is_nullish = |t: &Ty| matches!(t, Ty::Null | Ty::Undefined);
    arms.len() == 2 && arms.iter().any(is_nullish) && arms.iter().any(|t| !is_nullish(t))
}

/// R28 (2026-12-01): the nullable wrap. A class marked nullable becomes
/// `Option<inner>` once its inner type is known; ⊥ stays ⊥ (nullability alone
/// never invents a type) and `Void` stays `Void` — `return null` in a function
/// that otherwise returns nothing keeps the `null ⊔ void = void` reading the
/// lattice had before null stopped being evidence.
pub fn nullable_of(t: &Ty) -> Option<Ty> {
    match t {
        Ty::Unknown | Ty::Opt(_) | Ty::Void => None,
        other => Some(Ty::Opt(Box::new(other.clone()))),
    }
}

pub fn covers(arm: &Ty, t: &Ty) -> bool {
    use Ty::*;
    if arm == t {
        return true;
    }
    // Unknown is "no evidence yet", never a counter-claim: a class with one
    // ⊥ arm and one concrete arm must not look like a conflict.
    match t {
        Unknown => return true,
        Opt(inner) if matches!(**inner, Unknown) => return true,
        _ => {}
    }
    match (arm, t) {
        // `{Object}` in JSDoc is JS's Object: arrays (and thus tuples) are
        // objects too, so an AnyObj arm admits them.
        (AnyObj, Obj(_)) | (AnyObj, Array(_)) => true,
        // Numeric preference (N-pref): i64 is the default; f64 covers it.
        (F64, I64) => true,
        (Array(a), Array(_)) if matches!(**a, Unknown) => true,
        (Array(a), Array(b)) => covers(a, b),
        // A bare `function()` declaration ("some callback") admits any
        // explicit signature; two explicit signatures only match when equal.
        (Callback(a), Callback(b)) => a.is_empty() || a == b,
        (Opt(_), Null) | (Opt(_), Undefined) => true,
        (Opt(a), Opt(b)) => covers(a, b),
        (Opt(a), b) => covers(a, b),
        _ => false,
    }
}

/// Every evidence type in the class lands inside one of the declared arms.
pub fn union_covers(arms: &[Ty], evidence: &[Ty]) -> bool {
    evidence.iter().all(|t| arms.iter().any(|a| covers(a, t)))
}

/// Least upper bound per §3.5. Associative and commutative where it is
/// defined; any undefined pair yields `Conflict` instead of guessing.
pub fn join(a: &Ty, b: &Ty) -> Ty {
    use Ty::*;
    match (a, b) {
        // Polymorphic sets accumulate instead of conflicting.
        (Poly(xs), Poly(ys)) => {
            let mut all = xs.clone();
            for t in ys {
                if !all.contains(t) {
                    all.push(t.clone());
                }
            }
            Poly(all)
        }
        (Poly(xs), y) => {
            let mut all = xs.clone();
            if !all.contains(y) {
                all.push(y.clone());
            }
            Poly(all)
        }
        (y, Poly(xs)) => {
            let mut all = xs.clone();
            if !all.contains(y) {
                all.push(y.clone());
            }
            Poly(all)
        }
        (Conflict(_), _) => a.clone(),
        (_, Conflict(_)) => b.clone(),
        // Declared unions arrive here only defensively: the class-level
        // reconciliation in solve() is what actually applies them.
        (Union(xs), Union(ys)) => {
            let mut all = xs.clone();
            for t in ys {
                if !all.iter().any(|a| covers(a, t)) {
                    all.push(t.clone());
                }
            }
            Union(all)
        }
        (Union(xs), y) | (y, Union(xs)) => {
            if xs.iter().any(|a| covers(a, y)) {
                Union(xs.clone())
            } else {
                conflict(a, b)
            }
        }
        (AnyObj, Obj(x)) => Obj(x.clone()),
        (Obj(_), AnyObj) => a.clone(),
        (AnyObj, AnyObj) => AnyObj,
        // AnyObj is "some object", and an Array IS an object (the same reading
        // `covers(AnyObj, Array)` already uses for JSDoc `{Object}`), so the
        // concrete container wins: `Object.keys(anArray)` must not accuse.
        (AnyObj, Array(x)) => Array(x.clone()),
        (Array(_), AnyObj) => a.clone(),
        // Bare `function()` is to callbacks what `Array<未知>` is to arrays:
        // the explicit signature is the sharper fact, so it wins. Two explicit
        // signatures agree only when equal.
        (Callback(a), Callback(b)) if a.is_empty() => Callback(b.clone()),
        (Callback(a), Callback(b)) if b.is_empty() => Callback(a.clone()),
        (Callback(a), Callback(b)) if a == b => Callback(a.clone()),
        (Callback(a), Callback(b)) if a == b => Callback(a.clone()),
        (Unknown, x) | (x, Unknown) => x.clone(),
        (I64, I64) => I64,
        (F64, F64) => F64,
        (I64, F64) | (F64, I64) => F64,
        (Str, Str) => Str,
        (Bool, Bool) => Bool,
        (Void, Void) => Void,
        (Null, Null) => Null,
        (Undefined, Undefined) => Undefined,
        (Array(x), Array(y)) => Array(Box::new(join(x, y))),
        // Null/undefined must be handled before the Option rules: `Option<T> ⊔
        // null = Option<T>`, never `Option<Option<T>>`.
        (Null, y) | (y, Null) | (Undefined, y) | (y, Undefined) => match y {
            Void => Void,
            Opt(t) => Opt(t.clone()),
            t => Opt(Box::new(t.clone())),
        },
        (Opt(x), Opt(y)) => match join(x, y) {
            Conflict(c) => Conflict(c),
            t => Opt(Box::new(t)),
        },
        // T ⊔ Option<U> = Option<T ⊔ U>; T ⊔ Option<T> = Option<T>.
        (Opt(x), y) | (y, Opt(x)) => match join(x, y) {
            Conflict(c) => Conflict(c),
            t => Opt(Box::new(t)),
        },
        (Obj(x), Obj(y)) if x == y => Obj(x.clone()),
        // Struct field-union join lands in stage C; until then two different
        // shapes are reported rather than silently merged.
        (Obj(x), Obj(y)) => Conflict(format!("Obj({x}) ⊔ Obj({y})")),
        _ => conflict(a, b),
    }
}

/// Byte-offset → 1-based line number. Used to label evidence and call sites
/// so a reported defect can be located in the corpus.
#[derive(Clone, Debug, Default)]
pub struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    pub fn new(src: &str) -> Self {
        let mut starts = vec![0usize];
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        Self { starts }
    }
    pub fn line_of(&self, offset: u32) -> usize {
        self.starts.partition_point(|&s| s <= offset as usize)
    }
}

/// Union-find over slot ids.
#[derive(Debug, Default)]
pub struct DisjointSet {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl DisjointSet {
    pub fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            rank: vec![0; n],
        }
    }
    pub fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }
    pub fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            return;
        }
        match self.rank[ra].cmp(&self.rank[rb]) {
            std::cmp::Ordering::Less => self.parent[ra] = rb,
            std::cmp::Ordering::Greater => self.parent[rb] = ra,
            std::cmp::Ordering::Equal => {
                self.parent[rb] = ra;
                self.rank[ra] += 1;
            }
        }
    }
}

/// What a slot represents, for the report (`fn::param0`, `fn::ret`, …).
/// `Field` slots are struct member paths (`req.body.items`) discovered by the
/// access-chain scan; their name is the full dotted path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotRole {
    Param(usize),
    Ret,
    Local,
    Field,
    /// A module-level `let`/`var` binding: shared by every function in the
    /// file, stored as `Arc<Mutex<T>>` by the emitter, so its type is `T`
    /// with an explicit wrapper marker in the artifacts.
    Global,
}

impl fmt::Display for SlotRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SlotRole::Param(i) => write!(f, "param{i}"),
            SlotRole::Ret => f.write_str("ret"),
            SlotRole::Local => f.write_str("local"),
            SlotRole::Field => f.write_str("field"),
            SlotRole::Global => f.write_str("global"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Slot {
    /// Owning function key (`file:line:name`) — stable across runs.
    pub owner: String,
    pub role: SlotRole,
    /// JS name (parameter name, variable name, or the fn name for `Ret`).
    pub name: String,
    /// Corpus file the slot was declared in (`routes/130.js`), for repair
    /// tickets. Empty when the builder had no file context.
    pub file: String,
    /// 1-based line of the owning function's declaration.
    pub line: u32,
    /// Evidence attached directly to this slot.
    pub evidence: Vec<Ty>,
    /// Per-evidence approximation flag, aligned 1:1 with `evidence`. An empty
    /// vector means "inherit the slot-level `approx`". A projection guess that
    /// rides on an already-guessed root (`const r = await hostCall(); r.f`)
    /// must yield on conflict exactly like its root does — a guess may fill a
    /// gap but may never accuse the corpus.
    pub approx_ev: Vec<bool>,
    /// JSDoc-declared type, when one was written. Kept separately from
    /// evidence: a declaration that disagrees with the inferred type is a
    /// corpus defect to report, not something to silently join away.
    pub declared: Option<Ty>,
    /// Raw JSDoc type text (`{string|number}` etc.) — a union declaration is
    /// itself a defect: the business never allows a value to be two types.
    pub declared_raw: Option<String>,
    /// ④ Nullability signal (`x ?? y`, `x?.f`, `x === null`): once the inner
    /// type is known the class becomes `Option<inner>`. This never invents a
    /// type by itself — an unknown class stays unknown.
    pub nullable: bool,
    /// Non-through-pass use count. Merely passing the value along (`return x`,
    /// `y = x`, argument to a corpus function) is NOT a use; consuming it
    /// somewhere unrelated (extern call, template interpolation) is. R30: this
    /// no longer decides any type — the ticket reads it to tell an inference
    /// gap (consumed, still untyped) from a corpus gap (nothing to infer from).
    pub uses: u32,
    /// The type came from the projection-layer APPROXIMATION of a
    /// structure-returning D7 boundary (call-site file root). Approximations
    /// may type a value, but they are never evidence of a corpus defect.
    pub approx: bool,
    /// Where the value came from (`await:graphql`, `await:load`, `new:X`,
    /// `literal:object`, `ident`, …) — first declaration wins. The JSDoc draft
    /// pipeline uses it to tell schema-backed responses from user code.
    pub source: String,
}

impl Slot {
    pub fn new(owner: impl Into<String>, role: SlotRole, name: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            role,
            name: name.into(),
            file: String::new(),
            line: 0,
            evidence: Vec::new(),
            approx_ev: Vec::new(),
            declared: None,
            declared_raw: None,
            nullable: false,
            uses: 0,
            approx: false,
            source: String::new(),
        }
    }
    pub fn label(&self) -> String {
        format!("{}::{}", self.owner, self.role)
    }

    /// Is evidence `k` an approximation? Falls back to the slot-level flag when
    /// the per-evidence vector is absent (or shorter than `evidence`).
    pub fn ev_is_approx(&self, k: usize) -> bool {
        self.approx_ev.get(k).copied().unwrap_or(self.approx)
    }

    /// Mark the WHOLE slot as approximate. Evidence already recorded becomes
    /// approximate too — the flag is discovered after `add_evidence` in the
    /// projection path, and a later flag must never leave earlier guesses
    /// counted as real evidence.
    pub fn mark_approx(&mut self) {
        self.approx = true;
        self.approx_ev.fill(true);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProblemKind {
    /// ⊥ after solving: needs a JSDoc or a typed use site.
    Undetermined,
    /// Join failure.
    Conflict,
    /// Canvas category: a declared-FREE class whose evidence disagrees with
    /// itself (the R41 mirror of `Conflict`: a declared class's conflict is
    /// attributed to its declaration defect instead, so the two keys are
    /// disjoint and their sum is the total class conflicts).
    ValueConflict,
    /// Solve-level category (slot): the JSDoc claim and the solved type
    /// disagree (`declared` vs `solved`).
    JsdocMismatch,
    /// Declaration-level category: a declared union that is not `T|null`
    /// (R27) — a JSDoc shape defect, not a solved-slot outcome.
    IllegalUnion,
    /// Call-site category (param slot): an authoritative param type that some
    /// call site contradicts.
    ArgMismatch,
    /// Call-site category (param slot): a param with no authoritative type
    /// receiving different types through different call sites.
    PolymorphicParam,
    /// Audit category: the code produced a `bool ⊔ payload` union without a
    /// declaration — the value-or-false idiom, needs upstream confirmation.
    CodeSentinel,
    /// Cross-function category: one member path carrying 2+ types inside one
    /// data source while the target site stays ⊥.
    PathConflict,
}

impl std::fmt::Display for ProblemKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let k = match self {
            ProblemKind::Undetermined => "undetermined",
            ProblemKind::Conflict => "conflict",
            ProblemKind::ValueConflict => "value_conflict",
            ProblemKind::JsdocMismatch => "jsdoc_mismatch",
            ProblemKind::IllegalUnion => "jsdoc_unions",
            ProblemKind::ArgMismatch => "arg_mismatch",
            ProblemKind::PolymorphicParam => "polymorphic_param",
            ProblemKind::CodeSentinel => "code_sentinel",
            ProblemKind::PathConflict => "path_conflict",
        };
        f.write_str(k)
    }
}

#[derive(Clone, Debug)]
pub struct Problem {
    pub kind: ProblemKind,
    pub slot: usize,
    pub label: String,
    pub detail: String,
}

/// Join with struct-shape awareness (PLAN §3.5): same name → same struct;
/// field subset → the richer shape; otherwise the FIELD UNION, registered
/// under a stable derived name (`S_u_<fields>`). Container types recurse.
pub fn join_shapes(a: &Ty, b: &Ty, shapes: &mut BTreeMap<String, BTreeSet<String>>) -> Ty {
    use Ty::*;
    match (a, b) {
        // Polymorphic sets are handled by the base lattice (accumulate).
        (Poly(_), _) | (_, Poly(_)) => join(a, b),
        (Conflict(_), _) | (_, Conflict(_)) => join(a, b),
        (Unknown, x) | (x, Unknown) => x.clone(),
        (Null, Null) | (Undefined, Undefined) => a.clone(),
        (Null, Opt(t)) | (Opt(t), Null) | (Undefined, Opt(t)) | (Opt(t), Undefined) => {
            Opt(t.clone())
        }
        // Sentinel pattern (D3): a boolean beside a payload is the
        // value-or-absent marker — `x || false` / `return cond ? payload :
        // false` is `Option<payload>` for EVERY payload kind, never a
        // conflict. R19 extended this from objects/arrays to the scalar
        // payloads (`redisGet`'s `… ).get || false` is `Option<String>`;
        // `res.ttl > -2 && res.ttl` is `Option<i64>`), which is what keeps a
        // boolean-fallback reader like `verifyCode` from conflicting with its
        // string producer.
        (Bool, other @ (Obj(_) | Array(_) | AnyObj | Str | I64 | F64))
        | (other @ (Obj(_) | Array(_) | AnyObj | Str | I64 | F64), Bool) => {
            Opt(Box::new(other.clone()))
        }
        (Obj(x), Obj(y)) if x == y => a.clone(),
        (Obj(x), Obj(y)) => {
            let (fx, fy) = (shapes.get(x).cloned(), shapes.get(y).cloned());
            match (fx, fy) {
                (Some(sx), Some(sy)) if sx.is_subset(&sy) => Obj(y.clone()),
                (Some(sx), Some(sy)) if sy.is_subset(&sx) => Obj(x.clone()),
                (Some(sx), Some(sy)) => {
                    let mut union = sx;
                    union.extend(sy);
                    let name = union_name(&union);
                    shapes.entry(name.clone()).or_insert(union);
                    Obj(name)
                }
                // Unknown shape: keep the conflict honest.
                _ => Ty::Conflict(format!("{a} ⊔ {b}")),
            }
        }
        (Array(x), Array(y)) => Array(Box::new(join_shapes(x, y, shapes))),
        (Opt(x), Opt(y)) => match join_shapes(x, y, shapes) {
            Conflict(c) => Conflict(c),
            // inner join already produced an Option — never double-wrap
            t @ Opt(_) => t,
            t => Opt(Box::new(t)),
        },
        (Opt(x), y) | (y, Opt(x)) => match join_shapes(x, y, shapes) {
            Conflict(c) => Conflict(c),
            t @ Opt(_) => t,
            t => Opt(Box::new(t)),
        },
        _ => join(a, b),
    }
}

/// Stable derived name for a field-union struct.
fn union_name(fields: &BTreeSet<String>) -> String {
    let joined = fields.iter().cloned().collect::<Vec<_>>().join("_");
    let body = if joined.chars().count() > 48 {
        format!(
            "{}f{}",
            joined.chars().take(24).collect::<String>(),
            fields.len()
        )
    } else {
        joined
    };
    format!("S_u_{body}")
}

/// Solve `slots` under equality edges `eqs`.
///
/// Returns the per-slot type, one problem entry per conflicting or still-
/// undetermined class (only the representative is reported, to keep the list
/// actionable), and the class root of every slot (diagnostics: an unexpectedly
/// large class means a constraint edge is wrong).
pub fn solve(
    slots: &[Slot],
    eqs: &[(usize, usize)],
    shapes: &mut BTreeMap<String, BTreeSet<String>>,
) -> (Vec<Ty>, Vec<Problem>, Vec<usize>) {
    let n = slots.len();
    let mut uf = DisjointSet::new(n);
    for &(a, b) in eqs {
        uf.union(a, b);
    }

    // Join all evidence per class. Real evidence joins first; approximation
    // evidence (projection-layer guesses for structure-returning boundaries)
    // joins second and is DROPPED whenever it would conflict — an
    // approximation may fill a gap, never outvote or break real evidence
    // (measured: `routeList = currentRoute` merged a projected `Obj` with a
    // real array and was reported as a corpus defect).
    //
    // R22-1 note (Q2 gap 2, closed 2026-12-06 by measurement): the class
    // union is built ONLY from value-movement syntax (assignment / return /
    // push edges and call-result flows) — the same transfers a data-source
    // group is made of. Same-named paths in different functions never join
    // here without a transfer. Measured on the 963 corpus: 520 classes span
    // >1 (owner, root) key but exactly 0 cross-owner classes hold 2+ real
    // struct evidences; the 5 multi-shape classes are all single-owner
    // push/alias classes (`datas.push(data1)`), i.e. genuine transfers. No
    // source-group restriction is needed at this layer.
    let mut class_ty: Vec<Ty> = vec![Ty::Unknown; n];
    let mut member: Vec<usize> = vec![usize::MAX; n];
    for (i, _slot) in slots.iter().enumerate() {
        let root = uf.find(i);
        member[root] = i;
    }
    for (i, slot) in slots.iter().enumerate() {
        let root = uf.find(i);
        for (k, ev) in slot.evidence.iter().enumerate() {
            if slot.ev_is_approx(k) {
                continue;
            }
            class_ty[root] = join_shapes(&class_ty[root], ev, shapes);
        }
    }
    for (i, slot) in slots.iter().enumerate() {
        let root = uf.find(i);
        for (k, ev) in slot.evidence.iter().enumerate() {
            if !slot.ev_is_approx(k) {
                continue;
            }
            let joined = join_shapes(&class_ty[root], ev, shapes);
            if !joined.is_conflict() {
                class_ty[root] = joined;
            }
        }
    }

    // D4 revised (2026-11-28): what the JSDoc DECLARES is the corpus contract.
    // When every evidence type in a class is admitted by the declaration, the
    // class takes the declared type instead of reporting a conflict. Evidence
    // the declaration does not admit keeps the conflict — the claim and the
    // code disagree, which is a defect. `declared` is the sole source here, so
    // a union that only evidence would produce is still reported.
    let mut declared_ty: Vec<Option<Ty>> = vec![None; n];
    let mut ev_by_class: Vec<Vec<Ty>> = vec![Vec::new(); n];
    for (i, slot) in slots.iter().enumerate() {
        let root = uf.find(i);
        if declared_ty[root].is_none() {
            if let Some(d) = &slot.declared {
                if !matches!(d, Ty::Unknown) {
                    declared_ty[root] = Some(d.clone());
                }
            }
        }
        ev_by_class[root].extend(slot.evidence.iter().cloned());
    }
    for (root, decl) in declared_ty.iter().enumerate() {
        if let Some(decl) = decl {
            let all_admitted = match decl {
                // R27: only `T|null` is a legal variant; any other union is a
                // JSDoc defect and must NOT type the class (it would launder a
                // real divergence into a supported type).
                Ty::Union(arms) => is_null_variant(arms) && union_covers(arms, &ev_by_class[root]),
                other => ev_by_class[root].iter().all(|t| covers(other, t)),
            };
            if all_admitted {
                // R27: `T|null` is READ as `Option<T>` — the variant IS the
                // absence marker, so the class takes the optional form rather
                // than carrying a Union the emitter would have to reinterpret.
                class_ty[root] = match decl {
                    Ty::Union(arms) if is_null_variant(arms) => {
                        let inner = arms
                            .iter()
                            .find(|t| !matches!(t, Ty::Null | Ty::Undefined))
                            .cloned()
                            .unwrap_or(Ty::Unknown);
                        Ty::Opt(Box::new(inner))
                    }
                    other => other.clone(),
                };
            }
        }
    }

    let solved: Vec<Ty> = (0..n).map(|i| class_ty[uf.find(i)].clone()).collect();
    let roots: Vec<usize> = (0..n).map(|i| uf.find(i)).collect();

    let mut seen: BTreeSet<usize> = BTreeSet::new();
    let mut problems = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        let root = uf.find(i);
        if member[root] != i || !seen.insert(root) {
            continue;
        }
        match &class_ty[root] {
            Ty::Conflict(why) => problems.push(Problem {
                kind: ProblemKind::Conflict,
                slot: i,
                label: slot.label(),
                detail: why.clone(),
            }),
            Ty::Unknown => problems.push(Problem {
                kind: ProblemKind::Undetermined,
                slot: i,
                label: slot.label(),
                detail: "no evidence reached this slot".into(),
            }),
            // A union the CODE produced is a divergence unless a LEGAL
            // declaration (R27: `T|null` only) admits it. An illegal union
            // declaration does not launder the divergence — the repair is
            // upstream, in the JSDoc.
            Ty::Union(arms) => {
                let legal = matches!(&declared_ty[root], Some(Ty::Union(a)) if is_null_variant(a));
                if !legal {
                    let why = if declared_ty[root].is_some() {
                        "声明为联合，但只允许 T|null"
                    } else {
                        "无声明承接"
                    };
                    problems.push(Problem {
                        kind: ProblemKind::Conflict,
                        slot: i,
                        label: slot.label(),
                        detail: format!(
                            "代码证据产生联合 {{{}}}，{why}",
                            arms.iter()
                                .map(|t| t.to_string())
                                .collect::<Vec<_>>()
                                .join(" | ")
                        ),
                    });
                }
            }
            _ => {}
        }
    }
    (solved, problems, roots)
}

/// Solve with directed call-result flows on top of the equality graph.
///
/// `flows` are `(consumer, source)` pairs (`const x = f()` / `return f()`).
/// The source type is injected into the consumer, never the other way: a
/// consumer that additionally holds an object must not retype the callee's
/// signature. Iterated to a fixpoint so chained calls converge
/// (`A return B()`, `B return C()`).
///
/// R9: an injected type CARRIES THE SOURCE CLASS's Evidence QUALITY. When the
/// source class's type was derived entirely from approximation evidence (a D7
/// projection guess), the injection into the consumer is marked approximate
/// too — a guess may fill a bottom slot, never become real evidence on the
/// consumer's class and accuse the corpus there. This exact leak, exposed by
/// making `JSON.parse` static, turned `routes/167`'s `payDetailResp.status`
/// into a false `Obj ⊔ i64` conflict (the projection guess arrived as real
/// evidence and outvoted `payDetailResp?.status === 1`).
pub fn solve_with_flows(
    slots: &mut [Slot],
    eqs: &[(usize, usize)],
    flows: &[(usize, usize)],
    shapes: &mut BTreeMap<String, BTreeSet<String>>,
) -> (Vec<Ty>, Vec<Problem>, Vec<usize>, usize) {
    let mut out = solve(slots, eqs, shapes);
    let mut rounds = 0;
    while rounds < 8 {
        rounds += 1;
        // Per-class evidence quality: a class "approx-only" when it holds at
        // least one evidence entry and ALL of them are approximations.
        let has_evidence = {
            let mut has_ev = vec![false; slots.len()];
            let mut has_real = vec![false; slots.len()];
            for (i, s) in slots.iter().enumerate() {
                let r = out.2[i];
                if !s.evidence.is_empty() {
                    has_ev[r] = true;
                }
                for k in 0..s.evidence.len() {
                    if !s.ev_is_approx(k) {
                        has_real[r] = true;
                    }
                }
            }
            (has_ev, has_real)
        };
        let mut injected = 0usize;
        for &(to, from) in flows {
            let src = out.0.get(from).cloned().unwrap_or(Ty::Unknown);
            if matches!(src, Ty::Unknown | Ty::Conflict(_) | Ty::Poly(_)) {
                continue;
            }
            if slots[to].evidence.iter().any(|e| e == &src) {
                continue;
            }
            let approx_only = has_evidence.0[out.2[from]] && !has_evidence.1[out.2[from]];
            push_evidence(&mut slots[to], src, approx_only);
            injected += 1;
        }
        if injected == 0 {
            break;
        }
        out = solve(slots, eqs, shapes);
    }
    (out.0, out.1, out.2, rounds)
}

/// Append one evidence entry, keeping `approx_ev` 1:1-aligned with `evidence`.
/// An empty `approx_ev` means "inherit the slot-level flag", so it is padded
/// first when the slot already carries unflagged entries.
fn push_evidence(slot: &mut Slot, ty: Ty, approx: bool) {
    if slot.approx_ev.len() < slot.evidence.len() {
        let inherit = vec![slot.approx; slot.evidence.len() - slot.approx_ev.len()];
        slot.approx_ev.extend(inherit);
    }
    slot.evidence.push(ty);
    slot.approx_ev.push(approx);
}

/// N-pref N1: integer-valued literals become `I64` when they stay inside the
/// exactly-representable integer range, otherwise `F64`.
pub fn number_literal_to_ty(v: f64) -> Ty {
    const MAX_EXACT: f64 = 9_007_199_254_740_991.0; // 2^53 - 1
    if v.is_finite() && v.fract() == 0.0 && v.abs() <= MAX_EXACT {
        Ty::I64
    } else {
        Ty::F64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(owner: &str, role: SlotRole, evidence: Vec<Ty>) -> Slot {
        let mut slot = Slot::new(owner, role, "x");
        slot.evidence = evidence;
        slot
    }

    /// P3-1c: the M-boundary dictionary rounds through the artifact as
    /// `Map<String, T>` — dynamic keys, statically typed values. No
    /// producer exists yet (the lattice stays unchanged); rendering and
    /// wrapping (Opt) must stay faithful for the first consumer.
    #[test]
    fn map_boundary_renders_typed_values() {
        assert_eq!(
            Ty::Map(Box::new(Ty::Str)).to_string(),
            "Map<String, String>"
        );
        assert_eq!(
            Ty::Map(Box::new(Ty::Obj("S_x_resp".into()))).to_string(),
            "Map<String, Obj(S_x_resp)>"
        );
        assert_eq!(
            Ty::Opt(Box::new(Ty::Map(Box::new(Ty::I64)))).to_string(),
            "Option<Map<String, i64>>"
        );
    }

    /// R9 (2026-12-02): a call result flowing out of an approx-only class
    /// stays approximate on the consumer. The guess may fill a bottom slot;
    /// whenever the consumer holds real contradicting evidence (`=== 1` gives
    /// i64) it must win, not conflict. This is the `payDetailResp.status`
    /// leak `JSON.parse → Obj` exposed.
    #[test]
    fn flow_from_approx_only_source_stays_approx_on_consumer() {
        let mut callee_ret = s("pay", SlotRole::Ret, vec![Ty::Obj("FacetGuess".into())]);
        callee_ret.approx_ev = vec![true];
        let consumer = s("route", SlotRole::Local, vec![]);
        let mut slots = vec![callee_ret, consumer];
        // consumer ← callee's ret, and the consumer's class ALSO holds a real
        // `=== 1` i64 via the joined field slot.
        let field = s("route", SlotRole::Field, vec![Ty::I64]);
        slots.push(field);
        let eqs = vec![(1, 2)]; // local ≡ its field slot (same class)
        let flows = vec![(1, 0)];
        let (solved, problems, _, _) =
            solve_with_flows(&mut slots, &eqs, &flows, &mut BTreeMap::new());
        assert_eq!(solved[1], Ty::I64, "real i64 must win over the guess");
        assert!(
            problems.iter().all(|p| p.slot != 1),
            "no conflict on the consumer: {problems:?}"
        );
    }

    /// R19: `bool ⊔ {Object}` is the value-or-absent sentinel, same as
    /// `bool ⊔ Obj(..)` / `bool ⊔ Array(..)` — `isEmptyObject(resp) ? false
    /// : resp` is `Option<Object>`.
    #[test]
    fn bool_join_any_obj_is_option_object() {
        let j = join_shapes(&Ty::Bool, &Ty::AnyObj, &mut BTreeMap::new());
        assert_eq!(j, Ty::Opt(Box::new(Ty::AnyObj)));
    }

    /// R27 (2026-12-01) replaced D4-revised: only `T|null` is a legal variant,
    /// so `boolean | {…}` no longer types the slot. The evidence still joins to
    /// the sentinel reading (`Option<T>`) and the illegal declaration is a
    /// repair item in the ticket (`§1.5`), not a lattice decision.
    #[test]
    fn illegal_union_declaration_does_not_type_the_slot() {
        let mut slot = s("f", SlotRole::Ret, vec![Ty::Bool, Ty::Obj("X".into())]);
        slot.declared = Some(Ty::Union(vec![Ty::Bool, Ty::AnyObj]));
        let (solved, problems, _) = solve(&[slot], &[], &mut BTreeMap::new());
        assert_eq!(
            solved[0],
            Ty::Opt(Box::new(Ty::Obj("X".into()))),
            "{:?}",
            solved[0]
        );
        assert!(problems.is_empty(), "{problems:?}");
    }

    /// R27: a `T|null` declaration is LEGAL and reads as `Option<T>` — the
    /// union is never carried into the emitter as a two-armed type.
    #[test]
    fn null_variant_declaration_reads_as_option() {
        let mut slot = s("f", SlotRole::Ret, vec![Ty::Str, Ty::Null]);
        slot.declared = Some(Ty::Union(vec![Ty::Str, Ty::Null]));
        let (solved, problems, _) = solve(&[slot], &[], &mut BTreeMap::new());
        assert_eq!(solved[0], Ty::Opt(Box::new(Ty::Str)), "{:?}", solved[0]);
        assert!(problems.is_empty(), "{problems:?}");
    }

    /// Evidence the declaration does NOT admit is still a defect: the claim
    /// and the code disagree.
    #[test]
    fn evidence_outside_the_declared_union_still_conflicts() {
        let mut slot = s("f", SlotRole::Ret, vec![Ty::Str, Ty::I64]);
        slot.declared = Some(Ty::Union(vec![Ty::Bool, Ty::AnyObj]));
        let (solved, problems, _) = solve(&[slot], &[], &mut BTreeMap::new());
        assert!(solved[0].is_conflict(), "{:?}", solved[0]);
        assert_eq!(problems.len(), 1);
    }

    /// A single-arm declaration works the same way (`{Object}` admits an
    /// array, since arrays are objects in JS).
    #[test]
    fn declared_object_admits_arrays() {
        let mut slot = s(
            "f",
            SlotRole::Ret,
            vec![Ty::Array(Box::new(Ty::Unknown)), Ty::AnyObj],
        );
        slot.declared = Some(Ty::AnyObj);
        let (solved, problems, _) = solve(&[slot], &[], &mut BTreeMap::new());
        assert_eq!(solved[0], Ty::AnyObj);
        assert!(problems.is_empty());
    }

    /// ⊥ is "no evidence yet", not a counter-claim.
    #[test]
    fn unknown_evidence_never_blocks_a_declaration() {
        let mut slot = s("f", SlotRole::Ret, vec![Ty::Unknown]);
        slot.declared = Some(Ty::Str);
        let (solved, _, _) = solve(&[slot], &[], &mut BTreeMap::new());
        assert_eq!(solved[0], Ty::Str);
    }

    /// A union that only the CODE produced (no declaration) is a divergence:
    /// the business allows no variants (D4). A declared union is untouched
    /// (see `declared_union_absorbs_covered_evidence`).
    #[test]
    fn undeclared_union_is_a_conflict() {
        let slot = s("f", SlotRole::Ret, vec![Ty::Union(vec![Ty::Bool, Ty::Str])]);
        let (_, problems, _) = solve(&[slot], &[], &mut BTreeMap::new());
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(matches!(problems[0].kind, ProblemKind::Conflict));
    }

    #[test]
    fn union_of_keeps_two_states() {
        assert_eq!(union_of(&Ty::Bool, &Ty::Bool), Ty::Bool);
        assert_eq!(
            union_of(&Ty::Bool, &Ty::Str),
            Ty::Union(vec![Ty::Bool, Ty::Str])
        );
        // Nested unions flatten and de-duplicate.
        let u = union_of(&Ty::Union(vec![Ty::Bool, Ty::Str]), &Ty::I64);
        assert!(matches!(&u, Ty::Union(arms) if arms.len() == 3), "{u:?}");
        let u = union_of(&Ty::Union(vec![Ty::Bool, Ty::Str]), &Ty::Bool);
        assert!(matches!(&u, Ty::Union(arms) if arms.len() == 2), "{u:?}");
    }

    #[test]
    fn join_lattice_basics() {
        assert_eq!(join(&Ty::Unknown, &Ty::I64), Ty::I64);
        assert_eq!(join(&Ty::I64, &Ty::F64), Ty::F64);
        assert_eq!(join(&Ty::Null, &Ty::Str), Ty::Opt(Box::new(Ty::Str)));
        assert_eq!(
            join(&Ty::Opt(Box::new(Ty::I64)), &Ty::Null),
            Ty::Opt(Box::new(Ty::I64))
        );
        assert_eq!(
            join(&Ty::Array(Box::new(Ty::I64)), &Ty::Array(Box::new(Ty::F64))),
            Ty::Array(Box::new(Ty::F64))
        );
        assert!(join(&Ty::Str, &Ty::Bool).is_conflict());
        assert!(join(&Ty::Obj("A".into()), &Ty::Obj("B".into())).is_conflict());
    }

    #[test]
    fn numeric_narrow_rule() {
        assert_eq!(number_literal_to_ty(1.0), Ty::I64);
        assert_eq!(number_literal_to_ty(1000.0), Ty::I64);
        assert_eq!(number_literal_to_ty(1.5), Ty::F64);
        assert_eq!(number_literal_to_ty(1e3), Ty::I64);
        assert_eq!(number_literal_to_ty(f64::INFINITY), Ty::F64);
        assert_eq!(number_literal_to_ty(9_007_199_254_740_992.0), Ty::F64);
    }

    /// R28: null showed up as a TYPE because a slot whose only evidence was
    /// `x === null` joined Null with itself. Such a slot now stays ⊥ (the
    /// nullability flag is all it gets), and the wrap must not turn ⊥ or Void
    /// into an Option either — `return null` in an otherwise void function
    /// keeps the old `null ⊔ void = void` reading.
    #[test]
    fn nullable_wrap_leaves_bottom_and_void_alone() {
        assert_eq!(nullable_of(&Ty::Unknown), None);
        assert_eq!(nullable_of(&Ty::Void), None);
        assert_eq!(
            nullable_of(&Ty::Opt(Box::new(Ty::Str))),
            None,
            "already optional"
        );
        assert_eq!(nullable_of(&Ty::Str), Some(Ty::Opt(Box::new(Ty::Str))));
        assert_eq!(
            nullable_of(&Ty::Obj("S_x".into())),
            Some(Ty::Opt(Box::new(Ty::Obj("S_x".into()))))
        );
    }

    #[test]
    fn struct_join_subset_and_union() {
        let mut shapes = BTreeMap::new();
        shapes.insert("S_lit_empty".to_string(), BTreeSet::new());
        shapes.insert(
            "S_x".to_string(),
            BTreeSet::from(["a".to_string(), "b".to_string()]),
        );
        shapes.insert("S_y".to_string(), BTreeSet::from(["c".to_string()]));
        // subset: {} ⊔ S_x = S_x
        let joined = join_shapes(
            &Ty::Obj("S_lit_empty".into()),
            &Ty::Obj("S_x".into()),
            &mut shapes,
        );
        assert_eq!(joined, Ty::Obj("S_x".into()));
        // union: S_x ⊔ S_y registers and returns the union struct
        let union = join_shapes(&Ty::Obj("S_x".into()), &Ty::Obj("S_y".into()), &mut shapes);
        let name = match &union {
            Ty::Obj(n) => n.clone(),
            other => panic!("expected obj, got {other:?}"),
        };
        assert_eq!(
            shapes.get(&name).cloned().unwrap(),
            BTreeSet::from(["a".to_string(), "b".to_string(), "c".to_string()])
        );
        // unknown shapes still conflict honestly
        let conflict = join_shapes(
            &Ty::Obj("S_missing1".into()),
            &Ty::Obj("S_missing2".into()),
            &mut shapes,
        );
        assert!(conflict.is_conflict());
        // sentinel: bool ⊔ struct = Option<struct>
        let sentinel = join_shapes(&Ty::Bool, &Ty::Obj("S_x".into()), &mut shapes);
        assert_eq!(sentinel, Ty::Opt(Box::new(Ty::Obj("S_x".into()))));
    }

    #[test]
    fn equality_merges_and_joins() {
        // param0 (i64) = local (f64) → both f64
        let slots = vec![
            s("f", SlotRole::Param(0), vec![Ty::I64]),
            s("f", SlotRole::Local, vec![Ty::F64]),
            s("f", SlotRole::Ret, vec![]),
        ];
        let (ty, problems, _) = solve(&slots, &[(0, 1)], &mut BTreeMap::new());
        assert_eq!(ty[0], Ty::F64);
        assert_eq!(ty[1], Ty::F64);
        assert_eq!(ty[2], Ty::Unknown);
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].kind, ProblemKind::Undetermined);
    }

    #[test]
    fn conflict_is_reported_once_per_class() {
        // Str ⊔ I64 is a true mismatch (the D3 sentinel only adopts a BOOL
        // beside a payload; Str/Bool now joins to Option<String>).
        let slots = vec![
            s("f", SlotRole::Param(0), vec![Ty::Str]),
            s("f", SlotRole::Local, vec![Ty::I64]),
        ];
        let (_, problems, _) = solve(&slots, &[(0, 1)], &mut BTreeMap::new());
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].kind, ProblemKind::Conflict);
    }

    #[test]
    fn recursion_terminates() {
        // f(x) { return f(x) } — ret and param merge, no evidence → unknown.
        let slots = vec![
            s("f", SlotRole::Param(0), vec![]),
            s("f", SlotRole::Ret, vec![]),
        ];
        let (ty, _, _) = solve(&slots, &[(0, 1)], &mut BTreeMap::new());
        assert_eq!(ty[0], Ty::Unknown);
        assert_eq!(ty[1], Ty::Unknown);
    }

    #[test]
    fn flows_are_one_way() {
        // consumer(ret)=Obj, callee(ret)=bool, flow consumer <- callee.
        // The consumer legitimately holds both (sentinel → Option<Obj>), but
        // the CALLEE must stay bool — otherwise the consumer's object would
        // retype the callee's signature.
        let mut slots = vec![
            s("caller", SlotRole::Ret, vec![Ty::Obj("S_x".into())]),
            s("callee", SlotRole::Ret, vec![Ty::Bool]),
        ];
        let shapes = &mut BTreeMap::new();
        shapes.insert("S_x".to_string(), BTreeSet::from(["a".to_string()]));
        let (ty, _, _, rounds) = solve_with_flows(&mut slots, &[], &[(0, 1)], shapes);
        assert_eq!(ty[1], Ty::Bool, "callee must not absorb the consumer");
        assert_eq!(ty[0], Ty::Opt(Box::new(Ty::Obj("S_x".into()))));
        assert!(rounds >= 1);
    }

    #[test]
    fn flows_chain_to_a_fixpoint() {
        // 0 <- 1 <- 2 with only slot 2 holding evidence.
        let mut slots = vec![
            s("a", SlotRole::Ret, vec![]),
            s("b", SlotRole::Ret, vec![]),
            s("c", SlotRole::Ret, vec![Ty::Str]),
        ];
        let (ty, _, _, _) =
            solve_with_flows(&mut slots, &[], &[(0, 1), (1, 2)], &mut BTreeMap::new());
        assert_eq!(ty[0], Ty::Str);
        assert_eq!(ty[1], Ty::Str);
        assert_eq!(ty[2], Ty::Str);
    }

    fn s_approx(owner: &str, role: SlotRole, evidence: Vec<Ty>) -> Slot {
        let mut slot = s(owner, role, evidence);
        slot.approx = true;
        slot
    }

    #[test]
    fn approximations_yield_to_real_evidence() {
        // A projected `Obj` (approx) meets a real `Array` in one class: the
        // approximation is dropped instead of producing a phantom defect.
        let mut shapes = BTreeMap::new();
        shapes.insert("S_proj".to_string(), BTreeSet::from(["a".to_string()]));
        let real = s("f", SlotRole::Local, vec![Ty::Array(Box::new(Ty::Str))]);
        let approx = s_approx("f", SlotRole::Ret, vec![Ty::Obj("S_proj".into())]);
        let slots = vec![real, approx];
        let (ty, problems, _) = solve(&slots, &[(0, 1)], &mut shapes);
        assert_eq!(ty[0], Ty::Array(Box::new(Ty::Str)));
        assert!(problems.is_empty(), "approx must not fabricate a conflict");
        // With NO real evidence the approximation still types the class.
        let slots = vec![s_approx("g", SlotRole::Ret, vec![Ty::Str])];
        let (ty, _, _) = solve(&slots, &[], &mut BTreeMap::new());
        assert_eq!(ty[0], Ty::Str);
    }

    #[test]
    fn a_guess_riding_a_guessed_root_yields_on_its_own() {
        // One slot carrying a REAL evidence and a projection guess off a root
        // that itself came from a D7 boundary (`const r = await host(); r.f`).
        // The guess may fill a gap but must never accuse: no conflict, and the
        // real evidence keeps the type.
        let mut slot = s("f", SlotRole::Field, vec![]);
        slot.evidence = vec![Ty::I64, Ty::Opt(Box::new(Ty::Obj("Facet".into())))];
        slot.approx_ev = vec![false, true];
        let (ty, problems, _) = solve(&[slot], &[], &mut BTreeMap::new());
        assert_eq!(ty[0], Ty::I64, "real evidence survives the guess");
        assert!(problems.is_empty(), "a guess never becomes a corpus defect");
    }

    #[test]
    fn any_object_meets_an_array_without_a_conflict() {
        // `Object.keys(x)` proves x is an object; an array IS an object, so the
        // concrete container wins instead of accusing the corpus.
        let arr = Ty::Array(Box::new(Ty::Str));
        assert_eq!(join(&Ty::AnyObj, &arr), arr);
        assert_eq!(join(&arr, &Ty::AnyObj), arr);
        // A concrete projected shape still wins over the generic object.
        assert_eq!(
            join(&Ty::AnyObj, &Ty::Obj("S_x".into())),
            Ty::Obj("S_x".into())
        );
    }

    #[test]
    fn mark_approx_rewrites_earlier_evidence() {
        // The projection path records evidence BEFORE it knows the slot is an
        // approximation; the later flag must retroactively cover it.
        let mut slot = s("f", SlotRole::Field, vec![Ty::Obj("Facet".into())]);
        assert!(!slot.ev_is_approx(0));
        slot.mark_approx();
        assert!(slot.ev_is_approx(0));
    }
}
