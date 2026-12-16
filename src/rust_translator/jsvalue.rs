//! JsValue — the value IR produced by expression translation.
//!
//! Design mirrors the user's memory constraints:
//! - Scalars (str/num/bool) are plain values, zero marshalling cost.
//! - Projection member chains produce Option<T> values with typed accessors.
//! - Route constructor calls produce a complete `Route` expression.
//!
//! The IR records enough type info for:
//! 1. JS truthiness conversion (`Value::truthy()` knows the static type)
//! 2. JS `===` / `!==` on strings/numbers (direct Rust comparison)
//! 3. Numeric arithmetic with DAY_MS etc. (i64 arithmetic)

/// A translated expression plus its statically-known JS type.
#[derive(Debug, Clone)]
pub struct JsValue {
    /// The Rust expression source.
    pub code: String,
    /// Static JS type of the expression.
    pub ty: JsType,
    /// When this value came from a projection member chain whose leaf is a
    /// SUB-STRUCT (JsType::Any), records the source chain so a `let` binding
    /// can register a `VarKind::ProjectionAlias` — later member access on the
    /// local re-runs the full projection walk (root + path + new links).
    /// Encoded links: "f:name" (field) / "i:0" (index).
    pub proj_chain: Option<(String, Vec<String>)>,
    /// When this value came from a projection member chain whose leaf is a
    /// LIST of structs (JsType::OptList), records the source chain (root +
    /// encoded links) so a `let` binding can register a
    /// `VarKind::OptStructList` — find/some/filter on the local resolve
    /// the element struct through the original projection walk, and the
    /// find-result binding registers `VarKind::StructElemOwned`.
    pub elem_chain: Option<(String, Vec<String>)>,
    /// When this value is a `serde_json::Value` leaf extracted as
    /// `Option<String>` from a dynamic-JSON chain (`x.a.b` on a JsonValue
    /// local): the JS leaf may be an OBJECT/ARRAY, in which case the
    /// as_str() extraction is None but JS truthiness is `true` (any
    /// non-null object is truthy). Truthiness must therefore check the
    /// runtime Value, not the extracted string — recorded here so
    /// `truthy()` can emit a `!is_null()`-based check on the original chain.
    pub json_leaf_truthy: Option<String>,
    /// The value is a Rust struct that always exists at runtime (a projection
    /// root like `order`, deserialized from `load()`). JS sees an object, and
    /// objects are always truthy — so `x ? a : b` must test `true`, not emit
    /// the bare identifier (routes/120 `order ? JSON.parse(...) : {}`).
    pub always_truthy: bool,
    /// The value is a `[template_builder]` class instance (`const t = new
    /// TemplateFunc()`): holds the CONSTRUCTOR name. The bare identifier
    /// carries no runtime value of its own — only its method calls mean
    /// anything, and `translate_method_call` lowers those on the receiver
    /// marker rather than on a Rust expression.
    pub template_builder: Option<String>,
    /// The value is a BORROWED slice view (`Option<&[T]>`), produced by
    /// `.as_deref().unwrap_or(&[])` on a nullable array local. `StrArrRef`
    /// alone does not say which Rust shape is behind the slice, and the two
    /// candidates (`Option<Vec<String>>` vs `Option<Vec<Struct>>`) take
    /// DIFFERENT adapters — one has `.as_deref()`, the other does not.
    pub slice_view: bool,
    /// The value is an UNWRAPPED list (`Vec<T>`, no `Option` layer) — a
    /// schema non-null list field (`[T!]!`) read off a projection element.
    /// The `OptList` / `OptStrArr` adapters add `.as_ref()` / `.as_deref()`
    /// for the nullable case; on a bare `Vec<T>` both are type errors.
    pub non_null_list: bool,
    /// The list value is a DIRECT field access on its `elem_chain` root —
    /// `<root>.<field>` with NO intermediate filter/map/logical wrapper
    /// (those lower to fresh locals and lose the write-through path). JS
    /// `arr.sort(cmp)` mutates the receiver IN PLACE, so an expression-
    /// position sort on a direct field must write the sorted Vec back into
    /// the field for later reads to observe the new order (routes/11
    /// `order.accept_complete_values?.sort(..)` feeding `sorted[0]` and a
    /// follow-up walk). See array_ops/sort.rs and the pre-scan that marks
    /// the root `mut` (scan_proj_sort_roots -> json_sort_roots).
    pub direct_field: bool,
    /// N43: this value is an in-place sort() result that WROTE BACK into its
    /// source field ? later JS reads re-query the field, so a decl binding of
    /// this block is a dead binding (routes/11 `sorted`).
    pub sorted_writeback: bool,
    /// The value is a BORROWED struct (`&T`) — an element read out of an
    /// owned `Vec<T>` local (`sorted[0]` where the local is a `sort()`
    /// result). `OptStruct` means `Option<T>` and its member walk goes
    /// through `.as_ref().and_then(...)`; a borrow has neither layer, so
    /// field access is a plain `.field.clone()`.
    pub struct_ref: bool,
    /// The value is an `Option<&str>` while its `ty` says `OptStr`
    /// (`Option<String>`): the projection chain that produced it borrowed
    /// every step instead of cloning the leaf.
    ///
    /// Generalized (clippy arc): the rendered `code` is ALREADY A
    /// REFERENCE for the payload — also set for a `&str` binding (the
    /// `code` entry param, an `&str` lib-fn param, a `JsonTextLocal`)
    /// and for a `&serde_json::Value` binding (CardJson loop/closure
    /// vars, `&Value` lib-fn params). Reference-taking sinks consult
    /// it to pass the code BARE instead of re-borrowing it.
    ///
    /// Read-only consumers do not care — `Option::as_deref` on `Option<&str>`
    /// is the identity, `unwrap_or("")` / `map_or(false, ..)` / `sv(&x)` all
    /// accept it. Only sinks that need to OWN the string (a local
    /// declaration, a field assignment, a `Option<String>` argument) call
    /// [`JsValue::into_opt_str`], which materialises the `String` once
    /// instead of at every step of the chain.
    pub borrowed_str: bool,
    /// N47 表现二：`writeback_call_block` 附带的「剥除写回装载」变体代码。
    /// 调用点的写回装载（`x = __wb[i].clone()`）在函数级 return 尾位置是
    /// 死写——return 之后没有任何路径再读被恢复的变量。`translate_return_stmt`
    /// 在确认「整个返回表达式就是一次（可 await 的）调用」且非谓词/块捕获/
    /// try-finally 捕获路径后换用本变体，只取 `__wb[0]`。
    pub wb_tail: Option<String>,
    /// N48-2c：`wb_tail` 变体剥除的写回装载涉及的 JS 绑定名。try-finally
    /// 捕获返回路径用它比对 finally 块的引用集：只有 finalizer 都不读这些
    /// 名字时才可剥除。
    pub wb_tail_names: Vec<String>,
}

/// Static type of a translated expression.
#[derive(Debug, Clone, PartialEq)]
pub enum JsType {
    /// A `String` value (owned, non-null).
    Str,
    /// An `i64` number.
    Num,
    /// An `f64` number — JS float semantics (decimal literals like `0.0`,
    /// `parseFloat` results, amount accumulation). Distinct from Num so the
    /// translator never truncates fractions through i64 coercion.
    Float,
    /// A `bool`.
    Bool,
    /// An `Option<String>` — result of optional-chained string member access.
    OptStr,
    /// An `Option<i64>` — optional-chained number member access.
    OptNum,
    /// A complete route-struct value (from newRoute/newDelay/...). The Rust
    /// type name comes from `[route_struct] name`.
    Struct,
    /// The unit value of an awaited statement (pushLog/save return).
    Unit,
    /// Dynamic JSON value (serde_json::Value) — M1 does not deep-access it.
    Json,
    /// Unknown / any.
    Any,
    /// A static array of string literals: `["a", "b"]` — Rust `&["a", "b"]`.
    /// `.includes(x)` on it is a membership test with zero allocation.
    StrArr,
    /// `Option<Vec<String>>` — a JSDoc `string[]` route param (nullable).
    /// `(x || []).includes(s)` reads it null-safely.
    OptStrArr,
    /// A `Vec<String>` — built from array literals with dynamic elements
    /// (`[order.master, ...]`, `[\`t:${x}\`]`) and possibly mutated (`push`).
    VecStr,
    /// A `&[String]` slice — the result of `optVec.as_deref().unwrap_or(&[])`
    /// (`(arr || [])` on a nullable array local). Read-only membership/length.
    StrArrRef,
    /// A static array of number literals: `[0, 27, 42]` — Rust `&[0i64, 27, 42]`.
    /// `.includes(optNum)` is a membership test on `Option<i64>`.
    NumArr,
    /// An `Option<Vec<T>>` from a projection chain whose leaf is a non-null
    /// list (e.g. `order.myself.entity.link_list`). Truthy = is_some &&
    /// non-empty; `.length` = as_ref().map_or(0, |v| v.len() as i64).
    OptList,
    /// An `Option<Struct>` from a projection chain whose leaf is a sub-struct
    /// (e.g. `order.order_waybill_values?.[0]?.waybill_code_entity` bound to
    /// a local). Truthy = is_some; JS `!x` maps to `!(x.is_some())`.
    OptStruct,
    /// An `Option<serde_json::Value>` — a find() result on a dynamic-JSON
    /// array (`pushAIValue.find(item => ...)`). Member access resolves via
    /// `x.as_ref().and_then(|v| v.get("field"))`; truthy = is_some.
    OptJson,
    /// A `Vec<serde_json::Value>` — a filter() result on a dynamic-JSON
    /// array. `.length` = len; `v[0]` = cloned element (find-result form);
    /// truthy = non-empty.
    JsonVec,
    /// A `&String` element reference — the bound parameter of a closure over
    /// a `Vec<String>` (e.g. `find(d => d === code)`). Not a value type any
    /// expression can hold independently; it exists so strict_eq can emit
    /// `*d == code` (deref before comparing).
    VecStrElem,
    /// A JS `Set<string>` — `new Set()` / `new Set(src)`. Lowered to a deduped
    /// `Vec<String>`: `.add(x)` = push-if-absent, `.has(x)` = `contains`,
    /// `.size` = `len()`, `[...s]` = the vec itself. Distinct from `VecStr`
    /// so `.add`/`.has` lower correctly instead of hitting `push`-only paths.
    StrSet,
    /// A JS `Map<string, string>` — `new Map()` + `.set(k, v)` / `.get(k)`.
    /// Lowered to a `Vec<(String, String)>`: `.set` upserts (replace, else
    /// push — JS Map preserves insertion order and unique keys), `.get` is a
    /// linear lookup yielding `Option<String>` (missing key = undefined).
    StrMap,
    /// A JS `Map<string, object>` — `new Map()` whose `.set(k, v)` stores a
    /// JSON value (routes/49: `lastOrderMap.set(.., orderPushAiValues[i])`).
    /// Lowered to a `Vec<(String, serde_json::Value)>`; `.get` yields
    /// `Option<Value>` (OptJson), missing key = undefined = None.
    JsonMap,
    /// A `Vec<f64>` — `map(parseInt/parseFloat)` over a string list collecting
    /// float elements (create_order::sumAgentFee). Only the numeric fold
    /// (`reduce`) consumes it in the corpus; element reads follow VarKind::Float.
    FloatArr,
    /// A `Vec<serde_json::Value>` holding projection-STRUCT instances (an
    /// array literal of object literals, e.g. `[DEFAULT_ADDR_LABEL]` where
    /// the literal is typed as a projection struct). Only `.push(x)` is
    /// lowered (via the prelude `__sarr_push_strings` helper, which routes
    /// its string args through a registered builder).
    StructArr,
    /// A `Vec<Option<String>>` — `map` over a projection struct list whose
    /// leaf is a nullable string (`order.accept_complete_values?.map(item =>
    /// item.operate_type)`, routes/17.js). Distinct from `VecStr` because the
    /// elements really are `Option<String>`: `map` must not invent a
    /// replacement for JS `undefined`. Only `.length` is meaningful on it in
    /// the corpus.
    VecOptStr,
    /// P3-3c: a generic `P: serde::Serialize` lib-fn parameter (a transport
    /// payload). The ONLY supported consumer is `JSON.stringify(x)` — it
    /// serializes the parameter directly (`serde_json::to_string(data)`, no
    /// Value round-trip). Every other sink fails closed: the payload never
    /// demotes into the Value domain.
    GenSer,
}

impl JsType {
    /// Human-readable name for diagnostics.
    pub fn name(&self) -> &'static str {
        match self {
            JsType::Str => "string",
            JsType::Num => "number",
            JsType::Float => "float",
            JsType::Bool => "bool",
            JsType::OptStr => "Option<string>",
            JsType::OptNum => "Option<number>",
            JsType::Struct => "struct",
            JsType::Unit => "void",
            JsType::Json => "json",
            JsType::Any => "any",
            JsType::StrArr => "string[] (static)",
            JsType::OptStrArr => "Option<Vec<string>>",
            JsType::VecStr => "Vec<string>",
            JsType::StrArrRef => "&[string]",
            JsType::NumArr => "number[] (static)",
            JsType::FloatArr => "float[]",
            JsType::OptList => "Option<Vec<struct>>",
            JsType::OptStruct => "Option<struct>",
            JsType::OptJson => "Option<json>",
            JsType::JsonVec => "Vec<json>",
            JsType::VecStrElem => "&string (closure param)",
            JsType::StrSet => "Set<string>",
            JsType::StrMap => "Map<string,string>",
            JsType::JsonMap => "Map<string,Value>",
            JsType::StructArr => "struct[] (json-backed)",
            JsType::VecOptStr => "Vec<Option<string>>",
            JsType::GenSer => "generic payload (Serialize)",
        }
    }
}

impl JsValue {
    pub fn new(code: impl Into<String>, ty: JsType) -> Self {
        JsValue {
            code: code.into(),
            ty,
            proj_chain: None,
            elem_chain: None,
            json_leaf_truthy: None,
            always_truthy: false,
            template_builder: None,
            slice_view: false,
            non_null_list: false,
            direct_field: false,
            sorted_writeback: false,
            struct_ref: false,
            borrowed_str: false,
            wb_tail: None,
            wb_tail_names: Vec::new(),
        }
    }

    /// Mark this value as a borrow-wise string read — see
    /// [`JsValue::borrowed_str`].
    pub fn with_borrowed_str(mut self) -> Self {
        self.borrowed_str = true;
        self
    }

    /// Materialise a borrow-wise string read as an owned `Option<String>`,
    /// for the sinks that have to keep the value (local declarations,
    /// reassignments, owned arguments). Any other value passes through
    /// untouched, so callers can apply it unconditionally.
    ///
    /// Only an `OptStr`-typed borrow (`Option<&str>`) takes the `.map`
    /// path: a `Str`-typed borrow is a bare `&str` (it has no `map` —
    /// owned-materialisation for it is the declaration site's
    /// `.to_string()`, not this method), and a `Json`-typed borrow is a
    /// `&Value` the sinks keep by reference.
    pub fn into_opt_str(mut self) -> Self {
        if self.borrowed_str && self.ty == JsType::OptStr {
            self.code = format!("{}.map(|s| s.to_string())", self.code);
            self.borrowed_str = false;
        }
        self
    }

    /// Mark this value as a borrowed struct — see [`JsValue::struct_ref`].
    pub fn with_struct_ref(mut self) -> Self {
        self.struct_ref = true;
        self
    }

    /// Mark this value as a borrowed slice view — see [`JsValue::slice_view`].
    pub fn with_slice_view(mut self) -> Self {
        self.slice_view = true;
        self
    }

    /// Mark this value as an unwrapped list — see [`JsValue::non_null_list`].
    pub fn with_non_null_list(mut self) -> Self {
        self.non_null_list = true;
        self
    }

    /// Mark this value as a `[template_builder]` class instance — see
    /// `template_builder`. Only the method dispatcher consumes it.
    pub fn with_template_builder(mut self, ctor: impl Into<String>) -> Self {
        self.template_builder = Some(ctor.into());
        self
    }

    /// Mark this value as a Rust struct that is always present at runtime —
    /// JS truthiness is a constant `true` (see `always_truthy`).
    pub fn with_always_truthy(mut self) -> Self {
        self.always_truthy = true;
        self
    }

    /// Attach a runtime-JSON truthiness expression for dynamic-JSON chain
    /// leaves (see `json_leaf_truthy`). Used in `truthy()`/`falsy()`.
    pub fn with_json_leaf_truthy(mut self, value_expr: impl Into<String>) -> Self {
        self.json_leaf_truthy = Some(value_expr.into());
        self
    }

    /// Attach the write-back-load-free variant of a call block — see
    /// [`JsValue::wb_tail`]. Only the fn-level return path swaps it in.
    pub fn with_wb_tail(mut self, code: impl Into<String>) -> Self {
        self.wb_tail = Some(code.into());
        self
    }

    /// N48-2c: attach the JS names whose write-back loads the tail variant
    /// strips — the try-finally capture path consults them against the
    /// enclosing finalizers' reads before swapping the code in.
    pub fn with_wb_tail_names(mut self, names: Vec<String>) -> Self {
        self.wb_tail_names = names;
        self
    }

    /// Attach a projection-chain provenance (root + encoded links). Used by
    /// chain_from_projection when the leaf is a sub-struct so `let` bindings
    /// can register a ProjectionAlias local.
    pub fn with_proj_chain(mut self, root: impl Into<String>, links: Vec<String>) -> Self {
        self.proj_chain = Some((root.into(), links));
        self
    }

    /// Attach a list-leaf provenance (root + encoded links of the chain that
    /// produced this list value). Used by chain_from_projection when the leaf
    /// is a struct list (OptList) so find/some/filter and find-results can
    /// resolve element fields through the original projection walk.
    pub fn with_elem_chain(mut self, root: impl Into<String>, links: Vec<String>) -> Self {
        self.elem_chain = Some((root.into(), links));
        self
    }

    /// Mark this list value as a DIRECT `<root>.<field>` access — see
    /// [`JsValue::direct_field`]. Only the direct field-read generation
    /// points call this (chain.rs / projection.rs); filter/map/logical
    /// wrappers re-attach the elem_chain WITHOUT this flag, so a sort on
    /// their output never writes back (JS sorts the fresh copy).
    pub fn with_direct_field(mut self) -> Self {
        self.direct_field = true;
        self
    }

    /// N43: mark a sort() result whose sorted Vec was written back.
    pub fn with_sorted_writeback(mut self) -> Self {
        self.sorted_writeback = true;
        self
    }

    pub fn str_lit(s: &str) -> Self {
        JsValue::new(rust_string_lit(s), JsType::Str)
    }

    pub fn num(n: i64) -> Self {
        // Literals beyond the i32 range need an explicit suffix — an
        // unsuffixed `1000000000000` defaults to i32 and trips
        // `overflowing_literals` (275b031b random ms threshold).
        let code = if n > i32::MAX as i64 || n < i32::MIN as i64 {
            format!("{}_i64", n)
        } else {
            n.to_string()
        };
        JsValue::new(code, JsType::Num)
    }

    // --- JS truthiness -----------------------------------------------------
    //
    // JS:  false, 0, -0, "", null, undefined, NaN are falsy.
    // Static types let us generate the exact right check:
    //   Bool          -> expr
    //   Num           -> expr != 0
    //   Str           -> !expr.is_empty()
    //   OptStr        -> expr.as_deref().is_some_and(|s| !s.is_empty())
    //   OptNum        -> expr.is_some_and(|n| n != 0)
    //   Route/Json..  -> not valid as a condition; caller should have rejected.

    /// Generate a Rust boolean expression implementing JS truthiness.
    pub fn truthy(&self) -> String {
        // A always-present struct (projection root) is unconditionally truthy
        // in JS: the value already exists in Rust, so the condition folds to
        // a constant (`order ? a : b` — a bare `order` is a type error).
        if self.always_truthy {
            return "true".to_string();
        }
        // Dynamic-JSON chain leaf: JS truthiness checks the runtime Value
        // (null/false/0/"" are falsy, everything else is truthy —
        // `{}`, `[]`, non-empty string are all true). This overrides
        // the OptStr string-extraction check, which is wrong for
        // object/array leaves.
        // N31 (2026-11-13, ai_gen getCertAddress): a BARE IDENTIFIER
        // binding takes precedence — the keep form re-evaluates the
        // ORIGINAL chain, so a variable that was later ASSIGNED
        // (`certAddress = data.master?..`) would read its stale initial
        // value instead of the overwrite (JS reads the binding). Only
        // non-identifier chain expressions keep the keep-form re-read.
        if let Some(truthy_expr) = &self.json_leaf_truthy {
            if !is_rust_identifier(&self.code) {
                // JS truthiness on a serde_json::Value: null is falsy; false/0/""
                // are falsy; everything else (objects, arrays, non-empty strings,
                // non-zero numbers, true) is truthy. N17b: queryZDOrder returns
                // `object | false`, so a dynamic JSON leaf condition can now see
                // the boolean — use the bridge's full JS-truthiness coercion
                // instead of the old `!is_null()` approximation.
                return format!(
                    "json_to_js_bool(&{})",
                    crate::rust_translator::expr::method_recv(truthy_expr)
                );
            }
            // Fall through to the identifier's own type-based truthiness
            // (OptStr/OptNum arms below) — the binding IS the JS value.
        }
        match self.ty {
            JsType::Bool => self.code.clone(),
            // Numeric literal: constant-fold the truthiness instead of
            // emitting `(0 != 0)` / `(1 != 0)` — the former trips clippy's
            // deny-by-default `eq_op` in generated code.
            JsType::Num | JsType::Float => match Self::num_literal_truthiness(&self.code) {
                Some(t) => if t { "true" } else { "false" }.to_string(),
                None if self.ty == JsType::Num => format!("({} != 0)", self.code),
                None => format!("({} != 0.0)", self.code),
            },
            JsType::Str => format!("(!{}.is_empty())", self.code),
            // A borrow-wise `Option<&str>` read: `.as_deref()` is the
            // identity on it (clippy `needless_option_as_deref` on the
            // generated output).
            JsType::OptStr if self.borrowed_str => {
                format!("{}.is_some_and(|s| !s.is_empty())", self.code)
            }
            JsType::OptStr => format!("{}.as_deref().is_some_and(|s| !s.is_empty())", self.code),
            JsType::OptNum => format!("{}.is_some_and(|n| n != 0)", self.code),
            // Arrays are truthy unless empty (length 0) or null.
            JsType::OptStrArr if self.non_null_list => format!("(!{}.is_empty())", self.code),
            JsType::OptStrArr => format!(
                "{}.as_ref().is_some_and(|v| !v.is_empty())",
                crate::rust_translator::expr::method_recv(&self.code)
            ),
            JsType::OptList if self.non_null_list => format!("(!{}.is_empty())", self.code),
            JsType::OptList => format!(
                "{}.as_ref().is_some_and(|v| !v.is_empty())",
                crate::rust_translator::expr::method_recv(&self.code)
            ),
            // Option<struct>: truthy = Some (JS: null/undefined -> falsy).
            JsType::OptStruct => format!("({}.is_some())", self.code),
            // Option<Value>: truthy = Some (JS: null/undefined -> falsy).
            JsType::OptJson => format!("({}.is_some())", self.code),
            // Vec<Value>: truthy = non-empty.
            JsType::JsonVec => format!("(!{}.is_empty())", self.code),
            // serde_json::Value: full JS truthiness via the bridge coercion —
            // null/false/0/\"\" are falsy, {} / [] / scalars truthy. (N17b: the
            // old `!is_null()` approximation broke on queryZDOrder's
            // `object | false` return.) The prelude defaults missing
            // sub-objects to Value::Null, so a missing `{Object} data` param
            // is still falsy exactly like `undefined`. A BORROWED root
            // (`&Value` — CardJson loop var, `&Value` lib param) passes
            // bare: `&{code}` re-borrows a reference (clippy
            // needless_borrow); an owned Value local keeps the borrow.
            JsType::Json if self.borrowed_str => {
                format!("json_to_js_bool({})", self.code)
            }
            JsType::Json => format!(
                "json_to_js_bool(&{})",
                crate::rust_translator::expr::method_recv(&self.code)
            ),
            JsType::VecStr => format!("(!{}.is_empty())", self.code),
            // Vec<Option<String>>: truthy = non-empty (JS `arr && …`).
            JsType::VecOptStr => format!("(!{}.is_empty())", self.code),
            // Closure element over Vec<String> (filter/map predicate param,
            // `&String`): truthy = non-empty string (JS !!str).
            JsType::VecStrElem => format!("(!{}.is_empty())", self.code),
            JsType::StrArr => format!(
                "(!{}.is_empty())",
                crate::rust_translator::expr::method_recv(
                    &crate::rust_translator::expr::strip_slice_amp(&self.code)
                )
            ),
            JsType::StrArrRef => format!("(!{}.is_empty())", self.code),
            JsType::NumArr => format!(
                "(!{}.is_empty())",
                crate::rust_translator::expr::method_recv(&self.code)
            ),
            _ => self.code.clone(),
        }
    }

    /// Negated truthiness (JS `!x`). The operand's balanced outer layers
    /// are needless around a postfix chain (`!v.is_null()`), load-bearing
    /// around a comparison / binary — same decision as [`method_recv`].
    pub fn falsy(&self) -> String {
        crate::rust_translator::expr::neg_bare(&self.truthy())
    }

    // --- JS comparison -----------------------------------------------------

    /// JS `===` between this and another value (strict equality).
    pub fn strict_eq(&self, other: &JsValue) -> String {
        // OptStr === Str: compare as Option<&str> after Some(...)
        match (&self.ty, &other.ty) {
            // Closure parameter over Vec<String> is `&String` — deref both
            // sides (find(d => d === code): `*d == code`).
            (JsType::VecStrElem, JsType::Str) => {
                if other.code == "\"\"" {
                    format!("({}.is_empty())", self.code)
                } else {
                    format!("(*{} == {})", self.code, other.code)
                }
            }
            (JsType::Str, JsType::VecStrElem) => format!("({} == *{})", self.code, other.code),
            // VecStr element === Option<String> local (NEED_CHECK_PRODUCTS
            // some(product => product === productName)): element is &String,
            // deref to &str and compare through as_deref().
            (JsType::VecStrElem, JsType::OptStr) => {
                format!("(Some({}.as_str()) == {})", self.code, other.opt_str_ref())
            }
            (JsType::OptStr, JsType::VecStrElem) => {
                format!("({} == Some(&*{}))", self.opt_str_ref(), other.code)
            }
            (JsType::VecStrElem, JsType::VecStrElem) => {
                format!("(*{} == *{})", self.code, other.code)
            }
            (JsType::OptStr, JsType::Str) => {
                // Compare through the deref closure: `s == y` works for
                // &str params, String locals and literals alike. The
                // `as_deref() == Some(y)` form breaks on `str::as_str`
                // (unstable) for &str params and on Option<&str> vs
                // Option<&String> for String locals. A literal empty
                // string is `s.is_empty()` (clippy comparison_to_empty).
                // N48: any other operand is used AS-IS. The old path
                // re-quoted non-literal operands, turning a complex RHS
                // (`String(b?.date)` chain, `+ "suffix"` concat, regex
                // replace) into a string literal of its own code text —
                // every such comparison became never-true (create_
                // workbench531 find predicate / address+phone masking
                // checks, routes/130 filename match).
                if other.code == "\"\"" {
                    format!("({}.is_some_and(|s| s.is_empty()))", self.opt_str_ref())
                } else {
                    format!(
                        "({}.is_some_and(|s| s == {}))",
                        self.opt_str_ref(),
                        other.code
                    )
                }
            }
            (JsType::Str, JsType::OptStr) => other.strict_eq(self),
            // `as_deref()` on both sides unifies owned (`Option<String>`)
            // with borrow-wise chain reads (`Option<&str>`); it is the
            // identity on the borrowed side (opt_str_ref discriminates
            // per side).
            (JsType::OptStr, JsType::OptStr) => {
                format!("({} == {})", self.opt_str_ref(), other.opt_str_ref())
            }
            // Dynamic-JSON chain leaf vs boolean literal: the runtime leaf is
            // a JSON boolean (or null/missing). Compare the KEPT Value —
            // the as_str() extraction can't see bools. STRICT equality: JS
            // `x === true` holds exactly when the Value is Bool(true)
            // (missing -> Null == Bool(true) is false — the rollback case);
            // `x !== true` negates this wrapper (binary.rs neg_bare).
            // The old `!=` emission inverted `===` (194活体 `saved === true`
            // SKIPPED its arm; pay `success === true` skipped the log+route).
            (JsType::OptStr, JsType::Bool) if self.json_leaf_truthy.is_some() => {
                let keep = self.json_leaf_truthy.as_ref().unwrap();
                format!("({} == serde_json::Value::Bool({}))", keep, other.code)
            }
            (JsType::Bool, JsType::OptStr) if other.json_leaf_truthy.is_some() => {
                let keep = other.json_leaf_truthy.as_ref().unwrap();
                format!("({} == serde_json::Value::Bool({}))", keep, self.code)
            }
            // Dynamic-JSON chain leaf vs number literal: the runtime leaf is
            // a JSON number (or null/missing). Compare the KEPT Value —
            // `aiNotifyRes.route === 0` / `o.status?.status_id !== 1`.
            // JS `x !== n` is true whenever the Value is not exactly
            // Number(n) — missing/null -> Null != Number(n) holds.
            (JsType::OptStr, JsType::Num) if self.json_leaf_truthy.is_some() => {
                let keep = self.json_leaf_truthy.as_ref().unwrap();
                format!(
                    "({} == serde_json::Value::Number(({}).into()))",
                    keep, other.code
                )
            }
            (JsType::Num, JsType::OptStr) if other.json_leaf_truthy.is_some() => {
                let keep = other.json_leaf_truthy.as_ref().unwrap();
                format!(
                    "({} == serde_json::Value::Number(({}).into()))",
                    keep, self.code
                )
            }
            (JsType::OptNum, JsType::Num) => format!("({} == Some({}))", self.code, other.code),
            (JsType::Num, JsType::OptNum) => other.strict_eq(self),
            (JsType::OptNum, JsType::OptNum) => format!("({} == {})", self.code, other.code),
            (JsType::Str, JsType::Str) => {
                // A literal empty string is `is_empty()` (clippy
                // comparison_to_empty); any other shape keeps `==`.
                if other.code == "\"\"" {
                    format!("({}.is_empty())", self.code)
                } else {
                    format!("({} == {})", self.code, other.code)
                }
            }
            (JsType::Num, JsType::Num) => format!("({} == {})", self.code, other.code),
            // N24: `arr.length / 2 !== other.length` (routes/118) — a
            // division promotes the left side to f64; unify both numeric
            // shapes as f64.
            (JsType::Float, JsType::Num) => {
                format!(
                    "(({}) == {})",
                    self.code,
                    crate::rust_translator::expr::as_f64_paren(&other.code)
                )
            }
            (JsType::Num, JsType::Float) => {
                format!(
                    "({} == ({}))",
                    crate::rust_translator::expr::as_f64_paren(&self.code),
                    other.code
                )
            }
            (JsType::Bool, JsType::Bool) => {
                // bool == true ≡ bool; bool == false ≡ !bool (clippy
                // bool_comparison on the generated output). Strict JS
                // equality on two bools — the rewrite is exact.
                match (self.code.as_str(), other.code.as_str()) {
                    (_, "true") => format!("({})", self.code),
                    (_, "false") => format!("(!{})", self.code),
                    ("true", _) => format!("({})", other.code),
                    ("false", _) => format!("(!{})", other.code),
                    _ => format!("({} == {})", self.code, other.code),
                }
            }
            // Dynamic-JSON chain leaf vs JS `null` (translated as the `None`
            // Any-value): JS `x === null` is true when the runtime Value is a
            // JSON null (or the field is absent — undefined, approximated
            // here as null since these arrays always carry the key). Compare
            // the KEPT Value: `(keep).is_null()` where keep defaults missing
            // to Value::Null.
            (JsType::OptStr, JsType::Any)
                if self.json_leaf_truthy.is_some()
                    && (other.code == "None" || other.code == "NULL_SENTINEL") =>
            {
                let keep = self.json_leaf_truthy.as_ref().unwrap();
                format!(
                    "{}.is_null()",
                    crate::rust_translator::expr::method_recv(keep)
                )
            }
            // find-result on a JSON array vs null: Option<Value> is None or
            // Some(Null) exactly when JS sees null/undefined.
            (JsType::OptJson, JsType::Any)
                if other.code == "None" || other.code == "NULL_SENTINEL" =>
            {
                // N24: borrow — the compared Option may be read again after
                // this test (routes/118 spanMatchArray null-check chain).
                // `is_none_or` (clippy unnecessary_map_or) — the Option is
                // `Option<&Value>` after `as_ref()`, so the by-value self is
                // a Copy and the borrow still stays alive for later reads.
                format!(
                    "{}.as_ref().is_none_or(|v| v.is_null())",
                    crate::rust_translator::expr::method_recv(&self.code)
                )
            }
            // filter-result on a projection list vs null (`x?.filter(..) ==
            // null`, routes/4): None is JS undefined (the chain was absent);
            // a Some is a real (possibly EMPTY) array, which JS never treats
            // as null — so the test is exactly `is_none()`, no len check.
            (JsType::OptList, JsType::Any)
                if other.code == "None" || other.code == "NULL_SENTINEL" =>
            {
                format!(
                    "{}.is_none()",
                    crate::rust_translator::expr::method_recv(&self.code)
                )
            }
            // Mirrored: null on the left of a projection-list local.
            (JsType::Any, JsType::OptList)
                if self.code == "None" || self.code == "NULL_SENTINEL" =>
            {
                format!(
                    "{}.is_none()",
                    crate::rust_translator::expr::method_recv(&other.code)
                )
            }
            // N22b: a Vec<String> filter/find element vs JS null
            // (`filteredCodes.filter(code => code !== null)` on a string-list
            // map result — control_address_gps_limit L181). A String element
            // can never be null, so `=== null` is constantly false (the
            // caller's negation makes `!== null` constantly true).
            (JsType::VecStrElem, JsType::Any)
                if other.code == "None" || other.code == "NULL_SENTINEL" =>
            {
                "false".to_string()
            }
            (JsType::Any, JsType::VecStrElem)
                if self.code == "None" || self.code == "NULL_SENTINEL" =>
            {
                "false".to_string()
            }
            // P1d: mutable global (host.global_get -> Value) vs null literal.
            // JS `x != null` is true when the Value is not JSON null.
            (JsType::Json, JsType::Any)
                if other.code == "None" || other.code == "NULL_SENTINEL" =>
            {
                format!(
                    "{}.is_null()",
                    crate::rust_translator::expr::method_recv(&self.code)
                )
            }
            // N23g mirror: null literal on the LEFT of a JSON Value
            // (`null != orders`, create_patch.js L491) — same is_null test.
            (JsType::Any, JsType::Json) if self.code == "None" || self.code == "NULL_SENTINEL" => {
                format!(
                    "{}.is_null()",
                    crate::rust_translator::expr::method_recv(&other.code)
                )
            }
            // Plain Str local vs JS null: a helper's Str param defaults to
            // "" (null-ish), so `x === null` maps to is_empty — same
            // approximation as the Json/Null arm above.
            (JsType::Str, JsType::Any) if other.code == "None" || other.code == "NULL_SENTINEL" => {
                format!(
                    "{}.is_empty()",
                    crate::rust_translator::expr::method_recv(&self.code)
                )
            }
            // N20: a present STRUCT element vs JS null (`item != null` on a
            // borrowed list element, routes/49) — a present struct is never
            // null, so the equality test is constantly false.
            (JsType::Struct, JsType::Any)
                if other.code == "None" || other.code == "NULL_SENTINEL" =>
            {
                "false".to_string()
            }
            // Non-nullable scalar vs JS null/undefined: the Rust side is a
            // concrete `bool`/`i64`/`f64` that can never hold a JS null, so
            // `x === null` is always `false` and `x !== null` always `true`
            // (the optional-chain boolean leaf was already flattened with
            // `.unwrap_or(false)`, losing the null case — see
            // `translate_projection_chain`). Without this arm the comparison
            // would be `bool == Option<_>`, a Rust type error.
            (JsType::Bool, JsType::Any) => "false".to_string(),
            (JsType::Num | JsType::Float, JsType::Any) => "false".to_string(),
            // N19/G1: a COLLECTION vs JS null — an array (or a string list)
            // is never null in JS, so the test is always false
            // (`mobileAccessList == null`, routes/54.js).
            (JsType::JsonVec | JsType::VecStr | JsType::NumArr | JsType::StrArr, JsType::Any)
                if other.code == "None" || other.code == "NULL_SENTINEL" =>
            {
                "false".to_string()
            }
            // OptStrArr IS an `Option<Vec<String>>` (nullable JSDoc array
            // param / projection list) — JS `x == null` is the plain
            // is_none() test (189's product_name_list reassignment guard).
            (JsType::OptStrArr, JsType::Any)
                if other.code == "None" || other.code == "NULL_SENTINEL" =>
            {
                format!(
                    "{}.is_none()",
                    crate::rust_translator::expr::method_recv(&self.code)
                )
            }
            (JsType::Any, JsType::OptStrArr)
                if self.code == "None" || self.code == "NULL_SENTINEL" =>
            {
                format!(
                    "{}.is_none()",
                    crate::rust_translator::expr::method_recv(&other.code)
                )
            }
            (JsType::Any, JsType::JsonVec | JsType::VecStr | JsType::NumArr | JsType::StrArr)
                if self.code == "None" || self.code == "NULL_SENTINEL" =>
            {
                "false".to_string()
            }
            // L5b: plain string local vs number — JS loose equality coerces
            // the string via ToNumber; unparseable -> false (agent_in_province
            // all_province != 0, 45.js status_id == 1).
            (JsType::Str, JsType::Num | JsType::Float) => {
                format!(
                    "({}.parse::<f64>().ok() == Some({}))",
                    self.code,
                    crate::rust_translator::expr::as_f64(&other.code)
                )
            }
            (JsType::Num | JsType::Float, JsType::Str) => {
                format!(
                    "({}.parse::<f64>().ok() == Some({}))",
                    other.code,
                    crate::rust_translator::expr::as_f64(&self.code)
                )
            }
            (JsType::OptStr, JsType::Num | JsType::Float) => {
                format!(
                    "({}.and_then(|s| s.parse::<f64>().ok()) == Some({}))",
                    self.opt_str_ref(),
                    crate::rust_translator::expr::as_f64(&other.code)
                )
            }
            // N19/G1: an optional STRING leaf vs an optional NUMBER — JS
            // compares them numerically (ToNumber on the string), so the
            // string side parses (`rule_statuses == status_id`,
            // routes/12d9f.js). A missing side stays missing.
            (JsType::OptStr, JsType::OptNum) => {
                format!(
                    "({}.and_then(|s| s.trim().parse::<i64>().ok()) == {})",
                    self.opt_str_ref(),
                    other.code
                )
            }
            (JsType::OptNum, JsType::OptStr) => {
                format!(
                    "({} == {}.and_then(|s| s.trim().parse::<i64>().ok()))",
                    other.code,
                    self.opt_str_ref()
                )
            }

            (JsType::Num | JsType::Float, JsType::OptStr) => {
                format!(
                    "({}.and_then(|s| s.parse::<f64>().ok()) == Some({}))",
                    other.opt_str_ref(),
                    crate::rust_translator::expr::as_f64(&self.code)
                )
            }
            // Dynamic-JSON value vs a string-ish operand (L4 for-of JsonValue
            // elements compared against typed locals: `phone == blackPhonePk`).
            // Extract the string leaf from the Value; a non-string Value
            // never equals a string operand (JS === semantics).
            (JsType::Json, JsType::Str) => {
                // N48: the operand as-is — re-quoting stringified complex
                // RHS (`+ "手持告知书"` concat) made these never-true too.
                if other.code == "\"\"" {
                    format!("({}.as_str().is_some_and(|s| s.is_empty()))", self.code)
                } else {
                    format!(
                        "({}.as_str().is_some_and(|s| s == {}))",
                        self.code, other.code
                    )
                }
            }
            (JsType::Str, JsType::Json) => other.strict_eq(self),
            (JsType::Json, JsType::OptStr) => {
                format!("({}.as_str() == {})", self.code, other.opt_str_ref())
            }
            (JsType::OptStr, JsType::Json) => other.strict_eq(self),
            // A `serde_json::Value` operand vs an `Option<Value>` one (a
            // projection chain that degraded to the dynamic-JSON walk, e.g.
            // `numbers.some(n => n === order[phoneType]?.phone_access)`).
            // Option<Value> is None exactly when the chain missed — JS sees
            // `undefined`, which is `===` to nothing — so compare inside the
            // Some. Without this arm the generic fallback emits
            // `&Value == Option<Value>`, which does not type-check.
            (JsType::Json, JsType::OptJson) => format!(
                "{}.as_ref().is_some_and(|v| v == {})",
                crate::rust_translator::expr::method_recv(&other.code),
                self.code
            ),
            (JsType::OptJson, JsType::Json) => other.strict_eq(self),
            // A string operand vs a typed struct's Value-typed optional field
            // (`importData.appointment_starttime !==
            // order.import?.appointment_starttime` — the facet sub-field is
            // unknown to the schema, so the projection struct carries
            // `Option<serde_json::Value>`). JS === holds only when the Value
            // is a string AND equal — same leaf extraction as the (Json,
            // Str) arm above, one Option deeper. Without this arm the
            // fallback emits `String == Option<Value>`, which does not
            // type-check.
            (JsType::Str, JsType::OptJson) => format!(
                "{}.as_ref().and_then(|v| v.as_str()).is_some_and(|s| s == {})",
                crate::rust_translator::expr::method_recv(&other.code),
                self.code
            ),
            (JsType::OptJson, JsType::Str) => other.strict_eq(self),
            // The OptStr twin of the arm above: a dynamic-JSON chain leaf
            // (`u(g(&obj, &[K("x")]))` — Option<String>, OptStr) vs the
            // projection's Value-typed optional field (`importData.x !==
            // order.import?.x`, routes_ab7e2). JS === holds only when both
            // sides carry the SAME string: unify both as Option<&str> and
            // compare. None-vs-None (undefined === undefined) is true; a
            // non-string Value (number/null) extracts to None and JS says
            // !== — exact. Without this arm the fallback emits
            // `Option<String> == Option<Value>`, which does not type-check.
            (JsType::OptStr, JsType::OptJson) => format!(
                "({} == {}.as_ref().and_then(|v| v.as_str()))",
                self.opt_str_ref(),
                crate::rust_translator::expr::method_recv(&other.code)
            ),
            (JsType::OptJson, JsType::OptStr) => other.strict_eq(self),
            // Option local vs JS null/undefined (either sentinel): the value
            // is present. The two sentinels keep chained `!== null &&
            // !== undefined` textually distinct (clippy eq_op).
            (JsType::OptStr, JsType::Any) => format!("({}.is_some())", self.code),
            (JsType::OptNum, JsType::Any) => format!("({}.is_some())", self.code),
            (JsType::OptStruct, JsType::Any) => format!("({}.is_some())", self.code),
            (JsType::Any, JsType::OptStr) => format!("({}.is_some())", other.code),
            // `null == <struct-list element>` (65.js L14: the null literal on
            // the LEFT) — same is_some semantics as the mirrored arm above.
            (JsType::Any, JsType::OptStruct) => format!("({}.is_some())", other.code),
            _ => format!("({} == {})", self.code, other.code),
        }
    }

    /// Option operand vs the JS `null`/`undefined` literal, with the sense
    /// spelled out by the CALLER.
    ///
    /// The `strict_eq` arms for this pair emit a PRESENCE test (`is_some()`),
    /// which is what `!== null` / `!== undefined` need — the inequality path
    /// negates it. Equality must therefore ask for the complement here, or
    /// `x == null` would emit the same code as `x != null` (measured on
    /// corpus routes/79.js: `rawAmount == null` came out as
    /// `raw_amount.is_some()`, so a present amount took the null branch).
    ///
    /// JS null and undefined both collapse to `None` in the emitted Option, so
    /// `x === null` matches an `undefined` value too. That is the standing
    /// approximation for optional chains (the corpus writes
    /// `=== null || === undefined` as one test); it is exact for `== null`.
    ///
    /// Scope is deliberately narrow: only the pairs `strict_eq` answers with a
    /// bare presence test. Option<Value> / projection lists / JSON chain leaves
    /// keep their own arms, which test the KEPT value for JSON null — taking
    /// them over here would read a non-string value as absent (measured: 33
    /// files changed, most of them JSON-null tests degrading to `u(..).is_none`).
    pub fn null_compare(&self, other: &JsValue, present: bool) -> Option<String> {
        let (code, leaf) = match (&self.ty, &other.ty) {
            (JsType::OptStr | JsType::OptNum | JsType::OptStruct, JsType::Any) => {
                (self.code.as_str(), self)
            }
            (JsType::Any, JsType::OptStr | JsType::OptNum | JsType::OptStruct) => {
                (other.code.as_str(), other)
            }
            _ => return None,
        };
        if leaf.json_leaf_truthy.is_some() {
            return None;
        }
        Some(if present {
            format!("({code}.is_some())")
        } else {
            format!("({code}.is_none())")
        })
    }

    /// Constant-fold a plain numeric literal (possibly parenthesized) to its
    /// JS truthiness: `Some(v != 0)`, or `None` when `code` is not a literal.
    fn num_literal_truthiness(code: &str) -> Option<bool> {
        let t = code.trim();
        let t = t
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .map(str::trim)
            .unwrap_or(t);
        t.parse::<f64>().ok().map(|v| v != 0.0)
    }

    /// The receiver text for an `Option<&str>`-normalizing consumer site
    /// (equality, `is_some_and`, `map`, `and_then`). An owned origin
    /// (`Option<String>`) normalizes through `.as_deref()`; a borrow-wise
    /// origin (`Option<&str>` — chain reads, ref-frame bindings) already IS
    /// the normalized form, and `.as_deref()` on it is the identity (clippy
    /// `needless_option_as_deref` on the generated output).
    pub fn opt_str_ref(&self) -> String {
        if self.borrowed_str {
            self.code.clone()
        } else {
            format!("{}.as_deref()", self.code)
        }
    }

    /// Coerce to a plain (non-Option) string, JS-style: null/undefined -> "".
    pub fn unwrap_str_or_empty(&self) -> String {
        match self.ty {
            JsType::Str => self.code.clone(),
            // A borrow-wise `Option<&str>`: `.as_deref()` is the identity on
            // it (clippy `needless_option_as_deref` on the generated output);
            // `unwrap_or("")` alone has the same type and semantics.
            // The LITERAL `None::<&str>` leaf (a primitive's property read —
            // JS `num.field` is undefined): unwrapping a literal trips clippy
            // unnecessary_literal_unwrap, and the unwrap IS the answer —
            // JS `String(undefined)` coerces to `""`.
            JsType::OptStr if self.borrowed_str && self.code == "None::<&str>" => {
                "\"\"".to_string()
            }
            JsType::OptStr if self.borrowed_str => format!("{}.unwrap_or(\"\")", self.code),
            JsType::OptStr => format!("{}.as_deref().unwrap_or(\"\")", self.code),
            // Dynamic-JSON value (terminal KeyDyn `map[key]` etc.): extract
            // the string leaf; non-string JSON (object/array/null) marshals
            // as "" (JS `String(undefined)` coercion at the host boundary).
            JsType::Json => format!("{}.as_str().unwrap_or(\"\")", self.code),
            // Option<Value> (unknown-leaf chain, e.g. `order.status
            // ?.status_set_at` where the schema leaf is unresolved): borrow
            // and extract the string leaf.
            JsType::OptJson => format!(
                "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\")",
                self.code
            ),
            _ => self.code.clone(),
        }
    }

    /// Render for a `&str` parameter of a host/lib call. A literal, a
    /// borrowed reference (`borrowed_str`) and the OptStr/Json/OptJson
    /// coercions already yield `&str` and pass BARE — a leading `&`
    /// re-borrows a reference (clippy `needless_borrow` on the
    /// generated output). An owned String expression keeps the
    /// borrow: the `&String` -> `&str` deref coercion is load-bearing.
    /// The borrow keeps the historical no-parens form (`&{code}`, not
    /// `&({code})`) so golden probes and diffs stay minimal.
    pub fn str_ref_arg(&self) -> String {
        match self.ty {
            JsType::Str => {
                let t = self.code.trim();
                // A `.toString()` pass-through over a `.trim()` receiver
                // (`date.trim().toString()` — 86634) lands here as
                // `date.trim().to_string()`; the trim lowering's OWNED
                // contract (`s.trim().to_string()`, routes/107 map-element
                // marshal) reaches the same shape at a &str sink. The copy
                // is a no-op at the slot — a `.trim()`-tailed expression IS
                // a &str (`str::trim` borrows) — strip the suffix and pass
                // bare (clippy unnecessary_to_owned).
                let base = t.strip_suffix(".to_string()").unwrap_or(t);
                // A &str expression also ends in the borrowed-read forms:
                // `.unwrap_or("")` on an `Option<&str>`, `.trim()`,
                // `.as_str()`. Any expression that COMPILES with a `""`
                // default is `&str`-typed (an `Option<String>` would
                // reject the `&str` default), so the suffix test is exact.
                let ends_borrowed_read = base.ends_with(".unwrap_or(\"\")")
                    || base.ends_with(".trim()")
                    || base.ends_with(".as_str()");
                if (base.len() >= 2 && base.starts_with('"') && base.ends_with('"'))
                    || self.borrowed_str
                    || ends_borrowed_read
                {
                    if ends_borrowed_read {
                        base.to_string()
                    } else {
                        self.code.clone()
                    }
                } else {
                    format!("&{}", self.code)
                }
            }
            // A `&String` closure element: the bare ident auto-derefs at
            // a `&str` parameter (`(&**x)` is explicit_auto_deref there).
            JsType::VecStrElem => self.code.clone(),
            // These coercions yield `&str` (see `unwrap_str_or_empty`).
            JsType::OptStr | JsType::Json | JsType::OptJson => self.unwrap_str_or_empty(),
            // Unknown shapes keep the historical borrow.
            _ => format!("&{}", self.code),
        }
    }

    /// Render an ALREADY-COERCED display string (the `coerce_str` /
    /// `to_display_string` text) for a `&str` parameter. Same shape
    /// rules as [`JsValue::str_ref_arg`], for the callers that coerce
    /// first (lib facade args, route-ctor messages): literals and
    /// &str-shaped coercions pass BARE, owned-String coercions
    /// (Num/Float/Bool display, `join`, JsonVec serialization) keep the
    /// load-bearing `&String` -> `&str` borrow.
    pub fn coerced_str_arg(&self, coerced: String) -> String {
        match self.ty {
            // The display coercion already produced the &str-shaped
            // text (`unwrap_str_or_empty` formulas); re-derive it WITH
            // the borrow-aware refinement.
            JsType::OptStr | JsType::Json | JsType::OptJson => self.unwrap_str_or_empty(),
            // `(&**x)` yields `&str` — BARE.
            JsType::VecStrElem => coerced,
            // JS String(obj) display: the branch text is an
            // if-expression of `&'static str` literals — BARE.
            JsType::OptStruct => coerced,
            JsType::Str => {
                let t = coerced.trim();
                // A coercion ending in the &str unwrap formula
                // (`.as_deref().unwrap_or("")` / `.as_str().unwrap_or("")`)
                // IS a &str expression already — pass it bare; the old
                // `&x.to_string()` re-materialization trips clippy
                // unnecessary_to_owned (生成意向单
                // `newSuccess(resp.willOrderId.toString())`): the
                // `.toString()` call wraps the SAME &str unwrap formula, so
                // strip the trailing `.to_string()` before the shape check.
                let base = t.strip_suffix(".to_string()").unwrap_or(t);
                // A &str expression ends in the str-slice forms too:
                // `date.trim()` (Date.parse(d.trim().toString()), 86634).
                let ends_unwrap_str = base.ends_with(".unwrap_or(\"\")")
                    || base.ends_with(".trim()")
                    || base.ends_with(".as_str()");
                if (base.len() >= 2 && base.starts_with('"') && base.ends_with('"'))
                    || self.borrowed_str
                    || ends_unwrap_str
                {
                    if ends_unwrap_str {
                        base.to_string()
                    } else {
                        coerced
                    }
                } else {
                    format!("&{}", coerced)
                }
            }
            _ => format!("&{}", coerced),
        }
    }

    /// Render for a BY-VALUE generic sink (`serde_json::to_value`,
    /// `serde_json::to_string`): a TEMPORARY expression (chain / call /
    /// method result / literal / array literal) passes BARE — a leading
    /// `&` is clippy `needless_borrows_for_generic_args` on the generated
    /// output. A bare OWNED local identifier keeps the borrow (moving it
    /// could break later uses — the lint does not fire there); a
    /// REFERENCE identifier (borrowed_str) passes BARE.
    pub fn value_arg(&self) -> String {
        value_arg_code(&self.code, self.borrowed_str)
    }

    /// Generate a Rust expression that converts this value to a
    /// `serde_json::Value`, for marshaling args to `host.run_fn_dyn(...)`.
    /// Complex types that may not impl Serialize fall back to Null.
    pub fn to_json_value(&self) -> String {
        match self.ty {
            // A bare `Value` local is cloned, not moved: `to_json_value` is
            // used inside value-producing `||` (`result || {}`) and other
            // branch expressions, where the local stays live afterwards
            // (routes/165 reuses `result` after `Object.keys(result || {})`,
            // which would otherwise be a "borrow of moved value"). Temporary
            // expressions (json! literals, `.get().cloned().unwrap_or(..)`
            // chains) keep the bare text — cloning them would be redundant
            // and trips clippy's `redundant_clone` on the generated output.
            JsType::Json if is_rust_identifier(&self.code) => format!("{}.clone()", self.code),
            JsType::Json => self.code.clone(),
            JsType::Str => format!(
                "serde_json::Value::String({}.to_string())",
                crate::rust_translator::expr::method_recv(&self.code)
            ),
            JsType::Num => format!(
                "serde_json::Value::from({})",
                crate::rust_translator::expr::unwrap_outer_parens(&self.code)
            ),
            JsType::Bool => format!(
                "serde_json::Value::Bool({})",
                crate::rust_translator::expr::unwrap_outer_parens(&self.code)
            ),
            // Batch4 #2: a float that is integral must stay an INTEGER Value
            // (JS has one Number type; `Number("1000")` is 1000, and readers
            // use `as_i64()` on the way back).
            JsType::Float => format!(
                "js_number_value({})",
                crate::rust_translator::expr::unwrap_outer_parens(&self.code)
            ),
            // N30: a dynamic-JSON chain leaf (carries the keep form) must
            // materialise the RAW Value, not the string extraction — an
            // object/array leaf survives into the binding (routes/77
            // `area_info = entities?.area?.[0]` later reads
            // `area_info?.area_handler`; the string form collapsed the
            // whole object to Null). The keep form re-reads the same pure
            // chain, so evaluation semantics are unchanged.
            // N31 (2026-11-13, ai_gen getCertAddress): a BARE IDENTIFIER
            // binding takes precedence over the keep re-read — a variable
            // that was ASSIGNED (JS `certAddress = data.master?..` /
            // `data.cust?..`) holds the OVERWRITTEN value, while the keep
            // form re-evaluates the ORIGINAL chain (`data.identity?..`),
            // returning a stale initial value. Only non-identifier chain
            // expressions keep the N30 re-read (they carry no binding to
            // diverge from).
            JsType::OptStr
                if self.json_leaf_truthy.is_some() && !is_rust_identifier(&self.code) =>
            {
                self.json_leaf_truthy.clone().expect("checked above")
            }
            // N22: CLONE a bare Option local — the conversion may run inside
            // a loop or a value-position `||` arm while the source is read
            // again afterwards (remind_task getCallInfo: `callContactNumber`
            // per-iteration, `linkGroup` read after the `||`).
            JsType::OptStr if is_rust_identifier(&self.code) => format!(
                "{}.clone().map(|s| serde_json::Value::String(s.to_string())).unwrap_or(serde_json::Value::Null)",
                self.code
            ),
            JsType::OptStr => format!(
                "{}.map(|s| serde_json::Value::String(s.to_string())).unwrap_or(serde_json::Value::Null)",
                self.code
            ),
            JsType::OptNum => format!(
                "{}.map(serde_json::Value::from).unwrap_or(serde_json::Value::Null)",
                self.code
            ),
            JsType::Unit | JsType::Any => "serde_json::Value::Null".to_string(),
            // Route-struct (helper return): serialize it. The struct derives
            // Serialize (verify_semantic proves from_value round-trips it), so
            // to_value yields the JSON object a Rust helper returns to its
            // entry caller.
            JsType::Struct => {
                format!(
                    "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
                    crate::rust_translator::expr::unwrap_outer_parens(&self.value_arg())
                )
            }
            // For StrArr, VecStr, etc. — try to serialize, fall back to Null.
            // The bare empty-array literal `&[]` cannot infer its element
            // type through to_value — emit an empty JSON array directly.
            _ if self.code.trim() == "&[]" => "serde_json::Value::Array(Vec::new())".to_string(),
            _ => format!(
                "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
                crate::rust_translator::expr::unwrap_outer_parens(&self.value_arg())
            ),
        }
    }

    /// Generate a Rust expression of type `serde_json::Value`, for marshaling
    /// args to `host.run_fn_dyn(...)` and Rust helper direct calls.
    ///
    /// Same shape as [`Self::to_json_value`] but **always clones** a live
    /// local: these expressions sit inside an argument list where the same
    /// variable may be passed twice (`f(x, x)`), so moving it would not
    /// compile. Scalars wrap directly; everything wider serializes.
    pub fn to_value_expr(&self) -> String {
        match self.ty {
            JsType::Str => format!(
                "serde_json::Value::String({}.to_string())",
                crate::rust_translator::expr::method_recv(&self.code)
            ),
            JsType::Num => format!(
                "serde_json::Value::from({})",
                crate::rust_translator::expr::unwrap_outer_parens(&self.code)
            ),
            // Batch4 #2: integral float keeps the integer JSON shape.
            JsType::Float => format!(
                "js_number_value({})",
                crate::rust_translator::expr::unwrap_outer_parens(&self.code)
            ),
            JsType::Bool => format!(
                "serde_json::Value::Bool({})",
                crate::rust_translator::expr::unwrap_outer_parens(&self.code)
            ),
            // N30: dynamic-JSON chain leaf — keep the RAW Value (see
            // to_json_value's N30 arm).
            JsType::OptStr if self.json_leaf_truthy.is_some() => {
                self.json_leaf_truthy.clone().expect("checked above")
            }
            // Clone first: these locals are typically `mut` and stay live
            // after the call.
            // `.to_string()` (not the `Value::String` constructor) so a
            // borrow-wise `Option<&str>` read converts too.
            JsType::OptStr => format!(
                "{}.map(|s| serde_json::Value::String(s.to_string())).unwrap_or(serde_json::Value::Null)",
                self.opt_str_ref()
            ),
            JsType::OptNum => format!(
                "{}.clone().map(serde_json::Value::from).unwrap_or(serde_json::Value::Null)",
                self.code
            ),
            // Clone: the Json local typically stays live after the call.
            JsType::Json => format!("{}.clone()", self.code),
            JsType::Unit | JsType::Any => "serde_json::Value::Null".to_string(),
            // Route (helper arg), arrays, struct aliases, the bare `&[]`
            // literal: serialize, falling back to null. value_arg: temps
            // pass BARE, owned idents keep the borrow; the to_value arg
            // slot drops a self-parenthesized binary layer.
            _ => format!(
                "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
                crate::rust_translator::expr::unwrap_outer_parens(&self.value_arg())
            ),
        }
    }

    /// JS string-interpolation semantics: how this value renders inside
    /// `` `${x}` `` / `"" + x` / template literals.
    ///
    /// - Str    -> the string itself
    /// - OptStr -> `as_deref().unwrap_or("")` (null/undefined -> "undefined"/"null"
    ///   in JS; here every nullish case renders as "" — the corpus only feeds
    ///   extra/task params that are already defaulted strings)
    /// - Json   -> `.as_str().unwrap_or("")` (string leaf of a dynamic value)
    /// - OptJson -> the same, guarded through the Option
    /// - Num    -> `.to_string()`
    /// - OptNum -> `map_or(0i64...).to_string()` — JS undefined -> "undefined"
    ///   is not observed in the corpus, treat missing as 0
    /// - Bool   -> `.to_string()` ("true"/"false", same as JS)
    /// - Others -> unsupported (caller reports the pair)
    pub fn to_display_string(&self) -> Option<String> {
        match self.ty {
            JsType::Str => Some(self.code.clone()),
            // `&String` closure parameter (map/filter/some predicate bindings):
            // `&**x` yields `&str` for both the `&String` and `&&str` shapes
            // without tripping over unstable `str_as_str`. Parenthesized — a
            // method call on the coerced text (`(&**val).parse::<i64>()`)
            // must bind AFTER the derefs, not through them (create_order
            // `parseInt(val)` inside a VecStr map, N23c).
            JsType::VecStrElem => {
                // The bare ident auto-derefs everywhere the display text
                // is consumed (method receivers, `format!` args, `&str`
                // parameters); `(&**x)` is explicit_auto_deref there.
                Some(self.code.clone())
            }
            // Delegate to unwrap_str_or_empty: identical formulas, PLUS
            // the borrow-aware refinement (`.unwrap_or("")` without the
            // identity `.as_deref()` on an `Option<&str>` — clippy
            // needless_option_as_deref on the generated output).
            JsType::OptStr => Some(self.unwrap_str_or_empty()),
            JsType::Num => Some(format!(
                "{}.to_string()",
                crate::rust_translator::expr::method_recv(&self.code)
            )),
            JsType::Float => Some(format!(
                "{}.to_string()",
                crate::rust_translator::expr::method_recv(&self.code)
            )),
            JsType::OptNum => Some(format!(
                "{}.unwrap_or(0).to_string()",
                crate::rust_translator::expr::method_recv(&self.code)
            )),
            JsType::Bool => Some(format!(
                "{}.to_string()",
                crate::rust_translator::expr::method_recv(&self.code)
            )),
            // Dynamic-JSON string-leaf extraction (L3 loose typing: JS
            // `"" + resp.field`); non-string JSON approximates "".
            JsType::Json => Some(format!("{}.as_str().unwrap_or(\"\")", self.code)),
            // Nullable JSON leaf (`const p = allPhones[0]; `${p}`` where the
            // element type could not be narrowed). Same convention as above:
            // a missing / non-string value renders "".
            JsType::OptJson => Some(format!(
                "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\")",
                self.code
            )),
            // JS array-to-string: elements joined with ",".
            JsType::VecStr | JsType::StrArr => Some(format!(
                "{}.join(\",\")",
                crate::rust_translator::expr::vec_lit_as_slice(&self.code)
            )),
            JsType::JsonVec => Some(format!(
                "serde_json::to_string(&{}).unwrap_or_default()",
                self.code
            )),
            // N14: JS display semantics for a plain projection struct —
            // `String(obj)` is "[object Object]" (no corpus type defines a
            // custom toString); a missing value displays "undefined"
            // (`${order?.ai_fail_distribution_values?.[0]}` in a template).
            JsType::OptStruct => Some(format!(
                "if {}.is_some() {{ \"[object Object]\" }} else {{ \"undefined\" }}",
                self.code
            )),
            _ => None,
        }
    }

    /// Coerce into an owned `String` expression usable as a `String` operand
    /// (for concatenation results / let bindings). Same semantics as
    /// `to_display_string` but the output type is String.
    pub fn coerce_str(&self) -> Option<String> {
        self.to_display_string()
    }
}

/// Escape a JS string literal body into a Rust string literal (quoted).
pub fn rust_string_lit(s: &str) -> String {
    format!("\"{}\"", rust_escape(s))
}

/// The `other.code` used in strict_eq may already be a quoted literal.
/// Detect that; a bare identifier (a local/param name like `code`) is used
/// as-is — it is a Rust expression, NOT a string literal. Everything else
/// (single-quoted JS strings translated to bare words, etc.) is wrapped
/// with quotes after escaping.
/// True when `s` is a bare Rust identifier: [A-Za-z_][A-Za-z0-9_]*.
/// Raw identifiers (`r#type`) are legal Rust identifiers — the `r#` prefix is
/// stripped first (`#` is not a name character).
/// History: identifier operands of `===` were once re-quoted as string
/// literals (JS `x === type` silently became a never-true comparison and
/// the param binding went unreferenced — ai_gen feeTypeNameJoin / id_card
/// getArrayValue / routes/92 getAuditResult); N48 removed the last
/// re-quoting path, comparisons now always use the operand as-is.
pub(crate) fn is_rust_identifier(s: &str) -> bool {
    let s = s.strip_prefix("r#").unwrap_or(s);
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Code-shape counterpart of [`JsValue::value_arg`] for callers that
/// hold only the rendered code (plus its borrowed flag).
pub(crate) fn value_arg_code(code: &str, borrowed: bool) -> String {
    let t = code.trim();
    // Unwrap a paren-borrowed sub-expression: `&(x)` -> x.
    let base = t
        .strip_prefix("&(")
        .and_then(|s| s.strip_suffix(')'))
        .map(str::trim)
        .unwrap_or(t);
    // A bare local identifier: an OWNED binding keeps the load-bearing
    // borrow (a move could break later uses); a REFERENCE passes bare.
    // `true` / `false` are literals, not identifiers.
    if is_rust_identifier(base) && !matches!(base, "true" | "false") {
        return if borrowed {
            base.to_string()
        } else {
            format!("&({})", base)
        };
    }
    // Everything else is a TEMPORARY. An array literal drops its own
    // leading `&` (the array moves/copies by value); a typed CAST
    // (`&[] as &[&str]` — the unsize coercion) keeps it.
    if base.starts_with("&[") && !base.contains(" as ") {
        return base[1..].to_string();
    }
    base.to_string()
}

/// Render a JS string value as a `&str` argument for the jsrt helpers that
/// take CONCRETE `&str` parameters (`js_trim`, `index_of_units`,
/// `last_index_of_units`). View- and literal-shaped expressions pass as-is
/// — `&(view)` on those is clippy `needless_borrow` (c100 caught 60+ such
/// heads); an owned String binding or an owned temporary gets a single
/// `&(..)` load-bearing borrow (a bare String does not coerce to `&str`).
///
/// The Json-receiver coercion historically forced an owned copy with a
/// trailing `.to_string()`; over a `&str` parameter that copy is pure waste
/// (clippy `unnecessary_to_owned`), so the suffix is dropped here — the
/// remaining view is what the helper consumes.
pub(crate) fn js_str_ref(code: &str) -> String {
    let t = code.trim();
    // Tail-shape decision: the FINAL operation decides the Rust type.
    // `.replacen(..)` / `format!` / blocks produce owned Strings even when
    // their prefix holds a view chain (`x.as_deref().unwrap_or("").replacen(..)`).
    let view_tail = t.ends_with(".unwrap_or(\"\")")
        || t.ends_with(".as_str()")
        || t.ends_with(".as_deref()")
        || t.starts_with("AsRef::<str>::as_ref(");
    if t.starts_with('"') || t.starts_with('&') || view_tail {
        return t.to_string();
    }
    if let Some(view) = t.strip_suffix(".to_string()") {
        // A Json-receiver coercion forced an owned copy; over a `&str`
        // parameter it is pure waste (clippy unnecessary_to_owned) — the
        // remaining view chain is what the helper consumes.
        return js_str_ref(view.trim());
    }
    format!("&({t})")
}

/// Escape a raw string for embedding inside a Rust double-quoted literal.
pub fn rust_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod strict_eq_value_leak_tests {
    use super::{JsType, JsValue};

    fn v(code: &str, ty: JsType) -> JsValue {
        JsValue::new(code.to_string(), ty)
    }

    /// A string operand vs a typed struct's Value field (unknown facet
    /// sub-field, e.g. `importData.x !== order.import?.x`). The arm must
    /// extract the string leaf INSIDE the Option — a bare `==` does not
    /// type-check (`String == Option<Value>`).
    #[test]
    fn str_vs_opt_json_extracts_the_string_leaf() {
        let lhs = v(
            "u(g(&(import_data), &[K(\"appointment_starttime\")]))",
            JsType::Str,
        );
        let rhs = v(
            "order.import.as_ref().and_then(|x| x.appointment_starttime.clone())",
            JsType::OptJson,
        );
        let eq = lhs.strict_eq(&rhs);
        assert!(
            eq.contains(".as_ref().and_then(|v| v.as_str()).is_some_and(|s| s =="),
            "leaf extraction missing:\n{eq}"
        );
        assert!(
            !eq.contains(")) =="),
            "bare == collapse must not remain:\n{eq}"
        );
    }

    /// The mirrored order reaches the same arm.
    #[test]
    fn opt_json_vs_str_mirrors() {
        let lhs = v(
            "order.import.as_ref().and_then(|x| x.appointment_starttime.clone())",
            JsType::OptJson,
        );
        let rhs = v(
            "u(g(&(import_data), &[K(\"appointment_starttime\")]))",
            JsType::Str,
        );
        let eq = lhs.strict_eq(&rhs);
        assert!(
            eq.contains(".as_ref().and_then(|v| v.as_str()).is_some_and(|s| s =="),
            "mirror must use the same leaf extraction:\n{eq}"
        );
    }

    /// The real routes_ab7e2 shape: the LHS chain leaf is OptStr (a
    /// dynamic-JSON `u(g(..))` walk — Option<String>), not Str. Both sides
    /// must unify as Option<&str>; a bare `==` is
    /// `Option<String> == Option<Value>` (E0308).
    #[test]
    fn opt_str_vs_opt_json_unifies_both_sides() {
        let lhs = v(
            "u(g(&(import_data), &[K(\"appointment_starttime\")]))",
            JsType::OptStr,
        );
        let rhs = v(
            "order.import.as_ref().and_then(|x| x.appointment_starttime.clone())",
            JsType::OptJson,
        );
        let eq = lhs.strict_eq(&rhs);
        assert!(
            eq.contains(" == order.import.as_ref().and_then(|x| x.appointment_starttime.clone()).as_ref().and_then(|v| v.as_str())"),
            "one-Option-deeper extraction on the OptJson side missing:\n{eq}"
        );
        assert!(
            eq.starts_with("(u(g(&(import_data), &[K(\"appointment_starttime\")])).as_deref()"),
            "LHS must compare as Option<&str>:\n{eq}"
        );
    }

    /// The mirrored order reaches the same arm.
    #[test]
    fn opt_json_vs_opt_str_mirrors() {
        let lhs = v(
            "order.import.as_ref().and_then(|x| x.appointment_starttime.clone())",
            JsType::OptJson,
        );
        let rhs = v(
            "u(g(&(import_data), &[K(\"appointment_starttime\")]))",
            JsType::OptStr,
        );
        let eq = lhs.strict_eq(&rhs);
        assert!(
            eq.contains(".as_ref().and_then(|v| v.as_str())"),
            "mirror must keep the leaf extraction:\n{eq}"
        );
        assert!(
            eq.contains(".as_deref() == "),
            "mirror must compare the OptStr side as Option<&str>:\n{eq}"
        );
    }
}
