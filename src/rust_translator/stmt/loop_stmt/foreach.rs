// forEach lowering: iter_callback driver, the four inlined forEach shapes
// (call/list/struct/json), the arrow/body write probes, and the private
// AssignWriteScan visitor. Moved verbatim from loop_stmt.rs.
use super::super::*;
use super::*;

pub(in crate::rust_translator::stmt) fn translate_iter_callback(
    call: &CallExpression<'_>,
    spec: &crate::inline_libraries::IterCallback,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    use oxc::ast::ast::ArrayExpressionElement;

    // Arg 0: the order local (projection root). Its raw JSON is `json_param`,
    // emitted by the load() translation.
    let order_arg = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("iter_callback_arg_form", "arg 0"))?;
    let order_name = match order_arg {
        Expression::Identifier(id) => id.name.to_string(),
        _ => {
            return Err(TranslateError::unsupported(
                "iter_callback_order_form",
                "arg 0 must be the projection identifier",
            ))
        }
    };
    // Arg 0: the raw order JSON. Two binding shapes carry it: the entry's
    // `load()` projection (its raw JSON is the configured `json_param` local)
    // and a raw-JSON local — a helper parameter typed `serde_json::Value`
    // (`uimFail(code, order)` in routes/40, `updateOutbound(order)` in
    // routes/58, `saveRelateInfo(order, …)`). A projection cannot be indexed
    // by a dynamic key, so both shapes read through the JSON value.
    let json_src = match scope.lookup(&order_name) {
        Some(VarKind::Projection { .. }) => ctx.rust_name(&spec.json_param),
        Some(VarKind::JsonValue) | Some(VarKind::CardJson) | Some(VarKind::CardJsonOwned) => {
            ctx.rust_name(&order_name)
        }
        // N26: the route's `extra` param IS a `serde_json::Value` local
        // (routes/78 `searchAllCard(extra, (item, phoneType) => ...)`) —
        // same read-through-the-JSON shape as JsonValue.
        Some(VarKind::Extra) => ctx.rust_name(&order_name),
        _ => {
            return Err(TranslateError::unsupported(
                "iter_callback_order_form",
                format!(
                    "arg 0 `{}` is not the load() projection (kind: {:?})",
                    order_name,
                    scope.lookup(&order_name)
                ),
            ))
        }
    };

    // Arg 1: non-async single-param arrow function.
    let cb_arg = call
        .arguments
        .get(1)
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("iter_callback_arg_form", "arg 1 (callback)"))?;
    let arrow = match cb_arg {
        Expression::ArrowFunctionExpression(a) if !a.r#async => a,
        _ => {
            return Err(TranslateError::unsupported(
                "iter_callback_cb_form",
                "callback must be a non-async arrow function",
            ))
        }
    };
    let cb_params = &arrow.params.items;
    // One param (the card) or two (the card plus its field name — the second
    // JS argument of the library callback, used as a literal in the body).
    if cb_params.is_empty() || cb_params.len() > 2 {
        return Err(TranslateError::unsupported(
            "iter_callback_cb_params",
            format!("{} callback params", cb_params.len()),
        ));
    }
    let cb_param = cb_params[0]
        .pattern
        .get_identifier_name()
        .map(|n| n.to_string())
        .ok_or_else(|| TranslateError::unsupported("iter_callback_cb_param", "non-identifier"))?;
    let cb_field_param = match cb_params.get(1) {
        Some(p) => Some(
            p.pattern
                .get_identifier_name()
                .map(|n| n.to_string())
                .ok_or_else(|| {
                    TranslateError::unsupported("iter_callback_cb_param", "non-identifier")
                })?,
        ),
        None => None,
    };

    // Args 2/3: the card-field list / order-type list — string-literal arrays
    // only. Defaults come from the entry's config.
    let mut phone_types: Vec<String> = spec.phone_types.clone();
    let mut order_types: Vec<String> = spec.order_types.clone();

    let str_lit_array = |arg: &Expression| -> Option<Vec<String>> {
        match arg {
            Expression::ArrayExpression(arr) => {
                let mut out: Vec<String> = Vec::with_capacity(arr.elements.len());
                for el in arr.elements.iter() {
                    match el {
                        ArrayExpressionElement::StringLiteral(lit) => {
                            out.push(lit.value.to_string())
                        }
                        // `[...phone_type_var, "x", ...]` — spread of the
                        // configured card-field list expands statically.
                        //
                        // N21/G9: a spread of a MODULE-LEVEL const string
                        // array expands too (`[...phoneTypeList,
                        // ...telephoneTypeList, "broadband"]`, routes/168.js)
                        // — the const's inlined literal carries its elements.
                        ArrayExpressionElement::SpreadElement(sp) => {
                            if let Expression::Identifier(id) = &sp.argument {
                                if id.name.as_str() == spec.phone_type_var {
                                    out.extend(spec.phone_types.iter().cloned());
                                    continue;
                                }
                                let spread = ctx
                                    .const_lookup
                                    .get(id.name.as_str())
                                    .filter(|c| c.kind == "str_arr")
                                    .map(|c| string_literals_of_vec_code(&c.code));
                                if let Some(items) = spread {
                                    out.extend(items);
                                    continue;
                                }
                            }
                            return None;
                        }
                        _ => return None,
                    }
                }
                if out.is_empty() {
                    None
                } else {
                    Some(out)
                }
            }
            _ => None,
        }
    };

    if let Some(pt_arg) = call.arguments.get(2).and_then(|a| a.as_expression()) {
        match str_lit_array(pt_arg) {
            Some(list) if !list.is_empty() => phone_types = list,
            // Bare `phone_type_var` identifier: the configured list.
            None if matches!(pt_arg, Expression::Identifier(id) if id.name.as_str() == spec.phone_type_var) =>
                {}
            _ => {
                return Err(TranslateError::unsupported(
                    "iter_callback_phone_types",
                    "phoneTypes must be a non-empty string-literal array",
                ))
            }
        }
    }
    if let Some(ot_arg) = call.arguments.get(3).and_then(|a| a.as_expression()) {
        match str_lit_array(ot_arg) {
            Some(list) if !list.is_empty() => order_types = list,
            _ => {
                return Err(TranslateError::unsupported(
                    "iter_callback_order_types",
                    "orderTypes must be a non-empty string-literal array",
                ))
            }
        }
    }

    let phone_types_lit = phone_types
        .iter()
        .map(|s| rust_string_lit(s))
        .collect::<Vec<_>>()
        .join(", ");
    let order_types_lit = order_types
        .iter()
        .map(|s| rust_string_lit(s))
        .collect::<Vec<_>>()
        .join(", ");

    let mut out = String::new();
    out.push_str(&format!("    for phone_type in [{}] {{\n", phone_types_lit));
    // Bind the raw card JSON to the CALLBACK PARAM NAME so member chains in
    // the callback body (`numberCard.open_id`) resolve against this local.
    // JS: `if (!numberCard) continue` — a missing OR null card skips.
    out.push_str(&format!(
        "        let {} = match {}.get(phone_type) {{ Some(c) if !c.is_null() => c, _ => continue }};\n",
        ctx.rust_name(&cb_param),
        json_src
    ));
    // JS truthiness, not mere presence: `if (!orderType)` fires for an EMPTY
    // string too (`order_type: ""` is falsy), and `orderType && ...includes`
    // is false for it — so an empty `order_type` must behave exactly like an
    // absent one (Batch4 #6: searchAllCard 空串守卫).
    out.push_str(&format!(
        "        let order_type = {}.get(\"order_type\").and_then(|v| v.as_str()).filter(|s| !s.is_empty());\n",
        ctx.rust_name(&cb_param)
    ));
    out.push_str(&format!(
        "        let matched = match order_type {{ None => true, Some(t) => [{}].iter().any(|x| x == &t) }};\n",
        order_types_lit
    ));
    // Callback body: bind the param as CardJson inside a nested scope, then
    // translate statements. An expression-bodied callback (`item => x = y`)
    // goes through translate_expr_stmt directly.
    scope.push();
    scope.declare(&cb_param, VarKind::CardJson);
    // Second callback param = the card field name the library passes along
    // (`(business, businessType) => …`). JS hands it a string. DECLARED
    // before any guard-condition translation (a folded condition may
    // reference it); the binding LINE still emits after the guard row.
    if let Some(field_param) = &cb_field_param {
        scope.declare(field_param, VarKind::Str);
    }
    // B6b (collapsible if): a callback body whose SINGLE meaningful
    // statement is an else-less if folds its condition into the
    // `matched` guard — `if matched { if C {..} }` emits as
    // `if matched && C {..}` (identical evaluation: `&&` is
    // short-circuit and `matched` is a plain bool local), dropping
    // clippy collapsible_if on the loop body. Structure-only decision
    // BEFORE the head row; the condition translates with the field
    // param already in scope.
    let mut fold: Option<&oxc::ast::ast::IfStatement> = None;
    if arrow.get_expression().is_none() {
        if let Some(body) = arrow.get_function_body() {
            let stmts: Vec<&Statement> = body
                .statements
                .iter()
                .filter(|s| !matches!(s, Statement::EmptyStatement(_)))
                .collect();
            if stmts.len() == 1 {
                if let Statement::IfStatement(inner) = stmts[0] {
                    if inner.alternate.is_none() {
                        fold = Some(inner);
                    }
                }
            }
        }
    }
    match fold {
        Some(inner) => {
            let c = crate::rust_translator::defer::resolve_expr_owned(&inner.test, ctx, scope)?;
            let c_raw = c.truthy();
            let c_code = crate::rust_translator::expr::unwrap_outer_parens(&c_raw);
            let guard = crate::rust_translator::expr::and_join_conditions("matched", c_code);
            out.push_str(&format!("        if {guard} {{\n"));
        }
        None => out.push_str("        if matched {\n"),
    }
    if let Some(field_param) = &cb_field_param {
        out.push_str(&format!(
            "            let {}: String = phone_type.to_string();\n",
            ctx.rust_name(field_param)
        ));
    }
    let emit = |out: &mut String, inner: String| {
        for line in inner.lines() {
            let trimmed = line.strip_prefix("    ").unwrap_or(line);
            out.push_str("            ");
            out.push_str(trimmed);
            out.push('\n');
        }
    };
    match fold {
        Some(inner) => match &inner.consequent {
            Statement::BlockStatement(blk) => {
                for s in blk.body.iter() {
                    let code = translate_stmt(s, ctx, scope, fields_literal)?;
                    emit(&mut out, code);
                }
            }
            single => {
                let code = translate_stmt(single, ctx, scope, fields_literal)?;
                emit(&mut out, code);
            }
        },
        None => match arrow.get_expression() {
            Some(e) => {
                let inner = translate_expr_stmt(e, ctx, scope, fields_literal)?;
                emit(&mut out, inner);
            }
            None => {
                let body = arrow.get_function_body().ok_or_else(|| {
                    TranslateError::unsupported("iter_callback_cb_body", "no body")
                })?;
                for s in body.statements.iter() {
                    let inner = translate_stmt(s, ctx, scope, fields_literal)?;
                    emit(&mut out, inner);
                }
            }
        },
    }
    scope.pop();

    out.push_str("        }\n");
    out.push_str("    }\n");
    Ok(out)
}

/// Translate a NON-optional `(recv || []).forEach(item => { ... })` call in
/// statement position. The receiver is a dynamic-JSON array source recognized
/// by `json_array_source` — an Extra chain (`extra.file_list`), a JsonValue
/// chain, a JsonVec local, a `JsonFindOpt` local, or a `(x || [])` fallback.
/// Inlined as:
///
/// ```text
/// if let Some(list) = <src> {
///     for item in list {
///         // callback body, `item` bound as &serde_json::Value (CardJson);
///         // bare `return` -> `continue`
///     }
/// }
/// ```
///
/// The callback param is bound as `VarKind::CardJson` so member chains
/// (`item.file_name`) resolve through the JSON chain walker. Nesting (a
/// forEach inside a forEach / iter_callback) is fine — `in_callback` is
/// saved and restored around the body.
///
/// Translate the body of a forEach callback arrow: an expression-arrow body
/// becomes an expression statement; a block body is each statement in turn
/// (first error aborts). Shared by the non-optional / list / struct-list
/// forEach translators.
pub(in crate::rust_translator::stmt) fn translate_arrow_body(
    arrow: &ArrowFunctionExpression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    if let Some(e) = arrow.get_expression() {
        translate_expr_stmt(e, ctx, scope, fields_literal)
    } else if let Some(body) = arrow.get_function_body() {
        let mut buf = String::new();
        let mut failed = None;
        for s in body.statements.iter() {
            match translate_stmt(s, ctx, scope, fields_literal) {
                Ok(code) => buf.push_str(&code),
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(buf),
        }
    } else {
        Err(TranslateError::unsupported(
            "forEach_body",
            "arrow has no body",
        ))
    }
}

/// saved and restored around the body.
pub(in crate::rust_translator::stmt) fn translate_call_foreach_stmt(
    call: &CallExpression<'_>,
    recv_expr: &Expression<'_>,
    src: &str,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    let arg = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("forEach_arg_form", "no argument"))?;
    let arrow = match arg {
        Expression::ArrowFunctionExpression(a) if !a.r#async => a,
        _ => {
            return Err(TranslateError::unsupported(
                "forEach_arg_form",
                "argument is not a sync arrow function",
            ))
        }
    };
    let items = &arrow.params.items;
    // `(item, i) => ...` — the second forEach parameter is the index
    // (routes/接口订单修改.js). A third (`array`) never occurs in the corpus.
    if items.is_empty() || items.len() > 2 {
        return Err(TranslateError::unsupported(
            "forEach_params",
            format!("{} params", items.len()),
        ));
    }
    let param = items[0]
        .pattern
        .get_identifier_name()
        .ok_or_else(|| TranslateError::unsupported("forEach_param_form", "non-identifier param"))?
        .to_string();
    let index_param = match items.get(1) {
        Some(p) => Some(
            p.pattern
                .get_identifier_name()
                .ok_or_else(|| {
                    TranslateError::unsupported("forEach_index_form", "non-identifier index param")
                })?
                .to_string(),
        ),
        None => None,
    };

    let mut out = String::new();
    // N11a — WRITE-THROUGH detection: does the callback body ASSIGN through
    // the element (`val["已有接入号"] = x`, create_modify.js / routes/91)?
    // A borrowed `&Value` element has no IndexMut, so the loop must iterate
    // the array MUTABLY — which needs a `gm`-chain receiver rooted at an
    // owned JSON local. When the receiver cannot go mutable the file fails
    // closed (`foreach_mut_source`) rather than writing into a clone.
    let writes_elem = arrow_writes_param(arrow, &param);
    let (src_owned, iter_suffix) = if writes_elem {
        (
            crate::rust_translator::expr::json_array_source_mut(recv_expr, ctx, scope)?
                .ok_or_else(|| {
                    if std::env::var("JS2RUST_HELPER_DEBUG").is_ok() {
                        let mut probe = recv_expr;
                        while let oxc::ast::ast::Expression::ParenthesizedExpression(p) = probe {
                            probe = &p.expression;
                        }
                        if let oxc::ast::ast::Expression::LogicalExpression(log) = probe {
                            probe = &log.left;
                        }
                        let root = crate::rust_translator::expr::member_chain_root_links(probe)
                            .map(|(r, l)| format!("{r} ({} links)", l.len()))
                            .unwrap_or_else(|| "<no chain>".to_string());
                        let kind = crate::rust_translator::expr::member_chain_root_links(probe)
                            .and_then(|(r, _)| scope.lookup(&r).map(|k| format!("{k:?}")))
                            .unwrap_or_else(|| "<none>".to_string());
                        eprintln!(
                            "FOREACH-MUT DEBUG: recv root {root} kind {kind} for `{}`",
                            probe.span().source_text(ctx.source)
                        );
                    }
                    TranslateError::unsupported(
                        "foreach_mut_source",
                        format!(
                            "write-through forEach receiver `{}` cannot go mutable",
                            param
                        ),
                    )
                })?,
            ".iter_mut().",
        )
    } else {
        (src.to_string(), ".iter().")
    };
    let src: &str = &src_owned;
    match &index_param {
        Some(_) => out.push_str(&format!(
            "    if let Some(list) = {} {{\n        for (__i, {}) in list{}enumerate() {{\n",
            src,
            ctx.rust_name(&param),
            iter_suffix
        )),
        None => out.push_str(&format!(
            "    if let Some(list) = {} {{\n        for {} in list {{\n",
            src,
            ctx.rust_name(&param)
        )),
    }
    scope.push();
    scope.declare(&param, VarKind::CardJson);
    if let Some(idx) = &index_param {
        scope.declare(idx, VarKind::Num);
    }
    let prev = ctx.in_callback.replace(true);
    // Re-indent the callback body: translate_stmt emits 4-space lines; the
    // loop body is nested two levels deeper (12 spaces).
    let reindent = |inner: &str, out: &mut String| {
        for line in inner.lines() {
            let trimmed = line.strip_prefix("    ").unwrap_or(line);
            out.push_str("            ");
            out.push_str(trimmed);
            out.push('\n');
        }
    };
    let inner = translate_arrow_body(arrow, ctx, scope, fields_literal);
    ctx.in_callback.set(prev);
    scope.pop();
    let mut body_buf = String::new();
    // The index parameter is a JS number — bind it before the body so the
    // scope lookup inside `translate_stmt` finds an i64 local.
    if let Some(idx) = &index_param {
        body_buf.push_str(&format!("            let {}: i64 = __i as i64;\n", idx));
    }
    reindent(&inner?, &mut body_buf);
    out.push_str(&body_buf);
    out.push_str("        }\n    }\n");
    Ok(out)
}

/// N11a: does the forEach callback body ASSIGN through the element? Any
/// `param[...] = ...` / `param.x = ...` target rooted at the callback
/// parameter (at any nesting depth, including inner callbacks) means the
/// loop must iterate the array mutably. Reads alone don't count.
/// Shared assignment-target scanner: reports whether any visited statement
/// assigns THROUGH a member chain rooted at `param` (`x["k"] = ..`,
/// `x.a.b = ..`) or reassigns `param` outright.
struct AssignWriteScan<'b> {
    param: &'b str,
    hit: bool,
}
impl<'a> oxc::ast_visit::Visit<'a> for AssignWriteScan<'_> {
    fn visit_assignment_expression(&mut self, it: &oxc::ast::ast::AssignmentExpression<'a>) {
        use oxc::ast::ast::AssignmentTarget;
        // Root of the assignment target: walk down member chains to the
        // base identifier (the same shape `l2_assign_path` accepts).
        let mut cursor: Option<&oxc::ast::ast::Expression<'a>> = match &it.left {
            AssignmentTarget::ComputedMemberExpression(m) => Some(&m.object),
            AssignmentTarget::StaticMemberExpression(m) => Some(&m.object),
            AssignmentTarget::AssignmentTargetIdentifier(id) => {
                if id.name == self.param {
                    self.hit = true;
                }
                None
            }
            _ => None,
        };
        while let Some(e) = cursor {
            match e {
                oxc::ast::ast::Expression::ComputedMemberExpression(m) => cursor = Some(&m.object),
                oxc::ast::ast::Expression::StaticMemberExpression(m) => cursor = Some(&m.object),
                oxc::ast::ast::Expression::ParenthesizedExpression(p) => {
                    cursor = Some(&p.expression)
                }
                oxc::ast::ast::Expression::Identifier(id) => {
                    if id.name == self.param {
                        self.hit = true;
                    }
                    cursor = None;
                }
                _ => cursor = None,
            }
        }
        oxc::ast_visit::walk::walk_assignment_expression(self, it);
    }
}

pub(crate) fn arrow_writes_param(arrow: &ArrowFunctionExpression<'_>, param: &str) -> bool {
    use oxc::ast_visit::Visit;
    let mut scan = AssignWriteScan { param, hit: false };
    if let Some(body) = arrow.get_function_body() {
        for s in body.statements.iter() {
            scan.visit_statement(s);
        }
    }
    scan.hit
}

/// N23c: does the loop body assign through a member chain rooted at the
/// loop variable (`for (const x of xs) { x["k"] = v }`)? The Rust `for`
/// pattern then needs `mut` (the element is an owned `Value` on every
/// corpus path that does this — create_order feeItemObj/orderData).
pub(crate) fn loop_body_writes_elem(body: &Statement<'_>, elem: &str) -> bool {
    use oxc::ast_visit::Visit;
    let mut scan = AssignWriteScan {
        param: elem,
        hit: false,
    };
    scan.visit_statement(body);
    scan.hit
}

/// `X.forEach(item => { ... })` in statement position where `X` is an
/// ordinary LIST-valued expression (not a JSON-chain array source, not a
/// projection struct list). The dominant corpus shape is
/// `Object.keys(obj || {}).forEach(name => { ... })` — the receiver is a
/// `Vec<String>` (VecStr). Other accepted receivers are the string-slice
/// shapes (StrArr / StrArrRef / OptStrArr) and Vec<Value> (JsonVec).
///
/// The callback returns `undefined` in JS; in statement position the value
/// is discarded, so the whole construct lowers to a plain `for` loop. Bare
/// `return` inside the callback becomes `continue` (see translate_expr_stmt's
/// `ctx.in_callback` handling) — matching `forEach`'s skip-only semantics.
///
/// Returns `Ok(None)` when the receiver is not a list shape so the caller
/// can try other interpretations.
pub(in crate::rust_translator::stmt) fn translate_list_foreach_stmt(
    call: &CallExpression<'_>,
    recv: &crate::rust_translator::jsvalue::JsValue,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<Option<String>, TranslateError> {
    use crate::rust_translator::jsvalue::JsType;

    // Element binding + iteration expression per receiver shape. Each entry
    // is (iterable expression, VarKind bound to the callback param).
    let (iter, bind_kind): (String, VarKind) = match recv.ty {
        // Projection STRUCT LIST reached as a VALUE rather than through
        // `struct_list_foreach_source` — e.g. the inner loop of
        // `order.accept_complete_values?.forEach(item => item.attr_list
        // .forEach(value => …))` (routes/22.js). The receiver nests inside
        // another inlined callback, so only the translated VALUE (with its
        // `elem_chain` provenance) is available here. Bind the element as a
        // borrowing ClosureElemRef exactly as the outer form does; without
        // this arm the receiver falls through to `Ok(None)` and the whole
        // file is dropped from the Rust tier.
        JsType::OptList if recv.elem_chain.is_some() => {
            let (root, path) = recv.elem_chain.clone().expect("checked above");
            // A slice view (`(x || [])`) is `Option<&[T]>`, not an owned
            // `Option<Vec<T>>` — `.as_ref()` on a bare `Vec<T>` (the `[T!]!`
            // case) would not compile, so own the view first.
            let list_code = if recv.slice_view {
                crate::rust_translator::expr::own_slice_view(&recv.code)
            } else {
                recv.code.clone()
            };
            let guard = if recv.non_null_list && !recv.slice_view {
                // `[T!]!` is a bare `Vec<T>`: no Option to unwrap.
                format!("{}.iter()", list_code)
            } else {
                format!(
                    "{}.as_ref().map_or([].as_slice(), Vec::as_slice).iter()",
                    list_code
                )
            };
            (guard, VarKind::ClosureElemRef { root, path })
        }
        // Vec<String> / Set<String> local.
        JsType::VecStr | JsType::StrSet => (
            format!("{}.iter().map(|s| s.to_string())", recv.code),
            VarKind::Str,
        ),
        // `&[&str]` / `&[String]` slice literal, or a slice VIEW produced by
        // `(nullable || [])`. Both are already slices — `.as_deref()` would
        // be a second deref (`Option<&&[T]>` / no method at all).
        JsType::StrArr | JsType::StrArrRef => (
            format!("{}.iter().map(|s| s.to_string())", recv.code),
            VarKind::Str,
        ),
        // Option<Vec<String>> route param — None iterates zero times.
        // A slice view of the SAME JS shape is `Option<&[String]>`: own it
        // first so `.as_deref()` has an `Option<Vec<String>>` to work on.
        JsType::OptStrArr => {
            let list_code = if recv.slice_view {
                crate::rust_translator::expr::own_slice_view(&recv.code)
            } else {
                recv.code.clone()
            };
            (
                format!(
                    "{}.as_deref().unwrap_or(&[]).iter().map(|s| s.to_string())",
                    list_code
                ),
                VarKind::Str,
            )
        }
        // Vec<serde_json::Value> (filter/map result local). B6d (cloned):
        // the callback body only ever BORROWS each element (clippy
        // `unnecessary_cloned` on the emitted `.iter().cloned()`), so a
        // `.iter()` borrow yields the same `&Value` the body reads (member
        // chains auto-derive the borrowed-root `g(elem, ..)` via the
        // CardJson binding). Bound as CardJson (a `&Value` element
        // reference) — no owned clone, no ownership loss.
        JsType::JsonVec => (format!("{}.iter()", recv.code), VarKind::CardJson),
        _ => return Ok(None),
    };

    // Non-async arrow-function argument with one or two identifier params.
    // JS passes `(value, index)`; the index is the loop position, which
    // `enumerate()` supplies. Corpus: `list.forEach((item, index) => ..)`
    // in ai.getNumList / sync.convertTimeFormat.
    let arg = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("forEach_arg_form", "no argument"))?;
    let arrow = match arg {
        Expression::ArrowFunctionExpression(a) if !a.r#async => a,
        _ => {
            return Err(TranslateError::unsupported(
                "forEach_arg_form",
                "argument is not a sync arrow function",
            ))
        }
    };
    let items = &arrow.params.items;
    if items.is_empty() || items.len() > 2 {
        return Err(TranslateError::unsupported(
            "forEach_params",
            format!("{} params", items.len()),
        ));
    }
    let param = items[0]
        .pattern
        .get_identifier_name()
        .ok_or_else(|| TranslateError::unsupported("forEach_param_form", "non-identifier param"))?
        .to_string();
    let index = match items.get(1) {
        Some(p) => Some(
            p.pattern
                .get_identifier_name()
                .ok_or_else(|| {
                    TranslateError::unsupported("forEach_param_form", "non-identifier index param")
                })?
                .to_string(),
        ),
        None => None,
    };

    let mut out = String::new();
    match &index {
        // `(v, i)` — the second callback argument is the position. JS numbers
        // are i64 here; `enumerate()` yields usize, cast once per iteration.
        Some(idx) => out.push_str(&format!(
            "    for (__idx, {p}) in ({iter}).enumerate() {{\n        let {i}: i64 = __idx as i64;\n",
            p = ctx.rust_name(&param),
            i = ctx.rust_name(idx),
            iter = iter,
        )),
        None => out.push_str(&format!("    for {} in {} {{\n", ctx.rust_name(&param), iter)),
    }

    scope.push();
    scope.declare(&param, bind_kind);
    if let Some(idx) = &index {
        scope.declare(idx, VarKind::Num);
    }
    let prev = ctx.in_callback.replace(true);
    // translate_stmt emits 4-space lines; the loop body sits one level
    // deeper (8 spaces).
    let reindent = |inner: &str, out: &mut String| {
        for line in inner.lines() {
            let trimmed = line.strip_prefix("    ").unwrap_or(line);
            out.push_str("        ");
            out.push_str(trimmed);
            out.push('\n');
        }
    };
    let inner = translate_arrow_body(arrow, ctx, scope, fields_literal);
    ctx.in_callback.set(prev);
    scope.pop();
    let mut body_buf = String::new();
    reindent(&inner?, &mut body_buf);
    out.push_str(&body_buf);
    out.push_str("    }\n");
    Ok(Some(out))
}

/// `(order.file_list_values || []).forEach(item => { ... })` where the
/// receiver is a PROJECTION STRUCT LIST (Option<Vec<FacetXxx>>, elem_chain
/// provenance). Inline as:
///
/// ```text
/// if let Some(list) = <recv>.as_ref() {
///     for item in list {
///         // callback body; `item` binds ClosureElemRef — `item.file_name`
///         // -> `item.file_name.clone()` (Option<String>)
///     }
/// }
/// ```
///
/// The callback param is bound as `VarKind::ClosureElemRef` so member
/// accesses resolve through the projection walk (borrow-preserving clones).
/// Bare `return` inside the callback becomes `continue`. Nested JSON
/// sources inside the body (e.g. `(file_list || []).some(...)`) resolve
/// through json_array_source as usual.
pub(in crate::rust_translator::stmt) fn translate_struct_foreach_stmt(
    call: &CallExpression<'_>,
    src: &crate::rust_translator::expr::StructForeachSource,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    let arg = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("forEach_arg_form", "no argument"))?;
    let arrow = match arg {
        Expression::ArrowFunctionExpression(a) if !a.r#async => a,
        _ => {
            return Err(TranslateError::unsupported(
                "forEach_arg_form",
                "argument is not a sync arrow function",
            ))
        }
    };
    let items = &arrow.params.items;
    if items.len() != 1 {
        return Err(TranslateError::unsupported(
            "forEach_params",
            format!("{} params", items.len()),
        ));
    }
    let param = items[0]
        .pattern
        .get_identifier_name()
        .ok_or_else(|| TranslateError::unsupported("forEach_param_form", "non-identifier param"))?
        .to_string();

    let mut out = String::new();
    // A schema non-null list field (`[T!]!`) is already a bare `Vec<T>` —
    // there is no Option to unwrap, and `.as_ref()` on a `Vec<T>` produces
    // `&Vec<T>` (whose `if let Some(..)` never matches, and whose type
    // parameter the compiler cannot even infer: E0282/E0277).
    if src.non_null {
        out.push_str(&format!(
            "    for {} in {}.iter() {{\n",
            ctx.rust_name(&param),
            src.recv_code
        ));
    } else {
        out.push_str(&format!(
            "    if let Some(list) = {}.as_ref() {{\n        for {} in list {{\n",
            src.recv_code,
            ctx.rust_name(&param)
        ));
    }
    scope.push();
    scope.declare(
        &param,
        VarKind::ClosureElemRef {
            root: src.src_root.clone(),
            path: src.path.clone(),
        },
    );
    let prev = ctx.in_callback.replace(true);
    // Re-indent the callback body: translate_stmt emits 4-space lines; the
    // loop body is nested two levels deeper (12 spaces).
    let reindent = |inner: &str, out: &mut String| {
        for line in inner.lines() {
            let trimmed = line.strip_prefix("    ").unwrap_or(line);
            out.push_str("            ");
            out.push_str(trimmed);
            out.push('\n');
        }
    };
    let inner = translate_arrow_body(arrow, ctx, scope, fields_literal);
    ctx.in_callback.set(prev);
    scope.pop();
    let mut body_buf = String::new();
    reindent(&inner?, &mut body_buf);
    out.push_str(&body_buf);
    if src.non_null {
        out.push_str("    }\n");
    } else {
        out.push_str("        }\n    }\n");
    }
    Ok(out)
}

/// Translate an expression statement of the form
/// `receiver?.chain?.forEach(item => { ... })` where the receiver chain is a
/// `serde_json::Value` local (a `(await eop157(...))` host-call return, i.e.
/// `VarKind::JsonValue`). The whole array traversal is inlined as a Rust
/// nested for-loop:
///
/// ```text
/// if let Some(arr) = callResp.get("grid").and_then(|v| v.as_array()) {
///     for item in arr {
///         // ... callback body, with `item` bound as a &serde_json::Value
///     }
/// }
/// ```
///
/// JS `forEach` skips holes but always invokes for each present element; the
/// receiver chain (`callResp?.grid`) is the same `.get(...)` chain used
/// elsewhere on JsonValue locals. The callback MUST be a synchronous single-
/// parameter arrow (corpus shape). The callback param is bound as
/// `VarKind::CardJson` so `item?.cols` etc. resolve like the iter_callback
/// callback (JsonValue member chain).
///
/// Nested `forEach` inside the callback is NOT yet expanded here — 151.js
/// uses one level of nesting via an inner `.forEach` call in statement
/// position inside the callback body (handled by the same stmt walk).
pub(in crate::rust_translator::stmt) fn translate_json_foreach_stmt(
    _chain: &ChainExpression<'_>,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    // Build the receiver chain: `callResp?.grid` — the call's callee object.
    // The callee is `StaticMemberExpression(forEach)` whose `.object` is the
    // full chain (`callResp?.grid`) — parse it with the chain walker.
    let callee = match &call.callee {
        Expression::StaticMemberExpression(m) => m,
        _ => {
            return Err(TranslateError::unsupported(
                "json_forEach_callee",
                "callee is not a member expression",
            ))
        }
    };
    let recv_expr = &callee.object;

    // The receiver (`callResp?.grid`) is a chain on a serde_json::Value
    // local. Its translated value ends as an OptStr scalar leaf — we only
    // use it to confirm the ROOT is a JsonValue local; the array access is
    // rebuilt below as `root.get("grid")...` (a Value chain).

    // Single argument must be a non-async arrow function.
    let arg = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("json_forEach_arg_form", "no argument"))?;
    let arrow = match arg {
        Expression::ArrowFunctionExpression(a) if !a.r#async => a,
        _ => {
            return Err(TranslateError::unsupported(
                "json_forEach_arg_form",
                "argument is not a sync arrow function",
            ))
        }
    };

    // Single identifier parameter (item).
    let items = &arrow.params.items;
    if items.len() != 1 {
        return Err(TranslateError::unsupported(
            "json_forEach_params",
            format!("{} params", items.len()),
        ));
    }
    let param = items[0]
        .pattern
        .get_identifier_name()
        .ok_or_else(|| {
            TranslateError::unsupported("json_forEach_param_form", "non-identifier param")
        })?
        .to_string();

    // Receiver chain expression for the `.as_array()` guard: `callResp.grid`
    // — recv.code is the `callResp.get("grid").and_then(...)...` chain; but
    // that already ends with a scalar-leaf extraction (OptStr). For a
    // forEach the receiver must be an ARRAY — strip the leaf extraction and
    // keep the `Value` chain (get on the Value array).
    //
    // We rebuild the receiver array access: the chain walker returns
    // `callResp.get("grid").and_then(|v| v.as_str())...` (OptStr). Instead
    // translate the chain to a Value: use `build_json_value_chain` on the
    // root with the raw links. To keep it simple, we re-derive the array
    // access from the receiver expression by using translate_chain on the
    // member path directly with a Value-preserving adapter.
    //
    // Approach: re-parse the receiver as a Value chain rooted at the
    // JsonValue identifier. `recv_expr` is a member chain; we translate it
    // via translate_member_chain but that returns OptStr. Instead, find the
    // root identifier and walk the links ourselves.
    //
    // The receiver may be a bare `StaticMemberExpression`/`ComputedMemberExpression`
    // (oxc flattens `callResp?.grid` into a plain member when the chain root
    // is the only link) or a `ChainExpression` for longer chains.
    // Extract the ROOT identifier + links in one pass, then check the root.
    let mut links: Vec<String> = Vec::new();
    let mut cursor: &Expression = recv_expr;
    // The loop only exits by `break`-ing with the root name; every other
    // path returns, so no `Option` sentinel is needed.
    let root_name = loop {
        match cursor {
            Expression::ChainExpression(c) => {
                let m = c
                    .expression
                    .as_member_expression()
                    .ok_or_else(|| TranslateError::unsupported("json_forEach_chain", "chain"))?;
                cursor = match m {
                    MemberExpression::StaticMemberExpression(sm) => &sm.object,
                    MemberExpression::ComputedMemberExpression(cm) => &cm.object,
                    _ => return Err(TranslateError::unsupported("json_forEach_chain", "chain")),
                };
            }
            Expression::StaticMemberExpression(m) => {
                links.push(m.property.name.to_string());
                cursor = &m.object;
            }
            Expression::ComputedMemberExpression(m) => {
                if let Expression::StringLiteral(s) = &m.expression {
                    links.push(s.value.to_string());
                } else if let Expression::NumericLiteral(n) = &m.expression {
                    links.push(format!("[{}]", n.value));
                } else {
                    return Err(TranslateError::unsupported(
                        "json_forEach_key",
                        "dynamic key",
                    ));
                }
                cursor = &m.object;
            }
            Expression::Identifier(id) => break id.name.to_string(),
            _ => {
                return Err(TranslateError::unsupported(
                    "json_forEach_chain",
                    "unsupported chain element",
                ))
            }
        }
    };

    // Check the root is a serde_json::Value local: a JsonValue local
    // (`callResp` from `await eop157(...)`) or a CardJson callback param
    // (`item` — the &Value card in an iter_callback / nested forEach loop).
    match scope.lookup(&root_name) {
        Some(VarKind::JsonValue) | Some(VarKind::CardJson) | Some(VarKind::CardJsonOwned) => {}
        _ => {
            return Err(TranslateError::unsupported(
                "json_forEach_root_kind",
                format!("root `{}` is not a JsonValue", root_name),
            ))
        }
    }

    // links now holds the fields in OUTERMOST-first order; the chain walker
    // returns them in source order (root.grid). Rebuild the .get() chain.
    let mut arr_code = root_name.to_string();
    for link in links.iter().rev() {
        if let Some(field) = link.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            arr_code = format!("{}.get({})", arr_code, field);
        } else {
            arr_code = format!("{}.get(\"{}\")", arr_code, link);
        }
    }
    // .as_array() guard — the receiver may be a non-array Value (JS forEach
    // on undefined would throw; here a missing array just skips).
    let guard = format!(
        "if let Some(arr) = {}.and_then(|v| v.as_array()) {{\n    for {} in arr {{",
        arr_code,
        ctx.rust_name(&param)
    );

    // The callback body: translate each statement with the param bound as a
    // JsonValue.
    let mut out = String::new();
    out.push_str(&format!("    {}\n", guard));
    scope.push();
    scope.declare(&param, VarKind::CardJson);
    if let Some(e) = arrow.get_expression() {
        let inner = translate_expr_stmt(e, ctx, scope, fields_literal)?;
        out.push_str(&inner);
    } else if let Some(body) = arrow.get_function_body() {
        for s in body.statements.iter() {
            let inner = translate_stmt(s, ctx, scope, fields_literal)?;
            out.push_str(&inner);
        }
    } else {
        return Err(TranslateError::unsupported(
            "json_forEach_body",
            "arrow has no body",
        ));
    }
    scope.pop();
    // Close the `for` loop, then the `if let` guard.
    out.push_str("    }\n    }\n");
    Ok(out)
}
