// Dynamic-JSON array-source recognisers and the search/map/concat consumers over them. Moved verbatim from array_ops.rs.
use super::super::*;
use super::*;

/// The receiver expression of an array-search method (find/some/filter/
/// findIndex), represented as an `Option<&Vec<serde_json::Value>>`
/// expression. Recognizes three dynamic-JSON source shapes:
///
/// 1. A member chain rooted at a JsonValue/CardJson/Extra local
///    (`queryResult.q`, `resp?.grid?.rows`): re-built with
///    `build_json_value_chain_ref` + `.and_then(|v| v.as_array())` —
///    an Option<&Value> chain that stays borrow-valid inside the closure.
/// 2. `(chain || [])` / `(chain ?? [])` — a LogicalExpression whose lhs
///    is shape 1 and rhs is an empty array literal: same chain as 1; the
///    `[]` fallback is implicit (None -> no elements, JS `[]`.
///    `.filter` on an empty array yields `[]`, `find` yields undefined,
///    `some` yields false, `findIndex` yields -1 — exactly what the None
///    arm produces).
/// 3. A bare JsonVec local (filter result) — handled by
///    translate_json_vec_search via the normal receiver path, not here.
///
/// Returns None when the receiver is not a JSON-chain shape (the caller
/// falls through to the normal receiver translation + dispatch).
pub(crate) fn struct_list_foreach_source(
    recv_expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<StructForeachSource>, TranslateError> {
    // Unwrap parentheses and `(x || [])` fallbacks, then require the core
    // to be a projection member chain with elem_chain provenance.
    let mut expr = recv_expr;
    while let Expression::ParenthesizedExpression(p) = expr {
        expr = &p.expression;
    }
    if let Expression::LogicalExpression(log) = expr {
        let rhs_empty = matches!(
            &log.right,
            Expression::ArrayExpression(arr) if arr.elements.is_empty()
        );
        if rhs_empty
            && matches!(
                log.operator,
                LogicalOperator::Or | LogicalOperator::Coalesce
            )
        {
            expr = &log.left;
        } else {
            return Ok(None);
        }
    }
    while let Expression::ParenthesizedExpression(p) = expr {
        expr = &p.expression;
    }

    // Translate the receiver: a projection list chain ends typed OptList
    // with elem_chain provenance (the struct list identifier).
    let v = translate_expr(expr, ctx, scope)?;
    if v.ty == JsType::OptList && v.elem_chain.is_some() {
        let (src_root, path) = v.elem_chain.clone().unwrap();
        return Ok(Some(StructForeachSource {
            recv_code: v.code,
            src_root,
            path,
            non_null: v.non_null_list,
        }));
    }
    Ok(None)
}

/// A projection struct-list forEach receiver: the list expression code
/// plus the elem_chain provenance (root projection local + encoded chain
/// links) so callback member accesses resolve through the projection walk.
pub(crate) struct StructForeachSource {
    pub recv_code: String,
    pub src_root: String,
    pub path: Vec<String>,
    /// The Rust value is a bare `Vec<T>` (schema `[T!]!`), not an
    /// `Option<Vec<T>>` — the loop adapter must not unwrap an Option.
    pub non_null: bool,
}

/// The receiver expression of an array-search method (find/some/filter/
/// findIndex), represented as an `Option<&Vec<serde_json::Value>>`
/// expression. Recognizes three dynamic-JSON source shapes:
///
/// 1. A member chain rooted at a JsonValue/CardJson/Extra local
///    (`queryResult.q`, `resp?.grid?.rows`): re-built with
///    `build_json_value_chain_ref` + `.and_then(|v| v.as_array())` —
///    an Option<&Value> chain that stays borrow-valid inside the closure.
/// 2. `(chain || [])` / `(chain ?? [])` — a LogicalExpression whose lhs
///    is shape 1 and rhs is an empty array literal: same chain as 1; the
///    `[]` fallback is implicit (None -> no elements, JS `[]`.
///    `.filter` on an empty array yields `[]`, `find` yields undefined,
///    `some` yields false, `findIndex` yields -1 — exactly what the None
///    arm produces).
/// 3. A bare JsonVec local (filter result) — handled by
///    translate_json_vec_search via the normal receiver path, not here.
///
/// Returns None when the receiver is not a JSON-chain shape (the caller
/// falls through to the normal receiver translation + dispatch).
pub(crate) fn json_array_source(
    recv_expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<String>, TranslateError> {
    // Unwrap parentheses.
    let mut expr = recv_expr;
    while let Expression::ParenthesizedExpression(p) = expr {
        expr = &p.expression;
    }

    // Shape 2: `(chain || [])` / `(chain ?? [])`.
    if let Expression::LogicalExpression(log) = expr {
        let rhs_empty_arr = matches!(
            &log.right,
            Expression::ArrayExpression(arr) if arr.elements.is_empty()
        );
        if rhs_empty_arr
            && matches!(
                log.operator,
                LogicalOperator::Or | LogicalOperator::Coalesce
            )
        {
            if let Some(code) = json_array_source(&log.left, ctx, scope)? {
                return Ok(Some(code));
            }
        }
        return Ok(None);
    }

    // Shape 1b (N17b): member chain rooted at a JsonTextLocal — the
    // literal-const text (`const fieldMapping = {...}` bound for the
    // pair_split first arg) also feeds a READ forEach
    // (`fieldMapping[orderType].forEach(...)`, js/order_data.js
    // queryZDOrder). Parse the text, extract the member chain as an owned
    // array, and view it through `.as_array()` — the block temporary
    // outlives the statement, so the `Option<&Vec<Value>>` guard shape is
    // preserved without borrowing the block local (E0515-free).
    if let Some((root, links)) = member_chain_root_links_dyn(expr, ctx, scope) {
        if !links.is_empty() && matches!(scope.lookup(&root), Some(VarKind::JsonTextLocal)) {
            let guard = format!(
                concat!(
                    "{{ let __lit = serde_json::from_str::<serde_json::Value>({root}).unwrap_or(serde_json::Value::Null); ",
                    "serde_json::Value::Array(j(g(&__lit, {})).and_then(|v| v.as_array().cloned()).unwrap_or_default()) }}.as_array()"
                ),
                chain_path(&links),
                root = ctx.rust_name(&root)
            );
            return Ok(Some(guard));
        }
    }

    // Shape 1: member chain rooted at a JSON local.
    // N23g: the TYPE-AWARE walker runs first — a numeric runtime key
    // (`arr[i]`) must land in `chain_path` as `X((i as usize))`, not the
    // string `K(&(i))` the type-blind walker emits for every identifier key
    // (routes/91 `batchParamArray[i]?.["order_data"]`). Blind fallback for
    // chains the dyn walker declines.
    // NOTE: unlike the blind walker, the dyn one returns `Some((root, []))`
    // for a BARE identifier — an empty-link result must FALL THROUGH to
    // Shapes 3/4 (bare locals handled there), never `return Ok(None)`
    // (that regression killed every `params.forEach(..)` on a JsonLeaf
    // local: routes/78受理成功 / 87资料完成上传 / 附件上传 …).
    let mut shape1: Option<(String, Vec<ChainLink>)> =
        member_chain_root_links_dyn(expr, ctx, scope);
    if shape1.is_none() {
        shape1 = member_chain_root_links(expr);
    }
    if let Some((root, links)) = shape1 {
        if !links.is_empty() {
            let root_kind = scope.lookup(&root);
            // A JsonLeaf local (`const one = resp?.orders?.[0]`) holds only the
            // OptStr EXTRACTION of the chain; the recorded `keep` re-reads the
            // original Value, so `one.list` is still a runtime array there.
            // Without this arm `one.list.forEach(..)` fell through to a generic
            // method call on a string receiver and died as `expr_arrow_function`
            // (create_modify.js::fileModifyCrmUpload).
            if let Some(VarKind::JsonLeaf { keep }) = root_kind {
                let chain = format!(
                    "go({}, {}).and_then(|v| v.as_array())",
                    json_keep_borrow(keep),
                    chain_path(&links)
                );
                return Ok(Some(chain));
            }
            if !matches!(
                root_kind,
                Some(VarKind::JsonValue)
                    | Some(VarKind::CardJson)
                    | Some(VarKind::CardJsonOwned)
                    | Some(VarKind::Extra)
            ) {
                return Ok(None);
            }
            // Trailing `.length` never applies here (the receiver of an array
            // search is the array itself). An `&Value` lib-fn param (the
            // ref-set) is a reference root — the borrowed builder passes
            // it BARE.
            let chain = if matches!(root_kind, Some(VarKind::CardJson))
                || (matches!(root_kind, Some(VarKind::JsonValue)) && scope.is_ref(&root))
            {
                // The root is already a `&Value` reference.
                build_json_value_chain_ref_borrowed(&root, &links)
            } else {
                build_json_value_chain_ref(&root, &links)
            };
            let guard = format!("{}.and_then(|v| v.as_array())", chain);
            return Ok(Some(guard));
        }
    }

    // Shape 3: a bare JSON local identifier (e.g. 25.js `pushAIValue` —
    // the getPushAIValue(...) result, a serde_json::Value holding a
    // dynamic array; also 107.js `actDayList` — a schema-gap leaf
    // bound as JsonFindOpt / Option<serde_json::Value> holding a
    // runtime string array).
    if let Expression::Identifier(id) = expr {
        let name = id.name.as_str();
        match scope.lookup(name) {
            Some(VarKind::JsonValue)
            | Some(VarKind::CardJson)
            | Some(VarKind::CardJsonOwned)
            | Some(VarKind::Extra) => {
                return Ok(Some(format!("{}.as_array()", ctx.rust_name(name))));
            }
            // Option<serde_json::Value> local (find-result / schema-gap
            // leaf): `.as_ref().and_then(|v| v.as_array())` — an
            // Option<&Vec<Value>> receiver, None when absent.
            Some(VarKind::JsonFindOpt) => {
                return Ok(Some(format!(
                    "{}.as_ref().and_then(|v| v.as_array())",
                    ctx.rust_name(name)
                )));
            }
            // L7: JSON-chain leaf local (`results[0]?.CertPhoneNumRels` —
            // typed as a string leaf by the decl but a runtime ARRAY of
            // objects, e.g. control_repeat_product_accept `certPhoneNumRels
            // .map(rel => rel?.PhoneNum)`). The kept raw chain produces the
            // Option<Value|&Value> the leaf was extracted from — `as_ref()`
            // normalizes owned `.cloned()` chains (Option<Value>) and ref
            // chains alike to Option<&Value> before narrowing as an array
            // (avoids E0515: a bare and_then on an owned Option<Value>
            // would return a reference into the closure's local).
            Some(VarKind::JsonLeaf { keep }) => {
                return Ok(Some(format!(
                    "({}).as_ref().and_then(|v| v.as_array())",
                    keep
                )));
            }
            _ => return Ok(None),
        }
    }

    // Shape 4: a call expression whose translation is a serde_json::Value
    // (e.g. 5/6.js `getPushAIValue(...).filter(...)` — host call returning
    // Json). Translate normally and attach `.as_array()`.
    if let Expression::CallExpression(_) = expr {
        let v = translate_expr(expr, ctx, scope)?;
        if matches!(v.ty, JsType::Json | JsType::Any) {
            return Ok(Some(format!("({}).as_array()", v.code)));
        }
        return Ok(None);
    }
    Ok(None)
}

/// Mutable form of [`json_array_source`] for the WRITE-THROUGH forEach
/// (`param["A"]?.["B"]?.forEach(val => { val["K"] = x })`, create_modify.js /
/// routes/91): the callback assigns through the element, so the loop must
/// iterate `as_array_mut()` on a chain rooted at an OWNED JSON local.
///
/// Only the two shapes that own their root qualify:
/// - a member chain rooted at a `JsonValue`/`Extra` local (`gm` mut chain);
/// - a bare `JsonValue`/`Extra` local (`.as_array_mut()`).
///
/// Everything else (borrowed keeps, fallback temporaries, call results)
/// returns `None` — the caller fails closed rather than writing into a
/// clone that never reaches the source object.
pub(crate) fn json_array_source_mut(
    recv_expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<String>, TranslateError> {
    // Unwrap parentheses.
    let mut expr = recv_expr;
    while let Expression::ParenthesizedExpression(p) = expr {
        expr = &p.expression;
    }

    // Shape 2 (N23f, mirrors the read-only json_array_source): a
    // `(chain || [])` / `(chain ?? [])` fallback — recurse into the left
    // side (routes/32订单修改: `(once?.attr_list || []).forEach(item =>
    // { item.pay_method = .. })` writes through the alias's JSON chain).
    if let Expression::LogicalExpression(log) = expr {
        let rhs_empty_arr = matches!(
            &log.right,
            Expression::ArrayExpression(arr) if arr.elements.is_empty()
        );
        if rhs_empty_arr
            && matches!(
                log.operator,
                oxc::ast::ast::LogicalOperator::Or | oxc::ast::ast::LogicalOperator::Coalesce
            )
        {
            if let Some(code) = json_array_source_mut(&log.left, ctx, scope)? {
                return Ok(Some(code));
            }
        }
        return Ok(None);
    }

    // Shape 1: member chain rooted at an owned JSON local.
    if let Some((root, links)) = member_chain_root_links(expr) {
        if !links.is_empty() {
            match scope.lookup(&root) {
                Some(VarKind::JsonValue) | Some(VarKind::Extra) => {
                    let chain = build_json_value_chain_mut(&root, &links);
                    return Ok(Some(format!("{}.and_then(|v| v.as_array_mut())", chain)));
                }
                // N23f: an OWNED Option<Value> alias (`once = order.once`,
                // routes/32订单修改) — borrow mutably, then walk the links.
                Some(VarKind::JsonFindOpt) => {
                    let path = chain_path(&links);
                    let root = ctx.rust_name(&root);
                    return Ok(Some(format!(
                        "({root}).as_mut().and_then(|v| gm(v, {path})).and_then(|v| v.as_array_mut())"
                    )));
                }
                _ => {}
            }
        }
        // An empty-link chain falls through to Shape 3 below.
    }

    // Shape 3: a bare JSON local identifier.
    if let Expression::Identifier(id) = expr {
        match scope.lookup(id.name.as_str()) {
            Some(VarKind::JsonValue) | Some(VarKind::Extra) => {
                return Ok(Some(format!(
                    "{}.as_array_mut()",
                    ctx.rust_name(id.name.as_str())
                )));
            }
            Some(VarKind::JsonFindOpt) => {
                return Ok(Some(format!(
                    "({}).as_mut().and_then(|v| v.as_array_mut())",
                    ctx.rust_name(id.name.as_str())
                )));
            }
            _ => {}
        }
    }
    Ok(None)
}

/// `<jsonArray>.slice(start, end?)` as an array view.
///
/// The value-level `.slice` arm types a `Json` receiver as a STRING leaf —
/// the corpus also slices string values (`blackCertPk.slice(0, 6)`), so the
/// array shape cannot be recovered from the translated value. It can be
/// recovered here, from the receiver AST: the parent method (`map` / `join`)
/// only makes sense on an array, and the receiver must itself be one of the
/// dynamic-JSON array sources.
///
/// The result is materialized into a temporary `Value::Array` and viewed
/// through `.as_array()`, so callers see exactly the `Option<&Vec<Value>>`
/// shape the other [`json_array_source`] branches produce. The temporary is
/// owned by the enclosing statement, which outlives the borrow.
pub(in crate::rust_translator::expr) fn json_arr_slice_source(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<String>, TranslateError> {
    let Expression::StaticMemberExpression(m) = &call.callee else {
        return Ok(None);
    };
    if m.property.name.as_str() != "slice" {
        return Ok(None);
    }
    let Some(guard) = json_array_source(&m.object, ctx, scope)? else {
        return Ok(None);
    };
    let args = &call.arguments;
    let bound = |idx: usize, fallback: &str| -> Result<String, TranslateError> {
        match args.get(idx).and_then(|a| a.as_expression()) {
            Some(e) => {
                let v = translate_expr(e, ctx, scope)?;
                match v.ty {
                    JsType::Num | JsType::Float => Ok(v.code),
                    JsType::OptNum => Ok(format!("{}.unwrap_or(0)", v.code)),
                    _ => Err(TranslateError::unsupported(
                        "json_slice_bound",
                        format!("bound type: {}", v.ty.name()),
                    )),
                }
            }
            None => Ok(fallback.to_string()),
        }
    };
    let start = bound(0, "0")?;
    let end = bound(1, "i64::MAX")?;
    // Integer LITERAL bounds fold statically — a constant comparison
    // `(0) < 0` / `i64::MAX < 0` would otherwise be clippy eq_op /
    // absurd_extreme_comparisons. Non-literal bounds keep the signed form.
    let fold = |c: &str| -> String {
        let mut cand = c.trim();
        if cand.starts_with('(') && cand.ends_with(')') && cand.len() >= 2 {
            cand = cand[1..cand.len() - 1].trim();
        }
        let v = if cand == "i64::MAX" {
            Some(i64::MAX)
        } else {
            cand.parse::<i64>().ok()
        };
        match v {
            Some(x) if x < 0 => format!("{cand} + __sl_len"),
            Some(_) => cand.to_string(),
            None => format!("if ({cand}) < 0 {{ ({cand}) + __sl_len }} else {{ {cand} }}"),
        }
    };
    Ok(Some(format!(
        "({{ let __sl_v: Vec<serde_json::Value> = ({guard}).cloned().unwrap_or_default(); \
         let __sl_len = __sl_v.len() as i64; \
         let __sl_a = {fa}; \
         let __sl_b = {fb}; \
         let __sl_a = __sl_a.clamp(0, __sl_len) as usize; \
         let __sl_b = __sl_b.clamp(0, __sl_len) as usize; \
         serde_json::Value::Array(\
             __sl_v.into_iter().skip(__sl_a).take(__sl_b.saturating_sub(__sl_a)).collect()) \
         }}).as_array()",
        guard = guard,
        fa = fold(&start),
        fb = fold(&end)
    )))
}

/// The raw `serde_json::Value` expression behind a dynamic-JSON member
/// chain (`ctx["短信参数"]`, `queryResult.grid.rows`), for callers that need
/// the VALUE rather than a `&Vec<Value>` array view — `Array.isArray(x)`
/// being the motivating case: the JSON member walk types the leaf `OptStr`
/// (a string extraction), which would make an array test statically wrong.
///
/// Recognizes the same shape 1 as `json_array_source`: a member chain rooted
/// at a JsonValue / CardJson / Extra local. Returns None for anything else
/// (typed locals, literals) so the caller falls back to normal translation.
pub(in crate::rust_translator::expr) fn json_value_source(
    recv_expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<String>, TranslateError> {
    let mut expr = recv_expr;
    while let Expression::ParenthesizedExpression(p) = expr {
        expr = &p.expression;
    }

    // Bare identifier (`results`, `rawParams`) — `member_chain_root_links`
    // requires at least one link, so handle the zero-link case up front.
    // A JSON-leaf local bound the OptStr string extraction, but `keep` is
    // the raw Value chain rooted at the source; a JsonValue/CardJson/Extra
    // local IS the raw Value. Either is what `Array.isArray` inspects.
    if let Expression::Identifier(id) = expr {
        let name = id.name.as_str();
        if let Some(VarKind::JsonLeaf { keep }) = scope.lookup(name) {
            // `keep` is an owned `Option<Value>` expression; the callers here
            // want the borrowed `Option<&Value>` shape (they re-read the
            // Value, they do not take it), so borrow uniformly.
            return Ok(Some(json_keep_borrow(keep)));
        }
        if matches!(
            scope.lookup(name),
            Some(VarKind::JsonValue)
                | Some(VarKind::CardJson)
                | Some(VarKind::CardJsonOwned)
                | Some(VarKind::Extra)
        ) {
            return Ok(Some(ctx.rust_name(name)));
        }
        return Ok(None);
    }
    // N33 (2026-11-13): the TYPE-AWARE walker runs first — a runtime key
    // that is an OptStr local (`orderParam[item]` with
    // `let item = items[i]`, create_workbench531 dynamicLine) must land in
    // the path as `K(item.as_deref().unwrap_or(""))`; the blind walker's
    // bare-identifier payload (`K(&(item))`) is a `&Option<String>` at a
    // `&str` slot (E0308). The dyn walker translates the key with
    // `dynamic_key_code`, which knows the OptStr shape. Blind fallback for
    // chains the dyn walker declines.
    let Some((root, links)) =
        member_chain_root_links_dyn(expr, ctx, scope).or_else(|| member_chain_root_links(expr))
    else {
        return Ok(None);
    };
    if !matches!(
        scope.lookup(&root),
        Some(VarKind::JsonValue)
            | Some(VarKind::CardJson)
            | Some(VarKind::CardJsonOwned)
            | Some(VarKind::Extra)
    ) {
        return Ok(None);
    }
    if links.is_empty() {
        return Ok(Some(ctx.rust_name(&root)));
    }
    // Keep-chain yields an owned/cloned Value (Option<Value> folded to
    // Value::Null when absent) — exactly the JS value the test sees.
    let keep = if matches!(scope.lookup(&root), Some(VarKind::CardJson)) {
        // The root is already a `&Value` loop/closure variable.
        build_json_value_chain_keep_borrowed(&root, &links)
    } else {
        build_json_value_chain_keep(&root, &links)
    };
    Ok(Some(format!("{}.unwrap_or(serde_json::Value::Null)", keep)))
}

/// N12b: `(arrayChain).filter(item => syncHelper(item))` where the helper
/// lowered to an async Rust fn. A block expression inside the async fn body
/// MAY await, so the predicate keeps its natural `.await?`:
/// `{ let mut v = Vec::new(); if let Some(list) = <recv> { for item in
/// list.iter() { if <pred> { v.push(item.clone()); } } } v }`.
///
/// Same shape for `some` (routes/164.js `auditCalls.some(c => c.resp !==
/// null && isAuditFailed(c.resp))` — a top-level helper is an async Rust
/// fn): `{ let mut __some = false; if let Some(list) = <recv> { for item in
/// list.iter() { if <pred> { __some = true; break; } } } __some }`.
///
/// And `find` (func/create_workbench531.js L2303 — const-arrow predicate
/// helpers hoist to async Rust fns): `{ let mut __found: Option<Value> =
/// None; if let Some(list) = <recv> { for item in list.iter() { if <pred>
/// { __found = Some(item.clone()); break; } } } __found }` — OptJson, the
/// same result type the closure-based `find` produces, so `|| null` and
/// `?.member` reads keep their existing lowering.
pub(in crate::rust_translator::expr) fn json_arr_pred_loop(
    recv_code: &str,
    method: &str,
    arrow: &ArrowFunctionExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let js_param = single_arrow_param(arrow, method)?;
    let mut pred_scope = scope.clone();
    pred_scope.push();
    pred_scope.declare(&js_param, VarKind::CardJson);
    let param = ctx.rust_name(&js_param);
    let (pred, _) = translate_arrow_block(arrow, method, ctx, &mut pred_scope)?;
    let pred_code = pred_bool_allow_await(&pred, method, ctx, arrow.span)?;
    match method {
        "filter" => Ok(JsValue::new(
            format!(
                concat!(
                    "{{ let mut __filtered: Vec<serde_json::Value> = Vec::new(); ",
                    "if let Some(__list) = {recv_code} {{ for {param} in __list.iter() {{ if {pred_code} {{ __filtered.push({param}.clone()); }} }} }} __filtered }}"
                ),
                recv_code = recv_code,
                param = param,
                pred_code = pred_code
            ),
            JsType::JsonVec,
        )),
        "some" => Ok(JsValue::new(
            format!(
                concat!(
                    "{{ let mut __some = false; ",
                    "if let Some(__list) = {recv_code} {{ for {param} in __list.iter() {{ if {pred_code} {{ __some = true; break; }} }} }} __some }}"
                ),
                recv_code = recv_code,
                param = param,
                pred_code = pred_code
            ),
            JsType::Bool,
        )),
        "find" => Ok(JsValue::new(
            format!(
                concat!(
                    "{{ let mut __found: Option<serde_json::Value> = None; ",
                    "if let Some(__list) = {recv_code} {{ for {param} in __list.iter() {{ if {pred_code} {{ __found = Some({param}.clone()); break; }} }} }} __found }}"
                ),
                recv_code = recv_code,
                param = param,
                pred_code = pred_code
            ),
            JsType::OptJson,
        )),
        _ => unreachable!(),
    }
}

/// find/some/filter/findIndex where the receiver is a dynamic-JSON array
/// chain (Option<&Vec<Value>> after `json_array_source`). The predicate
/// param binds as CardJson (`&serde_json::Value`) so `item.field` member
/// accesses resolve through the JSON chain walker.
///
/// Result kinds (JS semantics on a null/absent receiver):
/// - find     -> Option<Value> (cloned element; None when absent/no match)
/// - some     -> bool (false when absent)
/// - filter   -> Vec<Value> (empty when absent)
/// - findIndex-> i64 (-1 when absent/no match)
pub(in crate::rust_translator::expr) fn translate_json_arr_search(
    recv_code: String,
    method: &str,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let arg = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported(
                format!("{}_arg_form", method),
                "expected an arrow function argument",
            )
        })?;
    // N18b (json-array-chain twin): `.filter(Boolean)` — same
    // "drop the falsy entries" idiom, receiver being the
    // `Option<&Vec<Value>>` chain this fn handles (including a
    // `.flat()` output node, which json_array_source Shape 4
    // translates: `(rows || []).flat().filter(Boolean)`, ai.js
    // getAIOfferList task-164). JS truthiness per element
    // (json_to_js_bool: empty strings/null/false/0 drop, arrays and
    // objects stay); an absent list filters to empty — the JS receiver
    // is always the `|| []`-guarded list, so the branch reads
    // "absent -> empty".
    if let Expression::Identifier(id) = arg {
        if id.name.as_str() == "Boolean" && method == "filter" {
            return Ok(JsValue::new(
                format!(
                    "{recv_code}.map_or(Vec::new(), |__l| __l.iter().filter(|__v| json_to_js_bool(__v)).cloned().collect::<Vec<serde_json::Value>>())"
                ),
                JsType::JsonVec,
            ));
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

    let js_param = single_arrow_param(arrow, method)?;
    // JS truthiness on the bare element param — `(resp?.q || []).filter(q => q)`.
    let bare_param = arrow
        .get_expression()
        .is_some_and(|e| matches!(e, Expression::Identifier(id) if id.name.as_str() == js_param));
    let mut pred_scope = scope.clone();
    pred_scope.push();
    pred_scope.declare(&js_param, VarKind::CardJson);
    // Escaped spelling for the emitted binder (see the sibling above).
    let param = ctx.rust_name(&js_param);
    let pred_code = if bare_param {
        format!("!{param}.is_null()")
    } else {
        match translate_predicate_body(arrow, method, ctx, &mut pred_scope) {
            Ok(pred) => pred_bool(&pred, method, ctx, arrow.span)?,
            // N12b: `filter(item => syncHelper(item))` / `some(…)` /
            // `find(…)` — the helper became an async Rust fn, so
            // the closure lowering cannot host the injected `.await`. Lower
            // to a block-expression loop instead.
            Err(e)
                if matches!(method, "filter" | "some" | "find")
                    && e.feature_name() == format!("{method}_pred_await") =>
            {
                return json_arr_pred_loop(&recv_code, method, arrow, ctx, scope);
            }
            Err(e) => return Err(e),
        }
    };

    let out_code = match method {
        // `iter()` yields `&Value`; find/any/filter pass `&&Value`.
        // Bind as `|param|` (&Value) — `|&param|` moves out of a reference.
        "find" => format!(
            "{}.and_then(|list| list.iter().find(|{param}| {pred}).cloned())",
            recv_code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "some" => format!(
            "{}.is_some_and(|list| list.iter().any(|{param}| {pred}))",
            recv_code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "every" => format!(
            "{}.is_none_or(|list| list.iter().all(|{param}| {pred}))",
            recv_code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "filter" => format!(
            "{}.map_or(Vec::new(), |list| list.iter().filter(|{param}| {pred}).cloned().collect::<Vec<serde_json::Value>>())",
            recv_code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "findIndex" => format!(
            "{}.and_then(|list| list.iter().position(|{param}| {pred})).map_or(-1, |i| i as i64)",
            recv_code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        _ => unreachable!(),
    };
    let ty = cardjson_search_result_ty(method);
    Ok(JsValue::new(out_code, ty))
}

/// map/flatMap on a dynamic-JSON array chain (an `Option<&Vec<Value>>`
/// expression from `json_array_source`). The mapping param binds as
/// CardJson so `o.myself?.code` / `item[1]` projections resolve through
/// the JSON chain walker.
///
/// Result semantics on a null/absent receiver (JS `undefined.map` would
/// throw; our `x || []` fallback treats it as `[]` -> empty result):
/// - string projection (`o => o.myself?.code`) -> Vec<String>; missing
///   elements coerce to "" (JS Array.join coerces undefined to empty).
/// - JSON projection (`o => o` object / array) -> Vec<serde_json::Value>
///   (JsonVec); missing elements become Value::Null.
pub(in crate::rust_translator::expr) fn translate_json_arr_map(
    recv_code: String,
    method: &str,
    arrow: &ArrowFunctionExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // N38 (routes/118 `protocolContent.map((item, index) => [item.code,
    // index])`): the second callback param is the element index. Bind it as
    // i64 through `enumerate()` — the caller (`translate_array_map`) has
    // already restricted 2-param callbacks to dynamic-JSON receivers.
    let (js_param, index_js) = {
        let items = &arrow.params.items;
        match items.len() {
            1 => (single_arrow_param(arrow, method)?, None),
            2 => {
                let first = items[0]
                    .pattern
                    .get_identifier_name()
                    .map(|n| n.to_string())
                    .ok_or_else(|| {
                        TranslateError::unsupported(
                            format!("{}_params", method),
                            "element param must be an identifier",
                        )
                    })?;
                let second = items[1]
                    .pattern
                    .get_identifier_name()
                    .map(|n| n.to_string())
                    .ok_or_else(|| {
                        TranslateError::unsupported(
                            format!("{}_params", method),
                            "index param must be an identifier",
                        )
                    })?;
                (first, Some(second))
            }
            n => {
                return Err(TranslateError::unsupported(
                    format!("{}_params", method),
                    format!("{n} params"),
                ));
            }
        }
    };
    let mut map_scope = scope.clone();
    map_scope.push();
    // N23g (owned form): a callback that WRITES the element iterates
    // `.iter().cloned()` below, binding an OWNED `mut Value` — declare it
    // so the chain builders keep the `g(&root, ..)` borrow.
    let elem_kind = if crate::rust_translator::stmt::arrow_writes_param(arrow, &js_param) {
        VarKind::CardJsonOwned
    } else {
        VarKind::CardJson
    };
    map_scope.declare(&js_param, elem_kind);
    if let Some(idx) = &index_js {
        map_scope.declare(idx, VarKind::Num);
    }
    // N22e: flatMap whose concise body is a dynamic-JSON ARRAY source
    // (`resp.grid.flatMap(item => (item.cols || []))`, routes/47) — each
    // element contributes its inner array. The ordinary paths type the
    // concise body as a single element (Json), so flat_map receives a
    // closure returning a bare `Value` (not an iterable, E0277).
    // json_array_source recovers the array shape from the AST; each guard
    // clones into an owned Vec — the `[]` fallback covers the absent key.
    if method == "flatMap" {
        if let Some(concise) = arrow.get_expression() {
            if let Some(arr) = json_array_source(concise, ctx, &map_scope)? {
                let param = ctx.rust_name(&js_param);
                let out_code = format!(
                    "{}.map_or(Vec::new(), |list| list.iter().flat_map(|{param}| {arr}.cloned().unwrap_or_default()).collect::<Vec<serde_json::Value>>())",
                    recv_code,
                    param = param,
                    arr = arr,
                );
                return Ok(JsValue::new(out_code, JsType::JsonVec));
            }
        }
    }
    let (mapped, map_err) = translate_arrow_block(arrow, method, ctx, &mut map_scope)?;
    // Escaped spelling for the emitted binder: a JS param named `o`/`w`/`g`
    // would shadow the imported chain primitive.
    let param = ctx.rust_name(&js_param);

    let iter_method = if method == "flatMap" {
        "flat_map"
    } else {
        "map"
    };
    // Receiver is `Option<&Vec<Value>>`; the closure param binds as
    // `&serde_json::Value` (CardJson) — do NOT destructure with `|&o|`
    // (Value is not Copy; only the search methods' `filter`/`find` get a
    // `&&Value` pattern to bind a `&Value`).
    // N23g: a callback that WRITES the element (`resultItem[key] = ..`,
    // routes/91 translation L441) needs an owned `mut` element — iterate
    // `.cloned()` and bind `mut`. JS mutates the array element in place,
    // but the map RESULT is what every corpus consumer reads; the original
    // array's post-map state is unobservable here.
    let (elem_iter, elem_mut) =
        if crate::rust_translator::stmt::arrow_writes_param(arrow, &js_param) {
            (".iter().cloned()", "mut ")
        } else {
            (".iter()", "")
        };
    let dotted_method = format!(".{iter_method}");
    let closure = |body_code: &str, elem_ty: &str| {
        // N38: with an index callback param the element arrives from
        // `enumerate()` as `(usize, elem)`; rebind the JS index name as i64.
        if let Some(idx_js) = &index_js {
            let idx = ctx.rust_name(idx_js);
            return format!(
                "{}.map_or(Vec::new(), |list| list{ei}.enumerate(){method}(|(__idx, {em}{param})| {{ let {idx}: i64 = __idx as i64; {body} }}).collect::<Vec<{ety}>>())",
                recv_code,
                ei = elem_iter,
                method = dotted_method,
                em = elem_mut,
                param = bound_cb_param(&param, body_code),
                idx = idx,
                body = body_code,
                ety = elem_ty,
            );
        }
        format!(
            "{}.map_or(Vec::new(), |list| list{}{}(|{em}{param}| {body}).collect::<Vec<{ety}>>())",
            recv_code,
            elem_iter,
            dotted_method,
            em = elem_mut,
            param = bound_cb_param(&param, body_code),
            body = body_code,
            ety = elem_ty,
        )
    };
    let (out_code, out_ty) = match mapped.ty {
        // String-leaf projection (OptStr): missing elements coerce to ""
        // (JS `[undefined].join(",")` -> "").
        JsType::OptStr => (
            closure(
                &format!("{}.unwrap_or(\"\").to_string()", mapped.opt_str_ref()),
                "String",
            ),
            JsType::VecStr,
        ),
        JsType::Str => (closure(&mapped.code, "String"), JsType::VecStr),
        // flatMap with a Vec<String> mapping body (`String(d).split(",")`):
        // flat_map flattens the inner vecs. The inner value translates as a
        // full-expression Vec<String>, so use it verbatim in flat_map.
        JsType::VecStr if method == "flatMap" => (closure(&mapped.code, "String"), JsType::VecStr),
        // map producing a Vec<String> would be Vec<Vec<String>> — JS never
        // uses that shape; reject to surface it.
        JsType::VecStr => {
            return Err(TranslateError::unsupported(
                format!("{}_map_proj_type", method),
                format!("mapping returned {}", mapped.ty.name()),
            ));
        }
        // JSON object / array projection: keep the Value.
        JsType::Json => (closure(&mapped.code, "serde_json::Value"), JsType::JsonVec),
        // Optional JSON leaf (e.g. `item[1]` on a JsonVec-element that may
        // be absent): None -> Value::Null to keep Vec<Value> uniform.
        JsType::OptJson => (
            closure(
                &format!("{}.unwrap_or(serde_json::Value::Null)", mapped.code),
                "serde_json::Value",
            ),
            JsType::JsonVec,
        ),
        // N22: a DYNAMIC-key member read (`s[field]`, ai_gen joinSlaveCards)
        // types Any — the key is not a literal, so the chain walker cannot
        // pin the leaf. `to_value` normalizes every shape (Value / Option /
        // string leaf) into the Vec<Value> element; a non-object element
        // read yields Null the way JS undefined propagates through join.
        JsType::Any => (
            closure(
                &format!(
                    "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
                    mapped.value_arg()
                ),
                "serde_json::Value",
            ),
            JsType::JsonVec,
        ),
        _ => {
            return Err(TranslateError::unsupported(
                format!("{}_map_proj_type", method),
                format!("mapping returned {}", mapped.ty.name()),
            ));
        }
    };
    // N24: the callback threw THROUGH the map (its err local received a
    // write) — wrap the whole expression so a set err becomes `Err(..)` at
    // the call site: inside an enclosing map callback the error forwards to
    // THAT callback's err local + labeled block; inside a try it breaks the
    // try label (the wrapper sits at try-body depth); at fn depth it
    // returns. A callback whose throw was intercepted by an inner try (or
    // that never threw) leaves the err local unwritten — no wrapper (an
    // unwritten `mut` local trips `unused_mut` under `-D warnings`).
    let out_code = if let Some(err) = map_err {
        if ctx.map_err_written.borrow().contains(&err) {
            let outer = ctx.map_err_ctx.borrow().clone();
            let try_len = ctx.try_labels.borrow().len();
            let propagate = if let Some((oerr, oblk, depth)) = outer {
                if try_len > depth {
                    let tl = ctx.try_labels.borrow().last().cloned().unwrap_or_default();
                    format!("break '{}' Err(e)", tl)
                } else {
                    ctx.map_err_written.borrow_mut().insert(oerr.clone());
                    format!(
                        "{} = Some(e); break '{} serde_json::Value::Null;",
                        oerr, oblk
                    )
                }
            } else if let Some(tl) = ctx.try_labels.borrow().last().cloned() {
                format!("break '{}' Err(e)", tl)
            } else {
                "return Err(e)".to_string()
            };
            let n = ctx.try_counter.get();
            ctx.try_counter.set(n + 1);
            // M3: the err local carries the emission channel's error type —
            // `translate_throw` writes a `JsError::from(payload)` wrapped
            // value into it, and every propagate arm above moves it into a
            // shell of the same channel.
            let err_ty = if ctx.js_error_channel.get() {
                "js2rust_bridge::JsError"
            } else {
                "String"
            };
            format!(
                "{{ let mut {err}: Option<{err_ty}> = None; let __map_val_{n} = {out_code}; if let Some(e) = {err} {{ {propagate}; }} __map_val_{n} }}"
            )
        } else {
            out_code
        }
    } else {
        out_code
    };
    Ok(JsValue::new(out_code, out_ty))
}

/// find/some/filter on a projection struct list. `src_root`/`path` locate
/// the list within the projection (root local + encoded chain links) so the
/// predicate's `item.field` accesses resolve field types through the schema
/// walk and the containment check.
pub(in crate::rust_translator::expr) fn translate_struct_list_search(
    recv: &JsValue,
    method: &str,
    arrow: &ArrowFunctionExpression<'_>,
    src_root: &str,
    path: &[String],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // The source root must still be a Projection local in scope.
    let struct_name = match scope.lookup(src_root) {
        Some(VarKind::Projection { struct_name }) => struct_name.clone(),
        _ => {
            return Err(TranslateError::unsupported(
                format!("{}_list_root_lost", method),
                format!("root local `{}` is not a projection", src_root),
            ));
        }
    };
    let _ = struct_name; // containment + schema walks use the tree/links directly

    // Bind the predicate parameter inside a fresh scope frame.
    let js_param = single_arrow_param(arrow, method)?;
    let mut pred_scope = scope.clone();
    pred_scope.push();
    pred_scope.declare(
        &js_param,
        VarKind::ClosureElemRef {
            root: src_root.to_string(),
            path: path.to_vec(),
        },
    );
    let pred = translate_predicate_body(arrow, method, ctx, &mut pred_scope)?;
    let pred_code = pred_bool(&pred, method, ctx, arrow.span)?;
    // Escaped spelling for the emitted binder (see the sibling above).
    let param = ctx.rust_name(&js_param);

    // The receiver expression is Option<Vec<elem>> (OptList):
    //   find  -> .as_ref().and_then(|v| v.iter().find(|item| <pred>).cloned())
    //   some  -> .as_ref().is_some_and(|v| v.iter().any(|item| <pred>))
    //   filter-> .as_ref().map(|v| v.iter().filter(|item| <pred>).cloned()
    //                        .collect::<Vec<_>>())
    //   findIndex -> .as_ref().map(|v| v.iter().position(|item| <pred>))
    //                        .unwrap_or(None).map_or(-1, |i| i as i64)
    //
    // A slice-view receiver (`(order.attr_info?.attr_list || [])`) is already
    // `Option<&[elem]>`: `.as_ref()` would layer `Option<&&[elem]>` on top,
    // so own it first and keep ONE shape for the emitted adapter.
    let recv_owned;
    let recv_code = if is_slice_view(recv) {
        recv_owned = own_slice_view(&recv.code);
        &recv_owned
    } else {
        &recv.code
    };
    let out_code = match method {
        "find" => format!(
            "{}.as_ref().and_then(|v| v.iter().find(|{param}| {pred}).cloned())",
            recv_code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "some" => format!(
            "{}.as_ref().is_some_and(|v| v.iter().any(|{param}| {pred}))",
            recv_code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "every" => format!(
            "{}.as_ref().is_none_or(|v| v.iter().all(|{param}| {pred}))",
            recv_code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "filter" => format!(
            "{}.as_ref().map(|v| v.iter().filter(|{param}| {pred}).cloned().collect::<Vec<_>>())",
            recv_code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "findIndex" => format!(
            "{}.as_ref().and_then(|v| v.iter().position(|{param}| {pred})).map_or(-1, |i| i as i64)",
            recv_code,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        _ => unreachable!("dispatched only for find/some/every/filter/findIndex"),
    };

    match method {
        "find" => Ok(JsValue::new(out_code, JsType::OptStruct)
            .with_elem_chain(src_root.to_string(), path.to_vec())),
        "some" | "every" => Ok(JsValue::new(out_code, JsType::Bool)),
        "filter" => Ok(JsValue::new(out_code, JsType::OptList)
            .with_elem_chain(src_root.to_string(), path.to_vec())),
        "findIndex" => Ok(JsValue::new(out_code, JsType::Num)),
        _ => unreachable!(),
    }
}

/// `arr.concat(x)` — a NEW array holding the receiver's elements followed by
/// the argument's.
///
/// The corpus shape is `reqCodes = reqCodes.concat(reqCode.split(','))`
/// (`routes/22.js`): both sides are `Vec<String>`. `concat` never mutates the
/// receiver in JS, and the emitted chain rebuilds the vector, so the
/// reassignment reads naturally.
///
/// Only matching `Vec<String>` operands are lowered. A scalar argument (`[]`
/// is the only sensible corner, and the corpus does not use it) or a
/// `Vec<Value>` operand would need an element-wise decision the translator
/// must not invent.
pub(in crate::rust_translator::expr) fn translate_vec_concat(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 23.1.3.2 concat — new array, one-level flatten
    // of array arguments. Registered: only VecStr+VecStr and the JsonVec
    // dynamic shapes are supported (scalar and Value-array arguments are
    // rejected rather than guessed).
    let arg = args
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported("concat_arg_form", "expected one array argument")
        })?;
    let other = translate_expr(arg, ctx, scope)?;
    let (recv_ty, arg_ty) = (recv.ty.clone(), other.ty.clone());
    match (&recv_ty, &arg_ty) {
        // Vec<String> + Vec<String>
        (JsType::VecStr, JsType::VecStr) => Ok(JsValue::new(
            format!(
                "{}.iter().cloned().chain({}.iter().cloned()).collect::<Vec<String>>()",
                recv.code, other.code
            ),
            JsType::VecStr,
        )),
        // `[].concat(x)` — the empty literal carries no element type, so the
        // result is the argument's shape. `StrArr` with `&[]` is that shape.
        (JsType::StrArr, JsType::VecStr) if recv.code == "&[]" => {
            Ok(JsValue::new(other.code.clone(), JsType::VecStr))
        }
        // N22: `jsonVec.concat(jsonExpr)` — the argument is a dynamic JSON
        // value that is an array at runtime (ai_gen
        // `collectObjectsByPrefix('master').concat(collectObjectsByPrefix(
        // 'slave'))` — a helper-call result types Json). Narrow both sides
        // through `as_array()`.
        (JsType::JsonVec, JsType::Json | JsType::OptJson) => {
            let b = match arg_ty {
                JsType::OptJson => format!("{}.as_ref().and_then(|v| v.as_array())", other.code),
                _ => format!("{}.as_array()", other.code),
            };
            Ok(JsValue::new(
                format!(
                    "{{ let mut __cc = {r}.clone(); __cc.extend({b}.cloned().unwrap_or_default()); __cc }}",
                    r = recv.code,
                    b = b
                ),
                JsType::JsonVec,
            ))
        }
        // N22: `jsonVec.concat(optStrLeaf)` — the leaf is a chain read
        // (`data.once?.attr_list`, ai_gen addFeeListMapProperty) that is an
        // ARRAY at runtime. Recover the array via json_array_source (the
        // kept Value chain); a genuinely-string element falls back to a
        // single-element append (JS `arr.concat("s")` appends one element).
        (JsType::JsonVec, JsType::OptStr | JsType::Str) => {
            if let Some(arr) = json_array_source(arg, ctx, scope)? {
                return Ok(JsValue::new(
                    format!(
                        "{{ let mut __cc = {r}.clone(); if let Some(__a) = {arr} {{ __cc.extend(__a.iter().cloned()); }} __cc }}",
                        r = recv.code,
                        arr = arr
                    ),
                    JsType::JsonVec,
                ));
            }
            Ok(JsValue::new(
                format!(
                    "{{ let mut __cc = {r}.clone(); __cc.push(serde_json::Value::String({a})); __cc }}",
                    r = recv.code,
                    a = if other.ty == JsType::OptStr {
                        // A borrow-wise `Option<&str>` origin: the extra
                        // `.as_deref()` would be the identity (clippy
                        // needless_option_as_deref on the generated output).
                        format!("{}.unwrap_or(\"\").to_string()", other.opt_str_ref())
                    } else {
                        format!("{}.as_deref().unwrap_or(\"\").to_string()", other.code)
                    }
                ),
                JsType::JsonVec,
            ))
        }
        // N18b: mixed operands — JS arrays are untyped, so a `Vec<Value>`
        // concat of a string list (or vice versa) widens the strings to
        // `Value::String` and yields one `Vec<Value>`
        // (`[...jsonList, ...strList]`, routes/118).
        (JsType::JsonVec, JsType::VecStr) | (JsType::JsonVec, JsType::StrArr) => Ok(JsValue::new(
            format!(
                "{{ let mut __cc = {r}.clone(); __cc.extend({a}.iter().map(|s| serde_json::Value::String(s.clone()))); __cc }}",
                r = recv.code,
                a = other.code
            ),
            JsType::JsonVec,
        )),
        // P0-3: the OTHER mixed direction — a typed `Vec<String>` receiver
        // concat'd with a dynamic-JSON list (`uniqueOfferList.concat((rows
        // || []).flat().filter(Boolean))`, ai.js getAIOfferList task-164).
        // The consuming side here is `new Set(...)` (a string set), so the
        // result stays VecStr: Value elements lower through as_str with the
        // JSON-text fallback — the SAME coercion the join arm uses for mixed
        // dynamic elements (string elements extract exactly).
        (JsType::VecStr, JsType::JsonVec) => Ok(JsValue::new(
            format!(
                "{{ let mut __cc = {r}.clone(); __cc.extend({a}.iter().map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()))); __cc }}",
                r = recv.code,
                a = other.code
            ),
            JsType::VecStr,
        )),
        (JsType::JsonVec, JsType::JsonVec) => Ok(JsValue::new(
            format!(
                "{}.iter().cloned().chain({}.iter().cloned()).collect::<Vec<serde_json::Value>>()",
                recv.code, other.code
            ),
            JsType::JsonVec,
        )),
        // N21: a JSON slot concat'd with an optional struct list
        // (`attr_list_last = attr_list_last.concat(accept.attr_list)`,
        // routes/11 — attr_list is a projection struct list). JS arrays are
        // untyped; each struct serializes into a JSON value. A non-null
        // list read emits a bare `Vec<T>` (the `non_null_list` shape), a
        // nullable one an `Option<Vec<T>>` — the iterator form follows.
        (JsType::JsonVec, JsType::OptList) => {
            let iter_src = if other.non_null_list {
                format!("({}).iter()", other.code)
            } else {
                format!("({}).as_ref().into_iter().flatten()", other.code)
            };
            Ok(JsValue::new(
                format!(
                    "{{ let mut __cc = {r}.clone(); __cc.extend({s}.map(|x| serde_json::to_value(x).unwrap_or(serde_json::Value::Null))); __cc }}",
                    r = recv.code,
                    s = iter_src
                ),
                JsType::JsonVec,
            ))
        }
        // N21: a JSON slot concat'd with a STRING list (`x = rules-json
        // .concat(strList)`, routes/118) — the strings widen to
        // Value::String elements.
        (JsType::Json | JsType::OptJson, JsType::VecStr | JsType::StrArr) => {
            let recv_arr = match recv.ty {
                JsType::OptJson => format!("{}.as_ref().and_then(|v| v.as_array())", recv.code),
                _ => format!("{}.as_array()", recv.code),
            };
            Ok(JsValue::new(
                format!(
                    "{{ let mut __cc: Vec<serde_json::Value> = {a}.cloned().unwrap_or_default(); __cc.extend({b}.iter().map(|s| serde_json::Value::String(s.clone()))); __cc }}",
                    a = recv_arr,
                    b = other.code
                ),
                JsType::JsonVec,
            ))
        }
        // N21/G8: two JSON arrays concatenated (`collectObjectsByPrefix(..)
        // .concat(collectObjectsByPrefix(..))`, func/ai_gen.js). JS merges
        // the element lists, so the result is one JSON array.
        (JsType::Json | JsType::OptJson, JsType::Json | JsType::OptJson) => {
            let a = match recv.ty {
                JsType::OptJson => format!("{}.as_ref().and_then(|v| v.as_array())", recv.code),
                _ => format!("{}.as_array()", recv.code),
            };
            let b = match other.ty {
                JsType::OptJson => format!("{}.as_ref().and_then(|v| v.as_array())", other.code),
                _ => format!("{}.as_array()", other.code),
            };
            Ok(JsValue::new(
                format!(
                    "{{ let mut __cc: Vec<serde_json::Value> = {a}.cloned().unwrap_or_default(); __cc.extend({b}.cloned().unwrap_or_default()); __cc }}"
                ),
                JsType::JsonVec,
            ))
        }
        // N24: String.prototype.concat (`obj.attr_value.concat("橙分期")`,
        // routes/118 L572) — JS `s.concat(x)` is `s + x`. A string-typed
        // receiver cannot be the Array concat, so this arm is unambiguous.
        (JsType::Str | JsType::OptStr | JsType::VecStrElem, JsType::Str | JsType::OptStr) => {
            let r = match recv.ty {
                JsType::OptStr => recv.unwrap_str_or_empty(),
                JsType::VecStrElem => format!("{}.clone()", recv.code),
                _ => display_arg(&recv.code),
            };
            let b = match other.ty {
                JsType::OptStr => other.unwrap_str_or_empty(),
                _ => display_arg(&other.code),
            };
            // B5c pass 2: a nested concat operand merges into the outer
            // format! (format_in_format_args); scanner rejection keeps
            // the nested emission.
            let fmt_out = concat_format(&[&r, &b])
                .unwrap_or_else(|| format!("format!(\"{{}}{{}}\", {}, {})", r, b));
            Ok(JsValue::new(fmt_out, JsType::Str))
        }
        _ => Err(TranslateError::unsupported(
            "concat_operand_types",
            format!(
                "receiver {}, argument {} at L{}",
                recv_ty.name(),
                arg_ty.name(),
                line_of(ctx.source, arg.span().start)
            ),
        )),
    }
}
