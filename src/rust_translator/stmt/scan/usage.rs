// Decl/usage collectors and the param-use-shape probes (template vars, local fn names, stmt/expr/array usage walks, JSDoc types). Moved verbatim from scan.rs.
use super::super::*;

/// P1.8: collect `const <name> = new <ctor>()` bindings where `<ctor>` is the
/// project's configured `[template_builder]` class (`const template = new
/// TemplateFunc()`). Returns JS local name -> ctor name.
///
/// N11a: the scan walks the WHOLE program — not just the module top level.
/// The corpus also constructs builders inside nested helper fns (`routes/11`
/// `saveFee`, `routes/91`'s attribute assembler), and their bodies translate
/// through the same method dispatcher. A builder instance is stateless, so
/// two scopes binding the same name are interchangeable and the flat
/// name -> ctor map stays sound; the method-call site additionally requires
/// the receiver NOT to be a live Rust local (see `translate_call`), which
/// keeps a shadowing local from being mistaken for the builder.
///
/// Only a `const` declarator with a single identifier target qualifies — a
/// `let`/reassignment would mean the binding is not a fixed builder instance.
///
/// Without a configured table this returns nothing, so an unconfigured
/// process keeps treating the local exactly as before.
pub fn scan_template_vars(
    program: &oxc::ast::ast::Program<'_>,
) -> std::collections::HashMap<String, String> {
    use oxc::ast::ast::{Expression, VariableDeclarationKind};
    use oxc::ast_visit::{Visit, walk};

    let Some(builder) = crate::template_builder::active() else {
        return std::collections::HashMap::new();
    };
    struct Scan<'b> {
        builder: &'b crate::template_builder::TemplateBuilder,
        out: std::collections::HashMap<String, String>,
    }
    impl<'a> Visit<'a> for Scan<'_> {
        fn visit_variable_declaration(&mut self, it: &oxc::ast::ast::VariableDeclaration<'a>) {
            if it.kind == VariableDeclarationKind::Const {
                for d in &it.declarations {
                    let Some(name) = d.id.get_identifier_name() else {
                        continue;
                    };
                    let Some(Expression::NewExpression(ne)) = &d.init else {
                        continue;
                    };
                    let Expression::Identifier(callee) = &ne.callee else {
                        continue;
                    };
                    // Argument-free construction only: a builder instance
                    // carries no state, so a configured ctor with arguments
                    // is a different object the lowering must not silently
                    // accept.
                    if !ne.arguments.is_empty() {
                        continue;
                    }
                    if self.builder.is_ctor(callee.name.as_str()) {
                        self.out.insert(name.to_string(), callee.name.to_string());
                    }
                }
            }
            walk::walk_variable_declaration(self, it);
        }
    }
    let mut scan = Scan {
        builder,
        out: std::collections::HashMap::new(),
    };
    scan.visit_program(program);
    scan.out
}

/// P1.13: every `function NAME(...)` declared in this file — top level or
/// nested. The host-call tables are keyed by JS name, so a file that happens
/// to declare a function with the same name as a library entry would have its
/// own implementation silently replaced by the library one. That is what the
/// corpus does in six places (`routes/172.js`'s 4-arg `sendSMS` vs the 5-arg
/// host `send_sms`, `routes/167.js`'s 2-arg `getTimeoutAndDelay`, `routes/38`
/// `queryPhoneSerialNumber`, `routes/58` `updateLogisticsStatus`, `routes/171`
/// `setStatusRemark`, `routes/149` `padWithZeros`, `create_sms` `insertStep`).
///
/// A named function EXPRESSION (`const f = function g() {...}`) is not
/// collected: `g` is only visible inside its own body.
pub fn scan_local_fn_names(
    program: &oxc::ast::ast::Program<'_>,
) -> std::collections::HashSet<String> {
    use oxc::ast::ast::Statement;
    use oxc::ast_visit::{Visit, walk};

    struct Scan {
        names: std::collections::HashSet<String>,
    }
    impl<'a> Visit<'a> for Scan {
        fn visit_statement(&mut self, it: &Statement<'a>) {
            // The visitor recurses into nested function bodies, so one pass
            // over the program reaches declarations at any depth. Only the
            // NAME is taken (no node reference), which sidesteps oxc's
            // borrow-lifetime trap around `visit_statement`.
            if let Statement::FunctionDeclaration(fd) = it {
                if let Some(id) = &fd.id {
                    self.names.insert(id.name.to_string());
                }
            }
            walk::walk_statement(self, it);
        }
    }
    let mut scan = Scan {
        names: std::collections::HashSet::new(),
    };
    scan.visit_program(program);
    scan.names
}
///
/// `let x = null` counts too: JS `null` is a placeholder just like
/// `undefined`, and `create_order.js::addGpsAddress` writes
/// `let resp = null; try { resp = await golang("faceid.gps", ...) }` before
/// `resp?.["lng"]`. Without the null form the name misses the JSON hint and
/// the later assignment decides its shape alone (see `scan_null_arr_hints`,
/// which happily calls an `await <call>` RHS an array).
pub(in crate::rust_translator::stmt) fn collect_uninit_decls(
    stmts: &[Statement<'_>],
    out: &mut std::collections::HashSet<String>,
) {
    use oxc::ast_visit::{Visit, walk};

    struct DeclScan<'a> {
        out: &'a mut std::collections::HashSet<String>,
    }
    impl<'a, 'b> Visit<'b> for DeclScan<'a> {
        fn visit_variable_declarator(&mut self, d: &oxc::ast::ast::VariableDeclarator<'b>) {
            let empty_init = match &d.init {
                None => true,
                Some(oxc::ast::ast::Expression::NullLiteral(_)) => true,
                Some(_) => false,
            };
            if empty_init {
                if let Some(name) = d.id.get_identifier_name() {
                    self.out.insert(name.to_string());
                }
            }
            walk::walk_variable_declarator(self, d);
        }
    }
    let mut scan = DeclScan { out };
    for s in stmts {
        scan.visit_statement(s);
    }
}

/// Split initialized `let`/`var` declarators into (R1 conflict candidates,
/// Value-typed locals) by initializer shape:
///
/// - await-call / call / object literal → the local already binds a
///   Value-ish shape (`value_locals`);
/// - array literal / null → the dedicated `null_arr_hints` / null arms own
///   these — not our business;
/// - anything else (projection chain, scalar) → a `conflict_candidate` that
///   the assignment scan may promote to a JSON hint.
pub(in crate::rust_translator::stmt) fn collect_decl_shapes(
    stmts: &[Statement<'_>],
    candidates: &mut std::collections::HashSet<String>,
    value_locals: &mut std::collections::HashSet<String>,
) {
    use oxc::ast::ast::Expression as E;
    use oxc::ast_visit::{Visit, walk};

    struct ShapeScan<'a> {
        candidates: &'a mut std::collections::HashSet<String>,
        value_locals: &'a mut std::collections::HashSet<String>,
    }
    impl<'a, 'b> Visit<'b> for ShapeScan<'a> {
        fn visit_variable_declaration(&mut self, decl: &oxc::ast::ast::VariableDeclaration<'b>) {
            for d in &decl.declarations {
                let name = d.id.get_identifier_name();
                if let (Some(name), Some(init)) = (name, &d.init) {
                    match init {
                        E::AwaitExpression(_) | E::CallExpression(_) | E::ObjectExpression(_) => {
                            // A Value-typed local regardless of `const` — an
                            // `x = y` reassignment propagates the JSON shape.
                            self.value_locals.insert(name.to_string());
                        }
                        // N24: an EMPTY array literal is a narrow Vec<String>
                        // binding; a later `x = await <call>` reassignment
                        // (routes/118 tylhxyList) needs the JSON binding, so
                        // the name is a conflict candidate. A NON-empty array
                        // is a real list literal — skip.
                        E::ArrayExpression(arr) if arr.elements.is_empty() => {
                            if decl.kind != oxc::ast::ast::VariableDeclarationKind::Const {
                                self.candidates.insert(name.to_string());
                            }
                        }
                        E::ArrayExpression(_) | E::NullLiteral(_) => {}
                        // `const` cannot be reassigned, so it is never a
                        // conflict candidate.
                        _ if decl.kind == oxc::ast::ast::VariableDeclarationKind::Const => {}
                        _ => {
                            self.candidates.insert(name.to_string());
                        }
                    }
                }
            }
            walk::walk_variable_declaration(self, decl);
        }
    }
    let mut scan = ShapeScan {
        candidates,
        value_locals,
    };
    for s in stmts {
        scan.visit_statement(s);
    }
}

/// True for a callee that returns a serde_json::Value: a bare identifier
/// (host fn name like `golang`/`graphql`/`load`) or a `host.method` member.
/// Conservative — only the known JSON-returning host entries.
///
/// `JSON.parse(<text>)` qualifies as well: it is the one builtin whose
/// result is a Value by definition, and `create_order.js::getStatusName`
/// relies on it (`let _statusNameCache = null; ... _statusNameCache =
/// JSON.parse(cached.q)` then `_statusNameCache[k] = v`.
pub(in crate::rust_translator::stmt) fn is_json_returning_callee(
    callee: &oxc::ast::ast::Expression<'_>,
) -> bool {
    use oxc::ast::ast::Expression as E;
    let name = match callee {
        E::Identifier(id) => id.name.as_str(),
        E::StaticMemberExpression(m) => {
            if m.property.name.as_str() == "parse" {
                if let E::Identifier(obj) = &m.object {
                    if obj.name.as_str() == "JSON" {
                        return true;
                    }
                }
            }
            m.property.name.as_str()
        }
        _ => return false,
    };
    matches!(
        name,
        "golang" | "graphql" | "graphqlThrow" | "funcScript" | "java" | "load" | "gql"
    )
}

pub(in crate::rust_translator::stmt) fn collect_stmt_usage<'a>(
    stmt: &'a Statement<'a>,
    empty_arr_names: &mut std::collections::HashSet<String>,
    push_sites: &mut Vec<(String, Vec<&'a Expression<'a>>)>,
) {
    match stmt {
        Statement::VariableDeclaration(decl) => {
            for d in &decl.declarations {
                if let Some(name) = d.id.get_identifier_name() {
                    if let Some(Expression::ArrayExpression(arr)) = &d.init {
                        if arr.elements.is_empty() {
                            empty_arr_names.insert(name.to_string());
                        }
                    }
                }
            }
        }
        Statement::ExpressionStatement(es) => {
            if let Expression::CallExpression(call) = &es.expression {
                if let Expression::StaticMemberExpression(m) = &call.callee {
                    if let Expression::Identifier(id) = &m.object {
                        if m.property.name.as_str() == "push" {
                            // Unwrap spread args (`xs.push(...ys)`):
                            // the SOURCE expression still tells the
                            // element kind — dropping it (the old
                            // `as_expression` filter) left the
                            // empty-array local a string vec even
                            // when only objects were pushed in.
                            let args: Vec<&Expression<'a>> = call
                                .arguments
                                .iter()
                                .filter_map(|a| match a {
                                    oxc::ast::ast::Argument::SpreadElement(s) => Some(&s.argument),
                                    other => other.as_expression(),
                                })
                                .collect();
                            push_sites.push((id.name.to_string(), args));
                        }
                    }
                }
                // Recurse into arrow-function arguments (forEach callbacks
                // contain declarations and push sites — 160/附件上传).
                for a in call.arguments.iter() {
                    if let Some(e) = a.as_expression() {
                        collect_expr_usage(e, empty_arr_names, push_sites);
                    }
                }
            }
        }
        Statement::BlockStatement(b) => collect_array_usage(&b.body, empty_arr_names, push_sites),
        Statement::IfStatement(if_s) => {
            collect_stmt_usage(&if_s.consequent, empty_arr_names, push_sites);
            if let Some(alt) = &if_s.alternate {
                collect_stmt_usage(alt, empty_arr_names, push_sites);
            }
        }
        // Loops and try blocks: push sites inside them (`for (const node of
        // nodes) { phones.push(...) }` — control_stock_increase.js) still
        // require the JsonVec promotion.
        Statement::ForStatement(f) => {
            collect_stmt_usage(&f.body, empty_arr_names, push_sites);
        }
        Statement::ForOfStatement(f) => {
            collect_stmt_usage(&f.body, empty_arr_names, push_sites);
        }
        Statement::ForInStatement(f) => {
            collect_stmt_usage(&f.body, empty_arr_names, push_sites);
        }
        Statement::WhileStatement(w) => {
            collect_stmt_usage(&w.body, empty_arr_names, push_sites);
        }
        Statement::DoWhileStatement(w) => {
            collect_stmt_usage(&w.body, empty_arr_names, push_sites);
        }
        Statement::TryStatement(t) => {
            collect_array_usage(&t.block.body, empty_arr_names, push_sites);
            if let Some(h) = &t.handler {
                collect_array_usage(&h.body.body, empty_arr_names, push_sites);
            }
            if let Some(f) = &t.finalizer {
                collect_array_usage(&f.body, empty_arr_names, push_sites);
            }
        }
        _ => {}
    }
}

/// Recurse into an expression for nested arrow-function bodies (forEach /
/// map callbacks) to collect array declarations and push sites.
pub(in crate::rust_translator::stmt) fn collect_expr_usage<'a>(
    e: &'a Expression<'a>,
    empty_arr_names: &mut std::collections::HashSet<String>,
    push_sites: &mut Vec<(String, Vec<&'a Expression<'a>>)>,
) {
    match e {
        Expression::ArrowFunctionExpression(arrow) => {
            if let Some(body) = arrow.get_function_body() {
                collect_array_usage(&body.statements, empty_arr_names, push_sites);
            }
        }
        Expression::CallExpression(call) => {
            if let Expression::StaticMemberExpression(m) = &call.callee {
                if let Expression::Identifier(id) = &m.object {
                    if m.property.name.as_str() == "push" {
                        // Spread args unwrapped, same as the statement
                        // copies of this collector.
                        let args: Vec<&Expression<'a>> = call
                            .arguments
                            .iter()
                            .filter_map(|a| match a {
                                oxc::ast::ast::Argument::SpreadElement(s) => Some(&s.argument),
                                other => other.as_expression(),
                            })
                            .collect();
                        push_sites.push((id.name.to_string(), args));
                    }
                }
            }
            for a in call.arguments.iter() {
                if let Some(e) = a.as_expression() {
                    collect_expr_usage(e, empty_arr_names, push_sites);
                }
            }
        }
        _ => {}
    }
}

/// Recursively walk statements collecting `let X = []` names and
/// `X.push(...)` argument expressions (any nesting depth).
pub(in crate::rust_translator::stmt) fn collect_array_usage<'a>(
    stmts: &'a [Statement<'a>],
    empty_arr_names: &mut std::collections::HashSet<String>,
    push_sites: &mut Vec<(String, Vec<&'a Expression<'a>>)>,
) {
    for s in stmts {
        match s {
            Statement::VariableDeclaration(decl) => {
                for d in &decl.declarations {
                    if let Some(name) = d.id.get_identifier_name() {
                        if let Some(Expression::ArrayExpression(arr)) = &d.init {
                            if arr.elements.is_empty() {
                                empty_arr_names.insert(name.to_string());
                            }
                        }
                    }
                }
            }
            Statement::ExpressionStatement(es) => {
                // `X = [...X, ...rhs]` — an accumulating array assignment
                // (routes/86 `feeQueryParam = [...feeQueryParam,
                // ...attr.crm_req_code.split(",")]`). The RHS is an array
                // literal whose elements include one or more spreads; treat
                // the non-spread elements as push-site arguments so the
                // empty-array drop-in still promotes X to Vec<Value>.
                if let Expression::AssignmentExpression(assign) = &es.expression {
                    if let oxc::ast::ast::AssignmentTarget::AssignmentTargetIdentifier(id) =
                        &assign.left
                    {
                        // N21/G4 (REVERTED): `X = <array-producing call>`
                        // promotes the empty-array local to a JSON list
                        // (`poolMap = phoneInfos.filter(..).map(..)`,
                        // routes/112.js). It was reverted because it also
                        // unlocked routes/112.js, whose nested helper
                        // `rollback` then captured a FOR-LOOP variable the
                        // free-var analysis does not see as declared
                        // (the emitted call referenced `i` out of scope).
                        // Fixing that needs a scope-aware capture analysis;
                        // until then the two files stay fail-closed.
                        if let Expression::ArrayExpression(arr) = &assign.right {
                            let args: Vec<&Expression<'a>> = arr
                                .elements
                                .iter()
                                .filter_map(|el| match el {
                                    oxc::ast::ast::ArrayExpressionElement::SpreadElement(s) => {
                                        Some(&s.argument)
                                    }
                                    other => other.as_expression(),
                                })
                                .collect();
                            if !args.is_empty() {
                                push_sites.push((id.name.to_string(), args));
                            }
                        }
                    }
                }
                if let Expression::CallExpression(call) = &es.expression {
                    if let Expression::StaticMemberExpression(m) = &call.callee {
                        if let Expression::Identifier(id) = &m.object {
                            if m.property.name.as_str() == "push" {
                                // Unwrap spread args (`xs.push(...ys)`):
                                // the SOURCE expression still tells the
                                // element kind — dropping it (the old
                                // `as_expression` filter) left the
                                // empty-array local a string vec even
                                // when only objects were pushed in.
                                let args: Vec<&Expression<'a>> = call
                                    .arguments
                                    .iter()
                                    .filter_map(|a| match a {
                                        oxc::ast::ast::Argument::SpreadElement(s) => {
                                            Some(&s.argument)
                                        }
                                        other => other.as_expression(),
                                    })
                                    .collect();
                                push_sites.push((id.name.to_string(), args));
                            }
                        }
                    }
                    // Recurse into arrow-function arguments (forEach
                    // callbacks contain declarations and push sites).
                    for a in call.arguments.iter() {
                        if let Some(e) = a.as_expression() {
                            collect_expr_usage(e, empty_arr_names, push_sites);
                        }
                    }
                }
            }
            Statement::BlockStatement(b) => {
                collect_array_usage(&b.body, empty_arr_names, push_sites)
            }
            Statement::IfStatement(if_s) => {
                collect_stmt_usage(&if_s.consequent, empty_arr_names, push_sites);
                if let Some(alt) = &if_s.alternate {
                    collect_stmt_usage(alt, empty_arr_names, push_sites);
                }
            }
            // Loops / try blocks delegate to collect_stmt_usage (ForOf
            // `for (const node of nodes) { phones.push(...) }` —
            // control_stock_increase.js).
            _ => collect_stmt_usage(s, empty_arr_names, push_sites),
        }
    }
}

/// Look up the JSDoc type annotation for a destructured param field.
/// Scans `* @param {boolean} timeout` style lines near the route function.
///
/// Two naming conventions occur in the corpus:
/// - `@param {string} task_center_user_pk` (bare name)
/// - `@param {string} extra.task_center_user_pk` (qualified, when the second
///   route param is documented as the `extra` object — e.g. 126/129 series)
///   The lookup matches the bare name against both the bare and the
///   `extra.`-qualified annotation forms.
pub(in crate::rust_translator::stmt) fn jsdoc_param_type(
    source: &str,
    param_name: &str,
) -> Option<String> {
    for line in source.lines() {
        let t = line.trim();
        if let Some(idx) = t.find("@param") {
            let after = &t[idx + 6..];
            // Skip the {type} annotation, capture it. The annotation may
            // contain NESTED braces (`Array<{file_name: string, ...}>`) so
            // find the LAST `}` of the block — the type ends where the
            // matching close brace sits (annotations never contain trailing
            // text before the param name except whitespace).
            let after = after.trim_start();
            let (ty, name) = if let Some(stripped) = after.strip_prefix('{') {
                let close = stripped.rfind('}').map(|i| i + 1).unwrap_or(stripped.len());
                let ty = &stripped[..close.saturating_sub(1)];
                let rest = &stripped[close..];
                let name = rest
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_start_matches('{')
                    .trim();
                (ty.trim().to_string(), name)
            } else {
                let name = after
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_start_matches('{')
                    .trim();
                (String::new(), name)
            };
            let bare = name.strip_prefix("extra.").unwrap_or(name);
            if (name == param_name || bare == param_name) && !ty.is_empty() {
                return Some(ty);
            }
            // `@param extra` (no {type}) — found the name but no type
            // annotation.  Return a sentinel so the caller can distinguish
            // "no @param match at all" (None → default OptStr) from
            // "@param matched but untyped" (Some("") → likely an object,
            // since scalar params always carry {string}/{number}/{boolean}).
            if name == param_name || bare == param_name {
                return Some(String::new());
            }
        }
    }
    None
}

/// Use-site check for an UN-ANNOTATED destructured route param: does the
/// route body treat `name` as an array?  Recognized shapes (87资料完成上传.js):
/// - `(name || []).forEach/map/some/filter/find/findIndex(...)` — a
///   LogicalExpression receiver with an empty-array fallback;
/// - `name.forEach(...)` / `name.map(...)` — a bare member receiver;
/// - `name?.forEach(...)` — ChainExpression wrapping the same call.
///
/// Any hit implies the runtime value is a JSON array (objects or scalars
/// — forEach/map callbacks read `.field` off the elements) and the param
/// must bind as `serde_json::Value` (JsonValue) instead of the OptStr
/// default.  A deep expression walk reuses the member-assign recursion
/// pattern: statements -> expressions -> nested arrow bodies.
pub(in crate::rust_translator::stmt) fn route_param_used_as_array(
    f: &Function<'_>,
    name: &str,
) -> bool {
    let body = match f.body.as_ref() {
        Some(b) => b,
        None => return false,
    };
    stmts_use_param_as_array(&body.statements, name)
}

pub(in crate::rust_translator::stmt) fn stmts_use_param_as_array(
    stmts: &[Statement<'_>],
    name: &str,
) -> bool {
    stmts.iter().any(|s| stmt_uses_param_as_array(s, name))
}

pub(in crate::rust_translator::stmt) fn stmt_uses_param_as_array(
    stmt: &Statement<'_>,
    name: &str,
) -> bool {
    match stmt {
        Statement::ExpressionStatement(es) => expr_uses_param_as_array(&es.expression, name),
        Statement::VariableDeclaration(d) => d.declarations.iter().any(|decl| {
            decl.init
                .as_ref()
                .map(|i| expr_uses_param_as_array(i, name))
                .unwrap_or(false)
        }),
        Statement::IfStatement(s) => {
            expr_uses_param_as_array(&s.test, name)
                || stmt_uses_param_as_array(&s.consequent, name)
                || s.alternate
                    .as_ref()
                    .map(|a| stmt_uses_param_as_array(a, name))
                    .unwrap_or(false)
        }
        Statement::BlockStatement(b) => stmts_use_param_as_array(&b.body, name),
        Statement::ReturnStatement(r) => r
            .argument
            .as_ref()
            .map(|a| expr_uses_param_as_array(a, name))
            .unwrap_or(false),
        _ => false,
    }
}

pub(in crate::rust_translator::stmt) fn expr_uses_param_as_array(
    expr: &Expression<'_>,
    name: &str,
) -> bool {
    // `(name || []).method(...)` / `name.method(...)`: the receiver of an
    // array-iteration method rooted at `name`.
    if let Expression::CallExpression(call) = expr {
        if let Expression::StaticMemberExpression(m) = &call.callee {
            if matches!(
                m.property.name.as_str(),
                "forEach" | "map" | "some" | "filter" | "find" | "findIndex" | "flatMap"
            ) && recv_rooted_at(&m.object, name)
            {
                return true;
            }
        }
        // Recurse into call arguments (arrow bodies carry nested statements).
        for a in call.arguments.iter() {
            if let Some(e) = a.as_expression() {
                if expr_uses_param_as_array(e, name) {
                    return true;
                }
            }
        }
    }
    match expr {
        Expression::ArrowFunctionExpression(arrow) => {
            if let Some(body) = arrow.get_function_body() {
                if stmts_use_param_as_array(&body.statements, name) {
                    return true;
                }
            }
            false
        }
        Expression::ChainExpression(chain) => match &chain.expression {
            ChainElement::CallExpression(call) => expr_uses_param_as_array(&call.callee, name),
            _ => false,
        },
        Expression::ParenthesizedExpression(p) => expr_uses_param_as_array(&p.expression, name),
        Expression::AwaitExpression(a) => expr_uses_param_as_array(&a.argument, name),
        Expression::BinaryExpression(b) => {
            expr_uses_param_as_array(&b.left, name) || expr_uses_param_as_array(&b.right, name)
        }
        Expression::LogicalExpression(b) => {
            expr_uses_param_as_array(&b.left, name) || expr_uses_param_as_array(&b.right, name)
        }
        Expression::UnaryExpression(u) => expr_uses_param_as_array(&u.argument, name),
        Expression::ConditionalExpression(c) => {
            expr_uses_param_as_array(&c.test, name)
                || expr_uses_param_as_array(&c.consequent, name)
                || expr_uses_param_as_array(&c.alternate, name)
        }
        Expression::TemplateLiteral(t) => t
            .expressions
            .iter()
            .any(|e| expr_uses_param_as_array(e, name)),
        Expression::StaticMemberExpression(m) => expr_uses_param_as_array(&m.object, name),
        Expression::ComputedMemberExpression(m) => {
            expr_uses_param_as_array(&m.object, name)
                || expr_uses_param_as_array(&m.expression, name)
        }
        _ => false,
    }
}

/// Is `expr` a receiver expression rooted at the identifier `name`?
/// `name` / `name.x` / `name[0]` / `(name || [])` / `(name ?? [])`.
pub(in crate::rust_translator::stmt) fn recv_rooted_at(expr: &Expression<'_>, name: &str) -> bool {
    match expr {
        Expression::Identifier(id) => id.name.as_str() == name,
        Expression::StaticMemberExpression(m) => recv_rooted_at(&m.object, name),
        Expression::ComputedMemberExpression(m) => recv_rooted_at(&m.object, name),
        Expression::ChainExpression(chain) => match chain.expression.as_member_expression() {
            Some(MemberExpression::StaticMemberExpression(m)) => recv_rooted_at(&m.object, name),
            Some(MemberExpression::ComputedMemberExpression(m)) => recv_rooted_at(&m.object, name),
            _ => false,
        },
        Expression::ParenthesizedExpression(p) => recv_rooted_at(&p.expression, name),
        // `(name || [])` — unwrap to the lhs only.
        Expression::LogicalExpression(log) => {
            let rhs_empty =
                matches!(&log.right, Expression::ArrayExpression(a) if a.elements.is_empty());
            rhs_empty && recv_rooted_at(&log.left, name)
        }
        _ => false,
    }
}

/// N34 (2026-11-13, routes/191反馈结果): use-site check for an UN-ANNOTATED
/// destructured route param that the body treats as an OBJECT — recognized
/// shape: `Object.keys(name?.field || {})` / `Object.keys(name)` — a
/// `Object.keys(..)` argument rooted at `name` (optionally behind `?.`
/// members with an empty-object fallback, the corpus's null-safe idiom).
/// A hit implies the runtime value is a JSON object; the param must bind as
/// `serde_json::Value` (JsonValue) so `data?.file_map[..]` member reads
/// walk `.get()` chains instead of dying as `member_on_non_projection_local`
/// on the OptStr default.
pub(in crate::rust_translator::stmt) fn route_param_used_as_object(
    f: &Function<'_>,
    name: &str,
) -> bool {
    let body = match f.body.as_ref() {
        Some(b) => b,
        None => return false,
    };
    stmts_use_param_as_object(&body.statements, name)
}

pub(in crate::rust_translator::stmt) fn stmts_use_param_as_object(
    stmts: &[Statement<'_>],
    name: &str,
) -> bool {
    stmts.iter().any(|s| stmt_uses_param_as_object(s, name))
}

pub(in crate::rust_translator::stmt) fn stmt_uses_param_as_object(
    stmt: &Statement<'_>,
    name: &str,
) -> bool {
    match stmt {
        Statement::ExpressionStatement(es) => expr_uses_param_as_object(&es.expression, name),
        Statement::VariableDeclaration(d) => d.declarations.iter().any(|decl| {
            decl.init
                .as_ref()
                .map(|i| expr_uses_param_as_object(i, name))
                .unwrap_or(false)
        }),
        Statement::IfStatement(s) => {
            expr_uses_param_as_object(&s.test, name)
                || stmt_uses_param_as_object(&s.consequent, name)
                || s.alternate
                    .as_ref()
                    .map(|a| stmt_uses_param_as_object(a, name))
                    .unwrap_or(false)
        }
        Statement::BlockStatement(b) => stmts_use_param_as_object(&b.body, name),
        Statement::ReturnStatement(r) => r
            .argument
            .as_ref()
            .map(|a| expr_uses_param_as_object(a, name))
            .unwrap_or(false),
        Statement::ForOfStatement(f) => {
            expr_uses_param_as_object(&f.right, name) || stmt_uses_param_as_object(&f.body, name)
        }
        _ => false,
    }
}

pub(in crate::rust_translator::stmt) fn expr_uses_param_as_object(
    expr: &Expression<'_>,
    name: &str,
) -> bool {
    // `Object.keys(<recv-rooted-at-name>)` — the object-source idiom.
    if let Expression::CallExpression(call) = expr {
        if let Expression::StaticMemberExpression(m) = &call.callee {
            let object_ns = matches!(
                &m.object,
                Expression::Identifier(id) if id.name.as_str() == "Object"
            );
            if object_ns
                && m.property.name.as_str() == "keys"
                && call.arguments.first().is_some_and(|a| {
                    a.as_expression()
                        .is_some_and(|e| obj_keys_arg_rooted(e, name))
                })
            {
                return true;
            }
        }
        // Recurse into call arguments (Object.keys(..).forEach(=>..) arrows
        // carry nested statements).
        for a in call.arguments.iter() {
            if let Some(e) = a.as_expression() {
                if expr_uses_param_as_object(e, name) {
                    return true;
                }
            }
        }
        // N34: also walk the METHOD RECEIVER. `Object.keys(x).forEach(f)`
        // makes the keys call the receiver of the `forEach` call, not one of
        // its arguments, so the object-source idiom would be missed above.
        if let Expression::StaticMemberExpression(m) = &call.callee {
            if expr_uses_param_as_object(&m.object, name) {
                return true;
            }
        }
    }
    match expr {
        Expression::ArrowFunctionExpression(arrow) => {
            if let Some(body) = arrow.get_function_body() {
                if stmts_use_param_as_object(&body.statements, name) {
                    return true;
                }
            }
            false
        }
        Expression::ChainExpression(chain) => match &chain.expression {
            ChainElement::CallExpression(call) => expr_uses_param_as_object(&call.callee, name),
            _ => false,
        },
        Expression::ParenthesizedExpression(p) => expr_uses_param_as_object(&p.expression, name),
        Expression::AwaitExpression(a) => expr_uses_param_as_object(&a.argument, name),
        Expression::BinaryExpression(b) => {
            expr_uses_param_as_object(&b.left, name) || expr_uses_param_as_object(&b.right, name)
        }
        Expression::LogicalExpression(b) => {
            expr_uses_param_as_object(&b.left, name) || expr_uses_param_as_object(&b.right, name)
        }
        Expression::UnaryExpression(u) => expr_uses_param_as_object(&u.argument, name),
        Expression::ConditionalExpression(c) => {
            expr_uses_param_as_object(&c.test, name)
                || expr_uses_param_as_object(&c.consequent, name)
                || expr_uses_param_as_object(&c.alternate, name)
        }
        Expression::TemplateLiteral(t) => t
            .expressions
            .iter()
            .any(|e| expr_uses_param_as_object(e, name)),
        Expression::StaticMemberExpression(m) => expr_uses_param_as_object(&m.object, name),
        Expression::ComputedMemberExpression(m) => {
            expr_uses_param_as_object(&m.object, name)
                || expr_uses_param_as_object(&m.expression, name)
        }
        _ => false,
    }
}

/// The `Object.keys(..)` argument rooted at `name`: `name`,
/// `name?.field`, `(name?.field || {})` — the null-safe object idiom.
fn obj_keys_arg_rooted(expr: &Expression<'_>, name: &str) -> bool {
    match expr {
        Expression::Identifier(id) => id.name.as_str() == name,
        Expression::StaticMemberExpression(m) => obj_keys_arg_rooted(&m.object, name),
        Expression::ChainExpression(chain) => match chain.expression.as_member_expression() {
            Some(MemberExpression::StaticMemberExpression(m)) => {
                obj_keys_arg_rooted(&m.object, name)
            }
            Some(MemberExpression::ComputedMemberExpression(m)) => {
                obj_keys_arg_rooted(&m.object, name)
            }
            _ => false,
        },
        Expression::ParenthesizedExpression(p) => obj_keys_arg_rooted(&p.expression, name),
        // `(name?.field || {})` — the empty-OBJECT fallback form (distinct
        // from the array form in recv_rooted_at: `{}` not `[]`).
        Expression::LogicalExpression(log) => {
            let rhs_empty =
                matches!(&log.right, Expression::ObjectExpression(o) if o.properties.is_empty());
            rhs_empty && obj_keys_arg_rooted(&log.left, name)
        }
        _ => false,
    }
}
