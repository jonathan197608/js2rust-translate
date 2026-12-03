//! Reassignment-target scan: the JS names a body (or any nested fn inside
//! it) ASSIGNS TO. A binding needs Rust `mut` exactly when such a target
//! exists — JS `let x` / `var x` that is never written again compiles as a
//! plain `let`, which kills the ~2500 `unused_mut` warnings the generated
//! tree carried while `unused_mut` was allowed.
//!
//! Collected name-level (not scope-level): a nested fn that writes a
//! captured outer binding marks that name mutable in the ENCLOSING scope
//! too — the entry install runs over the whole body including nested fn
//! text, so the write is visible where the binding is declared. A nested
//! RE-DECLARATION of the same JS name (a shadowing `let` inside its own
//! body) shares the spelling table's one-entry-per-name contract, so both
//! bindings emit mutable when either is written; the residual over-muting
//! is the price of name-level bookkeeping and is bounded by the corpus
//! having no same-name-shadow declarations (checked: 0 in the corpus).
//!
//! What counts as a write, matching every `let mut` the emitters can
//! produce for a JS binding:
//! - plain and compound assignment (`x = ..`, `x += ..`) to an identifier,
//!   or through a member chain rooted at one (`x[k] = ..`, `x.field = ..`
//!   — the chain builders take `&mut` on the root, and the direct
//!   `x["k"] = ..` slot form needs `let mut x`);
//! - update expressions (`x++`, `x--`);
//! - in-place container methods on the binding (`push`/`pop`/`unshift`/
//!   `shift`/`splice`/`sort`/`reverse` — `Vec`/`Vec<Value>` locals;
//!   `add`/`delete`/`clear` — `StrSet`; `set`/`delete`/`clear` — `StrMap`/
//!   `JsonMap`). Pure methods (`concat`, `slice`, `filter`, ...) return
//!   fresh values and do NOT qualify.
//!
//! `date_set_roots` (the Date-lowering rewrites the receiver) and
//! `eval_mut_hints` stay separate hints — they mark names the LOWERING
//! assigns, which no JS write spells out.
use oxc::ast::ast::{
    AssignmentTarget, CallExpression, Expression, SimpleAssignmentTarget, Statement,
};
use oxc::ast_visit::{walk, Visit};
use std::collections::HashSet;

/// In-place methods that mutate their Rust receiver. `sort`/`reverse` are
/// special: ONLY a statement-position call mutates the binding — an
/// expression-position sort (`dates.sort(cmp)[0]`) lowers to a block that
/// sorts a CLONE (`{ let mut sorted = X.clone(); .. }`, array_ops/sort.rs)
/// and leaves the binding untouched.
const IN_PLACE_METHODS: &[&str] = &[
    "push", "pop", "unshift", "splice", "insert", "clear", "add", "set", "delete",
];
const SORT_LIKE_METHODS: &[&str] = &["sort", "reverse"];

pub(crate) fn scan_mut_targets(
    params: Option<&oxc::ast::ast::FormalParameters<'_>>,
    stmts: &[Statement<'_>],
) -> HashSet<String> {
    scan_mut_target_spans(params, stmts).into_keys().collect()
}

/// Batch3 write-through scan: split a fn's PARAMETER writes into PLAIN
/// re-assignments (`x = ..` — a local rebinding the caller never sees in JS)
/// and MEMBER writes (`x["k"] = ..`, `x.push(..)`, `delete x.k`, an
/// in-place statement sort, `Object.assign(x, ..)`, a write-through forEach —
/// object-content mutations the caller DOES see through JS reference
/// semantics). A param whose kind is Json and which appears in `member`
/// but NOT in `plain` belongs in the helper's write-back set: the helper
/// returns its final value and the call site assigns it back.
///
/// Mirrors the visitor shapes of [`Scan`] below plus the helper-path
/// `helper_param_shapes` (mod.rs): nested `function` declarations are skipped
/// (hoisted helpers receive value copies; their writes never reach this
/// fn's params), while arrow callbacks stay walked (forEach/map lowerings
/// inline them into this body).
pub(crate) fn scan_param_writeback(
    params: &oxc::ast::ast::FormalParameters<'_>,
    body: Option<&oxc::ast::ast::FunctionBody<'_>>,
) -> (HashSet<String>, HashSet<String>) {
    let names: Vec<String> = params
        .items
        .iter()
        .filter_map(|p| p.pattern.get_identifier_name())
        .map(|n| n.to_string())
        .collect();
    scan_names_writeback(&names, body)
}

/// N48-2c: the names-only flavor of [`scan_param_writeback`] — the free
/// variables (captures) of a hoisted nested fn ride the same `args.pop()`
/// VALUE-copy contract as its params, so their member writes classify the
/// same way. `names` may mix params and captures.
pub(crate) fn scan_names_writeback(
    names: &[String],
    body: Option<&oxc::ast::ast::FunctionBody<'_>>,
) -> (HashSet<String>, HashSet<String>) {
    use oxc::ast::ast::{AssignmentTarget, UnaryOperator};
    use oxc::ast_visit::{walk, Visit};

    let param_names: HashSet<String> = names.iter().cloned().collect();
    if param_names.is_empty() {
        return (HashSet::new(), HashSet::new());
    }

    struct Scan {
        params: HashSet<String>,
        plain: HashSet<String>,
        member: HashSet<String>,
    }
    impl<'a> Visit<'a> for Scan {
        fn visit_statement(&mut self, it: &Statement<'a>) {
            // Hoisted nested fns take value copies — skip the declaration.
            if matches!(it, Statement::FunctionDeclaration(_)) {
                return;
            }
            // Statement-position `<param>.sort(cmp)` / `.reverse()` — the
            // only sort shape that mutates the binding in place.
            if let Statement::ExpressionStatement(es) = it {
                if let Expression::CallExpression(call) = &es.expression {
                    if let Expression::StaticMemberExpression(m) = &call.callee {
                        if matches!(m.property.name.as_str(), "sort" | "reverse") {
                            if let Some(root) = member_root(&m.object) {
                                if self.params.contains(&root) {
                                    self.member.insert(root);
                                }
                            }
                        }
                    }
                }
            }
            walk::walk_statement(self, it);
        }

        fn visit_expression(&mut self, it: &Expression<'a>) {
            match it {
                Expression::AssignmentExpression(a) => match &a.left {
                    AssignmentTarget::AssignmentTargetIdentifier(id) => {
                        if self.params.contains(id.name.as_str()) {
                            self.plain.insert(id.name.to_string());
                        }
                    }
                    AssignmentTarget::StaticMemberExpression(_)
                    | AssignmentTarget::ComputedMemberExpression(_) => {
                        if let Some(root) = lvalue_root(&a.left) {
                            if self.params.contains(&root) {
                                self.member.insert(root);
                            }
                        }
                    }
                    _ => {}
                },
                Expression::CallExpression(call) => {
                    if let Expression::StaticMemberExpression(m) = &call.callee {
                        // In-place container method on a BARE param receiver
                        // (same bare-receiver rule as collect_in_place_receiver
                        // — a member-chain receiver lowers to an extracted
                        // local, so the root never sees the mutation there).
                        if matches!(
                            m.property.name.as_str(),
                            "push" | "pop" | "unshift" | "splice" | "fill"
                        ) {
                            if let Expression::Identifier(id) = &m.object {
                                if self.params.contains(id.name.as_str()) {
                                    self.member.insert(id.name.to_string());
                                }
                            }
                        }
                        // N11a write-through forEach rooted at a param:
                        // `p["a"]?.forEach(v => { v["k"] = .. })`.
                        if m.property.name.as_str() == "forEach" {
                            if let Some(root) = member_root(&m.object) {
                                if self.params.contains(&root) {
                                    let wrote = call
                                        .arguments
                                        .first()
                                        .and_then(|a| a.as_expression())
                                        .and_then(|a| match a {
                                            Expression::ArrowFunctionExpression(af) => af
                                                .params
                                                .items
                                                .first()
                                                .and_then(|p| p.pattern.get_identifier_name())
                                                .map(|p0| {
                                                    crate::rust_translator::stmt::arrow_writes_param(af, p0.as_str())
                                                }),
                                            _ => None,
                                        })
                                        .unwrap_or(false);
                                    if wrote {
                                        self.member.insert(root);
                                    }
                                }
                            }
                        }
                        // `Object.assign(param.., ..)` — the merge lowering
                        // rewrites the target root through `gm(&mut ..)`.
                        if m.property.name.as_str() == "assign" {
                            if let Some(arg) =
                                call.arguments.first().and_then(|a| a.as_expression())
                            {
                                if let Some(root) = member_root(arg) {
                                    if self.params.contains(&root) {
                                        self.member.insert(root);
                                    }
                                }
                            }
                        }
                    }
                }
                // `delete param[k]` / `delete param.k` — the receiver is
                // rewritten through `as_object_mut`.
                Expression::UnaryExpression(u) if u.operator == UnaryOperator::Delete => {
                    if let Some(root) = member_root(&u.argument) {
                        if self.params.contains(&root) {
                            self.member.insert(root);
                        }
                    }
                }
                _ => {}
            }
            walk::walk_expression(self, it);
        }
    }

    let mut scan = Scan {
        params: param_names,
        plain: HashSet::new(),
        member: HashSet::new(),
    };
    if let Some(b) = body {
        for s in &b.statements {
            scan.visit_statement(s);
        }
    }
    (scan.plain, scan.member)
}

/// Span-keyed variant of `scan_mut_targets`: each write records WHERE it
/// happens, so a decl can ask "is there a write AFTER me?" — the JS corpus
/// re-declares the same name in sibling loop bodies (182.js declares
/// `todayDaily` 11 times, 10 of them read-only), and the name-level answer
/// over-mutes every instance.
pub(crate) fn scan_mut_target_spans(
    params: Option<&oxc::ast::ast::FormalParameters<'_>>,
    stmts: &[Statement<'_>],
) -> std::collections::HashMap<String, Vec<u32>> {
    scan_mut_binding_layout(params, stmts).0
}

/// Writes + same-name re-declaration layout. The decl list lets the decl
/// gate close a read-only instance's window at the NEXT same-name `let`/
/// `const` re-declaration (workbench531 declares `let resp = await
/// graphql(..)` in several if-blocks; only the instance whose window holds a
/// write gets `mut`). `var` re-declarations share ONE binding (fn-level), so
/// they are NOT recorded as window boundaries.
pub(crate) fn scan_mut_binding_layout(
    params: Option<&oxc::ast::ast::FormalParameters<'_>>,
    stmts: &[Statement<'_>],
) -> (
    std::collections::HashMap<String, Vec<u32>>,
    std::collections::HashMap<String, Vec<u32>>,
) {
    let mut scan = Scan {
        hits: Vec::new(),
        decls: Vec::new(),
    };
    if let Some(ps) = params {
        for p in &ps.items {
            scan.visit_formal_parameter(p);
        }
    }
    for s in stmts {
        scan.visit_statement(s);
    }
    let mut writes: std::collections::HashMap<String, Vec<u32>> = std::collections::HashMap::new();
    for (name, span) in scan.hits {
        writes.entry(name).or_default().push(span);
    }
    let mut decls: std::collections::HashMap<String, Vec<u32>> = std::collections::HashMap::new();
    for (name, span) in scan.decls {
        decls.entry(name).or_default().push(span);
    }
    (writes, decls)
}

/// Write-THROUGH forEach roots: receivers of `X.forEach(cb)` whose callback
/// writes the element (through a member chain rooted at it, or outright).
/// The forEach lowering rewrites such receivers through
/// `gm(&mut <root>, ..)` — the JS source has no assignment rooted at the
/// receiver, so the plain reassignment scan cannot see them (ai_gen
/// `data.accept_complete_values?.forEach(obj => { obj.attr = .. })` needs
/// `let mut data`).
///
/// for-of is deliberately NOT scanned: a for-of body writing the loop
/// element lowers to an OWNED-CLONE traversal (`for mut elem in
/// recv..clone()`) whose writes land on the element copy, so the receiver
/// never needs `mut`.
///
/// The write test reuses the loop emitters' own predicate
/// (`crate::rust_translator::stmt::loop_stmt::foreach::arrow_writes_param`),
/// so the scan and the emitter answer identically for the same shape.
pub(crate) fn scan_iter_write_through_roots(stmts: &[Statement<'_>]) -> HashSet<String> {
    scan_iter_write_through_roots_spans(stmts)
        .into_iter()
        .map(|(name, _span)| name)
        .collect()
}

/// Write-target roots of a single expression (the C-style for-loop's UPDATE
/// clause lives outside the statement list the body scan walks —
/// `for (let i = 0, len = items.length; i < len; i++)` writes `i` there and
/// only there). The C-style lowering force-marks exactly these names.
pub(crate) fn expression_write_roots(e: &Expression<'_>) -> Vec<String> {
    struct W {
        roots: Vec<String>,
    }
    impl<'a> oxc::ast_visit::Visit<'a> for W {
        fn visit_expression(&mut self, it: &Expression<'a>) {
            match it {
                Expression::AssignmentExpression(a) => {
                    if let Some(name) = lvalue_root(&a.left) {
                        self.roots.push(name);
                    }
                }
                Expression::UpdateExpression(u) => {
                    if let Some(name) = simple_target_root(&u.argument) {
                        self.roots.push(name);
                    }
                }
                _ => {}
            }
            oxc::ast_visit::walk::walk_expression(self, it);
        }
    }
    let mut w = W { roots: Vec::new() };
    w.visit_expression(e);
    w.roots
}

/// Span-keyed variant: the write-through rewrite happens AT the forEach
/// call, so the recorded position is the call span start.
pub(crate) fn scan_iter_write_through_roots_spans(stmts: &[Statement<'_>]) -> Vec<(String, u32)> {
    use crate::rust_translator::stmt::arrow_writes_param;

    struct Scan {
        hits: Vec<(String, u32)>,
    }
    impl<'a> oxc::ast_visit::Visit<'a> for Scan {
        fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
            if let Expression::StaticMemberExpression(m) = &call.callee {
                if m.property.name.as_str() == "forEach" {
                    if let Some(cb) = call.arguments.first().and_then(|a| a.as_expression()) {
                        let wrote = match cb {
                            Expression::ArrowFunctionExpression(arrow) => arrow
                                .params
                                .items
                                .first()
                                .and_then(|p| p.pattern.get_identifier_name())
                                .is_some_and(|p| arrow_writes_param(arrow, p.as_str())),
                            _ => false,
                        };
                        if wrote {
                            if let Some(root) = member_root(&m.object) {
                                self.hits.push((root, call.span.start));
                            }
                        }
                    }
                }
            }
            oxc::ast_visit::walk::walk_call_expression(self, call);
        }
    }

    let mut scan = Scan { hits: Vec::new() };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.hits
}

/// Per-FIELD writes through a pair-split part: `x.<field>.push(..)` /
/// `x.<field>.unshift(..)` lower to an in-place mutation of the EXTRACTED
/// `<x><suffix>` local (no assignment expression roots at the JS name), so
/// the pair-split emitter asks per part whether this field was written.
/// Only the single-segment member chain is collected (`x.field` — the
/// split-part shape); a deeper chain is not a split-part access.
pub(crate) fn scan_member_vec_part_writes(stmts: &[Statement<'_>]) -> Vec<(String, String, u32)> {
    const PART_MUTATORS: &[&str] = &["push", "unshift"];

    struct Scan {
        hits: Vec<(String, String, u32)>,
    }
    impl<'a> oxc::ast_visit::Visit<'a> for Scan {
        fn visit_statement(&mut self, it: &Statement<'a>) {
            // Skip named nested fns: hoisted into value-parameterized
            // helpers, so their writes never land on this scope's binding.
            if matches!(it, Statement::FunctionDeclaration(_)) {
                return;
            }
            oxc::ast_visit::walk::walk_statement(self, it);
        }

        fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
            if let Expression::StaticMemberExpression(m) = &call.callee {
                if PART_MUTATORS.contains(&m.property.name.as_str()) {
                    // `x.field.push(..)` — callee.object is the single-segment
                    // member `x.field` rooted at a bare identifier.
                    if let Expression::StaticMemberExpression(inner) = &m.object {
                        if let Expression::Identifier(root) = &inner.object {
                            self.hits.push((
                                root.name.to_string(),
                                inner.property.name.to_string(),
                                call.span.start,
                            ));
                        }
                    }
                }
            }
            oxc::ast_visit::walk::walk_call_expression(self, call);
        }
    }

    let mut scan = Scan { hits: Vec::new() };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.hits
}

/// The identifier at the root of an lvalue, unwrapping parens and optional
/// chains: `x`, `x[k]`, `x.a.b`, `(x?.a)[k]` all root at `x`. oxc flattens
/// the `SimpleAssignmentTarget` variants onto `AssignmentTarget`, so the
/// bare-identifier and member forms match directly here; destructuring
/// targets (`[a, b] = ..`) are not a corpus shape and fall to `_`.
pub(crate) fn lvalue_root(t: &AssignmentTarget<'_>) -> Option<String> {
    match t {
        AssignmentTarget::AssignmentTargetIdentifier(id) => Some(id.name.to_string()),
        AssignmentTarget::StaticMemberExpression(m) => member_root(&m.object),
        AssignmentTarget::ComputedMemberExpression(m) => member_root(&m.object),
        _ => None,
    }
}

fn simple_target_root(s: &SimpleAssignmentTarget<'_>) -> Option<String> {
    match s {
        SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => Some(id.name.to_string()),
        SimpleAssignmentTarget::StaticMemberExpression(m) => member_root(&m.object),
        SimpleAssignmentTarget::ComputedMemberExpression(m) => member_root(&m.object),
        _ => None,
    }
}

/// Root of a member-chain expression (`x[k]`, `x.a.b`, `(x?.a)[k]`).
/// Also unwraps `(x?.a || [])` null-guards (LogicalExpression left) and
/// bare `x?.a` chains — the forEach receivers the corpus iterates
/// (`(once?.attr_list || []).forEach(item => { item.pay_method = .. })`,
/// routes/32订单修改) root at the local the loop lowerings take `&mut` on.
pub(crate) fn member_root(e: &Expression<'_>) -> Option<String> {
    let mut cursor = e;
    loop {
        match cursor {
            Expression::Identifier(id) => return Some(id.name.to_string()),
            Expression::StaticMemberExpression(m) => cursor = &m.object,
            Expression::ComputedMemberExpression(m) => cursor = &m.object,
            Expression::ParenthesizedExpression(p) => cursor = &p.expression,
            Expression::LogicalExpression(l) => cursor = &l.left,
            Expression::ChainExpression(c) => match &c.expression {
                oxc::ast::ast::ChainElement::CallExpression(call) => cursor = &call.callee,
                other => {
                    let me = other.as_member_expression()?;
                    match me {
                        oxc::ast::ast::MemberExpression::StaticMemberExpression(m) => {
                            cursor = &m.object
                        }
                        oxc::ast::ast::MemberExpression::ComputedMemberExpression(m) => {
                            cursor = &m.object
                        }
                        _ => return None,
                    }
                }
            },
            _ => return None,
        }
    }
}

struct Scan {
    hits: Vec<(String, u32)>,
    /// Same-name `let`/`const` re-declarations (window boundaries; `var` is
    /// fn-level-shared and never recorded).
    decls: Vec<(String, u32)>,
}

impl<'a> Visit<'a> for Scan {
    fn visit_variable_declaration(&mut self, it: &oxc::ast::ast::VariableDeclaration<'a>) {
        // Record the per-declarator re-declaration layout (let/const only —
        // a `var` re-declares the SAME fn-level binding), then walk the
        // initializers for writes (walk descends into declarators).
        if !matches!(it.kind, oxc::ast::ast::VariableDeclarationKind::Var) {
            for d in &it.declarations {
                if let Some(name) = d.id.get_identifier_name() {
                    self.decls.push((name.to_string(), d.span.start));
                }
            }
        }
        walk::walk_variable_declaration(self, it);
    }

    fn visit_statement(&mut self, it: &Statement<'a>) {
        // A named nested fn (`async function getParams() {..}`) is hoisted
        // into a standalone helper whose captured outer bindings arrive as
        // VALUE parameters (`args.pop()` clones) — its writes land on the
        // helper's own copies and never reach THIS scope's bindings. Skip
        // the whole declaration so its body writes cannot pollute this
        // scope's write window (they would otherwise over-mute this scope's
        // same-named read-only instance). Arrow callbacks are NOT skipped:
        // the forEach/map lowering inlines them into this scope's code, so
        // their capture writes are real writes here. The skip matches the
        // hoist recognizer (mod.rs reads nested fns exactly as
        // `Statement::FunctionDeclaration`).
        if matches!(it, Statement::FunctionDeclaration(_)) {
            return;
        }
        // Statement-position `<recv>.sort(cmp)` / `<recv>.reverse()` — the
        // only sort shape that mutates the binding in place (an expression-
        // position sort lowers to a clone-and-sort block, array_ops/sort.rs).
        if let Statement::ExpressionStatement(es) = it {
            if let Expression::CallExpression(call) = &es.expression {
                if let Expression::StaticMemberExpression(m) = &call.callee {
                    if SORT_LIKE_METHODS.contains(&m.property.name.as_str()) {
                        if let Some(root) = member_root(&m.object) {
                            self.hits.push((root, call.span.start));
                        }
                    }
                }
            }
        }
        walk::walk_statement(self, it);
    }

    fn visit_expression(&mut self, it: &Expression<'a>) {
        match it {
            Expression::AssignmentExpression(a) => match &a.operator {
                oxc::ast::ast::AssignmentOperator::Assign
                | oxc::ast::ast::AssignmentOperator::Addition
                | oxc::ast::ast::AssignmentOperator::Subtraction
                | oxc::ast::ast::AssignmentOperator::Multiplication
                | oxc::ast::ast::AssignmentOperator::Division
                | oxc::ast::ast::AssignmentOperator::Remainder
                | oxc::ast::ast::AssignmentOperator::ShiftLeft
                | oxc::ast::ast::AssignmentOperator::ShiftRight
                | oxc::ast::ast::AssignmentOperator::ShiftRightZeroFill
                | oxc::ast::ast::AssignmentOperator::BitwiseOR
                | oxc::ast::ast::AssignmentOperator::BitwiseXOR
                | oxc::ast::ast::AssignmentOperator::BitwiseAnd
                | oxc::ast::ast::AssignmentOperator::LogicalAnd
                | oxc::ast::ast::AssignmentOperator::LogicalOr
                | oxc::ast::ast::AssignmentOperator::LogicalNullish => {
                    if let Some(name) = lvalue_root(&a.left) {
                        self.hits.push((name, a.span.start));
                    }
                }
                _ => {}
            },
            Expression::UpdateExpression(u) => {
                if let Some(name) = simple_target_root(&u.argument) {
                    self.hits.push((name, u.span.start));
                }
            }
            // In-place container method on a binding: `codes.push(..)`,
            // `seen.add(..)`, `lastMyselfTags.set(..)`, `x.sort()`. The
            // receiver may itself be a chain root (`resp.q[0].list.push(..)`
            // — the chain builder takes `&mut` on `resp`).
            Expression::CallExpression(call) => {
                collect_in_place_receiver(call, &mut self.hits);
                // `Object.assign(<target>, ..)` — the merge lowering rewrites
                // the target through `gm(&mut <root>, ..)` + a per-key copy,
                // and the JS source has NO assignment expression to visit
                // (create_order.js `Object.assign(params.order_data, ..)`).
                if let Expression::StaticMemberExpression(m) = &call.callee {
                    if m.property.name.as_str() == "assign"
                        && matches!(
                            &m.object,
                            Expression::Identifier(id) if id.name.as_str() == "Object"
                        )
                    {
                        if let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) {
                            if let Some(root) = member_root(arg) {
                                self.hits.push((root, call.span.start));
                            }
                        }
                    }
                }
            }
            // `delete x[k]` / `delete x.f` — the delete lowering rewrites the
            // receiver through `as_object_mut` (unary.rs), so the binding
            // needs `mut` although no assignment is spelled out
            // (func_ai_gen `for (key in obj) { .. delete obj[key] }`).
            // member_root only matches member chains, so bare-id deletes are
            // naturally excluded.
            Expression::UnaryExpression(u)
                if u.operator == oxc::ast::ast::UnaryOperator::Delete =>
            {
                if let Some(root) = member_root(&u.argument) {
                    self.hits.push((root, u.span.start));
                }
            }
            _ => {}
        }
        walk::walk_expression(self, it);
    }

    // `for (x of items)` / `for (x in obj)` with a PRE-DECLARED `x`: the
    // loop header assigns the binding every iteration (a `let`/`var`
    // declaration left is a fresh binding and does not count).
    fn visit_for_of_statement(&mut self, it: &oxc::ast::ast::ForOfStatement<'a>) {
        if !matches!(
            it.left,
            oxc::ast::ast::ForStatementLeft::VariableDeclaration(_)
        ) {
            if let Some(t) = it.left.as_assignment_target() {
                if let Some(name) = lvalue_root(t) {
                    self.hits.push((name, it.span.start));
                }
            }
        }
        walk::walk_for_of_statement(self, it);
    }

    fn visit_for_in_statement(&mut self, it: &oxc::ast::ast::ForInStatement<'a>) {
        if !matches!(
            it.left,
            oxc::ast::ast::ForStatementLeft::VariableDeclaration(_)
        ) {
            if let Some(t) = it.left.as_assignment_target() {
                if let Some(name) = lvalue_root(t) {
                    self.hits.push((name, it.span.start));
                }
            }
        }
        walk::walk_for_in_statement(self, it);
    }
}

/// Batch3 write-through: roots the CALL-SITE write-back will ASSIGN, with
/// the call span so the write lands inside the decl window. A call whose
/// callee is a write-through helper (nested `writeback_params` or a
/// `helper_writebacks` entry) gets its mutated-argument roots assigned after
/// the call — `data = __wb[1].clone()` or a guarded slot write
/// `data[&("a")][&("b")] = __wb[1].clone()` — so every root binding must
/// emit `let mut` even though the JS source never spells an assignment into
/// it (JS passes the object by reference; the write-back is the machine's
/// spelling of that reference returning). Installed alongside the other mut
/// hints so the decl emitters see it in time.
/// Pre-frame write-back entry of one nested callee: the PARAM indexes it
/// mutates (Batch3) plus the CAPTURE names (N48-2c) — both assign into the
/// CALLER's bindings at the call site.
#[derive(Debug, Clone, Default)]
pub(crate) struct WbEntry {
    pub params: Vec<usize>,
    pub captures: Vec<String>,
}

impl WbEntry {
    pub fn is_empty(&self) -> bool {
        self.params.is_empty() && self.captures.is_empty()
    }
}

/// Returns `(param_roots, capture_roots)` — the PARAM write-back argument
/// roots (name-level safe: they also feed the no-layer fallback) and the
/// CAPTURE write-back names. The capture half feeds the SPAN layer ONLY:
/// name-level tables are consulted by decls with no span context and would
/// over-mute every same-named binding (workbench531 declares ctx_obj in a
/// dozen helpers; only the entry instance whose window holds the call
/// gets mut).
#[allow(clippy::type_complexity)]
pub(crate) fn scan_writeback_call_roots(
    ctx: &crate::rust_translator::env::RouteCtx<'_>,
    nested_wbs: &std::collections::HashMap<String, WbEntry>,
    stmts: &[Statement<'_>],
) -> (Vec<(String, u32)>, Vec<(String, u32)>) {
    use oxc::ast_visit::{walk, Visit};

    struct Scan<'a, 'b, 'c> {
        ctx: &'a crate::rust_translator::env::RouteCtx<'b>,
        nested_wbs: &'c std::collections::HashMap<String, WbEntry>,
        refs: &'c std::collections::HashMap<String, Vec<super::RefSite>>,
        /// depth-0 call sites `(callee JS name, call span start)` in this
        /// body (nested fn bodies excluded) — a LATER call whose callee
        /// reads the name picks up the restored binding through its
        /// appended capture argument.
        calls: &'c Vec<(String, u32)>,
        /// callee JS name -> every identifier its body references (the
        /// tier's nested `function` declarations, any depth inside).
        nested_refs: &'c std::collections::HashMap<String, std::collections::HashSet<String>>,
        /// span starts of `<call>` expressions that ARE the value of a
        /// `return` inside a try-with-finally (paren/await chains
        /// unwrapped): the capture-temp lowering delivers them by `break`,
        /// so no later statement observes their loads.
        return_calls: &'c std::collections::HashSet<u32>,
        /// reference sets of the ENCLOSING `finally` blocks (outermost
        /// first): the only observers of a return-position write-back.
        finalizers: Vec<std::collections::HashSet<String>>,
        roots: Vec<(String, u32)>,
        caps: Vec<(String, u32)>,
    }
    impl<'a, 'b, 'c> Scan<'a, 'b, 'c> {
        /// Is the write-back into `name` at the call `[call_start, call_end)`
        /// DEAD? Mirrors the emitters exactly: the try-capture `wb_tail`
        /// strip (return-position call, no enclosing finalizer reads the
        /// name — see the `finally_ref_names` gate in core.rs) and the
        /// per-slot dead-set (no depth-0 read after, no later call to a
        /// callee that reads it).
        fn slot_dead(&self, name: &str, call_start: u32, call_end: u32) -> bool {
            if self.return_calls.contains(&call_start) {
                return !self.finalizers.iter().any(|f| f.contains(name));
            }
            let read_after = self
                .refs
                .get(name)
                .map(|rs| rs.iter().any(|&(s, depth)| depth == 0 && s > call_end))
                .unwrap_or(false);
            if read_after {
                return false;
            }
            let later_reader_call = self.calls.iter().any(|(callee, span)| {
                *span > call_end
                    && self
                        .nested_refs
                        .get(callee)
                        .is_some_and(|r| r.contains(name))
            });
            !later_reader_call
        }
    }
    impl<'a, 'b, 'c> Visit<'a> for Scan<'a, 'b, 'c> {
        fn visit_statement(&mut self, it: &Statement<'a>) {
            // Tier boundary: a nested `function` declaration's body is
            // translated with its OWN bindings — a call inside it writes
            // back into THAT fn's shadows, never into the enclosing tier's
            // same-named bindings. Scanning through would float the write
            // into the outer decl's window and mute a read-only binding
            // (routes/182's second `chatroom_robot_map`).
            if matches!(it, Statement::FunctionDeclaration(_)) {
                return;
            }
            walk::walk_statement(self, it);
        }
        fn visit_try_statement(&mut self, it: &oxc::ast::ast::TryStatement<'a>) {
            let pushed = it.finalizer.as_deref().map(|fin| {
                super::borrow_use::scan_ident_ref_spans(&fin.body)
                    .into_keys()
                    .collect::<std::collections::HashSet<String>>()
            });
            let has = pushed.is_some();
            if let Some(f) = pushed {
                self.finalizers.push(f);
            }
            walk::walk_try_statement(self, it);
            if has {
                self.finalizers.pop();
            }
        }
        fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
            if let Expression::Identifier(id) = &call.callee {
                // Nested hoisted fn: write-back params live on the binding,
                // or on the PRE-FRAME table (the body pre-scan runs before
                // emit_hoisted pushes its scope frame). Top-level helper:
                // resolve the unique name, then the pipeline table.
                // N48-2c: the CAPTURE write-backs ride the same contract —
                // frame entries and the pipeline table carry them as names;
                // the pipeline helper table's params-only Vec (from
                // helper_writeback_scan) wraps into params alone.
                let wbs: WbEntry = match self.ctx.lookup_nested(id.name.as_str()) {
                    Some(b) => WbEntry {
                        params: b.writeback_params,
                        captures: b.writeback_captures,
                    },
                    None => match self.nested_wbs.get(id.name.as_str()) {
                        Some(w) if !w.is_empty() => w.clone(),
                        _ => match self.ctx.fn_lookup.get(id.name.as_str()) {
                            // Only a Rust-translated helper exposes the
                            // `[ret, wb..]` array the unwrapper reads; a
                            // by-name `run_fn_dyn` callee keeps the plain
                            // Value contract (the emitter then emits NO
                            // write-back block — marking its argument roots
                            // would only over-mute).
                            Some(info) if info.rust_fn.is_some() => WbEntry {
                                params: self
                                    .ctx
                                    .helper_writebacks
                                    .get(&info.unique_name)
                                    .cloned()
                                    .unwrap_or_default(),
                                captures: Vec::new(),
                            },
                            None => WbEntry::default(),
                            Some(_) => WbEntry::default(),
                        },
                    },
                };
                for pi in wbs.params {
                    if let Some(arg) = call.arguments.get(pi).and_then(|a| a.as_expression()) {
                        // Same argument forms the call-site emitter writes
                        // back: a bare JSON binding, or a member chain whose
                        // root binding hosts the slot write.
                        let root = match arg {
                            Expression::Identifier(r) => Some(r.name.to_string()),
                            _ => member_root(arg),
                        };
                        if let Some(root) = root {
                            if self.slot_dead(&root, call.span.start, call.span.end) {
                                // The caller never reads the binding past the
                                // call — JS cannot observe the mutation; the
                                // emitter drops the load, so no `mut` here.
                                self.ctx
                                    .wb_dead_slots
                                    .borrow_mut()
                                    .insert((root, call.span.start));
                                continue;
                            }
                            self.roots.push((root, call.span.start));
                        }
                    }
                }
                for cap in wbs.captures {
                    if self.slot_dead(&cap, call.span.start, call.span.end) {
                        self.ctx
                            .wb_dead_slots
                            .borrow_mut()
                            .insert((cap, call.span.start));
                        continue;
                    }
                    self.caps.push((cap, call.span.start));
                }
            }
            walk::walk_call_expression(self, call);
        }
    }

    let refs = super::borrow_use::scan_ident_ref_spans(stmts);
    // Pre-pass data for `slot_dead`: depth-0 calls, the tier's nested-fn
    // reference sets, and direct-return call spans (try-capture strip).
    let (calls, nested_refs, return_calls) = collect_wb_dead_facts(stmts);
    let mut scan = Scan {
        ctx,
        nested_wbs,
        refs: &refs,
        calls: &calls,
        nested_refs: &nested_refs,
        return_calls: &return_calls,
        finalizers: Vec::new(),
        roots: Vec::new(),
        caps: Vec::new(),
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    (scan.roots, scan.caps)
}

/// The span start of `<call>` when `e` is a call (optionally wrapped in
/// parentheses and ONE `await`) — the shapes the return translators treat as
/// "the whole value is this call".
fn direct_call_span(e: &oxc::ast::ast::Expression<'_>) -> Option<u32> {
    use oxc::ast::ast::Expression;
    let mut cur = e;
    let mut awaited = false;
    loop {
        match cur {
            Expression::ParenthesizedExpression(p) => cur = &p.expression,
            Expression::AwaitExpression(a) if !awaited => {
                awaited = true;
                cur = &a.argument;
            }
            Expression::CallExpression(c) => return Some(c.span.start),
            _ => return None,
        }
    }
}

/// Pre-pass facts for the write-back dead-slot decision in
/// [`scan_writeback_call_roots`]:
/// - every depth-0 call `(callee JS name, span start)` of this body (nested
///   `function` declaration bodies are a tier boundary — their calls assign
///   into their OWN shadows);
/// - each nested fn's referenced-name set (any depth inside its body) — a
///   later call to it reads the restored binding through its capture arg;
/// - span starts of calls that are the DIRECT value of a `return` inside a
///   try-with-finally (the capture-temp path delivers by `break`, so later
///   statements never observe their loads).
#[allow(clippy::type_complexity)]
fn collect_wb_dead_facts(
    stmts: &[Statement<'_>],
) -> (
    Vec<(String, u32)>,
    std::collections::HashMap<String, std::collections::HashSet<String>>,
    std::collections::HashSet<u32>,
) {
    use oxc::ast_visit::{walk, Visit};

    #[derive(Default)]
    struct Facts {
        calls: Vec<(String, u32)>,
        nested_refs: std::collections::HashMap<String, std::collections::HashSet<String>>,
        return_calls: std::collections::HashSet<u32>,
        try_finally_depth: usize,
    }
    impl<'a> Visit<'a> for Facts {
        fn visit_statement(&mut self, it: &Statement<'a>) {
            if let Statement::FunctionDeclaration(fd) = it {
                if let (Some(id), Some(body)) = (&fd.id, fd.body.as_deref()) {
                    let refs: std::collections::HashSet<String> =
                        super::borrow_use::scan_ident_ref_spans(&body.statements)
                            .into_keys()
                            .collect();
                    self.nested_refs.insert(id.name.to_string(), refs);
                }
                return;
            }
            walk::walk_statement(self, it);
        }
        fn visit_try_statement(&mut self, it: &oxc::ast::ast::TryStatement<'a>) {
            let has = it.finalizer.is_some();
            if has {
                self.try_finally_depth += 1;
            }
            walk::walk_try_statement(self, it);
            if has {
                self.try_finally_depth -= 1;
            }
        }
        fn visit_return_statement(&mut self, it: &oxc::ast::ast::ReturnStatement<'a>) {
            if self.try_finally_depth > 0 {
                if let Some(span) = it.argument.as_ref().and_then(direct_call_span) {
                    self.return_calls.insert(span);
                }
            }
            walk::walk_return_statement(self, it);
        }
        fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
            if let Expression::Identifier(id) = &it.callee {
                self.calls.push((id.name.to_string(), it.span.start));
            }
            walk::walk_call_expression(self, it);
        }
    }
    let mut f = Facts::default();
    for s in stmts {
        f.visit_statement(s);
    }
    (f.calls, f.nested_refs, f.return_calls)
}

/// Batch3.5 alias write-through scan: `const/let alias = source[idx]` whose
/// body MUTATES the alias through a member write / delete / in-place method.
/// JS binds the alias by reference, so those writes land on `source[idx]`;
/// the translated decl clones the element, and without the write-back every
/// mutation would vanish (routes/178's `item["maxScale"] = ..` feeding the
/// later `JSON.stringify(currentLogisticsConfig)` selector, ai_gen's
/// `complexTypeEmptyFilter` deletes). Returns the confirmed alias->source
/// pairs (JS names) plus the source roots that must emit `let mut` (the
/// write-back assigns into the source slot).
///
/// A PLAIN re-assignment of the alias (`alias = other; alias.k = v`)
/// disqualifies it — the rebind redirects the alias away from the source
/// slot and a blind write-back would store the wrong object. Nested
/// `function` declarations are skipped (same rule as the other scans).
#[allow(clippy::type_complexity)]
pub(crate) fn scan_alias_write_pairs(
    stmts: &[Statement<'_>],
) -> (Vec<(String, String)>, Vec<(String, u32)>) {
    use oxc::ast::ast::{AssignmentTarget, UnaryOperator};
    use oxc::ast_visit::{walk, Visit};

    struct Scan {
        /// candidate `alias -> source` declarations, declaration order.
        decls: Vec<(String, String)>,
        /// alias member-write / delete / in-place mutation spans.
        member: Vec<(String, u32)>,
        /// aliases plainly re-assigned (disqualify).
        plain: HashSet<String>,
    }
    impl<'a> Visit<'a> for Scan {
        fn visit_statement(&mut self, it: &Statement<'a>) {
            if matches!(it, Statement::FunctionDeclaration(_)) {
                return;
            }
            walk::walk_statement(self, it);
        }

        fn visit_variable_declarator(&mut self, it: &oxc::ast::ast::VariableDeclarator<'a>) {
            if let Some(alias) = it.id.get_identifier_name() {
                if let Some(oxc::ast::ast::Expression::ComputedMemberExpression(m)) = &it.init {
                    if let oxc::ast::ast::Expression::Identifier(src) = &m.object {
                        self.decls.push((alias.to_string(), src.name.to_string()));
                    }
                }
            }
            walk::walk_variable_declarator(self, it);
        }

        fn visit_expression(&mut self, it: &Expression<'a>) {
            match it {
                Expression::AssignmentExpression(a) => match &a.left {
                    AssignmentTarget::AssignmentTargetIdentifier(id) => {
                        self.plain.insert(id.name.to_string());
                    }
                    AssignmentTarget::StaticMemberExpression(_)
                    | AssignmentTarget::ComputedMemberExpression(_) => {
                        if let Some(root) = lvalue_root(&a.left) {
                            self.member.push((root, a.span.start));
                        }
                    }
                    _ => {}
                },
                Expression::CallExpression(call) => {
                    if let Expression::StaticMemberExpression(m) = &call.callee {
                        if matches!(
                            m.property.name.as_str(),
                            "push" | "pop" | "unshift" | "splice" | "fill"
                        ) {
                            if let Expression::Identifier(id) = &m.object {
                                self.member.push((id.name.to_string(), call.span.start));
                            }
                        }
                        if m.property.name.as_str() == "assign" {
                            if let Some(arg) =
                                call.arguments.first().and_then(|a| a.as_expression())
                            {
                                if let Some(root) = member_root(arg) {
                                    self.member.push((root, call.span.start));
                                }
                            }
                        }
                    }
                }
                Expression::UnaryExpression(u) if u.operator == UnaryOperator::Delete => {
                    if let Some(root) = member_root(&u.argument) {
                        self.member.push((root, u.span.start));
                    }
                }
                _ => {}
            }
            walk::walk_expression(self, it);
        }
    }

    let mut scan = Scan {
        decls: Vec::new(),
        member: Vec::new(),
        plain: HashSet::new(),
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    let mut pairs = Vec::new();
    let mut source_spans: Vec<(String, u32)> = Vec::new();
    for (alias, source) in scan.decls {
        // Re-declaration of the same alias name: the LAST candidate wins the
        // pair (same name-level contract as the mut tables) — dedupe here.
        if pairs.iter().any(|(a, _)| a == &alias) {
            continue;
        }
        if scan.plain.contains(&alias) {
            continue;
        }
        let alias_spans: Vec<u32> = scan
            .member
            .iter()
            .filter(|(n, _)| n == &alias)
            .map(|(_, s)| *s)
            .collect();
        if alias_spans.is_empty() {
            continue;
        }
        // The alias's member writes ARE the source slot's writes (the
        // write-back runs right after each) — hand the spans over so the
        // source decl lands in the write window.
        for s in alias_spans {
            source_spans.push((source.clone(), s));
        }
        pairs.push((alias, source));
    }
    (pairs, source_spans)
}

fn collect_in_place_receiver(call: &CallExpression<'_>, out: &mut Vec<(String, u32)>) {
    let Expression::StaticMemberExpression(m) = &call.callee else {
        return;
    };
    if !IN_PLACE_METHODS.contains(&m.property.name.as_str()) {
        return;
    }
    // A BARE identifier (possibly behind parens / a null-guard) lowers to an
    // in-place write on the binding itself (`x.push(..)` emits `x.push(..)`;
    // `(x || []).push(..)` emits `x.as_array_mut()`). A REAL member chain
    // (`modification.input.push(..)`, routes/16af8) lowers to an owned
    // EXTRACTED local (the json_vec hint) whose writes never reach the root,
    // so marking the root would over-mute a read-only binding. `shift` is
    // not on the list at all: its lowering clones the receiver in every
    // shape and never writes the binding.
    if let Expression::Identifier(id) = unwrap_guarded(&m.object) {
        out.push((id.name.to_string(), call.span.start));
    }
}

/// Unwrap parens and null-guard lefts down to a bare identifier; a member
/// layer anywhere along the way disqualifies (see collect_in_place_receiver).
fn unwrap_guarded<'a>(e: &'a Expression<'a>) -> &'a Expression<'a> {
    let mut cursor = e;
    loop {
        match cursor {
            Expression::Identifier(_) => return cursor,
            Expression::ParenthesizedExpression(p) => cursor = &p.expression,
            Expression::LogicalExpression(l) => cursor = &l.left,
            _ => return cursor, // member chains / calls / literals: caller rejects
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc::allocator::Allocator;
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    fn scan(src: &str) -> HashSet<String> {
        let allocator = Allocator::default();
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let ret = Parser::new(&allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "{:?}", ret.diagnostics);
        scan_mut_targets(None, &ret.program.body)
    }

    #[test]
    fn plain_reads_do_not_mark() {
        let out = scan("let x = 1; let y = x + 1; f(x, y);");
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn assignments_and_updates_mark() {
        let out = scan(
            "let x = 1; x = 2; let y = 0; y += 3; let z = 0; z++; let w = []; w[0] = 1; let o = {}; o.k = 2;",
        );
        assert!(out.contains("x"), "{out:?}");
        assert!(out.contains("y"), "{out:?}");
        assert!(out.contains("z"), "{out:?}");
        assert!(out.contains("w"), "{out:?}");
        assert!(out.contains("o"), "{out:?}");
    }

    #[test]
    fn in_place_methods_mark_but_pure_do_not() {
        let out = scan(
            "let a = []; a.push(1); a.sort(); let b = []; b.concat(a); let s = new Set(); s.add(1); let m = new Map(); m.set(2, 3);",
        );
        assert!(out.contains("a"), "{out:?}");
        assert!(out.contains("s"), "{out:?}");
        assert!(out.contains("m"), "{out:?}");
        assert!(!out.contains("b"), "{out:?}");
    }

    #[test]
    fn nested_fn_writes_do_not_mark_the_captured_name() {
        // A named nested fn is hoisted into a value-parameterized helper:
        // its capture writes land on the helper's own `args.pop()` copy and
        // never on the outer binding, so the entry-level scan skips the
        // whole FunctionDeclaration (marking the name would over-mute this
        // scope's read-only instance). Arrow callbacks stay walked — the
        // forEach lowering inlines them, and their capture writes are real.
        let out = scan("let flag = false; function toggle() { flag = true; } toggle();");
        assert!(!out.contains("flag"), "{out:?}");
        let cb = scan("let flag = false; [1].forEach(() => { flag = true; });");
        assert!(cb.contains("flag"), "{cb:?}");
    }

    #[test]
    fn bare_loop_left_and_member_update_mark() {
        // `for (x of items)` with a pre-declared x assigns it per iteration;
        // `x.k++` mutates through the member root.
        let out = scan("let x; for (x of items) {} let o = {}; o.k++; let y = 0; y--; y[1] += 2;");
        assert!(out.contains("x"), "{out:?}");
        assert!(out.contains("o"), "{out:?}");
        assert!(out.contains("y"), "{out:?}");
    }

    #[test]
    fn delete_and_object_assign_mark_their_roots() {
        // `delete obj[key]` (the delete lowering rewrites the receiver as
        // `as_object_mut`) and `Object.assign(params.order_data, ..)` (the
        // merge lowering rewrites the root through `gm(&mut ..)`) mutate
        // bindings no assignment spells out.
        let out = scan(
            "let obj = {}; delete obj[key]; let p = {}; Object.assign(p.order_data, src); \
             let q = {}; Object.assign(q, other);",
        );
        assert!(out.contains("obj"), "{out:?}");
        assert!(out.contains("p"), "{out:?}");
        assert!(out.contains("q"), "{out:?}");
    }
}
