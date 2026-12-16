//! Future-machine tail: future_map declarations, the borrow-shadow and
//! scope-ident analyses, future_list_push / promise_all bridging and the
//! async IIFE decl. Pure move from stmt.rs; future_list_push and
//! promise_all are pub(crate) (the expr call family uses them via the
//! `crate::rust_translator::stmt::` path).
use super::*;

// ============================================================================
// Async IIFE arrow function declarations
// ============================================================================

/// `const name = async () => await <expr>` — inline the arrow body.
///
/// The arrow has no parameters and an async body. Two body shapes:
/// - Expression body: `async () => await save(code, ...)` — translate the
///   expression directly and bind the result.
/// - Block body: `async () => { return await save(code, ...) }` — extract
///   the return expression (only single-return blocks supported).
///
/// The variable is typed per the inlined expression's JsType so later
/// `await name()` calls resolve to the variable value (translate_await_expr
/// detects calls to known locals and returns the variable directly).
/// N12: `const X = <recv>.map(cb)` feeding `await Promise.all(X)` — the
/// callback body must be a single call to an async helper; the map collects
/// BOXED FUTURES (error surfaces at the join_all collection, JS-identical).
pub(super) fn translate_future_map_decl(
    name: &str,
    mc: &oxc::ast::ast::CallExpression<'_>,
    mm: &oxc::ast::ast::StaticMemberExpression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    decl_start: u32,
) -> Result<String, TranslateError> {
    // `map(cb)` — the callback is the FIRST argument (map takes no
    // thisArg in the corpus).
    let Some(arrow) = mc.arguments.first().and_then(|a| a.as_expression()) else {
        return Err(TranslateError::unsupported(
            "future_map_form",
            "map callback missing",
        ));
    };
    let Expression::ArrowFunctionExpression(af) = arrow else {
        return Err(TranslateError::unsupported(
            "future_map_form",
            "map callback is not an arrow",
        ));
    };
    // Single-call body: expression form, or a block whose LAST statement is
    // `return <call>;` (control_repeat_order_2: `key => { const redisKey =
    // `..${key}..`; return redisSet(redisKey, code, 600); }`). Any leading
    // statements translate inside the closure before the boxed call.
    let (body_stmts, call_expr): (Vec<&Statement<'_>>, &Expression<'_>) =
        if let Some(e) = af.get_expression() {
            (Vec::new(), e)
        } else {
            let body = af.get_function_body().ok_or_else(|| {
                TranslateError::unsupported("future_map_form", "callback without body")
            })?;
            match body.statements.last() {
                Some(Statement::ReturnStatement(r)) => {
                    let arg = r.argument.as_ref().ok_or_else(|| {
                        TranslateError::unsupported("future_map_body", "bare return")
                    })?;
                    (
                        body.statements[..body.statements.len() - 1]
                            .iter()
                            .collect(),
                        arg,
                    )
                }
                _ => {
                    return Err(TranslateError::unsupported(
                        "future_map_body",
                        "non-return callback body",
                    ));
                }
            }
        };
    if !matches!(call_expr, Expression::CallExpression(_)) {
        return Err(TranslateError::unsupported(
            "future_map_body",
            "callback body is not a call",
        ));
    }
    let Some(param) = af
        .params
        .items
        .first()
        .and_then(|p| p.pattern.get_identifier_name())
    else {
        return Err(TranslateError::unsupported(
            "future_map_params",
            "callback param must be an identifier",
        ));
    };
    let param = param.to_string();

    let recv = translate_expr(&mm.object, ctx, scope)?;
    let mut s = scope.clone();
    s.push();
    let iter = match recv.ty {
        JsType::Json => {
            s.declare(&param, VarKind::CardJson);
            format!(
                "({}).as_array().cloned().unwrap_or_default().iter()",
                recv.code
            )
        }
        JsType::JsonVec => {
            s.declare(&param, VarKind::CardJson);
            format!("({}).iter()", recv.code)
        }
        JsType::VecStr => {
            s.declare(&param, VarKind::ClosureStrElem);
            format!("({}).iter()", recv.code)
        }
        other => {
            return Err(TranslateError::unsupported(
                "future_map_recv",
                format!("receiver: {}", other.name()),
            ));
        }
    };
    let saved = ctx.future_position.replace(true);
    // Leading statements translate inside the closure scope first (the call
    // may reference their locals).
    let mut prelude = String::new();
    let mut prelude_names: Vec<String> = Vec::new();
    let mut prelude_res = Ok(());
    for st in &body_stmts {
        if let Statement::VariableDeclaration(vd) = st {
            for d in &vd.declarations {
                if let Some(n) = d.id.get_identifier_name() {
                    prelude_names.push(ctx.rust_name(&n));
                }
            }
        }
        match translate_stmt(st, ctx, &mut s, &None::<String>) {
            Ok(code) => prelude.push_str(&code),
            Err(e) => {
                prelude_res = Err(e);
                break;
            }
        }
    }
    let call_v = prelude_res.and_then(|()| translate_expr(call_expr, ctx, &s));
    ctx.future_position.set(saved);
    let call_v = call_v?;
    if call_v.code.contains(".await") {
        return Err(TranslateError::unsupported(
            "future_map_call",
            "callback call awaited in future position",
        ));
    }
    // A boxed future may not borrow a PER-ITERATION local —
    // `Box::pin(redis_set(host, &(redisKey), ..))` keeps the borrow alive
    // after the closure body returns (E0515). Borrows of enclosing locals
    // (`&(code)` on a fn param) are fine and stay supported. When the call
    // DOES borrow a prelude local, the whole body moves into an
    // `async move` block so the local is OWNED by the future (N15: this is
    // the hoisting fix §9.4.1 documents for control_repeat_order_2
    // setCache/getCache — the per-iteration prelude (`const redisKey =
    // ..`) moves in with the call). The call is bare (future_position
    // suppressed `.await?`); the `.await` belongs INSIDE the block — the
    // block's output is the awaited Result, exactly the future output
    // `join_all` collects.
    let borrows_prelude = prelude_names.iter().any(|n| {
        call_v.code.contains(&format!("&({n})")) || call_v.code.contains(&format!("&{n}"))
    });
    if borrows_prelude && body_stmts.is_empty() {
        // A bare-expression callback has nowhere to hoist the local into —
        // still fail-closed.
        return Err(TranslateError::unsupported(
            "future_map_borrow",
            "boxed future borrows a per-iteration prelude local (needs hoisting)",
        ));
    }
    // Unused-mut kill: the future list is only read back by `Promise.all` —
    // `mut` only when the body actually assigns it after this decl.
    let mut_kw = if ctx.js_mut_needed_at(name, decl_start) {
        "let mut"
    } else {
        "let"
    };
    scope.declare(name, VarKind::JsonVec);
    let closure_body = if prelude.is_empty() {
        format!("Box::pin({})", call_v.code)
    } else if borrows_prelude {
        // The per-iteration prelude locals must be OWNED by the future (a
        // boxed future may not borrow them — E0515), so the whole body
        // moves into an `async move` block. The iterator element is cloned
        // up front so the future owns it too (the `.iter()` source is a
        // temporary — a borrowed `key` inside the future is E0716). Outer
        // NON-Copy locals the call borrows (`&(code)`) are re-shadowed as
        // REFERENCES inside the block: the reference itself is Copy, so
        // `async move` copies it instead of moving the String out of the
        // FnMut closure (E0507, control_repeat_order_2 setCache).
        let mut exclude: Vec<&str> = prelude_names.iter().map(|s| s.as_str()).collect();
        // The scanner matches identifiers in the emitted TEXT (rust
        // spellings), so the JS param name must be converted the same way.
        let param_rust = ctx.rust_name(&param);
        exclude.push(param_rust.as_str());
        exclude.push("host");
        let shadows = outer_borrow_shadows(&prelude, &call_v.code, &exclude);
        let shadow_code = shadows
            .iter()
            .map(|n| format!("    let {n} = &{n};\n"))
            .collect::<String>();
        // The shadows make each captured name a REFERENCE inside the block,
        // so the call text's own `&(name)` / `&name` borrows of them become
        // re-borrows of a reference (clippy needless_borrow on the generated
        // output — control_repeat_order_2 `redis_set(host, .., &code, ..)`).
        // Strip them symmetrically with the shadow scan: the rewritten name
        // auto-derefs at the same slots the `&(name)` form did.
        let prelude = strip_shadowed_borrows(&prelude, &shadows);
        let call = strip_shadowed_borrows(&call_v.code, &shadows);
        let (elem_owned,) = match recv.ty {
            JsType::VecStr => ("String",),
            _ => ("serde_json::Value",),
        };
        // NOTE: this is the closure BODY — the caller wraps it in
        // `.map(|param| <body>)`. The clone is annotated: `key.clone()` on a
        // `&Value` is ambiguous (Clone for both Value and &Value) — E0282.
        // The outer-borrow shadows live in the closure body, BEFORE the
        // `async move` block: `async move` then captures the SHADOW (a
        // `&String`, Copy) instead of moving the String itself — E0507.
        // Inside the block the shadowed name is a `&..` whose auto-deref
        // keeps the emitted `&(code)`-shaped borrows compiling.
        format!(
            "{{\n    let {p}: {elem} = {p}.clone();\n{shadows}    Box::pin(async move {{\n{prelude}    {call}.await\n    }})\n}}",
            p = ctx.rust_name(&param),
            elem = elem_owned,
            shadows = shadow_code,
            prelude = prelude,
            call = call,
        )
    } else {
        format!("{{\n{prelude}    Box::pin({})\n    }}", call_v.code)
    };
    Ok(format!(
        "    {mut_kw} {} = {iter}.map(|{}| {closure_body}).collect::<Vec<_>>();\n",
        ctx.rust_name(name),
        ctx.rust_name(&param),
    ))
}

/// Identifiers appearing in BORROW position (`&(name)` / `&name`) within
/// generated Rust code, excluding `exclude` (prelude locals, the iterator
/// param, `host`). Used by `translate_future_map_decl` to re-shadow outer
/// non-Copy captures as references inside an `async move` block.
pub(super) fn outer_borrow_shadows(text: &str, more: &str, exclude: &[&str]) -> Vec<String> {
    let full = format!("{text}{more}");
    let b = full.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'&' {
            let mut j = i + 1;
            let paren = j < b.len() && b[j] == b'(';
            if paren {
                j += 1;
            }
            let s = j;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                j += 1;
            }
            let ident_ended = j >= b.len() || !(b[j].is_ascii_alphanumeric() || b[j] == b'_');
            let paren_closed = !paren || (j < b.len() && b[j] == b')');
            if ident_ended && paren_closed && j > s {
                let name = &full[s..j];
                let excluded = name == "host" || exclude.contains(&name);
                if !excluded && !out.iter().any(|o| o == name) {
                    out.push(name.to_string());
                }
            }
        }
        i += 1;
    }
    out
}

/// Symmetric counterpart of [`outer_borrow_shadows`]: strip the
/// `&(name)` / `&name` borrows of the SHADOWED outer locals from generated
/// call/prelude text. Inside the `async move` block the shadow
/// (`let name = &name;`) already makes `name` a reference, so the extra
/// borrow is clippy `needless_borrow` on the generated output. The scan
/// mirrors [`outer_borrow_shadows`]'s recognizer exactly (so every shadowed
/// name is rewritten and nothing else is), skips string literals, and works
/// on bytes so non-ASCII text passes through untouched.
fn strip_shadowed_borrows(text: &str, shadows: &[String]) -> String {
    if shadows.is_empty() {
        return text.to_string();
    }
    let b = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    let mut in_string = false;
    while i < b.len() {
        if in_string {
            match b[i] {
                b'\\' => {
                    out.push(b'\\');
                    if i + 1 < b.len() {
                        out.push(b[i + 1]);
                    }
                    i += 2;
                    continue;
                }
                b'"' => in_string = false,
                _ => {}
            }
            out.push(b[i]);
            i += 1;
            continue;
        }
        match b[i] {
            b'"' => {
                in_string = true;
                out.push(b'"');
                i += 1;
            }
            b'&' => {
                let mut j = i + 1;
                let paren = j < b.len() && b[j] == b'(';
                if paren {
                    j += 1;
                }
                let s = j;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                let name = &text[s..j];
                let ident_ended = j >= b.len() || !(b[j].is_ascii_alphanumeric() || b[j] == b'_');
                let paren_closed = !paren || (j < b.len() && b[j] == b')');
                if !name.is_empty()
                    && ident_ended
                    && paren_closed
                    && shadows.iter().any(|n| n == name)
                {
                    out.extend_from_slice(name.as_bytes());
                    if paren {
                        out.push(b')');
                    }
                    i = if paren { j + 1 } else { j };
                } else {
                    out.push(b'&');
                    i += 1;
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// Identifier tokens in generated code that resolve in the current scope
/// (string literals are skipped; the scan tracks `"` with `\` escapes).
/// Used by `translate_future_list_push` to snapshot every referenced local
/// before moving the call into an `async move` block.
///
/// Scope keys are JS names while the TEXT carries the rust spellings
/// (`rust_ident` normalizes camelCase to snake_case), so the membership
/// test goes through [`Scope::rust_names`]. The returned names are already
/// rust spellings; `rust_ident` is idempotent so re-spelling them at the
/// emission sites is safe.
pub(super) fn referenced_scope_idents(text: &str, scope: &Scope, exclude: &[&str]) -> Vec<String> {
    let rust_names = scope.rust_names();
    let b = text.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    let mut in_string = false;
    while i < b.len() {
        if in_string {
            match b[i] {
                b'\\' => i += 2,
                b'"' => in_string = false,
                _ => {}
            }
            i += 1;
            continue;
        }
        match b[i] {
            b'"' => {
                in_string = true;
                i += 1;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let name = &text[start..i];
                if !exclude.contains(&name)
                    && rust_names.contains(name)
                    && !out.iter().any(|o| o == name)
                {
                    out.push(name.to_string());
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// N12: `X.push(<async fn call>)` where X feeds `Promise.all` — the call
/// emits the bare FUTURE (no `.await?`), boxed so heterogeneous pushes unify.
pub(crate) fn translate_future_list_push(
    root: &str,
    call: &oxc::ast::ast::CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let mut out = String::new();
    for a in call.arguments.iter() {
        let Some(arg_expr) = a.as_expression() else {
            return Err(TranslateError::unsupported(
                "future_push_form",
                "spread push into a future list",
            ));
        };
        let saved = ctx.future_position.replace(true);
        let v = translate_expr(arg_expr, ctx, scope);
        ctx.future_position.set(saved);
        let v = v?;
        if v.code.contains(".await") {
            return Err(TranslateError::unsupported(
                "future_push_awaited",
                "pushed call awaited in future position",
            ));
        }
        // N20 机制 A: a boxed future may not reference a PER-ITERATION
        // local — `push(Box::pin(lib_call(host, &(businessType), ..)))`
        // keeps the reference alive after the loop iteration ends (E0597,
        // routes/175). Method-chain reads (`token.as_deref()`) put the
        // ident OUTSIDE borrow position, so borrow-position rewrites miss
        // them and `async move` captures the local by move (E0382).
        // Robust fix: snapshot EVERY scope-resolved ident the call text
        // references (string literals skipped) as an owned clone at push
        // time, then re-bind the SAME NAME inside the `async move` block —
        // the future owns its inputs, the outer locals stay untouched, and
        // the call text compiles verbatim (JS semantics already snapshot
        // immutable args at call time).
        let referenced = referenced_scope_idents(&v.code, scope, &["host"]);
        let push_code = if referenced.is_empty() {
            format!("    {}.push(Box::pin({}));\n", ctx.rust_name(root), v.code)
        } else {
            let mut snaps = String::new();
            let mut shadows = String::new();
            for n in &referenced {
                let rn = ctx.rust_name(n);
                // Copy-like bindings snapshot by plain move: a `bool` is
                // Copy (clone_on_copy, routes/175's save_pic) and a
                // REF-bound `&str`/`&String` clones as a no-op reference
                // copy (noop_method_call, routes/175's `code` — the route
                // entry param is a `declare_ref` &str). Owned locals keep
                // `.clone()` — their clone is a real deep copy that later
                // reads depend on. `n` is a rust spelling: look the scope
                // key up through the reverse map (js_name_of_rust) before
                // the kind check.
                let js_key = scope.js_name_of_rust(n).unwrap_or_else(|| n.clone());
                let is_copy_like = match scope.lookup(&js_key) {
                    Some(VarKind::Bool) => true,
                    Some(VarKind::Str) => scope.is_ref(&js_key),
                    _ => false,
                };
                if is_copy_like {
                    snaps.push_str(&format!("        let __snap_{rn} = {rn};\n"));
                } else {
                    snaps.push_str(&format!("        let __snap_{rn} = ({rn}).clone();\n"));
                }
                shadows.push_str(&format!("            let {rn} = __snap_{rn};\n"));
            }
            format!(
                "    {root}.push(Box::pin({{\n{snaps}        async move {{\n{shadows}            {call}.await\n        }}\n    }}));\n",
                root = ctx.rust_name(root),
                snaps = snaps,
                shadows = shadows,
                call = v.code,
            )
        };
        out.push_str(&push_code);
    }
    Ok(JsValue::new(out, JsType::Unit))
}

/// N12: `await Promise.all(<future list>)` — run every future to completion,
/// first error wins (JS Promise.all rejection). Inside a try the error breaks
/// to the try label (the catch sees it); otherwise `?` returns it.
pub(crate) fn translate_promise_all(
    call: &oxc::ast::ast::CallExpression<'_>,
    ctx: &RouteCtx,
    _scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) else {
        return Err(TranslateError::unsupported(
            "promise_all_form",
            "Promise.all needs one argument",
        ));
    };
    let Expression::Identifier(id) = arg else {
        return Err(TranslateError::unsupported(
            "promise_all_form",
            "argument must be a future-list local",
        ));
    };
    if !ctx.future_list_hints.borrow().contains(id.name.as_str()) {
        return Err(TranslateError::unsupported(
            "promise_all_type",
            format!(
                "`{}` is not a future list at L{}",
                id.name,
                line_of(ctx.source, call.span.start)
            ),
        ));
    }
    // Each future resolves to `Result<T, E>` where T is the callee's own
    // return type (Value for a helper, bool for redisSet, Option<String>
    // for a getter) — normalize every element to `serde_json::Value` so
    // the JS array semantics hold downstream (`.every(r => r.success)`).
    // M3: E is converted per element with an EXPLICIT channel converter —
    // the collect target below names the same channel, so a String-channel
    // host future and a JsError-channel helper future both land
    // (`From<T> for T` makes the already-on-channel case an identity).
    // (Elements of ONE list share an Output type at the push site, so a
    // list mixing a host and a helper future still fails there — that
    // shape does not occur in the corpus.) The legacy channel keeps the
    // old template byte-for-byte.
    let inner = if ctx.js_error_channel.get() {
        format!(
            "futures::future::join_all({}).await.into_iter().map(|__r| __r.map(|__v| serde_json::to_value(__v).unwrap_or(serde_json::Value::Null)).map_err(js2rust_bridge::JsError::from)).collect::<Result<Vec<serde_json::Value>, js2rust_bridge::JsError>>()",
            ctx.rust_name(&id.name)
        )
    } else {
        format!(
            "futures::future::join_all({}).await.into_iter().map(|__r| __r.map(|__v| serde_json::to_value(__v).unwrap_or(serde_json::Value::Null))).collect::<Result<Vec<serde_json::Value>, String>>()",
            ctx.rust_name(&id.name)
        )
    };
    let code = match ctx.try_labels.borrow().last().cloned() {
        None => format!("{inner}?"),
        Some(label) => {
            format!("match {inner} {{ Ok(__v) => __v, Err(__e) => break '{label} Err(__e) }}")
        }
    };
    Ok(JsValue::new(code, JsType::JsonVec))
}

pub(super) fn translate_async_iife_decl(
    name: &str,
    arrow: &ArrowFunctionExpression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    decl_start: u32,
) -> Result<String, TranslateError> {
    // Extract the body expression.
    // Two shapes: expression body (`async () => await save(...)`) or
    // block body (`async () => { return await save(...) }`).
    let body_expr = if let Some(body) = arrow.get_function_body() {
        // Single-return block: `async () => { return <expr> }`.
        if body.statements.len() != 1 {
            return Err(TranslateError::unsupported(
                "arrow_iife_body",
                "multi-statement arrow body",
            ));
        }
        match &body.statements[0] {
            Statement::ReturnStatement(ret) => ret.argument.as_ref().ok_or_else(|| {
                TranslateError::unsupported("arrow_iife_return", "bare return in arrow")
            })?,
            _ => {
                return Err(TranslateError::unsupported(
                    "arrow_iife_body",
                    "non-return statement in arrow body",
                ));
            }
        }
    } else {
        // Expression body: `async () => <expr>`.
        arrow.get_expression().ok_or_else(|| {
            TranslateError::unsupported("arrow_iife_body", "neither expression nor block body")
        })?
    };

    let v = translate_expr(body_expr, ctx, scope)?;
    // Unused-mut kill: the IIFE value is only awaited — `mut` only when the
    // body reassigns the binding after this decl.
    let mut_kw = if ctx.js_mut_needed_at(name, decl_start) {
        "let mut"
    } else {
        "let"
    };

    let (rust_decl, var_kind) = match v.ty {
        JsType::Bool => (
            format!(
                "    {} {}: bool = {};\n",
                mut_kw,
                ctx.rust_name(name),
                v.code
            ),
            VarKind::Bool,
        ),
        JsType::Num => (
            format!(
                "    {} {}: i64 = {};\n",
                mut_kw,
                ctx.rust_name(name),
                v.code
            ),
            VarKind::Num,
        ),
        JsType::OptStr => (
            format!(
                "    {} {}: Option<String> = {};\n",
                mut_kw,
                ctx.rust_name(name),
                v.code
            ),
            VarKind::OptStr,
        ),
        JsType::Str => (
            format!(
                "    {} {}: String = {};\n",
                mut_kw,
                ctx.rust_name(name),
                v.code
            ),
            VarKind::Str,
        ),
        JsType::Json => (
            format!(
                "    {} {}: serde_json::Value = {};\n",
                mut_kw,
                ctx.rust_name(name),
                v.code
            ),
            VarKind::JsonValue,
        ),
        JsType::Struct => (
            format!("    {} {} = {};\n", mut_kw, ctx.rust_name(name), v.code),
            VarKind::Opaque,
        ),
        _ => {
            return Err(TranslateError::unsupported(
                "arrow_iife_type",
                format!("{}: {}", name, v.ty.name()),
            ));
        }
    };
    scope.declare(name, var_kind);
    Ok(rust_decl)
}
