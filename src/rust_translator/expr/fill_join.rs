//! JSON-receiver method adapters: in-place `jsonPath` chain push, the fill/join
//! array builder and the JSON receiver coercion. Pure move from expr.rs;
//! called from the call dispatcher and the method-call dispatcher.
use super::*;

/// `jsonPath.push(x)` — append to a nested JSON array *in place*.
///
/// Every other `push` receiver in the corpus is a Rust value (`Vec<String>`,
/// `Vec<Value>`); here the receiver is an lvalue path into a
/// `serde_json::Value` local (`allRoute[scene][route.nextStatus]`), so the
/// append has to go through `get_mut` → `as_array_mut`. JS would throw when an
/// intermediate is missing; every corpus site guards the slot with
/// `if (!x) x = []`, so an absent path or a non-array slot is a silent no-op
/// here (the same closed-world assumption the `delete` lowering makes).
///
/// Returns `Ok(None)` when the receiver is not such a path, leaving the
/// ordinary method dispatch (and its existing errors) untouched.
pub(super) fn translate_json_chain_push(
    object: &Expression<'_>,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<JsValue>, TranslateError> {
    if call.arguments.is_empty()
        || call
            .arguments
            .iter()
            .any(|a| matches!(a, oxc::ast::ast::Argument::SpreadElement(_)))
    {
        // No arguments, or a spread element (a spread needs the plain
        // JsonVec extend path) — fall through.
        return Ok(None);
    }
    let Some((root, links)) = member_chain_root_links_dyn(object, ctx, scope) else {
        return Ok(None);
    };
    if links.is_empty()
        || !matches!(
            scope.lookup(&root),
            Some(VarKind::JsonValue) | Some(VarKind::Extra)
        )
    {
        return Ok(None);
    }
    // N22e: multi-argument push (`params.willOrderAttrList.push(a, b, c)` —
    // create_intenorder) — each argument becomes one array element.
    let mut values: Vec<String> = Vec::new();
    for a in &call.arguments {
        let Some(arg) = a.as_expression() else {
            return Ok(None);
        };
        let value = translate_expr(arg, ctx, scope)?;
        // `to_value` deep-copies any shape (a `&Value` loop binding, a `json!`
        // literal, a scalar) into the `Value` the array element needs.
        // value_arg: temps pass BARE (the old `&{..}` was
        // needless_borrows_for_generic_args); owned idents keep the borrow.
        values.push(format!(
            "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
            value.value_arg()
        ));
    }
    let path = build_json_value_chain_mut(&root, &links);
    let pushes: String = values
        .iter()
        .map(|v| format!(" __arr.push({v});"))
        .collect();
    Ok(Some(JsValue::new(
        format!(
            "{{ if let Some(__arr) = {}.and_then(|v| v.as_array_mut()) {{ {} }} }}",
            path, pushes
        ),
        JsType::Unit,
    )))
}

/// R1: narrow a JSON-typed receiver for the methods whose JS semantics are
/// unambiguous.
///
/// The receiver is a `serde_json::Value` because nothing pinned it narrower
/// — a JSON leaf (`res.rule_name`), a host-call answer, an untyped param. JS
/// happily calls `.trim()` / `.repeat(2)` on such a value because it IS a
/// string at runtime. Two method families are safe to narrow on sight:
/// string methods that can only mean "string" (`trim`, `charAt`, …) and
/// `toFixed` (number only).
///
/// Deliberately EXCLUDED: `includes` / `indexOf` / `split` / `replace` /
/// `slice` — on a `Value` those are just as likely to be ARRAY methods
/// (`config["order_source"].includes(x)` — ai.js), so narrowing them to a
/// string here would silently change semantics rather than fix a type.
pub(super) fn json_receiver_coercion(recv: &JsValue, method: &str) -> Option<JsValue> {
    if !matches!(recv.ty, JsType::Json | JsType::Any) {
        return None;
    }
    const STRING_ONLY: &[&str] = &[
        "trim",
        "trimStart",
        "trimEnd",
        "repeat",
        "charAt",
        "charCodeAt",
        "toLowerCase",
        "toUpperCase",
        "padStart",
        "padEnd",
        "substring",
        "substr",
    ];
    if STRING_ONLY.contains(&method) {
        return Some(JsValue::new(
            format!("{}.as_str().unwrap_or(\"\").to_string()", recv.code),
            JsType::Str,
        ));
    }
    if method == "toFixed" {
        return Some(JsValue::new(
            format!("{}.as_f64().unwrap_or(0.0)", recv.code),
            JsType::Float,
        ));
    }
    None
}

/// N21: `new Array(n).fill(ch).join("")` — the JS idiom for `ch` repeated
/// `n` times (routes/182 name masking). The holey array has no Rust
/// spelling, but the join result is exactly `ch.repeat(n)`. Returns `None`
/// when the receiver is not exactly this shape (the caller falls through to
/// ordinary method dispatch and reports the real gap).
pub(super) fn translate_array_fill_join(
    recv_expr: &Expression<'_>,
    join_call: &oxc::ast::ast::CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<JsValue>, TranslateError> {
    use oxc::ast::ast::Expression as E;
    // Join separator must be the empty string literal (`join("")`).
    match join_call.arguments.first().and_then(|a| a.as_expression()) {
        Some(E::StringLiteral(s)) if s.value.is_empty() => {}
        _ => return Ok(None),
    }
    // Receiver: `new Array(n).fill(ch)` (outer parens tolerated).
    let mut cur = recv_expr;
    while let E::ParenthesizedExpression(p) = cur {
        cur = &p.expression;
    }
    let E::CallExpression(fill_call) = cur else {
        return Ok(None);
    };
    let E::StaticMemberExpression(fm) = &fill_call.callee else {
        return Ok(None);
    };
    if fm.property.name.as_str() != "fill" {
        return Ok(None);
    }
    let Some(fill_arg) = fill_call.arguments.first().and_then(|a| a.as_expression()) else {
        return Ok(None);
    };
    let lit = translate_expr(fill_arg, ctx, scope)?;
    if lit.ty != JsType::Str {
        return Ok(None);
    }
    let E::NewExpression(ne) = &fm.object else {
        return Ok(None);
    };
    let Expression::Identifier(id) = &ne.callee else {
        return Ok(None);
    };
    if id.name.as_str() != "Array" {
        return Ok(None);
    }
    let Some(n_arg) = ne.arguments.first().and_then(|a| a.as_expression()) else {
        return Ok(None);
    };
    if ne.arguments.len() != 1 {
        return Ok(None);
    }
    let n = translate_expr(n_arg, ctx, scope)?;
    if n.ty != JsType::Num {
        return Ok(None);
    }
    // B5d pass 3: a non-negative literal length needs no `max(0)`
    // clamp (`Array(n).fill(s).repeat(...)` with n >= 0) — the typed
    // `{n}_usize` form also avoids the unnecessary `as usize` cast;
    // keep the clamp+cast only for other bounds to preserve the JS
    // `new Array(n)` length coercion.
    let repeat_len = if is_nonneg_literal(&n.code) {
        format!("{}_usize", n.code)
    } else {
        format!("(({}).max(0)) as usize", n.code)
    };
    Ok(Some(JsValue::new(
        format!("{}.repeat({repeat_len})", lit.code),
        JsType::Str,
    )))
}
