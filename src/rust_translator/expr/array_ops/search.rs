// Array-search lowering (find/some/filter/findIndex, JSON-vec and CardJson forms). Moved verbatim from array_ops.rs.
use super::super::*;
use super::*;

/// Supported corpus shapes:
/// - `attr_list.find(item => item.attr_name === "副宽包")`
///   receiver: projection struct list (JsType::OptList with elem_chain, or a
///   VarKind::OptStructList local). Result: Option<elem> — the decl binds a
///   `VarKind::StructElemOwned` so `fkbObj.attr_value` re-resolves through
///   the projection walk. Rust: `.as_ref().and_then(|v| v.iter().find(...).cloned())`.
/// - `(verifyCode || "").split(',').find(d => d === code)`
///   receiver: Vec<String>. Rust: `.iter().find(|d| *d == code).cloned()`
///   -> Option<String> (OptStr).
/// - `attrList?.some(item => item.attr_name === "x")` -> bool.
///   Rust: `.as_ref().is_some_and(|v| v.iter().any(...))`.
/// - `list.filter(item => item.f === "x")` -> same list shape (OptList,
///   elem_chain preserved) so `.length` and further chains work.
///   Rust: `.as_ref().map(|v| v.iter().filter(...).cloned().collect::<Vec<_>>())`
///   wrapped for nullable receivers; non-null Vec fields get `Some(v.iter()...)`
///   via the same adapter (Option<Vec<_>> result either way).
///
/// The 3-param dedup idiom: `.filter((value, index, self) =>
/// self.indexOf(value) === index)` (control_repeat_order verify L71). Only
/// the exact shape is accepted — three identifier params named freely, body
/// exactly `<self>.indexOf(<value>) === <index>` (either comparison order,
/// `===` or `==`). The lowering is receiver-agnostic: an element is kept
/// exactly when its first occurrence IS the current position.
pub(in crate::rust_translator::expr) fn dedup_idiom(
    recv: &JsValue,
    method: &str,
    arrow: &oxc::ast::ast::ArrowFunctionExpression<'_>,
) -> Option<JsValue> {
    if method != "filter" {
        return None;
    }
    let items = &arrow.params.items;
    if items.len() != 3 {
        return None;
    }
    let names: Vec<String> = items
        .iter()
        .map(|it| it.pattern.get_identifier_name().map(|n| n.to_string()))
        .collect::<Option<Vec<_>>>()?;
    let (value, index, self_name) = (&names[0], &names[1], &names[2]);
    let body = arrow.get_expression()?;
    let Expression::BinaryExpression(bin) = body else {
        return None;
    };
    if !matches!(
        bin.operator,
        oxc::ast::ast::BinaryOperator::StrictEquality | oxc::ast::ast::BinaryOperator::Equality
    ) {
        return None;
    }
    let is_indexof = |e: &Expression| match e {
        Expression::CallExpression(c) => {
            matches!(&c.callee, Expression::StaticMemberExpression(m)
                if m.property.name.as_str() == "indexOf"
                    && matches!(&m.object, Expression::Identifier(id) if id.name.as_str() == self_name))
                && c.arguments.len() == 1
                && matches!(c.arguments[0].as_expression(), Some(Expression::Identifier(id)) if id.name.as_str() == value)
        }
        _ => false,
    };
    let is_index =
        |e: &Expression| matches!(e, Expression::Identifier(id) if id.name.as_str() == index);
    let ok = (is_indexof(&bin.left) && is_index(&bin.right))
        || (is_index(&bin.left) && is_indexof(&bin.right));
    if !ok {
        return None;
    }
    let out_ty = match recv.ty {
        JsType::VecStr => JsType::VecStr,
        _ => JsType::JsonVec,
    };
    Some(JsValue::new(
        format!(
            "{{ let __src = {recv}; __src.iter().enumerate().filter(|e| \
             __src.iter().position(|y| y == e.1) == Some(e.0)).map(|e| e.1.clone())\
             .collect::<Vec<_>>() }}",
            recv = recv.code,
        ),
        out_ty,
    ))
}

pub(in crate::rust_translator::expr) fn translate_array_search(
    recv: &JsValue,
    method: &str,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 23.1.3.9 find — first-match, None when absent.
    // S1 anchor (emitted): ES 23.1.3.29 some — any(), empty list false.
    // S1 anchor (emitted): ES 23.1.3.6 every — all(), empty list true.
    // S1 anchor (emitted): ES 23.1.3.8 filter — predicate filter.
    // S1 anchor (emitted): ES 23.1.3.10 findIndex — first position, -1 when
    // absent. Registered: the callback receives only the element (index/array
    // tail params unimplemented — corpus predicates take one param).
    // The single argument must be a non-async arrow function.
    let arg = args
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported(
                format!("{}_arg_form", method),
                "expected an arrow function argument",
            )
        })?;
    // N18b: `.filter(Boolean)` — the canonical "drop the falsy entries"
    // idiom (routes/118 L264 `str.split(..).filter(Boolean)`). `Boolean` is
    // not a callback here; it means "keep the truthy elements", so lower it
    // to the receiver's own truthiness test with the same result type the
    // predicate form would produce.
    if let Expression::Identifier(id) = arg {
        if id.name.as_str() == "Boolean" && method == "filter" {
            return match recv.ty {
                JsType::VecStr | JsType::StrArr | JsType::StrSet => Ok(JsValue::new(
                    format!(
                        "{}.into_iter().filter(|__v: &String| !__v.is_empty()).collect::<Vec<String>>()",
                        crate::rust_translator::expr::method_recv(&recv.code)
                    ),
                    JsType::VecStr,
                )),
                JsType::JsonVec => Ok(JsValue::new(
                    format!(
                        "{}.into_iter().filter(|__v| json_to_js_bool(__v)).collect::<Vec<serde_json::Value>>()",
                        crate::rust_translator::expr::method_recv(&recv.code)
                    ),
                    JsType::JsonVec,
                )),
                JsType::Json => Ok(JsValue::new(
                    format!(
                        "{}.as_array().cloned().unwrap_or_default().into_iter().filter(|__v| json_to_js_bool(__v)).collect::<Vec<serde_json::Value>>()",
                        crate::rust_translator::expr::method_recv(&recv.code)
                    ),
                    JsType::JsonVec,
                )),
                JsType::OptStrArr => Ok(JsValue::new(
                    format!(
                        "{}.as_ref().map(|__v| __v.iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<String>>()).unwrap_or_default()",
                        crate::rust_translator::expr::method_recv(&recv.code)
                    ),
                    JsType::VecStr,
                )),
                _ => Err(TranslateError::unsupported(
                    "filter_boolean_recv",
                    format!("receiver: {}", recv.ty.name()),
                )),
            };
        }
    }
    let arrow = match arg {
        Expression::ArrowFunctionExpression(arrow) => {
            if arrow.r#async {
                return Err(TranslateError::unsupported(
                    format!("{}_async_predicate", method),
                    "async arrow predicates are not supported",
                ));
            }
            arrow
        }
        _ => {
            return Err(TranslateError::unsupported(
                format!("{}_predicate_form", method),
                format!(
                    "arg is not an arrow function: {} [{}]",
                    expr_variant_name(arg),
                    snippet(ctx, arg)
                ),
            ));
        }
    };

    // The 3-param dedup idiom — `.filter((v, i, self) => self.indexOf(v) === i)`
    // (control_repeat_order verify L71). Only the exact shape is accepted;
    // the lowering is receiver-agnostic: first-occurrence test by linear
    // scan (`indexOf` returns -1 when missing, which can never equal the
    // iteration index, so `position() == Some(i)` matches exactly).
    if let Some(dedup) = dedup_idiom(recv, method, arrow) {
        return Ok(dedup);
    }

    // Receiver kinds:
    // 1. Struct list — JsType::OptList with elem_chain (projection chain
    //    value or OptStructList local). Element = projection struct.
    // 2. String vec — JsType::VecStr (split result). Element = String.
    // 3. JSON vec — JsType::JsonVec (a filter result / declared local).
    //    Element = serde_json::Value.
    // 4. JSON Value — JsType::Json (a JsonValue param that is expected to
    //    be an array at runtime, e.g. `(file_list || []).some(...)` in
    //    附件替换.js). Element = &Value (CardJson).
    match (&recv.ty, &recv.elem_chain) {
        (JsType::OptList, Some((src_root, path))) => {
            translate_struct_list_search(recv, method, arrow, src_root, path, ctx, scope)
        }
        (JsType::VecStr, _) => translate_vec_str_search(recv, method, arrow, ctx, scope),
        (JsType::JsonVec, _) => {
            let r = translate_json_vec_search(recv, method, arrow, ctx, scope);
            json_search_await_fallback(r, recv, method, arrow, ctx, scope)
        }
        (JsType::Json, _) => {
            let r = translate_json_search(recv, method, arrow, ctx, scope);
            json_search_await_fallback(r, recv, method, arrow, ctx, scope)
        }
        _ => Err(TranslateError::unsupported(
            format!("{}_recv_type", method),
            format!("receiver: {}", recv.ty.name()),
        )),
    }
}

/// N12b: a `filter` whose predicate calls a helper that translated to an
/// async Rust fn (a sync JS helper still gets `async fn … -> Result<…>`) —
/// the closure lowering rejects the injected `.await` (`filter_pred_await`).
/// Lower to a block-expression loop instead: `{ let mut v = Vec::new(); for
/// item in iter { if <pred> { v.push(item); } } v }`. A block expression may
/// await, so the helper call keeps its natural `.await?`.
///
/// Same shape for `some` (routes/164.js `auditCalls.some(c => c.resp !==
/// null && isAuditFailed(c.resp))` — `isAuditFailed` is a file-top-level
/// helper, i.e. an async Rust fn): `{ let mut __some = false; for item in
/// iter { if <pred> { __some = true; break; } } __some }`.
///
/// And `find` (func/create_workbench531.js `houses.find(h => match(..) &&
/// unitMatch(..) ..)` — the const-arrow `match`/`unitMatch` helpers hoist
/// to async Rust fns): `{ let mut __found: Option<serde_json::Value> =
/// None; for item in iter { if <pred> { __found = Some(item); break; } }
/// __found }` — OptJson, the same result type the closure-based `find`
/// produces, so `|| null` / `?.member` reads keep working downstream.
pub(in crate::rust_translator::expr) fn json_search_await_fallback(
    r: Result<JsValue, TranslateError>,
    recv: &JsValue,
    method: &str,
    arrow: &ArrowFunctionExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let Err(e) = r else { return r };
    if !matches!(method, "filter" | "some" | "find")
        || e.feature_name() != format!("{method}_pred_await")
    {
        return Err(e);
    }
    let js_param = single_arrow_param(arrow, method)?;
    let mut pred_scope = scope.clone();
    pred_scope.push();
    // The loop below iterates `.cloned()` (await inside the predicate needs
    // an owned binding — the future cannot borrow the iterator's `&Value`
    // across the await), so the predicate param is an OWNED Value. Declare
    // CardJsonOwned: chain_card_json then emits the real `g(&t, ..)` borrow
    // on member reads (a CardJson declaration here emitted the borrowed-root
    // form `g(t, ..)` — E0308, the iterator yields owned Values).
    pred_scope.declare(&js_param, VarKind::CardJsonOwned);
    let param = ctx.rust_name(&js_param);
    let (pred, _) = translate_arrow_block(arrow, method, ctx, &mut pred_scope)?;
    let pred_code = pred_bool_allow_await(&pred, method, ctx, arrow.span)?;
    let iter = match recv.ty {
        JsType::Json => format!("({}).as_array().cloned().unwrap_or_default()", recv.code),
        JsType::JsonVec => format!("({}).iter().cloned()", recv.code),
        _ => return Err(e),
    };
    match method {
        "filter" => Ok(JsValue::new(
            format!(
                "{{ let mut __filtered: Vec<serde_json::Value> = Vec::new(); for {param} in {iter} {{ if {pred_code} {{ __filtered.push({param}); }} }} __filtered }}"
            ),
            JsType::JsonVec,
        )),
        "some" => Ok(JsValue::new(
            format!(
                "{{ let mut __some = false; for {param} in {iter} {{ if {pred_code} {{ __some = true; break; }} }} __some }}"
            ),
            JsType::Bool,
        )),
        "find" => Ok(JsValue::new(
            format!(
                "{{ let mut __found: Option<serde_json::Value> = None; for {param} in {iter} {{ if {pred_code} {{ __found = Some({param}); break; }} }} __found }}"
            ),
            JsType::OptJson,
        )),
        _ => unreachable!(),
    }
}

/// find/some/filter/findIndex on a `Vec<serde_json::Value>` (JsonVec) —
/// a dynamic-JSON array: a filter() result local, or a getPushAIValue
/// return bound as Vec via `[... ]`-style constructs. The element is a
/// full JSON object: bind the predicate param as CardJson so `item.field`
/// resolves through the same `.get("field")` chain walker.
pub(in crate::rust_translator::expr) fn translate_json_vec_search(
    recv: &JsValue,
    method: &str,
    arrow: &ArrowFunctionExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // Shared CardJson-element prologue (single param + bare-param truthiness
    // shortcut + predicate lowering) — see cardjson_search_pred above.
    let (param, pred_code) = cardjson_search_pred(arrow, method, ctx, scope)?;

    let out_code = match method {
        // `iter()` yields `&Value`; find/any/filter pass `&&Value` to the
        // closure. Bind as `|param|` (&Value) — do NOT use `|&param|` (Value
        // is not Copy; `|&param|` moves out of a reference).
        "find" => format!(
            "{}.iter().find(|{param}| {pred}).cloned()",
            recv.code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "some" => format!(
            "{}.iter().any(|{param}| {pred})",
            recv.code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "every" => format!(
            "{}.iter().all(|{param}| {pred})",
            recv.code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "filter" => format!(
            "{}.iter().filter(|{param}| {pred}).cloned().collect::<Vec<serde_json::Value>>()",
            recv.code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "findIndex" => format!(
            "{}.iter().position(|{param}| {pred}).map_or(-1, |i| i as i64)",
            recv.code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        _ => unreachable!(),
    };
    let ty = cardjson_search_result_ty(method);
    Ok(JsValue::new(out_code, ty))
}

/// find/some/filter/findIndex on a `serde_json::Value` (Json) that is
/// expected to be an array at runtime — e.g. `(file_list || []).some(...)`
/// in 附件替换.js where `file_list` is a JsonValue param. The Value is
/// first narrowed via `.as_array()`; if it is not an array the search
/// returns the empty-case default (false for some, None for find, empty
/// for filter, -1 for findIndex). Element = &Value (CardJson).
pub(in crate::rust_translator::expr) fn translate_json_search(
    recv: &JsValue,
    method: &str,
    arrow: &ArrowFunctionExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // Same shared CardJson-element prologue as the JsonVec sibling above
    // — see cardjson_search_pred.
    let (param, pred_code) = cardjson_search_pred(arrow, method, ctx, scope)?;
    // Receiver: exactly one load-bearing layer (a block/array-literal
    // receiver keeps it; a postfix chain goes BARE). The outer
    // whole-expression wrap is GONE — needless_parens flags it in
    // decl-RHS / argument slots.
    let recv_bare = crate::rust_translator::expr::method_recv(&recv.code);
    let out_code = match method {
        "find" => format!(
            "{}.as_array().and_then(|arr| arr.iter().find(|{param}| {pred}).cloned())",
            recv_bare,
            param = rust_ident(&param),
            pred = pred_code,
        ),
        "some" => format!(
            "{}.as_array().is_some_and(|arr| arr.iter().any(|{param}| {pred}))",
            recv_bare,
            param = rust_ident(&param),
            pred = pred_code,
        ),
        "every" => format!(
            "{}.as_array().is_none_or(|arr| arr.iter().all(|{param}| {pred}))",
            recv_bare,
            param = rust_ident(&param),
            pred = pred_code,
        ),
        "filter" => format!(
            "{}.as_array().map_or(Vec::new(), |arr| arr.iter().filter(|{param}| {pred}).cloned().collect::<Vec<serde_json::Value>>())",
            recv_bare,
            param = rust_ident(&param),
            pred = pred_code,
        ),
        "findIndex" => format!(
            "{}.as_array().and_then(|arr| arr.iter().position(|{param}| {pred})).map_or(-1, |i| i as i64)",
            recv_bare,
            param = rust_ident(&param),
            pred = pred_code,
        ),
        _ => unreachable!(),
    };
    let ty = cardjson_search_result_ty(method);
    Ok(JsValue::new(out_code, ty))
}

/// Shared prologue for the CardJson-element search lowerings (find/some/
/// every/filter/findIndex): the single predicate param, the bare-param
/// JS-truthiness shortcut (`results.filter(r => r)` — on a JSON value only
/// null/undefined is falsy), the predicate lowered in a fresh scope frame
/// with the param bound as `&Value` (CardJson, same binding as the
/// iter_callback callback param), and the escaped binder spelling (a JS
/// param named `o`/`w`/`g` would shadow the imported chain primitive).
pub(in crate::rust_translator::expr) fn cardjson_search_pred(
    arrow: &ArrowFunctionExpression<'_>,
    method: &str,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<(String, String), TranslateError> {
    let js_param = single_arrow_param(arrow, method)?;
    let bare_param = arrow
        .get_expression()
        .is_some_and(|e| matches!(e, Expression::Identifier(id) if id.name.as_str() == js_param));
    let mut pred_scope = scope.clone();
    pred_scope.push();
    pred_scope.declare(&js_param, VarKind::CardJson);
    let param = ctx.rust_name(&js_param);
    let pred_code = if bare_param {
        format!("!{param}.is_null()")
    } else {
        let pred = translate_predicate_body(arrow, method, ctx, &mut pred_scope)?;
        pred_bool(&pred, method, ctx, arrow.span)?
    };
    Ok((param, pred_code))
}

/// Result type of the CardJson-element search lowering, per method.
pub(in crate::rust_translator::expr) fn cardjson_search_result_ty(method: &str) -> JsType {
    match method {
        "find" => JsType::OptJson,
        "some" | "every" => JsType::Bool,
        "filter" => JsType::JsonVec,
        "findIndex" => JsType::Num,
        _ => unreachable!(),
    }
}
