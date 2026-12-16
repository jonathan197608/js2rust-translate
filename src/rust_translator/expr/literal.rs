//! Array / object literal lowering (typed Vec<String>, JSON Vec<Value>,
//! object-literal to serde_json) plus the diagnostic variant-name helper.
//! Pure move from expr.rs; json_array_value stays pub(crate) (stmt.rs).
use super::*;

// ============================================================================
// Array expressions (M2 batch3)
// ============================================================================

/// Translate an array literal.
///
/// Three shapes occur in the corpus:
/// 1. **all string literals** `["a", "b"]` -> `&["a", "b"]` (JsType::StrArr)
///    — zero allocation; `.includes(x)` compiles to an `iter().any` test.
/// 2. **dynamic elements** `[order.master, order.slave1]`, `` [`t:${x}`] ``
///    -> `vec![a, b]` (JsType::VecStr) — owned, supports `.push()`.
/// 3. **empty array** `[]` — only meaningful as the `|| []` / `?? []`
///    null-fallback; typed `VecStr` with code `&[]`-like empty vec so
///    `translate_logical` can pair it with an `OptStrArr` operand.
///
/// Element types must be Str or OptStr (coerced to owned String via
/// `unwrap_or("")`); mixing anything else is rejected — arrays of objects
/// (104.js `[{...}, {...}]` actual literals) would need struct typing and
/// are not needed for this batch (its literal is member accesses, not objs).
pub(super) fn translate_array_expr(
    arr: &ArrayExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    expr: &Expression,
) -> Result<JsValue, TranslateError> {
    // Spread element present (e.g. `[...(order.attr_info?.attr_list || []),
    // ...[{...}]]` in 82处理完成.js): translate the whole array into a
    // dynamic serde_json::Value array (JsType::Json) so it can be handed
    // to objectArrayToScript / JSON.stringify. The Rust emission is a
    // block expression: push each spread source's elements, then the
    // literal elements, and wrap in Value::Array.
    let has_spread = arr
        .elements
        .iter()
        .any(|el| matches!(el, ArrayExpressionElement::SpreadElement(_)));
    // A JSON-ish element among otherwise-string elements (`[a, b, obj]`,
    // `[[a, b], obj]`) cannot be a flat Vec<String> either — route it to the
    // dynamic-JSON array builder, the same lowering spread arrays get.
    //
    // NB: numeric elements are deliberately NOT listed here. A pure-number
    // literal (`[0, 10, 35]`) must stay `Vec<i64>` so `.includes()` / index
    // arithmetic keep working; admitting Num/OptNum would divert it to the
    // JSON builder and break `.includes` (routes/167) besides emitting bare
    // integer literals into a `Vec<Value>`. Mixed Bool (`[true, name]`) still
    // needs the JSON path.
    let has_json_elem = {
        let mut found = false;
        for el in arr.elements.iter() {
            if let Some(e) = el.as_expression() {
                if let Ok(v) = translate_expr(e, ctx, scope) {
                    if matches!(
                        v.ty,
                        JsType::Json
                            | JsType::Any
                            | JsType::OptJson
                            | JsType::OptStruct
                            | JsType::JsonVec
                            | JsType::Bool
                    ) {
                        found = true;
                        break;
                    }
                }
            }
        }
        found
    };
    if has_json_elem && !arr.elements.is_empty() {
        return translate_array_expr_json(arr, ctx, scope, expr);
    }
    if has_spread {
        // Single spread of a plain string list — `[...new Set(src)]`,
        // `[...nos]`. JS copies the iterable, so a Vec<String> clone is
        // exact, and it keeps the string type (`.join`, `.includes`,
        // for-of) that a JSON array would lose.
        if arr.elements.len() == 1 {
            if let ArrayExpressionElement::SpreadElement(spread) = &arr.elements[0] {
                // `[...new Set(src)]` — the inner `new Set(...)` already
                // dedups; translate it directly.
                if let Ok(v) = translate_expr(&spread.argument, ctx, scope) {
                    match v.ty {
                        JsType::StrSet | JsType::VecStr => {
                            return Ok(JsValue::new(format!("{}.clone()", v.code), JsType::VecStr));
                        }
                        JsType::StrArr | JsType::StrArrRef => {
                            return Ok(JsValue::new(
                                format!(
                                    "{}.iter().map(|s| s.to_string()).collect::<Vec<String>>()",
                                    crate::rust_translator::expr::strip_slice_amp(&v.code)
                                ),
                                JsType::VecStr,
                            ));
                        }
                        JsType::OptStrArr => {
                            return Ok(JsValue::new(
                                format!("{}.unwrap_or_default()", v.code),
                                JsType::VecStr,
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        return translate_array_expr_json(arr, ctx, scope, expr);
    }

    // All-string-literal fast path.
    let mut all_str_lits = true;
    for el in arr.elements.iter() {
        if !matches!(el, ArrayExpressionElement::StringLiteral(_)) {
            all_str_lits = false;
            break;
        }
    }
    if all_str_lits {
        let items: Vec<String> = arr
            .elements
            .iter()
            .map(|el| match el {
                ArrayExpressionElement::StringLiteral(lit) => rust_string_lit(&lit.value),
                _ => unreachable!(),
            })
            .collect();
        // `[]` empty: also StrArr (`&[]`), pairs with `|| []` fallbacks.
        return Ok(JsValue::new(
            format!("&[{}]", items.join(", ")),
            JsType::StrArr,
        ));
    }

    // All-number-literal fast path (e.g. `[0, 27, 42, 60].includes(status_id)`).
    let mut all_num_lits = true;
    for el in arr.elements.iter() {
        if !matches!(el, ArrayExpressionElement::NumericLiteral(_)) {
            all_num_lits = false;
            break;
        }
    }
    if all_num_lits {
        let items: Vec<String> = arr
            .elements
            .iter()
            .map(|el| match el {
                ArrayExpressionElement::NumericLiteral(lit) => {
                    format!("{}i64", lit.value as i64)
                }
                _ => unreachable!(),
            })
            .collect();
        return Ok(JsValue::new(
            format!("&[{}]", items.join(", ")),
            JsType::NumArr,
        ));
    }

    // Dynamic elements. Two unification strategies, decided by whether the
    // literal carries any string-literal member (`"lit", var}` mixes
    // `&'static str` with `String` unless the variable side borrows):
    //
    // - HAS a literal member: every Str/OptStr member borrows to `&str`
    //   (Str: `&var`; OptStr: `var.as_deref().unwrap_or("")`) so the vec
    //   infers as Vec<&str>. The vec is consumed in the same statement
    //   (iter/map/push), so NLL keeps the borrows alive.
    // - NO literal member (all-variable `[a, b]` / `[format!(..), x]`):
    //   members stay OWNED (String) — pre-existing behaviour; borrowing
    //   here would break the `Vec<String>` sinks (`extend`, typed locals,
    //   `collect::<Vec<String>>`) and put dangling borrows on owned
    //   temporaries (`&format!(..)` → `&String` that dies at the `;`).
    let has_str_literal_member = arr.elements.iter().any(|el| match el.as_expression() {
        Some(e) => match translate_expr(e, ctx, scope) {
            Ok(v) => matches!(v.ty, JsType::Str) && v.code.starts_with('"'),
            Err(_) => false,
        },
        None => false,
    });
    let mut items: Vec<String> = Vec::with_capacity(arr.elements.len());
    for el in arr.elements.iter() {
        match el {
            ArrayExpressionElement::Elision(_) => {
                // Sparse slot — corpus has none; treat as "".
                items.push("\"\"".to_string());
            }
            ArrayExpressionElement::SpreadElement(_) => {
                return Err(unsupported("array_spread_element", ctx, expr));
            }
            _ => {
                let e = el
                    .as_expression()
                    .ok_or_else(|| unsupported("array_element_form", ctx, expr))?;
                let v = translate_expr(e, ctx, scope)?;
                let owned = match v.ty {
                    // Str next to string literals borrows: `vec!["order",
                    // "form_type", form_type]` unifies as Vec<&str>. An
                    // all-variable vec keeps Str owned (see the strategy
                    // note above).
                    JsType::Str if has_str_literal_member && !v.code.starts_with('"') => {
                        format!("&{}", v.code)
                    }
                    JsType::Str => v.code,
                    // OptStr element: `unwrap_or_default` gives "" for None.
                    // Clone first — the source local usually outlives the
                    // literal (`[a, b]` then `a` reused below), and
                    // `unwrap_or_default` takes the Option by value.
                    // `.to_string()` when the read is borrow-wise
                    // (`Option<&str>`): the slot wants an owned String.
                    JsType::OptStr if v.borrowed_str => {
                        format!("{}.unwrap_or_default().to_string()", v.code)
                    }
                    // OptStr next to string literals: borrow the string out
                    // (`as_deref` → `&str`, `unwrap_or("")` for None) so the
                    // vec unifies as Vec<&str> (workbench531 landlord /
                    // store_name formula sites). The all-variable vec keeps
                    // the owned clone form.
                    JsType::OptStr if has_str_literal_member => {
                        format!("{}.as_deref().unwrap_or(\"\")", v.code)
                    }
                    JsType::OptStr => format!("{}.clone().unwrap_or_default()", v.code),
                    // A JSON element among string elements (`[[a, b], obj]`
                    // or a returned object literal). The whole literal can no
                    // longer be a flat Vec<String>; defer to the dynamic-JSON
                    // array builder (serde_json::Value::Array), which the
                    // array-typed contexts (JsonVec params, JSON payloads)
                    // accept.
                    JsType::Json
                    | JsType::Any
                    | JsType::OptJson
                    | JsType::OptStruct
                    | JsType::Bool => {
                        let text = arr.span.source_text(ctx.source);
                        return Err(TranslateError::unsupported("array_element_type_json", text));
                    }
                    // A literal mixing scalar kinds (`[sum, arr]` — a number
                    // next to a `Vec<String>`) fits neither `Vec<String>` nor
                    // `Vec<i64>`; build a dynamic JSON array instead of
                    // failing. Same destination the JSON-ish element pre-pass
                    // above uses.
                    JsType::Num
                    | JsType::Float
                    | JsType::OptNum
                    | JsType::NumArr
                    | JsType::StrArr
                    | JsType::StrArrRef
                    | JsType::VecStr
                    | JsType::OptStrArr => {
                        return translate_array_expr_json(arr, ctx, scope, expr);
                    }
                    _ => {
                        return Err(TranslateError::unsupported(
                            "array_element_type",
                            format!(
                                "element: {} at L{}",
                                v.ty.name(),
                                line_of(ctx.source, arr.span.start)
                            ),
                        ));
                    }
                };
                items.push(owned);
            }
        }
    }
    Ok(JsValue::new(
        format!("vec![{}]", items.join(", ")),
        JsType::VecStr,
    ))
}

/// Translate an array literal containing spread elements into a dynamic
/// `serde_json::Value` array (JsType::Json).
///
/// Corpus shape (82处理完成.js / 183.js):
///   [...(order.attr_info?.attr_list || []), ...[{attr_name, attr_value}]]
///
/// Emitted Rust is a block expression:
/// ```text
/// {
///     let mut v: Vec<serde_json::Value> = Vec::new();
///     // for each spread source:
///     if let Some(list) = <optlist code> {
///         v.extend(serde_json::to_value(&list)
///             .unwrap_or(serde_json::Value::Null)
///             .as_array().cloned().unwrap_or_default());
///     }
///     // literal elements pushed via json_value_runtime
///     v.push(serde_json::json!({...}));
///     serde_json::Value::Array(v)
/// }
/// ```
///
/// Supported spread sources:
/// - OptList (projection struct list, e.g. `order.attr_info?.attr_list`):
///   borrow-serialize to Value and extend the elements.
/// - JsType::Json (a serde_json::Value array from another expression):
///   extend with its array elements.
/// - StrArr/OptStrArr/VecStr/NumArr: to_value + extend.
///
/// Literal (non-spread) elements must translate via json_value_runtime
/// (objects/arrays/strings/numbers/templates).
pub(super) fn translate_array_expr_json(
    arr: &ArrayExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    _expr: &Expression,
) -> Result<JsValue, TranslateError> {
    json_array_value(arr, ctx, scope)
}

/// Build a dynamic-JSON array (`Vec<serde_json::Value>`) from an array
/// literal, whatever its element types.
///
/// Unlike the plain `vec![...]` path (which requires every element to coerce
/// to an owned `String`), every element here is serialized through
/// `json_value_runtime`, so numbers, booleans, nested literals and dynamic
/// `Value` elements all work. Spread is supported for the shapes listed
/// above. This is the P2 hook #8 body: a heterogeneous literal that L1
/// cannot type as `Vec<String>`.
pub(crate) fn json_array_value(
    arr: &ArrayExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let mut stmts: Vec<String> = Vec::new();
    // B5d pass 4: track whether every element is a plain `push` (no
    // spread / sparse elision) so the whole literal can be emitted as
    // a single `vec![...]` — removes clippy::vec_init_then_push on the
    // output. Any spread falls back to the statement-level push shape.
    let mut pure_elems: Vec<String> = Vec::new();
    let mut all_pure = true;
    for el in arr.elements.iter() {
        match el {
            ArrayExpressionElement::SpreadElement(spread) => {
                // A spread element cannot appear inside a `vec![]`
                // literal, so the push/extend shape is kept.
                all_pure = false;
                let arg = &spread.argument;
                // Array/object literal spread source (e.g. `...[{attr_name,
                // attr_value}]`): serialize directly as a json! array —
                // translate_expr would treat it as a Vec<String> literal
                // and reject the object elements.
                if matches!(
                    arg,
                    Expression::ArrayExpression(_) | Expression::ObjectExpression(_)
                ) {
                    let val = json_value_runtime(arg, ctx, scope)?;
                    stmts.push(format!(
                        "    if let Some(list) = {}.as_array() {{ v.extend(list.iter().cloned()); }}",
                        val
                    ));
                    continue;
                }
                let v = translate_expr(arg, ctx, scope)?;
                match v.ty {
                    // Projection struct list (e.g. `order.attr_info?.attr_list`
                    // or its `|| []` fallback). to_value() serializes the
                    // Option<Vec<Facet>> to a JSON array (None -> Null).
                    JsType::OptList => {
                        stmts.push(format!(
                            "    if let Some(list) = {} {{ v.extend(serde_json::to_value(&list).unwrap_or(serde_json::Value::Null).as_array().cloned().unwrap_or_default()); }}",
                            v.code
                        ));
                    }
                    JsType::Json => {
                        stmts.push(format!(
                            "    if let Some(list) = {}.as_array() {{ v.extend(list.iter().cloned()); }}",
                            v.code
                        ));
                    }
                    // Vec<Value> local (JsonVec): elements are already
                    // Values — extend directly (routes/86
                    // `[...feeQueryParam, ...attr.crm_req_code.split(",")]`).
                    JsType::JsonVec => {
                        stmts.push(format!("    v.extend({}.iter().cloned());", v.code));
                    }
                    JsType::StrArr
                    | JsType::OptStrArr
                    | JsType::VecStr
                    | JsType::StrSet
                    | JsType::StrArrRef
                    | JsType::NumArr => {
                        stmts.push(format!(
                            "    v.extend(serde_json::to_value({}).unwrap_or(serde_json::Value::Null).as_array().cloned().unwrap_or_default());",
                            v.value_arg()
                        ));
                    }
                    // N21: spread of a STRING — JS iterates its characters
                    // (`[...press_keys]`, routes/117). Each char becomes a
                    // 1-char string element.
                    JsType::Str | JsType::OptStr => {
                        let chars_src = if v.ty == JsType::OptStr {
                            v.unwrap_str_or_empty()
                        } else {
                            v.code.clone()
                        };
                        stmts.push(format!(
                            "    v.extend({}.chars().map(|c| serde_json::Value::String(c.to_string())));",
                            chars_src
                        ));
                    }
                    _ => {
                        return Err(TranslateError::unsupported(
                            "spread_source_type",
                            format!("spread of {}", v.ty.name()),
                        ));
                    }
                }
            }
            ArrayExpressionElement::Elision(_) => {
                // Sparse slot -> JSON null.
                stmts.push("    v.push(serde_json::Value::Null);".to_string());
                pure_elems.push("serde_json::Value::Null".to_string());
            }
            el => {
                let e = el.as_expression().ok_or_else(|| {
                    TranslateError::unsupported(
                        "spread_array_element_form",
                        "non-expression element in spread array",
                    )
                })?;
                // json_value_runtime always yields a `Value` expression, so
                // it can be pushed onto the `Vec<serde_json::Value>` here.
                let val = json_value_runtime(e, ctx, scope)?;
                stmts.push(format!("    v.push({});", val));
                pure_elems.push(val.to_string());
            }
        }
    }
    let body = if all_pure {
        format!("serde_json::Value::Array(vec![{}])", pure_elems.join(", "))
    } else {
        format!(
            "{{\n    let mut v: Vec<serde_json::Value> = Vec::new();\n{}\n    serde_json::Value::Array(v)\n}}",
            stmts.join("\n")
        )
    };
    Ok(JsValue::new(body, JsType::Json))
}

pub(super) fn expr_variant_name(expr: &Expression) -> &'static str {
    match expr {
        Expression::ArrayExpression(_) => "array",
        Expression::ObjectExpression(_) => "object",
        Expression::ArrowFunctionExpression(_) => "arrow_function",
        Expression::ConditionalExpression(_) => "ternary",
        Expression::NewExpression(_) => "new",
        _ => "other",
    }
}

/// Translate a JS object literal `{key: value, ...}` into a
/// `serde_json::Value` expression (JsType::Json).
///
/// Supported value types: string literals, number literals, boolean
/// literals, null, template literals (no interpolation), variable refs
/// (Str/OptStr/Num/OptNum/Bool), nested objects/arrays, and member-access
/// chains (OptStr/Str/Num).
///
/// Spread (`{...obj}`) is NOT supported — it needs merge semantics.
///
/// Keys: static identifiers (`foo:`), string literals (`"foo":`), and
/// numeric literal keys (`123:`) are all accepted; computed keys are not.
///
/// Shape: `o([("k", v), ...])` — a call, not the `serde_json::json!` macro.
/// Macro token trees are opaque to rustfmt/prettyplease, so a 350-key map
/// stayed one unbounded line; a call wraps normally.
pub(super) fn translate_object_expr(
    obj: &ObjectExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    expr: &Expression,
) -> Result<JsValue, TranslateError> {
    // P3-3a (B-plan): inside a lib fn whose declared return is a boundary
    // struct, an object literal emits the STRUCT LITERAL directly — every
    // property value translated ONCE into its declared field type (the
    // `field_typed_expr` extraction primitive over the value's own JsValue,
    // or a nested pass-through). No `o([..])` Value, no boundary re-parse.
    // Guards: spread/computed keys and shorthand cannot guarantee the
    // declared shape statically — they fall through to the Value path (the
    // `lib_return_expr` fallback arm then assembles from the Value, same
    // typed-extraction primitive).
    if let Some(fields) = ctx_active_ret_struct_fields(ctx) {
        let all_plain = obj
            .properties
            .iter()
            .all(|p| matches!(p, ObjectPropertyKind::ObjectProperty(_)));
        // Shorthand `{a}` has no value expression to lift — exclude here
        // (try_struct_literal would find the key but no prop.value binding).
        let all_static_keys = obj.properties.iter().all(|p| match p {
            ObjectPropertyKind::ObjectProperty(prop) => {
                matches!(
                    prop.key,
                    PropertyKey::StaticIdentifier(_) | PropertyKey::StringLiteral(_)
                ) && !prop.shorthand
            }
            ObjectPropertyKind::SpreadProperty(_) => false,
        });
        if all_plain && all_static_keys {
            if let Some(v) = try_struct_literal(obj, &fields, ctx, scope)? {
                return Ok(v);
            }
        }
    }
    // Empty object: `{}` -> o([])
    if obj.properties.is_empty() {
        return Ok(JsValue::new("o([])", JsType::Json));
    }

    // Spread form: `{"_id": id, ...item}` (util.js ES bulk mapping) or
    // `{...failConfig, score: score}` (ai.js getFailureDetail). `o([..])`
    // cannot merge a runtime entry list, so lower to a runtime-built
    // serde_json::Map: the spread source clones its entries in place (JS
    // ignores a null/undefined spread — as_object() yields None), then the
    // literal keys insert OVER them, preserving source order.
    // A computed key (`{[col.Name]: col.Value}`, routes/119.js) needs the
    // same builder: `o` takes static `&str` keys only.
    let has_computed_key = obj.properties.iter().any(|p| {
        matches!(p, ObjectPropertyKind::ObjectProperty(p)
        if !matches!(
            p.key,
            PropertyKey::StaticIdentifier(_)
                | PropertyKey::StringLiteral(_)
                | PropertyKey::NumericLiteral(_)
        ))
    });
    if obj
        .properties
        .iter()
        .any(|p| matches!(p, ObjectPropertyKind::SpreadProperty(_)))
        || has_computed_key
    {
        let mut stmts: Vec<String> = Vec::new();
        for prop in obj.properties.iter() {
            match prop {
                ObjectPropertyKind::SpreadProperty(s) => {
                    let v = translate_expr(&s.argument, ctx, scope)?;
                    let guard = match v.ty {
                        // An owned Value temporary (`failConfig` element).
                        JsType::Json => format!("({}).as_object()", v.code),
                        // An optional Value (`item?.[k]` chain result).
                        JsType::OptJson => {
                            format!("({}).as_ref().and_then(|v| v.as_object())", v.code)
                        }
                        // N18a: a projection struct spreads by serializing it —
                        // the derived Serialize keeps the graphql field names
                        // as JSON keys, so the merge is exact
                        // (`{...order.master, phoneType: "master"}`,
                        // routes/30; `{...clonedAttrList[0]}`, routes/183).
                        JsType::Struct => format!(
                            "serde_json::to_value({}).ok().and_then(|v| v.as_object().cloned())",
                            v.value_arg()
                        ),
                        JsType::OptStruct => format!(
                            "({}).as_ref().and_then(|x| serde_json::to_value(x).ok()).and_then(|v| v.as_object().cloned())",
                            v.code
                        ),
                        // A dynamic-JSON leaf statically typed as an optional
                        // string (`orderData["客户信息"]`,
                        // create_order::preAddUserInfo) carries the object as
                        // JSON text at runtime: parse and merge. A non-object
                        // value contributes nothing — that slot always holds
                        // the facet object (JS would spread a string's index
                        // keys, which the corpus never asks for).
                        JsType::OptStr => format!(
                            "serde_json::from_str::<serde_json::Value>({}).ok().and_then(|v| v.as_object().cloned())",
                            v.unwrap_str_or_empty()
                        ),
                        other => {
                            return Err(TranslateError::unsupported(
                                "object_spread_source",
                                format!("spread of {}", other.name()),
                            ));
                        }
                    };
                    stmts.push(format!(
                        "    if let Some(m) = {guard} {{ __obj.extend(m.clone()); }}"
                    ));
                }
                ObjectPropertyKind::ObjectProperty(p) => {
                    let (key_code, val_code) = match &p.key {
                        PropertyKey::StaticIdentifier(id) => {
                            let k = id.name.to_string();
                            let v = object_literal_value(&p.value, k.clone(), ctx, scope)?;
                            (format!("{}.to_string()", rust_string_lit(&k)), v)
                        }
                        PropertyKey::StringLiteral(s) => {
                            let k = s.value.to_string();
                            let v = object_literal_value(&p.value, k.clone(), ctx, scope)?;
                            (format!("{}.to_string()", rust_string_lit(&k)), v)
                        }
                        PropertyKey::NumericLiteral(n) => {
                            let k = n.value.to_string();
                            let v = object_literal_value(&p.value, k.clone(), ctx, scope)?;
                            (format!("{}.to_string()", rust_string_lit(&k)), v)
                        }
                        // Computed key: JS ToPropertyKey on the runtime value.
                        // `PropertyKey` inherits the Expression variants, so a
                        // `[expr]` key arrives as whatever the inner expression
                        // is (e.g. `StaticMemberExpression` for `[col.Name]`).
                        other => {
                            let Some(e) = other.as_expression() else {
                                return Err(TranslateError::unsupported(
                                    "object_computed_key",
                                    snippet(ctx, expr),
                                ));
                            };
                            let kv = translate_expr(e, ctx, scope)?;
                            let code = match kv.ty {
                                JsType::Str => format!("({}).to_string()", kv.code),
                                JsType::OptStr => format!("({}).unwrap_or_default()", kv.code),
                                JsType::Num | JsType::Float | JsType::OptNum => {
                                    format!("({}).to_string()", kv.code)
                                }
                                JsType::Json | JsType::Any | JsType::OptJson => format!(
                                    "({k}).as_str().map(|s| s.to_string()).unwrap_or_else(|| ({k}).to_string())",
                                    k = kv.code
                                ),
                                _ => {
                                    return Err(TranslateError::unsupported(
                                        "object_computed_key",
                                        format!("key type: {}", kv.ty.name()),
                                    ));
                                }
                            };
                            let v = object_literal_value(&p.value, String::new(), ctx, scope)?;
                            (code, v)
                        }
                    };
                    stmts.push(format!("    __obj.insert({key_code}, {val_code});"));
                }
            }
        }
        let body = format!(
            "{{\n    let mut __obj = serde_json::Map::new();\n{}\n    serde_json::Value::Object(__obj)\n}}",
            stmts.join("\n")
        );
        return Ok(JsValue::new(body, JsType::Json));
    }

    let mut items: Vec<String> = Vec::with_capacity(obj.properties.len());
    for prop in obj.properties.iter() {
        let p = match prop {
            ObjectPropertyKind::ObjectProperty(p) => p,
            ObjectPropertyKind::SpreadProperty(_) => {
                return Err(TranslateError::unsupported(
                    "object_spread",
                    "spread in object literal",
                ));
            }
        };
        let key = match &p.key {
            PropertyKey::StaticIdentifier(id) => id.name.to_string(),
            PropertyKey::StringLiteral(s) => s.value.to_string(),
            PropertyKey::NumericLiteral(n) => n.value.to_string(),
            _ => {
                return Err(TranslateError::unsupported(
                    "object_computed_key",
                    snippet(ctx, expr),
                ));
            }
        };
        let val_code = object_literal_value(&p.value, key.clone(), ctx, scope)?;
        items.push(format!("({}, {})", rust_string_lit(&key), val_code));
    }
    Ok(JsValue::new(
        format!("o([{}])", items.join(", ")),
        JsType::Json,
    ))
}

/// One object-literal property value as a `serde_json::Value` expression.
/// Static literals become `Value::from(..)` / `Value::Null`; dynamic leaves
/// translate and borrow-serialize (or pass the Value through verbatim).
pub(super) fn object_literal_value(
    value: &Expression<'_>,
    key: String,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<String, TranslateError> {
    let val_code = match value {
        // Static leaves: the destination is always a `Value`, so `.into()`
        // infers the right `From` impl.
        Expression::StringLiteral(lit) => format!("{}.into()", rust_string_lit(&lit.value)),
        Expression::NumericLiteral(lit) => format!("{}.into()", lit.value),
        Expression::BooleanLiteral(lit) => format!("{}.into()", lit.value),
        Expression::NullLiteral(_) => "serde_json::Value::Null".to_string(),
        Expression::TemplateLiteral(tl) if tl.expressions.is_empty() => {
            let s: String = tl.quasis.iter().map(|q| q.value.raw.as_str()).collect();
            format!("{}.into()", rust_string_lit(&s))
        }
        Expression::ObjectExpression(_) | Expression::ArrayExpression(_) => {
            // Nested literal: reuse json_value_runtime, which emits a Value
            // expression for both static and dynamic nesting.
            json_value_runtime(value, ctx, scope)?
        }
        _ => {
            // Dynamic leaf: translate and borrow-serialize.
            let v = translate_expr(value, ctx, scope)?;
            match v.ty {
                JsType::Str
                | JsType::OptStr
                | JsType::Num
                | JsType::OptNum
                | JsType::Float
                | JsType::Bool
                | JsType::StrArr
                | JsType::OptStrArr
                | JsType::VecStr
                | JsType::StrArrRef
                | JsType::NumArr => format!("sv(&({}))", v.code),
                // N19/G4: a JSON ARRAY as an object value (`{号码类型: xs}`
                // over a JSON list, routes/54.js). `sv` serializes the vec
                // into a JSON array, exactly like the JS literal.
                JsType::JsonVec => format!("sv(&({}))", v.code),
                // `Json` leaves are Values already, but the old `json!`
                // lowering **serialized by reference** — a named local was
                // never moved into the literal. `sv(&..)` keeps that: `json!`
                // on an owned `Value` is a deep copy too, never a move.
                JsType::Json => format!("sv(&({}))", v.code),
                JsType::Any | JsType::Struct | JsType::Unit | JsType::OptList => {
                    format!("sv(&({}))", v.code)
                }
                // L2-1: the leftovers are the JSON-ish shapes whose static
                // form is not a scalar (`JsonVec` / `StructArr` /
                // `OptJson` / `OptStruct` / `Opaque`). A JS object value
                // accepts any of them; serialize through `sv` — the same
                // lowering the `Any` arm above already uses, so the
                // relaxation adds no new code shape.
                _ if ctx.l2.get().json_object_value => format!("sv(&({}))", v.code),
                _ => {
                    return Err(TranslateError::unsupported(
                        "object_value_type",
                        format!("{}: {}", key, v.ty.name()),
                    ));
                }
            }
        }
    };
    Ok(val_code)
}

/// P3-3a: the ACTIVE boundary-return field table, if this ctx translates
/// a lib fn whose declared return is a boundary struct.
pub(super) fn ctx_active_ret_struct_fields(
    ctx: &RouteCtx,
) -> Option<std::collections::BTreeMap<String, String>> {
    let ret = ctx.lib_ret.borrow();
    match ret.as_ref()? {
        crate::rust_translator::env::LibRetKind::Struct { .. } => {
            ctx.lib_ret_struct_fields.borrow().clone()
        }
        _ => None,
    }
}

/// P3-3a: emit the object literal AS the declared boundary struct literal.
/// Every property value translates into its field's declared type via the
/// shared typed-extraction primitive; a property whose key is absent from
/// the field table, or whose value needs a shape the primitive does not
/// carry, returns  (the caller falls back to the Value path).
fn try_struct_literal(
    obj: &ObjectExpression<'_>,
    fields: &std::collections::BTreeMap<String, String>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<JsValue>, TranslateError> {
    let struct_name = match ctx.lib_ret.borrow().as_ref() {
        Some(crate::rust_translator::env::LibRetKind::Struct { name }) => name.clone(),
        _ => return Ok(None),
    };
    let mut parts: Vec<String> = Vec::with_capacity(fields.len());
    // Every declared field must be present in the literal (a missing field
    // has no JS-side source to read; the declared struct has no default).
    // The literal must also carry NO extra keys (an undeclared key would be
    // silently dropped by a struct literal — reject instead).
    for p in &obj.properties {
        let Some(prop) = p.as_property() else {
            return Ok(None);
        };
        let k = match &prop.key {
            PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
            PropertyKey::StringLiteral(s) => Some(s.value.to_string()),
            _ => None,
        };
        if !fields.contains_key(k.as_deref().unwrap_or("\0")) {
            return Ok(None);
        }
    }
    'outer: for (key, field_ty) in fields {
        let (ident, _) = crate::boundary_emit::field_ident(key);
        if ident.is_empty() {
            return Ok(None);
        }
        for p in &obj.properties {
            let Some(prop) = p.as_property() else {
                continue;
            };
            let k = match &prop.key {
                PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
                PropertyKey::StringLiteral(s) => Some(s.value.to_string()),
                _ => None,
            };
            if k.as_deref() != Some(key.as_str()) {
                continue;
            }
            // The property value: translate ONCE, then lift into the field
            // type (typed direct; Value-domain leaves fall back to None ->
            // the caller's Value path).
            let v = super::translate_expr(&prop.value, ctx, scope)?;
            if let Some(lifted) = lift_to_field_ty(&v, field_ty)? {
                parts.push(format!("{ident}: {lifted}"));
                continue 'outer;
            }
            return Ok(None);
        }
        // A declared field with no literal property: not derivable here.
        return Ok(None);
    }
    let code = format!(
        "{struct_name} {{\n        {}\n    }}",
        parts.join(",\n        ")
    );
    Ok(Some(JsValue::new(code, JsType::Struct)))
}

/// Lift one translated JsValue into the declared field type.
fn lift_to_field_ty(v: &JsValue, field_ty: &str) -> Result<Option<String>, TranslateError> {
    use crate::boundary_sig::{ScalarKind, Shape};
    let shape = Shape::parse(field_ty);
    // The value's Rust expression must produce the declared type: accept
    // when the JsType matches the shape's scalar kind, else None.
    let ok = match (&shape, &v.ty) {
        (Shape::Scalar(ScalarKind::Str), JsType::Str) => Some(v.code.clone()),
        (Shape::Scalar(ScalarKind::Str), JsType::OptStr) => {
            Some(format!("{}.unwrap_or_default()", v.code))
        }
        (Shape::Scalar(ScalarKind::I64), JsType::Num) => Some(v.code.clone()),
        (Shape::Scalar(ScalarKind::I64), JsType::OptNum) => {
            Some(format!("{}.unwrap_or(0)", v.code))
        }
        (Shape::Scalar(ScalarKind::F64), JsType::Float) => Some(v.code.clone()),
        (Shape::Scalar(ScalarKind::Bool), JsType::Bool) => Some(v.code.clone()),
        (Shape::Opt(inner), JsType::OptStr)
            if matches!(**inner, Shape::Scalar(ScalarKind::Str)) =>
        {
            Some(v.code.clone())
        }
        (Shape::Opt(inner), JsType::Str) if matches!(**inner, Shape::Scalar(ScalarKind::Str)) => {
            Some(format!("Some({})", v.code))
        }
        (Shape::Opt(inner), JsType::OptNum)
            if matches!(**inner, Shape::Scalar(ScalarKind::I64)) =>
        {
            Some(v.code.clone())
        }
        (Shape::Opt(inner), JsType::Num) if matches!(**inner, Shape::Scalar(ScalarKind::I64)) => {
            Some(format!("Some({})", v.code))
        }
        // Value-domain leaves: the shared extraction primitive from the
        // value's json rendering.
        _ => {
            return Ok(None);
        }
    };
    Ok(ok)
}
