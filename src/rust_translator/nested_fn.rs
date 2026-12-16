//! nested_fn.rs — Rust-tier nested function hoisting.
//!
//! JS allows function declarations inside other functions
//! (`function main(req) { async function subMain() {...} }`). Hoisting them
//! into real Rust fns is the only handling: there is no script tier to hoist
//! them into any more.
//!
//! Rust helpers have the signature
//! `async fn helper_<unique>(host: &dyn Host, args: Vec<serde_json::Value>)`.
//! Free variables ride as TRAILING args entries: the declaring scope appends
//! their current values at every call site, and the hoisted fn pops them in
//! the same (sorted) order after its own JS parameters.
//!
//! The free-variable analysis is the shared fixpoint used by the helper
//! pass as well:
//!   `free(N) = (refs(N) ∪ children_free ∪ sibling_free) − declared(N)`
//! restricted to names visible in N's declaring scope.

use std::collections::{BTreeSet, HashSet};

use oxc::ast::ast::RegExpFlags;
use oxc::ast::ast::*;
use oxc::ast_visit::{Visit, walk};
use oxc::syntax::scope::ScopeFlags;

use super::env::{FreeKind, NestedBinding, RouteCtx, Scope, ThunkKind, VarKind};
use super::error::TranslateError;
use super::jsvalue::JsType;
use super::{ParamKind, infer_param_kind};

/// The parts of a function definition the hoist pipeline needs, abstracted
/// over the two JS spellings of a local function:
/// - `function name(...) {...}`  — a `Function` declaration
/// - `const name = (...) => {...}` / `const name = async (...) => {...}`
///
/// Both carry a parameter list and a body; only the declaration has a name of
/// its own, which the arrow form takes from the binding it is assigned to.
#[derive(Clone, Copy, Debug)]
pub struct FnShape<'a> {
    /// JS name (declaration id, or the `const`/`let` binding for an arrow).
    pub js_name: &'a str,
    pub params: &'a FormalParameters<'a>,
    pub body: Option<&'a FunctionBody<'a>>,
}

impl<'a> FnShape<'a> {
    /// The shape of a `function` declaration / expression.
    pub fn of(fd: &'a Function<'a>) -> Self {
        FnShape {
            js_name: fd.id.as_ref().map(|i| i.name.as_str()).unwrap_or(""),
            params: &fd.params,
            body: fd.body.as_deref(),
        }
    }
}

/// A nested function planned for hoisting.
#[derive(Debug)]
pub struct PlannedFn<'a> {
    /// JS name (diagnostics + the hoisted fn's name suffix).
    pub js_name: String,
    /// Rust ident of the JS name, unqualified (`sub_main`).
    pub local: String,
    /// The shape — params + body are translated by the caller.
    pub shape: FnShape<'a>,
    /// Number of JS-declared parameters (call sites pad omitted args to this
    /// count before appending the free vars).
    pub js_param_count: usize,
    /// Free variables captured from the enclosing scopes, sorted. Appended as
    /// trailing `args` entries on the definition and passed at every call site.
    pub free: Vec<String>,
    /// Names this fn INVOKES (JS callee identifiers in its own body) — the
    /// sibling set its forwarded captures must widen over (N11b).
    pub callees: Vec<String>,
    /// Nested fns declared inside THIS fn (hoisted likewise).
    pub nested: Vec<PlannedFn<'a>>,
}

impl<'a> PlannedFn<'a> {
    /// Name of the hoisted fn: `{parent}_{local}`. The `helper_` prefix and
    /// module qualification are applied by the caller. A single underscore:
    /// rustc's non_snake_case rejects a `__` run inside an identifier, and
    /// the fully-qualified fn name must satisfy that lint (the generated
    /// crate no longer carries a non_snake_case allow).
    pub fn global_name(&self, parent: &str) -> String {
        format!("{}_{}", parent, self.local)
    }
}

/// Plan the direct nested functions of `fd` (the function whose body is about
/// to be translated), with free variables resolved.
pub fn plan_nested<'a>(fd: &'a Function<'a>) -> Vec<PlannedFn<'a>> {
    let root: HashSet<String> = HashSet::new();
    let (children, _needed, _own, _callees) = build_scope(FnShape::of(fd), &root);
    children
}

/// N19: scan a whole program for thunk COMBINATORS.
///
/// A combinator may be declared at the TOP LEVEL of a module (routes/54.js
/// `tempFuncIf` / `tempFuncList`) or NESTED inside another function
/// (routes/178.js `tempFuncIf`). The entry path needs the table BEFORE it
/// translates any call site, and the helper path needs to know which
/// helpers must NOT be materialised (their body calls a thunk parameter,
/// which has no Rust spelling — the call site folds the call instead).
///
/// Returns `(js_name, kind)` pairs; the names are JS-level, so a file-local
/// lookup is enough (the corpus has one combinator shape per name).
pub fn scan_thunk_combinators(program: &Program<'_>) -> Vec<(String, ThunkKind)> {
    let mut out = Vec::new();
    for stmt in &program.body {
        let fd: Option<&Function<'_>> = match stmt {
            Statement::FunctionDeclaration(fd) => Some(fd),
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::FunctionDeclaration(fd) => Some(fd),
                _ => None,
            },
            _ => None,
        };
        let Some(fd) = fd else { continue };
        scan_one_fn(fd, &mut out);
    }
    out
}

fn scan_one_fn(fd: &Function<'_>, out: &mut Vec<(String, ThunkKind)>) {
    let shape = FnShape::of(fd);
    if let Some(kind) = detect_thunk_combinator(&shape) {
        out.push((shape.js_name.to_string(), kind));
    }
    // Nested declarations.
    let Some(body) = fd.body.as_ref() else { return };
    for stmt in &body.statements {
        match stmt {
            Statement::FunctionDeclaration(inner) => scan_one_fn(inner, out),
            Statement::ExportDeclaration(exp) => {
                if let Declaration::FunctionDeclaration(inner) = &exp.declaration {
                    scan_one_fn(inner, out);
                }
            }
            _ => {}
        }
    }
}

/// N23b — recognise an await-THUNK by its body shape.
///
/// An await-thunk is an async nested fn whose LAST parameter is referenced
/// exactly once, as the callee of a bare `return await <cb>()` call
/// (`async function tryLock(clientId, code, agent_subject_pk, func)` in
/// routes/46.js L443). Everything else in the body is free-form. The
/// callback value cannot ride the helper `args: Vec<Value>` contract, so
/// the call site expands the body inline instead of materialising a
/// helper. Returns the callback parameter name.
pub fn detect_await_thunk(shape: &FnShape<'_>) -> Option<String> {
    let body = shape.body?;
    let params: Vec<String> = shape
        .params
        .items
        .iter()
        .filter_map(|p| p.pattern.get_identifier_name())
        .map(|n| n.to_string())
        .collect();
    let cb = params.last()?.clone();
    // The callback name must be referenced EXACTLY once in the whole body —
    // and that one reference must be the callee of `return await cb();`.
    // Any other use (passing it along, conditional invocation) has no
    // inline spelling here.
    struct RefCount {
        name: String,
        count: usize,
    }
    impl<'a> Visit<'a> for RefCount {
        fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
            if it.name.as_str() == self.name {
                self.count += 1;
            }
        }
    }
    let mut counter = RefCount {
        name: cb.clone(),
        count: 0,
    };
    counter.visit_function_body(body);
    if counter.count != 1 {
        return None;
    }
    let mut found = false;
    if !body_has_await_thunk_return(&body.statements, &cb, &mut found) || !found {
        return None;
    }
    Some(cb)
}

/// Recursive scan for the single `return await <cb>();` statement. Descends
/// blocks/branches/loops/try but NOT into nested functions or arrows (their
/// `return` binds elsewhere). Returns false if a second (or malformed)
/// callback invocation site shows up.
fn body_has_await_thunk_return(stmts: &[Statement<'_>], cb: &str, found: &mut bool) -> bool {
    for s in stmts {
        match s {
            Statement::ReturnStatement(ret) => {
                let hit = ret
                    .argument
                    .as_ref()
                    .and_then(|e| match e {
                        Expression::AwaitExpression(aw) => Some(&aw.argument),
                        _ => None,
                    })
                    .and_then(|e| match e {
                        Expression::CallExpression(call) => Some(call),
                        _ => None,
                    })
                    .is_some_and(|call| {
                        matches!(&call.callee, Expression::Identifier(id)
                            if id.name.as_str() == cb && call.arguments.is_empty())
                    });
                if hit {
                    if *found {
                        return false;
                    }
                    *found = true;
                }
                // A non-thunk `return` is fine (the thunk may have other
                // exit paths); keep scanning.
            }
            Statement::BlockStatement(b) => {
                if !body_has_await_thunk_return(&b.body, cb, found) {
                    return false;
                }
            }
            Statement::IfStatement(i) => {
                if !body_has_await_thunk_return(std::slice::from_ref(&i.consequent), cb, found) {
                    return false;
                }
                if let Some(alt) = &i.alternate {
                    if !body_has_await_thunk_return(std::slice::from_ref(alt), cb, found) {
                        return false;
                    }
                }
            }
            Statement::TryStatement(t) => {
                if !body_has_await_thunk_return(&t.block.body, cb, found) {
                    return false;
                }
                if let Some(h) = t.handler.as_deref() {
                    if !body_has_await_thunk_return(&h.body.body, cb, found) {
                        return false;
                    }
                }
                if let Some(f) = t.finalizer.as_deref() {
                    if !body_has_await_thunk_return(&f.body, cb, found) {
                        return false;
                    }
                }
            }
            Statement::SwitchStatement(sw) => {
                for case in &sw.cases {
                    if !body_has_await_thunk_return(&case.consequent, cb, found) {
                        return false;
                    }
                }
            }
            Statement::ForStatement(f) => {
                let inner: &[Statement<'_>] = std::slice::from_ref(&f.body);
                if !body_has_await_thunk_return(inner, cb, found) {
                    return false;
                }
            }
            Statement::ForInStatement(f) => {
                let inner: &[Statement<'_>] = std::slice::from_ref(&f.body);
                if !body_has_await_thunk_return(inner, cb, found) {
                    return false;
                }
            }
            Statement::ForOfStatement(f) => {
                let inner: &[Statement<'_>] = std::slice::from_ref(&f.body);
                if !body_has_await_thunk_return(inner, cb, found) {
                    return false;
                }
            }
            Statement::WhileStatement(w) => {
                let inner: &[Statement<'_>] = std::slice::from_ref(&w.body);
                if !body_has_await_thunk_return(inner, cb, found) {
                    return false;
                }
            }
            Statement::DoWhileStatement(w) => {
                let inner: &[Statement<'_>] = std::slice::from_ref(&w.body);
                if !body_has_await_thunk_return(inner, cb, found) {
                    return false;
                }
            }
            Statement::LabeledStatement(l) => {
                if !body_has_await_thunk_return(std::slice::from_ref(&l.body), cb, found) {
                    return false;
                }
            }
            // Functions/arrows: their returns bind to themselves — skip.
            Statement::FunctionDeclaration(_) | Statement::ExpressionStatement(_) => {}
            _ => {}
        }
    }
    true
}

/// N23b — pre-scan a route fn (and its nested declarations, recursively)
/// for await-thunks, registering them BEFORE any body is translated: the
/// call site may live in a sibling declared EARLIER (routes/46.js —
/// `agent` L412 calls `tryLock` declared at L443, and the emit pass
/// translates bodies in declaration order).
pub fn scan_await_thunks<'a>(fd: &'a Function<'a>, ctx: &mut RouteCtx<'a>) {
    let Some(body) = fd.body.as_deref() else {
        return;
    };
    let mut decls: Vec<&'a Function<'a>> = Vec::new();
    collect_fn_decls(&body.statements, &mut decls);
    for f in decls {
        let shape = FnShape::of(f);
        let Some(cb_param) = detect_await_thunk(&shape) else {
            continue;
        };
        let Some(fn_body) = f.body.as_deref() else {
            continue;
        };
        let js_name =
            f.id.as_ref()
                .map(|i| i.name.to_string())
                .unwrap_or_default();
        ctx.thunk_awaits.borrow_mut().insert(
            js_name.clone(),
            super::env::AwaitThunk {
                js_name,
                params: shape
                    .params
                    .items
                    .iter()
                    .filter_map(|p| p.pattern.get_identifier_name())
                    .map(|n| n.to_string())
                    .collect(),
                cb_param,
                body: fn_body,
            },
        );
    }
}

/// N24 — pre-scan a program for the regex exec state machine (routes/118
/// `extractSpans`): `.exec()` receivers, `<x> = <re>.exec(..)` assignment
/// targets, and g-flagged regex-literal bindings. Runs BEFORE any body
/// translation so the declaration sites and member reads can key off the
/// sets (a nested fn's body may reference a binding declared later).
pub fn scan_regex_state<'a>(stmts: &'a [Statement<'a>], ctx: &RouteCtx<'a>) {
    struct Scan<'c, 'a> {
        ctx: &'c RouteCtx<'a>,
    }
    impl<'a> Visit<'a> for Scan<'_, 'a> {
        fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
            if let Expression::StaticMemberExpression(m) = &call.callee {
                if m.property.name.as_str() == "exec" {
                    if let Expression::Identifier(obj) = &m.object {
                        self.ctx
                            .regex_exec_receivers
                            .borrow_mut()
                            .insert(obj.name.to_string());
                    }
                }
            }
            walk::walk_call_expression(self, call);
        }
        fn visit_assignment_expression(&mut self, a: &AssignmentExpression<'a>) {
            let rhs_is_exec = matches!(
                &a.right,
                Expression::CallExpression(call)
                    if matches!(
                        &call.callee,
                        Expression::StaticMemberExpression(m)
                            if m.property.name.as_str() == "exec"
                    )
            );
            if rhs_is_exec {
                if let Some(SimpleAssignmentTarget::AssignmentTargetIdentifier(id)) =
                    a.left.as_simple_assignment_target()
                {
                    self.ctx
                        .regex_exec_targets
                        .borrow_mut()
                        .insert(id.name.to_string());
                }
            }
            walk::walk_assignment_expression(self, a);
        }
        fn visit_variable_declarator(&mut self, d: &VariableDeclarator<'a>) {
            if let Some(Expression::RegExpLiteral(lit)) = &d.init {
                if lit.regex.flags.contains(RegExpFlags::G) {
                    if let Some(name) = d.id.get_identifier_name() {
                        self.ctx
                            .regex_global_locals
                            .borrow_mut()
                            .insert(name.to_string());
                    }
                }
            }
            walk::walk_variable_declarator(self, d);
        }
    }
    let mut scan = Scan { ctx };
    for s in stmts {
        scan.visit_statement(s);
    }

    // N42: regex `lastIndex` cursors whose FIRST occurrence in source order
    // is a WRITE (`spanEndPattern.lastIndex = endIndex;` before its exec
    // loop). A synthesized `= 0` initialiser is then a dead assignment —
    // emit a bare `let mut x_li: i64;` instead (JS has no readable init
    // either). Cursors read before any write (spanStartPattern) keep `= 0`.
    //
    // Textual check on the JS source: both `.lastIndex` sites are spelled
    // `<recv>.lastIndex`, and the receiver names in this set are regex
    // bindings (no shadowing); a trailing `=` (not `==`) marks a write.
    let receivers: Vec<String> = ctx.regex_exec_receivers.borrow().iter().cloned().collect();
    for name in receivers {
        let needle = format!("{name}.lastIndex");
        let Some(pos) = ctx.source.find(&needle) else {
            continue;
        };
        let after = &ctx.source[pos + needle.len()..];
        let after = after.trim_start();
        if after.starts_with('=') && !after.starts_with("==") {
            ctx.regex_li_write_first.borrow_mut().insert(name);
        }
    }
}

/// Collect every `function` declaration reachable through block/if/try
/// structure (NOT descending into a collected fn's own body for sibling
/// collection — nested-inside-nested declarations are visited via the
/// recursion here).
fn collect_fn_decls<'a>(stmts: &'a [Statement<'a>], out: &mut Vec<&'a Function<'a>>) {
    for s in stmts {
        match s {
            Statement::FunctionDeclaration(fd) => {
                out.push(fd);
                if let Some(b) = fd.body.as_deref() {
                    collect_fn_decls(&b.statements, out);
                }
            }
            Statement::BlockStatement(b) => collect_fn_decls(&b.body, out),
            Statement::IfStatement(i) => {
                collect_fn_decls(std::slice::from_ref(&i.consequent), out);
                if let Some(alt) = &i.alternate {
                    collect_fn_decls(std::slice::from_ref(alt), out);
                }
            }
            Statement::TryStatement(t) => {
                collect_fn_decls(&t.block.body, out);
                if let Some(h) = t.handler.as_deref() {
                    collect_fn_decls(&h.body.body, out);
                }
                if let Some(fin) = t.finalizer.as_deref() {
                    collect_fn_decls(&fin.body, out);
                }
            }
            _ => {}
        }
    }
}

/// N23b — is this statement the thunk's single `return await <cb>();`?
/// (pub: the expansion frame check in `stmt.rs` uses it.)
pub fn is_await_thunk_return_stmt(ret: &ReturnStatement<'_>, cb: &str) -> bool {
    ret.argument
        .as_ref()
        .and_then(|e| match e {
            Expression::AwaitExpression(aw) => Some(&aw.argument),
            _ => None,
        })
        .and_then(|e| match e {
            Expression::CallExpression(call) => Some(call),
            _ => None,
        })
        .is_some_and(|call| {
            matches!(&call.callee, Expression::Identifier(id)
                if id.name.as_str() == cb && call.arguments.is_empty())
        })
}

/// N23b — the call-site hook: expand a registered await-thunk.
///
/// Matches `return await <thunk>(a0, .., an, async () => { .. })`. Emits:
///
/// ```text
/// let p0 = <a0>;                        // thunk params, typed by their args
/// ...
/// <thunk body statements>               // translated at the call site
///   — the single `return await cb();` is replaced by the callback body's
///     statements; the callback's and the thunk's own `return`s stay
///     function-level returns (JS: both results ARE the enclosing fn's
///     result, so a surrounding try/finally still runs its finalizer).
/// ```
///
/// Anything that does not match the shape returns None (the caller keeps
/// its normal path — which for a registered thunk errors out fail-closed).
pub fn try_expand_await_thunk_return(
    ret: &ReturnStatement<'_>,
    ctx: &RouteCtx<'_>,
    scope: &mut Scope,
) -> Result<Option<String>, TranslateError> {
    let Some(expr) = ret.argument.as_ref() else {
        return Ok(None);
    };
    let Expression::AwaitExpression(aw) = expr else {
        return Ok(None);
    };
    let Expression::CallExpression(call) = &aw.argument else {
        return Ok(None);
    };
    let Expression::Identifier(callee) = &call.callee else {
        return Ok(None);
    };
    let Some(thunk) = ctx.thunk_awaits.borrow().get(callee.name.as_str()).cloned() else {
        return Ok(None);
    };
    // Arity must line up exactly: the last argument is the async no-arg
    // callback, the rest bind the thunk's params positionally.
    if call.arguments.len() != thunk.params.len() {
        return Err(TranslateError::unsupported(
            "await_thunk_arity",
            format!(
                "`{}` expects {} args, call passes {}",
                thunk.js_name,
                thunk.params.len(),
                call.arguments.len()
            ),
        ));
    }
    let (cb_arg, js_args) = call.arguments.split_last().unwrap();
    let Expression::ArrowFunctionExpression(cb_arrow) =
        cb_arg.as_expression().ok_or_else(|| {
            TranslateError::unsupported(
                "await_thunk_cb",
                format!("`{}`'s last argument must be an async arrow", thunk.js_name),
            )
        })?
    else {
        return Err(TranslateError::unsupported(
            "await_thunk_cb",
            format!("`{}`'s last argument must be an async arrow", thunk.js_name),
        ));
    };
    if !cb_arrow.r#async || !cb_arrow.params.items.is_empty() {
        return Err(TranslateError::unsupported(
            "await_thunk_cb_shape",
            format!(
                "`{}`'s callback must be a no-arg async arrow",
                thunk.js_name
            ),
        ));
    }
    let cb_body = cb_arrow.get_function_body().ok_or_else(|| {
        TranslateError::unsupported(
            "await_thunk_cb_body",
            format!("`{}`'s callback has no body", thunk.js_name),
        )
    })?;

    // --- bind the thunk's params to the call-site arguments ---
    // No JSON marshalling: the binding inherits the argument's Rust shape
    // directly (the expansion is textual, JS parameter-passing semantics).
    scope.push();
    let mut out = String::new();
    for (p, arg) in thunk.params.iter().zip(js_args.iter()) {
        let Some(ae) = arg.as_expression() else {
            return Err(TranslateError::unsupported(
                "await_thunk_arg",
                format!("`{}` argument is not an expression", thunk.js_name),
            ));
        };
        let v = super::expr::translate_expr(ae, ctx, scope)?;
        let kind = match v.ty {
            JsType::Str => VarKind::Str,
            JsType::Num => VarKind::Num,
            JsType::Float => VarKind::Float,
            JsType::Bool => VarKind::Bool,
            JsType::OptStr => VarKind::OptStr,
            JsType::OptNum => VarKind::OptNum,
            _ => VarKind::JsonValue,
        };
        let rn = ctx.rust_name(p);
        // JS passes values; the caller may still use its own variable after
        // the call (routes/46.js: the `finally { unLock(clientId, ..) }`
        // reads `clientId` again) — non-Copy bindings clone.
        let bound = match v.ty {
            JsType::Num | JsType::Float | JsType::Bool => v.code.clone(),
            _ => format!("({}).clone()", v.code),
        };
        out.push_str(&format!("    let {rn} = {bound};\n"));
        scope.declare(p, kind);
    }

    // --- expand the thunk body ---
    // The callback replacement is driven by the `thunk_cb_expanding` frame:
    // a `return await <cb>();` at ANY depth of the expansion (top level or
    // inside the thunk's if/else arms — routes/46.js L450-451) is replaced
    // by the callback body's PRE-TRANSLATED statements (translated once
    // here, at the call-site scope — the text is depth-independent and the
    // callback's `return`s stay function-level).
    scope.push();
    let mut cb_code = String::new();
    for cs in cb_body.statements.iter() {
        cb_code.push_str(&super::stmt::translate_stmt(cs, ctx, scope, &None)?);
    }
    scope.pop();
    *ctx.thunk_cb_expanding.borrow_mut() = Some((thunk.cb_param.clone(), cb_code));
    let result = (|| -> Result<(), TranslateError> {
        for s in thunk.body.statements.iter() {
            out.push_str(&super::stmt::translate_stmt(s, ctx, scope, &None)?);
        }
        Ok(())
    })();
    *ctx.thunk_cb_expanding.borrow_mut() = None;
    result?;
    scope.pop();
    Ok(Some(out))
}

/// Rust ident of a function's own name (used as the local/hoist key).
fn fn_local(shape: FnShape<'_>) -> String {
    crate::symbol_table::snake(shape.js_name)
}

/// N19: recognise a thunk COMBINATOR by its body shape.
///
/// The combinators of the corpus (`tempFuncIf` / `tempFuncList`) are nested
/// functions whose function VALUE never escapes: the only thing they do is
/// call a thunk parameter once and hand back a string. Because the shape is
/// fixed, the call site can fold the whole call into an `if` / `map` block
/// (see the remaining-translation plan §3.1, private corpus archive) instead
/// of hoisting a helper that would need a runtime callback.
///
/// Recognition is by SHAPE, never by name — routes/178.js and routes/54.js
/// spell the parameters differently (`is, script` vs `condition, callback`).
/// Everything that does not match keeps the normal path (hoist + call), so a
/// miss costs the benefit, never correctness.
pub fn detect_thunk_combinator(shape: &FnShape<'_>) -> Option<ThunkKind> {
    let body = shape.body?;
    let params: Vec<String> = shape
        .params
        .items
        .iter()
        .filter_map(|p| p.pattern.get_identifier_name())
        .map(|n| n.to_string())
        .collect();
    // --- N24 fix-replace: `loopReplace(text, regx, fn)` — repeat
    // `text.replace(regx, fn)` until the result stops changing. Shape:
    // stmt 0 `let result = p0.replace(p1, p2)`, stmt 1
    // `if (result === p0) { return result; }`, stmt 2
    // `return <self>(result, p1, p2)` (the self-call name is not checked —
    // the shape is exact enough).
    if params.len() == 3 {
        let stmts = &body.statements;
        if stmts.len() == 3 {
            // stmt 0: `let result = p0.replace(p1, p2)`
            if let Statement::VariableDeclaration(decl) = &stmts[0] {
                if decl.declarations.len() == 1 {
                    let d = &decl.declarations[0];
                    let dn = d.id.get_identifier_name();
                    let (Some(dn), Some(init)) = (dn, d.init.as_ref()) else {
                        return None;
                    };
                    if let Expression::CallExpression(rep) = init {
                        if let Expression::StaticMemberExpression(m) = &rep.callee {
                            if m.property.name.as_str() == "replace"
                                && m.object.is_specific_id(&params[0])
                                && rep.arguments.len() == 2
                                && rep.arguments.iter().any(|a| {
                                    a.as_expression()
                                        .is_some_and(|e| e.is_specific_id(&params[1]))
                                })
                                && rep.arguments.iter().any(|a| {
                                    a.as_expression()
                                        .is_some_and(|e| e.is_specific_id(&params[2]))
                                })
                            {
                                // stmt 1: `if (result === p0) { return result; }`
                                if let Statement::IfStatement(if_stmt) = &stmts[1] {
                                    let strict = matches!(
                                        &if_stmt.test,
                                        Expression::BinaryExpression(b)
                                            if b.operator
                                                == oxc::syntax::operator::BinaryOperator::StrictEquality
                                                && b.left.is_specific_id(dn.as_str())
                                                && b.right.is_specific_id(&params[0])
                                    );
                                    let rets_result = matches!(
                                        &if_stmt.consequent,
                                        Statement::BlockStatement(bl)
                                            if bl.body.len() == 1
                                                && matches!(
                                                    &bl.body[0],
                                                    Statement::ReturnStatement(r)
                                                        if r.argument.as_ref()
                                                            .is_some_and(|e| e.is_specific_id(dn.as_str()))
                                                )
                                    );
                                    if strict && rets_result {
                                        // stmt 2: `return <self>(result, p1, p2)`
                                        if let Statement::ReturnStatement(tail) = &stmts[2] {
                                            if let Some(Expression::CallExpression(call)) =
                                                tail.argument.as_ref()
                                            {
                                                let arg_ids: Vec<bool> = call
                                                    .arguments
                                                    .iter()
                                                    .map(|a| {
                                                        a.as_expression().is_some_and(|e| {
                                                            e.is_specific_id(dn.as_str())
                                                                || e.is_specific_id(&params[1])
                                                                || e.is_specific_id(&params[2])
                                                        })
                                                    })
                                                    .collect();
                                                if arg_ids.len() == 3 && arg_ids.iter().all(|b| *b)
                                                {
                                                    return Some(ThunkKind::FixReplace);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        return None;
    }
    if params.len() != 2 {
        return None;
    }
    let stmts = &body.statements;
    if stmts.len() != 2 {
        return None;
    }
    // stmt 0: `if (<test>) { return <expr>; }`
    let Statement::IfStatement(if_stmt) = &stmts[0] else {
        return None;
    };
    let Statement::BlockStatement(consequent) = &if_stmt.consequent else {
        return None;
    };
    if consequent.body.len() != 1 {
        return None;
    }
    let Statement::ReturnStatement(ret) = &consequent.body[0] else {
        return None;
    };
    let ret_expr = ret.argument.as_ref()?;
    // stmt 1: `return "";`
    let Statement::ReturnStatement(tail) = &stmts[1] else {
        return None;
    };
    let Some(Expression::StringLiteral(tail_lit)) = tail.argument.as_ref() else {
        return None;
    };
    if !tail_lit.value.is_empty() {
        return None;
    }

    // --- thunk-if: `if (p0) { return p1(); }` ---
    if let Expression::Identifier(cond) = &if_stmt.test {
        if cond.name.as_str() == params[0] {
            if let Expression::CallExpression(call) = ret_expr {
                if call.arguments.is_empty() {
                    if let Expression::Identifier(callee) = &call.callee {
                        if callee.name.as_str() == params[1] {
                            return Some(ThunkKind::If);
                        }
                    }
                }
            }
        }
        return None;
    }

    // --- thunk-map: `if (a && Array.isArray(a)) { return a.map((i, x) =>
    //     c(i, x)).join(''); }` ---
    // (`&&` is a LogicalExpression node in oxc, not a BinaryExpression.)
    let Expression::LogicalExpression(logical) = &if_stmt.test else {
        return None;
    };
    if logical.operator != oxc::syntax::operator::LogicalOperator::And {
        return None;
    }
    let Expression::Identifier(left) = &logical.left else {
        return None;
    };
    if left.name.as_str() != params[0] {
        return None;
    }
    // right: `Array.isArray(a)`
    let Expression::CallExpression(is_arr) = &logical.right else {
        return None;
    };
    let Expression::StaticMemberExpression(is_arr_member) = &is_arr.callee else {
        return None;
    };
    if is_arr_member.object.is_specific_id("Array")
        && is_arr_member.property.name.as_str() == "isArray"
    {
        let Some(Expression::Identifier(arg)) =
            is_arr.arguments.first().and_then(|a| a.as_expression())
        else {
            return None;
        };
        if arg.name.as_str() != params[0] {
            return None;
        }
    } else {
        return None;
    }
    // consequent: `a.map((i, x) => c(i, x)).join('')`
    let Expression::CallExpression(join_call) = ret_expr else {
        return None;
    };
    let Expression::StaticMemberExpression(join_member) = &join_call.callee else {
        return None;
    };
    if join_member.property.name.as_str() != "join" {
        return None;
    }
    let Expression::CallExpression(map_call) = &join_member.object else {
        return None;
    };
    let Expression::StaticMemberExpression(map_member) = &map_call.callee else {
        return None;
    };
    if map_member.property.name.as_str() != "map" {
        return None;
    }
    let Expression::Identifier(map_recv) = &map_member.object else {
        return None;
    };
    if map_recv.name.as_str() != params[0] {
        return None;
    }
    // the map callback: `(i, x) => c(i, x)` with `c` == the second parameter
    let cb_expr = map_call.arguments.first().and_then(|a| a.as_expression())?;
    let Expression::ArrowFunctionExpression(arrow) = cb_expr else {
        return None;
    };
    if arrow.params.items.len() != 2 {
        return None;
    }
    let cb_params: Vec<String> = arrow
        .params
        .items
        .iter()
        .filter_map(|p| p.pattern.get_identifier_name())
        .map(|n| n.to_string())
        .collect();
    if cb_params.len() != 2 {
        return None;
    }
    let thunk_call = arrow.body.as_expression()?;
    let Expression::CallExpression(thunk_call) = thunk_call else {
        return None;
    };
    let Expression::Identifier(thunk_callee) = &thunk_call.callee else {
        return None;
    };
    if thunk_callee.name.as_str() != params[1] {
        return None;
    }
    let arg_names: Vec<String> = thunk_call
        .arguments
        .iter()
        .filter_map(|a| a.as_expression())
        .map(|a| match a {
            Expression::Identifier(id) => id.name.to_string(),
            _ => String::new(),
        })
        .collect();
    if arg_names != cb_params {
        return None;
    }
    Some(ThunkKind::List)
}

/// Collect every name a binding pattern introduces (recursively).
fn collect_pattern_names(pattern: &BindingPattern<'_>, out: &mut HashSet<String>) {
    match pattern {
        BindingPattern::BindingIdentifier(id) => {
            out.insert(id.name.to_string());
        }
        BindingPattern::ObjectPattern(obj) => {
            for prop in &obj.properties {
                collect_pattern_names(&prop.value, out);
            }
            if let Some(rest) = &obj.rest {
                collect_pattern_names(&rest.argument, out);
            }
        }
        BindingPattern::ArrayPattern(arr) => {
            for el in arr.elements.iter().flatten() {
                collect_pattern_names(el, out);
            }
            if let Some(rest) = &arr.rest {
                collect_pattern_names(&rest.argument, out);
            }
        }
        BindingPattern::AssignmentPattern(ap) => collect_pattern_names(&ap.left, out),
    }
}

#[allow(clippy::type_complexity)]
fn build_planned<'a>(
    shape: FnShape<'a>,
    inherited: &HashSet<String>,
) -> (
    PlannedFn<'a>,
    BTreeSet<String>,
    HashSet<String>,
    HashSet<String>,
) {
    let (nested, needed, own, callees) = build_scope(shape, inherited);
    let plan = PlannedFn {
        js_name: shape.js_name.to_string(),
        local: fn_local(shape),
        shape,
        js_param_count: shape.params.items.len(),
        free: Vec::new(),
        callees: Vec::new(),
        nested,
    };
    (plan, needed, own, callees)
}

/// Analyze one function scope: returns its direct nested fn plans (free vars
/// resolved), the names THIS scope reads from its enclosing scopes (before the
/// sibling-forwarding fixpoint; see `needed` out-param), the names it declares,
/// and the set of names it INVOKES (call callees in its own body — the input
/// the sibling-forwarding fixpoint needs).
#[allow(clippy::type_complexity)]
fn build_scope<'a>(
    shape: FnShape<'a>,
    inherited: &HashSet<String>,
) -> (
    Vec<PlannedFn<'a>>,
    BTreeSet<String>,
    HashSet<String>,
    HashSet<String>,
) {
    let Some(body) = shape.body else {
        return (Vec::new(), BTreeSet::new(), HashSet::new(), HashSet::new());
    };
    let stmts = &body.statements;

    // ---- names declared in THIS scope (params + body declarations) ----
    let mut own: HashSet<String> = HashSet::new();
    for p in &shape.params.items {
        collect_pattern_names(&p.pattern, &mut own);
    }
    let mut decls = DeclCollector::default();
    decls.visit_statements(stmts);
    own.extend(decls.names);

    // ---- direct nested fn declarations ----
    let mut decl_fns = NestedDeclCollector::default();
    decl_fns.visit_statements(stmts);
    let mut own_fn_names: HashSet<String> = HashSet::new();
    for f in &decl_fns.shapes {
        own_fn_names.insert(fn_local(*f));
    }

    // ---- identifier references in this fn's own body (closures included) ----
    // Direct nested fn DECLARATIONS are skipped: each is a separate unit whose
    // identifiers belong to its own analysis (this fn's refs must not include
    // a nested fn's body reads, or every name a nested fn touches would look
    // like a capture of THIS scope).
    // N22e: the walk is lexical — the fn-base scope is seeded with the fn's
    // own params and its hoisted nested-fn names (`var` names are collected
    // inside scan_body); block/catch/closure scopes push. Unresolved reads
    // AND assignment targets land in `refs.free`.
    let mut refs = RefCollector::default();
    let mut seed: HashSet<String> = shape
        .params
        .items
        .iter()
        .filter_map(|p| p.pattern.get_identifier_name())
        .map(|s| s.to_string())
        .collect();
    seed.extend(own_fn_names.iter().cloned());
    refs.scan_body(stmts, seed);

    // Names visible where direct children are defined/called.
    let mut visible: HashSet<String> = inherited.clone();
    visible.extend(own.iter().cloned());

    // ---- children (recursive, depth first) ----
    // `kids[i] = (plan, needed, own_of_child, callees_of_child)`. `needed` is
    // the child's free set *before* sibling forwarding; `callees_of_child` is
    // the set of names the child INVOKES (the forwarding fixpoint input —
    // it must not be conflated with `needed`, which holds free names too).
    #[allow(clippy::type_complexity)]
    let mut kids: Vec<(
        PlannedFn<'a>,
        BTreeSet<String>,
        HashSet<String>,
        HashSet<String>,
    )> = decl_fns
        .shapes
        .iter()
        .map(|f| build_planned(*f, &visible))
        .collect();

    // ---- fixpoint: calling a sibling forwards that sibling's free vars ----
    // A nested fn that invokes a sibling must itself receive (and forward) the
    // sibling's captures: the call site inside it can only supply values it
    // holds. Iterate to a fixed point — the forwarded set grows the receiving
    // sibling's own free set, which may in turn need forwarding further out.
    //
    // Matching is on the JS NAME: `kids[i].3` holds the raw callee identifiers
    // seen in that child's body (`getPdfCreateParams`), while `p.local` is the
    // snake_cased Rust ident (`get_pdf_create_params`).
    let sib_js_names: Vec<String> = kids.iter().map(|(p, _, _, _)| p.js_name.clone()).collect();
    loop {
        let mut changed = false;
        for i in 0..kids.len() {
            let callees: Vec<String> = kids[i].3.iter().cloned().collect();
            for callee in callees {
                let Some(j) = sib_js_names.iter().position(|n| *n == callee) else {
                    continue;
                };
                if j == i {
                    continue; // self-recursion: no forwarding needed
                }
                let forwarded: Vec<String> = kids[j]
                    .1
                    .iter()
                    .filter(|v| visible.contains(*v) && !kids[i].2.contains(*v))
                    .cloned()
                    .collect();
                for v in forwarded {
                    if kids[i].1.insert(v) {
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    // ---- finalize children: free list = (need ∩ visible) ----
    // N22e: the old `−own_of_child` guard is gone — it assumed the child's
    // bindings shadow at ANY depth, which hid real captures written before
    // a same-name `let` in a later block (create_intenorder `getParams`
    // `params`). The lexical walk already resolved child-locals.
    // N33 (2026-11-13, create_workbench531 queryHouse): a sibling fn's NAME
    // is never a capture. The child's RefCollector keeps the callee of a
    // sibling call (`match(v, alias, target)` inside `unitMatch`) in its
    // free set — the sibling is declared in THIS scope, so the name was not
    // resolvable from the child's own lexical stack. But materialising it
    // emits a phantom capture (`_match` popped from `args`) whose call-site
    // marshalling (`r#match.to_string()`) references a name that does not
    // exist there — the call site lowers the callee to a direct hoisted
    // helper call (emit_nested_call), never reading a variable. Filter by
    // JS name (own_fn_names holds snake-local names, which fail to match
    // multi-word JS names anyway).
    let own_js_fns: HashSet<String> = decl_fns
        .shapes
        .iter()
        .map(|f| f.js_name.to_string())
        .collect();
    let mut children: Vec<PlannedFn<'a>> = Vec::new();
    for (mut plan, needed, _own_of_child, callees_of_child) in kids {
        plan.free = needed
            .iter()
            .filter(|v| visible.contains(*v) && !own_js_fns.contains(*v))
            .cloned()
            .collect();
        plan.callees = callees_of_child.into_iter().collect();
        children.push(plan);
    }

    // ---- what THIS scope needs from above ----
    // N22e: `refs.free` already excludes everything that resolves lexically
    // inside this body — the old `−own −bound` guards (bind-anywhere
    // imprecision) are subsumed by the scope-aware walk.
    // N33: sibling-fn names drop out here too (same JS-name filter — the
    // legacy `own_fn_names` snake matching only ever worked for
    // single-word names).
    let mut needed: BTreeSet<String> = refs
        .free
        .iter()
        .filter(|r| !own_js_fns.contains(*r) && !own_fn_names.contains(*r))
        .cloned()
        .collect();
    for c in &children {
        if refs.names.contains(&c.local) {
            for v in &c.free {
                if !own.contains(v) {
                    needed.insert(v.clone());
                }
            }
        }
    }
    (children, needed, own, refs.callees)
}

/// Names introduced by declarations in one function body: `let`/`const`/`var`
/// bindings (all block depths), catch params, `for` heads. Never descends into
/// functions or closures — their locals belong to them.
#[derive(Default)]
struct DeclCollector {
    names: HashSet<String>,
}

impl<'a> Visit<'a> for DeclCollector {
    fn visit_binding_pattern(&mut self, it: &BindingPattern<'a>) {
        collect_pattern_names(it, &mut self.names);
    }

    // N20: `for (let i = 0; ...)` / `for (const f of ..)` / `for (const k
    // in ..)` — the loop head DECLARES a scope name. The default walk did
    // not reach these binding patterns, so `i` looked like a FREE variable
    // of any fn containing such a loop and the sibling-forwarding fixpoint
    // pushed the capture up the whole chain (routes/112 `rollback` was
    // called with a stray `i` argument that the entry call sites could not
    // even name).
    fn visit_for_statement(&mut self, it: &ForStatement<'a>) {
        if let Some(ForStatementInit::VariableDeclaration(decl)) = &it.init {
            for d in &decl.declarations {
                collect_pattern_names(&d.id, &mut self.names);
            }
        }
        walk::walk_for_statement(self, it);
    }
    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
        if let ForStatementLeft::VariableDeclaration(decl) = &it.left {
            for d in &decl.declarations {
                collect_pattern_names(&d.id, &mut self.names);
            }
        }
        walk::walk_for_of_statement(self, it);
    }
    fn visit_for_in_statement(&mut self, it: &ForInStatement<'a>) {
        if let ForStatementLeft::VariableDeclaration(decl) = &it.left {
            for d in &decl.declarations {
                collect_pattern_names(&d.id, &mut self.names);
            }
        }
        walk::walk_for_in_statement(self, it);
    }

    fn visit_function(&mut self, _it: &Function<'a>, _flags: ScopeFlags) {}

    fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'a>) {}

    fn visit_class(&mut self, _it: &Class<'a>) {}
}

/// The direct nested function declarations of one function body.
///
/// Two JS spellings are local functions:
/// - `function name(...) {...}` — a `FunctionDeclaration`;
/// - `const name = (...) => {...}` / `const name = async (...) => {...}` —
///   a `VariableDeclaration` whose initializer is an arrow function. This is
///   the most common way corpus code writes a local helper (routes/120
///   `const getValueByName = (name) => {...}`), and translate_expr has no
///   value form for an arrow, so it must be hoisted like a declaration.
#[derive(Default)]
struct NestedDeclCollector<'a> {
    shapes: Vec<FnShape<'a>>,
}
impl<'a> Visit<'a> for NestedDeclCollector<'a> {
    fn visit_statement(&mut self, it: &Statement<'a>) {
        match it {
            Statement::FunctionDeclaration(fd) => {
                let fd = self.alloc(&**fd);
                self.shapes.push(FnShape {
                    js_name: fd.id.as_ref().map(|i| i.name.as_str()).unwrap_or(""),
                    params: &fd.params,
                    body: fd.body.as_deref(),
                });
            }
            Statement::VariableDeclaration(vd) => {
                let vd = self.alloc(&**vd);
                for decl in &vd.declarations {
                    // Only a plain identifier binding, initialised by an
                    // arrow function. Destructuring / re-assignable / other
                    // initialisers keep their existing lowering.
                    let Some(name) = decl.id.get_identifier_name() else {
                        continue;
                    };
                    let Some(Expression::ArrowFunctionExpression(arrow)) = decl.init.as_ref()
                    else {
                        continue;
                    };
                    // Only the block-body form is a hoistable local function;
                    // a concise body (`x => x + 1`) is a pure expression and
                    // keeps its own lowering.
                    let ArrowFunctionBody::FunctionBody(body) = &arrow.body else {
                        continue;
                    };
                    self.shapes.push(FnShape {
                        js_name: name.as_str(),
                        params: self.alloc(&arrow.params),
                        body: Some(self.alloc(body)),
                    });
                }
            }
            _ => walk::walk_statement(self, it),
        }
    }

    fn visit_function(&mut self, _it: &Function<'a>, _flags: ScopeFlags) {}

    fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'a>) {}
}

/// Identifier references in one function body, plus the names it INVOKES.
/// Direct nested fn declarations are skipped (hoisted as separate units);
/// closures ARE descended into.
///
/// N22e: references (reads AND assignment targets) resolve through a
/// LEXICAL scope stack — block/catch scopes push; `var` declarations,
/// direct nested fn declarations and the fn's own params hoist to the
/// fn-base scope. A reference that resolves to no local binding is a
/// CAPTURE (`free`). The old bound-anywhere rule hid real captures behind
/// a same-name shadow in a sibling block (create_intenorder `getParams`:
/// `params = {...}` writes the OUTER binding at L364 while
/// `let params = {...}` shadows in a later block at L428, so `params` was
/// wrongly treated as bound and the assignment hit `assign_undeclared`).
#[derive(Default)]
struct RefCollector {
    names: HashSet<String>,
    /// Names appearing as a bare-identifier call callee in this body.
    callees: HashSet<String>,
    /// Lexically unresolved references — the capture set.
    free: HashSet<String>,
    scopes: Vec<HashSet<String>>,
}

impl RefCollector {
    /// Scan a fn body: seed the fn-base scope (params + hoisted direct
    /// nested fn names + `var` names — JS hoists all three to fn scope),
    /// then walk block-lexically.
    fn scan_body<'a>(
        &mut self,
        stmts: &oxc::allocator::ArenaVec<Statement<'a>>,
        seed: impl IntoIterator<Item = String>,
    ) {
        let mut base: HashSet<String> = seed.into_iter().collect();
        let mut vars = VarHoistCollector::default();
        vars.visit_statements(stmts);
        base.extend(vars.names);
        self.scopes.push(base);
        self.visit_statements(stmts);
        self.scopes.pop();
    }

    fn resolves(&self, name: &str) -> bool {
        self.scopes.iter().any(|s| s.contains(name))
    }
}

/// `var` declarator names anywhere in a body (JS hoists them to fn scope),
/// not descending into functions/closures.
#[derive(Default)]
struct VarHoistCollector {
    names: HashSet<String>,
}
impl<'a> Visit<'a> for VarHoistCollector {
    fn visit_statement(&mut self, it: &Statement<'a>) {
        match it {
            Statement::VariableDeclaration(vd) if vd.kind == VariableDeclarationKind::Var => {
                for d in &vd.declarations {
                    collect_pattern_names(&d.id, &mut self.names);
                }
            }
            _ => walk::walk_statement(self, it),
        }
    }
    fn visit_function(&mut self, _it: &Function<'a>, _flags: ScopeFlags) {}
    fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'a>) {}
}

impl<'a> Visit<'a> for RefCollector {
    // N41: statements after an unconditional `throw` / `return` at the same
    // block level are UNREACHABLE — JS never evaluates them, so their
    // identifiers must not feed the capture fixpoint. create_workbench531's
    // deprecated `createOrder841_01` is `throw ..; const originParam =
    // JSON.parse(JSON.stringify(ctxObj)); ...` — scanning the dead tail
    // materialised `ctx`/`ctxObj`/`staff_code` as P5a capture parameters
    // (3 unused-variable warnings) for a helper that only ever throws.
    fn visit_statements(&mut self, it: &oxc::allocator::ArenaVec<Statement<'a>>) {
        for s in it {
            self.visit_statement(s);
            if matches!(
                s,
                Statement::ThrowStatement(_) | Statement::ReturnStatement(_)
            ) {
                break;
            }
        }
    }

    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        let name = it.name.to_string();
        self.names.insert(name.clone());
        if !self.resolves(&name) {
            self.free.insert(name);
        }
    }

    // N20: closure PARAMS bind inside the closure (`tempFunc.list(upsertPhones,
    // i => \`..${i}..\`)`, routes/112 updatePhone) — without this the
    // callback parameter looks like a free variable and the sibling
    // forwarding fixpoint pushes a phantom capture up the whole call chain.
    fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
        let name = it.name.to_string();
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name);
        }
    }

    // N22e: an assignment-target identifier (`x = ..` / `x++` / `for (x of ..)`)
    // is NOT an IdentifierReference in oxc — the plain walk never saw it, so
    // capture writes (create_intenorder `params = {...}` inside getParams)
    // were invisible to the planner.
    fn visit_simple_assignment_target(&mut self, it: &SimpleAssignmentTarget<'a>) {
        if let SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = it {
            let name = id.name.to_string();
            self.names.insert(name.clone());
            if !self.resolves(&name) {
                self.free.insert(name);
            }
            return; // a bare identifier target has nothing to walk
        }
        walk::walk_simple_assignment_target(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if let Expression::Identifier(id) = &it.callee {
            self.callees.insert(id.name.to_string());
        }
        walk::walk_call_expression(self, it);
    }

    // Closures keep their own lexical scope: their params (and their
    // `var`/let bindings) must not leak into sibling blocks of the
    // enclosing body.
    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.scopes.push(HashSet::new());
        walk::walk_arrow_function_expression(self, it);
        self.scopes.pop();
    }

    // Function EXPRESSIONS (`const f = function() {...}`, callbacks) —
    // direct nested fn DECLARATIONS never reach here (visit_statement
    // skips them; each is a separate hoisting unit).
    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        self.scopes.push(HashSet::new());
        walk::walk_function(self, it, flags);
        self.scopes.pop();
    }

    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        self.scopes.push(HashSet::new());
        walk::walk_block_statement(self, it);
        self.scopes.pop();
    }

    fn visit_catch_clause(&mut self, it: &CatchClause<'a>) {
        self.scopes.push(HashSet::new());
        walk::walk_catch_clause(self, it);
        self.scopes.pop();
    }

    fn visit_statement(&mut self, it: &Statement<'a>) {
        match it {
            Statement::FunctionDeclaration(_) => {}
            _ => walk::walk_statement(self, it),
        }
    }
}

// ---------------------------------------------------------------------------
// Emission
// ---------------------------------------------------------------------------

/// Register a `PlannedFn` tree into the context and emit the hoisted Rust
/// functions, recursively. Returns the concatenated Rust source of every
/// hoisted fn (in declaration order, children after parents).
///
/// `parent` is the qualified name of the enclosing function (the module-qualified
/// unique name for an entry/helper), used to build each hoisted fn's own name:
/// `{parent}__{local}` — the module's nested-name convention.
///
/// The emitted fns are **items nested inside the enclosing handler body**, so
/// they receive `host` as a parameter and call each other directly (Rust nested
/// `async fn`s cannot capture, which is exactly the JS-scope-as-parameters
/// lowering this pass implements).
pub fn emit_hoisted<'a>(
    ctx: &mut RouteCtx<'a>,
    parent: &str,
    plans: &[PlannedFn<'a>],
    source: &str,
    // N36 (routes/13过收费成功): a nested fn may call `load(code, fields)`
    // with the FILE-level `const fields`; thread the enclosing translation's
    // literal down so the hoisted body inlines it (it was hardcoded None).
    fields_literal: Option<&str>,
) -> Result<String, TranslateError> {
    if plans.is_empty() {
        return Ok(String::new());
    }

    // Frame for this enclosing fn: its direct children become visible to every
    // call site in the body (and to the children's own bodies via their frames).
    let frame: std::collections::HashMap<String, NestedBinding> = plans
        .iter()
        .map(|p| {
            let rust_name = format!("helper_{}", p.global_name(parent));
            let free_kinds = p
                .free
                .iter()
                .map(|fv| free_kind_for_plan(p, fv, source, plans))
                .collect();
            // Batch3 write-through: JS params the child mutates through a
            // member write — its returns carry them, and emit_nested_call
            // unwraps the array back into the caller's locals.
            let writeback_params = nested_writeback_indices(p, source);
            (
                p.js_name.clone(),
                NestedBinding {
                    rust_name,
                    js_arity: p.js_param_count,
                    free: p.free.clone(),
                    free_kinds,
                    writeback_params,
                    writeback_captures: nested_writeback_captures(p, source),
                },
            )
        })
        .collect();
    ctx.nested_scopes.borrow_mut().push(frame);

    let mut out = String::new();
    for p in plans {
        out.push_str(&emit_one(ctx, parent, p, source, plans, fields_literal)?);
    }
    Ok(out)
}

/// Classify one free variable by its use-shape inside `fd`'s body — the same
/// heuristic the parameter binding uses, so definition and call sites agree.
pub(crate) fn free_kind_for(shape: FnShape<'_>, name: &str, source: &str) -> FreeKind {
    let Some(body) = shape.body else {
        return FreeKind::Str;
    };
    let body_text = &source[body.span.start as usize..body.span.end as usize];
    match infer_param_kind(name, body_text) {
        ParamKind::Json => FreeKind::Json,
        ParamKind::Num => FreeKind::Num,
        ParamKind::Str => FreeKind::Str,
    }
}

/// Batch3 write-through: JS param indexes of a planned nested fn whose Json
/// contents the fn mutates through a member write (no plain re-assignment).
/// The same scan the P5a helper path and `helper_writeback_scan` run, so
/// every emitter answers identically for the same shape.
fn nested_writeback_indices(p: &PlannedFn<'_>, source: &str) -> Vec<usize> {
    let Some(body) = p.shape.body else {
        return Vec::new();
    };
    let body_text = &source[body.span.start as usize..body.span.end as usize];
    let (plain, member) = super::stmt::scan_param_writeback(p.shape.params, Some(body));
    let mut out = Vec::new();
    for (i, item) in p.shape.params.items.iter().enumerate() {
        let Some(name) = item.pattern.get_identifier_name() else {
            continue;
        };
        let name = name.to_string();
        if plain.contains(&name) || !member.contains(&name) {
            continue;
        }
        if matches!(infer_param_kind(&name, body_text), super::ParamKind::Json) {
            out.push(i);
        }
    }
    out
}

/// N48-2c: the capture (free-var) write-back set of a planned nested fn —
/// JS names whose CONTENTS the body mutates through a member write:
/// - a DIRECT member write (`cap[k] = ..` / `cap.push(..)` / delete / an
///   in-place sort — the same shapes `scan_names_writeback` classifies),
///   but NOT a plain re-assignment (a rebind redirects the capture away
///   from the caller's object; a write-back would store the wrong one);
/// - an ALIAS write: the corpus's real shape (`const alias = cap[key]`
///   then `alias[k] = ..`) is invisible to the name scan — the pair scan
///   (`scan_alias_write_pairs`) over THIS body records `(alias -> cap)`,
///   and a pair whose source root is one of the fn's captures counts
///   (create_order queryStaff's `staffObj = orderData[objectName]`).
///
/// The emission order rides AFTER the param write-backs
/// (`[ret, wb_params.., wb_captures..]`) — the call-site unwrapper agrees.
fn nested_writeback_captures(p: &PlannedFn<'_>, _source: &str) -> Vec<String> {
    let Some(body) = p.shape.body else {
        return Vec::new();
    };
    let free: Vec<String> = p.free.clone();
    if free.is_empty() {
        return Vec::new();
    }
    let (plain, member) = super::stmt::scan_names_writeback(&free, Some(body));
    let mut out: Vec<String> = free
        .iter()
        .filter(|fv| member.contains(*fv) && !plain.contains(*fv))
        .cloned()
        .collect();
    // Alias write-through: scanned HERE (not off the global install table —
    // the frame is built BEFORE this fn's own hints install, so the global
    // pairs for this body do not exist yet; scanning locally also keeps
    // sibling pairs out).
    let (alias_pairs, _) = super::stmt::scan_alias_write_pairs(&body.statements);
    for (_alias, source_root) in alias_pairs {
        if free.contains(&source_root)
            && !out.contains(&source_root)
            && !plain.contains(&source_root)
        {
            out.push(source_root);
        }
    }
    out
}

/// Batch3: the planned children's write-back table (JS name -> entries),
/// computed BEFORE `emit_hoisted` pushes its scope frame. The entry/helper
/// body pre-scans (`install_body_hints`) run before that frame exists, so
/// the write-back call-root scan resolves nested callees through this
/// table instead of `lookup_nested`.
/// N48-2c: each entry also carries the child's CAPTURE write-back names —
/// those assign into the CALLER's same-named bindings (the caller's decl
/// needs `let mut` for the machine write).
pub(crate) fn nested_writeback_table<'a>(
    plans: &[PlannedFn<'a>],
    source: &str,
) -> std::collections::HashMap<String, crate::rust_translator::stmt::WbEntry> {
    plans
        .iter()
        .map(|p| {
            (
                p.js_name.clone(),
                crate::rust_translator::stmt::WbEntry {
                    params: nested_writeback_indices(p, source),
                    captures: nested_writeback_captures(p, source),
                },
            )
        })
        .filter(|(_, w)| !w.is_empty())
        .collect()
}

/// [`free_kind_for`] widened over a plan's FORWARDED captures: a fn that only
/// passes a free var on to a nested/sibling helper has no use-shape evidence
/// of its own (bare identifier → Str default), but the consumer's body may
/// read it as JSON (`NUMBER_CARDS.includes(..)` two helpers down). The kind
/// must be at least as wide as every consumer's, or the intermediate binding
/// (`let fv: String = json_to_js_string(..)`) destroys the value in transit.
/// Consumers are the plan's own children AND the siblings it calls (the
/// sibling-forwarding fixpoint puts their captures in `plan.free`).
fn free_kind_for_plan(
    p: &PlannedFn<'_>,
    fv: &str,
    source: &str,
    plans: &[PlannedFn<'_>],
) -> FreeKind {
    fn widest(a: FreeKind, b: FreeKind) -> FreeKind {
        match (a, b) {
            (FreeKind::Json, _) | (_, FreeKind::Json) => FreeKind::Json,
            (FreeKind::Num, FreeKind::Num) => FreeKind::Num,
            (FreeKind::Str, FreeKind::Str) => FreeKind::Str,
            // Mixed scalar evidence — the widest shape wins (FALLBACK rule).
            _ => FreeKind::Json,
        }
    }
    let mut kind = free_kind_for(p.shape, fv, source);
    for child in &p.nested {
        if child.free.iter().any(|f| f == fv) {
            kind = widest(kind, free_kind_for_plan(child, fv, source, plans));
        }
    }
    // Siblings this fn calls: their captures were forwarded INTO `p.free`,
    // so `p`'s binding must carry at least their width too.
    for sib in plans {
        if sib.js_name == p.js_name {
            continue;
        }
        if p.callees.contains(&sib.js_name) && sib.free.iter().any(|f| f == fv) {
            kind = widest(kind, free_kind_for_plan(sib, fv, source, plans));
        }
    }
    kind
}

/// Emit one hoisted fn plus (recursively) its own nested declarations.
fn emit_one<'a>(
    ctx: &mut RouteCtx<'a>,
    parent: &str,
    plan: &PlannedFn<'a>,
    source: &str,
    plans: &[PlannedFn<'a>],
    fields_literal: Option<&str>,
) -> Result<String, TranslateError> {
    let fd = plan.shape;
    let qualified = plan.global_name(parent);
    let rust_fn = format!("helper_{}", qualified);

    // ---- nested children first, so their names resolve in the body below ----
    let children = emit_hoisted(ctx, &qualified, &plan.nested, source, fields_literal)?;

    // N19: a thunk COMBINATOR is registered, not materialised. Its function
    // value never escapes — the call site folds the call into an `if` /
    // `map` block — so hoisting a helper for it would only add a runtime
    // callback the corpus never uses. The registration happens BEFORE the
    // body is translated (children of the enclosing fn are emitted first),
    // so the call site sees the table.
    if let Some(kind) = detect_thunk_combinator(&fd) {
        ctx.thunk_combinators
            .borrow_mut()
            .insert(plan.js_name.clone(), kind);
        return Ok(String::new());
    }

    // N23b: an await-THUNK already pre-registered by `scan_await_thunks`
    // is never materialised — the call site expands it inline.
    if ctx.thunk_awaits.borrow().contains_key(&plan.js_name) {
        return Ok(children);
    }

    // ---- parameters ----
    let Some(body) = fd.body else {
        return Err(TranslateError::unsupported(
            "nested_fn_body",
            format!("`{}` has no body", plan.js_name),
        ));
    };
    // N23b: a thunk reaching emit WITHOUT the pre-scan (lib/func paths
    // translate bodies in one pass) registers here when its captures are
    // empty; otherwise it keeps the normal path (fail-closed: the call
    // site then reports the async-callback argument instead).
    if let Some(cb_param) = detect_await_thunk(&fd) {
        if plan.free.is_empty() && plan.nested.is_empty() {
            ctx.thunk_awaits.borrow_mut().insert(
                plan.js_name.clone(),
                super::env::AwaitThunk {
                    js_name: plan.js_name.clone(),
                    params: fd
                        .params
                        .items
                        .iter()
                        .filter_map(|p| p.pattern.get_identifier_name())
                        .map(|n| n.to_string())
                        .collect(),
                    cb_param,
                    body,
                },
            );
            return Ok(children);
        }
    }
    let body_text = &source[body.span.start as usize..body.span.end as usize];

    let mut params: Vec<(String, ParamKind)> = Vec::new();
    for (i, p) in fd.params.items.iter().enumerate() {
        let Some(name) = p.pattern.get_identifier_name() else {
            return Err(TranslateError::unsupported(
                "nested_param_destructure",
                format!("`{}` param #{}", plan.js_name, i),
            ));
        };
        let name = name.to_string();
        let kind = infer_param_kind(&name, body_text);
        params.push((name, kind));
    }

    // P3-3c-2: this body's artifact-side owner name — `qualified`
    // (`{parent}_{local}`, the same name the hoisted fn dispatches under).
    // Restored at the tail so the ENCLOSING body's translation keeps its
    // own owner (children emit before the parent's body translates).
    let saved_owner = ctx.owner_fn.replace(qualified.clone());
    // Same body pre-scan the entry and helper paths run, hoisted BEFORE the
    // prelude builds: the nested fn's own params gate their `let mut` on the
    // reassignment scan (`ctx.js_mut_needed`), so the hint sets must be
    // populated by then. Without the scan a `let xs = []` declared in a
    // nested fn stays `&[]` (StrArr) and the later `xs.push(obj)` fails as
    // `push_arg_type` — routes/10.js, routes/11.js, func/create_intenorder.js.
    super::stmt::install_body_hints(
        ctx,
        Some(fd.params),
        &body.statements,
        &nested_writeback_table(&plan.nested, source),
        &qualified,
    );

    // N48-2c: the write-back entries of the callees THIS body can reach —
    // its SIBLINGS (the tier's own plans) and its direct CHILDREN. Built
    // from the plans themselves (same function as the emitter's frame, so
    // both sides agree) instead of `nested_scopes.last()`: frames are
    // pushed and never popped, so `last()` is NOT "this fn's children"
    // when the fn has none — it is the ENCLOSING tier's frame, and every
    // sibling capture write-back would over-mute this fn's shadows
    // (workbench531's dozen `ctx_obj` capture preludes, all dangling).
    let reachable_wbs: std::collections::HashMap<String, crate::rust_translator::stmt::WbEntry> = {
        let mut m = std::collections::HashMap::new();
        for p in plans {
            let e = crate::rust_translator::stmt::WbEntry {
                params: nested_writeback_indices(p, source),
                captures: nested_writeback_captures(p, source),
            };
            if !e.is_empty() {
                m.insert(p.js_name.clone(), e);
            }
        }
        for p in &plan.nested {
            let e = crate::rust_translator::stmt::WbEntry {
                params: nested_writeback_indices(p, source),
                captures: nested_writeback_captures(p, source),
            };
            if !e.is_empty() {
                m.insert(p.js_name.clone(), e);
            }
        }
        m
    };
    // Only Json-kind shadows can receive a load: the call-site unwrapper
    // assigns `JsonValue|Extra` (captures) / `+VecStr` (params) targets and
    // DROPS every other kind — a Num/Str shadow marked `mut` would never be
    // written (`let mut ctx_obj: String` dangling). Locals are not in this
    // set: their `mut` rides the span layer installed above.
    let json_shadows: std::collections::HashSet<String> = plan
        .free
        .iter()
        .filter(|fv| matches!(free_kind_for_plan(plan, fv, source, plans), FreeKind::Json))
        .cloned()
        .chain(
            params
                .iter()
                .filter(|(_, k)| matches!(k, ParamKind::Json))
                .map(|(n, _)| n.clone()),
        )
        .collect();

    // Unused-mut kill, LOCAL scope: the capture/param shadows are fn-private
    // bindings (`args.pop()` copies), so their `mut` decision is THIS body's
    // own writes — the shared `ctx.mut_targets` carries the ENTRY body's
    // writes to every same-named binding, which over-mutes a read-only
    // capture shadow (workbench531's `data` capture preludes). The entry
    // scan already guaranteed the OUTER decl is mutable for every write
    // made here; the shadow only needs `mut` for writes made here.
    let own_writes = {
        let mut w =
            crate::rust_translator::stmt::scan_mut_targets(Some(fd.params), &body.statements);
        w.extend(crate::rust_translator::stmt::scan_iter_write_through_roots(
            &body.statements,
        ));
        // Batch3.5 alias write-through: the alias slot write-back assigns
        // into the source binding (`list[i] = item.clone()`) — the capture /
        // param shadow needs `let mut` even though this body never spells an
        // assignment into it.
        w.extend(ctx.alias_write_pairs.borrow().values().cloned());
        // N48-2c: callee write-back targets — a sibling/child's returns
        // assign into THIS fn's bindings at the call site (`x = __wb[k]`,
        // a machine write the JS scans cannot see): each callee's
        // writeback_params map to the call's ARGUMENT roots, and its
        // writeback_captures to same-named bindings. Both filtered to the
        // Json shadows above (the only bindings a load can land in).
        {
            use oxc::ast::ast::{CallExpression, Expression, Statement};
            use oxc::ast_visit::{Visit, walk};
            struct WbScan<'a> {
                frame: &'a std::collections::HashMap<String, crate::rust_translator::stmt::WbEntry>,
                shadows: &'a std::collections::HashSet<String>,
                dead: &'a std::collections::HashSet<(String, u32)>,
                hits: Vec<String>,
            }
            impl<'a> Visit<'a> for WbScan<'_> {
                fn visit_statement(&mut self, it: &Statement<'a>) {
                    if matches!(it, Statement::FunctionDeclaration(_)) {
                        return;
                    }
                    walk::walk_statement(self, it);
                }
                fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
                    if let Expression::Identifier(id) = &it.callee {
                        if let Some(b) = self.frame.get(id.name.as_str()) {
                            for pi in &b.params {
                                if let Some(arg) =
                                    it.arguments.get(*pi).and_then(|a| a.as_expression())
                                {
                                    if let Some(root) = super::stmt::member_root(arg) {
                                        if self.shadows.contains(&root)
                                            && !self.dead.contains(&(root.clone(), it.span.start))
                                        {
                                            self.hits.push(root);
                                        }
                                    }
                                }
                            }
                            for cap in &b.captures {
                                if self.shadows.contains(cap)
                                    && !self.dead.contains(&(cap.clone(), it.span.start))
                                {
                                    self.hits.push(cap.clone());
                                }
                            }
                        }
                    }
                    walk::walk_call_expression(self, it);
                }
            }
            let dead_slots = ctx.wb_dead_slots.borrow().clone();
            let mut scan = WbScan {
                frame: &reachable_wbs,
                shadows: &json_shadows,
                dead: &dead_slots,
                hits: Vec::new(),
            };
            for s in &body.statements {
                scan.visit_statement(s);
            }
            w.extend(scan.hits);
        }
        w
    };
    // N48-2a: `json_sort_roots` is NOT consulted here either — its entries
    // are projection-struct sort roots whose write-back only exists on the
    // main fn's typed binding (see the mod.rs capture_lower_mut note). A
    // nested body's sort against its own copy goes through the JSON
    // lowering, which the own_writes scan above already covers.
    let lower_mut = |name: &str| {
        ctx.date_set_roots.borrow().contains(name) || ctx.eval_mut_hints.borrow().contains(name)
    };

    // Batch3 write-through: params this hoisted fn mutates through a member
    // write (no plain re-assignment) ride the `[ret, wb..]` return contract —
    // same scan as the P5a helper path (mod.rs), so definition and call
    // sites agree.
    // N48-2c: CAPTURES mutated the same way ride AFTER the params — the
    // frame already computed the set (nested_writeback_captures at
    // emit_hoisted); the emission order here must stay
    // `[ret, wb_params.., wb_captures..]` = the call-site unwrapper's.
    let writeback_emits: Vec<String> = {
        let (wb_plain, wb_member) = super::stmt::scan_param_writeback(fd.params, fd.body);
        let mut w: Vec<String> = params
            .iter()
            .filter(|(name, kind)| {
                matches!(kind, ParamKind::Json)
                    && wb_member.contains(name)
                    && !wb_plain.contains(name)
            })
            .map(|(name, _)| ctx.rust_name(name))
            .collect();
        // The captures of THIS plan — emission order stays
        // `[ret, wb_params.., wb_captures..]` (the call-site unwrapper's).
        w.extend(
            nested_writeback_captures(plan, source)
                .iter()
                .map(|js| ctx.rust_name(js)),
        );
        w
    };
    let saved_writeback = ctx
        .writeback_suffix
        .replace((!writeback_emits.is_empty()).then(|| writeback_emits.clone()));

    // ---- scope: params + free vars (both arrive through `args`) ----
    let mut scope = Scope::new();
    let mut prelude = String::new();
    // P5b unread-binding kill: the materialized capture/param names, for the
    // post-body scan below. A binding the translated body never references
    // (the Rust word scan SEES the call-site machinery's appended
    // `.clone()` args, so a forwarded capture keeps its name and only a
    // genuinely unreferenced one is underscored) is renamed `_x` — the
    // `args.pop()` still runs and the unused_assignments on the materialized
    // initializer stops. Same rule as the mod.rs helper path.
    let mut materialized: Vec<String> = Vec::new();
    // Free vars ride LAST, so pop them first. Contract order: JS params in
    // source order, then free vars in `plan.free` (sorted) order. Each free
    // var's kind is inferred from its use-shape inside THIS body (the same
    // heuristic as the JS params), so `let code: String = args.pop()...`.
    // Unused-mut kill: the shadow is fn-private — `mut` iff THIS body (or a
    // fn nested inside it) writes the capture, or a lowering-mandated set
    // claims it. The shared ctx sets stay name-level: a sibling's write
    // over-mutes at worst, never under-mutes.
    for fv in plan.free.iter().rev() {
        // The unread-binding underscore is decided POST-body (see
        // `materialized` above): a free var textually referenced by the
        // call-site machinery keeps its name via the body scan — the
        // E0434 trap is handled by scanning the translated Rust text,
        // which contains the appended capture args.
        let id = ctx.rust_name(fv);
        materialized.push(id.clone());
        let kind = free_kind_for_plan(plan, fv, source, plans);
        // N48-2c: the capture write-backs that actually land here are the
        // CALL-DRIVEN hits of the WbScan above (own_writes) — a blanket
        // "some reachable callee captures this name" would mute every
        // shadow in a tier whose sibling happens to capture it
        // (workbench531's dozen `ctx_obj` preludes, all dangling).
        let kw = if own_writes.contains(fv) || lower_mut(fv) {
            "let mut"
        } else {
            "let"
        };
        // N44: a capture the body WRITES before reading binds bare after
        // consuming the positional arg (create_intenorder `getParams`
        // `params`) — the synthesized init would be a dead assignment.
        let body_text = &source[body.span.start as usize..body.span.end as usize];
        if !id.starts_with("r#")
            && own_writes.contains(fv)
            && super::first_use_is_write(body_text, fv)
        {
            let ty = match kind {
                FreeKind::Json => "serde_json::Value",
                FreeKind::Num => "i64",
                FreeKind::Str => "String",
            };
            prelude.push_str("        let _ = args.pop();\n");
            prelude.push_str(&format!("        let mut {id}: {ty};\n"));
        } else {
            match kind {
                FreeKind::Json => prelude.push_str(&format!(
                    "        {kw} {id}: serde_json::Value = args.pop().unwrap_or(serde_json::Value::Null);\n"
                )),
                FreeKind::Num => prelude.push_str(&format!(
                    "        {kw} {id}: i64 = args.pop().map(|d| json_to_js_int(&d)).unwrap_or(0);\n"
                )),
                FreeKind::Str => prelude.push_str(&format!(
                    "        {kw} {id}: String = args.pop().map(|d| json_to_js_string(&d)).unwrap_or_default();\n"
                )),
            }
        }
        let var_kind = match kind {
            FreeKind::Json => VarKind::JsonValue,
            FreeKind::Num => VarKind::Num,
            FreeKind::Str => VarKind::Str,
        };
        scope.declare(fv, var_kind);
    }
    for (name, kind) in params.iter().rev() {
        let emit = ctx.rust_name(name);
        materialized.push(emit.clone());
        // The unread-binding underscore is decided POST-body (see
        // `materialized` above) — the body text scan covers the hoisted
        // child capture args appended by the call-site machinery.
        // Unused-mut kill: same local rule as the capture shadows — the
        // param shadow is fn-private, so only THIS body's writes count.
        let kw = if own_writes.contains(name) || lower_mut(name) {
            "let mut"
        } else {
            "let"
        };
        match kind {
            ParamKind::Json => prelude.push_str(&format!(
                "        {kw} {emit}: serde_json::Value = args.pop().unwrap_or(serde_json::Value::Null);\n"
            )),
            ParamKind::Num => prelude.push_str(&format!(
                "        {kw} {emit}: i64 = args.pop().map(|d| json_to_js_int(&d)).unwrap_or(0);\n"
            )),
            ParamKind::Str => prelude.push_str(&format!(
                "        {kw} {emit}: String = args.pop().map(|d| json_to_js_string(&d)).unwrap_or_default();\n"
            )),
        }
    }
    for (name, kind) in &params {
        let var_kind = match kind {
            ParamKind::Json => VarKind::JsonValue,
            ParamKind::Num => VarKind::Num,
            ParamKind::Str => VarKind::Str,
        };
        scope.declare(name, var_kind);
    }

    // Hoisted fn bodies always return `Result<serde_json::Value, String>` —
    // the surrounding entry/helper contract.
    let saved_helper = ctx.in_helper.replace(true);
    let saved_func = ctx.is_func_entry.replace(true);
    // N23g: publish the hoisted fn's rust name so self-recursive call sites
    // (inside the body) box their future (E0733).
    let saved_self = ctx.current_nested_fn.replace(Some(rust_fn.clone()));
    let result = (|| -> Result<(String, String), TranslateError> {
        // P7: bare-declaration definite-assignment over THIS nested fn's own
        // body — the same proof the entry and helper paths run. The ctx is
        // shared, so the map is cleared first: a same-named bare decl in
        // the entry or a sibling must never leak its verdict into this
        // body's decl emission.
        {
            let mut ok = ctx.definite_init_ok.borrow_mut();
            ok.clear();
            ok.extend(crate::rust_translator::stmt::bare_definite_inits(body));
            let mut dead = ctx.dead_init_decls.borrow_mut();
            dead.clear();
            dead.extend(crate::rust_translator::stmt::dead_init_decls(body));
            let mut fold = ctx.fold_init_decls.borrow_mut();
            fold.clear();
            fold.extend(crate::rust_translator::stmt::foldable_init_decls(body));
        }
        // B5b: the last top-level `return` becomes the fn's tail
        // expression; the `Ok(Value::Null)` fallback below is then dead
        // (clippy needless_return / unreachable expression).
        // N41: statements after an unconditional throw/return are
        // unreachable — drop them instead of emitting dead Rust (and their
        // refs never reach the capture fixpoint; see RefCollector).
        let fields_literal = fields_literal.map(str::to_string);
        let reachable = body
            .statements
            .iter()
            .take_while(|s| {
                !matches!(
                    s,
                    Statement::ThrowStatement(_) | Statement::ReturnStatement(_)
                )
            })
            .count();
        let reachable = if reachable < body.statements.len() {
            reachable + 1
        } else {
            body.statements.len()
        };
        let body_code = super::translate_fn_body_with_tail_ret(
            &body.statements[..reachable],
            ctx,
            &mut scope,
            &fields_literal,
        )?;
        Ok((prelude, body_code))
    })();
    ctx.current_nested_fn.replace(saved_self);
    ctx.in_helper.set(saved_helper);
    ctx.is_func_entry.set(saved_func);
    // P3-3c-2: hand the owner back to the enclosing body.
    ctx.owner_fn.replace(saved_owner);
    // Batch3: the write-back suffix only governs THIS body's returns.
    ctx.writeback_suffix.replace(saved_writeback);
    // Unused-mut kill: pop this fn's write layer and discard it — every
    // captured outer binding arrives here as a VALUE parameter (an
    // `args.pop()` clone), so a body write lands on the local copy and the
    // parent binding is never written. The layer exists only while THIS
    // body's own decls ask "write after me?"; sibling nested fns stay
    // isolated by construction (each pop drops its layer).
    ctx.pop_mut_span_layer();
    let (mut prelude, mut body_code) = result?;

    // P6: translator residual-bind underscore pass over THIS nested fn's
    // body — the same pass the entry (program.rs), lib-fn (lib_fn.rs) and
    // helper (mod.rs) paths run; without it a nested-fn residual binding
    // keeps its plain name and reports unused_variables (routes/118
    // handleHtml's `r#match` ×6). Must run BEFORE the materialized-name
    // scan below so the scanned text carries the `_x` renames.
    super::underscore_residual_binds_in(Some(body), &mut body_code, ctx);

    // P5b unread-binding kill (hoisted-fn copy of the mod.rs rule): scan the
    // translated body (+ the hoisted children, conservatively) for each
    // materialized name — a name the Rust text never references was a
    // capture the fixpoint over-collected; underscore it so the
    // `args.pop()` initializer stops reporting unused_assignments while the
    // pop itself still runs (arg positions stay aligned). `r#` raw names
    // cannot take a `_` prefix and stay plain.
    for name in &materialized {
        if name.starts_with("r#") {
            continue;
        }
        if !super::body_uses_word(&format!("{children}{body_code}"), name) {
            prelude = prelude.replacen(&format!(" {name}: "), &format!(" _{name}: "), 1);
        }
    }

    let implicit_ret = if super::stmt::body_never_falls_through(&body.statements) {
        String::new()
    } else if writeback_emits.is_empty() {
        "        Ok(serde_json::Value::Null)\n".to_string()
    } else {
        let mut elems = vec!["serde_json::Value::Null".to_string()];
        elems.extend(writeback_emits.iter().map(|w| format!("{w}.clone()")));
        format!(
            "        Ok(serde_json::Value::Array(vec![{}]))\n",
            elems.join(", ")
        )
    };
    // Unused-mut kill: `args` is popped only when the fn HAS params/free
    // vars — a parameterless hoisted fn binds nothing and needs no `mut`.
    let args_kw = if prelude.is_empty() { "" } else { "mut " };
    // Plumbing params the body never touches bind underscored (rustc
    // unused_variables): `host` only when a lowering spelled it, `args`
    // only when the prelude destructures it. The dispatcher calls helpers
    // by position, so the renames are call-compatible. Same conservative
    // word scan as the entry fns (a string-literal "host"/"args" reads as
    // used — safe).
    let host_param = if super::body_uses_word(&format!("{prelude}{body_code}"), "host") {
        "host"
    } else {
        "_host"
    };
    let args_param = if prelude.is_empty() && !super::body_uses_word(&body_code, "args") {
        "_args".to_string()
    } else {
        format!("{args_kw}args")
    };
    // M3: the hoisted helper's error channel follows the emission switch —
    // JsError when on (legacy String bodies convert in via `From<String>`
    // at every `?`), String otherwise (byte-identical to the pre-M3 output).
    // F3: the helper shape (host, positional Value args, Value ret).
    crate::rule_hits::hit("F3");
    crate::rule_hits::hit("P8");
    let err_ty = if ctx.js_error_channel.get() {
        "JsError"
    } else {
        "String"
    };
    let code = format!(
        "    /// Auto-translated nested fn `{js_name}` (hoisted from `{parent}`).\n\
         \x20   async fn {rust_fn}({host_param}: &dyn Host, {args_param}: Vec<serde_json::Value>) -> Result<serde_json::Value, {err_ty}> {{\n\
         {prelude}\
         {body_code}\
         {implicit_ret}\
         \x20   }}\n\
         {children}",
        js_name = plan.js_name,
        parent = parent,
        rust_fn = rust_fn,
        host_param = host_param,
        args_param = args_param,
        err_ty = err_ty,
        prelude = prelude,
        body_code = body_code,
        implicit_ret = implicit_ret,
        children = children,
    );
    Ok(code)
}
