// Array-reduce lowering (fold/fold_with/json/concat). Moved verbatim from array_ops.rs.
use super::super::*;

/// Shared reducer-argument extraction for the reduce family (numeric fold,
/// JSON fold, concat fold): the sync-arrow argument and its two identifier
/// params (acc, item). Unifies the former "expected a reducer" wording into
/// "expected a reducer function".
pub(in crate::rust_translator::expr) fn reduce_arg_pair<'a>(
    args: &'a [Argument<'_>],
) -> Result<(&'a ArrowFunctionExpression<'a>, String, String), TranslateError> {
    let red_arg = args
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported("reduce_arg_form", "expected a reducer function")
        })?;
    let arrow = match red_arg {
        Expression::ArrowFunctionExpression(arrow) if !arrow.r#async => arrow,
        _ => {
            return Err(TranslateError::unsupported(
                "reduce_arg_form",
                format!(
                    "reducer is not a sync arrow: {}",
                    expr_variant_name(red_arg)
                ),
            ));
        }
    };
    let names: Vec<String> = arrow
        .params
        .items
        .iter()
        .map(|it| {
            it.pattern
                .get_identifier_name()
                .map(|n| n.to_string())
                .ok_or_else(|| {
                    TranslateError::unsupported(
                        "reduce_param_form",
                        "non-identifier reducer parameter",
                    )
                })
        })
        .collect::<Result<_, _>>()?;
    if names.len() != 2 {
        return Err(TranslateError::unsupported(
            "reduce_params",
            format!("{} params", names.len()),
        ));
    }
    Ok((arrow, names[0].clone(), names[1].clone()))
}

/// `xs.reduce((acc, item) => <block|expr>, init)` — the NUMERIC fold
/// (logistics_reserve `product.reduce((a, b) => { ...; return i + j }, 0)`).
///
/// The accumulator is a JS number, so it lowers to an `i64` fold-closure
/// parameter; the element binds like a `map` closure parameter. Property
/// reads on the numeric acc (`a?.number`) are JS `undefined` — the
/// primitive-member arm in `finish_chain` answers them.
pub(in crate::rust_translator::expr) fn translate_array_reduce_fold(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 23.1.3.24 reduce — two-arrow-param fold.
    // Registered: an init argument is REQUIRED (a no-init reduce — JS uses
    // the first element as the seed — is rejected, corpus always passes a
    // seed); the callback's index/array tail params are not bound.
    translate_array_reduce_fold_with(recv, args, ctx, scope, None)
}

pub(in crate::rust_translator::expr) fn translate_array_reduce_fold_with(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
    pre_init: Option<JsValue>,
) -> Result<JsValue, TranslateError> {
    let (arrow, acc, item) = reduce_arg_pair(args)?;
    if args.len() < 2 {
        return Err(TranslateError::unsupported(
            "reduce_init",
            "numeric fold needs an init argument",
        ));
    }
    let init_v = match pre_init {
        Some(v) => v,
        None => translate_expr(
            args[1].as_expression().ok_or_else(|| {
                TranslateError::unsupported("reduce_init", "spread init argument")
            })?,
            ctx,
            scope,
        )?,
    };
    let init_code = match init_v.ty {
        JsType::Num => init_v.code.clone(),
        other => {
            return Err(TranslateError::unsupported(
                "reduce_init_type",
                format!("init: {}", other.name()),
            ));
        }
    };

    // Element binding mirrors the map branches; the acc is a plain number.
    // A Float element list (map(parseInt) output) taints the whole fold:
    // acc, items and result are f64 so a NaN survives the sum (JS semantics).
    let float_fold = matches!(recv.ty, JsType::FloatArr);
    let mut s = scope.clone();
    s.push();
    s.declare(
        &acc,
        if float_fold {
            VarKind::Float
        } else {
            VarKind::Num
        },
    );
    let iter_code: String = match &recv.ty {
        JsType::JsonVec => {
            s.declare(&item, VarKind::CardJson);
            format!("({}).iter()", recv.code)
        }
        JsType::Json | JsType::OptJson => {
            s.declare(&item, VarKind::CardJson);
            format!(
                "({}).as_array().cloned().unwrap_or_default().iter()",
                recv.code
            )
        }
        JsType::VecStr => {
            s.declare(&item, VarKind::ClosureStrElem);
            format!("({}).iter()", recv.code)
        }
        // N18b: a static NUMBER array receiver (`[1, 2, ..].reduce(..)` or a
        // `map(..)` chain that parsed into one) — create_order::sumAgentFee
        // folds `parseInt` results back into 0.
        JsType::NumArr => {
            s.declare(&item, VarKind::Num);
            format!("({}).iter()", recv.code)
        }
        // B1: `map(parseInt(..))` output Vec<f64> — items and the fold are
        // float (same call site, sumAgentFee).
        JsType::FloatArr => {
            s.declare(&item, VarKind::Float);
            format!("({}).iter()", recv.code)
        }
        other => {
            return Err(TranslateError::unsupported(
                "reduce_recv_type",
                format!("receiver: {}", other.name()),
            ));
        }
    };
    let (body, _) = translate_arrow_block(arrow, "reduce", ctx, &mut s)?;
    let body_code = match body.ty {
        // The fold closure body is a whole-expression slot — a
        // self-parenthesized binary (`(accumulator + currentValue)`)
        // drops its needless layer (clippy unused_parens).
        JsType::Num | JsType::Float => {
            crate::rust_translator::expr::unwrap_outer_parens(&body.code).to_string()
        }
        other => {
            return Err(TranslateError::unsupported(
                "reduce_body_type",
                format!("reducer result: {}", other.name()),
            ));
        }
    };
    let acc_p = ctx.rust_name(&acc);
    let item_p = ctx.rust_name(&item);
    // Float collection (map(parseInt)); OR a Float-typed reducer body over
    // any receiver (`product.reduce((a,b) => {i = a?.number ? parseInt(..) :
    // 0; j = ...; return i + j}, 0)` — logistics_reserve: property reads on
    // a NUMBER acc are JS undefined, so the arms fold to 0_f64 and the body
    // is f64). Either way the seed must be f64 too or the fold does not
    // type (0_i64 seed vs f64 closure result).
    if float_fold || matches!(body.ty, JsType::Float) {
        // Same sum-shortcut / fold shapes as the i64 path, on f64 so NaN
        // flows through untouched (parseInt("x") === NaN in JS).
        let init_f64 = if init_code == "0" {
            "0_f64".to_string()
        } else {
            format!("({init_code}) as f64")
        };
        if body_code == format!("{acc_p} + {item_p}") && init_f64 == "0_f64" {
            return Ok(JsValue::new(
                format!("{{ {iter_code}.sum::<f64>() }}"),
                JsType::Float,
            ));
        }
        let acc_bind = if crate::rust_translator::body_uses_word(&body_code, &acc_p) {
            acc_p.clone()
        } else {
            format!("_{acc_p}")
        };
        return Ok(JsValue::new(
            format!(
                "{{ {iter_code}.fold({init_f64}, |{acc_bind}, {item_p}| {body_code}) }}",
                acc_bind = acc_bind,
                item_p = item_p,
                body_code = body_code,
            ),
            JsType::Float,
        ));
    }
    let init_out = crate::rust_translator::expr::as_i64_wrapped(&init_code);
    // B5c: a plain `acc + item` body folding from an EXACT zero init is a
    // plain sum — clippy unnecessary_fold fires on the literal-init fold.
    // Any other init (a non-zero seed) or body shape keeps the fold: the
    // seed must not be dropped.
    if body_code == format!("{acc_p} + {item_p}") && (init_out == "0_i64" || init_out == "0") {
        return Ok(JsValue::new(
            format!("{{ {iter_code}.sum::<i64>() }}"),
            JsType::Num,
        ));
    }
    // N39: an accumulator folded away by the body (logistics_reserve
    // `a?.number` — a property read on a NUMBER is JS undefined, so the
    // emitted body never references the binding) draws unused_variables.
    // Underscore the binder when the emitted closure body no longer uses
    // the name; the fold's first parameter slot stays positional.
    let acc_bind = if crate::rust_translator::body_uses_word(&body_code, &acc_p) {
        acc_p.clone()
    } else {
        format!("_{acc_p}")
    };
    Ok(JsValue::new(
        format!(
            "{{ {iter_code}.fold({init_out}, |{acc_bind}, {item_p}| {body_code}) }}",
            acc_bind = acc_bind,
            item_p = item_p,
            body_code = body_code,
        ),
        JsType::Num,
    ))
}

/// `xs.reduce((acc, item) => { ..; return .. }, null)` over a dynamic-JSON
/// array — the "latest match" fold (routes/164 findLatestByKeyword): the
/// accumulator is a `serde_json::Value` seeded with JSON null, and the
/// reducer's early `return`s pick the running winner.
///
/// Lowered to an accumulator LOOP rather than `fold`: the reducer body may
/// call hoisted helpers (always `async fn`s — `toTime`), and a sync fold
/// closure cannot await. Every JS `return <x>` inside the body is captured
/// as `break '<label> <x>)` through the value-capture mechanism, and the
/// labeled block yields the new accumulator; the fall-through path is
/// `Value::Null` (JS `undefined`). A moved-out accumulator is immediately
/// reassigned, which Rust accepts (the binding is re-initialized on every
/// path).
pub(in crate::rust_translator::expr) fn translate_array_reduce_json_null(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let (arrow, acc, item) = reduce_arg_pair(args)?;
    let Some(body) = arrow.get_function_body() else {
        return Err(TranslateError::unsupported(
            "reduce_body",
            "null-init JSON reduce needs a block reducer body",
        ));
    };
    let iter_src = match &recv.ty {
        JsType::JsonVec => format!("({}).clone().into_iter()", recv.code),
        JsType::Json => format!(
            "({}).as_array().cloned().unwrap_or_default().into_iter()",
            recv.code
        ),
        JsType::OptJson => format!(
            "({}).and_then(|v| v.as_array().cloned()).unwrap_or_default().into_iter()",
            recv.code
        ),
        other => {
            return Err(TranslateError::unsupported(
                "reduce_recv_type",
                format!("receiver: {}", other.name()),
            ));
        }
    };
    let mut s = scope.clone();
    s.push();
    let acc_rs = ctx.rust_name(&acc);
    let item_rs = ctx.rust_name(&item);
    s.declare(&acc, VarKind::JsonValue);
    s.declare(&item, VarKind::CardJsonOwned);
    let n = ctx.try_counter.get();
    ctx.try_counter.set(n + 1);
    let label = format!("__reduceblk_{n}");
    let saved_cap = ctx
        .block_ret_capture
        .replace(Some(BlockRetCapture::Value(label.clone())));
    let saved_pred = ctx.in_predicate.replace(false);
    let mut parts: Vec<String> = Vec::new();
    let translated = (|| -> Result<(), TranslateError> {
        for stmt in &body.statements {
            let code = crate::rust_translator::stmt::translate_stmt(stmt, ctx, &mut s, &None)?;
            let code = code.trim();
            if !code.is_empty() {
                parts.push(code.to_string());
            }
        }
        Ok(())
    })();
    ctx.block_ret_capture.replace(saved_cap);
    ctx.in_predicate.set(saved_pred);
    translated?;
    // N48f: a trailing UNCONDITIONAL labeled break in the body (every
    // path exits through the body's own break — routes/164 pickLatest)
    // makes the catch-all fallback unreachable; emit it only when the
    // body may still fall through.
    let fallback = match parts.last() {
        Some(last) if last.trim().starts_with(&format!("break '{label}")) => String::new(),
        _ => format!("break '{label} serde_json::Value::Null;\n"),
    };
    Ok(JsValue::new(
        format!(
            "{{ let mut {acc_rs}: serde_json::Value = serde_json::Value::Null;\n\
             for {item_rs} in {iter} {{\n\
             let __yielded = '{label}: {{\n{body}\n{fallback}}};\n\
             {acc_rs} = __yielded;\n}}\n\
             {acc_rs} }}",
            acc_rs = acc_rs,
            item_rs = item_rs,
            iter = iter_src,
            label = label,
            body = parts.join("\n"),
            fallback = fallback,
        ),
        JsType::Json,
    ))
}

/// N22: `xs.reduce((acc, item) => <json member read>, <json init>)` — the
/// JSON fold (remind_task getNestedValue:
/// `path.split('.').reduce((o, k) => o?.[k] .., obj)`). The accumulator is
/// a dynamic `serde_json::Value`, the element a string key; lowered to
/// `Iterator::fold` with a `Value` accumulator — inner `return`s are the
/// closure's return, so block bodies with early returns work unchanged.
pub(in crate::rust_translator::expr) fn translate_array_reduce_json(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
    init_v: JsValue,
) -> Result<JsValue, TranslateError> {
    let (arrow, acc, item) = reduce_arg_pair(args)?;
    let init_code = match init_v.ty {
        JsType::Json => {
            // A bare local moves into the fold; a chain/call result is
            // consumed as-is.
            if crate::rust_translator::jsvalue::is_rust_identifier(&init_v.code) {
                format!("{}.clone()", init_v.code)
            } else {
                init_v.code.clone()
            }
        }
        JsType::OptJson => format!("{}.unwrap_or(serde_json::Value::Null)", init_v.code),
        other => {
            return Err(TranslateError::unsupported(
                "reduce_init_type",
                format!("init: {}", other.name()),
            ));
        }
    };
    let iter_code = match &recv.ty {
        JsType::VecStr => format!("({}).iter()", recv.code),
        other => {
            return Err(TranslateError::unsupported(
                "reduce_recv_type",
                format!("receiver: {}", other.name()),
            ));
        }
    };
    let mut s = scope.clone();
    s.push();
    s.declare(&acc, VarKind::JsonValue);
    s.declare(&item, VarKind::ClosureStrElem);
    let (body, _) = translate_arrow_block(arrow, "reduce", ctx, &mut s)?;
    match body.ty {
        JsType::Json | JsType::OptJson | JsType::Any => {}
        other => {
            return Err(TranslateError::unsupported(
                "reduce_body_type",
                format!("reducer result: {}", other.name()),
            ));
        }
    }
    let acc_bind = if crate::rust_translator::body_uses_word(&body.code, &rust_ident(&acc)) {
        rust_ident(&acc)
    } else {
        format!("_{}", rust_ident(&acc))
    };
    Ok(JsValue::new(
        format!(
            "{{ {iter_code}.fold({init_code}, |{acc_p}, {item_p}| {body_code}) }}",
            iter_code = iter_code,
            init_code = init_code,
            acc_p = acc_bind,
            item_p = rust_ident(&item),
            body_code = body.code
        ),
        JsType::Json,
    ))
}

/// `xs.reduce((acc, item) => acc.concat(<list>), [])` — the JS idiom for
/// flattening a list of lists, lowered to `flatMap`.
///
/// The ONLY reducer shape accepted is `acc.concat(expr)`: the accumulator is
/// used exclusively as the `concat` receiver and is never read otherwise, so
/// the fold is observationally identical to one `flat_map`. Anything else
/// (arithmetic, object merge, a body that touches `acc` twice) is rejected
/// rather than guessed at.
///
/// `routes/81.js`:
/// `order.accept_complete_values?.filter(item => item.operate_type ===
/// "任务受理成功")?.reduce((acc, item) => acc.concat(item.attr_list || []), [])`
pub(in crate::rust_translator::expr) fn translate_array_reduce_concat(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let (arrow, acc, item) = reduce_arg_pair(args)?;
    let body = arrow
        .get_expression()
        .ok_or_else(|| TranslateError::unsupported("reduce_body", "block reducer body"))?;

    // Body must be exactly `<acc>.concat(arg)`.
    let Expression::CallExpression(call) = body else {
        return Err(TranslateError::unsupported(
            "reduce_body",
            format!("reducer body: {}", expr_variant_name(body)),
        ));
    };
    let Expression::StaticMemberExpression(m) = &call.callee else {
        return Err(TranslateError::unsupported(
            "reduce_body",
            "reducer is not a method call",
        ));
    };
    if m.property.name.as_str() != "concat"
        || !matches!(&m.object, Expression::Identifier(id) if id.name.as_str() == acc)
    {
        return Err(TranslateError::unsupported(
            "reduce_concat_shape",
            format!("reducer is not `{acc}.concat(...)`"),
        ));
    }
    let inner = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported("reduce_concat_arg", "concat with no argument")
        })?;

    // The item parameter binds exactly like a `map` closure parameter; the
    // flattened argument then translates as a normal expression of the same
    // element kind, and the receiver's `flatMap` arm assembles the output.
    match recv.ty {
        JsType::OptList if recv.elem_chain.is_some() => {
            let (src_root, path) = recv.elem_chain.clone().expect("checked above");
            let mut s = scope.clone();
            s.push();
            s.declare(
                &item,
                VarKind::ClosureElemRef {
                    root: src_root,
                    path,
                },
            );
            let list = translate_expr(inner, ctx, &s)?;
            if list.ty != JsType::OptList || list.elem_chain.is_none() {
                return Err(TranslateError::unsupported(
                    "reduce_concat_elem",
                    format!("concatenated value is {}", list.ty.name()),
                ));
            }
            // `Option<Vec<T>>` iterates as `&T`; a bare `Vec<T>` is owned.
            // The inner list must be consumed (`into_iter`), not borrowed —
            // a `&Vec` would outlive the temporary the clone produced.
            let iter = if recv.non_null_list {
                format!("{}.iter().cloned()", recv.code)
            } else {
                format!("{}.as_deref().unwrap_or(&[]).iter().cloned()", recv.code)
            };
            let inner_iter = if list.non_null_list {
                format!("{}.into_iter()", list.code)
            } else {
                format!("{}.unwrap_or_default().into_iter()", list.code)
            };
            let out_code = format!("{iter}.flat_map(|{item}| {inner_iter}).collect::<Vec<_>>()");
            let (out_root, out_path) = list.elem_chain.clone().expect("checked above");
            Ok(JsValue::new(out_code, JsType::OptList)
                .with_elem_chain(out_root, out_path)
                .with_non_null_list())
        }
        _ => Err(TranslateError::unsupported(
            "reduce_recv_type",
            format!("receiver: {}", recv.ty.name()),
        )),
    }
}
