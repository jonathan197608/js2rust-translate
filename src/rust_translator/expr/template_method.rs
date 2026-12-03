//! `[template_builder]` (P1.8 TemplateFunc class) method lowering: the three
//! template-builder methods, the JS-template accumulator constants and
//! their shape helpers. Pure move from expr.rs; only the two dispatch
//! entries are pub(super), the rest stay private to this module.
use super::*;

/// P1.8 — `[template_builder]` instance methods.
///
/// `const t = new TemplateFunc()` binds a stateless string-fragment builder
/// from a library module. Its methods are pure, so each lowers to a
/// self-contained Rust expression with NO receiver value — which is why
/// `translate_call` dispatches them off the receiver NAME (see there).
///
/// The crates own the three shapes below; the class name, the three method
/// names and the `stringify` implementation fn are project data
/// (`[template_builder]`). A method that is not one of the three keeps the
/// pre-existing failure (`method_<name>` on the receiver), so a file the
/// lowering cannot handle is dropped exactly as it was before.
///
/// - `<list_method>(arr, cb)` — concatenate `cb(item[, i])` over `arr`; an
///   absent `arr` yields `""` (JS: `if (arr) { ... } return ""`).
/// - `<cond_method>(cond, cb)` — `cb()` when `cond` is truthy, else `""`.
/// - `<stringify_method>(obj)` — `corpus_lib::<stringify_fn>(host, obj)`: a
///   copy of `obj` with every string value recursively JSON-escaped.
pub(super) fn translate_template_method(
    ctor: &str,
    method: &str,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let Some(builder) = crate::template_builder::active().filter(|b| b.is_ctor(ctor)) else {
        return Err(TranslateError::unsupported(
            "template_builder_table",
            format!("`{ctor}` instance with no matching [template_builder] table"),
        ));
    };

    let arg_at = |i: usize| -> Result<&Expression<'_>, TranslateError> {
        call.arguments
            .get(i)
            .and_then(|a| a.as_expression())
            .ok_or_else(|| {
                TranslateError::unsupported(
                    format!("{}_arg_form", method),
                    format!("argument {}", i),
                )
            })
    };
    let arrow_at = |i: usize| -> Result<&ArrowFunctionExpression<'_>, TranslateError> {
        match arg_at(i)? {
            Expression::ArrowFunctionExpression(af) => Ok(af),
            _ => Err(TranslateError::unsupported(
                format!("{}_arg_form", method),
                format!("argument {} is not an arrow function", i),
            )),
        }
    };

    // `t.if(cond, () => ...)` — the fragment when `cond` is truthy.
    if builder.is_cond(method) {
        if call.arguments.len() != 2 {
            return Err(TranslateError::unsupported(
                format!("{}_arg_count", method),
                format!("{} args", call.arguments.len()),
            ));
        }
        let cond = translate_expr(arg_at(0)?, ctx, scope)?;
        let arrow = arrow_at(1)?;
        // The fragment is spliced into an `if` EXPRESSION, so a mid-block
        // `return` inside the callback would bind to the enclosing route fn
        // instead of the callback (JS returns from the arrow). Only a plain
        // expression body / single-return block is accepted.
        if !arrow_body_is_simple(arrow) {
            return Err(TranslateError::unsupported(
                format!("{}_cb_block", method),
                "callback block with early returns",
            ));
        }
        let mut body_scope = scope.clone();
        body_scope.push();
        let (body, _) = translate_arrow_block(arrow, method, ctx, &mut body_scope)?;
        let body = template_str_operand(&body, false).ok_or_else(|| {
            TranslateError::unsupported(
                format!("{}_cb_type", method),
                format!("fragment is {}", body.ty.name()),
            )
        })?;
        return Ok(JsValue::new(
            format!(
                "(if {} {{ {} }} else {{ String::new() }})",
                crate::rust_translator::expr::unwrap_cond_parens(&cond.truthy()),
                crate::rust_translator::expr::unwrap_outer_parens(&body)
            ),
            JsType::Str,
        ));
    }

    // `t.stringify(obj)` — the recursively escaped copy of `obj`.
    if builder.is_stringify(method) {
        if call.arguments.len() != 1 {
            return Err(TranslateError::unsupported(
                format!("{}_arg_count", method),
                format!("{} args", call.arguments.len()),
            ));
        }
        let obj = translate_expr(arg_at(0)?, ctx, scope)?;
        let arg = match obj.ty {
            // A BORROWED root (`&Value` — CardJson loop var, `&Value` lib
            // param) passes BARE — `&({..})` re-borrowed the reference
            // (clippy needless_borrow on the generated output).
            JsType::Json if obj.borrowed_str => obj.code.clone(),
            JsType::Json => format!("&({})", obj.code),
            JsType::OptJson => {
                format!(
                    "({}).as_ref().unwrap_or(&serde_json::Value::Null)",
                    obj.code
                )
            }
            JsType::JsonVec => format!("&serde_json::Value::Array(({}).clone())", obj.code),
            // N27: a plain STRING argument — `template.stringify(arpuResp?
            // .rows?.[0]?.[0] || "")` (create_workbench531). JS: a truthy
            // string goes through `recursiveStringify` -> its JSON-escaped
            // body without quotes; a falsy/`null` input passes through
            // unchanged. `js_template_stringify(Value::String(s))` is the
            // exact runtime twin, so wrap the leaf into a Value and reuse
            // the same jsrt fn (create_workbench531 L2341).
            JsType::Str => format!("&sv(&({}))", obj.code),
            JsType::OptStr => format!(
                "&sv(&({}.clone().map(serde_json::Value::String).unwrap_or(serde_json::Value::Null)))",
                obj.code
            ),
            _ => {
                return Err(TranslateError::unsupported(
                    format!("{}_arg_type", method),
                    format!(
                        "argument is {} (`{}` at L{})",
                        obj.ty.name(),
                        obj.code,
                        line_of(ctx.source, call.span.start)
                    ),
                ));
            }
        };
        // B7: the stringify fn is a jsrt builtin by default — the engine's
        // structural recursion over `Value` (no I/O, no host state). Emitted
        // straight through the jsrt table; the neutral `lib_emit::` marker is
        // the fallback for a product that overrides it with a lib row of its
        // own (`switch_lib_emit` fixes that prefix up at write time).
        let emitted =
            crate::host_table::jsrt_call(&builder.stringify_fn, std::slice::from_ref(&arg))
                .unwrap_or_else(|| format!("lib_emit::{}(host, {})", builder.stringify_fn, arg));
        return Ok(JsValue::new(emitted, JsType::Json));
    }

    // `t.list(arr, cb)` — concatenate the callback over the array.
    if builder.is_list(method) {
        if call.arguments.len() != 2 {
            return Err(TranslateError::unsupported(
                format!("{}_arg_count", method),
                format!("{} args", call.arguments.len()),
            ));
        }
        let arr = translate_expr(arg_at(0)?, ctx, scope)?;
        let arrow = arrow_at(1)?;
        let params = &arrow.params.items;
        if params.is_empty() || params.len() > 2 {
            return Err(TranslateError::unsupported(
                format!("{}_cb_params", method),
                format!("callback takes {} params", params.len()),
            ));
        }
        let (view, elem_kind) = template_array_view(&arr).ok_or_else(|| {
            TranslateError::unsupported(
                format!("{}_recv_type", method),
                format!("array argument is {}", arr.ty.name()),
            )
        })?;

        let mut body_scope = scope.clone();
        body_scope.push();
        // A callback param is bound by the name the SOURCE gives it (`index`),
        // and only when the body actually reads it: the generated code is
        // compiled under `-D warnings`, where a `for` pattern binding nobody
        // mentions is a hard `unused_variables` error.
        let mut names: Vec<Option<String>> = Vec::new();
        for (i, p) in params.iter().enumerate() {
            let Some(name) = p.pattern.get_identifier_name() else {
                return Err(TranslateError::unsupported(
                    format!("{}_cb_params", method),
                    format!("callback param #{} is not an identifier", i),
                ));
            };
            let kind = match i {
                0 => match elem_kind {
                    TemplateElem::Str => VarKind::ClosureStrElem,
                    TemplateElem::Json => VarKind::CardJson,
                },
                _ => VarKind::Num,
            };
            let bound = if arrow_body_reads(arrow, name.as_str()) {
                body_scope.declare(name.as_str(), kind);
                // The emitted loop binding carries the rust spelling;
                // body references resolve through translate_identifier
                // (scope key = JS name) and emit the same spelling.
                Some(ctx.rust_name(name.as_str()))
            } else {
                None
            };
            names.push(bound);
        }
        // An EARLY `return` in the callback (`if (phoneType) { return
        // frag; } return '';` — create_make_input gift/terminal
        // fragments) cannot stay a Rust `return`: the body block is
        // inlined into the accumulator loop's `push_str` argument, so a
        // `return` would jump out of the whole `map_or` closure —
        // dropping the join and every later item. Raise the
        // String-capture flag: the body translates with a labeled block
        // (`break 'lbl <owned String>`), whose value IS the per-item
        // fragment.
        if arrow_body_has_early_return(arrow) {
            ctx.block_str_capture_pending.set(true);
        }
        let (body, _) = translate_arrow_block(arrow, method, ctx, &mut body_scope)?;
        let body = template_str_operand(&body, true).ok_or_else(|| {
            TranslateError::unsupported(
                format!("{}_cb_type", method),
                format!("callback returns {}", body.ty.name()),
            )
        })?;

        // The loop lives inside a closure so a `return` in the callback binds
        // to the callback (JS semantics) rather than the route fn.
        let elem = names[0].as_deref().unwrap_or("_").to_string();
        let (iter, binding) = match names.get(1).and_then(|n| n.as_deref()) {
            // JS `(item, index)` -> `enumerate().map(..)`: the index is a JS
            // number, so the `usize` counter is narrowed to `i64` up front —
            // what `VarKind::Num` promises the rest of the translator.
            Some(index) => (
                format!(
                    "{}.iter().enumerate().map(|({TEMPLATE_IDX}, {TEMPLATE_ELEM})| \
                     ({TEMPLATE_IDX} as i64, {TEMPLATE_ELEM}))",
                    TEMPLATE_ARR
                ),
                format!("({index}, {elem})"),
            ),
            None => (format!("{}.iter()", TEMPLATE_ARR), elem),
        };
        let code = format!(
            "({}).map_or(String::new(), |{}| {{\n    let mut {} = String::new();\n    for {} in {} {{\n        {}.push_str({});\n    }}\n    {}\n}})",
            view, TEMPLATE_ARR, TEMPLATE_ACC, binding, iter, TEMPLATE_ACC, body, TEMPLATE_ACC,
        );
        return Ok(JsValue::new(code, JsType::Str));
    }

    // `t.clearIf(cb)` — the counting fragment builder.
    //
    // JS: the callback receives a counter object; every `clearFunc.if(cond,
    // () => ...)` keeps its fragment and bumps the count; the whole result is
    // "" when nothing was kept. Inlined here as one block: a mutable counter,
    // the callback body (whose `clear_if_method` calls increment it), then the
    // count check. The callback body may be a MULTI-STATEMENT block (the
    // corpus computes `currentStep` / `currentAt` before returning the
    // fragment), so `translate_arrow_block`'s block form is used — which is
    // also why an early `return` must be rejected: it would bind to the route
    // fn instead of the callback.
    if builder.is_clear(method) {
        if call.arguments.len() != 1 {
            return Err(TranslateError::unsupported(
                format!("{}_arg_count", method),
                format!("{} args", call.arguments.len()),
            ));
        }
        let arrow = arrow_at(0)?;
        let params = &arrow.params.items;
        if params.len() != 1 {
            return Err(TranslateError::unsupported(
                format!("{}_cb_params", method),
                format!("callback takes {} params", params.len()),
            ));
        }
        let Some(name) = params[0].pattern.get_identifier_name() else {
            return Err(TranslateError::unsupported(
                format!("{}_cb_params", method),
                "callback param is not an identifier",
            ));
        };
        if arrow_body_has_early_return(arrow) {
            return Err(TranslateError::unsupported(
                format!("{}_cb_block", method),
                "callback returns before its trailing return",
            ));
        }
        let mut body_scope = scope.clone();
        body_scope.push();
        body_scope.declare(name.as_str(), VarKind::TemplateClear);
        let (body, _) = translate_arrow_block(arrow, method, ctx, &mut body_scope)?;
        let body = template_str_operand(&body, false).ok_or_else(|| {
            TranslateError::unsupported(
                format!("{}_cb_type", method),
                format!("callback returns {}", body.ty.name()),
            )
        })?;
        return Ok(JsValue::new(
            format!(
                "({{ let mut {count}: i64 = 0; let {out}: String = {body}; \
                 if {count} > 0 {{ {out} }} else {{ String::new() }} }})",
                count = TEMPLATE_CLEAR_COUNT,
                out = TEMPLATE_CLEAR_OUT,
                body = body,
            ),
            JsType::Str,
        ));
    }

    Err(TranslateError::unsupported(
        format!("method_{}", method),
        format!("recv type: json (`{ctor}` builder has no such method)"),
    ))
}
/// Binding name of the materialized array inside an emitted builder closure.
const TEMPLATE_ARR: &str = "__template_arr";
/// Binding name of the accumulated string inside an emitted builder closure.
const TEMPLATE_ACC: &str = "__template_acc";
/// Binding name of the element index inside an emitted builder closure.
const TEMPLATE_IDX: &str = "__template_idx";
/// Binding name of the element inside the narrowing closure of a
/// `(item, index)` builder callback (kept out of the way of source names).
const TEMPLATE_ELEM: &str = "__template_elem";
/// Binding name of the "how many fragments were kept" counter declared by the
/// `clear_method` lowering. A nested `clear_method` re-declares it inside its
/// own block, which shadows — the JS callback gets its own receiver too.
const TEMPLATE_CLEAR_COUNT: &str = "__template_clear_count";
/// Binding name of the assembled fragment kept alive until the counter is
/// checked.
const TEMPLATE_CLEAR_OUT: &str = "__template_clear_out";

/// `clearFunc.if(cond, () => ...)` inside a `clear_method` callback.
///
/// Emits `if cond { <count += 1>; <fragment> } else { "" }`: the fragment is
/// kept AND counted when `cond` is truthy, exactly like the library's
/// `if(is, script) { if (is) { this.count++; return script() } return "" }`.
/// The counter itself is declared by the enclosing `clear_method` lowering
/// ([`translate_template_method`]), so nothing is allocated here.
pub(super) fn translate_template_clear_if(
    method: &str,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let Some(builder) = crate::template_builder::active() else {
        return Err(TranslateError::unsupported(
            "template_builder_table",
            format!("`{method}` on a builder receiver with no [template_builder] table"),
        ));
    };
    if !builder.is_clear_if(method) {
        return Err(TranslateError::unsupported(
            format!("method_{method}"),
            format!(
                "recv type: json (`{}` clear receiver has no such method)",
                builder.clear_method
            ),
        ));
    }
    let arg_at = |i: usize| -> Result<&Expression<'_>, TranslateError> {
        call.arguments
            .get(i)
            .and_then(|a| a.as_expression())
            .ok_or_else(|| {
                TranslateError::unsupported(
                    format!("{}_arg_form", builder.clear_method),
                    format!("argument {}", i),
                )
            })
    };
    let err_prefix = builder.clear_method.clone();
    if call.arguments.len() != 2 {
        return Err(TranslateError::unsupported(
            format!("{err_prefix}_arg_count"),
            format!("{} args", call.arguments.len()),
        ));
    }
    let cond = translate_expr(arg_at(0)?, ctx, scope)?;
    let arrow = match arg_at(1)? {
        Expression::ArrowFunctionExpression(af) => af,
        _ => {
            return Err(TranslateError::unsupported(
                format!("{err_prefix}_arg_form"),
                "fragment is not an arrow function",
            ));
        }
    };
    if !arrow.params.items.is_empty() {
        return Err(TranslateError::unsupported(
            format!("{err_prefix}_cb_params"),
            format!(
                "fragment callback takes {} params",
                arrow.params.items.len()
            ),
        ));
    }
    // The fragment lands inside an `if` arm, so an inner `return` would bind
    // to the route fn instead of the callback.
    if !arrow_body_is_simple(arrow) {
        return Err(TranslateError::unsupported(
            format!("{err_prefix}_cb_block"),
            "fragment block with early returns",
        ));
    }
    let mut body_scope = scope.clone();
    body_scope.push();
    let (body, _) = translate_arrow_block(arrow, &err_prefix, ctx, &mut body_scope)?;
    let body = template_str_operand(&body, false).ok_or_else(|| {
        TranslateError::unsupported(
            format!("{err_prefix}_cb_type"),
            format!("fragment is {}", body.ty.name()),
        )
    })?;
    Ok(JsValue::new(
        format!(
            "(if {} {{ {} += 1; {} }} else {{ String::new() }})",
            crate::rust_translator::expr::unwrap_cond_parens(&cond.truthy()),
            TEMPLATE_CLEAR_COUNT,
            crate::rust_translator::expr::unwrap_outer_parens(&body)
        ),
        JsType::Str,
    ))
}

/// Which element shape a builder's array argument carries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TemplateElem {
    /// `&String` element (`Vec<String>` / `Option<Vec<String>>` receiver).
    Str,
    /// `&Value` element (a dynamic-JSON array).
    Json,
}

/// Normalize a builder array argument to an `Option<&Vec<_>>` expression plus
/// its element shape. `None` for shapes whose element type cannot be pinned —
/// the caller then fails the file rather than emitting a wrong element type.
fn template_array_view(arr: &JsValue) -> Option<(String, TemplateElem)> {
    match arr.ty {
        JsType::VecStr => Some((format!("Some(&({}))", arr.code), TemplateElem::Str)),
        JsType::OptStrArr | JsType::StrArrRef => {
            Some((format!("({}).as_ref()", arr.code), TemplateElem::Str))
        }
        JsType::JsonVec => Some((format!("Some(&({}))", arr.code), TemplateElem::Json)),
        JsType::Json => Some((format!("({}).as_array()", arr.code), TemplateElem::Json)),
        JsType::OptJson => Some((
            format!("({}).as_ref().and_then(|v| v.as_array())", arr.code),
            TemplateElem::Json,
        )),
        _ => {
            // A dynamic-JSON chain leaf (`res.q`) is typed OptStr while
            // carrying the kept Value — re-read that as the array.
            let keep = arr.json_leaf_truthy.as_ref()?;
            Some((format!("({}).as_array()", keep), TemplateElem::Json))
        }
    }
}

/// Render a translated value as a `String`-typed expression for the two
/// builder-fragment slots.
///
/// `borrow` picks the slot shape:
/// - `false` — an OWNED `String` slot: the `t.if` / `clearFunc.if` arms
///   pair against a fixed `String::new()` else, and `clearIf`'s
///   `let out: String = ..` binding — every form must be `String`.
/// - `true` — the `push_str(&str)` slot: an owned expression keeps the
///   load-bearing `&` (`&String` -> `&str` deref), a `&str` tail passes
///   bare (a re-borrow trips clippy needless_borrow).
///
/// `Str` is coerced explicitly even though it is "already a string": a
/// fragment that is a bare LITERAL is a `&str`, and pairing it with the
/// `String::new()` arm of an `if` expression would not type-check.
fn template_str_operand(v: &JsValue, borrow: bool) -> Option<String> {
    // A BLOCK-shaped body: a &str tail (`return ""` — make_input's
    // fall-through) passes bare at the push_str slot and owns itself at
    // an if-arm; an owned-String tail is bare in both slots. The old
    // one-shape forms tripped first unnecessary_to_owned (the copy),
    // then needless_borrow (the re-borrow), then the `&` prefix broke
    // the `String::new()` else arm (E0308).
    if v.ty == JsType::Str && v.code.trim_start().starts_with('{') {
        // A tail ending in a `"` is a &str literal.
        let tail_is_str_lit = v.code.trim_end().ends_with('"');
        return Some(match (borrow, tail_is_str_lit) {
            (true, true) | (false, false) => v.code.clone(),
            // &str tail into an owned slot: own it.
            (false, true) => format!("({}).to_string()", v.code),
            // Owned tail into the &str slot: borrow it.
            (true, false) => format!("&({})", v.code),
        });
    }
    match v.ty {
        JsType::Str | JsType::Num | JsType::Float | JsType::Bool => Some(if borrow {
            format!("&(({}).to_string())", v.code)
        } else {
            format!("({}).to_string()", v.code)
        }),
        _ => v.to_display_string().map(|s| {
            if borrow {
                format!("&(({}).to_string())", s)
            } else {
                format!("({}).to_string()", s)
            }
        }),
    }
}

/// Does the arrow's body read `name`? A `template.list` callback param the
/// source never mentions is bound to `_` instead of a real name: the generated
/// code is compiled under `-D warnings`, and a `for` pattern binding nobody
/// uses is a hard `unused_variables` error there.
fn arrow_body_reads(arrow: &ArrowFunctionExpression<'_>, name: &str) -> bool {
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
    let mut scan = ReadScan { name, found: false };
    scan.visit_arrow_function_expression(arrow);
    scan.found
}

/// Is the arrow a plain expression body, or a block whose only statement is
/// the `return`? (Anything else may contain a `return` that would bind to the
/// wrong scope once the callback is inlined.)
fn arrow_body_is_simple(arrow: &ArrowFunctionExpression<'_>) -> bool {
    match arrow.get_function_body() {
        None => true,
        Some(body) => {
            body.statements.len() == 1
                && matches!(body.statements[0], Statement::ReturnStatement(_))
        }
    }
}

/// Does an arrow's block body return anywhere before its trailing statement?
///
/// Inlined callbacks are emitted as plain Rust blocks, where a mid-block
/// `return` binds to the ENCLOSING route fn instead of the callback — the JS
/// meaning of an early `return` from an arrow. Callers that inline a
/// multi-statement body reject such a shape instead of silently changing the
/// control flow.
fn arrow_body_has_early_return(arrow: &ArrowFunctionExpression<'_>) -> bool {
    use oxc::ast_visit::Visit as _;

    struct RetScan {
        found: bool,
    }
    impl<'a> oxc::ast_visit::Visit<'a> for RetScan {
        fn visit_return_statement(&mut self, _it: &ReturnStatement<'a>) {
            self.found = true;
        }
    }

    let Some(body) = arrow.get_function_body() else {
        return false;
    };
    let last = body.statements.len().saturating_sub(1);
    for stmt in body.statements.iter().take(last) {
        let mut scan = RetScan { found: false };
        scan.visit_statement(stmt);
        if scan.found {
            return true;
        }
    }
    false
}
