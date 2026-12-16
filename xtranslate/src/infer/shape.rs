//! Stage C (first cut): struct shapes from access chains.
//!
//! Decision (2026-11-28, from the requirements side): any value that is ever
//! the root of a property access is presumed `struct {}`, and the member names
//! come from the access chain itself (`x.a.b` ⇒ x has field a, x.a has field
//! b). Object literals feeding a declaration/assignment/return contribute
//! their keys to the same shape. Array indexing (`x.f[i]`) marks the path as a
//! Vec and continues the chain from the element (`x.f[].g`).
//!
//! The probe runs per top-level function BEFORE slot building, so the Builder
//! can attach structural evidence (`Obj(S_<fn>_<path>)` / `Vec<⊥>`) and the
//! literal scalar types up front.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use oxc::ast::ast::*;
use oxc::ast_visit::Visit;

use super::typing::{Ty, number_literal_to_ty};

/// One segment of a member chain.
#[derive(Clone, Debug)]
pub enum Seg {
    Field(String),
    /// Numeric literal index (`x[0]`) — proves the base is an array.
    IndexNum,
    /// Dynamic index (`x[variable]`, `x[computed]`). May be an array index
    /// OR a string key lookup (`orderData[remark]` with `remark` iterating
    /// `["master","slave1",…]`): it proves nothing about the container, which
    /// stays for the dynamic-key classification (D1).
    IndexDyn,
}

/// Expand `x.a["b"].c` to `(x, [a, b, c])`. Returns `None` when the chain
/// bottoms out in something other than an identifier (call results, literals).
pub fn member_chain(e: &Expression<'_>) -> Option<(String, Vec<Seg>)> {
    match e {
        Expression::StaticMemberExpression(m) => static_member_parts(m),
        Expression::ComputedMemberExpression(m) => computed_member_parts(m),
        // R14: an optional link is TRANSPARENT to the shape. `a?.b.c` is the
        // chain (a, [b, c]) plus a nullability mark on `a.b` — the chain
        // itself must keep flowing, or every `.c` after a `?.` would vanish
        // from the struct shape. The nullability is recorded separately by
        // the visitor (`nullable_paths`), so nothing is lost here.
        Expression::ChainExpression(c) => chain_element_parts(&c.expression),
        Expression::Identifier(id) => Some((id.name.to_string(), Vec::new())),
        _ => None,
    }
}

/// `x.f` — object chain plus one field segment.
fn static_member_parts(m: &StaticMemberExpression<'_>) -> Option<(String, Vec<Seg>)> {
    let (root, mut segs) = member_chain(&m.object)?;
    segs.push(Seg::Field(m.property.name.to_string()));
    Some((root, segs))
}

/// `x[k]` — object chain plus a keyed segment classified by the key form.
fn computed_member_parts(m: &ComputedMemberExpression<'_>) -> Option<(String, Vec<Seg>)> {
    let (root, mut segs) = member_chain(&m.object)?;
    segs.push(match &m.expression {
        Expression::StringLiteral(l) => Seg::Field(l.value.to_string()),
        Expression::NumericLiteral(_) => Seg::IndexNum,
        _ => Seg::IndexDyn,
    });
    Some((root, segs))
}

/// A link inside a `?.` chain. `oxc` models `ChainExpression.expression` as a
/// [`ChainElement`], whose variants are calls, non-null assertions and the
/// `MemberExpression` family — never a plain `Expression`. Only the member
/// forms can extend a shape chain; the rest (call results, `a?.b!`) prove
/// nothing about the object's fields.
fn chain_element_parts(c: &ChainElement<'_>) -> Option<(String, Vec<Seg>)> {
    match c {
        ChainElement::StaticMemberExpression(m) => static_member_parts(m),
        ChainElement::ComputedMemberExpression(m) => computed_member_parts(m),
        _ => None,
    }
}

/// Core chain expansion shared by assignment targets.
fn chain_parts(
    object: &Expression<'_>,
    key: Option<&Expression<'_>>,
    static_prop: Option<&str>,
) -> Option<(String, Vec<Seg>)> {
    let (root, mut segs) = member_chain(object)?;
    match key {
        Some(Expression::StringLiteral(l)) => {
            segs.push(Seg::Field(l.value.to_string()));
        }
        Some(Expression::NumericLiteral(_)) => segs.push(Seg::IndexNum),
        Some(_) => segs.push(Seg::IndexDyn),
        None => {
            if let Some(p) = static_prop {
                segs.push(Seg::Field(p.to_string()));
            }
        }
    }
    Some((root, segs))
}

/// Expand an assignment target member chain (`x.f = …`, `x["f"] = …`).
pub fn target_member_chain(t: &AssignmentTarget<'_>) -> Option<(String, Vec<Seg>)> {
    match t {
        AssignmentTarget::StaticMemberExpression(m) => {
            chain_parts(&m.object, None, Some(m.property.name.as_str()))
        }
        AssignmentTarget::ComputedMemberExpression(m) => {
            chain_parts(&m.object, Some(&m.expression), None)
        }
        _ => None,
    }
}

/// Same, for update targets (`x.f++`).
pub fn simple_target_chain(t: &SimpleAssignmentTarget<'_>) -> Option<(String, Vec<Seg>)> {
    match t {
        SimpleAssignmentTarget::StaticMemberExpression(m) => {
            chain_parts(&m.object, None, Some(m.property.name.as_str()))
        }
        SimpleAssignmentTarget::ComputedMemberExpression(m) => {
            chain_parts(&m.object, Some(&m.expression), None)
        }
        _ => None,
    }
}

/// Render `(root, segs)` as a canonical dotted path; `Index` becomes `[]`.
pub fn path_of(root: &str, segs: &[Seg]) -> String {
    let mut p = root.to_string();
    for seg in segs {
        match seg {
            Seg::Field(f) => p = format!("{p}.{f}"),
            Seg::IndexNum | Seg::IndexDyn => p = format!("{p}[]"),
        }
    }
    p
}

/// Literal evidence contributed by an object/array literal member.
#[derive(Clone, Debug)]
pub enum LitEv {
    Scalar(Ty),
    /// Nested object literal → `Obj(S_<fn>_<child path>)`.
    NestedObj,
    /// Array literal → `Vec<⊥>`.
    Array,
}

/// Per-function shape scan result.
#[derive(Default, Debug)]
pub struct ShapeOut {
    /// path → direct member names observed on it.
    pub paths: BTreeMap<String, BTreeSet<String>>,
    /// paths proven to be arrays (strong evidence only).
    pub array_paths: HashSet<String>,
    /// paths proven to be strings (strong evidence only).
    pub string_paths: HashSet<String>,
    /// every prefix path seen (for slot creation and struct naming).
    pub known_paths: BTreeSet<String>,
    /// (path, evidence) from literals feeding a target.
    pub literal_evidence: Vec<(String, LitEv)>,
    /// Case-driven evidence (decision tree ②③): a strict-equality literal or an
    /// arithmetic operand fixes the scalar type of a value. Hard evidence — it
    /// joins with everything else, so a real mismatch still surfaces.
    pub use_evidence: Vec<(String, Ty)>,
    /// ④ Nullability: paths used with `??`, `?.`, or compared to null/undefined.
    pub nullable_paths: HashSet<String>,
    /// R15: dynamic-key sites `x[k]` — (container path, key name). Classified
    /// AFTER the walk by the key's own settled type, because a key variable's
    /// evidence may be collected later in the same body than the site itself.
    pub dyn_keys: Vec<(String, String)>,
    /// R15 second pass (Q2 gap 3): scan-time-unresolved dynamic-key sites,
    /// carried into the post-solve pass where the KEY's SOLVED type decides.
    /// Key typed Str ⇒ container is an object (nested-struct evidence);
    /// key typed numeric ⇒ container is an array. Sites resolved by the
    /// scan-time evidence are not duplicated here.
    pub dyn_key_pending: Vec<(String, String)>,
    /// R36: roots whose value is PER-CALLER data — initialised from a transport
    /// call (`await load/graphql/…`, the wrapper family whose response shape
    /// follows THIS file's query/fields) or transitively from another such root
    /// (`const data = queryOrderResp.q?.[0]`). Only these roots own the file
    /// projection root exactly; a BUSINESS callee (`await payDetail(…)`) cuts
    /// the chain — its answer is the callee's own, and the file root would be
    /// a same-name guess about a different data source.
    pub per_caller_roots: BTreeSet<String>,
    /// P3-3c-2 (per-site wires): the per-caller roots whose callee is a WIRE
    /// forwarder (`await golang(..)` — a toml row whose sig RETURNS
    /// serde_json::Value). A shape struct rooted at one is per-SITE: the
    /// endpoint argument decides the response shape at runtime, so the
    /// struct never canonicalizes onto another fn's same-field-set name
    /// (eop014 and eop019 both have a Results field, one is an object array
    /// and the other a string).
    pub wire_roots: HashSet<String>,
}

/// Literal scalar type of a simple value expression.
fn literal_ty(e: &Expression<'_>) -> Option<Ty> {
    match e {
        Expression::NumericLiteral(n) => Some(number_literal_to_ty(n.value)),
        Expression::StringLiteral(_) => Some(Ty::Str),
        Expression::BooleanLiteral(_) => Some(Ty::Bool),
        Expression::NullLiteral(_) => Some(Ty::Null),
        Expression::Identifier(id) if id.name == "undefined" => Some(Ty::Undefined),
        Expression::UnaryExpression(u)
            if matches!(
                u.operator,
                UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus
            ) =>
        {
            if let Expression::NumericLiteral(n) = &u.argument {
                Some(number_literal_to_ty(-n.value))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn object_key(p: &ObjectProperty<'_>) -> Option<String> {
    match &p.key {
        PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
        PropertyKey::StringLiteral(s) => Some(s.value.to_string()),
        PropertyKey::NumericLiteral(n) => Some(n.value.to_string()),
        _ => None,
    }
}

/// Methods that ONLY arrays have — strong Vec evidence.
const STRONG_ARRAY_METHODS: &[&str] = &[
    "push",
    "pop",
    "shift",
    "unshift",
    "map",
    "filter",
    "forEach",
    "join",
    "every",
    "some",
    "find",
    "findIndex",
    "reduce",
    "reduceRight",
    "splice",
    "flat",
    "flatMap",
    "sort",
    "reverse",
    "fill",
    "entries",
    "keys",
    "values",
];

/// Methods that ONLY strings have — strong Str evidence.
const STRING_METHODS: &[&str] = &[
    "split",
    "trim",
    "trimStart",
    "trimEnd",
    "charAt",
    "charCodeAt",
    "codePointAt",
    "startsWith",
    "endsWith",
    "padStart",
    "padEnd",
    "replace",
    "replaceAll",
    "toUpperCase",
    "toLowerCase",
    "toLocaleUpperCase",
    "toLocaleLowerCase",
    "substr",
    "substring",
    "match",
    "matchAll",
    "search",
    "repeat",
    "normalize",
    "localeCompare",
];

/// Methods both have (`slice`/`indexOf`/`includes`/`concat`/`at`) — no evidence
/// either way, otherwise `code.slice(...)` and `list.slice(...)` would both be
/// misclassified.
const AMBIGUOUS_METHODS: &[&str] = &["slice", "indexOf", "includes", "concat", "at", "length"];

/// A2 (closure evidence): array methods whose FIRST argument is a callback
/// receiving ELEMENTS in its leading parameters. `map`/`filter`/`forEach`/
/// `some`/`every`/`find`/`findIndex`/`flatMap` bind one element (then index,
/// then array — never element-typed); `sort` binds two. `reduce`/
/// `reduceRight` bind an accumulator first and stay out entirely.
const ITER_CALLBACK_METHODS: &[&str] = &[
    "map",
    "filter",
    "forEach",
    "some",
    "every",
    "find",
    "findIndex",
    "flatMap",
    "sort",
];

/// Built-in properties that are NOT struct fields. `x.length` must never make
/// x an object — it is how arrays and strings are measured, and treating it as
/// a field polluted every shape with a spurious `length` member.
const BUILTIN_PROPS: &[&str] = &[
    "length",
    "valueOf",
    "toString",
    "toLocaleString",
    "constructor",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "prototype",
    "call",
    "apply",
    "bind",
];

pub(super) fn is_builtin_prop(name: &str) -> bool {
    BUILTIN_PROPS.contains(&name)
}

/// Shape scanner: walks one function body collecting access chains and
/// literal shapes. Values rooted at names that are neither parameters nor
/// declared locals (globals, imports) are skipped.
pub struct ShapeProbe {
    names: HashSet<String>,
    /// Locals initialised from `new Map()` / `new Set()`: key-value stores
    /// whose method names (`set`, `get`, `keys`, `size`) are NOT struct
    /// fields and whose container is NOT an array.
    map_vars: HashSet<String>,
    /// R15: names initialised from a numeric literal — loop counters (`i = 0`).
    /// A dynamic key that is one of these indexes an ARRAY, not an object.
    numeric_names: HashSet<String>,
    /// R36: declaration sites feeding the per-caller fixpoint —
    /// (name, Transport seed | rooted-at-name alias | other).
    decl_roots: Vec<(String, DeclRoot)>,
    /// A2 (closure evidence): the iter-callback parameter rewrite stack.
    /// An iter-method callback binds each ELEMENT, so a parameter root's
    /// reads (`r.ID` inside `xs.some(r => ...)`) are evidence on `xs[].ID`
    /// — exactly the path the indexed form (`xs[i].ID`) produces, so the
    /// two join. One frame per callback currently being walked.
    callback_roots: Vec<std::collections::HashMap<String, String>>,
    /// A2: the declarator being walked initialises a block-bodied arrow —
    /// a hoist unit whose own registration is A1's, never ours to descend.
    hoist_init: bool,
    /// A2: how many closures deep the walker is. A closure's `return`
    /// completes THE CLOSURE (the callback's value), not this fn — the
    /// ret-shape note stays silent inside one (`arrays.map(x => ({..}))`
    /// used to shape the HOST's ret as the element object and conflict
    /// with the array evidence).
    closure_depth: usize,
    /// P3-3c-2 (per-site wires): the wire forwarders' JS names (`golang`,
    /// `java`, …). A local initialised from `await <one of them>(..)` is a
    /// wire root — its shape structs are per-site and exempt from the
    /// canonical name merge.
    wire: HashSet<String>,
    pub out: ShapeOut,
}

/// What a declaration's initialiser is, for the per-caller fixpoint.
#[derive(Debug, Clone)]
enum DeclRoot {
    /// `x = await load(...)` — a transport call: per-caller by definition.
    Transport,
    /// `x = other.f[0]` — a member chain rooted at `other` (per-caller iff
    /// `other` is; same response family).
    Root(String),
    /// Anything else — a business call, a literal, an unresolvable expr. A
    /// business CALLEE is the cut: its shape is the callee's own.
    Other,
}

/// The raw callee display of `f(...)` / `await f(...)`: an identifier name or
/// an `<alias>.<member>` path. Enough to name the transport wrapper family.
fn call_callee(e: &Expression<'_>) -> Option<String> {
    let call = match e {
        Expression::AwaitExpression(a) => match &a.argument {
            Expression::CallExpression(c) => c,
            _ => return None,
        },
        Expression::CallExpression(c) => c,
        _ => return None,
    };
    match &call.callee {
        Expression::Identifier(id) => Some(id.name.to_string()),
        Expression::StaticMemberExpression(m) => match &m.object {
            Expression::Identifier(id) => Some(format!("{}.{}", id.name, m.property.name)),
            _ => None,
        },
        _ => None,
    }
}

impl ShapeProbe {
    /// R36: what a declaration's initialiser IS, for the per-caller fixpoint.
    /// A transport call is per-caller data by definition; a member chain (or
    /// alias) rooted at a per-caller name belongs to the same response family;
    /// any OTHER call is a business callee and CUTS the chain — its answer
    /// shape is the callee's own, never this file's query.
    fn classify_root_init(init: &Expression<'_>) -> DeclRoot {
        if let Some(callee) = call_callee(init) {
            // Only bare imported names — the corpus calls the transport family
            // through direct imports (`import {load} from "AsyncPub"`); an
            // `<obj>.<method>` form cannot be verified here and stays Other.
            let bare = callee.rsplit('.').next().unwrap_or(&callee).to_string();
            if bare == callee && super::TRANSPORT_FNS.contains(&callee.as_str()) {
                return DeclRoot::Transport;
            }
            return DeclRoot::Other;
        }
        if let Some((root, _)) = member_chain(init) {
            return DeclRoot::Root(root);
        }
        DeclRoot::Other
    }

    pub fn new(params: &[String], wire: HashSet<String>) -> Self {
        Self {
            map_vars: HashSet::new(),
            names: params.iter().cloned().collect(),
            numeric_names: HashSet::new(),
            decl_roots: Vec::new(),
            callback_roots: Vec::new(),
            hoist_init: false,
            closure_depth: 0,
            wire,
            out: ShapeOut::default(),
        }
    }

    fn is_own(&self, root: &str) -> bool {
        self.names.contains(root)
            // A2: a callback-element root is own by construction — the
            // rewrite frame exists only because the container chain was
            // own (the receiver passed `own_chain`).
            || self
                .callback_roots
                .iter()
                .rev()
                .any(|f| f.values().any(|c| format!("{c}[]") == root))
    }

    /// A2 (closure evidence): the chain of an access expression when its
    /// root is ours to reason about. A callback frame hit rewrites the root
    /// to the container's ELEMENT path (own by construction — the frame
    /// exists only because the receiver chain was own); everything else
    /// requires the root to be one of this fn's own names.
    fn own_chain(&self, e: &Expression<'_>) -> Option<(String, Vec<Seg>)> {
        let (root, segs) = member_chain(e)?;
        for frame in self.callback_roots.iter().rev() {
            if let Some(container) = frame.get(&root) {
                return Some((format!("{container}[]"), segs));
            }
        }
        self.is_own(&root).then_some((root, segs))
    }

    /// Canonical dotted path when `e` is an access chain rooted at one of this
    /// function's own names. Built-in members (`x.length`, `x.toString`) are
    /// not struct fields and carry no value type, so they are skipped.
    fn own_path(&self, e: &Expression<'_>) -> Option<String> {
        let (root, segs) = self.own_chain(e)?;
        if let Some(Seg::Field(f)) = segs.last() {
            if is_builtin_prop(f) {
                return None;
            }
        }
        Some(path_of(&root, &segs))
    }

    /// A2: the leading plain-identifier parameters of an iter-method
    /// callback (an arrow or function expression) — the element-bound
    /// positions. None when the callback is not function-shaped or its
    /// element positions are not plain identifiers.
    fn iter_params(e: &Expression<'_>, method: &str) -> Option<Vec<String>> {
        let items = match e {
            Expression::ArrowFunctionExpression(a) => &a.params.items,
            Expression::FunctionExpression(f) => &f.params.items,
            _ => return None,
        };
        let take = if method == "sort" { 2 } else { 1 };
        let mut out = Vec::with_capacity(take);
        for p in items.iter().take(take) {
            out.push(p.pattern.get_identifier_name()?.to_string());
        }
        (!out.is_empty()).then_some(out)
    }

    fn note_use_evidence(&mut self, e: &Expression<'_>, ty: Ty) {
        if let Some(p) = self.own_path(e) {
            self.out.use_evidence.push((p, ty));
        }
    }

    fn note_nullable(&mut self, e: &Expression<'_>) {
        if let Some(p) = self.own_path(e) {
            self.out.nullable_paths.insert(p);
        }
    }

    /// `a - b` / `a * b` / `a / b` / `a % b`: both sides are numbers. Prefer
    /// i64 (N-pref) unless the other side is a float literal.
    ///
    /// `+` is deliberately NOT included: `x + 1` is numeric only when x is a
    /// number — with a string it concatenates, so the operator proves nothing
    /// about either side.
    fn note_arith_operand(&mut self, a: &Expression<'_>, other: &Expression<'_>) {
        let ty = match literal_ty(other) {
            Some(Ty::F64) => Ty::F64,
            _ => Ty::I64,
        };
        self.note_use_evidence(a, ty);
    }

    /// `x === true` / `=== "s"` / `=== 1` fix the scalar type: strict equality
    /// holding means both sides have the same type. `!==` proves nothing
    /// (`"abc" !== 1` is also true), and non-strict `==` coerces — neither is
    /// used. `=== null` / `=== undefined` are nullability, not a type.
    fn note_strict_compare(&mut self, a: &Expression<'_>, b: &Expression<'_>) {
        match b {
            Expression::BooleanLiteral(_) => self.note_use_evidence(a, Ty::Bool),
            Expression::StringLiteral(_) | Expression::TemplateLiteral(_) => {
                self.note_use_evidence(a, Ty::Str)
            }
            Expression::NumericLiteral(n) => {
                self.note_use_evidence(a, number_literal_to_ty(n.value))
            }
            Expression::NullLiteral(_) => self.note_nullable(a),
            Expression::Identifier(id) if id.name == "undefined" => self.note_nullable(a),
            _ => {}
        }
    }

    /// `x == null` / `x != undefined` — nullability only (`==` coerces, so it
    /// must not be read as a type test).
    fn note_null_compare(&mut self, a: &Expression<'_>, b: &Expression<'_>) {
        match b {
            Expression::NullLiteral(_) => self.note_nullable(a),
            Expression::Identifier(id) if id.name == "undefined" => self.note_nullable(a),
            _ => {}
        }
    }

    /// `arr[i] * 2` ⇒ arr is an array with numeric elements.
    fn note_numeric_element(&mut self, e: &Expression<'_>) {
        let Some((root, segs)) = self.own_chain(e) else {
            return;
        };
        // A NUMERIC index proves the container is an array.
        if let Some(pos) = segs.iter().position(|s| matches!(s, Seg::IndexNum)) {
            self.out.array_paths.insert(path_of(&root, &segs[..pos]));
            let elem = path_of(&root, &segs[..=pos]);
            self.out.known_paths.insert(elem.clone());
            self.out
                .literal_evidence
                .push((elem, LitEv::Scalar(Ty::I64)));
            return;
        }
        // A DYNAMIC key (`counts[name] - 1`) says the ELEMENT is numeric, but
        // the container is a key-value store (a counting dictionary, a
        // Map / enum-key object) — never an array.
        if let Some(pos) = segs.iter().position(|s| matches!(s, Seg::IndexDyn)) {
            let elem = path_of(&root, &segs[..=pos]);
            self.out.known_paths.insert(elem.clone());
            self.out
                .literal_evidence
                .push((elem, LitEv::Scalar(Ty::I64)));
        }
    }

    /// Register every prefix of an access chain as a known path and record
    /// the field relationship on the parent.
    fn register_chain(&mut self, root: &str, segs: &[Seg]) {
        if !self.is_own(root) {
            return;
        }
        // `new Map()` / `new Set()`: built-in collection methods are not
        // fields (`map.set`, `map.size`) and the container is no array.
        if self.map_vars.contains(root) {
            return;
        }
        let mut p = root.to_string();
        self.out.known_paths.insert(p.clone());
        // Base path of the most recent index, if any.
        let mut index_base: Option<String> = None;
        for seg in segs {
            match seg {
                Seg::Field(f) => {
                    // A field AFTER A NUMERIC index means the elements have
                    // members (`list[i].name`) — strings have no member fields,
                    // so the indexed base must be an array. A DYNAMIC index is
                    // no proof: `orderData[remark]` with `remark` iterating a
                    // string list is a key lookup, and the container is for the
                    // dynamic-key classification (D1), not silently a Vec.
                    if let Some(base) = index_base.take() {
                        self.out.array_paths.insert(base);
                    }
                    self.out
                        .paths
                        .entry(p.clone())
                        .or_default()
                        .insert(f.clone());
                    p = format!("{p}.{f}");
                }
                // `x[i]` alone does NOT prove x is a Vec (strings are indexed
                // too); evidence comes from array methods, literals, element
                // writes, or member access on the element.
                Seg::IndexNum => {
                    index_base = Some(p.clone());
                    p = format!("{p}[]");
                }
                // Dynamic key: no array evidence either way.
                Seg::IndexDyn => {
                    p = format!("{p}[]");
                }
            }
            self.out.known_paths.insert(p.clone());
        }
    }

    /// R15: fold the recorded dynamic-key sites into the shape once the whole
    /// body is walked.
    ///
    /// - A key initialised from a numeric literal (`for (let i = 0; ...)`)
    ///   indexes an ARRAY: the container is a Vec.
    /// - A key proven to be a string proves the container is an OBJECT whose
    ///   field is the key — registered as a nested object so it projects to a
    ///   struct instead of falling to ⊥ or a Map.
    /// - A key with no evidence proves nothing: the container stays ⊥. Never
    ///   guessed — one file can hold `orderData[remark]` (string keys) and
    ///   `list[i]` (a counter) side by side.
    pub fn finish(&mut self) {
        let sites = std::mem::take(&mut self.out.dyn_keys);
        for (container, key) in &sites {
            let resolved = self.numeric_names.contains(key)
                || self.out.string_paths.contains(key)
                || self
                    .out
                    .use_evidence
                    .iter()
                    .any(|(p, t)| p == key && *t == Ty::Str);
            if !resolved {
                // R15 gap 3: unresolved at scan time — carry the site for the
                // post-solve pass (the key's own slot may be typed by then).
                self.out
                    .dyn_key_pending
                    .push((container.clone(), key.clone()));
            }
        }
        for (container, key) in sites {
            if self.numeric_names.contains(&key) {
                self.out.array_paths.insert(container);
                continue;
            }
            let key_is_string = self.out.string_paths.contains(&key)
                || self
                    .out
                    .use_evidence
                    .iter()
                    .any(|(p, t)| p == &key && *t == Ty::Str);
            if key_is_string {
                self.out
                    .literal_evidence
                    .push((container, LitEv::NestedObj));
            }
        }
        // R36: per-caller fixpoint — transport seeds, aliases propagate. A
        // business callee recorded `Other` cuts the chain; the loop iterates
        // until stable so declaration order does not matter.
        let decls = std::mem::take(&mut self.decl_roots);
        loop {
            let mut grown = false;
            for (name, kind) in &decls {
                if self.out.per_caller_roots.contains(name) {
                    continue;
                }
                let keep = match kind {
                    DeclRoot::Transport => true,
                    DeclRoot::Root(r) => r != name && self.out.per_caller_roots.contains(r),
                    DeclRoot::Other => false,
                };
                if keep {
                    self.out.per_caller_roots.insert(name.clone());
                    grown = true;
                }
            }
            if !grown {
                break;
            }
        }
        self.decl_roots = decls;
    }

    fn note_target(&mut self, target: &str, value: &Expression<'_>) {
        self.out.known_paths.insert(target.to_string());
        match value {
            Expression::ObjectExpression(o) => {
                self.out
                    .literal_evidence
                    .push((target.to_string(), LitEv::NestedObj));
                self.ingest(target, o);
            }
            Expression::ArrayExpression(_) => {
                self.out.array_paths.insert(target.to_string());
                self.out
                    .literal_evidence
                    .push((target.to_string(), LitEv::Array));
            }
            _ => {}
        }
    }

    /// Fold an object literal into the target path's shape, recursively.
    fn ingest(&mut self, target: &str, obj: &ObjectExpression<'_>) {
        for prop in &obj.properties {
            let ObjectPropertyKind::ObjectProperty(p) = prop else {
                continue;
            };
            let Some(key) = object_key(p) else {
                continue;
            };
            self.out
                .paths
                .entry(target.to_string())
                .or_default()
                .insert(key.clone());
            let child = format!("{target}.{key}");
            self.out.known_paths.insert(child.clone());
            match &p.value {
                Expression::ObjectExpression(o) => {
                    self.out
                        .literal_evidence
                        .push((child.clone(), LitEv::NestedObj));
                    self.ingest(&child, o);
                }
                Expression::ArrayExpression(_) => {
                    self.out.array_paths.insert(child.clone());
                    self.out.literal_evidence.push((child, LitEv::Array));
                }
                other => {
                    if let Some(t) = literal_ty(other) {
                        self.out.literal_evidence.push((child, LitEv::Scalar(t)));
                    }
                }
            }
        }
    }
}

impl<'b> Visit<'b> for ShapeProbe {
    // A2 (closure evidence): a closure is hoisted INLINE into the host's
    // scope on the translate side, so its body is HOST evidence — but the
    // hoist units (a function DECLARATION or a declarator's block-bodied
    // arrow — the two spellings NestedDeclCollector collects) get their
    // OWN registration and never descend here. A nested function
    // EXPRESSION (a callback argument, an IIFE) is host scope.
    fn visit_function(&mut self, it: &Function<'b>, flags: oxc::syntax::scope::ScopeFlags) {
        if it.r#type == FunctionType::FunctionDeclaration {
            return;
        }
        self.closure_depth += 1;
        oxc::ast_visit::walk::walk_function(self, it, flags);
        self.closure_depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'b>) {
        if self.hoist_init {
            return;
        }
        self.closure_depth += 1;
        oxc::ast_visit::walk::walk_arrow_function_expression(self, it);
        self.closure_depth -= 1;
    }

    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'b>) {
        // `x?.f` — the optional link says the receiver may be null/undefined.
        if it.optional {
            if let Some((root, segs)) = self.own_chain(&it.object) {
                self.out.nullable_paths.insert(path_of(&root, &segs));
            }
        }
        if is_builtin_prop(it.property.name.as_str()) {
            // `x.length` / `x.toString` — not a struct member.
            oxc::ast_visit::walk::walk_static_member_expression(self, it);
            return;
        }
        if let Some((root, segs)) = self.own_chain(&it.object) {
            // include this property as the last segment
            let mut all = segs;
            all.push(Seg::Field(it.property.name.to_string()));
            self.register_chain(&root, &all);
        }
        oxc::ast_visit::walk::walk_static_member_expression(self, it);
    }

    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'b>) {
        // `x?.[k]` — same nullability signal.
        if it.optional {
            if let Some((root, segs)) = self.own_chain(&it.object) {
                self.out.nullable_paths.insert(path_of(&root, &segs));
            }
        }
        if let Some((root, segs)) = self.own_chain(&it.object) {
            let mut all = segs;
            match &it.expression {
                Expression::StringLiteral(l) if !is_builtin_prop(l.value.as_str()) => {
                    all.push(Seg::Field(l.value.to_string()));
                }
                Expression::StringLiteral(_) => {
                    // x["length"] — built-in, not a field
                    return;
                }
                Expression::NumericLiteral(_) => all.push(Seg::IndexNum),
                _ => {
                    // R15: keep the site so `finish` can classify the container
                    // once the key's own type is settled.
                    if let Expression::Identifier(id) = &it.expression {
                        self.out
                            .dyn_keys
                            .push((path_of(&root, &all), id.name.to_string()));
                    }
                    all.push(Seg::IndexDyn);
                }
            }
            self.register_chain(&root, &all);
        }
        oxc::ast_visit::walk::walk_computed_member_expression(self, it);
    }

    fn visit_binary_expression(&mut self, it: &BinaryExpression<'b>) {
        // Arithmetic (`- * / %`) cannot apply to string elements, so an indexed
        // operand proves the collection is an array AND its elements numeric.
        // Comparison operators are deliberately excluded: `s[i] > 'a'` is a
        // legitimate string comparison.
        use BinaryOperator::*;
        match it.operator {
            Subtraction | Multiplication | Division | Remainder => {
                self.note_numeric_element(&it.left);
                self.note_numeric_element(&it.right);
                self.note_arith_operand(&it.left, &it.right);
                self.note_arith_operand(&it.right, &it.left);
            }
            // `+` carries no evidence (concatenation vs addition is decided at
            // runtime), so it must not type either operand.
            // Strict equality only: it never coerces, and only the POSITIVE
            // direction proves a type (`x !== 1` is true for any non-number).
            StrictEquality => {
                self.note_strict_compare(&it.left, &it.right);
                self.note_strict_compare(&it.right, &it.left);
            }
            // `== null` — the code expects a possibly-empty value. `!= null`
            // would be the opposite check, so it carries no evidence either.
            Equality => {
                self.note_null_compare(&it.left, &it.right);
                self.note_null_compare(&it.right, &it.left);
            }
            _ => {}
        }
        oxc::ast_visit::walk::walk_binary_expression(self, it);
    }

    fn visit_logical_expression(&mut self, it: &LogicalExpression<'b>) {
        // `x ?? fallback` — `??` triggers on null/undefined only, so the left
        // side is nullable.
        if it.operator == LogicalOperator::Coalesce {
            self.note_nullable(&it.left);
        }
        oxc::ast_visit::walk::walk_logical_expression(self, it);
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'b>) {
        if let Some(name) = it.id.get_identifier_name() {
            self.names.insert(name.to_string());
            if let Some(init) = &it.init {
                if let Expression::NewExpression(n) = init {
                    if let Expression::Identifier(callee) = &n.callee {
                        if matches!(callee.name.as_str(), "Map" | "Set" | "WeakMap" | "WeakSet") {
                            self.map_vars.insert(name.to_string());
                        }
                    }
                }
                // R15: a numeric initialiser makes this a loop counter. Only
                // recorded for dynamic-key classification — it is NOT type
                // evidence for the name itself (numeric typing is ordinary literal evidence, R6).
                if literal_ty(init).is_some_and(|t| matches!(t, Ty::I64 | Ty::F64)) {
                    self.numeric_names.insert(name.to_string());
                }
                // P3-3c-2: a wire-forwarder response root — per-site shapes.
                if let Some(callee) = call_callee(init) {
                    if self.wire.contains(&callee) {
                        self.out.wire_roots.insert(name.to_string());
                    }
                }
                self.note_target(&name, init);
            }
        }
        // R36: every binding of the declarator records what its initialiser
        // IS (transport / alias-of-a-root / other) for the per-caller fixpoint.
        if let Some(init) = &it.init {
            let kind = Self::classify_root_init(init);
            let mut bound = Vec::new();
            super::engine::collect_binding_names(&it.id, &mut bound);
            for n in bound {
                self.decl_roots.push((n, kind.clone()));
            }
        }
        // A2: a block-bodied arrow initializer is the hoist target (the
        // translator's NestedDeclCollector collects exactly this spelling) —
        // A1 registers that body under its own owner, so the walk below
        // skips into it never. A concise-bodied arrow is an expression and
        // stays host evidence.
        self.hoist_init = matches!(it.init.as_ref(), Some(Expression::ArrowFunctionExpression(a))
                if matches!(a.body, ArrowFunctionBody::FunctionBody(_)));
        oxc::ast_visit::walk::walk_variable_declarator(self, it);
        self.hoist_init = false;
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'b>) {
        match &it.left {
            AssignmentTarget::AssignmentTargetIdentifier(id) => {
                self.names.insert(id.name.to_string());
                // P3-3c-2: a REASSIGNED wire root (`let r; r = await golang(..)`)
                // is as much a per-site responsor as an initialised one.
                if let Some(callee) = call_callee(&it.right) {
                    if self.wire.contains(&callee) {
                        self.out.wire_roots.insert(id.name.to_string());
                    }
                }
                self.note_target(&id.name, &it.right);
                // R36: a reassignment re-seeds the per-caller classification
                // (`verifyCode = await redisGet(...)` records Other; it does
                // not erase an earlier transport read — first read wins in
                // `finish`'s keep-any loop, matching the source rule).
                self.decl_roots
                    .push((id.name.to_string(), Self::classify_root_init(&it.right)));
            }
            other => {
                // A2: the callback rewrite applies to indexed WRITES inside an
                // iter callback too (`xs.forEach(x => { x.done = true })`) —
                // the element root is the container's.
                let own_target = target_member_chain(other).and_then(|(root, segs)| {
                    for frame in self.callback_roots.iter().rev() {
                        if let Some(container) = frame.get(&root) {
                            return Some((format!("{container}[]"), segs));
                        }
                    }
                    self.is_own(&root).then_some((root, segs))
                });
                if let Some((root, segs)) = own_target {
                    let p = path_of(&root, &segs);
                    self.out.known_paths.insert(p.clone());
                    // Indexed WRITE (`x[0] = v`) — strings are immutable at
                    // index positions, so a NUMERIC write proves an array.
                    // A dynamic key write is a key-value store, not an array.
                    if let Some(pos) = segs.iter().position(|s| matches!(s, Seg::IndexNum)) {
                        self.out.array_paths.insert(path_of(&root, &segs[..pos]));
                    }
                    self.note_target(&p, &it.right);
                }
            }
        }
        oxc::ast_visit::walk::walk_assignment_expression(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'b>) {
        // `x.f.push(...)`: method names must never become struct fields, so
        // member callees are handled here without walking the callee node.
        if let Expression::StaticMemberExpression(m) = &it.callee {
            // A2 (closure evidence): an ITER-method callback binds the
            // element — the callback body is walked with its plain-identifier
            // parameters rooted at the container's ELEMENT path, so
            // `xs.some(r => r.ID === "2014010")` types `xs[].ID` and the
            // container lifts to `Vec<struct>`. `reduce`/`reduceRight` bind
            // an ACCUMULATOR first and stay out; `sort` binds two elements;
            // every other member binds exactly one.
            let receiver_own = self.own_chain(&m.object);
            let mut callback_frame: Option<std::collections::HashMap<String, String>> = None;
            if let Some((root, segs)) = &receiver_own {
                let p = path_of(root, segs);
                self.out.known_paths.insert(p.clone());
                let method = m.property.name.as_str();
                let idx = segs.iter().position(|s| matches!(s, Seg::IndexNum));
                match idx {
                    // Method called ON A NUMERICALLY-INDEXED ELEMENT
                    // (`list[i].trim()`): the element is a string and the
                    // collection is an array. A dynamically-keyed receiver
                    // (`map[k].trim()`) says nothing about the container.
                    Some(pos) => {
                        if STRING_METHODS.contains(&method)
                            || STRONG_ARRAY_METHODS.contains(&method)
                        {
                            self.out.array_paths.insert(path_of(root, &segs[..pos]));
                        }
                        if STRING_METHODS.contains(&method) {
                            self.out.string_paths.insert(path_of(root, &segs[..=pos]));
                        }
                    }
                    None => {
                        if STRONG_ARRAY_METHODS.contains(&method) {
                            self.out.array_paths.insert(p.clone());
                        } else if STRING_METHODS.contains(&method) {
                            self.out.string_paths.insert(p.clone());
                        }
                        // AMBIGUOUS_METHODS (slice/indexOf/includes/...)
                        // intentionally carry no evidence.
                        let _ = AMBIGUOUS_METHODS;
                        if ITER_CALLBACK_METHODS.contains(&method) {
                            callback_frame = it
                                .arguments
                                .first()
                                .and_then(|a| a.as_expression())
                                .and_then(|cb| Self::iter_params(cb, method))
                                .map(|params| params.into_iter().map(|n| (n, p.clone())).collect());
                        }
                    }
                }
                // register the receiver's own chain (fields of x.f etc.)
                self.register_chain(root, segs);
            }
            self.visit_expression(&m.object);
            for (i, arg) in it.arguments.iter().enumerate() {
                let Some(e) = arg.as_expression() else {
                    continue;
                };
                if i == 0 && callback_frame.is_some() {
                    if let Some(frame) = callback_frame.take() {
                        self.callback_roots.push(frame);
                        self.visit_expression(e);
                        self.callback_roots.pop();
                        continue;
                    }
                }
                self.visit_expression(e);
            }
            return;
        }
        oxc::ast_visit::walk::walk_call_expression(self, it);
    }

    fn visit_return_statement(&mut self, it: &ReturnStatement<'b>) {
        if self.closure_depth == 0 {
            if let Some(arg) = &it.argument {
                self.note_target("ret", arg);
            }
        }
        oxc::ast_visit::walk::walk_return_statement(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc::allocator::Allocator;
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    /// Probe a bare statement list as if it were one function body whose
    /// parameters are `params`.
    fn probe(src: &str, params: &[&str]) -> ShapeOut {
        let alloc = Allocator::default();
        let ret = Parser::new(&alloc, src, SourceType::default()).parse();
        assert!(!ret.fatal_error, "parse failed: {src}");
        let names: Vec<String> = params.iter().map(|s| s.to_string()).collect();
        let mut p = ShapeProbe::new(&names, HashSet::new());
        for stmt in &ret.program.body {
            p.visit_statement(stmt);
        }
        p.finish();
        p.out
    }

    fn has_ev(out: &ShapeOut, path: &str, ty: Ty) -> bool {
        out.use_evidence.iter().any(|(p, t)| p == path && *t == ty)
    }

    #[test]
    fn strict_equality_types_the_value() {
        let out = probe(r#"if (x === "a") {}"#, &["x"]);
        assert!(has_ev(&out, "x", Ty::Str));
        let out = probe("if (x === 18) {}", &["x"]);
        assert!(has_ev(&out, "x", Ty::I64));
        let out = probe("if (x === true) {}", &["x"]);
        assert!(has_ev(&out, "x", Ty::Bool));
    }

    #[test]
    fn inequality_proves_nothing() {
        // `"abc" !== 1` is also true — no type may be inferred.
        let out = probe("if (x !== 1) {}", &["x"]);
        assert!(out.use_evidence.is_empty());
    }

    #[test]
    fn arithmetic_types_the_operand_but_plus_does_not() {
        let out = probe("const y = x - 1;", &["x"]);
        assert!(has_ev(&out, "x", Ty::I64));
        let out = probe("const y = x + 1;", &["x"]);
        assert!(out.use_evidence.is_empty(), "+ concatenates for strings");
    }

    #[test]
    fn member_arithmetic_types_the_field_only() {
        let out = probe("const y = x.count * 2;", &["x"]);
        assert!(has_ev(&out, "x.count", Ty::I64));
        assert!(
            !has_ev(&out, "x", Ty::I64),
            "the struct itself is not a number"
        );
    }

    #[test]
    fn nullability_signals() {
        let out = probe("const y = x ?? [];", &["x"]);
        assert!(out.nullable_paths.contains("x"));
        let out = probe("const y = x?.a;", &["x"]);
        assert!(out.nullable_paths.contains("x"));
        let out = probe("if (x == null) {}", &["x"]);
        assert!(out.nullable_paths.contains("x"));
        // `!=` null is the "expect present" check — no evidence.
        let out = probe("if (x != null) {}", &["x"]);
        assert!(out.nullable_paths.is_empty());
    }

    #[test]
    fn indexed_element_arithmetic_does_not_type_the_container() {
        // A NUMERIC index: the element is numeric and the base is an array.
        let out = probe("const y = x[0] * 2;", &["x"]);
        assert!(has_ev(&out, "x[]", Ty::I64));
        assert!(out.array_paths.contains("x"));
        // A DYNAMIC key (`counts[name] - 1`): the element is numeric, but the
        // container is a key-value store (counting dict / Map), never a Vec.
        let out = probe("const y = x[i] * 2;", &["x"]);
        assert!(has_ev(&out, "x[]", Ty::I64));
        assert!(
            !out.array_paths.contains("x"),
            "dynamic key proves a key-value store, not an array"
        );
    }

    #[test]
    fn optional_chain_tail_keeps_the_shape() {
        // R14: `?.` marks nullability only — the chain must keep expanding on
        // both sides of the link, or every field AFTER the first `?.` is lost
        // from the struct shape (`a?.b.c` used to yield nothing at all).
        let out = probe("const y = x?.a.b;", &["x"]);
        assert!(out.paths.get("x").is_some_and(|s| s.contains("a")));
        assert!(out.paths.get("x.a").is_some_and(|s| s.contains("b")));
        assert!(out.nullable_paths.contains("x"));

        // Consecutive optional links.
        let out = probe("const y = x?.a?.b.c;", &["x"]);
        assert!(out.paths.get("x.a").is_some_and(|s| s.contains("b")));
        assert!(out.paths.get("x.a.b").is_some_and(|s| s.contains("c")));

        // A computed link inside the chain keeps flowing to the tail.
        let out = probe("const y = x?.a[0].b;", &["x"]);
        assert!(out.paths.get("x.a[]").is_some_and(|s| s.contains("b")));

        // A call link (`a?.()`) and a non-null assertion end the chain: they
        // are results, not objects whose fields we can name.
        let out = probe("const y = x?.()?.b;", &["x"]);
        assert!(out.paths.is_empty(), "call results prove no shape");
    }

    #[test]
    fn dynamic_key_container_follows_the_key_type() {
        // A counter key (`for (let i = 0; ...)`) indexes an ARRAY.
        let out = probe("for (let i = 0; i < 3; i++) { const y = x[i].n; }", &["x"]);
        assert!(out.array_paths.contains("x"));
        assert!(out.paths.get("x[]").is_some_and(|s| s.contains("n")));

        // A string key proves the container is an OBJECT.
        let out = probe(r#"const y = x[k]; if (k === "abc") {}"#, &["x", "k"]);
        assert!(
            out.literal_evidence
                .iter()
                .any(|(p, e)| p == "x" && matches!(e, LitEv::NestedObj)),
            "string key must mark the container as an object"
        );
        assert!(!out.array_paths.contains("x"));

        // No evidence for the key: the container stays undetermined.
        let out = probe("const y = x[k];", &["x", "k"]);
        assert!(out.array_paths.is_empty());
        assert!(
            out.literal_evidence.is_empty(),
            "never guess from a bare key"
        );
    }

    /// A2 (closure evidence): the iter-callback binds the ELEMENT — the
    /// callback body's reads register on the container's element path, the
    /// same path the indexed form produces, so the container lifts from
    /// `Vec<⊥>` to `Vec<struct>` (the eop019Resp.Results shapes).
    #[test]
    fn iter_callback_reads_typethe_container_elements() {
        // `resp.Results.some(r => r.ID === "2014010")` — the strict compare
        // fixes `resp.Results[].ID` as Str and the method itself proves the
        // array.
        let out = probe(
            r#"const ok = resp.Results.some(r => r?.ID === "2014010");"#,
            &["resp"],
        );
        assert!(out.array_paths.contains("resp.Results"));
        assert!(has_ev(&out, "resp.Results[].ID", Ty::Str));
        assert!(
            out.paths
                .get("resp.Results[]")
                .is_some_and(|s| s.contains("ID"))
        );
        // The callback parameter itself never becomes a host name — no
        // phantom `r` path.
        assert!(out.known_paths.iter().all(|p| !p.starts_with("r.")));
        // A function-expression callback and an indexed WRITE inside a
        // forEach body — both route to the element path.
        let out = probe(r#"xs.forEach(function(x) { x.done = true; });"#, &["xs"]);
        assert!(out.array_paths.contains("xs"));
        assert!(out.paths.get("xs[]").is_some_and(|s| s.contains("done")));

        // sort binds TWO elements — both parameters rewrite.
        let out = probe(r#"xs.sort((a, b) => a.n - b.n);"#, &["xs"]);
        assert!(out.paths.get("xs[]").is_some_and(|s| s.contains("n")));
        assert!(has_ev(&out, "xs[].n", Ty::I64));

        // reduce binds an ACCUMULATOR first — the whole method stays out
        // (no frame; its parameters' reads are not element evidence).
        let out = probe(r#"const t = xs.reduce((acc, v) => acc + v.n, 0);"#, &["xs"]);
        assert!(out.known_paths.iter().all(|p| !p.contains("acc")));

        // A nested: a callback whose member chain reads another container
        // still types the host names normally.
        let out = probe(
            r#"list.forEach(x => { const n = x.num - order.fee; });"#,
            &["list", "order"],
        );
        assert!(out.paths.get("list[]").is_some_and(|s| s.contains("num")));
        assert!(has_ev(&out, "order.fee", Ty::I64));
    }

    /// A2: a closure is HOST evidence (the translate side hoists it inline),
    /// except the two hoist spellings — a function DECLARATION and a
    /// declarator's block-bodied arrow — which A1 registers separately.
    /// Their bodies must never leak names or chains into the host probe.
    #[test]
    fn closures_are_host_evidence_except_the_hoist_spellings() {
        // An inline callback closes over the host's names — inside it, the
        // host root still registers.
        let out = probe(
            r#"list.forEach(x => { const n = order.deep.field; });"#,
            &["list", "order"],
        );
        assert!(
            out.paths
                .get("order.deep")
                .is_some_and(|s| s.contains("field"))
        );

        // A nested function DECLARATION is a hoist unit — its body is NOT
        // host evidence (no `sub`-rooted paths, and its locals never leak).
        let out = probe(
            "function sub(q) { const z = q.helper.field; }\nconst a = order.x;",
            &["order"],
        );
        assert!(
            out.known_paths
                .iter()
                .all(|p| !p.starts_with("q.") && !p.starts_with("z"))
        );
        assert!(out.known_paths.contains("order.x"));

        // A declarator's BLOCK-bodied arrow is a hoist unit; a CONCISE arrow
        // is an expression and stays host evidence.
        let out = probe(
            "const f = (q) => { const z = q.a.b; return z; };\nconst g = (q) => q.c.d;",
            &[],
        );
        assert!(
            out.known_paths.iter().all(|p| !p.starts_with("q.")),
            "block arrow is a hoist unit"
        );
        // The concise arrow's parameter is not a host name either — its body
        // IS host evidence but roots on names the host owns, and `q` is not
        // one of them. A host-rooted read inside the concise body registers.
        let out = probe("const g = (q) => order.e.f + q;", &["order"]);
        assert!(out.paths.get("order.e").is_some_and(|s| s.contains("f")));
    }

    #[test]
    fn closure_return_completes_the_closure_not_the_host() {
        // `attributes.map(a => ({..}))` — the element object shapes the
        // ELEMENT, never the host fn's ret (接‌口订单修改 createAttrList:
        // the host ret is the mapped ARRAY and the phantom element-object
        // ret used to conflict with it).
        let out = probe(
            r#"const out = attributes.map(a => ({ name: a.n, code: a.c }));"#,
            &["attributes"],
        );
        assert!(
            out.paths
                .get("attributes[]")
                .is_some_and(|s| s.contains("n") && s.contains("c"))
        );
        assert!(
            !out.literal_evidence.iter().any(|(p, _)| p == "ret"),
            "a closure's return must never shape the host ret"
        );
    }
}
