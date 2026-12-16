//! Identifier resolution: base translate_identifier, identifier name resolution
//! and the synthetic-constant tail. Pure move from expr.rs in two slices;
//! translate_identifier_name stays pub(crate) (stmt.rs consumer).
use super::*;

// ============================================================================
// Identifiers
// ============================================================================

pub(super) fn translate_identifier(
    id: &IdentifierReference,
    ctx: &RouteCtx,
    scope: &Scope,
    _expr: &Expression,
) -> Result<JsValue, TranslateError> {
    let name = id.name.as_str();

    // Scope locals first (innermost shadowing wins).
    match scope.lookup(name) {
        // A `code: &str` entry param / `&str` lib-fn param is a REFERENCE
        // (scope ref-set): mark borrowed_str so &str-parameter sinks pass
        // it bare instead of re-borrowing. A String local keeps the flag
        // off 鈥?its `&` is load-bearing.
        Some(VarKind::Str) => {
            let v = JsValue::new(ctx.rust_name(name), JsType::Str);
            return Ok(if scope.is_ref(name) {
                v.with_borrowed_str()
            } else {
                v
            });
        }
        Some(VarKind::Num) => return Ok(JsValue::new(ctx.rust_name(name), JsType::Num)),
        Some(VarKind::Float) => return Ok(JsValue::new(ctx.rust_name(name), JsType::Float)),
        Some(VarKind::Bool) => return Ok(JsValue::new(ctx.rust_name(name), JsType::Bool)),
        Some(VarKind::OptStr) => return Ok(JsValue::new(ctx.rust_name(name), JsType::OptStr)),
        Some(VarKind::OptNum) => return Ok(JsValue::new(ctx.rust_name(name), JsType::OptNum)),
        Some(VarKind::OptStrArr) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::OptStrArr));
        }
        // Struct-list local (e.g. `attr_list`): bare reference keeps the
        // list type 鈥?truthiness/length work like OptStrArr; find/some/
        // filter dispatch on the VarKind directly (receiver translation
        // re-enters translate_identifier, so the VarKind must survive).
        Some(VarKind::OptStructList { root, path, owned }) => {
            let v = JsValue::new(ctx.rust_name(name), JsType::OptList)
                .with_elem_chain(root.clone(), path.clone());
            return Ok(if *owned { v.with_non_null_list() } else { v });
        }
        // find-result element local (e.g. `fkbObj`): bare reference is
        // Option<elem>; member access via finish_chain; truthiness =
        // is_some (JsType::OptStruct).
        Some(VarKind::StructElemOwned { root, path }) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::OptStruct)
                .with_elem_chain(root.clone(), path.clone()));
        }
        // S2 typed entry binding: bare use is the Option<Struct> itself —
        // truthiness = is_some; member access resolves through finish_chain's
        // TypedStruct arm.
        Some(VarKind::TypedStruct { .. }) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::OptStruct));
        }
        // P3-3b: a boundary-struct local — bare use is the Option<S_..>
        // itself: truthiness = is_some (JS null/undefined read falsy); member
        // access resolves through finish_chain's BoundaryStruct arm.
        Some(VarKind::BoundaryStruct { .. }) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::OptStruct));
        }
        // P3-3c-2 (ident payloads): a transport-row payload local — the
        // ownED struct value. A JS object literal is always truthy;
        // JSON.stringify(x) serializes through serde (the stringify
        // fallback); the transport call passes `&x` at its own arm.
        Some(VarKind::PayloadStruct { .. }) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::Struct).with_always_truthy());
        }
        // P3-3c: a generic transport payload (`&P`) — only JSON.stringify
        // consumes it; the value passes as the reference itself.
        Some(VarKind::GenericSer) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::GenSer));
        }
        // Closure parameter over a struct list 鈥?inside the predicate the
        // parameter is a reference to the element; bare use only happens
        // inside the predicate body which we translate separately, but map
        // it for robustness (truthiness of the param).
        // borrowed_str: the Rust binding IS `&Elem`, so value-taking sinks
        // pass it BARE 鈥?`serde_json::to_value(&(item))` re-borrows a
        // reference (clippy needless_borrows_for_generic_args); moving a
        // `&T` is a Copy, always safe for a per-iteration param.
        Some(VarKind::ClosureElemRef { .. }) => {
            // A borrowed element of a PRESENT list can never be JS
            // null/undefined 鈥?mark always-truthy so `item != null` folds
            // to true instead of emitting `.is_some()` on a plain
            // reference (routes/49 filter predicates).
            return Ok(JsValue::new(ctx.rust_name(name), JsType::Struct)
                .with_always_truthy()
                .with_borrowed_str());
        }
        // Closure parameter over Vec<String> 鈥?`&String` reference inside
        // iter().find(|d| ...). Strict_eq handles the comparison.
        Some(VarKind::ClosureStrElem) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::VecStrElem));
        }
        Some(VarKind::VecStr) => return Ok(JsValue::new(ctx.rust_name(name), JsType::VecStr)),
        Some(VarKind::StrSet) => return Ok(JsValue::new(ctx.rust_name(name), JsType::StrSet)),
        Some(VarKind::StrMap) => return Ok(JsValue::new(ctx.rust_name(name), JsType::StrMap)),
        Some(VarKind::JsonMap) => return Ok(JsValue::new(ctx.rust_name(name), JsType::JsonMap)),
        Some(VarKind::Operator { .. }) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::Any));
        }
        Some(VarKind::Extra) => return Ok(JsValue::new(ctx.rust_name(name), JsType::Any)),
        // An `&serde_json::Value` lib-fn param is a REFERENCE (ref-set):
        // chain roots and truthiness pass it bare. An owned Value local
        // (the default) keeps the `&` builders.
        Some(VarKind::JsonValue) => {
            let v = JsValue::new(ctx.rust_name(name), JsType::Json);
            return Ok(if scope.is_ref(name) {
                v.with_borrowed_str()
            } else {
                v
            });
        }
        // pair_split result 鈥?bare use is rare (the corpus only member-accesses
        // the configured keys, which go through finish_chain); opaque JSON.
        Some(VarKind::SplitPair { .. }) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::Json));
        }
        // literal-const local 鈥?a `&str` JSON-text local; use it directly.
        Some(VarKind::JsonTextLocal) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::Str).with_borrowed_str());
        }
        // iter_callback callback param 鈥?a &Value card object; bare reference
        // only appears as a chain root (member access goes through
        // finish_chain's CardJson arm).
        Some(VarKind::CardJson) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::Json).with_borrowed_str());
        }
        // The OWNED element sibling (map-writes / thunk LIST / entries
        // value binding): a bare use is a moved `Value`, not a `&Value`.
        Some(VarKind::CardJsonOwned) => return Ok(JsValue::new(ctx.rust_name(name), JsType::Json)),
        // JSON-array find result (Option<Value>) and filter result
        // (Vec<Value>) locals 鈥?bare references carry their types.
        Some(VarKind::JsonFindOpt) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::OptJson));
        }
        Some(VarKind::JsonVec) => return Ok(JsValue::new(ctx.rust_name(name), JsType::JsonVec)),
        // JSON-chain leaf local 鈥?bare references read the bound
        // Option<String> (the string extraction), zero regression for
        // string uses; member access goes through finish_chain's JsonLeaf
        // arm which re-reads the kept Value. The recorded raw Value chain
        // is ALSO re-attached as `json_leaf_truthy` so consumers that need
        // the VALUE rather than the string extraction still see it: the
        // for-of array-iteration arm (`for (const item of
        // salesProductsList)`) and `Array.isArray(x)` both dispatch on
        // `json_leaf_truthy.is_some()`.
        Some(VarKind::JsonLeaf { keep }) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::OptStr)
                .with_json_leaf_truthy(format!("{}.unwrap_or(serde_json::Value::Null)", keep)));
        }
        Some(VarKind::Projection { .. }) => {
            // A bare projection reference (`order` alone) 鈥?used only as the
            // root of member chains; a bare use is opaque in M1, except for
            // truthiness: the struct always exists at runtime, so
            // `order ? a : b` folds its condition to `true` instead of
            // emitting the identifier where a `bool` is expected.
            return Ok(JsValue::new(ctx.rust_name(name), JsType::Any).with_always_truthy());
        }
        // Bare alias reference: Option<struct> value; truthiness is is_some.
        // Chains built on it are resolved in finish_chain via the recorded
        // path.
        Some(VarKind::ProjectionAlias { .. }) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::OptStruct));
        }
        Some(VarKind::Opaque) => return Ok(JsValue::new(ctx.rust_name(name), JsType::Any)),
        // `Vec<Option<String>>` local 鈥?`map` over a projection struct list
        // whose leaf is a nullable string. Only `.length` is meaningful as a
        // member; anything else is rejected in `finish_chain`.
        Some(VarKind::VecOptStr) => {
            return Ok(JsValue::new(ctx.rust_name(name), JsType::VecOptStr));
        }
        // A `clear_method` callback's counting receiver exists only as the
        // receiver of its own conditional method 鈥?it has no value.
        Some(VarKind::TemplateClear) => {
            return Err(TranslateError::unsupported(
                "template_clear_receiver",
                format!("`{name}` used as a value"),
            ));
        }
        None => {}
    }

    // `[runtime_globals]`: identifiers the JS runtime injects (project data 鈥?    // a request-code parameter, a preview flag, ...). Each carries the Rust
    // expression and JsType it lowers to.
    if let Some(g) = crate::runtime_globals::global(name) {
        let ty = parse_js_type(&g.js_type).ok_or_else(|| {
            TranslateError::unsupported(
                "runtime_global_type",
                format!("{name}: unknown js_type `{}`", g.js_type),
            )
        })?;
        return Ok(JsValue::new(g.rust_expr.clone(), ty));
    }

    // `[[constants.time]]` 鈥?inlined numeric literals (project data).
    if let Some(ms) = crate::runtime_globals::time_ms(name) {
        return Ok(JsValue::num(ms));
    }

    // `undefined` 鈥?JS undefined value. Maps to None (Any-typed: usable as
    // the nullish alternate of a ternary, which widens to the consequent's
    // Option type; bare uses elsewhere stay rejected by type dispatch).
    if name == "undefined" {
        return Ok(JsValue::new("None", JsType::Any));
    }

    // `NaN` / `Infinity` — JS number literals reached as free identifiers
    // (create_workbench531 `let remain = NaN` / `remain = NaN`). Not scope
    // locals, not capture targets; they are Float constants. NaN keeps its
    // identity through arithmetic (`x + NaN` is NaN) and any `==`/`<`
    // comparison folds to false, exactly JS.
    if name == "NaN" {
        return Ok(JsValue::new("f64::NAN", JsType::Float));
    }
    if name == "Infinity" {
        return Ok(JsValue::new("f64::INFINITY", JsType::Float));
    }

    // P1.8: a `[template_builder]` instance (`const t = new TemplateFunc()`).
    // Every method the class exposes is inlined at the CALL SITE (see
    // `translate_template_method`), which is intercepted on the receiver NAME
    // before this function runs 鈥?so reaching here means the instance is used
    // as a plain value, and the corpus only ever PASSES it around (the entry
    // hands `template` down to its helpers as an argument). The builder is
    // stateless, so the placeholder value is never observed: an empty string
    // marshals into every argument position (`Dynamic`, `Value::String`, a
    // `String` local) without inventing a Rust type for the class.
    if ctx.template_vars.borrow().contains_key(name) {
        return Ok(JsValue::new("\"\"", JsType::Str));
    }

    // P1c: data-driven const lookup (imported consts with literal values).
    // P1d: mutable globals read via host.global_get("module:name").
    if let Some(info) = ctx.const_lookup.get(name) {
        match info.kind.as_str() {
            "global" => {
                return Ok(JsValue::new(
                    format!("host.global_get(\"{}\")", info.code),
                    JsType::Json,
                ));
            }
            "num" => return Ok(JsValue::new(info.code.clone(), JsType::Num)),
            "str" => return Ok(JsValue::new(info.code.clone(), JsType::Str)),
            "bool" => return Ok(JsValue::new(info.code.clone(), JsType::Bool)),
            "float" => return Ok(JsValue::new(info.code.clone(), JsType::Float)),
            // L5a: file-level array/object consts.
            // All-string arrays inline as an owned Vec<String> so
            // `.includes` / `.some` / `.length` / indexing walk the typed
            // vec; heterogeneous arrays and literal objects inline as a
            // `serde_json::json!` Value (member access via the JSON chain).
            "str_arr" => return Ok(JsValue::new(info.code.clone(), JsType::VecStr)),
            "json" => return Ok(JsValue::new(info.code.clone(), JsType::Json)),
            _ => {}
        }
    }

    identifier_or_global_tail(name)
}
// ============================================================================

/// N28 tail shared by `translate_identifier` and `translate_identifier_name`:
/// whitelisted free-global reads (identifiers the corpus references but
/// never defines are runtime environment facts 鈥?`host.global_get` hands
/// back the global's Value, Null when absent; names not in
/// `[host] free_global_reads` keep failing), then the unknown-identifier
/// diagnostic.
pub(super) fn identifier_or_global_tail(name: &str) -> Result<JsValue, TranslateError> {
    if crate::host_table::is_free_global_read(name) {
        return Ok(JsValue::new(
            format!("host.global_get(\"{name}\")"),
            JsType::Json,
        ));
    }

    Err(TranslateError::unknown_call(
        name,
        format!("identifier: {}", name),
    ))
}

pub(crate) fn translate_identifier_name(
    name: &str,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // Reuse identifier logic through a synthetic check.
    if scope.contains(name) || crate::runtime_globals::is_param(name) {
        return translate_identifier_synthetic(name, ctx, scope);
    }
    if let Some(ms) = crate::runtime_globals::time_ms(name) {
        return Ok(JsValue::num(ms));
    }
    identifier_or_global_tail(name)
}

pub(super) fn translate_identifier_synthetic(
    name: &str,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    match scope.lookup(name) {
        Some(VarKind::Str) => {
            let v = JsValue::new(ctx.rust_name(name), JsType::Str);
            Ok(if scope.is_ref(name) {
                v.with_borrowed_str()
            } else {
                v
            })
        }
        Some(VarKind::Num) => Ok(JsValue::new(ctx.rust_name(name), JsType::Num)),
        Some(VarKind::Float) => Ok(JsValue::new(ctx.rust_name(name), JsType::Float)),
        Some(VarKind::Bool) => Ok(JsValue::new(ctx.rust_name(name), JsType::Bool)),
        Some(VarKind::OptStr) => Ok(JsValue::new(ctx.rust_name(name), JsType::OptStr)),
        Some(VarKind::OptNum) => Ok(JsValue::new(ctx.rust_name(name), JsType::OptNum)),
        Some(VarKind::OptStrArr) => Ok(JsValue::new(ctx.rust_name(name), JsType::OptStrArr)),
        Some(VarKind::OptStructList { root, path, owned }) => {
            let v = JsValue::new(ctx.rust_name(name), JsType::OptList)
                .with_elem_chain(root.clone(), path.clone());
            Ok(if *owned { v.with_non_null_list() } else { v })
        }
        Some(VarKind::StructElemOwned { root, path }) => {
            Ok(JsValue::new(ctx.rust_name(name), JsType::OptStruct)
                .with_elem_chain(root.clone(), path.clone()))
        }
        // S2 typed entry binding — see the sibling above.
        Some(VarKind::TypedStruct { .. }) => {
            Ok(JsValue::new(ctx.rust_name(name), JsType::OptStruct))
        }
        // P3-3b — see the sibling above.
        Some(VarKind::BoundaryStruct { .. }) => {
            Ok(JsValue::new(ctx.rust_name(name), JsType::OptStruct))
        }
        // P3-3c-2 (ident payloads) — see the sibling above.
        Some(VarKind::PayloadStruct { .. }) => {
            Ok(JsValue::new(ctx.rust_name(name), JsType::Struct).with_always_truthy())
        }
        // P3-3c — see the sibling above.
        Some(VarKind::GenericSer) => Ok(JsValue::new(ctx.rust_name(name), JsType::GenSer)),
        Some(VarKind::ClosureElemRef { .. }) => {
            // See the sibling above: always present, always truthy.
            Ok(JsValue::new(ctx.rust_name(name), JsType::Struct).with_always_truthy())
        }
        Some(VarKind::ClosureStrElem) => Ok(JsValue::new(ctx.rust_name(name), JsType::VecStrElem)),
        Some(VarKind::VecStr) => Ok(JsValue::new(ctx.rust_name(name), JsType::VecStr)),
        Some(VarKind::StrSet) => Ok(JsValue::new(ctx.rust_name(name), JsType::StrSet)),
        Some(VarKind::StrMap) => Ok(JsValue::new(ctx.rust_name(name), JsType::StrMap)),
        Some(VarKind::JsonMap) => Ok(JsValue::new(ctx.rust_name(name), JsType::JsonMap)),
        Some(VarKind::Operator { .. }) => Ok(JsValue::new(ctx.rust_name(name), JsType::Any)),
        Some(VarKind::Extra) => Ok(JsValue::new(ctx.rust_name(name), JsType::Any)),
        Some(VarKind::JsonValue) => {
            let v = JsValue::new(ctx.rust_name(name), JsType::Json);
            Ok(if scope.is_ref(name) {
                v.with_borrowed_str()
            } else {
                v
            })
        }
        Some(VarKind::SplitPair { .. }) => Ok(JsValue::new(ctx.rust_name(name), JsType::Json)),
        // literal-const local 鈥?a `&str` JSON-text local; use it directly.
        Some(VarKind::JsonTextLocal) => {
            Ok(JsValue::new(ctx.rust_name(name), JsType::Str).with_borrowed_str())
        }
        // iter_callback callback param 鈥?&Value card object (a reference).
        Some(VarKind::CardJson) => {
            Ok(JsValue::new(ctx.rust_name(name), JsType::Json).with_borrowed_str())
        }
        // The OWNED element sibling: a moved `Value`.
        Some(VarKind::CardJsonOwned) => Ok(JsValue::new(ctx.rust_name(name), JsType::Json)),
        Some(VarKind::JsonFindOpt) => Ok(JsValue::new(ctx.rust_name(name), JsType::OptJson)),
        Some(VarKind::JsonVec) => Ok(JsValue::new(ctx.rust_name(name), JsType::JsonVec)),
        // JSON-chain leaf local 鈥?bare use reads the bound Option<String>,
        // but the recorded raw Value chain is re-attached as
        // `json_leaf_truthy` so downstream consumers that need the VALUE
        // rather than the string extraction still see it: the for-of
        // array-iteration arm (`for (const item of salesProductsList)`) and
        // `Array.isArray(x)` both dispatch on `json_leaf_truthy.is_some()`.
        Some(VarKind::JsonLeaf { keep }) => Ok(JsValue::new(ctx.rust_name(name), JsType::OptStr)
            .with_json_leaf_truthy(format!("{}.unwrap_or(serde_json::Value::Null)", keep))),
        Some(VarKind::Projection { .. }) => {
            Ok(JsValue::new(ctx.rust_name(name), JsType::Any).with_always_truthy())
        }
        Some(VarKind::ProjectionAlias { .. }) => {
            Ok(JsValue::new(ctx.rust_name(name), JsType::OptStruct))
        }
        Some(VarKind::Opaque) => Ok(JsValue::new(ctx.rust_name(name), JsType::Any)),
        // `Vec<Option<String>>` local 鈥?see `translate_identifier`.
        Some(VarKind::VecOptStr) => Ok(JsValue::new(ctx.rust_name(name), JsType::VecOptStr)),
        // Counting receiver of a `clear_method` callback 鈥?no value.
        Some(VarKind::TemplateClear) => Err(TranslateError::unsupported(
            "template_clear_receiver",
            format!("`{name}` used as a value"),
        )),
        None => {
            // P1.8: a `[template_builder]` instance 鈥?see `translate_identifier`
            // (stateless: only ever passed around, so the value is a placeholder).
            if ctx.template_vars.borrow().contains_key(name) {
                return Ok(JsValue::new("\"\"", JsType::Str));
            }
            if crate::runtime_globals::is_param(name) {
                Ok(JsValue::new(ctx.rust_name(name), JsType::Str))
            } else {
                Err(TranslateError::unknown_call(
                    name,
                    format!("identifier: {}", name),
                ))
            }
        }
    }
}
