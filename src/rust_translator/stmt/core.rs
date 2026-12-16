//! Statement core: the member-assign usage helpers, stmt_snippet, the
//! translate_stmt entry + inner dispatcher, throw/try/finally, shape
//! predicates, and if / body / expr-stmt / field-extract lowering.
//! Pure move from stmt.rs in two slices; stmt_snippet keeps pub(crate)
//! (expr.rs) and translate_stmt keeps pub (external callers).
use super::*;

/// True when the route body contains `x["k"] = ...` / `x.k = ...` member
/// assignment whose chain ROOT identifier is `name` (e.g. `extra["contact"]
/// = {...}`). Used to emit `let mut extra` in the prelude: the Value
/// index-assign `extra["k"] = v` mutates the local.
///
/// Only covers statement forms M1 actually translates — loops/try are
/// rejected before codegen, so they can't contribute member-assigns.
pub(super) fn route_body_has_member_assign(f: &Function<'_>, name: &str) -> bool {
    let body = match f.body.as_ref() {
        Some(b) => b,
        None => return false,
    };
    stmts_have_member_assign(&body.statements, name)
}

/// Root identifier of a member-chain expression:
/// `extra["k"]` / `extra.link.phone` -> Some("extra").
pub(super) fn assign_chain_root(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::ComputedMemberExpression(m) => assign_chain_root(&m.object),
        Expression::StaticMemberExpression(m) => assign_chain_root(&m.object),
        Expression::Identifier(id) => Some(id.name.to_string()),
        _ => None,
    }
}

/// Does this assignment target write a member of `name`?
/// Uses oxc's flattened `as_member_expression()` helper (same approach as
/// `member_assign_target` in translate_assign_stmt).
pub(super) fn is_member_assign_to(target: &AssignmentTarget<'_>, name: &str) -> bool {
    match target.as_member_expression() {
        Some(MemberExpression::ComputedMemberExpression(m)) => {
            assign_chain_root(&m.object).as_deref() == Some(name)
        }
        Some(MemberExpression::StaticMemberExpression(m)) => {
            assign_chain_root(&m.object).as_deref() == Some(name)
        }
        _ => false,
    }
}

/// Recursively scan statements (if/else, blocks, switch — the forms M1
/// translates) and their expressions for member-assign to `name`.
pub(super) fn stmts_have_member_assign(stmts: &[Statement<'_>], name: &str) -> bool {
    for s in stmts.iter() {
        if stmt_has_member_assign(s, name) {
            return true;
        }
    }
    false
}

pub(super) fn stmt_has_member_assign(stmt: &Statement<'_>, name: &str) -> bool {
    match stmt {
        Statement::ExpressionStatement(e) => expr_has_member_assign(&e.expression, name),
        Statement::VariableDeclaration(d) => d.declarations.iter().any(|decl| {
            decl.init
                .as_ref()
                .map(|init| expr_has_member_assign(init, name))
                .unwrap_or(false)
        }),
        Statement::IfStatement(s) => {
            expr_has_member_assign(&s.test, name)
                || stmt_has_member_assign(&s.consequent, name)
                || s.alternate
                    .as_ref()
                    .map(|alt| stmt_has_member_assign(alt, name))
                    .unwrap_or(false)
        }
        Statement::BlockStatement(s) => stmts_have_member_assign(&s.body, name),
        Statement::SwitchStatement(s) => {
            expr_has_member_assign(&s.discriminant, name)
                || s.cases.iter().any(|c| {
                    c.test
                        .as_ref()
                        .map(|t| expr_has_member_assign(t, name))
                        .unwrap_or(false)
                        || stmts_have_member_assign(&c.consequent, name)
                })
        }
        Statement::ReturnStatement(s) => s
            .argument
            .as_ref()
            .map(|a| expr_has_member_assign(a, name))
            .unwrap_or(false),
        _ => false,
    }
}

pub(super) fn expr_has_member_assign(expr: &Expression<'_>, name: &str) -> bool {
    // `delete x.k` mutates the object rooted at `x` — same mut requirement
    // as a member-assign (the delete lowering runs `get_mut` on the chain,
    // 数据暂存.js `delete extra.data.file_map`).
    if let Expression::UnaryExpression(u) = expr {
        if u.operator == oxc::ast::ast::UnaryOperator::Delete
            && assign_chain_root(&u.argument).as_deref() == Some(name)
        {
            return true;
        }
    }
    // Direct member-assign at this node?
    if let Expression::AssignmentExpression(a) = expr {
        if is_member_assign_to(&a.left, name) {
            return true;
        }
    }
    // Recurse into the expression forms that carry sub-expressions.
    match expr {
        Expression::AssignmentExpression(a) => expr_has_member_assign(&a.right, name),
        Expression::BinaryExpression(b) => {
            expr_has_member_assign(&b.left, name) || expr_has_member_assign(&b.right, name)
        }
        Expression::LogicalExpression(b) => {
            expr_has_member_assign(&b.left, name) || expr_has_member_assign(&b.right, name)
        }
        Expression::CallExpression(c) => c.arguments.iter().any(|arg| {
            arg.as_expression()
                .map(|e| expr_has_member_assign(e, name))
                .unwrap_or(false)
        }),
        Expression::StaticMemberExpression(m) => expr_has_member_assign(&m.object, name),
        Expression::ComputedMemberExpression(m) => {
            expr_has_member_assign(&m.object, name) || expr_has_member_assign(&m.expression, name)
        }
        Expression::AwaitExpression(a) => expr_has_member_assign(&a.argument, name),
        Expression::ParenthesizedExpression(p) => expr_has_member_assign(&p.expression, name),
        Expression::UnaryExpression(u) => expr_has_member_assign(&u.argument, name),
        Expression::ConditionalExpression(c) => {
            expr_has_member_assign(&c.test, name)
                || expr_has_member_assign(&c.consequent, name)
                || expr_has_member_assign(&c.alternate, name)
        }
        Expression::ArrayExpression(a) => a.elements.iter().any(|el| {
            el.as_expression()
                .map(|e| expr_has_member_assign(e, name))
                .unwrap_or(false)
        }),
        Expression::TemplateLiteral(t) => t
            .expressions
            .iter()
            .any(|e| expr_has_member_assign(e, name)),
        _ => false,
    }
}

pub(crate) fn stmt_snippet(source: &str, span_start: u32, source_text: &str) -> String {
    format!("L{}: {}", line_of(source, span_start), source_text)
}

/// Translate one statement into Rust source (with trailing newline, 4-space indent).
pub fn translate_stmt(
    stmt: &Statement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    translate_stmt_inner(stmt, ctx, scope, fields_literal)
}

/// N48a: translate a statement SEQUENCE with the late-init merge lookahead
/// (bare `let x;` + anchor if/else, or the first same-level plain
/// assignment). Shared by every block-body emitter (translate_stmt's
/// BlockStatement arm, loop bodies in loop_stmt/*, if-arm blocks) so the
/// merge works at ANY nesting depth. Output is the statements' translated
/// text concatenated verbatim (per-statement indentation included) — the
/// caller re-indents as it needs.
pub(crate) fn translate_stmt_seq(
    stmts: &[Statement<'_>],
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    let owned: Vec<&Statement<'_>> = stmts.iter().collect();
    let mut out = String::new();
    let mut idx = 0usize;
    while idx < owned.len() {
        let merged = if idx + 1 < owned.len() {
            crate::rust_translator::stmt::try_merge_late_init(
                &owned[idx..],
                ctx,
                scope,
                fields_literal,
            )?
        } else {
            None
        };
        match merged {
            Some((code, consumed)) => {
                out.push_str(&code);
                idx += consumed;
            }
            None => {
                out.push_str(&translate_stmt(owned[idx], ctx, scope, fields_literal)?);
                idx += 1;
            }
        }
    }
    Ok(out)
}

pub(super) fn translate_stmt_inner(
    stmt: &Statement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    match stmt {
        Statement::EmptyStatement(_) => {
            crate::rule_hits::hit("S8");
            Ok(String::new())
        }

        Statement::VariableDeclaration(decl) => {
            // A `const/let name = (...) => {...}` local function is HOISTED
            // by `nested_fn` (the arrow spelling of a function declaration);
            // its binding statement emits nothing at the declaration site,
            // exactly like `Statement::FunctionDeclaration`.
            let hoisted_arrow = decl.declarations.iter().any(|d| {
                d.id.get_identifier_name()
                    .is_some_and(|n| ctx.lookup_nested(n.as_str()).is_some())
                    && matches!(
                        d.init.as_ref(),
                        Some(Expression::ArrowFunctionExpression(_))
                    )
            });
            if hoisted_arrow {
                return Ok(String::new());
            }
            crate::rule_hits::hit("S1");
            let out = translate_var_decl(decl, ctx, scope, fields_literal)?;
            // Batch3.5 alias write-through: the scope is live here — register
            // a confirmed write-alias's concrete write-back (source kind +
            // index code) after its decl emission.
            register_alias_writeback_decl(decl, ctx, scope)?;
            Ok(out)
        }

        Statement::ReturnStatement(ret) => {
            crate::rule_hits::hit("S7");
            translate_return_stmt(ret, ctx, scope)
        }

        Statement::IfStatement(if_stmt) => {
            crate::rule_hits::hit("S3");
            translate_if(if_stmt, ctx, scope, fields_literal, true)
        }

        Statement::ExpressionStatement(expr_stmt) => {
            translate_expr_stmt(&expr_stmt.expression, ctx, scope, fields_literal)
        }

        Statement::BlockStatement(block) => {
            scope.push();
            // N48a: the sequence pass runs the late-init merge lookahead at
            // every block depth.
            let inner = translate_stmt_seq(&block.body, ctx, scope, fields_literal)?;
            let mut out = String::new();
            out.push_str("    {\n");
            for line in inner.lines() {
                out.push_str("    ");
                out.push_str(line);
                out.push('\n');
            }
            out.push_str("    }\n");
            scope.pop();
            Ok(out)
        }

        Statement::ThrowStatement(ts) => {
            crate::rule_hits::hit("S6");
            translate_throw(ts, ctx, scope)
        }

        Statement::TryStatement(ts) => {
            crate::rule_hits::hit("S5");
            translate_try(ts, ctx, scope, fields_literal)
        }

        Statement::WhileStatement(w) => {
            crate::rule_hits::hit("S3");
            translate_while(w, ctx, scope, fields_literal)
        }

        Statement::ForStatement(f) => {
            crate::rule_hits::hit("S3");
            translate_for_stmt(f, ctx, scope, fields_literal)
        }

        Statement::DoWhileStatement(dw) => {
            crate::rule_hits::hit("S3");
            translate_do_while_stmt(dw, ctx, scope, fields_literal)
        }

        // L6: `break;` binds to the innermost enclosing breakable construct
        // (switch-case breaks never reach here — translate_switch skips
        // them at the case-body level). A C-style for breaks to its labeled
        // loop; while/for-of use a bare break.
        Statement::BreakStatement(brk) => translate_break_stmt(brk, ctx),

        // L4/L6: `continue;` — inside a C-style for the bare Rust continue
        // would skip the update expression (and re-enter the inner
        // continue-block: infinite loop), so it breaks to the continue
        // label instead. While/for-of keep the bare form; a switch in
        // between is skipped (JS `continue` inside `switch` inside `loop`
        // continues the loop — the Rust `continue` in a match arm inside a
        // loop does exactly that).
        Statement::ContinueStatement(cont) => translate_continue_stmt(cont, ctx),

        Statement::ForOfStatement(for_of) => {
            crate::rule_hits::hit("S3");
            translate_for_of_stmt(for_of, ctx, scope, fields_literal)
        }

        Statement::ForInStatement(for_in) => {
            crate::rule_hits::hit("S3");
            translate_for_in_stmt(for_in, ctx, scope, fields_literal)
        }

        Statement::SwitchStatement(sw) => {
            crate::rule_hits::hit("S4");
            translate_switch(sw, ctx, scope, fields_literal)
        }

        // Nested function declarations are HOISTED out of the body (see
        // `rust_translator::nested_fn`): the enclosing fn's translation
        // registers them as separate `helper_...` fns and every call site
        // resolves through `RouteCtx::lookup_nested`. Nothing is emitted at
        // the declaration position.
        Statement::FunctionDeclaration(_) => Ok(String::new()),

        // N22: `outFor: for (...) { ... continue outFor; ... }` — a label on
        // a LOOP. The pending label is consumed by the loop translator
        // (which emits the Rust label and registers it as the loop's
        // js_label); labeled `continue`/`break` resolve against it. A label
        // on a non-loop statement stays fail-closed.
        Statement::LabeledStatement(labeled) => {
            crate::rule_hits::hit("S3");
            let label = labeled.label.name.as_str();
            let is_loop = matches!(
                &labeled.body,
                Statement::ForStatement(_)
                    | Statement::ForOfStatement(_)
                    | Statement::ForInStatement(_)
                    | Statement::WhileStatement(_)
                    | Statement::DoWhileStatement(_)
            );
            if !is_loop {
                let span_start = stmt.span().start;
                let text = stmt.span().source_text(ctx.source);
                return Err(TranslateError::unsupported(
                    format!("stmt_{}", stmt_variant(stmt)),
                    stmt_snippet(ctx.source, span_start, text),
                ));
            }
            let prev = ctx
                .pending_loop_label
                .borrow_mut()
                .replace(label.to_string());
            let result = translate_stmt(&labeled.body, ctx, scope, fields_literal);
            *ctx.pending_loop_label.borrow_mut() = prev;
            result
        }

        // P10 (uncovered): a statement form no S rule names fails closed —
        // the fn drops with the feature tag instead of emitting a guess.
        _ => {
            crate::rule_hits::hit("P10");
            let span_start = stmt.span().start;
            let text = stmt.span().source_text(ctx.source);
            Err(TranslateError::unsupported(
                format!("stmt_{}", stmt_variant(stmt)),
                stmt_snippet(ctx.source, span_start, text),
            ))
        }
    }
}

/// M3: the try shell's error type. On the JsError emission channel every
/// labeled try block carries `JsError`; the legacy channel keeps `String`
/// (byte-identical output for corpora that leave the switch off).
fn try_err_ty(ctx: &RouteCtx) -> &'static str {
    if ctx.js_error_channel.get() {
        "js2rust_bridge::JsError"
    } else {
        "String"
    }
}

/// B5b: emit a top-level fn-body `return` — in TAIL position (the
/// body's last meaningful statement, flagged by
/// [`crate::rust_translator::translate_fn_body_with_tail_ret`]) the
/// keyword and trailing `;` drop: the value expression becomes the
/// fn's tail expression (clippy needless_return on the output).
fn ret_stmt_or_tail(ctx: &RouteCtx, val: &str) -> String {
    if ctx.tail_expr_ret.get() {
        format!("    {}\n", val)
    } else {
        format!("    return {};\n", val)
    }
}

fn translate_return_stmt(
    ret: &ReturnStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
) -> Result<String, TranslateError> {
    match &ret.argument {
        Some(expr) => {
            use crate::rust_translator::env::LibRetKind;
            // N23b: `return await <thunk>(.., async () => { .. })`
            // where the thunk is a registered await-THUNK — expand
            // the thunk body inline (see `nested_fn::detect_await_thunk`).
            if let Some(expanded) =
                crate::rust_translator::nested_fn::try_expand_await_thunk_return(ret, ctx, scope)?
            {
                return Ok(expanded);
            }
            // N23b: inside an await-thunk expansion, the thunk's
            // single `return await <cb>();` (at any depth) is the
            // callback body's PRE-TRANSLATED statements — its
            // `return`s stay function-level (JS: both results ARE
            // the enclosing fn's result).
            if let Some((cb_param, cb_code)) = ctx.thunk_cb_expanding.borrow().clone() {
                if crate::rust_translator::nested_fn::is_await_thunk_return_stmt(ret, &cb_param) {
                    return Ok(cb_code);
                }
            }
            // A lib fn declaring a JSON return needs the expression
            // typed as Value: chain leaves stay `j(..)`-kept instead
            // of collapsing to a string leaf (which would stringify
            // a returned object, route 170 `qrySignBySeq`). P3-3c: a
            // Transport return (`Option<R>`) behaves identically — the
            // pass-through tail IS the response Value the caller-site
            // projection deserializes.
            ctx.lib_ret_wants_value.set(matches!(
                ctx.lib_ret.borrow().clone(),
                Some(LibRetKind::Json) | Some(LibRetKind::Transport { .. })
            ));
            // P1 boundary hook #3 (`return`): L1 → L2.
            // N47 表现二：整个返回表达式就是一次（可 await/括号包裹的）调用
            // 时，调用点的写回装载（`x = __wb[i].clone()`）是死写——return
            // 终止函数，其后没有任何路径可读被恢复的变量——换用剥除装载的
            // `wb_tail` 变体。谓词 / 块捕获 / try-finally 捕获路径的 return
            // 不是函数出口（外层代码仍会读被恢复的变量），不换用。
            let is_direct_call_ret = is_direct_call_expr(expr);
            let mut v = crate::rust_translator::defer::resolve_expr_owned(expr, ctx, scope)?;
            if is_direct_call_ret
                && !ctx.in_predicate.get()
                && ctx.block_ret_capture.borrow().is_none()
                && ctx.try_ret_capture.borrow().is_none()
            {
                if let Some(tail) = v.wb_tail.take() {
                    v.code = tail;
                }
            }
            ctx.lib_ret_wants_value.set(false);
            // Inline arrow predicate block (`arr.some(x => { ...
            // return cond; })`): the block's value is a `bool`, so a
            // bare `return` is the closure's own return — emit the
            // expression untouched. A template-fragment callback
            // (`template.list` / `clearIf`) has the same block shape
            // but its closure returns `String`: a string return value
            // must own itself (`return "".to_string()`), or the
            // generated block fails as E0308 (`&str` vs `String`).
            if ctx.in_predicate.get() {
                return Ok(match v.ty {
                    JsType::Str => format!("    return {}.to_string();\n", v.code),
                    // clippy unused_parens: a self-parenthesized return
                    // value (strict_eq / fold output) passes BARE.
                    _ => format!(
                        "    return {};\n",
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                });
            }
            // N22b: inside a VALUE-PRODUCING map/flatMap block body
            // (`slaves.map(s => { if (..) { return s.phone_pool }
            // return null })`), a `return` yields the ELEMENT — not
            // the closure's own result (a Rust `return` here would
            // jump out of the map closure and skip the element
            // wrapping entirely). Break the capture label with the
            // value normalized per capture kind (`serde_json::Value`
            // for map, owned `String` for template.list); the labeled
            // block is the element expression.
            if let Some(cap) = ctx.block_ret_capture.borrow().clone() {
                let label = cap.label();
                let line = match cap {
                    BlockRetCapture::Value(_) => {
                        let val = match v.ty {
                            JsType::Json => v.code.clone(),
                            _ => v.to_json_value(),
                        };
                        format!("    break '{label} {val};\n")
                    }
                    BlockRetCapture::Str(_) => {
                        // Every break owns into a String — the labeled
                        // block's type. An owned-String expression breaks
                        // bare; anything else (a &str literal, a number)
                        // stringifies at the break.
                        let val = match v.ty {
                            JsType::Str => {
                                let t = v.code.trim();
                                if t.ends_with(".to_string()") || t.starts_with("format!") {
                                    t.to_string()
                                } else {
                                    format!("({}).to_string()", t)
                                }
                            }
                            _ => match v.to_display_string() {
                                Some(s) => format!("({}).to_string()", s),
                                None => v.code.clone(),
                            },
                        };
                        format!("    break '{label} {val};\n")
                    }
                };
                return Ok(line);
            }
            // N11b: inside a try-with-finally whose body returns, the
            // value is captured and the inner label broken so the
            // emitted finalizer still runs before the fn returns.
            if let Some((temp, label)) = ctx
                .try_ret_capture
                .borrow()
                .as_ref()
                .map(|(t, l)| (t.clone(), l.clone()))
            {
                // N48-2c: the same "write-back loads are dead in return
                // position" rule the plain return path applies — the capture
                // temp is delivered by `break`, code after the try never
                // runs, so no later statement can read a restored binding.
                // The ONE remaining observer is a `finally` block (it runs
                // after the break): strip only when none of the enclosing
                // finalizers references any loaded name.
                let mut v = v;
                if v.wb_tail.is_some() && is_direct_call_expr(expr) {
                    let names = v.wb_tail_names.clone();
                    let finallys = ctx.finally_ref_names.borrow();
                    let observable = finallys
                        .iter()
                        .any(|refs| names.iter().any(|n| refs.contains(n)));
                    if !observable {
                        if let Some(tail) = v.wb_tail.take() {
                            v.code = tail;
                        }
                    }
                }
                // N23b: the capture keeps the value's OWN Rust type,
                // per layer — helper/func fns return
                // Result<Value, String> (everything marshals to
                // JSON), the route returns Result<Route, String>
                // (a Route passes through, a helper's JSON Value
                // deserializes into the route struct — the same
                // rule the plain return uses below).
                let (val, ty_decl): (String, &'static str) = if ctx.in_helper.get()
                    || ctx.is_func_entry.get()
                {
                    // Batch3 write-through: the captured return rides the
                    // same `[ret, wb..]` array contract.
                    let wbs = ctx.writeback_suffix.borrow().clone();
                    let base = v.to_json_value();
                    let val = match wbs.filter(|w| !w.is_empty()) {
                        Some(wbs) => {
                            let mut elems = vec![base];
                            elems.extend(wbs.iter().map(|w| format!("{w}.clone()")));
                            format!("serde_json::Value::Array(vec![{}])", elems.join(", "))
                        }
                        None => base,
                    };
                    (val, "serde_json::Value")
                } else {
                    match v.ty {
                        JsType::Struct => (v.code.clone(), "Route"),
                        JsType::Json => {
                            let route = crate::host_table::route_struct_name();
                            (
                                format!(
                                    "serde_json::from_value::<{route}>({}).unwrap_or_else(|_| {route}::new_route(0, None, false))",
                                    v.code
                                ),
                                "Route",
                            )
                        }
                        _ => (v.to_json_value(), "serde_json::Value"),
                    }
                };
                *ctx.try_ret_type.borrow_mut() = Some(ty_decl);
                return Ok(format!(
                    "    let __rv = {val};\n    {temp} = Some(__rv);\n    break '{label} Ok(());\n"
                ));
            }
            // P5a: helper returns Value — wrap any return value into
            // serde_json::Value (Route serializes, scalars via
            // to_json_value, Json passes through).
            if let Some(kind) = ctx.lib_ret.borrow().clone() {
                // N23c: a `return <param>` of a BORROWED (&Value) lib
                // param must clone — the declared return is an owned
                // Value (removeEmpty's `return obj`).
                let v = if v.ty == JsType::Json {
                    let ident = v.code.trim();
                    let borrowed = ctx.lib_borrowed_json.borrow();
                    if borrowed.iter().any(|p| ctx.rust_name(p) == ident) {
                        crate::rust_translator::jsvalue::JsValue::new(
                            format!("({}).clone()", ident),
                            JsType::Json,
                        )
                    } else {
                        v
                    }
                } else {
                    v
                };
                // Lib layer (B1): the Rust signature is the corpus_lib
                // contract, so the value must land in the DECLARED
                // type — a mismatch is a hard failure (the function
                // falls back to its handwritten body).
                let conv = crate::rust_translator::lib_fn::lib_return_expr(&v, kind, ctx)?;
                if ctx.lib_ret_wrapped.get() {
                    Ok(ret_stmt_or_tail(
                        ctx,
                        &crate::rust_translator::expr::ok_or_passthrough(
                            crate::rust_translator::expr::unwrap_outer_parens(&conv),
                            ctx.js_error_channel.get(),
                        ),
                    ))
                } else {
                    Ok(ret_stmt_or_tail(
                        ctx,
                        crate::rust_translator::expr::unwrap_outer_parens(&conv),
                    ))
                }
            } else if ctx.in_helper.get() {
                // Batch3 write-through: while a mutating helper's body is
                // translated, every fn-level return carries the mutated Json
                // params after the JS return value — the call site unwraps
                // `[ret, wb0, wb1, ..]` and assigns the slots back. A bare
                // return (`return;` → Null) wraps the same way.
                let wbs = ctx.writeback_suffix.borrow().clone();
                if let Some(wbs) = wbs.filter(|w| !w.is_empty()) {
                    let bare = match v.ty {
                        JsType::Json => {
                            crate::rust_translator::expr::unwrap_outer_parens(&v.code).to_string()
                        }
                        _ => v.to_json_value(),
                    };
                    let mut elems = vec![bare];
                    elems.extend(wbs.iter().map(|w| format!("{w}.clone()")));
                    return Ok(ret_stmt_or_tail(
                        ctx,
                        &format!("Ok(serde_json::Value::Array(vec![{}]))", elems.join(", ")),
                    ));
                }
                match v.ty {
                    JsType::Json => Ok(ret_stmt_or_tail(
                        ctx,
                        &crate::rust_translator::expr::ok_or_passthrough(
                            crate::rust_translator::expr::unwrap_outer_parens(&v.code),
                            ctx.js_error_channel.get(),
                        ),
                    )),
                    _ => Ok(ret_stmt_or_tail(
                        ctx,
                        &crate::rust_translator::expr::ok_or_passthrough(
                            crate::rust_translator::expr::unwrap_outer_parens(&v.to_json_value()),
                            ctx.js_error_channel.get(),
                        ),
                    )),
                }
            } else if ctx.is_func_entry.get() {
                // func/ entry: the handler returns
                // Result<serde_json::Value, String> — lower ANY
                // value to JSON (Json passes through untouched).
                match v.ty {
                    JsType::Json => Ok(ret_stmt_or_tail(
                        ctx,
                        &crate::rust_translator::expr::ok_or_passthrough(
                            crate::rust_translator::expr::unwrap_outer_parens(&v.code),
                            ctx.js_error_channel.get(),
                        ),
                    )),
                    _ => Ok(ret_stmt_or_tail(
                        ctx,
                        &crate::rust_translator::expr::ok_or_passthrough(
                            crate::rust_translator::expr::unwrap_outer_parens(&v.to_json_value()),
                            ctx.js_error_channel.get(),
                        ),
                    )),
                }
            } else {
                match v.ty {
                    JsType::Struct => Ok(ret_stmt_or_tail(
                        ctx,
                        &crate::rust_translator::expr::ok_or_passthrough(
                            crate::rust_translator::expr::unwrap_outer_parens(&v.code),
                            ctx.js_error_channel.get(),
                        ),
                    )),
                    // Helper result in a return position: the by-name
                    // host.run_fn_dyn dispatcher AND P5a same-tier
                    // direct calls both return a Json Value shaped like
                    // a Route —
                    // deserialize it (fallback route 0 keeps it
                    // compilable when the helper's JSON isn't a
                    // Route shape).
                    JsType::Json => {
                        // Helper result in a return position: the
                        // by-name host.run_fn_dyn dispatcher AND P5a
                        // same-tier direct calls both return a Json
                        // value shaped like the route struct — the
                        // type name comes from `[route_struct] name`.
                        // Deserialize it (fallback route 0 keeps it
                        // compilable when the JSON isn't that shape).
                        let route = crate::host_table::route_struct_name();
                        Ok(ret_stmt_or_tail(
                            ctx,
                            &format!(
                                "Ok(serde_json::from_value::<{route}>({}).unwrap_or_else(|_| {route}::new_route(0, None, false)))",
                                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                            ),
                        ))
                    }
                    _ => Err(TranslateError::unsupported(
                        "return_non_route",
                        format!("returns {}", v.ty.name()),
                    )),
                }
            }
        }
        None => {
            // N22b: bare `return` in a value-producing block comes FIRST
            // (before the in_callback `continue` lowering): here it
            // yields the element JS `undefined` — JSON null (map) or the
            // empty string (template.list string capture).
            if let Some(cap) = ctx.block_ret_capture.borrow().clone() {
                Ok(match cap {
                    BlockRetCapture::Value(label) => {
                        format!("    break '{label} serde_json::Value::Null;\n")
                    }
                    BlockRetCapture::Str(label) => {
                        format!("    break '{label} String::new();\n")
                    }
                })
            // Inside an inlined array callback (forEach etc.) a bare
            // `return` maps to `continue` (skip the current element).
            } else if ctx.in_callback.get() {
                Ok("    continue;\n".to_string())
            } else if ctx.in_predicate.get() {
                // `return;` in a predicate block: JS yields undefined
                // (falsy) — the closure returns false.
                Ok("    return false;\n".to_string())
            } else if let Some((temp, label)) = ctx
                .try_ret_capture
                .borrow()
                .as_ref()
                .map(|(t, l)| (t.clone(), l.clone()))
            {
                // N11b: bare `return` inside a try-with-finally —
                // capture `undefined` and break for the finalizer.
                Ok(format!(
                    "    {temp} = Some(serde_json::Value::Null);\n    break '{label} Ok(());\n"
                ))
            } else if let Some(kind) = ctx.lib_ret.borrow().clone() {
                // `return;` in a lib fn yields the declared type's
                // zero value (JS `undefined` is falsy/empty).
                if ctx.lib_ret_wrapped.get() {
                    Ok(format!("    return Ok({});\n", kind.default_value()))
                } else {
                    Ok(format!("    return {};\n", kind.default_value()))
                }
            } else if ctx.in_helper.get() || ctx.is_func_entry.get() {
                Ok(ret_stmt_or_tail(ctx, "Ok(serde_json::Value::Null)"))
            } else {
                Ok("    return Err(\"bare return\".to_string());\n".to_string())
            }
        }
    }
}

fn translate_break_stmt(
    brk: &BreakStatement<'_>,
    ctx: &RouteCtx,
) -> Result<String, TranslateError> {
    // N22: a labeled `break outFor;` — resolve against the
    // enclosing loops' JS labels and emit the Rust labeled break.
    if let Some(label) = &brk.label {
        let found = ctx.loop_stack.borrow().iter().rev().any(
            |b| matches!(b, Breakable::Loop { js_label: Some(l), .. } if l == label.name.as_str()),
        );
        if !found {
            return Err(TranslateError::unsupported(
                "break_unknown_label",
                format!("break {} with no matching labeled loop", label.name),
            ));
        }
        return Ok(format!("    break '{};\n", label.name));
    }
    match ctx.loop_stack.borrow().last() {
        Some(Breakable::Loop {
            break_label: Some(label),
            ..
        }) => Ok(format!("    break '{};\n", label)),
        Some(Breakable::Loop {
            break_label: None,
            rust_label,
            ..
        }) => match rust_label {
            // N24: inside a try the bare break cannot diverge through
            // the try's labeled block — name the loop label.
            Some(l) => Ok(format!("    break '{};\n", l)),
            None => Ok("    break;\n".to_string()),
        },
        // `break` inside a switch binds to the switch itself. The
        // switch wraps its Rust `match` / if-chain in a labeled
        // block, so a nested break exits the switch directly
        // (N21, routes/整单作废 `case 13: if(..){ outbound = 4;
        // break }`). Case-level breaks at the top of a case body
        // are still skipped by translate_switch (arm end == exit).
        Some(Breakable::Switch { switch_label }) => Ok(format!("    break '{};\n", switch_label)),
        None => Err(TranslateError::unsupported(
            "break_outside_loop",
            "break with no enclosing loop",
        )),
    }
}

fn translate_continue_stmt(
    cont: &ContinueStatement<'_>,
    ctx: &RouteCtx,
) -> Result<String, TranslateError> {
    // N22: a labeled `continue outFor;` — Rust labeled continue
    // targets the labeled enclosing loop from any nesting depth,
    // skipping the inner loops' update expressions: exactly the JS
    // semantics (remind_task basicJudgment).
    if let Some(label) = &cont.label {
        let found = ctx.loop_stack.borrow().iter().rev().any(
            |b| matches!(b, Breakable::Loop { js_label: Some(l), .. } if l == label.name.as_str()),
        );
        if !found {
            return Err(TranslateError::unsupported(
                "continue_unknown_label",
                format!("continue {} with no matching labeled loop", label.name),
            ));
        }
        return Ok(format!("    continue '{};\n", label.name));
    }
    match ctx
        .loop_stack
        .borrow()
        .iter()
        .rev()
        .find(|b| matches!(b, Breakable::Loop { .. }))
    {
        Some(Breakable::Loop {
            continue_label: Some(label),
            ..
        }) => {
            ctx.continue_labels.borrow_mut().insert(label.clone());
            Ok(format!("    break '{};\n", label))
        }
        _ => {
            // N24: a bare continue cannot diverge through the try's
            // labeled block — carry the loop's Rust label when the
            // loop carries one.
            let labeled = ctx.loop_stack.borrow().iter().rev().find_map(|b| match b {
                Breakable::Loop { rust_label, .. } => rust_label.clone(),
                _ => None,
            });
            match labeled {
                Some(l) => Ok(format!("    continue '{};\n", l)),
                None => Ok("    continue;\n".to_string()),
            }
        }
    }
}

/// L1: `throw <expr>` — every translated fn returns `Result<_, String>`, so
/// a throw lowers to `return Err(text)` — or, inside a try block, to
/// `break '<try_label> Err(text)` so the catch intercepts it (the labeled
/// block doubles as the try boundary; JS throw unwinding maps 1:1 to a
/// labeled break that exits intervening loops/blocks).
///
/// Payload text conventions (the Err channel is a String; the catch side
/// parses it back into a `serde_json::Value`):
/// - string throw (`throw 'msg'`): the raw text passes through. Raw text is
///   usually not valid JSON, so the catch side's `from_str` fails and binds
///   `Value::String` — a `typeof e === "string"` guard upstream sees a
///   string, matching JS.
/// - rethrow of the catch binding (`throw e`, Value): serialized as JSON
///   text — the enclosing catch parses it back into the same Value.
pub(super) fn translate_throw(
    ts: &ThrowStatement<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<String, TranslateError> {
    // C3: the payload's error-channel variant mapping source (every throw
    // today collapses to Message; the variant split rides this emission).
    crate::rule_hits::hit("C3");
    let v = translate_expr(&ts.argument, ctx, scope)?;
    let payload = match v.ty {
        JsType::Str | JsType::Json => format!("{}.to_string()", v.code),
        _ => format!("serde_json::to_string(&{}).unwrap_or_default()", v.code),
    };
    // M3: on the JsError channel every direct `Err(..)` producer wraps its
    // payload — `JsError::from(<String expr>)` reduces to `Message(..)`
    // today and leaves the future variant mapping (business/rethrow/host)
    // one template edit away. On the legacy String channel the wrap is
    // omitted so the output stays byte-identical.
    let payload = if ctx.js_error_channel.get() {
        format!("js2rust_bridge::JsError::from({payload})")
    } else {
        payload
    };
    // N24: capture-mode map/flatMap callback throw (routes/118). Priority:
    // a try INSIDE the callback (pushed after the callback's entry depth)
    // intercepts first — the labeled-block break crosses no closure
    // boundary. Otherwise the throw writes the map err local and breaks the
    // element block (yields Null); the map expression wrapper (see
    // `translate_json_arr_map`) turns a set err into `Err(..)` at the call
    // site. Outside any map callback the historical try-label/return arms
    // apply.
    let map_ctx = ctx.map_err_ctx.borrow().clone();
    let inner_try = map_ctx
        .as_ref()
        .is_some_and(|(_, _, depth)| ctx.try_labels.borrow().len() > *depth);
    let emit = if inner_try {
        let label = ctx.try_labels.borrow().last().cloned().unwrap_or_default();
        format!("break '{} Err({})", label, payload)
    } else if let Some((err, blk, _)) = map_ctx {
        ctx.map_err_written.borrow_mut().insert(err.clone());
        // NOTE: no `*` deref — inside the callback closure the captured
        // name IS the variable; `*err` would try to deref the
        // `Option<String>` itself (E0614).
        format!(
            // NOTE: no trailing `;` — the statement wrapper below adds it
            // (a `;;` was clippy redundant_semicolons on the generated
            // output).
            "{} = Some({}); break '{} serde_json::Value::Null",
            err, payload, blk
        )
    } else {
        match ctx.try_labels.borrow().last().cloned() {
            Some(label) => format!("break '{} Err({})", label, payload),
            None => {
                // B5b tail form: a fn-LEVEL throw that is the body's last
                // statement lowers to the `Err(..)` TAIL EXPRESSION (the
                // `return` keyword AND the trailing `;` drop — clippy
                // needless_return on the output). A throw lower in the body
                // keeps `return Err(..);`.
                if ctx.tail_expr_ret.get() {
                    format!("Err({})", payload)
                } else {
                    // NOTE: no trailing `;` — the statement wrapper below
                    // adds it.
                    format!("return Err({})", payload)
                }
            }
        }
    };
    // A tail-position throw is a value expression (no statement `;`); any
    // other throw is a statement and keeps its semicolon.
    Ok(if ctx.tail_expr_ret.get() {
        format!("    {}\n", emit)
    } else {
        format!("    {};\n", emit)
    })
}

/// L1: `try A catch (e) B` — labeled-block interception.
///
/// ```text
/// let __try_N: Result<(), String> = '__try_N: {
///     <A — return/break/continue keep their fn-level semantics>
///     Ok(())
/// };
/// if let Err(__e_N) = __try_N {
///     let e: serde_json::Value = from_str(&__e_N).unwrap_or(Value::String(__e_N));
///     <B — `e` is a JsonValue local; .message follows the Json member path>
/// }
/// ```
///
/// - `throw` inside A becomes `break '__try_N Err(..)` (see translate_throw);
///   a throw from the catch body B propagates out (`return Err`, the label
///   stack is already popped) — matching JS.
/// - Fallible call sites inside A convert `?` to the same break (see
///   `expr::fallible_call`): host-call errors are wrapped as
///   `{"message": ...}` JSON text (models a JS Error object); helper
///   business errors pass through raw.
/// - `finally` is lowered by `translate_try_finally` (see there).
pub(super) fn translate_try(
    ts: &TryStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    if let Some(finalizer) = ts.finalizer.as_deref() {
        return translate_try_finally(ts, finalizer, ctx, scope, fields_literal);
    }
    let n = ctx.try_counter.get();
    ctx.try_counter.set(n + 1);
    let label = format!("__try_{}", n);

    ctx.try_labels.borrow_mut().push(label.clone());
    scope.push();
    let mut body = String::new();
    for s in &ts.block.body {
        let inner = translate_stmt(s, ctx, scope, fields_literal)?;
        for line in inner.lines() {
            body.push_str("    ");
            body.push_str(line);
            body.push('\n');
        }
    }
    scope.pop();
    ctx.try_labels.borrow_mut().pop();

    // N48 tail-c exploration (REVERTED): emitting the bare body when the
    // try ends in an unconditional return (catch unreachable) merely moves
    // the unreachable-statement lint onto the statements AFTER the try
    // (`unreachable expression` at the return — the fn tail still emits
    // for a non-trailing try). The dead code after a diverging try is a
    // JS-AST-level property only the tail emitters can act on, and only
    // for the TRAILING-try shape (lib_fn/program three-state tails). The
    // shell + catch emission stays as-is.

    let mut out = String::new();
    out.push_str(&format!(
        "    let __try_{n}: Result<(), {}> = '{label}: {{\n",
        try_err_ty(ctx)
    ));
    out.push_str(&body);
    // B5 pass 2: a try body that cannot complete normally (trailing
    // return / throw) needs no value tail — the block's last statement
    // is diverging (or a break-with-value into this very label), so an
    // `Ok(())` after it would be an unreachable expression.
    if crate::rust_translator::stmt::body_never_falls_through(&ts.block.body) {
        out.push_str("    };\n");
    } else {
        out.push_str("        Ok(())\n    };\n");
    }

    let Some(handler) = ts.handler.as_deref() else {
        return Ok(out);
    };
    let has_param = handler.param.is_some();
    if has_param {
        out.push_str(&format!("    if let Err(__e_{n}) = __try_{n} {{\n"));
    } else {
        // N48 tail-c: a parameter-less catch matches NOTHING from the Err —
        // `if let Err(_) = Result` trips clippy redundant_pattern_matching;
        // `is_err()` answers identically (sync.rs).
        out.push_str(&format!("    if __try_{n}.is_err() {{\n"));
    }
    scope.push();
    if let Some(param) = &handler.param {
        let js_name = match &param.pattern {
            BindingPattern::BindingIdentifier(id) => id.name.to_string(),
            _ => {
                return Err(TranslateError::unsupported(
                    "catch_param_pattern",
                    stmt_snippet(
                        ctx.source,
                        param.span.start,
                        param.span.source_text(ctx.source),
                    ),
                ));
            }
        };
        let rust_name = catch_param_rust_name(&js_name, &handler.body.body, ctx);
        // M3: on the JsError channel the caught value is an enum — Display
        // renders `Message` bare (every production site emits Message
        // today), so the JSON-or-string guard keeps the exact old
        // semantics: a host-error JSON parses to an object, a business
        // string falls back to `Value::String`.
        let caught = if ctx.js_error_channel.get() {
            format!("__e_{n}.to_string()")
        } else {
            format!("__e_{n}")
        };
        out.push_str(&format!(
            "        let {rust_name}: serde_json::Value = serde_json::from_str(&{caught})\n"
        ));
        out.push_str(&format!(
            "            .unwrap_or(serde_json::Value::String({caught}));\n"
        ));
        scope.declare(&js_name, VarKind::JsonValue);
    }
    for s in &handler.body.body {
        let inner = translate_stmt(s, ctx, scope, fields_literal)?;
        for line in inner.lines() {
            out.push_str("    ");
            out.push_str(line);
            out.push('\n');
        }
    }
    scope.pop();
    out.push_str("    }\n");
    Ok(out)
}

/// The Rust spelling for a catch binding: the shared `rust_name` (keyword
/// escaping), underscored when the catch body never reads it — JS declares
/// `catch (e)` idiomatically and often ignores it (rustc
/// unused_variables). The body visitor over-references nested scopes (a
/// nested fn's own `e` counts) — the false-"used" direction is safe: the
/// plain name stays and only the warning remains.
fn catch_param_rust_name(js_name: &str, handler_body: &[Statement<'_>], ctx: &RouteCtx) -> String {
    let rust_name = ctx.rust_name(js_name);
    use oxc::ast_visit::Visit as _;
    struct ReadScan<'n> {
        name: &'n str,
        found: bool,
    }
    impl<'a, 'n> oxc::ast_visit::Visit<'a> for ReadScan<'n> {
        fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
            if it.name.as_str() == self.name {
                self.found = true;
            }
        }
    }
    let mut scan = ReadScan {
        name: js_name,
        found: false,
    };
    for s in handler_body {
        scan.visit_statement(s);
    }
    if scan.found {
        rust_name
    } else {
        format!("_{rust_name}")
    }
}

/// `try A catch (e) B finally C` — the finalizer always runs, so the result of
/// the try/catch part is materialised in an outer labeled block and `C` is
/// emitted once, after it, before the pending error is propagated:
///
/// ```text
/// let __res_0: Result<(), String> = '__fin_0: {
///     let __try_0: Result<(), String> = '__try_0: {
///         <A>
///         Ok(())
///     };
///     match __try_0 {
///         Ok(()) => Ok(()),
///         Err(__e_0) => {
///             let e: serde_json::Value = ...;
///             <B — `throw` breaks '__fin_0, so C still runs>
///             Ok(())
///         }
///     }
/// };
/// <C — a `throw`/`?` here returns directly, replacing the pending error>
/// __res_0?;
/// ```
///
/// Without a `catch` clause `A` breaks `__fin_0` directly (no inner label) and
/// the `match` is skipped, so the error is carried to `C` and then returned.
///
/// `return` / escaping `break` / `continue` inside `A` or `B` would bypass `C`
/// under this lowering (the finalizer is a following statement, not an unwind
/// action), so those shapes are rejected instead of silently mis-lowered.
/// Escape classification for a try-with-finally body: `(returns, others)`.
/// `returns` — plain `return` statements (can be captured, see
/// `try_ret_capture`); `others` — escapes that would skip the emitted
/// finalizer in a way the capture cannot fix (unlabeled break/continue).
pub(super) fn try_body_escape_kind(stmts: &[Statement<'_>]) -> (bool, bool) {
    use oxc::ast_visit::{Visit, walk};

    struct EscapeScan {
        loop_depth: usize,
        ret: bool,
        other: bool,
    }
    impl<'a> Visit<'a> for EscapeScan {
        fn visit_function(&mut self, _it: &Function<'a>, _flags: oxc::syntax::scope::ScopeFlags) {}
        fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'a>) {}
        fn visit_class(&mut self, _it: &Class<'a>) {}
        fn visit_return_statement(&mut self, _it: &ReturnStatement<'a>) {
            self.ret = true;
        }
        fn visit_break_statement(&mut self, it: &BreakStatement<'a>) {
            if self.loop_depth == 0 || it.label.is_some() {
                self.other = true;
            }
        }
        fn visit_continue_statement(&mut self, it: &ContinueStatement<'a>) {
            if self.loop_depth == 0 || it.label.is_some() {
                self.other = true;
            }
        }
        fn visit_for_statement(&mut self, it: &oxc::ast::ast::ForStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_for_statement(self, it);
            self.loop_depth -= 1;
        }
        fn visit_for_in_statement(&mut self, it: &oxc::ast::ast::ForInStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_for_in_statement(self, it);
            self.loop_depth -= 1;
        }
        fn visit_for_of_statement(&mut self, it: &oxc::ast::ast::ForOfStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_for_of_statement(self, it);
            self.loop_depth -= 1;
        }
        fn visit_while_statement(&mut self, it: &oxc::ast::ast::WhileStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_while_statement(self, it);
            self.loop_depth -= 1;
        }
        fn visit_do_while_statement(&mut self, it: &oxc::ast::ast::DoWhileStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_do_while_statement(self, it);
            self.loop_depth -= 1;
        }
        fn visit_switch_statement(&mut self, it: &oxc::ast::ast::SwitchStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_switch_statement(self, it);
            self.loop_depth -= 1;
        }
    }
    let mut s = EscapeScan {
        loop_depth: 0,
        ret: false,
        other: false,
    };
    for stmt in stmts {
        s.visit_statement(stmt);
    }
    (s.ret, s.other)
}

/// Is the expression (optionally parenthesized / preceded by ONE `await`) a
/// bare call? The write-back load-strip (`wb_tail`) only applies when the
/// whole value of the position IS the call block — a call nested in a larger
/// expression keeps its loads (the enclosing expression may read them).
fn is_direct_call_expr(expr: &Expression<'_>) -> bool {
    let mut cur: &Expression = expr;
    let mut awaited = false;
    loop {
        match cur {
            Expression::ParenthesizedExpression(p) => cur = &p.expression,
            Expression::AwaitExpression(a) if !awaited => {
                awaited = true;
                cur = &a.argument;
            }
            Expression::CallExpression(_) => break true,
            _ => break false,
        }
    }
}

pub(super) fn translate_try_finally(
    ts: &TryStatement<'_>,
    finalizer: &BlockStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    // N11b: a try body whose ONLY escapes are plain `return` statements can
    // still lower with the finalizer running first — capture the return
    // value in a temp, `break` the inner label, and deliver it AFTER the
    // finalizer and the pending-error propagation (create_zdOrder:
    // `try { return await createOrder() } catch (e) { ... } finally { ... }`).
    let (ret_returns, ret_others) = try_body_escape_kind(&ts.block.body);
    // N23f: the catch body may return too (routes/38质检预占:
    // `catch (e) { if (typeof e === 'string') { return newMsg(e); } }`).
    // Plain returns from the catch body lower with the SAME capture temp —
    // the two paths are mutually exclusive, and the emitted finalizer still
    // runs before the pending return completes. Escapes that would skip the
    // finalizer any other way (unlabeled break/continue) stay rejected.
    let catch_shape = ts
        .handler
        .as_deref()
        .map(|h| try_body_escape_kind(&h.body.body));
    let (catch_returns, catch_others) = catch_shape.unwrap_or((false, false));
    let ret_capture = (ret_returns || catch_returns)
        && !ret_others
        && !catch_others
        && ctx.lib_ret.borrow().clone().is_none();
    if ret_others || catch_others {
        return Err(TranslateError::unsupported(
            "try_finally_early_exit",
            stmt_snippet(ctx.source, ts.span.start, ts.span.source_text(ctx.source)),
        ));
    }
    if let Some(handler) = ts.handler.as_deref() {
        if try_body_escapes(&handler.body.body) && !catch_returns {
            return Err(TranslateError::unsupported(
                "try_finally_early_exit",
                stmt_snippet(ctx.source, handler.body.span.start, "catch body"),
            ));
        }
    }
    if try_body_escapes(&finalizer.body) {
        return Err(TranslateError::unsupported(
            "finally_early_exit",
            stmt_snippet(ctx.source, finalizer.span.start, "finally body"),
        ));
    }

    let n = ctx.try_counter.get();
    ctx.try_counter.set(n + 1);
    let inner = format!("__try_{}", n);
    let outer = format!("__fin_{}", n);
    let has_handler = ts.handler.is_some();

    // --- try body ---
    // With a catch clause the throw/`?` target is the inner label (the error
    // then flows into the match); without one it goes straight to the outer
    // label so the finalizer still sees it.
    let body_label = if has_handler { &inner } else { &outer };
    let body_indent = if has_handler {
        "            "
    } else {
        "        "
    };
    ctx.try_labels.borrow_mut().push(body_label.clone());
    let ret_temp = format!("__finret_{}", n);
    if ret_capture {
        *ctx.try_ret_capture.borrow_mut() = Some((ret_temp.clone(), body_label.clone()));
        // N23b: reset the capture type — the body translation records it.
        *ctx.try_ret_type.borrow_mut() = None;
    }
    scope.push();
    // N48-2c: the finalizer still runs after a captured `return` breaks the
    // try body — its identifier reads are the ONLY things that can observe a
    // write-back restored during the body, so the return-site strip consults
    // this set (outermost first, nested try-finallys stack up).
    ctx.finally_ref_names.borrow_mut().push(
        crate::rust_translator::stmt::scan_ident_ref_spans(&finalizer.body)
            .into_keys()
            .collect(),
    );
    let mut body = String::new();
    for s in &ts.block.body {
        let inner_code = translate_stmt(s, ctx, scope, fields_literal)?;
        for line in inner_code.lines() {
            body.push_str(body_indent);
            body.push_str(line);
            body.push('\n');
        }
    }
    ctx.finally_ref_names.borrow_mut().pop();
    scope.pop();
    if ret_capture {
        *ctx.try_ret_capture.borrow_mut() = None;
    }
    ctx.try_labels.borrow_mut().pop();

    let mut out = String::new();
    if ret_capture {
        // N23b: the temp keeps the captured value's own Rust type (a Route
        // return cannot land in an Option<Value>) — recorded while the body
        // translated; defaults to the historical JSON shape.
        let ret_ty = ctx.try_ret_type.borrow().unwrap_or("serde_json::Value");
        out.push_str(&format!(
            "    let mut {ret_temp}: Option<{ret_ty}> = None;\n"
        ));
    }
    out.push_str(&format!(
        "    let __res_{n}: Result<(), {}> = '{outer}: {{\n",
        try_err_ty(ctx)
    ));
    if has_handler {
        out.push_str(&format!(
            "        let {inner}: Result<(), {}> = '{inner}: {{\n",
            try_err_ty(ctx)
        ));
    }
    out.push_str(&body);
    // B5 pass 2: same rule as the plain try — the labeled block needs
    // a value tail only when the JS body can complete normally.
    let try_terminal = crate::rust_translator::stmt::body_never_falls_through(&ts.block.body);
    if !try_terminal {
        out.push_str(&format!("{body_indent}Ok(())\n"));
    }
    if has_handler {
        out.push_str("        };\n");
    }

    // --- catch body ---
    if let Some(handler) = ts.handler.as_deref() {
        out.push_str(&format!("        match {inner} {{\n"));
        out.push_str("            Ok(()) => Ok(()),\n");
        if handler.param.is_some() {
            out.push_str(&format!("            Err(__e_{n}) => {{\n"));
        } else {
            out.push_str("            Err(_) => {\n");
        }
        ctx.try_labels.borrow_mut().push(outer.clone());
        // N23f: catch-body `return`s capture into the same temp — breaking
        // the outer label clears the pending error (JS: the return replaces
        // it) and the value delivers after the finalizer.
        if catch_returns {
            *ctx.try_ret_capture.borrow_mut() = Some((ret_temp.clone(), outer.clone()));
        }
        scope.push();
        if let Some(param) = &handler.param {
            let js_name = match &param.pattern {
                BindingPattern::BindingIdentifier(id) => id.name.to_string(),
                _ => {
                    return Err(TranslateError::unsupported(
                        "catch_param_pattern",
                        stmt_snippet(
                            ctx.source,
                            param.span.start,
                            param.span.source_text(ctx.source),
                        ),
                    ));
                }
            };
            let rust_name = catch_param_rust_name(&js_name, &handler.body.body, ctx);
            // M3: same JsError catch-binding rule as the plain try path —
            // Display of `Message` is the bare payload, so the guard keeps
            // the old JSON-or-string semantics. The cloned tail only exists
            // on the String channel (`to_string()` already owns on JsError).
            let (caught, cloned) = if ctx.js_error_channel.get() {
                (format!("__e_{n}.to_string()"), String::new())
            } else {
                (format!("__e_{n}"), ".clone()".to_string())
            };
            out.push_str(&format!(
                "                let {rust_name}: serde_json::Value = serde_json::from_str(&{caught})\n"
            ));
            out.push_str(&format!(
                "                    .unwrap_or(serde_json::Value::String({caught}{cloned}));\n"
            ));
            scope.declare(&js_name, VarKind::JsonValue);
        }
        for s in &handler.body.body {
            let inner_code = translate_stmt(s, ctx, scope, fields_literal)?;
            for line in inner_code.lines() {
                out.push_str("                ");
                out.push_str(line);
                out.push('\n');
            }
        }
        scope.pop();
        if catch_returns {
            *ctx.try_ret_capture.borrow_mut() = None;
        }
        ctx.try_labels.borrow_mut().pop();
        // B5 pass 2: a catch body that cannot complete normally needs
        // no arm value tail (same rule as the try body above).
        if !crate::rust_translator::stmt::body_never_falls_through(&handler.body.body) {
            out.push_str("                Ok(())\n");
        }
        out.push_str("            }\n");
        out.push_str("        }\n");
    }
    out.push_str("    };\n");

    // --- finally body ---
    // No label on the stack: a throw here returns immediately, which replaces
    // the pending error exactly like JS.
    scope.push();
    for s in &finalizer.body {
        let inner_code = translate_stmt(s, ctx, scope, fields_literal)?;
        out.push_str(&inner_code);
        if !inner_code.ends_with('\n') {
            out.push('\n');
        }
    }
    scope.pop();

    // Both the catch and the no-catch shapes carry the pending error here.
    // `?` is the clippy-preferred spelling of the if-let-rethrow pair
    // (question_mark) and expands to exactly the same rethrow: the fn's
    // error type IS String (every `return Err(__e_n)` site proves it).
    out.push_str(&format!("    __res_{n}?;\n"));
    // N11b: a captured `return <expr>` from the try body delivers AFTER the
    // finalizer (JS runs the finalizer, then the pending return completes).
    if ret_capture {
        out.push_str(&format!(
            "    if let Some(__finret_v_{n}) = {ret_temp} {{\n        return Ok(__finret_v_{n});\n    }}\n"
        ));
    }
    Ok(out)
}

/// Does this statement list leave the enclosing block through a `return`, or
/// through a `break`/`continue` that has no loop of its own inside `stmts`?
///
/// `try { } finally { }` lowering emits the finalizer as a following
/// statement, so such an exit skips it; callers reject the shape rather than
/// mis-lower it. Nested functions are separate scopes and are not descended
/// into (their `return` binds elsewhere).
pub(super) fn try_body_escapes(stmts: &[Statement<'_>]) -> bool {
    use oxc::ast_visit::{Visit, walk};

    struct EscapeScan {
        loop_depth: usize,
        found: bool,
    }
    impl<'a> Visit<'a> for EscapeScan {
        fn visit_function(&mut self, _it: &Function<'a>, _flags: oxc::syntax::scope::ScopeFlags) {}
        fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'a>) {}
        fn visit_class(&mut self, _it: &Class<'a>) {}
        fn visit_return_statement(&mut self, _it: &ReturnStatement<'a>) {
            self.found = true;
        }
        fn visit_break_statement(&mut self, it: &BreakStatement<'a>) {
            if self.loop_depth == 0 || it.label.is_some() {
                self.found = true;
            }
        }
        fn visit_continue_statement(&mut self, it: &ContinueStatement<'a>) {
            if self.loop_depth == 0 || it.label.is_some() {
                self.found = true;
            }
        }
        fn visit_for_statement(&mut self, it: &ForStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_for_statement(self, it);
            self.loop_depth -= 1;
        }
        fn visit_for_in_statement(&mut self, it: &ForInStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_for_in_statement(self, it);
            self.loop_depth -= 1;
        }
        fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_for_of_statement(self, it);
            self.loop_depth -= 1;
        }
        fn visit_while_statement(&mut self, it: &WhileStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_while_statement(self, it);
            self.loop_depth -= 1;
        }
        fn visit_do_while_statement(&mut self, it: &DoWhileStatement<'a>) {
            self.loop_depth += 1;
            walk::walk_do_while_statement(self, it);
            self.loop_depth -= 1;
        }
    }

    let mut scan = EscapeScan {
        loop_depth: 0,
        found: false,
    };
    for stmt in stmts {
        scan.visit_statement(stmt);
        if scan.found {
            return true;
        }
    }
    false
}

pub(super) fn stmt_variant(stmt: &Statement) -> &'static str {
    match stmt {
        Statement::FunctionDeclaration(_) => "function_decl",
        Statement::ClassDeclaration(_) => "class_decl",
        Statement::ImportDeclaration(_) => "import",
        Statement::ExportNamedDeclaration(_) => "export",
        Statement::ExportDefaultDeclaration(_) => "export_default",
        Statement::ExportAllDeclaration(_) => "export_all",
        _ => "other",
    }
}

/// True when a translated Str expression is a Rust `&'static str` literal
/// (quoted `"..."` or raw `r#"..."#`) rather than an owned-String expression
/// (`format!` / `.to_string()` / method chain).  Binding a &str into a
/// `String` local requires `.to_string()`.
pub(super) fn is_rust_str_literal(code: &str) -> bool {
    let t = code.trim();
    (t.starts_with('"') && t.ends_with('"') && t.len() >= 2 && !t[1..t.len() - 1].is_empty())
        || (t.starts_with("r#\"") && t.ends_with("\"#") && t.len() >= 4)
        || t == "\"\""
}

/// True when a translated code fragment is exactly one Rust identifier
/// (possibly `r#`-escaped) — a bare local read that an assignment would MOVE.
pub(super) fn is_bare_identifier(code: &str) -> bool {
    let t = code.trim();
    let t = t.strip_prefix("r#").unwrap_or(t);
    !t.is_empty()
        && t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && !t.bytes().next().unwrap_or(b'0').is_ascii_digit()
}

/// Is this expression the `true` literal? Only the `switch (true)` idiom
/// needs to know: it changes the whole lowering from `match` to an if chain.
pub(super) fn is_true_literal(expr: &Expression<'_>) -> bool {
    matches!(expr, Expression::BooleanLiteral(lit) if lit.value)
}

// ============================================================================
// If / else-if chains
// ============================================================================

/// B6b: the single meaningful statement of `body` when it is an
/// else-LESS if (the collapsible-if inner shape). A body with any other
/// statement count / shape yields None (no fold).
fn single_else_less_if<'a>(body: &'a Statement<'a>) -> Option<&'a IfStatement<'a>> {
    let stmt: &Statement<'_> = match body {
        Statement::BlockStatement(b) => {
            let mut it = b
                .body
                .iter()
                .filter(|s| !matches!(s, Statement::EmptyStatement(_)));
            let first = it.next()?;
            if it.next().is_some() {
                return None;
            }
            first
        }
        other => other,
    };
    match stmt {
        Statement::IfStatement(inner) if inner.alternate.is_none() => Some(inner),
        _ => None,
    }
}

pub(super) fn translate_if(
    if_stmt: &IfStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
    allow_hoist: bool,
) -> Result<String, TranslateError> {
    // P1.6 boundary hook #5 (`if` test, incl. every `else if` via recursion):
    // the corpus's remaining dynamic-key chains sit in condition position
    // (`!order?.[business_number]`), which no earlier hook covered. L1 first;
    // the L2 retry flips `ctx.l2` so the KeyDyn relaxation inside the chain
    // walker sees it — the *whole* condition subtree is retried, which is
    // exactly the "largest opaque subtree" contract.
    let cond = crate::rust_translator::defer::resolve_expr_owned(&if_stmt.test, ctx, scope)?;
    let cond_raw = cond.truthy();
    let mut cond_code = crate::rust_translator::expr::unwrap_outer_parens(&cond_raw).to_string();

    // B6b (collapsible if): `if (A) { if (B) { .. } }` — an else-LESS
    // outer whose body is a single else-less if — collapses to
    // `if A && B { .. }`. The JS nesting and the conjunction evaluate
    // identically (`&&` is short-circuit: B is only evaluated when A
    // held), so the fold is behaviour-equivalent; it drops clippy
    // collapsible_if on the emitted code (the corpus authors write the
    // nested form for readability — func/control_address_gps L?).
    // Loop to a fixpoint: a chain of nested else-less ifs folds in one
    // pass (`A && B && C`). Outer chains WITH an else (incl. the
    // arm-value tail chains) never enter this path.
    let mut body_stmt: &Statement = &if_stmt.consequent;
    if if_stmt.alternate.is_none() {
        while let Some(inner) = single_else_less_if(body_stmt) {
            let inner_cond =
                crate::rust_translator::defer::resolve_expr_owned(&inner.test, ctx, scope)?;
            let inner_raw = inner_cond.truthy();
            let inner_code = crate::rust_translator::expr::unwrap_outer_parens(&inner_raw);
            cond_code = crate::rust_translator::expr::and_join_conditions(&cond_code, inner_code);
            body_stmt = &inner.consequent;
        }
    }

    // B6c (identical arms): absorb CONSECUTIVE else-if arms whose body
    // text equals ours — `if A { X } else if B { X }` lowers to
    // `if A || B { X }` (clippy if_same_then_else on the emitted chain).
    // The disjunction preserves the evaluation order (A strictly before
    // B) and the short-circuit skip of B when A held, so the fold is
    // behaviour-equivalent. Loop to a fixpoint for longer runs; the
    // REMAINING alternate (first non-identical arm, a final else, or
    // none) still emits after us. Text-level body comparison: the
    // corpus bodies are literally repeated source text.
    let mut chain_alt: Option<&Statement> = if_stmt.alternate.as_ref();
    while let Some(Statement::IfStatement(nested)) = chain_alt {
        let ours = body_stmt.span().source_text(ctx.source);
        let theirs = nested.consequent.span().source_text(ctx.source);
        if ours != theirs {
            break;
        }
        let nc = crate::rust_translator::defer::resolve_expr_owned(&nested.test, ctx, scope)?;
        let nc_raw = nc.truthy();
        let nc_code = crate::rust_translator::expr::unwrap_outer_parens(&nc_raw);
        cond_code = format!("{cond_code} || {nc_code}");
        chain_alt = nested.alternate.as_ref();
    }

    let mut out = String::new();
    // clippy blocks_in_conditions: an .await-carrying Json comparison
    // evaluates ONCE through a `{ let __cmp = ..; .. }` block (binary.rs).
    // In an `if` condition that block is flagged; hoist it to a `let`
    // binding right before the `if`. The hoist is semantics-preserving:
    // the condition of an `if` is evaluated exactly once, at this point
    // (no loop re-evaluation, no `&&` short-circuit left — the B6b/B6c
    // conjunction folds above already happened, and any folded `A &&`
    // prefix keeps the block from being the leading text so it stays
    // inline). Loop conditions never carry `.await`, so only `if` needs
    // this. else-if chains JOIN at `} else ` — a `let` statement there is
    // a syntax error, so the joining position passes allow_hoist=false and
    // keeps the block condition inline (one residual lint per chain).
    // N48b': the same hoist covers the paren-wrapped block-call form
    // `({ let .. .. }.is_some())` — the find/some lowering wrapped in a
    // truthiness probe (create_workbench531 queryHouse). It previously
    // slipped through BOTH gates: unwrap_outer_parens keeps the layer for
    // a `{`-leading body, and the bare-block check above requires a
    // literal `{ let ` start, so the parens survived into the emitted
    // condition (clippy unnecessary_parens around `if` condition).
    let bare_block = cond_code.starts_with("{ let ") && cond_code.ends_with('}');
    let paren_block = cond_code.starts_with("({") && cond_code.ends_with("})");
    if allow_hoist && (bare_block || paren_block) {
        let n = ctx.loop_counter.get();
        ctx.loop_counter.set(n + 1);
        let name = format!("__cond_{}", n);
        out.push_str(&format!("    let {}: bool = {};\n", name, cond_code));
        cond_code = name;
    }
    out.push_str(&format!("    if {} {{\n", cond_code));

    // B5 pass 2b (arm value formation): when this if CHAIN is the fn's
    // tail statement and every arm ends in a return, the whole chain
    // lowers to a tail expression — each arm's trailing `return X`
    // becomes the arm value `X` (translate_tail_arm). Otherwise the
    // flag is OFF while translating the arms: an else-less if or a
    // throw-ending arm cannot be an expression, so an arm-intermediate
    // `return` must keep its keyword (E0308 otherwise).
    let arm_value =
        ctx.tail_expr_ret.get() && crate::rust_translator::stmt::every_arm_ends_in_return(if_stmt);

    scope.push();
    let cons_code = if arm_value {
        translate_tail_arm(body_stmt, ctx, scope, fields_literal)?
    } else {
        let saved = ctx.tail_expr_ret.replace(false);
        let r = translate_stmt_body(body_stmt, ctx, scope, fields_literal);
        ctx.tail_expr_ret.set(saved);
        r?
    };
    out.push_str(&cons_code);
    scope.pop();
    out.push_str("    }\n");

    // chain_alt: the ORIGINAL alternate minus the absorbed identical
    // arms (B6c) — same emission as before for everything left.
    if let Some(alt) = chain_alt {
        match alt {
            Statement::IfStatement(nested) => {
                // else-if chain
                let nested_code = {
                    let mut wrapper = String::new();
                    scope.push();
                    // With arm_value the chain qualifies at every depth
                    // (the predicate recurses) — keep the flag ON so the
                    // nested chain value-forms its own arms; the nested
                    // translate_if re-checks its own predicate. Otherwise
                    // the arms translate with the flag OFF — restore the
                    // caller's value afterwards (NEVER hardcode `true`:
                    // an ordinary non-tail else-if would leak tail mode
                    // into everything translated later).
                    let saved_flag = ctx.tail_expr_ret.get();
                    if !arm_value {
                        ctx.tail_expr_ret.set(false);
                    }
                    let inner = translate_if_nested(nested, ctx, scope, fields_literal);
                    ctx.tail_expr_ret.set(saved_flag);
                    scope.pop();
                    let inner = inner?;
                    // strip the leading 4 spaces of translate_if output for `} else ` joining
                    for line in inner.lines() {
                        let trimmed = line.strip_prefix("    ").unwrap_or(line);
                        wrapper.push_str("    ");
                        wrapper.push_str(trimmed);
                        wrapper.push('\n');
                    }
                    wrapper
                };
                // Replace the trailing "    }\n" of the if-block with "} else {chain}"
                if out.ends_with("    }\n") {
                    out.truncate(out.len() - 5);
                    out.push_str("} else ");
                    // nested_code already ends with "    }\n"
                    out.push_str(&nested_code);
                }
            }
            Statement::BlockStatement(block) => {
                // An EMPTY else block (`else { }` — routes/178) emits
                // nothing: the branch has no effect and a bare `else {}`
                // trips clippy needless_else. Tail-value mode keeps the
                // emission (an empty arm value has no lowering).
                //
                // NO scope pop on the skip path: this arm never pushed its
                // own frame (the push below pairs with the pop below it
                // only on the translating path). A pop here would unwind
                // the ENCLOSING frame — an empty else holding only
                // comments once unwound the fn body frame and dropped the
                // whole file (every const declared at fn level went
                // unknown).
                // De Morgan: `!(!arm_value && body.is_empty())`.
                if arm_value || !block.body.is_empty() {
                    out.push_str("    else {\n");
                    scope.push();
                    if arm_value {
                        let inner = translate_tail_arm_block(block, ctx, scope, fields_literal)?;
                        for line in inner.lines() {
                            out.push_str("    ");
                            out.push_str(line);
                            out.push('\n');
                        }
                    } else {
                        let saved_flag = ctx.tail_expr_ret.replace(false);
                        let inner = translate_stmt_seq(&block.body, ctx, scope, fields_literal)?;
                        for line in inner.lines() {
                            out.push_str("    ");
                            out.push_str(line);
                            out.push('\n');
                        }
                        ctx.tail_expr_ret.set(saved_flag);
                    }
                    scope.pop();
                    out.push_str("    }\n");
                }
            }
            // A single non-block statement (`else return x;` —
            // nameActivateAPI): translate as a one-statement block.
            other => {
                out.push_str("    else {\n");
                scope.push();
                let inner = if arm_value {
                    translate_tail_arm(other, ctx, scope, fields_literal)?
                } else {
                    let saved = ctx.tail_expr_ret.replace(false);
                    let r = translate_stmt(other, ctx, scope, fields_literal);
                    ctx.tail_expr_ret.set(saved);
                    r?
                };
                for line in inner.lines() {
                    out.push_str("    ");
                    out.push_str(line);
                    out.push('\n');
                }
                scope.pop();
                out.push_str("    }\n");
            }
        }
    }

    Ok(out)
}

/// translate_if but without the leading 4-space indentation (for else-joining).
pub(super) fn translate_if_nested(
    if_stmt: &IfStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    let s = translate_if(if_stmt, ctx, scope, fields_literal, false)?;
    // strip exactly one leading "    " from every line
    let mut out = String::new();
    for line in s.lines() {
        let trimmed = line.strip_prefix("    ").unwrap_or(line);
        out.push_str(trimmed);
        out.push('\n');
    }
    Ok(out)
}

/// Consequent of an if may be a block or a single statement.
pub(super) fn translate_stmt_body(
    body: &Statement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    match body {
        Statement::BlockStatement(block) => {
            // N48a: the sequence pass runs the late-init merge lookahead
            // (see translate_stmt_seq).
            let inner = translate_stmt_seq(&block.body, ctx, scope, fields_literal)?;
            let mut out = String::new();
            for line in inner.lines() {
                out.push_str("    ");
                out.push_str(line);
                out.push('\n');
            }
            Ok(out)
        }
        single => translate_stmt(single, ctx, scope, fields_literal),
    }
}

/// B5 pass 2b (arm value formation): translate an if-CHAIN arm whose
/// last meaningful statement is a `return` — ONLY that trailing return
/// lowers under `ctx.tail_expr_ret == true` (it becomes the arm's value
/// expression); every other statement translates with the flag OFF so a
/// nested else-less `if (d) return x;` inside the arm keeps its return
/// keyword (an arm-intermediate position cannot be an expression —
/// E0308/parse error otherwise). Same output shape as
/// [`translate_stmt_body`] (the caller re-indents).
pub(super) fn translate_tail_arm(
    body: &Statement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    if let Statement::BlockStatement(block) = body {
        return translate_tail_arm_block(block, ctx, scope, fields_literal);
    }
    // A bare `if (c) return x;` arm IS the return; a qualifying nested
    // chain value-forms through translate_if's own arm_value path.
    let formable = matches!(
        body,
        Statement::ReturnStatement(_) | Statement::ThrowStatement(_)
    ) || match body {
        Statement::IfStatement(it) => crate::rust_translator::stmt::every_arm_ends_in_return(it),
        _ => false,
    };
    if formable {
        let saved = ctx.tail_expr_ret.get();
        let code = translate_stmt(body, ctx, scope, fields_literal);
        ctx.tail_expr_ret.set(saved);
        let code = code?;
        let mut out = String::new();
        for line in code.lines() {
            out.push_str("    ");
            out.push_str(line);
            out.push('\n');
        }
        return Ok(out);
    }
    let saved = ctx.tail_expr_ret.replace(false);
    let r = translate_stmt(body, ctx, scope, fields_literal);
    ctx.tail_expr_ret.set(saved);
    r
}

/// The block-statement slice of [`translate_tail_arm`].
pub(super) fn translate_tail_arm_block(
    block: &oxc::ast::ast::BlockStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    let last = block
        .body
        .iter()
        .rposition(|s| !matches!(s, Statement::EmptyStatement(_)));
    let mut out = String::new();
    for (i, s) in block.body.iter().enumerate() {
        // A trailing `return` lowers as the arm value; a trailing
        // if/else chain whose every arm ends in a return ALSO stays
        // tail-flagged — translate_if then value-forms the nested
        // chain's own arms (routes/86: the outer arm would otherwise
        // end in a `return`-keyword if, which clippy needless_return
        // still flags; the never-typed nested chain is legal there).
        let is_tail = Some(i) == last
            && match s {
                Statement::ReturnStatement(_) | Statement::ThrowStatement(_) => true,
                Statement::IfStatement(it) => {
                    crate::rust_translator::stmt::every_arm_ends_in_return(it)
                }
                _ => false,
            };
        let saved = ctx.tail_expr_ret.replace(is_tail);
        let r = translate_stmt(s, ctx, scope, fields_literal);
        ctx.tail_expr_ret.set(saved);
        let inner = r?;
        for line in inner.lines() {
            out.push_str("    ");
            out.push_str(line);
            out.push('\n');
        }
    }
    Ok(out)
}

// ============================================================================
// Expression statements (await pushLog etc.)
// ============================================================================

pub(super) fn translate_expr_stmt(
    expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    if std::env::var("JS2RUST_FOREACH_PROBE").is_ok()
        && expr.span().source_text(ctx.source).contains("forEach")
    {
        eprintln!("EXPRSTMT-ENTRY: `{}`", expr.span().source_text(ctx.source));
    }
    // N23: `<jsonChain>?.sort(cmp)` in statement position — an IN-PLACE sort
    // through a JSON chain (routes/140 voiceModelRes; later `[0]` reads see
    // the sorted order). Handled before the generic paths, which have no
    // place-form for sort.
    if let Expression::ChainExpression(chain) = expr {
        if let Some(code) =
            crate::rust_translator::expr::translate_json_chain_sort_stmt(chain, ctx, scope)?
        {
            return Ok(format!("    {code}\n"));
        }
    }
    match expr {
        // await pushLog(code, "msg") / await save(code, input) / await sleep(ms)
        // — M2: expr.rs translates these to host calls with static types;
        // in statement position the value is discarded (`let _ = ...`).
        // M2-5: any host-call-table type is accepted — bool/num/optstr are
        // discarded values; json (graphql/golang responses) likewise; Unit
        // (sleep/updateStatus) stays a bare call statement.
        Expression::AwaitExpression(_) => {
            let v = translate_expr(expr, ctx, scope)?;
            match v.ty {
                JsType::Unit => Ok(format!("    {};\n", v.code)),
                // Borrowed-Rust values that can't be dropped with `let _`:
                // Str (a String) is fine; but a value whose code is an
                // expression returning `&str`/borrow would not — in practice
                // all table entries return owned scalars or Value.
                JsType::Bool
                | JsType::Num
                | JsType::OptStr
                | JsType::OptNum
                | JsType::Json
                // N12: `await Promise.all(list);` in statement position —
                // the joined Vec is an owned value, discard it.
                | JsType::JsonVec
                // P3-3c-2: a discarded transport site — `await golang(..);`
                // — monomorphized with the shared empty R; the Option is
                // an owned value, discarded like the Json predecessor.
                | JsType::OptStruct
                | JsType::Str => Ok(format!("    let _ = {};\n", v.code)),
                _ => Err(TranslateError::unsupported(
                    "await_stmt",
                    stmt_snippet(
                        ctx.source,
                        expr.span().start,
                        expr.span().source_text(ctx.source),
                    ),
                )),
            }
        }
        // debug(`...`) — sync global
        Expression::CallExpression(call) => {
            // `(recv || []).forEach(item => { ... })` — a NON-optional
            // CallExpression whose callee is `StaticMemberExpression(forEach)`.
            // The receiver is a dynamic-JSON array source (Extra chain,
            // JsonValue chain, JsonVec local, `(x || [])` fallback — all
            // handled by json_array_source). Inline as a Rust for-loop over
            // the array with the param bound as CardJson (`&Value`); bare
            // `return` inside the callback becomes `continue`.
            if let Expression::StaticMemberExpression(m) = &call.callee {
                if m.property.name.as_str() == "forEach" {
                    // Projection struct-list receiver first: `(order
                    // .file_list_values || []).forEach(...)` translates to
                    // OptList (Option<Vec<struct>>) — json_array_source
                    // doesn't recognize projection chains. Elements are
                    // projection structs; the param binds ClosureElemRef so
                    // member access resolves through the projection walk.
                    if let Some(list) = crate::rust_translator::expr::struct_list_foreach_source(
                        &m.object, ctx, scope,
                    )? {
                        return translate_struct_foreach_stmt(
                            call,
                            &list,
                            ctx,
                            scope,
                            fields_literal,
                        );
                    }
                    if let Some(src) =
                        crate::rust_translator::expr::json_array_source(&m.object, ctx, scope)?
                    {
                        return translate_call_foreach_stmt(
                            call,
                            &m.object,
                            &src,
                            ctx,
                            scope,
                            fields_literal,
                        );
                    }
                    // Generic fallback: the receiver is an ordinary LIST
                    // valued expression, not a JSON-chain array source.
                    // Covers `Object.keys(x).forEach(k => ...)` (VecStr) and
                    // any other VecStr / StrArr / OptStrArr / JsonVec /
                    // VecElem receiver. Translate the receiver once and
                    // dispatch on its static element shape.
                    let recv = translate_expr(&m.object, ctx, scope)?;
                    if let Some(out) =
                        translate_list_foreach_stmt(call, &recv, ctx, scope, fields_literal)?
                    {
                        return Ok(out);
                    }
                }
            }
            if let Expression::Identifier(id) = &call.callee {
                if id.name.as_str() == "debug" {
                    let msg = call
                        .arguments
                        .first()
                        .and_then(|a| a.as_expression())
                        .ok_or_else(|| TranslateError::unsupported("debug_arg_form", "msg arg"))?;
                    let msg_v = translate_expr(msg, ctx, scope)?;
                    // str_ref_arg: literals and &str-shaped coercions pass
                    // bare (the old unconditional `&` re-borrowed a
                    // reference — clippy needless_borrow); owned String
                    // expressions keep the load-bearing borrow.
                    return Ok(format!("    host.debug({});\n", msg_v.str_ref_arg()));
                }
                // An `[inline_libraries]` `iter_callback` call — sync
                // traversal; inline as a for-loop over the card-field list,
                // reading cards from the raw JSON local.
                if let Some(spec) = crate::inline_libraries::iter_callback(id.name.as_str()) {
                    return translate_iter_callback(call, spec, ctx, scope, fields_literal);
                }
            }
            // Method call in statement position: `arr.push(x)` — translate
            // the call expression and emit as a statement.
            let v = translate_expr(expr, ctx, scope)?;
            match v.ty {
                // Unit code may be multi-line (JsonVec push emits several
                // statements) and already ends with newline(s) — emit as-is.
                JsType::Unit if v.code.ends_with('\n') => Ok(format!("    {}", v.code)),
                // A root `{ ... }` wrapper is redundant in statement
                // position (clippy unnecessary_operation): strip it and
                // let the inner statements sit in the enclosing scope.
                JsType::Unit => {
                    let body = crate::rust_translator::expr::strip_root_unit_block(&v.code)
                        .unwrap_or_else(|| v.code.trim());
                    // Batch4 收口: a Unit call mapping emits `{ call; }` —
                    // after the block strip the body already ends with `;`;
                    // appending another produced `;;` (routes/84
                    // `util.orderFail(..)`, clippy unnecessary trailing
                    // semicolon). Add the terminator only when missing.
                    let body = body.trim_end();
                    let term = if body.ends_with(';') { "" } else { ";" };
                    Ok(format!("    {body}{term}\n"))
                }
                _ => Ok(format!("    let _ = {};\n", v.code)),
            }
        }
        // Parenthesized expression: `(await pushLog(...))` — unwrap and
        // delegate to the inner expression (same handling as non-paren).
        Expression::ParenthesizedExpression(p) => {
            translate_expr_stmt(&p.expression, ctx, scope, fields_literal)
        }
        // Assignment expression statement: `x = expr` / `x += expr`
        Expression::AssignmentExpression(assign) => translate_assign_stmt(assign, ctx, scope),
        // L6: `i++` / `i--` in statement position (for-loop update, while
        // bodies). JS `x++` yields a value; only the side effect matters in
        // statement position — lower to `x += 1;` / `x -= 1;`.
        Expression::UpdateExpression(u) => translate_update_stmt(u, ctx, scope),
        // Unary statement: `delete extra.data.file_map` (数据暂存.js) —
        // side-effect-only; translate to its Unit block and emit. Non-unit
        // unary statements don't occur (typeof/! appear in conditions).
        Expression::UnaryExpression(_) => {
            let v = translate_expr(expr, ctx, scope)?;
            match v.ty {
                JsType::Unit if v.code.ends_with('\n') => Ok(format!("    {}", v.code)),
                // Same root-block strip as the call arm: the delete
                // emission is a `{ gm(..) }` wrapper in statement
                // position (clippy unnecessary_operation).
                JsType::Unit => {
                    let body = crate::rust_translator::expr::strip_root_unit_block(&v.code)
                        .unwrap_or_else(|| v.code.trim());
                    // Same missing-terminator guard as the call arm above
                    // (`;;` after the block strip).
                    let body = body.trim_end();
                    let term = if body.ends_with(';') { "" } else { ";" };
                    Ok(format!("    {body}{term}\n"))
                }
                _ => Ok(format!("    let _ = {};\n", v.code)),
            }
        }
        // Optional-chained statement: `callResp?.grid?.forEach(item => {...})`
        // — a ChainExpression whose terminal element is a method call on a
        // serde_json::Value chain (151.js). Inline the callback as a Rust
        // for-loop over the JSON array (see translate_json_foreach_stmt).
        Expression::ChainExpression(chain) => {
            if let ChainElement::CallExpression(call) = &chain.expression {
                if let Expression::StaticMemberExpression(m) = &call.callee {
                    if m.property.name.as_str() == "forEach" {
                        // Projection struct-list / JSON-array sources first.
                        if let Some(list) =
                            crate::rust_translator::expr::struct_list_foreach_source(
                                &m.object, ctx, scope,
                            )?
                        {
                            return translate_struct_foreach_stmt(
                                call,
                                &list,
                                ctx,
                                scope,
                                fields_literal,
                            );
                        }
                        if let Some(src) =
                            crate::rust_translator::expr::json_array_source(&m.object, ctx, scope)?
                        {
                            return translate_call_foreach_stmt(
                                call,
                                &m.object,
                                &src,
                                ctx,
                                scope,
                                fields_literal,
                            );
                        }
                        if let Ok(recv) = translate_expr(&m.object, ctx, scope) {
                            if let Some(out) = translate_list_foreach_stmt(
                                call,
                                &recv,
                                ctx,
                                scope,
                                fields_literal,
                            )? {
                                return Ok(out);
                            }
                        }
                        return translate_json_foreach_stmt(
                            chain,
                            call,
                            ctx,
                            scope,
                            fields_literal,
                        );
                    }
                }
            }
            Err(TranslateError::unsupported(
                "expr_stmt_form",
                stmt_snippet(
                    ctx.source,
                    expr.span().start,
                    expr.span().source_text(ctx.source),
                ),
            ))
        }
        _ => Err(TranslateError::unsupported(
            "expr_stmt_form",
            stmt_snippet(
                ctx.source,
                expr.span().start,
                expr.span().source_text(ctx.source),
            ),
        )),
    }
}

/// `[inline_libraries]` `field_extract` — bind one `<var>_<local_suffix>`
/// local per configured binding, each read out of the JSON parameter:
///
/// ```text
/// let mut <var>_<suffix>: String = <src>.get("f1").and_then(|v| v.as_str())
///     .filter(|s| !s.is_empty()).map(|s| s.to_string())
///     .or_else(|| <src>.get("f2")…)          // one per extra json_field
///     .unwrap_or_else(|| "<default>".to_string());
/// ```
///
/// A binding that declares `conditional_fields` replaces the plain default
/// with a presence-test chain: the first declared field that exists picks its
/// value, otherwise the default. Member accesses `<var>.<suffix>` resolve in
/// finish_chain through `VarKind::Operator`.
pub(super) fn translate_field_extract(
    name: &str,
    call: &CallExpression<'_>,
    spec: &crate::inline_libraries::FieldExtract,
    ctx: &RouteCtx,
    scope: &mut Scope,
    decl_start: u32,
) -> Result<String, TranslateError> {
    // Arg 0 must be the declared JSON parameter, as a bare identifier.
    let arg = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("field_extract_arg_form", "arg 0"))?;
    let src = match arg {
        Expression::Identifier(id) if id.name.as_str() == spec.param_name => id.name.to_string(),
        _ => {
            return Err(TranslateError::unsupported(
                "field_extract_arg_form",
                format!("arg 0 must be the identifier `{}`", spec.param_name),
            ));
        }
    };

    // Unused-mut kill: the per-field locals (`<name>_<suffix>`) are read-only
    // projections (`VarKind::Operator` reads only) — `mut` only when the body
    // writes the JS binding after this decl (`js_mut_needed_at`).
    let prefix = if ctx.js_mut_needed_at(name, decl_start) {
        "let mut"
    } else {
        "let"
    };
    // One JSON field read: first non-empty string wins.
    let read = |field: &str| {
        format!(
            "u({src}.get({lit})).filter(|s| !s.is_empty())",
            src = src,
            lit = rust_string_lit(field),
        )
    };

    let mut out = String::new();
    // Unused-binding kill (field_extract): emit a part local only when the JS
    // file text actually reads that member (`<name>.<suffix>` forms). Over-match
    // (keeping a dead local) is the safe direction; the probes cover dot /
    // optional-dot / bracket-quote. If NO part is read at all, fall back to the
    // full emission (the inline reads still run and the defaults stay intact).
    // `bound` records which suffixes were emitted; the capture serializer
    // (free_var_to_value) reads it so a captured `operator` never references a
    // skipped local (it emits `Value::Null` for an unbound part instead).
    let js_src = ctx.source;
    let part_used = |suffix: &str| {
        let probes = [
            format!("{name}.{suffix}"),
            format!("{name}?.{suffix}"),
            format!("{name}[\"{suffix}\"]"),
            format!("{name}['{suffix}']"),
        ];
        probes.iter().any(|p| js_src.contains(p.as_str()))
    };
    let any_used = spec.bindings.iter().any(|b| part_used(&b.local_suffix));
    let bound: Vec<String> = if any_used {
        spec.bindings
            .iter()
            .map(|b| b.local_suffix.clone())
            .filter(|s| part_used(s))
            .collect()
    } else {
        spec.bindings
            .iter()
            .map(|b| b.local_suffix.clone())
            .collect()
    };
    for b in &spec.bindings {
        if any_used && !part_used(&b.local_suffix) {
            continue;
        }
        let first = b.json_fields.first().ok_or_else(|| {
            TranslateError::unsupported("field_extract_binding", "empty json_fields")
        })?;
        out.push_str(&format!(
            "    {prefix} {name}_{suffix}: String = {read}",
            prefix = prefix,
            name = ctx.rust_name(name),
            suffix = b.local_suffix,
            read = read(first),
        ));
        for f in &b.json_fields[1..] {
            out.push_str(&format!("\n.or_else(|| {})", read(f)));
        }
        if b.conditional_fields.is_empty() {
            out.push_str(&format!(
                "\n.unwrap_or_else(|| {}.to_string());\n",
                rust_string_lit(&b.default)
            ));
        } else {
            out.push_str("\n.unwrap_or_else(|| {\n");
            for (i, cf) in b.conditional_fields.iter().enumerate() {
                let kw = if i == 0 { "if" } else { "else if" };
                // JS truthiness, not mere presence: `extra.f ? A : B` takes A
                // only when f is a NON-EMPTY string (`""` is falsy). A plain
                // `.is_some()` let an empty `task_center_user_pk` win over a
                // present `agent_pk` (Batch4 #3, getOperatorFromExtra.from).
                out.push_str(&format!(
                    "        {kw} {src}.get({field}).and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty()) {{ {value}.to_string() }}\n",
                    kw = kw,
                    src = src,
                    field = rust_string_lit(&cf.field),
                    value = rust_string_lit(&cf.value),
                ));
            }
            out.push_str(&format!(
                "        else {{ {}.to_string() }}\n    }});\n",
                rust_string_lit(&b.default)
            ));
        }
    }

    scope.declare(
        name,
        VarKind::Operator {
            lib: spec.js_name.clone(),
            bound,
        },
    );
    Ok(out)
}
