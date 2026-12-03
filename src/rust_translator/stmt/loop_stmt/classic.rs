// Classic loop lowering: exec-while probe, while / do-while / for / update statements and their string-literal helper. Moved verbatim from loop_stmt.rs.
use super::super::*;

/// L4: `while (cond) { ... }` — JS truthiness re-evaluated each iteration
/// (the emitted Rust condition reads the loop-mutated locals directly);
/// body translated in a nested scope, re-indented one level.
/// N24 — the regex exec state machine loop (routes/118 extractSpans):
/// `while ((X = RE.exec(S)) !== null) { .. }`.
///
/// JS `/g` exec is a stateful scan: it resumes at `RE.lastIndex` and, on a
/// match, advances it past the match. The Rust spelling keeps the cursor in
/// an accompanied `<RE>_li: i64` local (char units — the same unit the
/// translated `substring` slices in) and the jsrt `regex::exec` primitive
/// returns the JS state in two trailing array slots, which the loop head
/// unpacks: the match into `X` and the new cursor into `<RE>_li`. A body
/// that writes `RE.lastIndex = ..` assigns the same local, and `continue`
/// re-runs the loop head (exec) exactly like the JS loop.
///
/// The Rust lowering is a labeled `loop` (the inner JS loop bindings
/// re-declare per iteration inside the body scope). `break`/`continue`
/// bind through the normal loop_stack.
pub(in crate::rust_translator::stmt) fn try_translate_exec_while(
    w: &WhileStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<Option<String>, TranslateError> {
    use oxc::syntax::operator::BinaryOperator;
    // test: `(X = RE.exec(S)) !== null`
    let Expression::BinaryExpression(bin) = &w.test else {
        return Ok(None);
    };
    if bin.operator != BinaryOperator::StrictInequality
        && bin.operator != BinaryOperator::Inequality
    {
        return Ok(None);
    }
    if !matches!(bin.right, Expression::NullLiteral(_)) {
        return Ok(None);
    }
    let mut lhs = &bin.left;
    while let Expression::ParenthesizedExpression(p) = lhs {
        lhs = &p.expression;
    }
    let Expression::AssignmentExpression(assign) = lhs else {
        return Ok(None);
    };
    if assign.operator != oxc::syntax::operator::AssignmentOperator::Assign {
        return Ok(None);
    }
    let Some(SimpleAssignmentTarget::AssignmentTargetIdentifier(target)) =
        assign.left.as_simple_assignment_target()
    else {
        return Ok(None);
    };
    // rhs: `RE.exec(S)` — receiver is an exec-receiver identifier.
    let Expression::CallExpression(call) = &assign.right else {
        return Ok(None);
    };
    let Expression::StaticMemberExpression(m) = &call.callee else {
        return Ok(None);
    };
    if m.property.name.as_str() != "exec" || call.arguments.len() != 1 {
        return Ok(None);
    }
    let Expression::Identifier(re_name) = &m.object else {
        return Ok(None);
    };
    if !ctx
        .regex_exec_receivers
        .borrow()
        .contains(re_name.name.as_str())
    {
        return Ok(None);
    }
    // The match target must be a declared local (the `let match;` binding).
    if !scope.contains(target.name.as_str()) {
        return Err(TranslateError::unsupported(
            "regex_exec_while_target",
            format!("{} not declared", target.name),
        ));
    }
    let re_rust = ctx.rust_name(re_name.name.as_str());
    let subject = translate_expr(
        call.arguments[0]
            .as_expression()
            .ok_or_else(|| TranslateError::unsupported("regex_exec_while_arg", "no subject"))?,
        ctx,
        scope,
    )?;
    if !matches!(
        subject.ty,
        JsType::Str | JsType::OptStr | JsType::Json | JsType::OptJson
    ) {
        return Err(TranslateError::unsupported(
            "regex_exec_while_arg",
            format!("subject: {}", subject.ty.name()),
        ));
    }
    // A JSON-typed subject (`text` is an untyped nested-fn param) holds the
    // working string at runtime — coerce through the string leaf.
    // str_ref_arg: &str-shaped subjects pass BARE (the old `&({..})`
    // re-borrowed a reference: clippy needless_borrow); an owned String
    // keeps the load-bearing borrow.
    let subject = subject.str_ref_arg();

    let js_label = ctx.pending_loop_label.borrow_mut().take();
    let rust_label = js_label
        .clone()
        .unwrap_or_else(|| format!("__loop_{}", ctx.loop_counter.get()));
    ctx.loop_counter.set(ctx.loop_counter.get() + 1);
    let mut out = String::new();
    match &js_label {
        Some(l) => out.push_str(&format!("'{l}: loop {{\n")),
        None => out.push_str(&format!("'{}: loop {{\n", rust_label)),
    }
    ctx.loop_stack.borrow_mut().push(Breakable::Loop {
        break_label: None,
        continue_label: None,
        js_label,
        rust_label: Some(rust_label.clone()),
    });
    // The loop head: one exec step. `__exec_v` is the JS match array with
    // the two trailing state slots (index, lastIndex); a None breaks the
    // scan.
    out.push_str(&format!(
        "    let __exec_v = js2rust_bridge::jsrt::regex::exec({subject}, &({re_rust}.clone()), {re_rust}_li);\n",
        subject = subject,
        re_rust = re_rust,
    ));
    out.push_str("    let Some(__exec_v) = __exec_v else { break; };\n");
    // JS: `X = match` binds the whole array; the cursor advances past it.
    out.push_str(&format!(
        "    {} = __exec_v.clone();\n",
        ctx.rust_name(target.name.as_str())
    ));
    out.push_str(&format!(
        "    {re_rust}_li = un(g(&__exec_v, &[X(__exec_v.as_array().map_or(0, |a| a.len()).saturating_sub(1))])).unwrap_or(0);\n",
        re_rust = re_rust,
    ));
    // Body.
    scope.push();
    let mut body_code = String::new();
    match &w.body {
        Statement::BlockStatement(block) => {
            let inner = translate_stmt_seq(&block.body, ctx, scope, fields_literal)?;
            for line in inner.lines() {
                let trimmed = line.strip_prefix("    ").unwrap_or(line);
                body_code.push_str("    ");
                body_code.push_str(trimmed);
                body_code.push('\n');
            }
        }
        other => {
            let inner = translate_stmt(other, ctx, scope, fields_literal)?;
            for line in inner.lines() {
                let trimmed = line.strip_prefix("    ").unwrap_or(line);
                body_code.push_str("    ");
                body_code.push_str(trimmed);
                body_code.push('\n');
            }
        }
    }
    scope.pop();
    ctx.loop_stack.borrow_mut().pop();
    out.push_str(&body_code);
    out.push_str("    }\n");
    Ok(Some(out))
}

pub(in crate::rust_translator::stmt) fn translate_while(
    w: &WhileStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    // N24: the exec state machine gets its own lowering (loop + cursor).
    if let Some(expanded) = try_translate_exec_while(w, ctx, scope, fields_literal)? {
        return Ok(expanded);
    }
    // P1.6 boundary hook #6 (`while` test).
    let c = crate::rust_translator::defer::resolve_expr_owned(&w.test, ctx, scope)?;
    let js_label = ctx.pending_loop_label.borrow_mut().take();
    let mut out = String::new();
    // N24: the while carries a generated Rust label — a continue/bare
    // break inside a try must name it (try lowers to a labeled block).
    let rust_label = js_label
        .clone()
        .unwrap_or_else(|| format!("__loop_{}", ctx.loop_counter.get()));
    ctx.loop_counter.set(ctx.loop_counter.get() + 1);
    let while_kw = match &js_label {
        Some(l) => format!(
            "'{}: while {}",
            l,
            crate::rust_translator::expr::unwrap_outer_parens(&c.truthy())
        ),
        None => format!(
            "'{}: while {}",
            rust_label,
            crate::rust_translator::expr::unwrap_outer_parens(&c.truthy())
        ),
    };
    out.push_str(&format!("{} {{\n", while_kw));

    // L6: register the loop so nested `break`/`continue` bind here (bare
    // forms — the Rust loop IS the JS loop).
    ctx.loop_stack.borrow_mut().push(Breakable::Loop {
        break_label: None,
        continue_label: None,
        js_label,
        rust_label: Some(rust_label.clone()),
    });

    scope.push();
    let reindent = |inner: &str, out: &mut String| {
        for line in inner.lines() {
            let trimmed = line.strip_prefix("    ").unwrap_or(line);
            out.push_str("    ");
            out.push_str(trimmed);
            out.push('\n');
        }
    };
    match &w.body {
        Statement::BlockStatement(block) => {
            let inner = translate_stmt_seq(&block.body, ctx, scope, fields_literal)?;
            reindent(&inner, &mut out);
        }
        other => {
            let inner = translate_stmt(other, ctx, scope, fields_literal)?;
            reindent(&inner, &mut out);
        }
    }
    scope.pop();
    ctx.loop_stack.borrow_mut().pop();
    out.push_str("    }\n");
    Ok(out)
}

/// `[inline_libraries]` `iter_callback` — walk the named card fields of a raw
/// order JSON and translate the callback body in place: for each field,
/// `const card = order[field]; if (!card) continue; if (!orderType ||
/// orderTypes.includes(orderType)) callback(card, field)`.
///
/// Inlined as a Rust for-loop over the raw JSON local (the typed projection
/// cannot index by a dynamic key):
///
/// ```text
/// for phone_type in ["master", "slave1", ...] {
///     let card = match order_json.get(phone_type) { Some(c) if !c.is_null() => c, _ => continue };
///     let order_type = card.get("order_type").and_then(|v| v.as_str());
///     let matched = match order_type { None => true, Some(t) => [...] .iter().any(|x| x == &t) };
///     if matched {
///         // callback body, param bound as VarKind::CardJson
///     }
/// }
/// ```
///
/// Constraints: arg0 must be either the projection local bound by `load()`
/// (its raw JSON is the entry's `json_param`) or a raw-JSON local
/// (`VarKind::JsonValue` / `CardJson` — a helper parameter); the callback must
/// be a non-async arrow with one or two params; the callback param is bound as
/// `VarKind::CardJson` so member chains map to `.get("field")` on the Value; a
/// second callback parameter (the card field name) is bound as an owned
/// `String`; the list arguments must be
/// string-literal arrays — a bare identifier equal to the entry's
/// `phone_type_var` also resolves to the configured `phone_types`, and spread
/// elements (`[...types, ...]`) expand that list statically.
/// The string elements of an inlined `vec!["a", "b"]` const expression.
///
/// The const table stores the Rust expression the module-level
/// `const X = ["a", "b"]` inlines to; the iter_callback phone-type list
/// needs the elements as compile-time strings
/// (`[...phoneTypeList, ...telephoneTypeList]`, routes/168.js).
pub(in crate::rust_translator::stmt) fn string_literals_of_vec_code(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = code.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut item = String::new();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => break,
                '\\' => {
                    // Escaped character: keep the escaped form as-is.
                    if let Some(next) = chars.next() {
                        item.push('\\');
                        item.push(next);
                    }
                }
                _ => item.push(ch),
            }
        }
        if !item.is_empty() {
            out.push(item);
        }
    }
    out
}

/// L6: `i++` / `i--` — statement-position update expression. Only a plain
/// identifier target is supported (the corpus never writes `arr[i]++`).
/// The variable must already be in scope and mutable (`let mut`).
pub(in crate::rust_translator::stmt) fn translate_update_stmt(
    u: &UpdateExpression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
) -> Result<String, TranslateError> {
    let name = match &u.argument {
        oxc::ast::ast::SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => {
            id.name.to_string()
        }
        _ => {
            return Err(TranslateError::unsupported(
                "update_target",
                "non-identifier update target",
            ));
        }
    };
    if !scope.contains(&name) {
        return Err(TranslateError::unsupported(
            "assign_undeclared",
            format!("{} not declared", name),
        ));
    }
    let op = match u.operator {
        UpdateOperator::Increment => "+= 1",
        UpdateOperator::Decrement => "-= 1",
    };
    Ok(format!("    {} {};\n", ctx.rust_name(&name), op))
}

/// The loop-break form for a test that compares a FLOAT operand (B1):
/// `<(f64, f64) => Some(Ordering)` shape, NaN-faithful (a NaN bound means
/// the body never runs, exactly like JS `i < NaN` staying false) and free
/// of the negated-comparison clippy lint. `None` when the test is not that
/// shape — the caller falls back to the generic `!(truthy)` form.
fn float_break_cond(
    test: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<String>, TranslateError> {
    use oxc::syntax::operator::BinaryOperator;
    let Expression::BinaryExpression(bin) = test else {
        return Ok(None);
    };
    let ord = match bin.operator {
        BinaryOperator::LessThan => "Less",
        BinaryOperator::LessEqualThan => "LessEqual",
        BinaryOperator::GreaterThan => "Greater",
        BinaryOperator::GreaterEqualThan => "GreaterEqual",
        _ => return Ok(None),
    };
    let l = crate::rust_translator::defer::resolve_expr_owned(&bin.left, ctx, scope)?;
    let r = crate::rust_translator::defer::resolve_expr_owned(&bin.right, ctx, scope)?;
    let as_f64 = |v: &JsValue| -> Option<String> {
        match v.ty {
            JsType::Float => Some(v.code.clone()),
            // An i64 counter / literal promoted beside the float bound.
            JsType::Num => Some(format!("(({}) as f64)", v.code)),
            _ => None,
        }
    };
    if l.ty != JsType::Float && r.ty != JsType::Float {
        return Ok(None);
    }
    let (Some(lf), Some(rf)) = (as_f64(&l), as_f64(&r)) else {
        return Ok(None);
    };
    Ok(Some(format!(
        "({lf}).partial_cmp(&({rf})) != Some(std::cmp::Ordering::{ord})"
    )))
}

/// L6: C-style `for (init; test; update) body` — the corpus's dominant loop
/// form (`for (let i = 0; i < arr.length; i++)`, ~130 sites). Desugars to a
/// labeled Rust loop with an inner continue-BLOCK so the update expression
/// runs on BOTH paths out of the body (fall-through and `continue`):
///
/// ```text
/// {                                   // for-init bindings scope the loop
///     let mut i: i64 = 0;             // init (0..N declarators / assign)
///     '__loop_N: loop {
///         if !(test) { break '__loop_N; }
///         '__cont_N: {               // single-pass continue-block
///             body                    // continue -> break '__cont_N
///         }                           //              break -> break '__loop_N
///         update;                     // i += 1 / i -= 1 / assignment
///     }
/// }
/// ```
/// The continue-block is a LABELED BLOCK, not a loop: every path through it
/// exits (an appended `break '__cont_N` covers the fall-through case), so a
/// `loop` there could never reach its own back edge — clippy never_loop.
/// Lowering eligibility for the "simple index" form
/// `for (let <i> = 0; <i> < <limit>; <i>++)` whose body never writes `<i>`.
/// Such a loop can lower to Rust's native `for <i> in 0..<limit>` — a
/// native `continue` advances the iterator, so no `'__cont` update-wrapper
/// is needed (the C-style wrapper is the never_loop source). Returns the
/// loop variable name and the limit expression.
fn simple_index_for<'a>(f: &'a ForStatement<'a>) -> Option<(String, &'a Expression<'a>)> {
    use oxc::ast::ast::{BindingPattern, ForStatementInit, SimpleAssignmentTarget};
    use oxc::syntax::operator::{BinaryOperator, UpdateOperator};

    let var = match &f.init {
        Some(ForStatementInit::VariableDeclaration(decl)) if decl.declarations.len() == 1 => {
            let d = &decl.declarations[0];
            let BindingPattern::BindingIdentifier(id) = &d.id else {
                return None;
            };
            let init = d.init.as_ref()?;
            let Expression::NumericLiteral(num) = init else {
                return None;
            };
            if num.value != 0.0 {
                return None;
            }
            id.name.as_str().to_string()
        }
        _ => return None,
    };
    let limit = match &f.test {
        Some(Expression::BinaryExpression(b)) if b.operator == BinaryOperator::LessThan => {
            let Expression::Identifier(id) = &b.left else {
                return None;
            };
            if id.name.as_str() != var.as_str() {
                return None;
            }
            &b.right
        }
        _ => return None,
    };
    match &f.update {
        // Only a genuine `i++` (increment) update — a `i--` would need the
        // descending loop form, which native `for i in 0..<limit>` cannot
        // express.
        Some(Expression::UpdateExpression(u)) if u.operator == UpdateOperator::Increment => {
            if !matches!(
                &u.argument,
                SimpleAssignmentTarget::AssignmentTargetIdentifier(id)
                    if id.name.as_str() == var.as_str()
            ) {
                return None;
            }
        }
        _ => return None,
    }
    if body_writes_var(&f.body, &var) {
        return None;
    }
    Some((var, limit))
}

/// True when `body` assigns or updates `var` — a simple-index loop whose
/// body writes its index must keep the mutable-index `loop` form.
fn body_writes_var(body: &Statement<'_>, var: &str) -> bool {
    use oxc::ast_visit::{Visit, walk};
    struct Write<'a> {
        var: &'a str,
        found: bool,
    }
    // The visitor lifetime (`'a`, the oxc AST) is independent of the
    // scanner's own lifetime (`var`'s borrow) — same shape as the
    // `AssignWriteScan` in foreach.rs.
    impl<'a> Visit<'a> for Write<'_> {
        fn visit_assignment_expression(&mut self, it: &oxc::ast::ast::AssignmentExpression<'a>) {
            use oxc::ast::ast::AssignmentTarget;
            if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
                if id.name.as_str() == self.var {
                    self.found = true;
                }
            }
            walk::walk_assignment_expression(self, it);
        }
        fn visit_update_expression(&mut self, it: &oxc::ast::ast::UpdateExpression<'a>) {
            use oxc::ast::ast::SimpleAssignmentTarget;
            // `i++` / `i--` — the update target is a SimpleAssignmentTarget.
            if let SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = &it.argument {
                if id.name.as_str() == self.var {
                    self.found = true;
                }
            }
            walk::walk_update_expression(self, it);
        }
    }
    let mut w = Write { var, found: false };
    walk::walk_statement(&mut w, body);
    w.found
}

pub(in crate::rust_translator::stmt) fn translate_for_stmt(
    f: &ForStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    use oxc::ast::ast::ForStatementInit;

    // "Simple index" for: `for (let i = 0; i < <limit>; i++)` whose body
    // never writes `i`. This lowers to Rust's native `for i in 0..<limit>`
    // — a native `continue` advances the iterator automatically, so no
    // `'__cont_N` update-wrapper is needed (the C-style wrapper is the
    // never_loop source). The loop variable is declared by the for-loop
    // itself; the init declarator is NOT emitted.
    // The native range needs the limit to BE an i64 — `i < ""` (an
    // unresolved-symbol placeholder, e.g. module-const `GIFTS.length`
    // translating to `""`) would emit the invalid `for i in 0..""`, and
    // a float limit can only iterate via the runtime comparator. Only
    // a Num-language limit takes the native form; everything else keeps
    // the C-style wrapper, whose comparator coerces at runtime instead
    // of typing the range.
    let simple = match simple_index_for(f) {
        Some((var, limit)) => {
            let translated = translate_expr(limit, ctx, scope)?;
            (translated.ty == JsType::Num).then_some((var, translated.code))
        }
        None => None,
    };
    if let Some((var, limit_code)) = simple {
        let js_label = ctx.pending_loop_label.borrow_mut().take();
        let n = ctx.loop_counter.get();
        ctx.loop_counter.set(n + 1);
        let loop_label = js_label.clone().unwrap_or_else(|| format!("__loop_{}", n));
        // continue_label = None => a body `continue` lowers to the native
        // `continue;` / `continue 'label;` (core.rs), which advances the
        // iterator. break_label stays for labeled `break`.
        ctx.loop_stack.borrow_mut().push(Breakable::Loop {
            break_label: Some(loop_label.clone()),
            continue_label: None,
            js_label,
            rust_label: None,
        });
        scope.push();
        scope.declare(&var, VarKind::Num);
        let mut body_code = String::new();
        let reindent = |inner: &str, out: &mut String| {
            for line in inner.lines() {
                let trimmed = line.strip_prefix("    ").unwrap_or(line);
                out.push_str("    ");
                out.push_str(trimmed);
                out.push('\n');
            }
        };
        match &f.body {
            Statement::BlockStatement(block) => {
                reindent(
                    &translate_stmt_seq(&block.body, ctx, scope, fields_literal)?,
                    &mut body_code,
                );
            }
            other => {
                reindent(
                    &translate_stmt(other, ctx, scope, fields_literal)?,
                    &mut body_code,
                );
            }
        }
        scope.pop();
        ctx.loop_stack.borrow_mut().pop();
        let mut out = String::new();
        out.push_str("    {\n");
        out.push_str(&format!(
            "    '{}: for {} in 0..{} {{\n",
            loop_label,
            ctx.rust_name(&var),
            limit_code
        ));
        out.push_str(&body_code);
        out.push_str("    }\n");
        out.push_str("    }\n");
        return Ok(out);
    }

    // Init: `let i = 0` / `let i = 0, len = items.length` / an assignment
    // (`i = 0` with the variable declared outside) / empty.
    // The UPDATE clause's write targets force their decl `mut` (see below) —
    // collect them up front.
    let update_roots: Vec<String> = f
        .update
        .as_ref()
        .map(crate::rust_translator::stmt::scan_expression_write_roots)
        .unwrap_or_default();
    let mut init_code = String::new();
    scope.push();
    match &f.init {
        Some(ForStatementInit::VariableDeclaration(decl)) => {
            for d in &decl.declarations {
                // A for-init declarator is never seen by the body pre-scan, so
                // an array literal here keeps the L1 element typing (and its
                // `array_element_type` rejection) rather than silently taking
                // the JSON vector form the body scan would have chosen.
                if matches!(d.init, Some(Expression::ArrayExpression(_))) {
                    return Err(TranslateError::unsupported(
                        "for_init_array_literal",
                        "array literal initializer in for-init",
                    ));
                }
                // The C-style lowering rewrites the UPDATE clause after every
                // iteration (`i += 1` etc.) — that clause lives OUTSIDE the
                // statement list the reassignment scan walked, so the names
                // it writes (and only those) are force-marked here (both the
                // name-level set and the span table at the decl's own
                // position, so the span-aware gate sees a write at-or-after
                // the declaration). A second init declarator the update never
                // writes (`len = items.length`) is judged by the normal scan
                // and stays a plain `let` when read-only.
                if let BindingPattern::BindingIdentifier(id) = &d.id {
                    let js_name = id.name.to_string();
                    if update_roots.iter().any(|r| r == &js_name) {
                        ctx.mut_targets.borrow_mut().insert(js_name.clone());
                        if let Some(layer) = ctx.mut_target_spans.borrow_mut().last_mut() {
                            layer.writes.entry(js_name).or_default().push(d.span.start);
                        }
                    }
                }
                init_code.push_str(&translate_declarator(
                    d,
                    decl.kind,
                    ctx,
                    scope,
                    fields_literal,
                )?);
            }
        }
        None => {}
        Some(other) => {
            if let Some(e) = other.as_expression() {
                init_code.push_str(&translate_expr_stmt(e, ctx, scope, fields_literal)?);
            } else {
                return Err(TranslateError::unsupported(
                    "for_init_form",
                    format!(
                        "unsupported for-init: {}",
                        other.span().source_text(ctx.source)
                    ),
                ));
            }
        }
    }

    // Test: evaluated before every iteration (including the first).
    // P1.6 boundary hook #6 (`for` test).
    //
    // B1: a comparison with a FLOAT operand (the loop bound is a
    // parse_int f64 now, routes/178 `i < parseInt(packageCount)`,
    // logistics_reserve `i < sum`) must break via partial_cmp: the plain
    // `!(a < b)` form is NaN-faithful but fires clippy
    // neg_cmp_on_partially_ordered_types, and `a >= b` would NOT be
    // NaN-faithful (NaN: >= is false, !(<) is true). `!= Some(Ordering)`
    // keeps the exact JS behaviour (NaN bound → the loop body never runs)
    // and is the form clippy itself suggests.
    let break_cond = match &f.test {
        Some(t) => {
            if let Some(fc) = float_break_cond(t, ctx, scope)? {
                fc
            } else {
                let cond =
                    crate::rust_translator::defer::resolve_expr_owned(t, ctx, scope)?.truthy();
                format!("!({cond})")
            }
        }
        None => "false".to_string(),
    };

    // Body — translated with the loop's labels active.
    let n = ctx.loop_counter.get();
    ctx.loop_counter.set(n + 1);
    // N22: a pending JS label renames the Rust loop label (one label per
    // Rust loop) — break sites emit the same text via break_label.
    let js_label = ctx.pending_loop_label.borrow_mut().take();
    let loop_label = js_label.clone().unwrap_or_else(|| format!("__loop_{}", n));
    let cont_label = format!("__cont_{}", n);
    ctx.loop_stack.borrow_mut().push(Breakable::Loop {
        break_label: Some(loop_label.clone()),
        continue_label: Some(cont_label.clone()),
        js_label,
        rust_label: None,
    });
    let mut body_code = String::new();
    match &f.body {
        Statement::BlockStatement(block) => {
            let inner = translate_stmt_seq(&block.body, ctx, scope, fields_literal)?;
            for line in inner.lines() {
                let trimmed = line.strip_prefix("    ").unwrap_or(line);
                body_code.push_str("    ");
                body_code.push_str(trimmed);
                body_code.push('\n');
            }
        }
        other => {
            let inner = translate_stmt(other, ctx, scope, fields_literal)?;
            for line in inner.lines() {
                let trimmed = line.strip_prefix("    ").unwrap_or(line);
                body_code.push_str("    ");
                body_code.push_str(trimmed);
                body_code.push('\n');
            }
        }
    }
    ctx.loop_stack.borrow_mut().pop();

    // Update: `i++` / `i--` / `i += 2` / `i = i + 1` — statement position.
    let update_code = match &f.update {
        Some(u) => translate_expr_stmt(u, ctx, scope, fields_literal)?,
        None => String::new(),
    };
    scope.pop();

    let mut out = String::new();
    out.push_str("    {\n");
    for line in init_code.lines() {
        out.push_str("    ");
        out.push_str(line.strip_prefix("    ").unwrap_or(line));
        out.push('\n');
    }
    out.push_str(&format!("    '{}: loop {{\n", loop_label));
    out.push_str(&format!(
        "        if {} {{\n            break '{};\n        }}\n",
        break_cond, loop_label
    ));
    // The inner continue-block is emitted ONLY when the body actually
    // targeted it (a `continue` in this loop). The block is SINGLE-PASS
    // by construction: every reachable path exits (`break '__cont_N` for
    // continue, `break/return/throw` for the rest) and, when the body
    // can fall through, the appended unconditional break supplies the
    // exit. As an actual `loop` it therefore never reaches its own back
    // edge — clippy never_loop fires on every such wrapper. Emit it as a
    // LABELED BLOCK instead: `break '__cont_N` is block-legal, lands
    // right before `update` (the continue semantics, unchanged), and
    // `break '__loop_N` / `return` / `await` inside keep their fn-level
    // meaning (no closure, no captures).
    let has_continue = ctx.continue_labels.borrow().contains(&cont_label);
    if has_continue {
        out.push_str(&format!("        '{}: {{\n", cont_label));
        out.push_str(&body_code);
        let cont_break = format!("break '{};", cont_label);
        // The appended break supplies the fall-through exit — dead code
        // when the JS body cannot complete normally. man_set_status's
        // verify loops end in a bare `throw` (after the try/catch): the
        // throw lowers to a fn-level `return Err`, and the appended break
        // would sit unreachable after it (rustc unreachable_code). The B5
        // JS-AST termination analysis is exact; the TEXT check stays as
        // the cheap catch for a body that already ends in this loop's own
        // continue break. (A non-block body that reaches this emission is
        // the `continue` itself — the text check covers it.)
        let body_diverges = match &f.body {
            Statement::BlockStatement(block) => {
                crate::rust_translator::stmt::scan::body_never_falls_through(&block.body)
            }
            _ => false,
        };
        if !body_diverges && !body_code.trim_end().ends_with(&cont_break) {
            out.push_str(&format!("        {};\n", cont_break));
        }
        out.push_str("        }\n");
    } else {
        out.push_str(&body_code);
    }
    for line in update_code.lines() {
        out.push_str("    ");
        out.push_str(line.strip_prefix("    ").unwrap_or(line));
        out.push('\n');
    }
    out.push_str("    }\n");
    out.push_str("    }\n");
    Ok(out)
}

/// L6: `do { body } while (test);` — executes the body at least once. Maps
/// to a Rust `loop` with the test checked at the bottom (`if !(test) { break; }`).
/// `continue` jumps to the test (bare continue in a Rust loop does the same
/// — it skips to the next iteration, which re-evaluates the test). `break`
/// stays bare.
pub(in crate::rust_translator::stmt) fn translate_do_while_stmt(
    dw: &DoWhileStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    let js_label = ctx.pending_loop_label.borrow_mut().take();
    let rust_label = js_label
        .clone()
        .unwrap_or_else(|| format!("__loop_{}", ctx.loop_counter.get()));
    ctx.loop_counter.set(ctx.loop_counter.get() + 1);
    ctx.loop_stack.borrow_mut().push(Breakable::Loop {
        break_label: None,
        continue_label: None,
        js_label: js_label.clone(),
        rust_label: Some(rust_label.clone()),
    });
    let mut body = String::new();
    scope.push();
    match &dw.body {
        Statement::BlockStatement(block) => {
            let inner = translate_stmt_seq(&block.body, ctx, scope, fields_literal)?;
            for line in inner.lines() {
                let trimmed = line.strip_prefix("    ").unwrap_or(line);
                body.push_str("    ");
                body.push_str(trimmed);
                body.push('\n');
            }
        }
        other => {
            let inner = translate_stmt(other, ctx, scope, fields_literal)?;
            for line in inner.lines() {
                let trimmed = line.strip_prefix("    ").unwrap_or(line);
                body.push_str("    ");
                body.push_str(trimmed);
                body.push('\n');
            }
        }
    }
    scope.pop();
    ctx.loop_stack.borrow_mut().pop();
    // P1.6 boundary hook #6 (`do … while` test).
    let cond = crate::rust_translator::defer::resolve_expr_owned(&dw.test, ctx, scope)?.truthy();
    let mut out = String::new();
    match &js_label {
        Some(l) => out.push_str(&format!("    '{}: loop {{\n", l)),
        None => out.push_str(&format!("    '{}: loop {{\n", rust_label)),
    }
    out.push_str(&body);
    out.push_str(&format!(
        "        if !({}) {{\n            break;\n        }}\n",
        cond
    ));
    out.push_str("    }\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust_translator::env::VarKind;
    use oxc::allocator::Allocator;
    use oxc::ast::ast::ForStatement;
    use oxc::ast::ast::Statement;
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    /// Parse `src`'s single top-level for-statement and run `probe`
    /// against it (the AST borrows the parse return on this stack, so it
    /// cannot outlive this helper — a closure keeps every assertion
    /// inline and the borrow checker happy).
    fn with_for(allocator: &Allocator, src: &str, probe: impl FnOnce(&ForStatement<'_>)) {
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let ret = Parser::new(allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "parse: {:?}", ret.diagnostics);
        let stmt: &Statement = ret.program.body.first().expect("one statement");
        let Statement::ForStatement(f) = stmt else {
            panic!("expected a for statement");
        };
        probe(f);
    }

    #[test]
    fn simple_index_for_matches_plain_form() {
        let allocator = Allocator::default();
        // Corpus shape: `for (let i = 0; i < list.length; i++)`.
        let src = "for (let i = 0; i < list.length; i++) { s += i; }";
        with_for(&allocator, src, |f| {
            let (var, limit) = simple_index_for(f).expect("plain form matches");
            assert_eq!(var, "i");
            // The limit is the raw less-than right operand.
            assert_eq!(limit.span().source_text(src), "list.length");
        });
    }

    #[test]
    fn simple_index_for_rejects_body_index_write() {
        let allocator = Allocator::default();
        // Plain assignment into the index.
        with_for(
            &allocator,
            "for (let i = 0; i < n; i++) { i = i + 1; }",
            |f| {
                assert!(simple_index_for(f).is_none());
            },
        );
        // Compound assignment into the index.
        with_for(&allocator, "for (let i = 0; i < n; i++) { i += 1; }", |f| {
            assert!(simple_index_for(f).is_none());
        });
        // Update expression into the index.
        with_for(&allocator, "for (let i = 0; i < n; i++) { i++; }", |f| {
            assert!(simple_index_for(f).is_none());
        });
    }

    #[test]
    fn simple_index_for_rejects_shape_drift() {
        let allocator = Allocator::default();
        // Nonzero start: the native `0..limit` cannot offset the start.
        with_for(&allocator, "for (let i = 1; i < n; i++) {}", |f| {
            assert!(simple_index_for(f).is_none());
        });
        // `<=` bound would need `0..=limit`, a different form.
        with_for(&allocator, "for (let i = 0; i <= n; i++) {}", |f| {
            assert!(simple_index_for(f).is_none());
        });
        // Decrement needs the descending form the native range lacks.
        with_for(&allocator, "for (let i = 0; i < n; i--) {}", |f| {
            assert!(simple_index_for(f).is_none());
        });
        // Test reads a different variable than the init binds.
        with_for(&allocator, "for (let i = 0; j < n; i++) {}", |f| {
            assert!(simple_index_for(f).is_none());
        });
        // Assignment init (the index is declared outside) — not a fresh
        // binding the range form could own.
        with_for(&allocator, "for (i = 0; i < n; i++) {}", |f| {
            assert!(simple_index_for(f).is_none());
        });
        // Multi-declarator init carries extra state the range cannot.
        with_for(
            &allocator,
            "for (let i = 0, len = n.length; i < len; i++) {}",
            |f| {
                assert!(simple_index_for(f).is_none());
            },
        );
    }

    #[test]
    fn body_writes_var_ignores_other_targets() {
        let allocator = Allocator::default();
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let src = "for (let k = 0; k < n; k++) { j++; j += 1; j = 2; }";
        let ret = Parser::new(&allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "parse: {:?}", ret.diagnostics);
        let stmt: &Statement = ret.program.body.first().expect("one statement");
        let Statement::ForStatement(f) = stmt else {
            panic!("expected a for statement");
        };
        assert!(!body_writes_var(&f.body, "k"));
        assert!(body_writes_var(&f.body, "j"));
    }

    /// Translate a full for-statement with the given locals, returning the
    /// emitted Rust code.
    fn translate_for_with(src: &str, locals: &[(&str, VarKind)]) -> String {
        let allocator = Allocator::default();
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let ret = Parser::new(&allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "parse: {:?}", ret.diagnostics);
        let stmt: &Statement = ret.program.body.first().expect("one statement");
        let Statement::ForStatement(f) = stmt else {
            panic!("expected a for statement");
        };
        let ctx = RouteCtx::new("routes/probe.js", src, None);
        let mut scope = Scope::new();
        for (n, k) in locals {
            scope.declare(n, k.clone());
        }
        translate_for_stmt(f, &ctx, &mut scope, &None).expect("translate_for_stmt")
    }

    #[test]
    fn native_range_emitted_for_num_limit() {
        let out = translate_for_with(
            "for (let i = 0; i < count; i++) { total = total + i; }",
            &[("count", VarKind::Num), ("total", VarKind::Num)],
        );
        assert!(out.contains(": for i in 0..count"), "{out}");
        // No mutable index binding: the iterator IS the index, and no
        // continue-wrapper (`'__cont`) guard remains.
        assert!(!out.contains("let mut i"), "{out}");
        assert!(!out.contains("__cont"), "{out}");
    }

    #[test]
    fn cstyle_kept_when_limit_is_not_num() {
        // `i < label` (a string limit): the native range `for i in 0..<str>`
        // would be a type error, so the C-style wrapper must stay.
        let out = translate_for_with(
            "for (let i = 0; i < label; i++) { total = 1; }",
            &[("label", VarKind::Str), ("total", VarKind::Num)],
        );
        assert!(out.contains("let mut i"), "{out}");
        assert!(!out.contains("for i in 0.."), "{out}");
    }

    #[test]
    fn cstyle_continue_block_is_a_labeled_block() {
        // A non-simple C-style for (update is `i = i + 2`) whose body
        // `continue`s: the `'__cont_0` update-wrapper is a single-pass
        // LABELED BLOCK, not a `loop` — `break '__cont_0` lands right
        // before the update; the loop form could never reach its own
        // back edge (clippy never_loop on every wrapper). The self-
        // referential numeric update itself lowers to the compound
        // `i += 2` (clippy assign_op_pattern).
        let out = translate_for_with(
            "for (let i = 0; i < limit; i = i + 2) { if (i == 2) { continue; } total = total + i; }",
            &[("limit", VarKind::Num), ("total", VarKind::Num)],
        );
        assert!(out.contains("'__cont_0: {"), "{out}");
        assert!(!out.contains("'__cont_0: loop"), "{out}");
        assert!(out.contains("break '__cont_0;"), "{out}");
        let tail = out
            .rsplit_once("break '__cont_0")
            .map(|(_, t)| t)
            .unwrap_or("");
        // The update follows the continue-block.
        assert!(tail.contains("i += 2"), "{out}");
        assert!(!tail.contains("i = i + 2"), "{out}");
    }
}
