//! Predicate/callback-block lowering shared by the array-method family
//! (search/map/reduce/sort) and the method-call dispatcher. Pure move
//! from expr.rs; pub(super) marks what expr still calls.
use super::*;

/// The single, non-async arrow-function argument of a call, if any.
pub(super) fn call_arrow_arg<'a>(
    call: &'a CallExpression<'a>,
) -> Option<&'a ArrowFunctionExpression<'a>> {
    let arg = call.arguments.first().and_then(|a| a.as_expression())?;
    match arg {
        Expression::ArrowFunctionExpression(arrow) if !arrow.r#async => Some(arrow),
        _ => None,
    }
}

/// The predicate arrow must have exactly one identifier parameter.
pub(super) fn single_arrow_param(
    arrow: &ArrowFunctionExpression<'_>,
    method: &str,
) -> Result<String, TranslateError> {
    let items = &arrow.params.items;
    if items.len() != 1 {
        return Err(TranslateError::unsupported(
            format!("{}_pred_params", method),
            format!("{} params", items.len()),
        ));
    }
    items[0]
        .pattern
        .get_identifier_name()
        .map(|n| n.to_string())
        .ok_or_else(|| {
            TranslateError::unsupported(
                format!("{}_pred_param_form", method),
                "non-identifier predicate parameter",
            )
        })
}

/// Translate an arrow body given a pre-built scope frame, allowing
/// MULTI-STATEMENT blocks. The block lowers to a Rust block expression
/// `{ <stmts> <tail> }`; an inner `return` binds to the enclosing closure
/// (arrow blocks never nest closures), so only the LAST `return <expr>`
/// becomes the block's tail value — a trailing non-return statement makes
/// the block yield its own (potentially non-Bool) value.
pub(super) fn translate_arrow_block(
    arrow: &ArrowFunctionExpression<'_>,
    method: &str,
    ctx: &RouteCtx,
    body_scope: &mut Scope,
) -> Result<(JsValue, Option<String>), TranslateError> {
    translate_callback_block(
        arrow.get_function_body(),
        arrow.get_expression(),
        method,
        ctx,
        body_scope,
    )
}

/// N23b — the block-lowering core behind `translate_arrow_block`, shared
/// with legacy `function (..) { .. }` callback expressions (routes/46
/// generateUUID L481). `expr` is the concise arrow body (None for fn
/// expressions, which only ever have a block).
/// Returns the translated body plus, for capture-mode map/flatMap bodies
/// that installed the N24 throw-propagation context, the err local name —
/// the map expression builder wraps its output when that local receives a
/// write (see `translate_json_arr_map`).
pub(super) fn translate_callback_block(
    body: Option<&oxc::ast::ast::FunctionBody<'_>>,
    expr: Option<&Expression<'_>>,
    method: &str,
    ctx: &RouteCtx,
    body_scope: &mut Scope,
) -> Result<(JsValue, Option<String>), TranslateError> {
    let Some(body) = body else {
        let expr = expr.ok_or_else(|| {
            TranslateError::unsupported(
                format!("{}_pred_body", method),
                "neither expression nor block body",
            )
        })?;
        return translate_expr(expr, ctx, body_scope).map(|v| (v, None));
    };

    // Single `return <expr>;` — same as the expression form.
    if body.statements.len() == 1 {
        if let Statement::ReturnStatement(ret) = &body.statements[0] {
            let expr = ret.argument.as_ref().ok_or_else(|| {
                TranslateError::unsupported(
                    format!("{}_pred_body", method),
                    "bare return in predicate",
                )
            })?;
            return translate_expr(expr, ctx, body_scope).map(|v| (v, None));
        }
        return Err(TranslateError::unsupported(
            format!("{}_pred_body", method),
            "non-return statement in predicate block",
        ));
    }

    // Multi-statement block: leading statements verbatim (an inner
    // `return x` becomes `return x;` — the closure's return), the trailing
    // `return <expr>` becomes the block's tail value.
    //
    // N22b — map/flatMap are VALUE-PRODUCING: their block `return`s are the
    // ELEMENT, not the closure's result (a Rust `return` would jump out of
    // the map closure and skip the element wrapping — ai_gen
    // getSecondCardNumberPool / gps_limit existCodes). Those translate in
    // capture mode: every return breaks a labeled block with the value
    // normalized to `serde_json::Value`, and the labeled block is the
    // element expression. A fall-through path reaches the trailing
    // `break 'lbl Null` — exactly JS `undefined` as the element. The
    // predicate flag must be OFF in capture mode: the capture check in
    // `translate_stmt` sits behind it and a `return` would otherwise emit
    // the closure's `return x;`.
    // N22b + template.list: `map`/`flatMap` capture by name; the template
    // `list` lowering raises `block_str_capture_pending` when the callback
    // body carries an EARLY `return` (its block is inlined into a
    // `push_str` argument, not a closure — see `BlockRetCapture::Str`).
    let str_capture = ctx.block_str_capture_pending.replace(false);
    let capture_mode = matches!(method, "map" | "flatMap") || str_capture;
    let saved = ctx.in_predicate.replace(!capture_mode);
    let result = (|| -> Result<(JsValue, Option<String>), TranslateError> {
        let mut cap_label: Option<String> = None;
        let mut cap_err: Option<String> = None;
        let mut saved_map_err: Option<(String, String, usize)> = None;
        let mut installed_map_err = false;
        if capture_mode {
            let n = ctx.try_counter.get();
            ctx.try_counter.set(n + 1);
            let label = format!("__mapblk_{n}");
            if str_capture {
                // Strings only: no throw-propagation install — a throw has
                // no Err channel in a String-typed block (the corpus's
                // template callbacks never throw).
                *ctx.block_ret_capture.borrow_mut() = Some(BlockRetCapture::Str(label.clone()));
            } else {
                *ctx.block_ret_capture.borrow_mut() = Some(BlockRetCapture::Value(label.clone()));
                // N24: install the throw-propagation context for this
                // callback — `translate_throw` writes this err local and
                // breaks this label; the map expression builder wraps its
                // output when the err local ends up written
                // (`map_err_written`).
                let err_local = format!("__map_err_{n}");
                let try_depth = ctx.try_labels.borrow().len();
                saved_map_err =
                    ctx.map_err_ctx
                        .replace(Some((err_local.clone(), label.clone(), try_depth)));
                installed_map_err = true;
                cap_err = Some(err_local);
            }
            cap_label = Some(label);
        }
        let mut parts: Vec<String> = Vec::new();
        let last_idx = body.statements.len() - 1;
        let mut tail: Option<JsValue> = None;
        let emitted = (|| -> Result<(), TranslateError> {
            for (i, stmt) in body.statements.iter().enumerate() {
                if !capture_mode && i == last_idx {
                    if let Statement::ReturnStatement(ret) = stmt {
                        let expr = ret.argument.as_ref().ok_or_else(|| {
                            TranslateError::unsupported(
                                format!("{}_pred_body", method),
                                "bare return as block tail",
                            )
                        })?;
                        let v = translate_expr(expr, ctx, body_scope)?;
                        // clippy unused_parens: the block TAIL is a
                        // whole-expression slot — a self-parenthesized
                        // sub-expression passes BARE.
                        parts.push(
                            crate::rust_translator::expr::unwrap_outer_parens(&v.code).to_string(),
                        );
                        tail = Some(v);
                        break;
                    }
                }
                let code =
                    crate::rust_translator::stmt::translate_stmt(stmt, ctx, body_scope, &None)?;
                let code = code.trim();
                if !code.is_empty() {
                    // Newline separator (was a bare space): a block statement
                    // (`if .. { .. }`) followed by an independent `if` on the
                    // SAME line trips clippy possible_missing_else ("looks
                    // like an `else if` but the `else` is missing") even
                    // though the two statements are semantically correct.
                    parts.push(format!("{code}\n"));
                }
            }
            Ok(())
        })();
        if capture_mode {
            *ctx.block_ret_capture.borrow_mut() = None;
        }
        // N24: pop this callback's throw context (even on the error path) —
        // a nested/outer callback must not inherit it. Only the Value
        // capture installed one; a Str capture must leave the OUTER context
        // alone (a template.list nested inside a map body).
        if installed_map_err {
            *ctx.map_err_ctx.borrow_mut() = saved_map_err.take();
        }
        emitted?;
        match tail {
            Some(v) => Ok((
                JsValue::new(format!("{{ {} }}", parts.join("")), v.ty),
                None,
            )),
            None if capture_mode => {
                // The capture path already emitted every `return` as a
                // labeled-block break, so the block always yields — append
                // the fall-through element unless the block already ends in
                // a `return` (then the break is the last statement and no
                // path falls through). JS `undefined` as the element:
                // JSON null for map, "" for the string capture (join turns
                // undefined into the empty string).
                let label = cap_label.as_ref().unwrap();
                if !matches!(body.statements.last(), Some(Statement::ReturnStatement(_))) {
                    let fall = if str_capture {
                        format!("break '{label} String::new();")
                    } else {
                        format!("break '{label} serde_json::Value::Null;")
                    };
                    parts.push(fall);
                }
                let ty = if str_capture {
                    JsType::Str
                } else {
                    JsType::Json
                };
                Ok((
                    JsValue::new(format!("{{ '{label}: {{ {} }} }}", parts.join(" ")), ty),
                    cap_err,
                ))
            }
            None => {
                // Predicate fall-through: a callback that ends without a
                // return yields `undefined`, which ToBoolean coerces to
                // `false` — and every predicate consumer (some/every/find/
                // findIndex/filter) reads the result as bool. When every
                // path DOES return, the trailing `false` is unreachable;
                // when one falls through, it IS the JS answer
                // (control_sms_template.js: `some(template => { ... try {
                // return regex.test(..) } catch { return false } })`).
                // Non-predicate consumers (map/reduce) have no sound
                // default element and stay rejected.
                if matches!(method, "some" | "every" | "find" | "findIndex" | "filter") {
                    parts.push("false".to_string());
                    Ok((
                        JsValue::new(format!("{{ {} }}", parts.join("")), JsType::Bool),
                        None,
                    ))
                } else {
                    Err(TranslateError::unsupported(
                        format!("{}_pred_body", method),
                        "block body without a trailing return",
                    ))
                }
            }
        }
    })();
    ctx.in_predicate.set(saved);
    result
}

/// Translate an arrow predicate body to a Rust expression, allowing
/// MULTI-STATEMENT blocks (`phone => { if (phone == null) { return false }
/// return phone.length !== 11 }`). The result is required to be a `bool`.
///
/// The caller must have already pushed a scope frame and declared the
/// predicate parameter with the element `VarKind` before calling.
pub(super) fn translate_predicate_body(
    arrow: &ArrowFunctionExpression<'_>,
    method: &str,
    ctx: &RouteCtx,
    pred_scope: &mut Scope,
) -> Result<JsValue, TranslateError> {
    let (v, _) = translate_arrow_block(arrow, method, ctx, pred_scope)?;
    let code = pred_bool(&v, method, ctx, arrow.span)?;
    Ok(JsValue::new(code, JsType::Bool))
}

/// JS coerces a callback's RESULT with ToBoolean, so a predicate need not be
/// boolean — `filter(item => item?.attr_list?.[0]?.crm_req_code)` returns a
/// string and is perfectly valid JS. Demanding `bool` rejected those
/// predicates (`*_pred_type`) even though the semantics are unambiguous:
/// take the value's truthiness instead.
///
/// `Unit` / `Struct` have no JS truthiness to speak of here, so they stay
/// rejected.
pub(super) fn pred_bool(
    pred: &JsValue,
    method: &str,
    ctx: &RouteCtx,
    span: oxc::span::Span,
) -> Result<String, TranslateError> {
    pred_bool_inner(pred, method, ctx, span, false)
}

/// Same coercion, but the caller hosts the predicate in a LOOP (a block
/// expression), where `.await` is legal — see `json_filter_await_fallback`.
pub(super) fn pred_bool_allow_await(
    pred: &JsValue,
    method: &str,
    ctx: &RouteCtx,
    span: oxc::span::Span,
) -> Result<String, TranslateError> {
    pred_bool_inner(pred, method, ctx, span, true)
}

pub(super) fn pred_bool_inner(
    pred: &JsValue,
    method: &str,
    ctx: &RouteCtx,
    span: oxc::span::Span,
    allow_await: bool,
) -> Result<String, TranslateError> {
    let code = match pred.ty {
        JsType::Bool => {
            // clippy unused_parens: the predicate sits in a CLOSURE-BODY
            // slot — a self-parenthesized sub-expression (strict_eq /
            // binary / fold output) passes BARE.
            crate::rust_translator::expr::unwrap_outer_parens(&pred.code).to_string()
        }
        JsType::Unit | JsType::Struct => {
            return Err(TranslateError::unsupported(
                format!("{}_pred_type", method),
                format!(
                    "predicate returned {} at L{}",
                    pred.ty.name(),
                    line_of(ctx.source, span.start)
                ),
            ));
        }
        _ => crate::rust_translator::expr::unwrap_outer_parens(&pred.truthy()).to_string(),
    };
    // Every predicate lands inside a SYNC closure — `iter().filter(|x| ..)`,
    // `.any(..)`, `.position(..)`. A predicate body that calls an async
    // helper gets `.await` injected by the call translator, which the closure
    // cannot host (E0728: `await` in non-async fn). This check belongs here
    // and NOT in `translate_arrow_block`: that function also serves map /
    // sort-comparator / `if_dyn` (`async { }`) callbacks where awaiting is
    // legal, and rejecting there silently demoted whole files.
    if code.contains(".await") && !allow_await {
        return Err(TranslateError::unsupported(
            format!("{}_pred_await", method),
            format!(
                "predicate body awaits an async helper at L{} (predicates are sync closures)",
                line_of(ctx.source, span.start)
            ),
        ));
    }
    Ok(code)
}
