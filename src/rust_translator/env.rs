//! Translation environment: variable scopes + per-route context.

use std::cell::Cell;
use std::collections::HashMap;

use crate::projection::ProjectionNode;
use crate::schema_parser::Schema;

/// What a local variable holds, as far as the static translator knows.
#[derive(Debug, Clone)]
pub enum VarKind {
    /// The `order` variable: `await load(code, fields)` deserialized into the
    /// route's projection struct. `order.x.y` chains are typed member accesses.
    Projection { struct_name: String },
    /// A projection-chain intermediate value bound to a local, e.g.
    /// `const latestWaybill = order.order_waybill_values?.[0]?.waybill_code_entity`.
    /// Remembers the source chain (root + encoded links: "f:name" / "i:0")
    /// so member access `alias.field` re-runs the full projection walk
    /// (original path + new links) against the root's struct.
    ProjectionAlias { root: String, path: Vec<String> },
    /// A plain string local (e.g. `let s = "x"`).
    Str,
    /// A plain number local (e.g. `let delay = 30 * DAY_MS`).
    Num,
    /// An `f64` number local — decimal literal / parseFloat result
    /// (amount accumulation must keep fractions).
    Float,
    /// A boolean local.
    Bool,
    /// An `Option<String>` local (e.g. `let s = order.a?.b`) — the result of
    /// an optional-chained member access. Truthiness: `as_deref().map_or(...)`.
    OptStr,
    /// An `Option<i64>` local.
    OptNum,
    /// An `Option<Vec<String>>` local — a JSDoc `string[]` route param.
    /// `(x || []).includes(s)` reads it null-safely; `.length` maps to
    /// `as_ref().map_or(0, ...)`.
    OptStrArr,
    /// An `Option<Vec<Struct>>` local — a projection LIST leaf bound to a
    /// local (e.g. `const attr_list = order.attr_info?.attr_list || []`).
    /// Remember the source chain (root + encoded links) so:
    /// - `find`/`some`/`filter` know the element struct and field types
    ///   (member access inside the predicate re-runs the projection walk);
    /// - `.length` / truthiness behave exactly like OptStrArr.
    ///   identifier() maps it back to JsType::OptList for truthiness, and
    ///   the `|| []` fallback keeps the OptList type (translate_logical
    ///   arm).
    ///
    /// `owned` records whether the Rust local is a BARE `Vec<T>` rather than
    /// an `Option<Vec<T>>` — a `sort()` result local is owned
    /// (`routes/32.js` `const pushAiResultFailSorted = order.x.filter(..)
    /// .sort(..)`), so `.length` and `[i]` must not go through `.as_ref()`.
    OptStructList {
        root: String,
        path: Vec<String>,
        owned: bool,
    },
    /// A single list ELEMENT bound to a local — the result of
    /// `attr_list.find(item => item.attr_name === "副宽包")` (Option<elem>).
    /// Remembers the source chain of the receiver list so predicate-style
    /// member access (`fkbObj.attr_value`) resolves fields through the
    /// original projection walk: `local.as_ref().and_then(|x| x.attr_value
    /// .clone())` with the leaf type from the schema.
    StructElemOwned { root: String, path: Vec<String> },
    /// The bound parameter of a find/some/filter closure — `item` in
    /// `item.attr_name === "x"`. Inside the predicate the receiver is a
    /// REFERENCE into the list (auto-derefed by `.attr_name.clone()`), and
    /// the field access must stay a borrow so the closure keeps capturing
    /// by reference (Iterator::find/some closures cannot consume).
    ClosureElemRef { root: String, path: Vec<String> },
    /// The bound parameter of a find closure over a `Vec<String>` receiver
    /// (e.g. `(verifyCode || "").split(',').find(d => d === code)`) — the
    /// parameter is `&String` inside `iter().find(|d| ...)`, `*d == code`.
    ClosureStrElem,
    /// A `Vec<String>` local — from an array-literal declaration
    /// (`let arr = ["a", "b"]` with dynamic elements, or push-mutated).
    VecStr,
    /// A JS `Set<string>` local — `new Set()` / `new Set(src)`. Modeled as a
    /// deduped `Vec<String>`: `.add(x)` pushes only when absent, `.has(x)` is
    /// `contains`, `.size` is `len()`, and `[...s]` spreads the vec. The
    /// corpus only ever stores strings (order codes, city names).
    StrSet,
    /// A JS `Map<string, string>` local — `new Map()` + `.set(k, v)` /
    /// `.get(k)` / `.has(k)` / `.size`. Modeled as `Vec<(String, String)>`
    /// (insertion-ordered, unique keys via upsert).
    StrMap,
    /// A JS `Map<string, object>` local — `Vec<(String, serde_json::Value)>`
    /// (routes/49 lastOrderMap: values are JSON elements).
    JsonMap,
    /// The result of an `[inline_libraries]` `field_extract` call —
    /// synthesized as one `<var>_<local_suffix>` local per configured binding.
    /// Member access `<var>.<suffix>` maps to the corresponding local. `lib`
    /// is the `field_extract` entry's `js_name`, so the suffix table is read
    /// from the installed config rather than hard-coded here. `bound` is the
    /// subset of `local_suffix`es the translation actually emitted (a part
    /// whose member is never read in the file is skipped); the capture
    /// serializer consults it so it never names a missing local.
    Operator { lib: String, bound: Vec<String> },
    /// The `extra` parameter as a `serde_json::Value` local.
    /// `extra.xxx` maps to `extra.get("xxx").and_then(|v| v.as_str()).map(|s| s.to_string())`.
    Extra,
    /// A `serde_json::Value` local — from `await graphql(...)` / `await golang(...)`
    /// / `await java(...)` returns, or from JSDoc `{Object}` / custom-typed
    /// destructured params.  Member access `res.field` maps to
    /// `res.get("field").and_then(|v| v.as_str()).map(|s| s.to_string())`
    /// (string leaf) — same pattern as `VarKind::Extra` but on a named local.
    JsonValue,
    /// A `pair_split` call result — the var-decl handler splits it into one
    /// local per `[[host.call_mappings.parts]]` entry (`<name><suffix>`).
    /// `lib` is the mapping's JS name: member access resolves the JSON key
    /// against that entry's parts and redirects to the split local.
    SplitPair { lib: String },
    /// A local bound from a `pair_split` mapping's `literal_const` — copied
    /// from a module-level `const <name> = {...}`. The var-decl handler emits
    /// a `let <name>: &str = "<json>";` local; identifier references return
    /// the local name so the host call can pass it directly (already JSON
    /// text).
    JsonTextLocal,
    /// iter_callback callback parameter — a reference to one order card
    /// JSON object (e.g. `order["master"]`) held as `&serde_json::Value`.
    /// Inside the inlined for-loop body the parameter is bound to a local
    /// Rust identifier (the loop's `card` binding).  Member access
    /// `numberCard.field` (and `?.field`) maps to the same `.get("field")`
    /// chain as JsonValue, rooted at the recorded identifier; bare
    /// identifier truthiness (e.g. `if (numberCard?.x && ...)`) maps to
    /// `<id>.is_object()` (the loop only binds existing cards).
    CardJson,
    /// An OWNED-`serde_json::Value` sibling of [`VarKind::CardJson`]: the
    /// element local is a cloned/moved `Value` (a map callback that
    /// WRITES the element — `.iter().cloned().map(|mut x| ..)`; the
    /// thunk LIST combinator's `into_iter().map(|x| ..)`), not a `&Value`
    /// loop/closure binding. Every consumer treats it exactly like
    /// CardJson; only the chain builders differ — the root needs the
    /// real `g(&root, ..)` borrow (an owned `Value` does not auto-borrow
    /// at the `&Value` parameter, and the `&` there is no
    /// `needless_borrow`).
    CardJsonOwned,
    /// An `Option<serde_json::Value>` local — the result of
    /// `jsonArr.find(item => ...)` on a dynamic-JSON array (e.g.
    /// `pushAIValue.find(...)` where pushAIValue is a Value array). The
    /// value is a CLONED element of the source array. Member access
    /// `x.field` maps to `x.as_ref().and_then(|v| v.get("field"))...`
    /// (OptStr leaf); truthiness = is_some; `=== null`-style comparisons
    /// see the kept Value.
    JsonFindOpt,
    /// A `Vec<serde_json::Value>` local — the result of
    /// `jsonArr.filter(item => ...)` on a dynamic-JSON array. Supports
    /// `.length` (`v.len() as i64`), indexed access `v[0]` (cloned Value
    /// element), and re-running find/some on it.
    JsonVec,
    /// A JSON-chain leaf bound to a local (e.g. 83.js
    /// `const order83FirstOrder = queryResult.q?.[0]` — an array ELEMENT
    /// of a dynamic JSON chain). The Rust local is the OptStr string
    /// extraction, but the KEPT Value expression is recorded so later
    /// member accesses (`x?.myself?.code`) descend through the Value
    /// instead of the string. `keep` is the `Option<&Value>`-producing
    /// chain expr rooted at the local (identifier() maps back to OptStr
    /// for string uses — zero regression).
    JsonLeaf { keep: String },
    /// The counting receiver handed to a `[template_builder]` `clear_method`
    /// callback (`template.clearIf(clearFunc => ...)`). It has no Rust value
    /// of its own: its `clear_if_method` calls lower to "bump the enclosing
    /// counter, then the fragment", and the counter lives in the block the
    /// builder emits. The counter binding name is fixed
    /// (`__template_clear_count`); a nested `clear_method` re-declares it in
    /// its own block, which shadows — and that is exactly the JS scoping (an
    /// inner callback gets its own receiver and its own count).
    TemplateClear,
    /// Any other value — member access on it is unsupported (M1).
    /// (Route, NumArr, etc. — NOT serde_json::Value.)
    Opaque,
    /// A `Vec<Option<String>>` local — `map` over a projection struct list
    /// whose leaf is a nullable string (`order.accept_complete_values?.map
    /// (item => item.operate_type)`, routes/17.js). Only `.length` (and
    /// truthiness) is meaningful on it in the corpus: a JS `undefined`
    /// element has no Rust stand-in, so `map` must not invent one.
    VecOptStr,
    /// S2 gray-release typed entry binding: the destructured route param
    /// deserialized into a GENERATED struct (`Option<Ident>`). Member access
    /// is a direct field read — `extra.f` → `extra.as_ref().and_then(|x|
    /// x.f.clone())` — typed by the `[typed_entries]` spec's field table,
    /// never by the schema walk (the struct is an inference shape, not a
    /// GraphQL projection).
    TypedStruct { ident: String },
    /// P3-3b: an `Option<S_..>` local — the awaited result of a
    /// boundary-struct lib row (`address_resp = await getAddressByGPS(..)`).
    /// Member access is a direct typed field read through the boundary
    /// field tables (typing artifact, installed process-wide); truthiness
    /// is `is_some()` (JS null/undefined → falsy). Never Value-domain: no
    /// round-trip through to_value.
    BoundaryStruct { name: String },
    /// P3-3c: a generic transport payload parameter (`data: &P` where
    /// `P: Serialize`). The only supported consumer is `JSON.stringify`
    /// (serialize the parameter directly); every other sink fails closed.
    GenericSer,
    /// P3-3c-2: a transport-row payload local — an object-literal-constructed
    /// body local whose value passes as a flipped row's `data: &P` argument
    /// (`const params = {..}; await golang(name, params)`). The literal bound
    /// the artifact's own struct name (S_.., complete, `literal:object`
    /// evidence) EXACTLY — whole-literal construction, no completing writes,
    /// no builder — so the binding is the ownED struct value (not Option):
    /// the call passes `&x`, `JSON.stringify(x)` serializes through serde.
    /// Everything else at the row's payload slot fails closed with a
    /// classified error (subset/builders are the flip's iteration classes).
    PayloadStruct { name: String },
}

/// Lookup info for a function callable from the current route.
/// Populated from the SymbolTable: local helpers + resolved imports.
#[derive(Debug, Clone)]
pub struct FnLookupInfo {
    /// Module-unique snake name (e.g. `route164_route_warm_heart`).
    pub unique_name: String,
    /// Whether the function is async (needs `await`).
    pub is_async: bool,
    /// P5a: this function was Rust-translated with the unified helper
    /// signature `fn helper_<unique_name>(host, args)`. Call sites emit a
    /// direct same-tier call instead of resolving the helper by name through
    /// `Host::run_fn_dyn` (no engine, no by-name marshal beyond the single
    /// `Vec<serde_json::Value>`).
    pub rust_fn: Option<String>,
}

/// Lookup info for a const reference (local or imported).
#[derive(Debug, Clone)]
pub struct ConstLookupInfo {
    /// "num" (i64), "str" (String), "bool" (bool), "float" (f64)
    pub kind: String,
    /// Rust literal code, e.g. "86400000", "\"hello\"", "true"
    pub code: String,
}

/// Break/continue binding context for the innermost enclosing breakable
/// construct (L6). A C-style `for` desugars to a labeled loop with an inner
/// continue-block, so `break`/`continue` must route to labels instead of the
/// bare Rust statements (a bare `continue` would re-enter the continue-block
/// and skip the update expression — infinite loop). While/for-of loops push
/// a label-less `Loop`: `break`/`continue` stay bare and bind to the Rust
/// loop. A `Switch` ctx marks a JS switch boundary: `break` inside it binds
/// to the switch (unsupported in the Rust `match` shape — rejected), while
/// `continue` skips past it to the enclosing loop (JS semantics).
#[derive(Debug, Clone)]
pub enum Breakable {
    Loop {
        /// Label for `break` (`'__loop_N` without the quote), if the
        /// construct needs one (C-style for). None = bare `break;`.
        break_label: Option<String>,
        /// Label for `continue` (`'__cont_N` without the quote) — C-style
        /// for only (continue must run the update expression). None = bare
        /// `continue;`.
        continue_label: Option<String>,
        /// N22: the JS label on the loop (`outFor: for ...`) — a
        /// `continue outFor` / `break outFor` resolves against it and
        /// emits the Rust labeled form (`continue 'outFor;`). The Rust
        /// label IS the JS label text.
        js_label: Option<String>,
        /// N24: the generated Rust label on the loop ('__loop_N) for the
        /// label-less loop forms (for-of / while / for-in / do-while / the
        /// exec state loop). A `continue`/`break` inside a try must carry
        /// it: a bare form cannot diverge through the try's labeled block
        /// (`'__try_N: { .. }`, routes/118 continue-in-try). C-style for
        /// keeps its own break/continue labels.
        rust_label: Option<String>,
    },
    /// N21: the switch wraps its Rust `match` / if-chain in a labeled
    /// block `'__sw_N: { ... }`; a `break` nested inside a case body (JS
    /// breaks bind to the switch from any depth) lowers to
    /// `break '__sw_N;` — case-level breaks stay implicit arm exits.
    Switch { switch_label: String },
}

/// The yield type of an active VALUE-PRODUCING block-body capture
/// ([`RouteCtx::block_ret_capture`]): how every `return` inside the
/// captured body normalizes at its `break '<label>` emission. Both kinds
/// exist because the labeled block REPLACES the closure boundary the JS
/// `return` was bound to — every break value AND the block's fall-through
/// must share one type.
#[derive(Debug, Clone)]
pub enum BlockRetCapture {
    /// map/flatMap: every yield marshals to `serde_json::Value`; the
    /// fall-through break emits `Value::Null` (JS `undefined` element).
    Value(String),
    /// `template.list`: every yield owns into a `String` — the labeled
    /// block feeds `push_str`, so the fragment the JS callback returns at
    /// ANY point (an early `return` included) is the per-item piece of
    /// the join; the fall-through break emits `String::new()` (join turns
    /// `undefined` into the empty string).
    Str(String),
}

impl BlockRetCapture {
    /// The labeled-block name every `return` breaks to.
    pub fn label(&self) -> &str {
        match self {
            BlockRetCapture::Value(l) | BlockRetCapture::Str(l) => l,
        }
    }
}

/// Per-route translation context, carried through all statement/expr calls.
pub struct RouteCtx<'src> {
    /// e.g. "routes/51.js"
    pub rel_path: String,
    /// Original JS source (for span->text extraction).
    pub source: &'src str,
    /// Projection struct name for this route, if it has `const fields`.
    /// None means load() is absent (or projection not generated).
    pub projection_struct: Option<String>,
    /// The full GraphQL schema (M2 batch3): lets projection member chains
    /// resolve each link's field type (Int vs String vs sub-object) so the
    /// leaf JsType matches the generated projection struct field
    /// (`Option<i64>` vs `Option<String>`).
    pub schema: Option<&'src Schema>,
    /// The route's OWN projection tree (M2 batch4) — the fields the route
    /// actually selects in its `const fields`. Member chains rooted at the
    /// projection must stay inside this tree, otherwise the generated Rust
    /// references a field that does not exist on the projection struct and
    /// fails to compile (e.g. 19不执行退费.js reads `gzctpay_refund_values`
    /// while only projecting `status`). None = no fields decl (chains on
    /// the projection root are rejected elsewhere) or expansion failure.
    pub projection_tree: Option<Vec<crate::projection::ProjectionNode>>,
    /// S2 gray-release spec for THIS file's typed entry binding, when the
    /// config's `[typed_entries]` names this route. Carries the generated
    /// struct ident + the field table (JS field → Rust type) so member
    /// access on the binding is a direct typed read, never a schema walk.
    pub typed_entry: Option<crate::config::TypedEntrySpec>,
    /// Raw JSON text of the module-level constant a `pair_split` mapping
    /// names in its `literal_const` (a `const <name> = {...}`). The host call
    /// takes it as its first arg; inlining the compile-time literal lets the
    /// host build the same structure without a runtime JS object.
    pub literal_const_text: Option<String>,
    /// True while translating the body of an inlined array callback
    /// (forEach / iter_callback / for-of). A bare `return` inside such a
    /// callback continues the enclosing Rust loop (`continue;`).
    pub in_callback: Cell<bool>,
    /// Route-body pre-scan: names of `let X = []` declarations whose later
    /// `.push(...)` / `.map(...)` usage requires a `Vec<serde_json::Value>`
    /// local (JsonVec) instead of the default `Vec<String>` binding
    /// (160/附件上传/附件替换: `uploadFile`). Collected once before the
    /// body translation so `translate_var_decl` can bind the empty-array
    /// literal correctly.
    pub json_vec_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// L7-null: `let x = null` names later assigned an array — bind as
    /// `Vec<serde_json::Value>` instead of the `Option<String>` default.
    pub null_arr_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// B5d pass 8 borrow/use analysis — spans of for-of loops whose
    /// bare-identifier source is provably dead after the loop (the loop
    /// may MOVE it: `.into_iter()` instead of `.iter().cloned()`).
    /// Populated per function body by `install_body_hints` + the lib path.
    pub for_of_consume: std::cell::RefCell<std::collections::HashSet<(u32, u32)>>,
    /// B5d pass 8 borrow/use analysis — flat per-name references
    /// `(start, in_closure)` powering `ident_dead_after` at move-sensitive
    /// to_value sinks. A closure reference keeps the binding alive
    /// regardless of span order.
    pub ident_ref_spans: std::cell::RefCell<
        std::collections::HashMap<String, Vec<crate::rust_translator::stmt::RefSite>>,
    >,
    /// UNIQUE rust spellings per JS binding name, populated per function
    /// body by `install_body_hints` (see `scan_rust_spelling`). Two DIFFERENT
    /// JS names can normalize to the same snake_case spelling
    /// (`stayTime` + `stay_time`, routes/201) — the later declaration gets a
    /// `_2`/`_3` suffix so the emitted bindings stay distinct and each JS
    /// reference resolves to the binding it named (scope lookup stays by JS
    /// name; `rust_name` maps it to the emitted spelling).
    pub rust_spelling: std::cell::RefCell<std::collections::HashMap<String, String>>,
    /// JS names the body (or any nested fn inside it) ASSIGNS TO — plain and
    /// compound assignment, `x++`, member writes rooted at the name, and
    /// in-place container methods (`push`/`sort`/`add`/`set`/...). A binding
    /// whose name is here emits `let mut`; every other JS `let`/`var` emits
    /// a plain `let` (kills the generated tree's `unused_mut` warnings).
    /// Populated per function body by `install_body_hints` + the lib path,
    /// next to the other per-body scans.
    pub mut_targets: std::cell::RefCell<std::collections::HashSet<String>>,
    /// Span-keyed write layers, one per function scope (stack): the BOTTOM is
    /// the entry body, each nested/helper install pushes its own fn's writes.
    /// A decl asks "write after me?" over the WHOLE STACK — sibling fn scopes
    /// are already popped+merged into their parent, so a same-named write in
    /// a SIBLING fn never leaks into this fn's decision (workbench531 has
    /// `resp`/`address_id` re-declared in many nested fns; a flat table
    /// over-mutes every scope). Merging on pop keeps capture-write
    /// propagation: a nested fn's write to a captured outer binding reaches
    /// the outer decl's layer.
    /// Span-keyed write layers, one per function scope (stack): the BOTTOM is
    /// the entry body, each nested/helper install pushes its own fn's writes.
    /// A decl asks "write after me?" over the WHOLE STACK — sibling fn scopes
    /// are already popped+merged into their parent, so a same-named write in
    /// a SIBLING fn never leaks into this fn's decision (workbench531 has
    /// `resp`/`address_id` re-declared in many nested fns; a flat table
    /// over-mutes every scope). Merging on pop keeps capture-write
    /// propagation: a nested fn's write to a captured outer binding reaches
    /// the outer decl's layer.
    pub mut_target_spans: std::cell::RefCell<Vec<crate::rust_translator::env::MutSpanLayer>>,
    /// Function lookup table for by-name helper dispatch: maps JS function
    /// names visible in this file (local helpers + imported bindings) to
    /// their symbol-table unique names. Populated from the SymbolTable in
    /// `translate_program` before body translation begins.
    pub fn_lookup: HashMap<String, FnLookupInfo>,
    /// Const lookup table: maps const names visible in this file (local
    /// + imported) to their literal values for inline substitution.
    pub const_lookup: HashMap<String, ConstLookupInfo>,
    /// P5a: this RouteCtx is translating a non-entry helper function.
    /// `return x` then wraps `x` as `serde_json::Value` (helper return type)
    /// rather than the entry's `return Ok(Route::...)`.
    pub in_helper: Cell<bool>,
    /// M3 emission switch: hoisted helper fns carry `Result<.., JsError>`
    /// when true. The ENTRY signature is decided by the caller (route/func/
    /// lib wrappers); this flag only feeds the hoisted-fn template inside
    /// nested_fn.rs.
    pub js_error_channel: Cell<bool>,
    /// Lib layer (B1): this RouteCtx is translating a top-level fn of a
    /// `[corpus] lib_files` source into `gen/js/<module>.rs`. The Rust
    /// signature is FIXED by the fn's `sig` (the corpus_lib contract), so
    /// three things differ from the helper path: params bind from their
    /// declared Rust types instead of `args`, `JSON.stringify(p)` on a
    /// text-carried param is the param itself, and a JSON member leaf renders
    /// non-string scalars instead of collapsing to `None`.
    pub in_lib: Cell<bool>,
    /// N20: whether the lib fn being translated is ASYNC. A SYNC lib fn
    /// body cannot host `.await` — a by-name `run_fn_dyn` dispatch (the
    /// untranslated-callee path) must fail-closed there instead of emitting
    /// E0728 code (getDeliveryResult -> convertTimeFormat, logistics.js).
    /// `true` everywhere outside a lib fn (routes/helpers are async).
    pub lib_is_async: Cell<bool>,
    /// Lib layer: the DECLARED return kind. Every JS `return` lowers to
    /// `Ok(<expr converted to this kind>)` — see [`LibRetKind`]. `None`
    /// everywhere outside a lib fn. RefCell (not Cell): the P3-3a
    /// `Struct { name }` variant carries a String.
    pub lib_ret: std::cell::RefCell<Option<LibRetKind>>,
    /// P3-3a: the declared boundary-return struct's FIELD TABLE — key →
    /// full artifact ty string (e.g. `province` → `Option<String>`). Set
    /// exactly when [`Self::lib_ret`] is `Struct { .. }`; consulted by the
    /// object-literal arm so a `return {..}` emits the struct literal
    /// DIRECTLY (field values typed-extracted per the table) instead of
    /// building a `Value` and re-parsing it at the boundary (the B-plan:
    /// construct-once-typed, no Value round-trip).
    pub lib_ret_struct_fields:
        std::cell::RefCell<Option<std::collections::BTreeMap<String, String>>>,
    /// Set while translating the `return <expr>` of a lib fn whose declared
    /// kind is [`LibRetKind::Json`]: member chains must keep the leaf as an
    /// owned `serde_json::Value` (`j(..)`, type Json) instead of the default
    /// string-leaf extraction (`ut(..)`, OptStr) — the default would
    /// stringify a JSON object at the boundary (`qrySignBySeq`).
    pub lib_ret_wants_value: Cell<bool>,
    /// `false` when the declared lib return type is NOT `Result<T, String>`:
    /// `return` statements and the implicit-return tail must NOT wrap the
    /// value in `Ok(..)` (the corpus_lib signature is a plain type).
    pub lib_ret_wrapped: Cell<bool>,
    /// N23c: lib params whose declared Rust type is `&serde_json::Value`.
    /// The binding is BORROWED (mutation write-through matches JS object
    /// reference semantics — removeEmptyInPlace), so `return <param>` must
    /// clone (the declared return is an owned `Value`).
    pub lib_borrowed_json: std::cell::RefCell<Vec<String>>,
    /// Lib layer: param name -> the Rust literal that stands for "this
    /// optional argument was not passed" (from the row's `absent_sentinels`).
    ///
    /// The preserved signature may declare a NON-nullable type for a JS
    /// parameter that is optional (`seconds: i64` for `seconds = null`), so
    /// `seconds !== null` has no structural answer — `i64` is never null,
    /// which lowers to `!(false)` and silently kills the other branch. The
    /// corpus declares the sentinel; `translate_binary` then lowers the test
    /// to `seconds != 0`. Empty everywhere outside a lib fn, so the generic
    /// null comparison is untouched elsewhere.
    pub lib_sentinels: std::cell::RefCell<std::collections::HashMap<String, String>>,
    /// True when translating a **func/** entry (`main(req)`): the generated
    /// handler takes `req: &str` (JSON) and returns
    /// `Result<serde_json::Value, String>` instead of Route. Affects param
    /// binding (single JSON param) and return lowering (`Ok(json)`).
    pub is_func_entry: Cell<bool>,
    /// B5b: the statement being translated is the fn body's LAST
    /// meaningful statement AND a `return` — the value becomes the fn's
    /// TAIL expression (the `return` keyword and trailing `;` drop, the
    /// implicit-return fallback tail is not emitted — clippy
    /// needless_return / unreachable_expression on the generated output).
    /// Only the plain (non-capture, non-thunk) return paths honor it.
    pub tail_expr_ret: Cell<bool>,
    /// Active try-block labels (innermost last), e.g. `__try_0`. A `throw`
    /// inside a try emits `break '<label> Err(payload)` instead of
    /// `return Err(...)` so the catch intercepts it, and every fallible
    /// call site converts its `?` to the same break (JS semantics: an
    /// error from a host call or helper is caught by the enclosing try).
    pub try_labels: std::cell::RefCell<Vec<String>>,
    /// Unique-label counter for try blocks within this fn.
    pub try_counter: Cell<usize>,
    /// N11b: active try-with-finally RETURN capture — `Some((temp, label))`.
    /// A `return <expr>` inside the try body of such a statement assigns the
    /// value to `temp` and breaks `label` instead of returning from the fn,
    /// so the emitted finalizer still runs first.
    pub try_ret_capture: std::cell::RefCell<Option<(String, String)>>,
    /// N12: locals whose elements are BOXED FUTURES (`Promise.all` lists):
    /// `const updatePromises = []` filled by `updatePromises.push(call)`
    /// and joined by `await Promise.all(updatePromises)`. The declarator,
    /// the push and the `Promise.all` lowering all key off this set.
    pub future_list_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N23: locals whose JSON member chains are sorted IN PLACE by a
    /// statement-position `<chain>?.sort(cmp)` — the decl must emit
    /// `let mut` even for a JS `const` (the `gm` mut chain borrows it).
    pub json_sort_roots: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N23f: alias locals safe to bind as an OWNED JSON deep copy —
    /// `let x = <root>.<path>` where the root is never referenced after the
    /// declaration (document order; nested fns and assignment targets count
    /// as references). Every downstream read goes through the alias (the
    /// root is dead), so a write-through forEach receiver through the alias
    /// (`once?.attr_list`) mutates the COPY — observably identical to the JS
    /// shared-object semantics because the only reader owns the copy.
    pub alias_copy_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N24: regex exec state machine (routes/118 `extractSpans`) —
    /// program-level pre-scan, collected before any body translates:
    /// - `regex_exec_receivers`: identifiers used as `.exec()` receivers.
    ///   Each is (or binds) a `g`-flagged regex literal whose JS `lastIndex`
    ///   cursor is a mutable local — its declaration emits an accompanied
    ///   `let mut <name>__li: i64 = 0;` and `X.lastIndex` reads/writes map
    ///   to that cursor.
    /// - `regex_exec_targets`: assignment targets of `<x> = <re>.exec(..)`.
    ///   The exec result array carries the JS state in two trailing slots
    ///   (index, lastIndex), so `x.index` reads lower to the `len-2` slot.
    /// - `regex_global_locals`: g-flagged regex-literal bindings. A
    ///   `s.match(x)` whose pattern is one of these (or a literal with `g`)
    ///   is the whole-match form (`match_all`), not first-captures.
    pub regex_exec_receivers: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N42: receivers whose FIRST `<x>.lastIndex` occurrence is a WRITE —
    /// their cursor emits a bare `let mut x_li: i64;` (no dead `= 0`).
    pub regex_li_write_first: std::cell::RefCell<std::collections::HashSet<String>>,
    pub regex_exec_targets: std::cell::RefCell<std::collections::HashSet<String>>,
    pub regex_global_locals: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N24: active throw-propagation context for a capture-mode map/flatMap
    /// callback (`routes/118`: `if (!val.p_content) { throw ... }` inside a
    /// `list.map(val => { ... })`). `Some((err_local, blk_label, try_depth))`
    /// while translating such a callback body: a `throw` outside any try
    /// that is itself INSIDE the callback (try_depth guards that — an inner
    /// try intercepts first) writes `*err_local = Some(text)` and breaks
    /// `blk_label` (the element block yields Null), and the map expression
    /// is wrapped so a set err becomes `Err(..)` at the call site — JS
    /// throw semantics through `map` without a `Result`-typed closure.
    pub map_err_ctx: std::cell::RefCell<Option<(String, String, usize)>>,
    /// N24: err locals that received (or may have received) a write — a
    /// `throw` in the callback, or an inner map's wrapper propagating into
    /// THIS map's err. A map expression whose err local is in this set gets
    /// the `let mut .. / if let Some(e) = ..` wrapper; unwritten locals must
    /// NOT be wrapped (an unwritten `mut` local trips `unused_mut` under
    /// `-D warnings`).
    pub map_err_written: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N25: identifiers that receive a JS Date SETTER call
    /// (`date.setFullYear(..)` family). The lowering reassigns the receiver
    /// place (`(date = jsrt::date::set(..))` — JS setters mutate), so the
    /// declaration must emit `let mut` even for a JS `const`-shaped binding.
    pub date_set_roots: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N28: the enclosing fn's parameter names. The `eval` lowering
    /// snapshots them into the host sandbox but never RESTORES them (they
    /// are `&str`/borrowed bindings in the generated Rust; the corpus's
    /// dynamic scripts only read them).
    pub param_names: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N28: names of top-level `let` declarators that appear BEFORE an
    /// awaited `eval(..)` in the same fn — the eval lowering restores them
    /// from the host-returned sandbox, so they need `let mut` even though
    /// the JS source never statically reassigns them.
    pub eval_mut_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N12: set while translating a push argument into a future list —
    /// async helper/lib calls emit the bare FUTURE (no `.await?`), so the
    /// error surfaces at the `join_all` collection instead.
    pub future_position: std::cell::Cell<bool>,
    /// L6: stack of enclosing breakable constructs (innermost last). Loops
    /// and switches push an entry; `break` binds to the innermost entry,
    /// `continue` skips Switch entries to the innermost Loop.
    pub loop_stack: std::cell::RefCell<Vec<Breakable>>,
    /// Unique-label counter for C-style for loops within this fn.
    pub loop_counter: Cell<usize>,
    /// L6: continue-labels that were actually targeted (`break '__cont_N`
    /// emitted) while translating a C-style for body. The for translator
    /// consults this after translating the body: no continue -> the inner
    /// continue-block loop is OMITTED (an always-diverging inner loop would
    /// trip clippy::never_loop and never run the update expression).
    pub continue_labels: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N22: the JS label set by an enclosing `LabeledStatement` whose body
    /// is a loop — the next loop translator takes it as its `js_label`.
    pub pending_loop_label: std::cell::RefCell<Option<String>>,
    /// N22b: active VALUE-PRODUCING block-body capture (see
    /// [`BlockRetCapture`]). While set, a `return <expr>` inside the arrow
    /// block emits `break '<label> <value>;` — the labeled block IS the
    /// element expression (a Rust `return` would jump out of the map
    /// closure and skip the element wrapping). Predicates do not set this:
    /// their block returns are the closure's own bool returns.
    pub block_ret_capture: std::cell::RefCell<Option<BlockRetCapture>>,
    /// Raised by the `template.list` lowering right before it translates a
    /// callback whose JS body has an EARLY `return`: the body block is
    /// inlined into a `push_str` argument (NOT a closure), so a Rust
    /// `return` would jump out of the whole accumulator closure — dropping
    /// the join and every later item (create_make_input gift/terminal
    /// fragments). `translate_callback_block` consumes this flag and
    /// installs the String-typed capture ([`BlockRetCapture::Str`]).
    pub block_str_capture_pending: std::cell::Cell<bool>,
    /// L7: names declared `let x;` (no init) whose every later assignment is
    /// a numeric literal (`let ageRequired; ageRequired = 18;` — age_16).
    /// Such vars bind as `let mut x: i64 = 0` (Num) instead of the default
    /// Option<String>, so downstream Num arithmetic (`+`, setFullYear args)
    /// stays numeric instead of being stringified by the L3 concat path.
    pub num_var_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// P7 definite-assignment: bare-declared names (`let x;`) whose every
    /// read is dominated by a write (sound flow analysis,
    /// `stmt::definite_init`). These emit WITHOUT the synthesized default
    /// — the JS's first real write initializes them and the
    /// `unused_assignments` warning on the synthesized value disappears (the
    /// default was never observable). The value is the rustc-grade mut
    /// verdict: `true` emits `let mut x: T;` (a re-write / `&mut` hand-off
    /// was proven), `false` emits a plain `let x: T;` (every path
    /// initializes exactly once — `mut` there draws `unused_mut`).
    pub definite_init_ok: std::cell::RefCell<std::collections::HashMap<String, bool>>,
    /// N49: 死合成初值的支配性证明（见 `definite_init::dead_init_decls`）——
    /// JS `let x = <literal>` 的初值在每个读到它的路径上已被覆盖；`decl.rs`
    /// 据此把 `let (mut) x: T = <literal>;` 收紧为 `let (mut) x: T;`
    /// （消 clippy unused_assignments）。值为 mut 结论（同 definite_init_ok）。
    pub dead_init_decls: std::cell::RefCell<std::collections::HashMap<String, bool>>,
    /// N48a-2: 带 divorceable 初值、且首个真实使用即 fold 锚点的声明（见
    /// `definite_init::foldable_init_decls`）——`try_merge_late_init` 把这类
    /// 声明当裸声明处理：剥掉死初值后与锚点合成 `let x = if/movedown`。
    /// 值为 mut 结论（同 dead_init_decls）。
    pub fold_init_decls: std::cell::RefCell<std::collections::HashMap<String, bool>>,
    /// Names declared `let x;` (no init) whose later assignment is an
    /// `await <json-host-call>` (`let resp; try { resp = await golang(...) }`
    /// — 116/117/84/159). Such vars hold a serde_json::Value at runtime;
    /// binding them as JsonValue lets `resp.field` walk the JSON instead of
    /// failing as an Option<String> local.
    pub json_var_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// P3-3b: locals whose initializer or later `=` assignment is an
    /// `await <boundary-struct row call>` (`address_resp = await
    /// getAddressByGPS(..)`). Maps the JS name to the boundary struct name —
    /// the binding is `Option<S_..>` (VarKind::BoundaryStruct), not a
    /// Value slot, so the await result never round-trips through
    /// to_value. A name hit by two DIFFERENT rows is dropped (the Value
    /// demotion of json_var_hints stays correct for it).
    pub boundary_var_hints: std::cell::RefCell<std::collections::HashMap<String, String>>,
    /// P3-3c-2: the artifact-side owner name of the body being translated
    /// (`""` when unknown — single-file mode). Set by `install_body_hints`
    /// from the entry/helper/nested tier's own unique name; the per-site R
    /// evidence for transport rows (`x = await golang(..)`) keys on it.
    pub owner_fn: std::cell::RefCell<String>,
    /// P3-3c-2: `(owner, js var)` -> R struct name — transport-row awaits
    /// whose `(owner, var)` local has `await:<row js name>` evidence in the
    /// typing artifact. Precedence at decl time: `boundary_var_hints` (S
    /// rows, name-keyed) first, then this. A var hit by two different
    /// transport rows stays out (multi-source — the flip's bridge decides).
    pub transport_var_hints:
        std::cell::RefCell<std::collections::HashMap<(String, String), String>>,
    /// P3-3c-2: `(owner, call span start)` -> JS var name — every
    /// transport-row await call site that BINDS a var (declarator or
    /// `=`), so the emitter side resolves the target var by its own span
    /// once the row flips (the turbofish R consults the artifact through
    /// it).
    pub transport_call_sites: std::cell::RefCell<std::collections::HashMap<(String, u32), String>>,
    /// P3-3c-2: `(owner, call span start)` of statement-position
    /// transport awaits (`await golang(..);` — value discarded). The
    /// pre-registered R = {} class (W-discarded): the arm answers the
    /// shared empty struct, never an evidence lookup.
    pub transport_discarded: std::cell::RefCell<std::collections::HashSet<(String, u32)>>,
    /// P3-3c-2 (ident payloads): `(owner, js var)` -> row js name — every
    /// local that passes as a flipped transport row's payload slot
    /// (`await golang(name, params)`). A trigger ONLY: the decl path and the
    /// emitter arm resolve the construction evidence (artifact local +
    /// complete struct + whole-literal coverage) and fail closed with a
    /// classified error when the construction is not claimable.
    pub transport_payload_hints:
        std::cell::RefCell<std::collections::HashMap<(String, String), String>>,
    /// P3-3c-2 (multi-literal payloads): per-BINDING view struct name -> the
    /// merged `(owner, var)` artifact struct it is a view of. Written by the
    /// decl path when the whole-literal claim fails coverage because the
    /// artifact struct is the UNION of several block-scoped bindings
    /// (routes/531: two branches' `params` literals feeding two DIFFERENT
    /// endpoints); the emitter's ident-payload arm cross-checks the binding
    /// against the origin through it.
    pub payload_site_views: std::cell::RefCell<std::collections::HashMap<String, String>>,
    /// P3-3c-2 (completing writes): `(owner, js var)` -> the static keys
    /// written onto the payload local after its declaration. The view
    /// types these fields Option-wrapped (a conditional write may never
    /// land); the write statements lower into struct field writes.
    pub payload_completions: std::cell::RefCell<
        std::collections::HashMap<(String, String), std::collections::BTreeSet<String>>,
    >,
    /// P1.5: locals that are later indexed with a RUNTIME key
    /// (`file_map[file_name]` — 数据暂存.js). An `extra.a.b` chain
    /// initializer binds plain OptStr (the Extra arm extracts the string
    /// leaf without a kept Value), so the later dynamic index has no path
    /// (`member_on_non_projection_local`). Names in this set bind through
    /// the JsonLeaf mechanism (string extraction + recorded kept-Value
    /// chain) when the initializer is an `extra.*` member chain.
    pub json_index_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// P1.11: locals that are later written THROUGH a member key
    /// (`annex["下单参数"] = x` / `distributionInfo["GPS坐标"] = y`). A
    /// `const alias = obj["k"]` initializer otherwise binds the string-leaf
    /// extraction, which has no setter — the write reports
    /// `assign_member_root_kind`. Names in this set bind an owned
    /// `serde_json::Value` (the cloned sub-value), which the JSON-chain
    /// assignment path accepts as a root.
    pub member_write_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// P2 hook #8: locals declared from an array literal whose elements are
    /// not all coercible to `String` (a numeric plus a string, a nested
    /// object, a `Value`-typed element). The literal must bind
    /// `Vec<serde_json::Value>` instead of `Vec<String>`, or the elements
    /// that are not strings fail to unify. Without the hint the declarator
    /// sees only the element type mismatch and reports `array_element_type`
    /// even though a JSON vector is exactly what the JS array is.
    pub json_arr_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N21: names the body treats as a dynamic JSON ARRAY container even
    /// though their declaration reads a single JSON link (`let todayDaily =
    /// resp?.entity_eq` then `todayDaily = []; todayDaily.push({...})`,
    /// routes/182). The default single-link read extracts a string leaf
    /// (OptStr); for these names the read must keep the whole Value so the
    /// array ops compile. Only `.push(...)` / `x = [...]` trigger the hint —
    /// both are impossible on the string-leaf shape, so no file that already
    /// translates is affected.
    pub json_slot_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// N20: `new Map()` locals whose `.set(k, v)` stores a JSON VALUE (not a
    /// string) — bound as `Vec<(String, serde_json::Value)>` (routes/49
    /// lastOrderMap). The default Map binding is `Vec<(String, String)>`.
    pub json_map_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// P1.15: names declared `let x = <numeric literal>` whose every later
    /// assignment in the fn body is a string-producing conversion
    /// (`x = ((out / all) * 100).toFixed(2)` —
    /// func/control_agent_in_province.js `sendMsg`). JS is dynamically typed:
    /// the slot holds a String from that assignment on, and the corpus only
    /// interpolates it afterwards. Binding the local `f64`/`i64` from the
    /// initializer makes the assignment fail to type-check, so these bind
    /// `String` with the numeric literal stringified (`String(0.0)` is "0",
    /// which is `(0.0).to_string()`).
    pub str_var_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// R1: names declared `let x = 0` whose later compound assignment
    /// accumulates a FLOAT (`total += parseFloat(fee)` — 2 sites in the
    /// corpus). Bind them `f64` from the start: an i64 slot rejects the
    /// assignment (`assign_add_type`) and truncating the fee would break
    /// the two-decimal comparison that follows.
    pub float_var_hints: std::cell::RefCell<std::collections::HashSet<String>>,
    /// P1.8: module-level `const <name> = new <ctor>()` bindings where
    /// `<ctor>` is the configured `[template_builder]` class (`const
    /// template = new TemplateFunc()`). Maps the JS local name to the
    /// constructor name; a reference to such a local carries no Rust value —
    /// it only marks the receiver of a builder method call, which
    /// `translate_method_call` lowers inline.
    pub template_vars: std::cell::RefCell<std::collections::HashMap<String, String>>,
    /// P1.13: names of every `function NAME(...)` declared **in this file**
    /// (top level or nested). JS scoping gives a local declaration precedence
    /// over an imported/ambient binding of the same name, so the host-call
    /// tables must not claim these names: `routes/172.js` declares its own
    /// 4-arg `sendSMS` while `[host.awaited_calls]` has a 5-arg `send_sms`,
    /// and `routes/167.js` declares its own 2-arg `getTimeoutAndDelay` next
    /// to the 1-arg host entry. Without this guard the call is silently
    /// rewritten into the host implementation — a wrong function AND (for
    /// these two) an arity error.
    pub local_fn_names: std::collections::HashSet<String>,
    /// N19: thunk COMBINATOR table — JS local name -> the shape the
    /// combinator was recognised as. A combinator is a nested function whose
    /// body has the exact "call the thunk once, else empty string" shape
    /// (`tempFuncIf` / `tempFuncList` in routes/178.js and routes/54.js);
    /// its function VALUE never escapes, so the call site can fold it into
    /// an `if` / `map` block (see the remaining-translation plan §3.1,
    /// private corpus repo archive). Populated while hoisting nested fns; read at
    /// the call site.
    pub thunk_combinators: std::cell::RefCell<std::collections::HashMap<String, ThunkKind>>,
    /// N23g: the rust name of the nested fn WHOSE BODY is being translated
    /// right now. A self-recursive nested fn (`removeEmpty` calling itself,
    /// routes/91) recurses through `async fn` — legal Rust only when every
    /// self-call boxes its future (`Box::pin(f(..)).await`, E0733). The
    /// call sites (`emit_nested_call`, the fn-reference `map` arm) compare
    /// the callee against this and box the self-call.
    pub current_nested_fn: std::cell::RefCell<Option<String>>,
    /// N23b: await-THUNK table — JS local name -> the registered shape. An
    /// await-thunk is an async nested fn whose LAST parameter is invoked
    /// exactly once, as `return await <cb>()`, and which is called with an
    /// async no-arg arrow in that position (`tryLock(.., func)` in
    /// routes/46.js). An async callback value cannot ride the helper
    /// `args: Vec<Value>` marshalling contract, so the call site EXPANDS the
    /// thunk's body inline with the callback body replacing the single
    /// `return await cb()` — the callback's and the thunk's own `return`s
    /// become the enclosing function's returns, and a surrounding
    /// try/finally keeps running its finalizer (JS semantics preserved).
    /// Populated while hoisting nested fns; read at the call site.
    pub thunk_awaits: std::cell::RefCell<std::collections::HashMap<String, AwaitThunk<'src>>>,
    /// N23b: the Rust type of the value captured by the innermost active
    /// try-with-finally return capture. The capture temp was hardwired
    /// `Option<serde_json::Value>` (the only corpus shape — func-layer
    /// create_zdOrder); routes/46 returns `Route` from its try body, so the
    /// capture branch records the type while the body is translated and the
    /// temp declaration reads it afterwards.
    pub try_ret_type: std::cell::RefCell<Option<&'static str>>,
    /// N23b: the await-thunk callback frame while a thunk body is being
    /// expanded at a call site — `(cb_param, pre-translated cb body)`. A
    /// `return await <cb_param>();` ANYWHERE in the expansion (the thunk's
    /// own top level or inside its if/else arms — routes/46.js L451) is
    /// replaced by the callback body's PRE-TRANSLATED statements (text is
    /// depth-independent: the `return`s stay function-level). `None`
    /// outside an expansion.
    pub thunk_cb_expanding: std::cell::RefCell<Option<(String, String)>>,
    /// True while translating the body of an inline arrow predicate
    /// (`arr.some(x => { ...; return cond; })`). A predicate block lowers to
    /// a Rust closure block whose value is a `bool`, so `return <expr>`
    /// emits the bare expression instead of the helper's
    /// `return Ok(<json>)` wrapping.
    pub in_predicate: Cell<bool>,
    /// Stacked frames of hoisted nested-fn bindings (see
    /// [`crate::rust_translator::nested_fn`]). A call to a name in the
    /// innermost frame emits a direct `helper_<name>(host, vec![...])` with
    /// the entry's free variables appended after the JS arguments.
    pub nested_scopes: std::cell::RefCell<Vec<HashMap<String, NestedBinding>>>,
    /// Capturing helpers: unique_name -> free variables (name + marshal kind)
    /// the helper receives as TRAILING `args` entries. Populated by the
    /// pipeline's helper pass; every call site (entry or sibling helper)
    /// appends the captured values after the JS arguments — the same
    /// trailing-args contract as [`NestedBinding`], but across top-level fns.
    pub helper_captures: std::collections::HashMap<String, Vec<(String, FreeKind)>>,
    /// Batch3 write-through: unique_name -> indexes (JS param order) of the
    /// params a translated helper MUTATES through a member write. JS passes
    /// objects by reference, so `preAddXxx(orderData)` updates the caller's
    /// object in place; the translated helper receives an `args.pop()` clone,
    /// and without a write-back every in-body mutation is lost. Helpers on
    /// this list return `[js_ret, wb0, wb1, ..]` (mutated params in list
    /// order), and their call sites unwrap the array and assign the slots
    /// back. Populated by the pipeline's pre-translation scan.
    pub helper_writebacks: std::collections::HashMap<String, Vec<usize>>,
    /// While a write-through helper's body is translated, the emit names of
    /// its write-back params — every fn-level `return` and the implicit
    /// `Ok(Null)` tail wrap the value into
    /// `Value::Array(vec![ret, wb0.clone(), ..])`. Set/cleared by the two
    /// helper emitters (mod.rs P5a and nested_fn.rs emit_one).
    pub writeback_suffix: std::cell::RefCell<Option<Vec<String>>>,
    /// N48-2c dead-slot suppression: `(JS name, call span start)` of
    /// write-back assignments whose target binding is provably dead after
    /// the call (`ident_dead_after` over the CALLER's own body refs). JS
    /// never observes the mutation there, so the emitter drops the load
    /// (no unused_assignments) and the mut scan skips the mark (no
    /// unused_mut) — both sides consult THIS set, so they can never
    /// disagree. Filled by `scan_writeback_call_roots` (install time).
    pub wb_dead_slots: std::cell::RefCell<std::collections::HashSet<(String, u32)>>,
    /// N48-2c try-finally strip: the identifier names each ENCLOSING
    /// `finally` block references. A `return <call>` inside
    /// try-with-finally lowers to a capture-temp + `break` — code after the
    /// try never runs, so write-back loads on the captured value are dead
    /// UNLESS a finalizer can still read the restored binding. Pushed/popped
    /// by `translate_try_finally` around the body translation.
    pub finally_ref_names: std::cell::RefCell<Vec<std::collections::HashSet<String>>>,
    /// Batch3.5 alias write-back: alias rust name -> (source rust name,
    /// index/key expression code, key kind). A `const item = list[i]` whose
    /// body WRITES the alias is a JS reference alias — the translated decl
    /// clones the element, so every member write would vanish. The write
    /// emitters append `list[i] = item.clone();` after each alias write so
    /// the source slot sees the mutation (JS in-place semantics).
    pub alias_writebacks: std::cell::RefCell<HashMap<String, (String, String, AliasKeyKind)>>,
    /// Batch3.5 pre-registration: JS alias name -> JS source name, from the
    /// body pre-scan. The decl emitter consults this when the alias's
    /// computed-member initializer is bound (scope is live there) and
    /// registers the concrete write-back into [`Self::alias_writebacks`].
    pub alias_write_pairs: std::cell::RefCell<HashMap<String, String>>,
    /// L2: the targeted relaxation switches, read ONLY by the five
    /// `unsupported` sites. All `false` outside an
    /// L2 retry; [`crate::rust_translator::defer::resolve_expr_owned`] flips
    /// them to `all()` for the retry and restores them on failure.
    pub l2: Cell<crate::rust_translator::defer::L2Flags>,
    /// N23c: module-level `class X extends Error` shapes — class name ->
    /// constructor parameter names. The error channel is
    /// `Err(String) -> catch from_str -> Value`, so a `throw new X(..)`
    /// collapses to a tagged JSON object (`{"__err_type":"X", <param>:
    /// <arg>..}`) and `e instanceof X` checks the tag (create_order's
    /// OrderHistoryError is the only corpus shape).
    pub error_classes: std::collections::HashMap<String, Vec<String>>,
    /// N38: JS default parameter values of this file's functions — JS name ->
    /// per-position default as a Rust `serde_json::Value` expression (None
    /// for a required param). A helper call site omitting trailing args must
    /// pass the DEFAULT, not JSON null (routes/164
    /// `findLatestByKeyword(list, keywords, timeKey = "at")` — a null
    /// placeholder misaligns every trailing `args.pop()`).
    pub helper_defaults: std::cell::RefCell<std::collections::HashMap<String, Vec<Option<String>>>>,
    /// Deferral tier configuration (L2/L3 switches).
    pub defer: crate::rust_translator::defer::DeferCtx,
}

/// The recognised shape of a thunk COMBINATOR (N19).
///
/// `If` is the "conditional fragment" shape — `if (p0) { return p1(); }
/// return "";` — and `List` is its array sibling — `if (a &&
/// Array.isArray(a)) { return a.map((i, x) => c(i, x)).join(''); } return
/// "";`. Both are recognised by BODY SHAPE, never by name (routes/178.js
/// and routes/54.js spell the parameters differently).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThunkKind {
    /// `tempFuncIf(is, script)` — keep the thunk's fragment when the
    /// condition holds, else the empty string.
    If,
    /// `tempFuncList(arr, callback)` — concatenate the callback's fragment
    /// for every array element.
    List,
    /// N24: `loopReplace(text, regx, fn)` — repeat `replace(re, fn)` until
    /// the result stops changing (the fixed-point replace, routes/118). The
    /// call site folds into a `loop { replace_all; if unchanged break }`
    /// block with the callback body inlined; the thunk itself is never
    /// materialised (its regex/callback params have no `Value` spelling).
    FixReplace,
}

/// N23b — a registered await-THUNK (see `RouteCtx::thunk_awaits`).
#[derive(Debug, Clone)]
pub struct AwaitThunk<'src> {
    /// JS name of the nested fn (`tryLock`).
    pub js_name: String,
    /// JS parameter names in declaration order (the last is the callback).
    pub params: Vec<String>,
    /// The callback parameter name, invoked once as `return await cb()`.
    pub cb_param: String,
    /// The thunk's body — expanded at the call site with the callback body
    /// replacing the single `return await cb()` statement.
    pub body: &'src oxc::ast::ast::FunctionBody<'src>,
}

/// A hoisted nested function visible in the current scope.
#[derive(Debug, Clone)]
pub struct NestedBinding {
    /// Rust fn name of the hoisted helper (`helper_<module>_<parent>__<local>`).
    pub rust_name: String,
    /// JS-declared parameter count: omitted args are padded to this before
    /// the free vars are appended (JS undefined semantics).
    pub js_arity: usize,
    /// Free variables passed at every call site, in definition order (sorted).
    pub free: Vec<String>,
    /// Per-free-var marshalling shape (parallel to `free`): how the CALL SITE
    /// must convert its local into a `serde_json::Value`. Decided once at the
    /// definition site (the hoisted fn's own use-shape inference) so both
    /// sides agree even when the enclosing local's kind differs.
    pub free_kinds: Vec<FreeKind>,
    /// Batch3 write-through: JS param indexes this hoisted fn mutates through
    /// a member write (see [`RouteCtx::helper_writebacks`] for the top-level
    /// contract). The hoisted fn's returns carry the mutated params, and
    /// `emit_nested_call` unwraps them back into the caller's locals.
    pub writeback_params: Vec<usize>,
    /// N48-2c capture write-through: free-variable (capture) JS names whose
    /// contents this hoisted fn mutates through a member write (a direct
    /// `cap[k] = ..` or an alias `alias = cap[k]; alias[k] = ..`). The
    /// returns carry them AFTER the param write-backs (`[ret, wb_params..,
    /// wb_captures..]` — the definition-site emission order), and the call
    /// site assigns each slot back into the CALLER's same-named binding.
    /// JS reference semantics: the caller sees the mutation.
    pub writeback_captures: Vec<String>,
}

/// Marshalling shape of one captured free variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreeKind {
    Json,
    Num,
    Str,
}

/// Batch3.5 alias write-back: the key shape of the alias slot, deciding the
/// Rust index form of `source[..] = alias.clone()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasKeyKind {
    /// Numeric index (`list[i]`) — `source[(idx) as usize]`.
    Num,
    /// String key (`orderData[objectName]`) — `source[(idx).as_str()]`.
    Str,
}

/// The declared return kind of a lib-layer fn (B1).
///
/// The signature comes from the fn's `sig` in `js2rust.toml` and is part of
/// the corpus_lib contract, so the translated body must produce exactly that
/// type — it cannot answer `serde_json::Value` the way the P5a helper path
/// does. Each variant names a Rust type plus the JS→Rust conversion used at
/// every `return` site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibRetKind {
    /// `bool`
    Bool,
    /// `i64`
    Num,
    /// `f64`
    Float,
    /// `String`
    Str,
    /// `Option<String>`
    OptStr,
    /// `serde_json::Value`
    Json,
    /// `Vec<String>`
    VecStr,
    /// `serde_json::Map<String, serde_json::Value>`
    Map,
    /// `()` — a fire-and-forget lib fn (`saveErrorBill`).
    Unit,
    /// `Option<Vec<String>>` (P0-4b) — an optional string-list return:
    /// None for the JS `null`-paths, the typed list for the payload path
    /// (`sampleAIOfferList` — sampled offer codes or null; `?.length`
    /// consumers must distinguish "not sampled" from "sampled, empty").
    OptVecStr,
    /// `Option<i64>` (S2) — an optional number: the JSDoc `number|null`
    /// shape (`getAgeFromIDCard` — `return null` on the format guard,
    /// `return age` otherwise; create_order guards `age == null`).
    OptNum,
    /// `<route_struct>` — a route decision (`acceptFailHandler` /
    /// `crmRefund`). The Rust type is the project's `[route_struct]` name
    /// (see [`crate::host_table::route_struct_name`]); the constructor calls
    /// a JS body returns pass through untouched.
    Route,
    /// `Option<S_…>` / `S_…` (P3-3a) — a boundary-struct return. The body
    /// translates its `return {..}` object literal into a struct literal of
    /// exactly this type, field values extracted typed (see
    /// `lib_return_expr`); `return null` / falsy-exit paths lower to `None`
    /// (opt form). The struct definition comes from the boundary emitter
    /// (`boundary_emit`) — S rows of BOUNDARY_STATIC_PLAN.
    Struct { name: String },
    /// `Option<R>` (P3-3c) — a TRANSPORT return: the body passes a
    /// polling response value through and the caller-site monomorphization
    /// supplies `R` (the site's read-set projection struct). The value is
    /// deserialized at the tail (`serde_json::from_value::<R>`); a null
    /// pass-through reads `None` (the JS null/undefined exits). `generic`
    /// is the declared type-parameter name (`R`).
    Transport { generic: String },
}

impl LibRetKind {
    /// The `Ok(..)` payload a JS body falls off the end with. JS implicit
    /// `return undefined` is falsy/empty in every declared kind, so the
    /// type's zero value is the faithful lowering.
    pub fn default_value(self) -> String {
        match self {
            LibRetKind::Bool => "false".to_string(),
            LibRetKind::Num => "0".to_string(),
            LibRetKind::Float => "0.0".to_string(),
            LibRetKind::Str => "String::new()".to_string(),
            LibRetKind::OptStr => "None".to_string(),
            LibRetKind::Json => "serde_json::Value::Null".to_string(),
            LibRetKind::VecStr => "Vec::new()".to_string(),
            // JS implicit `undefined` in an optional-list slot is
            // not-sampled — None (NOT an empty list: `?.length` consumers
            // must distinguish the two, see the OptVecStr variant doc).
            LibRetKind::OptVecStr => "None".to_string(),
            // Same for an optional number: implicit undefined is absent.
            LibRetKind::OptNum => "None".to_string(),
            LibRetKind::Map => "serde_json::Map::new()".to_string(),
            LibRetKind::Unit => "()".to_string(),
            // Undefined as a route decision renders the empty-message ctor —
            // the same shape every JS `return newMsg(..)` produces.
            // `new_msg` takes `&str`.
            LibRetKind::Route => {
                format!("{}::new_msg(\"\")", crate::host_table::route_struct_name())
            }
            // JS implicit `undefined` / `return null` in a boundary-struct
            // slot is absent — None (the opt form's null-branch).
            LibRetKind::Struct { .. } => "None".to_string(),
            // A transport pass-through that falls off the end returns
            // undefined — the opt form's None (JS callers read it falsy).
            LibRetKind::Transport { .. } => "None".to_string(),
        }
    }
}

impl FreeKind {
    /// The shape a function's free variables cross the tier boundary in, when
    /// the fn's body never uses one meaningfully.
    ///
    /// `Json` is the widest shape: it goes through `serde_json::to_value`, so
    /// a struct, a `Vec<…>`, a `Set`, a `Map` or an `Option<…>` all survive.
    /// The narrower `Str`/`Num` shapes exist only because they let the caller
    /// skip serialization; defaulting to them would *hurt* a free variable
    /// whose real value is a struct, so "unknown" resolves to `Json`.
    pub const FALLBACK: FreeKind = FreeKind::Json;
}

/// One fn scope's span-keyed reassignment facts (see
/// `RouteCtx::mut_target_spans`): the writes, plus the same-name `let`/`const`
/// re-declaration positions that CLOSE a read-only instance's window.
#[derive(Default)]
pub struct MutSpanLayer {
    pub writes: std::collections::HashMap<String, Vec<u32>>,
    pub decls: std::collections::HashMap<String, Vec<u32>>,
    /// Per-FIELD writes on a pair-split variable's parts: the
    /// `x.<field>.push(..)` / `x.<field>.unshift(..)` lowering writes the
    /// EXTRACTED `<x><suffix>` local directly (no assignment expression
    /// roots at the JS name), so the plain write table cannot see it.
    /// Keyed (root JS name) -> [(JS field name, span start)]; the pair-split
    /// emitter asks per part whether THIS field was written in the
    /// declaration's window (routes/16af8 `modification.input.push(..)`
    /// must not make the read-only `modifyContent` part mutable).
    pub part_writes: std::collections::HashMap<String, Vec<(String, u32)>>,
}

impl<'src> RouteCtx<'src> {
    /// The EMITTED rust spelling for a JS binding name: the unique-spelling
    /// table first (populated by `install_body_hints` / `scan_rust_spelling`,
    /// which suffixes a later declaration whose normalization collides with a
    /// different JS name — `stayTime` + `stay_time`), falling back to the
    /// stateless `rust_ident` normalization. Idempotent: a spelling that is
    /// already rust-normalized passes through unchanged.
    pub fn rust_name(&self, js: &str) -> String {
        if let Some(sp) = self.rust_spelling.borrow().get(js) {
            return sp.clone();
        }
        super::expr::rust_ident(js)
    }

    /// Whether a JS binding named `name` must emit `mut`: the body's own
    /// reassignment answer (`mut_targets`) OR any lowering-mandated mut
    /// source that no JS write spells out — member writes through a Value
    /// root (`x["k"] = ..`), Date setters (the lowering reassigns the
    /// receiver), the awaited-`eval` restore, and statement-position
    /// `<chain>?.sort(cmp)` roots. Write-THROUGH iteration roots
    /// (`X.forEach(cb)` with a writing callback) join `mut_targets` at
    /// install time (`scan_iter_write_through_roots`), keyed off the same
    /// predicate the loop emitters use — `alias_copy_hints` deliberately
    /// does NOT participate: it marks OWNED-COPY bindings (a lowering
    /// choice), and only an actual write-through makes the alias mutable.
    /// ONE definition on purpose: every `mut` keyword the decl emitters
    /// produce for a JS binding keys off this, so the entry, helper,
    /// nested-fn and lib tiers answer identically for the same JS shape.
    pub fn js_mut_needed(&self, name: &str) -> bool {
        self.mut_targets.borrow().contains(name)
            || self.member_write_hints.borrow().contains(name)
            || self.date_set_roots.borrow().contains(name)
            || self.eval_mut_hints.borrow().contains(name)
            || self.json_sort_roots.borrow().contains(name)
    }

    /// Span-aware variant for DECL emission: the reassignment half only
    /// counts writes at-or-after `decl_start` in the CURRENT fn's layer stack
    /// (own layer + ancestors — a nested fn's write to a captured outer
    /// binding counts; a SIBLING fn's same-named write does not), AND inside
    /// the instance's window: the next same-name `let`/`const` re-declaration
    /// closes it (a later block's `let resp = ..` is a DIFFERENT binding —
    /// its write must not make this read-only instance mutable). The
    /// lowering-mandated sets stay name-level (their volume is tiny).
    /// `decl_start == 0` degrades to the name-level answer (param preludes
    /// have no decl span — every body write comes after the fn start).
    pub fn js_mut_needed_at(&self, name: &str, decl_start: u32) -> bool {
        // NOTE: member_write_hints does NOT short-circuit here — a member
        // write is itself a scanned write (the reassignment scan roots
        // member-chain assignment targets), so it already sits in the span
        // table and obeys the same fn-layer + window rules. Name-level
        // short-circuiting it over-muted every same-named read-only
        // instance (routes/112's six `let json = await graphql(..)` blocks,
        // only some of which write through).
        // N25 Date setters are NOT in this short-circuit anymore: their
        // writes install into the span layer (scan_date_set_roots_spans in
        // install_body_hints) and obey the same decl-window rules as every
        // other write — the name-level set over-muted a same-named
        // read-only sibling instance (95.js's two `operatorTimeAt` blocks).
        let lowering = self.eval_mut_hints.borrow().contains(name)
            || self.json_sort_roots.borrow().contains(name);
        if lowering {
            return true;
        }
        if decl_start == 0 {
            return self.mut_targets.borrow().contains(name);
        }
        let layers = self.mut_target_spans.borrow();
        if layers.is_empty() {
            // No install ran (probe/test paths): the name-level set is the
            // only signal — the C-style for-init machinery pushes the loop
            // index there without a layer to attach it to.
            return self.mut_targets.borrow().contains(name);
        }
        // The instance's window: [decl_start, next same-name let/const decl).
        // A re-declaration BEFORE this one is a different instance, irrelevant.
        let window_end = layers
            .iter()
            .filter_map(|l| l.decls.get(name))
            .flatten()
            .filter(|d| **d > decl_start)
            .min()
            .copied();
        layers.iter().any(|layer| {
            layer.writes.get(name).is_some_and(|spans| {
                spans
                    .iter()
                    .any(|s| *s >= decl_start && window_end.is_none_or(|end| *s < end))
            })
        })
    }

    /// Per-part variant of `js_mut_needed_at` for pair-split variables: is
    /// there a write to the `name.<field>` extracted local within the same
    /// decl window the plain gate uses? Only the part-specific write shapes
    /// (`x.<field>.push/unshift(..)` — the lowering mutates the extracted
    /// local in place) install here; assignment-rooted writes still route
    /// through the plain name-level table.
    pub fn js_mut_needed_at_field(&self, name: &str, field: &str, decl_start: u32) -> bool {
        let layers = self.mut_target_spans.borrow();
        if layers.is_empty() {
            return false;
        }
        let window_end = layers
            .iter()
            .filter_map(|l| l.decls.get(name))
            .flatten()
            .filter(|d| **d > decl_start)
            .min()
            .copied();
        layers.iter().any(|layer| {
            layer.part_writes.get(name).is_some_and(|fields| {
                fields.iter().any(|(f, s)| {
                    f == field && *s >= decl_start && window_end.is_none_or(|end| *s < end)
                })
            })
        })
    }

    /// Push a fresh fn scope's write layer (called by `install_body_hints`).
    pub fn push_mut_span_layer(&self) {
        self.mut_target_spans
            .borrow_mut()
            .push(crate::rust_translator::env::MutSpanLayer::default());
    }

    /// Pop the fn scope's layer and DROP it. Every nested fn is hoisted into
    /// a standalone helper whose captured outer bindings arrive as VALUE
    /// parameters (`args.pop()` clones) — a capture write inside the body
    /// lands on the helper's own parameter copy and never on the outer
    /// binding, so nothing in this layer may reach the parent's decl window.
    /// Merging used to leak the helper's same-named locals AND its capture
    /// writes into the parent window and over-muted the parent's read-only
    /// instance of the same name (create_order's `order_data`, workbench531's
    /// `ctx_obj`/`staff_code`, logistics_reserve's `result`, ...). Sibling
    /// scopes stay isolated by construction (each pop discards its layer).
    /// No-op for the bottom (entry) layer.
    pub fn pop_mut_span_layer(&self) {
        let mut layers = self.mut_target_spans.borrow_mut();
        if layers.len() > 1 {
            layers.pop();
        }
    }

    pub fn new(rel_path: &str, source: &'src str, projection_struct: Option<&str>) -> Self {
        RouteCtx {
            rel_path: rel_path.replace('\\', "/"),
            source,
            projection_struct: projection_struct.map(|s| s.to_string()),
            schema: None,
            projection_tree: None,
            typed_entry: None,
            literal_const_text: None,
            in_callback: Cell::new(false),
            json_vec_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            null_arr_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            for_of_consume: std::cell::RefCell::new(std::collections::HashSet::new()),
            ident_ref_spans: std::cell::RefCell::new(std::collections::HashMap::new()),
            rust_spelling: std::cell::RefCell::new(std::collections::HashMap::new()),
            fn_lookup: HashMap::new(),
            const_lookup: HashMap::new(),
            in_helper: Cell::new(false),
            js_error_channel: Cell::new(false),
            in_lib: Cell::new(false),
            lib_is_async: Cell::new(true),
            lib_ret: std::cell::RefCell::new(None),
            lib_ret_struct_fields: std::cell::RefCell::new(None),
            lib_ret_wants_value: Cell::new(false),
            lib_ret_wrapped: Cell::new(true),
            lib_borrowed_json: Default::default(),
            lib_sentinels: std::cell::RefCell::new(std::collections::HashMap::new()),
            is_func_entry: Cell::new(false),
            tail_expr_ret: Cell::new(false),
            try_labels: std::cell::RefCell::new(Vec::new()),
            try_counter: Cell::new(0),
            try_ret_capture: std::cell::RefCell::new(None),
            future_list_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            json_sort_roots: std::cell::RefCell::new(std::collections::HashSet::new()),
            alias_copy_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            regex_exec_receivers: std::cell::RefCell::new(std::collections::HashSet::new()),
            regex_li_write_first: std::cell::RefCell::new(std::collections::HashSet::new()),
            regex_exec_targets: std::cell::RefCell::new(std::collections::HashSet::new()),
            regex_global_locals: std::cell::RefCell::new(std::collections::HashSet::new()),
            map_err_ctx: std::cell::RefCell::new(None),
            map_err_written: std::cell::RefCell::new(std::collections::HashSet::new()),
            date_set_roots: std::cell::RefCell::new(std::collections::HashSet::new()),
            future_position: std::cell::Cell::new(false),
            loop_stack: std::cell::RefCell::new(Vec::new()),
            loop_counter: Cell::new(0),
            continue_labels: std::cell::RefCell::new(std::collections::HashSet::new()),
            param_names: std::cell::RefCell::new(std::collections::HashSet::new()),
            eval_mut_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            pending_loop_label: std::cell::RefCell::new(None),
            block_ret_capture: std::cell::RefCell::new(None),
            block_str_capture_pending: std::cell::Cell::new(false),
            num_var_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            definite_init_ok: std::cell::RefCell::new(std::collections::HashMap::new()),
            dead_init_decls: std::cell::RefCell::new(std::collections::HashMap::new()),
            fold_init_decls: std::cell::RefCell::new(std::collections::HashMap::new()),
            json_var_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            boundary_var_hints: std::cell::RefCell::new(std::collections::HashMap::new()),
            owner_fn: std::cell::RefCell::new(String::new()),
            transport_var_hints: std::cell::RefCell::new(std::collections::HashMap::new()),
            transport_call_sites: std::cell::RefCell::new(std::collections::HashMap::new()),
            transport_discarded: std::cell::RefCell::new(std::collections::HashSet::new()),
            transport_payload_hints: std::cell::RefCell::new(std::collections::HashMap::new()),
            payload_site_views: std::cell::RefCell::new(std::collections::HashMap::new()),
            payload_completions: std::cell::RefCell::new(std::collections::HashMap::new()),
            json_index_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            member_write_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            mut_targets: std::cell::RefCell::new(std::collections::HashSet::new()),
            mut_target_spans: std::cell::RefCell::new(Vec::new()),
            json_arr_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            json_slot_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            json_map_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            str_var_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            float_var_hints: std::cell::RefCell::new(std::collections::HashSet::new()),
            template_vars: std::cell::RefCell::new(std::collections::HashMap::new()),
            local_fn_names: std::collections::HashSet::new(),
            in_predicate: Cell::new(false),
            nested_scopes: std::cell::RefCell::new(Vec::new()),
            helper_captures: std::collections::HashMap::new(),
            helper_writebacks: std::collections::HashMap::new(),
            writeback_suffix: std::cell::RefCell::new(None),
            wb_dead_slots: std::cell::RefCell::new(std::collections::HashSet::new()),
            finally_ref_names: std::cell::RefCell::new(Vec::new()),
            alias_writebacks: std::cell::RefCell::new(HashMap::new()),
            alias_write_pairs: std::cell::RefCell::new(HashMap::new()),
            l2: Cell::new(crate::rust_translator::defer::L2Flags::default()),
            defer: crate::rust_translator::defer::DeferCtx::default(),
            thunk_combinators: Default::default(),
            thunk_awaits: Default::default(),
            try_ret_type: Default::default(),
            thunk_cb_expanding: Default::default(),
            error_classes: Default::default(),
            helper_defaults: Default::default(),
            current_nested_fn: Default::default(),
        }
    }

    /// Attach the module-level `literal_const` JSON text (if any).
    pub fn with_literal_const_text(mut self, json_text: Option<String>) -> Self {
        self.literal_const_text = json_text;
        self
    }

    /// Attach the schema for typed projection-chain resolution.
    pub fn with_schema(mut self, schema: &'src Schema) -> Self {
        self.schema = Some(schema);
        self
    }

    /// Attach the route's own projection tree (the expanded `const fields`).
    pub fn with_projection_tree(mut self, tree: Vec<crate::projection::ProjectionNode>) -> Self {
        self.projection_tree = Some(tree);
        self
    }

    /// S2: attach this route's `[typed_entries]` spec (the gray-release
    /// typed binding + field table).
    pub fn with_typed_entry(mut self, spec: crate::config::TypedEntrySpec) -> Self {
        self.typed_entry = Some(spec);
        self
    }

    /// S2: the Rust leaf type of a typed-entry struct field, as a JsType for
    /// chain consumers. `Option<String>` → OptStr, `Option<i64>` → OptNum,
    /// `Option<bool>` → Bool-ish truthiness handled by callers; anything
    /// else (sub-structs, lists) is not yet gray-releasable and reads as
    /// `None` (the chain builder then rejects the access, fail-closed).
    pub fn typed_field_js_ty(
        &self,
        binding: &str,
        field: &str,
    ) -> Option<crate::rust_translator::jsvalue::JsType> {
        use crate::rust_translator::jsvalue::JsType;
        let spec = self.typed_entry.as_ref()?;
        if spec.binding != binding {
            return None;
        }
        let ty = spec.fields.get(field)?;
        Some(match ty.as_str() {
            "Option<String>" | "String" => JsType::OptStr,
            "Option<i64>" | "i64" => JsType::OptNum,
            "Option<bool>" | "bool" => JsType::Bool,
            "Option<f64>" | "f64" => JsType::Float,
            _ => return None,
        })
    }

    /// Does the projection contain `name` at the root level? Returns the
    /// node (with its children) so callers can validate deeper links.
    pub fn projection_field(&self, name: &str) -> Option<&ProjectionNode> {
        let tree = self.projection_tree.as_ref()?;
        // ProjectionNode.graphql_name keeps the raw GraphQL name — the JS
        // member uses exactly that form (rust_name is snake_cased).
        tree.iter().find(|n| n.graphql_name == name)
    }

    /// Look up a hoisted nested fn by its JS name, searching the innermost
    /// frame first (JS shadowing).
    pub fn lookup_nested(&self, name: &str) -> Option<NestedBinding> {
        self.nested_scopes
            .borrow()
            .iter()
            .rev()
            .find_map(|f| f.get(name).cloned())
    }

    /// P3-3c-2: the transport-row R of `name` in the CURRENT body's owner,
    /// or `None` (no evidence / not owner-scoped). The decl paths consult
    /// this after the S-row `boundary_var_hints` lookup misses.
    pub fn transport_r_of(&self, name: &str) -> Option<String> {
        let owner = self.owner_fn.borrow().clone();
        if owner.is_empty() {
            return None;
        }
        self.transport_var_hints
            .borrow()
            .get(&(owner, name.to_string()))
            .cloned()
    }

    /// P3-3c-2: the JS var bound by the transport-row await call starting at
    /// `span_start` in the current owner — the emitter-side R resolution at
    /// the call itself (the turbofish consults the artifact through it).
    pub fn transport_site_var(&self, span_start: u32) -> Option<String> {
        let owner = self.owner_fn.borrow().clone();
        if owner.is_empty() {
            return None;
        }
        self.transport_call_sites
            .borrow()
            .get(&(owner, span_start))
            .cloned()
    }

    /// P3-3c-2 (ident payloads): the transport row whose payload slot this
    /// body's local `name` feeds, in the current owner — `None` (not
    /// owner-scoped / not recorded). Trigger for the payload-struct binding;
    /// the evidence resolution happens at the claim sites.
    pub fn transport_payload_row_of(&self, name: &str) -> Option<String> {
        let owner = self.owner_fn.borrow().clone();
        if owner.is_empty() {
            return None;
        }
        self.transport_payload_hints
            .borrow()
            .get(&(owner, name.to_string()))
            .cloned()
    }

    /// P3-3c-2 (multi-literal payloads): record that `site_struct` (a
    /// per-binding view the decl path synthesized) is a subset view of
    /// `merged_struct` (the artifact's union struct for the var).
    /// The emitter's ident-payload arm accepts the binding through this
    /// association instead of the name equality.
    pub fn register_payload_site_view(&self, site_struct: String, merged_struct: String) {
        self.payload_site_views
            .borrow_mut()
            .insert(site_struct, merged_struct);
    }

    /// P3-3c-2 (multi-literal payloads): the merged artifact struct a
    /// per-binding view struct is a view of, or `None`.
    pub fn payload_site_view_of(&self, site_struct: &str) -> Option<String> {
        self.payload_site_views.borrow().get(site_struct).cloned()
    }

    /// P3-3c-2 (completing writes): the static keys written onto payload
    /// local `name` in the current owner (empty = none recorded).
    pub fn payload_completions_of(&self, name: &str) -> std::collections::BTreeSet<String> {
        let owner = self.owner_fn.borrow().clone();
        if owner.is_empty() {
            return Default::default();
        }
        self.payload_completions
            .borrow()
            .get(&(owner, name.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    /// P3-3c-2: the state of the transport-row call site starting at
    /// `span_start` in the current owner, for the emitter arm:
    /// `Var` — the site binds this var (R resolves through
    /// [`TransportSiteState::Var`]'s artifact evidence); `Discarded` — a
    /// statement-position await (R = the shared empty struct, the
    /// pre-registered class); `Unknown` — the scan never recorded the site
    /// (a ternary/closure shape the scan deliberately does not claim).
    pub fn transport_site_state(&self, span_start: u32) -> TransportSiteState {
        let owner = self.owner_fn.borrow().clone();
        let key = (owner, span_start);
        if let Some(var) = self.transport_call_sites.borrow().get(&key) {
            return TransportSiteState::Var(var.clone());
        }
        if self.transport_discarded.borrow().contains(&key) {
            return TransportSiteState::Discarded;
        }
        TransportSiteState::Unknown
    }
}

/// P3-3c-2: how the emitter must resolve a transport call site's R.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportSiteState {
    Var(String),
    Discarded,
    Unknown,
}

/// Lexical scope stack: JS has function-level scoping plus block scoping for
/// let/const. The translator tracks declared names so member chains on
/// `order` can be resolved statically. Shadowing is handled naturally by
/// pushing scope frames.
pub struct Scope {
    frames: Vec<HashMap<String, VarKind>>,
    /// Parallel per-frame set of REFERENCE-typed bindings (`code: &str`
    /// entry params, `&str` / `&serde_json::Value` lib-fn params): the
    /// rendered code for such a name is already a reference, so sinks
    /// that take `&str` / `&Value` must pass it BARE (a leading `&`
    /// re-borrows a reference — clippy `needless_borrow` on the generated
    /// output). Kept beside `frames` so the innermost DECLARATION wins on
    /// shadowing: `declare` drops the name from the top ref-frame (an
    /// owned re-binding is non-ref), `declare_ref` re-adds it.
    ref_frames: Vec<std::collections::HashSet<String>>,
}

impl Clone for Scope {
    fn clone(&self) -> Self {
        Scope {
            frames: self.frames.clone(),
            ref_frames: self.ref_frames.clone(),
        }
    }
}

impl Scope {
    pub fn new() -> Self {
        Scope {
            frames: vec![HashMap::new()],
            ref_frames: vec![std::collections::HashSet::new()],
        }
    }

    /// Enter a block scope.
    pub fn push(&mut self) {
        self.frames.push(HashMap::new());
        self.ref_frames.push(std::collections::HashSet::new());
    }

    /// The RUST spellings of every visible name (all frames, innermost
    /// not required — membership is all the text scanners need). Emitted
    /// code refers to locals through [`crate::rust_translator::expr::rust_ident`],
    /// so a text-level ident resolves in this scope iff its spelling is in
    /// this set.
    pub fn rust_names(&self) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        for frame in &self.frames {
            for name in frame.keys() {
                out.insert(super::expr::rust_ident(name));
            }
        }
        out
    }

    /// Reverse lookup: the JS scope key for a rust spelling. The future-
    /// snapshot scan (misc.rs) resolves its TEXT-level idents (rust
    /// spellings) back to scope keys so the `let mut`-style kind checks can
    /// consult the binding's VarKind.
    pub fn js_name_of_rust(&self, rust: &str) -> Option<String> {
        for frame in &self.frames {
            for name in frame.keys() {
                if super::expr::rust_ident(name) == rust {
                    return Some(name.clone());
                }
            }
        }
        None
    }

    /// Exit a block scope.
    pub fn pop(&mut self) {
        self.frames.pop();
        self.ref_frames.pop();
    }

    /// Declare a variable in the current frame. The binding is
    /// NON-REF by default: any ref-frame entry for the same name is
    /// dropped so a re-declaration (an owned shadow) resets it.
    pub fn declare(&mut self, name: &str, kind: VarKind) {
        self.ref_frames
            .last_mut()
            .expect("scope stack is never empty")
            .remove(name);
        self.frames
            .last_mut()
            .expect("scope stack is never empty")
            .insert(name.to_string(), kind);
    }

    /// Declare a REFERENCE-typed binding: the rendered code for this
    /// name is already a reference (`&str` / `&serde_json::Value`),
    /// see [`Scope::ref_frames`].
    pub fn declare_ref(&mut self, name: &str, kind: VarKind) {
        self.ref_frames
            .last_mut()
            .expect("scope stack is never empty")
            .insert(name.to_string());
        self.frames
            .last_mut()
            .expect("scope stack is never empty")
            .insert(name.to_string(), kind);
    }

    /// Is this name bound to a reference-typed value? The innermost
    /// frame that DECLARES the name wins; an undeclared name is
    /// non-ref.
    pub fn is_ref(&self, name: &str) -> bool {
        for (frame, refs) in self.frames.iter().zip(self.ref_frames.iter()).rev() {
            if frame.contains_key(name) {
                return refs.contains(name);
            }
        }
        false
    }

    /// Look up a variable, innermost frame first.
    pub fn lookup(&self, name: &str) -> Option<&VarKind> {
        for frame in self.frames.iter().rev() {
            if let Some(kind) = frame.get(name) {
                return Some(kind);
            }
        }
        None
    }

    /// Is this name declared anywhere in scope?
    pub fn contains(&self, name: &str) -> bool {
        self.lookup(name).is_some()
    }

    /// N28: every visible binding, innermost frame winning on name clashes,
    /// in **name-sorted** order. Used by the `eval` lowering to snapshot the
    /// JS lexical environment into the host-side sandbox. The sort is load-
    /// bearing: frames are `HashMap`s whose iteration order varies per
    /// process, and the emitted `json!` literal must stay byte-stable across
    /// codegen runs (the double-run md5 gate).
    pub fn visible(&self) -> Vec<(String, VarKind)> {
        let mut seen = std::collections::HashSet::new();
        let mut out: Vec<(String, VarKind)> = Vec::new();
        for frame in &self.frames {
            for (name, kind) in frame {
                if seen.insert(name.clone()) {
                    out.push((name.clone(), kind.clone()));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

impl Default for Scope {
    fn default() -> Self {
        Self::new()
    }
}
