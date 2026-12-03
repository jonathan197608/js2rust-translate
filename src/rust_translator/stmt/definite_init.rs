//! P7 — definite-assignment analysis for bare JS declarations (the
//! 《翻译器遗留问题》"合成初值死赋值" batch — now archived, zero
//! residual items; see the corpus project's docs/archive notes).
//!
//! A bare JS declaration (`let x;` — no initializer; also the multi-
//! declarator `let a, x;` and the ASI no-semicolon form) has NO initial
//! value. Rust requires one, so [`decl_no_init`] synthesizes a default
//! (`= None` / `= 0` / `= serde_json::Value::Null`). The JS's first real
//! write then overwrites the synthesized value before any read, and rustc
//! fires `unused_assignments` on a value JS never had — a dead assignment
//! that does not exist in the JS source.
//!
//! This module proves, per bare-declared name, that EVERY read of the
//! variable is dominated by a write (a sound, conservative flow analysis
//! over the JS AST). When the proof holds the decl emits WITHOUT the
//! synthesized default (`let mut x: Option<String>;`) — the JS's first
//! write initializes it, and the warning disappears with bit-for-bit
//! behavior unchanged (the default was never observable).
//!
//! Soundness rules (anything unprovable keeps the synthesized init):
//! - scope-aware: a nested block/fn/catch/loop-head binding the same name
//!   shadows our variable — accesses inside resolve to the inner binding;
//! - branch joins: `if/else` keeps a name definitely-written only when BOTH
//!   arms write it (an arm that returns/throws never reaches the join);
//! - loops: the body may not run — body writes never survive the loop, and
//!   body reads are checked against the pre-loop state; a `while (…)` /
//!   `for (;;)` condition write DOES count (the condition always evaluates
//!   last, on the exiting pass);
//! - `switch`: arm exit states joined by intersection (fallthrough chains
//!   carry the state; `break` contributes its exit state; a missing
//!   `default` contributes the entry state);
//! - `try/catch`: the catch may fire at any throw point, so its reads see
//!   only the pre-try state; writes inside try/catch/finally are gated out
//!   ENTIRELY — the generator lowers a try into a labeled block whose
//!   `break '__try_N` exit carries the not-yet-initialized state into the
//!   joined block exit, and rustc's own definite-init check then rejects
//!   any later read (E0381) even when the catch always returns;
//! - nested fn/arrow bodies: reads of a captured variable count as reads at
//!   the containing statement (the callback may run at any time), writes
//!   never make the outer variable definitely-written (a hoisted helper
//!   even gets a severed copy — the P5a capture contract);
//! - `x++` / compound assignment read the target first.
//!
//! Alongside the written-proof the walk tracks MUT EVIDENCE — rustc only
//! needs `mut` when a write lands on an ALREADY-initialized binding (a
//! re-write on some path) or under a `&mut` hand-off. A bare decl whose
//! every path initializes exactly once needs a plain `let` (a `mut` there
//! draws `unused_mut`). Evidence: a write observed while `written` holds
//! (re-write; compound `x += ..` / `x++` — their read runs first), any write
//! inside a loop head/body (the back edge re-writes on the second pass), the
//! `for (x of ..)` per-iteration head write, and a member-call callee
//! `x.foo(..)` which may lower to a `&mut x` hand-off. Returns
//! name -> needs_mut for each proven bare declaration.
//!
//! The generated Rust preserves this control flow faithfully, so rustc's
//! own definite-initialization check agrees and no E0381 can surface (any
//! that did would fail the corpus test suite).

use oxc::ast::ast::{
    AssignmentExpression, AssignmentOperator, AssignmentTarget, AssignmentTargetMaybeDefault,
    AssignmentTargetProperty, BindingPattern, Expression, ForStatementInit, ForStatementLeft,
    FunctionBody, IdentifierReference, SimpleAssignmentTarget, Statement, UpdateExpression,
    VariableDeclaration,
};
use oxc::ast_visit::walk;
use oxc::ast_visit::Visit;
use oxc::span::Span;
use std::collections::HashMap;

/// The JS names that are bare-declared somewhere in `body` (any block scope
/// of THIS fn; nested fn/arrow bodies are separate translation units) and
/// whose every read is dominated by a write. Only these may emit without
/// the synthesized initial value.
pub(crate) fn bare_definite_inits(body: &FunctionBody<'_>) -> HashMap<String, bool> {
    let mut decls = Vec::new();
    collect_bare_decls(&body.statements, &mut decls);
    walk_decls(body, &decls, false)
}

/// N49: declarations that DO carry an initializer whose value is provably
/// dead — every read is dominated by a re-assignment, so the JS never
/// observes the initial value. Emitting `let (mut) x: T;` drops the dead
/// initializer (clippy `unused_assignments`) without changing behavior.
///
/// Same dominance walk as [`bare_definite_inits`], merely started with the
/// declaration treated as BARE (`ignore_init`): a read reachable before the
/// first write rejects the candidate, so an uninitialized read can never
/// surface (rustc's own check would fail the corpus gate).
///
/// Only SIDE-EFFECT-FREE initializers qualify — the emitter drops the whole
/// initializer expression, so `let rows = fetch()` (a call) never matches,
/// while the corpus shapes (`= null`, `= ""`, `= []`, `= {}`, `= 0`,
/// `= false`, `= undefined`) do.
pub(crate) fn dead_init_decls(body: &FunctionBody<'_>) -> HashMap<String, bool> {
    let mut decls = Vec::new();
    collect_dead_init_decls(&body.statements, &mut decls);
    walk_decls(body, &decls, true)
}

/// N48a-2: declarations carrying a DIVORCEABLE literal initializer whose
/// first real use (per `defers_to_fold`) is a foldable initialization — the
/// fold merges the declaration onto that use site (`let x = if .. else ..` /
/// moved-down `let x = expr;`), dropping the dead literal. Value = the
/// dominance-proof mut verdict (same source as `dead_init_decls`: the
/// initializer is dead on every read path, so the merged binding needs
/// exactly the mut the strip would have needed).
pub(crate) fn foldable_init_decls(body: &FunctionBody<'_>) -> HashMap<String, bool> {
    // NOT built on `dead_init_decls`: the N49 collector SKIPS foldable
    // names (`defers_to_fold` guard), so they are absent from the dead map
    // by construction. Run the same ignore_init dominance walk directly on
    // the fold candidates — the mut verdict the merged binding needs.
    let mut decls = Vec::new();
    collect_fold_init_decls(&body.statements, &mut decls);
    walk_decls(body, &decls, true)
}

fn collect_fold_init_decls_if_arm(st: &Statement<'_>, out: &mut Vec<(String, Span)>) {
    // an if arm folds the SAME top-level window of its own statement list
    if let Statement::BlockStatement(b) = st {
        collect_fold_init_decls(&b.body, out);
    }
}

fn collect_fold_init_decls<'a>(stmts: &[Statement<'a>], out: &mut Vec<(String, Span)>) {
    for (i, st) in stmts.iter().enumerate() {
        if let Statement::VariableDeclaration(d) = st {
            if d.declarations.len() == 1 {
                let decl = &d.declarations[0];
                let (BindingPattern::BindingIdentifier(id), Some(init)) = (&decl.id, &decl.init)
                else {
                    continue;
                };
                if init_is_divorceable(init) && defers_to_fold(stmts, i, id.name.as_str()) {
                    out.push((id.name.as_str().to_string(), id.span));
                    continue;
                }
            }
        }
        // nested scopes: reuse the structural walk
        match st {
            Statement::BlockStatement(b) => collect_fold_init_decls(&b.body, out),
            Statement::IfStatement(i) => {
                collect_fold_init_decls_if_arm(&i.consequent, out);
                if let Some(alt) = &i.alternate {
                    collect_fold_init_decls_if_arm(alt, out);
                }
            }
            _ => {}
        }
    }
}

fn walk_decls(
    body: &FunctionBody<'_>,
    decls: &[(String, Span)],
    ignore_init: bool,
) -> HashMap<String, bool> {
    let mut out = HashMap::new();
    for (name, span) in decls {
        let mut w = DaWalk {
            var: name.as_str(),
            decl_span: *span,
            ignore_init,
            any_mut_hint: false,
            scopes: vec![0],
            try_depth: 0,
            head_depth: 0,
            loop_stack: Vec::new(),
            active: false,
            written: false,
            mut_use: false,
            force_mut: false,
            unsound: false,
            cb_depth: 0,
            body_write_count: 0,
        };
        let mut dead = false;
        for st in &body.statements {
            // Break/Continue at fn-body level can only come from a labeled
            // block — statements after the label still execute, so keep
            // walking; only Leave (return/throw) makes the rest dead code —
            // except a function DECLARATION, which hoists (see `hoisted_fn`).
            if dead {
                w.hoisted_fn(st);
                continue;
            }
            if w.stmt(st) == Flow::Leave {
                dead = true;
            }
        }
        if w.active && !w.unsound {
            // N49 keeps `mut` for a mutable hand-off seen anywhere (a local
            // closure's store or an index write inside try) — the depth-gated
            // main evidence intentionally ignores those, but the stripped
            // declaration still needs the mutable binding.
            let m = w.mut_use || w.force_mut || (ignore_init && w.any_mut_hint);
            out.insert(name.clone(), m);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// candidate collection (bare declarators, scope-aware, nested fns excluded)
// ---------------------------------------------------------------------------

fn collect_bare_decls<'a>(stmts: &[Statement<'a>], out: &mut Vec<(String, Span)>) {
    for st in stmts {
        collect_stmt(st, out);
    }
}

fn collect_stmt<'a>(st: &Statement<'a>, out: &mut Vec<(String, Span)>) {
    match st {
        Statement::BlockStatement(b) => collect_bare_decls(&b.body, out),
        Statement::VariableDeclaration(d) => collect_decl(d, out),
        Statement::IfStatement(i) => {
            collect_stmt(&i.consequent, out);
            if let Some(alt) = &i.alternate {
                collect_stmt(alt, out);
            }
        }
        Statement::ForStatement(f) => {
            if let Some(ForStatementInit::VariableDeclaration(d)) = &f.init {
                collect_decl(d, out);
            }
            collect_stmt(&f.body, out);
        }
        // for-in/of head bindings are iterator-initialized, not bare decls
        Statement::ForInStatement(f) => collect_stmt(&f.body, out),
        Statement::ForOfStatement(f) => collect_stmt(&f.body, out),
        Statement::WhileStatement(w) => collect_stmt(&w.body, out),
        Statement::DoWhileStatement(d) => collect_stmt(&d.body, out),
        Statement::SwitchStatement(s) => {
            for case in &s.cases {
                for st in &case.consequent {
                    collect_stmt(st, out);
                }
            }
        }
        Statement::TryStatement(t) => {
            collect_bare_decls(&t.block.body, out);
            if let Some(h) = &t.handler {
                collect_bare_decls(&h.body.body, out);
            }
            if let Some(f) = &t.finalizer {
                collect_bare_decls(&f.body, out);
            }
        }
        Statement::LabeledStatement(l) => collect_stmt(&l.body, out),
        // nested fn declarations translate as separate P5a units with their
        // own bodies — their bare decls belong to their own analysis
        _ => {}
    }
}

/// `x = ..` at statement level (plain assignment to `var`).
fn stmt_assigns_var(st: &Statement<'_>, var: &str) -> bool {
    if let Statement::ExpressionStatement(es) = st {
        if let Expression::AssignmentExpression(a) = &es.expression {
            if let Some(SimpleAssignmentTarget::AssignmentTargetIdentifier(id)) =
                a.left.as_simple_assignment_target()
            {
                return id.name.as_str() == var;
            }
        }
    }
    false
}

/// Any statement in `stmts` assigns `var` at its top level.
fn any_stmt_assigns_var(stmts: &[Statement<'_>], var: &str) -> bool {
    stmts.iter().any(|s| stmt_assigns_var(s, var))
}

fn collect_decl<'a>(d: &VariableDeclaration<'a>, out: &mut Vec<(String, Span)>) {
    for decl in &d.declarations {
        if decl.init.is_none() {
            // a BARE destructuring declaration is invalid JS — a bare
            // declarator is always a plain identifier
            if let BindingPattern::BindingIdentifier(id) = &decl.id {
                out.push((id.name.as_str().to_string(), id.span));
            }
        }
    }
}

/// N49: single-identifier declarators WITH an initializer, restricted to
/// side-effect-free shapes (the emitter drops the initializer expression
/// entirely, so a call/side effecting init must never qualify).
fn collect_dead_init_decls<'a>(stmts: &[Statement<'a>], out: &mut Vec<(String, Span)>) {
    for (i, st) in stmts.iter().enumerate() {
        collect_dead_init_stmt(st, Some((stmts, i)), out);
    }
}

/// The statement ends by leaving the function (`return`/`throw`).
fn ends_with_leave(st: &Statement<'_>) -> bool {
    match st {
        Statement::ReturnStatement(_) | Statement::ThrowStatement(_) => true,
        Statement::BlockStatement(b) => b.body.last().is_some_and(ends_with_leave),
        Statement::IfStatement(i) => {
            let t = ends_with_leave(&i.consequent);
            match &i.alternate {
                Some(a) => t && ends_with_leave(a),
                None => false,
            }
        }
        _ => false,
    }
}

/// Reference scan over one statement (identifier USE only — `obj.var` and
/// template text do not count).
struct RefScan<'a> {
    var: &'a str,
    hit: bool,
}

impl<'a> oxc::ast_visit::Visit<'a> for RefScan<'a> {
    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        if it.name.as_str() == self.var {
            self.hit = true;
        }
    }
}

fn stmt_mentions_var(st: &Statement<'_>, var: &str) -> bool {
    let mut scan = RefScan { var, hit: false };
    scan.visit_statement(st);
    scan.hit
}

/// The statement's FIRST use of the variable is an initialization we could
/// fold into the declaration: a plain `x = ..` statement, or an `if/else`
/// whose arms assign at their head / leave.
pub(crate) fn first_use_is_assign(st: &Statement<'_>, var: &str) -> bool {
    match st {
        Statement::ExpressionStatement(_) => stmt_assigns_var(st, var),
        Statement::IfStatement(i) => {
            arm_ok(&i.consequent, var) && i.alternate.as_ref().is_some_and(|a| arm_ok(a, var))
        }
        Statement::BlockStatement(b) => b.body.first().is_some_and(|f| first_use_is_assign(f, var)),
        _ => false,
    }
}

/// One if arm continues an initialization chain: it assigns at its head, it
/// hands off to a nested if/else (which must also initialize), or it leaves
/// the function (never reaching the continuation uninitialized).
fn arm_ok(st: &Statement<'_>, var: &str) -> bool {
    match st {
        Statement::IfStatement(_) => first_use_is_assign(st, var),
        Statement::BlockStatement(b) => {
            b.body.first().is_some_and(|f| arm_ok(f, var)) || ends_with_leave(st)
        }
        _ => stmt_assigns_var(st, var) || ends_with_leave(st),
    }
}

/// N49 → N48a deferral: walk the remaining statements of the SAME statement
/// list until the variable's first real use; when that use is an
/// initialization clippy can fold (`needless_late_init`), leave the
/// initializer alone — stripping it would only rename the lint. The fold
/// itself (N48a-2) then OWNS the name: the declaration drops its literal
/// initializer and merges onto that first-use site.
pub(crate) fn defers_to_fold(stmts: &[Statement<'_>], idx: usize, var: &str) -> bool {
    for st in stmts.iter().skip(idx + 1) {
        if stmt_mentions_var(st, var) {
            return first_use_is_assign(st, var);
        }
    }
    false
}

fn collect_dead_init_stmt<'a>(
    st: &Statement<'a>,
    rest: Option<(&[Statement<'a>], usize)>,
    out: &mut Vec<(String, Span)>,
) {
    if let Statement::VariableDeclaration(d) = st {
        for decl in &d.declarations {
            let (BindingPattern::BindingIdentifier(id), Some(init)) = (&decl.id, &decl.init) else {
                continue;
            };
            if init_is_divorceable(init) {
                // N48a fold shape — see `defers_to_fold`
                let defer = match rest {
                    Some((list, idx)) => defers_to_fold(list, idx, id.name.as_str()),
                    None => false,
                };
                if defer {
                    continue;
                }
                out.push((id.name.as_str().to_string(), id.span));
            }
        }
    }
    // Same structure walk as `collect_stmt`, minus the decl case.
    match st {
        Statement::BlockStatement(b) => collect_dead_init_decls(&b.body, out),
        Statement::IfStatement(i) => {
            collect_dead_init_stmt(&i.consequent, None, out);
            if let Some(alt) = &i.alternate {
                collect_dead_init_stmt(alt, None, out);
            }
        }
        Statement::ForStatement(f) => {
            if let Some(ForStatementInit::VariableDeclaration(d)) = &f.init {
                for decl in &d.declarations {
                    let (BindingPattern::BindingIdentifier(id), Some(init)) =
                        (&decl.id, &decl.init)
                    else {
                        continue;
                    };
                    if init_is_divorceable(init) {
                        out.push((id.name.as_str().to_string(), id.span));
                    }
                }
            }
            collect_dead_init_stmt(&f.body, None, out);
        }
        Statement::ForInStatement(f) => collect_dead_init_stmt(&f.body, None, out),
        Statement::ForOfStatement(f) => collect_dead_init_stmt(&f.body, None, out),
        Statement::WhileStatement(w) => collect_dead_init_stmt(&w.body, None, out),
        Statement::DoWhileStatement(d) => collect_dead_init_stmt(&d.body, None, out),
        Statement::SwitchStatement(s) => {
            for case in &s.cases {
                collect_dead_init_decls(&case.consequent, out);
            }
        }
        Statement::TryStatement(t) => {
            collect_dead_init_decls(&t.block.body, out);
            if let Some(h) = &t.handler {
                collect_dead_init_decls(&h.body.body, out);
            }
            if let Some(f) = &t.finalizer {
                collect_dead_init_decls(&f.body, out);
            }
        }
        Statement::LabeledStatement(l) => collect_dead_init_stmt(&l.body, None, out),
        _ => {}
    }
}

/// Does any write of `var` inside `st` survive to the END of `st`? Only then
/// can it be re-executed by the next loop iteration (a `return`/`break`/
/// `throw` after the write retires the pass).
fn writes_reach_end(st: &Statement<'_>, var: &str) -> bool {
    match st {
        Statement::ReturnStatement(_)
        | Statement::ThrowStatement(_)
        | Statement::BreakStatement(_)
        | Statement::ContinueStatement(_) => false,
        Statement::BlockStatement(b) => {
            let mut tail_falls = true;
            for inner in b.body.iter().rev() {
                if tail_falls && writes_reach_end(inner, var) {
                    return true;
                }
                if stmt_terminates(inner) {
                    tail_falls = false;
                }
            }
            false
        }
        Statement::IfStatement(i) => {
            writes_reach_end(&i.consequent, var)
                || i.alternate
                    .as_ref()
                    .is_some_and(|a| writes_reach_end(a, var))
        }
        Statement::LabeledStatement(l) => writes_reach_end(&l.body, var),
        // a write inside a loop body survives the loop only if it survives the
        // body itself; the inner frame already judged its own back edge
        Statement::ForStatement(f) => writes_reach_end(&f.body, var),
        Statement::ForInStatement(f) => writes_reach_end(&f.body, var),
        Statement::ForOfStatement(f) => writes_reach_end(&f.body, var),
        Statement::WhileStatement(w) => writes_reach_end(&w.body, var),
        Statement::DoWhileStatement(d) => writes_reach_end(&d.body, var),
        _ => stmt_writes_var(st, var),
    }
}

/// The statement never falls through (`return`/`throw`/`break`/`continue` on
/// every path).
fn stmt_terminates(st: &Statement<'_>) -> bool {
    match st {
        Statement::ReturnStatement(_)
        | Statement::ThrowStatement(_)
        | Statement::BreakStatement(_)
        | Statement::ContinueStatement(_) => true,
        Statement::BlockStatement(b) => b.body.last().is_some_and(stmt_terminates),
        Statement::IfStatement(i) => {
            stmt_terminates(&i.consequent)
                && i.alternate.as_ref().is_some_and(|a| stmt_terminates(a))
        }
        Statement::LabeledStatement(l) => stmt_terminates(&l.body),
        _ => false,
    }
}

/// Scan for a store into `var` (nested fn bodies are separate units — the P5a
/// severed copy never touches the outer binding).
struct WriteScan<'a> {
    var: &'a str,
    hit: bool,
    fn_depth: usize,
}

impl<'a> oxc::ast_visit::Visit<'a> for WriteScan<'a> {
    fn visit_function(
        &mut self,
        it: &oxc::ast::ast::Function<'a>,
        flags: oxc::syntax::scope::ScopeFlags,
    ) {
        self.fn_depth += 1;
        walk::walk_function(self, it, flags);
        self.fn_depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, it: &oxc::ast::ast::ArrowFunctionExpression<'a>) {
        self.fn_depth += 1;
        walk::walk_arrow_function_expression(self, it);
        self.fn_depth -= 1;
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        if self.fn_depth == 0 {
            if let Some(SimpleAssignmentTarget::AssignmentTargetIdentifier(id)) =
                it.left.as_simple_assignment_target()
            {
                if id.name.as_str() == self.var {
                    self.hit = true;
                }
            }
        }
        walk::walk_assignment_expression(self, it);
    }

    fn visit_update_expression(&mut self, it: &UpdateExpression<'a>) {
        if self.fn_depth == 0 {
            if let SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = &it.argument {
                if id.name.as_str() == self.var {
                    self.hit = true;
                }
            }
        }
        walk::walk_update_expression(self, it);
    }
}

fn stmt_writes_var(st: &Statement<'_>, var: &str) -> bool {
    let mut scan = WriteScan {
        var,
        hit: false,
        fn_depth: 0,
    };
    scan.visit_statement(st);
    scan.hit
}

/// Literal-only initializers: dropping them cannot drop a side effect, and
/// their emitted Rust is a single inline token (the string surgery in
/// `decl.rs` relies on that shape).
pub(crate) fn init_is_divorceable(init: &Expression<'_>) -> bool {
    use oxc::ast::ast::{Expression as E, UnaryOperator};
    match init {
        E::NullLiteral(_)
        | E::BooleanLiteral(_)
        | E::NumericLiteral(_)
        | E::StringLiteral(_)
        | E::BigIntLiteral(_) => true,
        E::TemplateLiteral(t) => t.expressions.is_empty(),
        E::UnaryExpression(u) => {
            matches!(u.operator, UnaryOperator::UnaryNegation) && init_is_divorceable(&u.argument)
        }
        E::ArrayExpression(a) => a.elements.is_empty(),
        E::ObjectExpression(o) => o.properties.is_empty(),
        E::Identifier(id) => id.name.as_str() == "undefined",
        E::ParenthesizedExpression(p) => init_is_divorceable(&p.expression),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// the flow walk (one variable at a time)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Flow {
    /// completes normally
    Fall,
    /// exits the enclosing loop/switch
    Break,
    /// next loop iteration
    Continue,
    /// return/throw — control exits the fn
    Leave,
}

struct DaWalk<'a> {
    var: &'a str,
    /// the exact declarator site being analyzed (a name may be bare-declared
    /// in sibling scopes — each site is its own candidate)
    decl_span: Span,
    /// N49: treat an INITIALIZED declarator as bare (never mark it written at
    /// the decl) — the dead-initializer proof only accepts names whose every
    /// read is dominated by a later write.
    ignore_init: bool,
    /// N49: a mutable hand-off was seen ANYWHERE (member/index store, mutating
    /// method) — even inside a closure, where `mark_mut_use` gates the main
    /// evidence out. The stripped declaration keeps `mut` off this hint so a
    /// local closure's store cannot surface as E0596.
    any_mut_hint: bool,
    /// scope stack: 0 = does not bind the var, 1 = our decl's scope,
    /// 2 = a shadowing binding
    scopes: Vec<u8>,
    /// nesting depth of try/catch/finally regions — writes inside are
    /// gated out of the definite-written proof entirely (see `write`)
    try_depth: usize,
    /// depth inside per-iteration HEAD regions (while/for test, for update,
    /// for-in/of left) — a write there re-runs on every pass, always mut
    head_depth: usize,
    /// open loop frames — body-region writes go through the back-edge
    /// verdict on pop (see `LoopFrame`)
    loop_stack: Vec<LoopFrame>,
    active: bool,
    written: bool,
    /// rustc-grade mut evidence seen for our var (see module docs)
    mut_use: bool,
    /// N45: the try/catch double-write proof needs a mutable binding even
    /// when the span-based mut table missed the try-region writes.
    force_mut: bool,
    unsound: bool,
    cb_depth: usize,
    /// number of real (non-gated) writes seen so far — seq uses the delta
    /// across one statement to decide whether a write can reach a loop head
    body_write_count: u64,
}

/// Per-loop mut verdict state. rustc needs `mut` for a write that MAY land
/// on an already-initialized binding; a body write re-runs on the back edge
/// only when every path back to the loop head carries an initialized state
/// (body falls through written AND no `continue` was seen unwritten). A
/// `continue` that skips the write keeps the back-edge state possibly-uninit,
/// so the write stays a first-write on the next pass (rustc then reports
/// unused_mut if we forced `mut`). A decl made INSIDE the loop body is a
/// fresh binding per iteration — its writes are always first-writes, never
/// re-writes (`active_at_entry = false` skips the back-edge verdict).
struct LoopFrame {
    /// was our var already declared when the loop was entered
    active_at_entry: bool,
    /// a first-write of our var happened inside the BODY region
    body_first_write: bool,
    /// a body write can REACH the loop head again (the statement holding it
    /// falls through / continues): only then is a second-pass re-write
    /// possible and mut required. Every write followed by eturn leaves
    /// the binding a first write on the single pass that runs.
    back_edge_write: bool,
    /// any `continue` seen while the var was not yet written on that path
    continue_uninit: bool,
}

/// Member methods whose call lowers to a `&mut <receiver>` hand-off in the
/// generated Rust (array mutators + date setters). Everything else — string
/// reads, array reads, value getters — lowers to an immutable borrow and
/// does NOT count as mut evidence. A missing entry only costs a deferred
/// E0596 caught by the corpus test suite.
const MUTATING_MEMBER_METHODS: &[&str] = &[
    // Array mutators
    "push",
    "pop",
    "shift",
    "unshift",
    "splice",
    "sort",
    "reverse",
    "fill",
    "copyWithin",
    // Date setters
    "setTime",
    "setFullYear",
    "setUTCFullYear",
    "setMonth",
    "setUTCMonth",
    "setDate",
    "setUTCDate",
    "setHours",
    "setUTCHours",
    "setMinutes",
    "setUTCMinutes",
    "setSeconds",
    "setUTCSeconds",
    "setMilliseconds",
    "setUTCMilliseconds",
];

fn intersect(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x && y),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

impl<'a> DaWalk<'a> {
    /// Some(is_ours) for the innermost scope binding the var.
    fn innermost(&self) -> Option<bool> {
        self.scopes.iter().rev().find(|&&s| s != 0).map(|&s| s == 1)
    }

    fn read(&mut self, name: &str) {
        if name != self.var || self.innermost() == Some(false) {
            return;
        }
        if !self.active || !self.written {
            self.unsound = true;
        }
    }

    fn mark_mut_use(&mut self) {
        if self.innermost() != Some(true) || !self.active {
            return;
        }
        self.any_mut_hint = true;
        if self.cb_depth > 0 || self.try_depth > 0 {
            return; // severed copies / gated writes never reach our binding
        }
        self.mut_use = true;
    }

    fn write(&mut self, name: &str) {
        if name != self.var || self.innermost() == Some(false) {
            return;
        }
        if !self.active {
            self.unsound = true; // write before the decl site — hoisted-`var` pathology
            return;
        }
        // a nested fn's write reaches a severed copy (P5a) or a callback that
        // may not run — neither makes the outer binding definitely written;
        // a try/catch/finally write is gated out entirely: the generated
        // `break '__try_N` exit carries the uninit state into the joined
        // block exit and rustc's definite-init rejects the later read (E0381)
        if self.cb_depth == 0 && self.try_depth == 0 {
            // rustc only needs `mut` for a write that MAY land on an already
            // initialized binding. Three cases:
            // - the current flow state already has it written (re-write);
            // - the write sits in the per-iteration HEAD region (while/for
            //   test, for update, for-in/of left) — it re-runs every pass;
            // - the write sits in the loop BODY and the back edge is
            //   guaranteed to carry an initialized state — decided by the
            //   frame verdict on pop (a `continue` that skips the write
            //   keeps the edge possibly-uninit, so plain `let` suffices).
            if self.written || self.head_depth > 0 {
                self.mut_use = true;
            } else if let Some(f) = self.loop_stack.last_mut() {
                f.body_first_write = true;
            }
            self.written = true;
            self.body_write_count += 1;
        }
    }

    fn shadow_current(&mut self) {
        let top = self.scopes.last_mut().unwrap();
        if *top == 0 {
            *top = 2;
        }
    }

    fn bind(&mut self, name: &str, has_init: bool, span: Span) {
        if name != self.var {
            return;
        }
        if !self.active && span == self.decl_span {
            let top = self.scopes.last_mut().unwrap();
            *top = 1;
            self.active = true;
            self.written = has_init && !self.ignore_init;
            return;
        }
        let top = self.scopes.last_mut().unwrap();
        if *top == 1 {
            // same-scope redeclaration (`var x; var x = 5;`)
            if has_init && self.cb_depth == 0 && self.try_depth == 0 {
                if self.written {
                    self.mut_use = true; // re-writing an initialized binding
                }
                self.written = true;
            }
        } else {
            *top = 2; // a nested scope binds the same name — shadow
        }
    }

    fn pattern_binds(&mut self, p: &BindingPattern<'a>, has_init: bool) {
        if !pattern_binds_var(p, self.var) {
            return;
        }
        let top = self.scopes.last_mut().unwrap();
        if *top == 1 && self.active {
            // same-scope `var` pattern redeclaration targets OUR binding
            if has_init && self.cb_depth == 0 && self.try_depth == 0 {
                if self.written {
                    self.mut_use = true;
                }
                self.written = true;
            }
        } else if *top == 0 {
            *top = 2;
        }
    }

    fn var_decl(&mut self, d: &VariableDeclaration<'a>) {
        for decl in &d.declarations {
            if let Some(init) = &decl.init {
                self.expr(init);
            }
            match &decl.id {
                BindingPattern::BindingIdentifier(id) => {
                    self.bind(id.name.as_str(), decl.init.is_some(), id.span);
                }
                _ => self.pattern_binds(&decl.id, decl.init.is_some()),
            }
        }
    }

    fn seq(&mut self, stmts: &[Statement<'a>]) -> Flow {
        let mut flow = Flow::Fall;
        let mut writes_pending: Vec<usize> = Vec::new();
        for (idx, st) in stmts.iter().enumerate() {
            if flow != Flow::Fall {
                // unreachable code still HOISTS its function declarations
                self.hoisted_fn(st);
                continue;
            }
            let before = self.body_write_count;
            flow = self.stmt(st);
            // A write that flows past its own statement can be re-executed on
            // the next iteration (a `return`/`break` retires the pass).
            if self.body_write_count > before
                && matches!(flow, Flow::Fall | Flow::Continue)
                && writes_reach_end(st, self.var)
            {
                writes_pending.push(idx);
            }
        }
        if !writes_pending.is_empty() {
            // a write only reaches the loop head when every statement after it
            // in this block also falls through
            let mut tail_falls_from = stmts.len();
            for i in (0..stmts.len()).rev() {
                if stmt_terminates(&stmts[i]) {
                    break;
                }
                tail_falls_from = i;
            }
            if writes_pending.iter().any(|i| *i >= tail_falls_from) {
                if let Some(f) = self.loop_stack.last_mut() {
                    f.back_edge_write = true;
                }
            }
        }
        flow
    }

    fn stmt(&mut self, st: &Statement<'a>) -> Flow {
        match st {
            Statement::BlockStatement(b) => {
                self.scopes.push(0);
                let f = self.seq(&b.body);
                self.scopes.pop();
                f
            }
            Statement::VariableDeclaration(d) => {
                self.var_decl(d);
                Flow::Fall
            }
            Statement::ExpressionStatement(e) => {
                self.expr(&e.expression);
                Flow::Fall
            }
            Statement::IfStatement(i) => {
                self.expr(&i.test);
                let entry = self.written;
                let t_flow = self.stmt(&i.consequent);
                let t_exit = (t_flow == Flow::Fall).then_some(self.written);
                let mut e_flow = Flow::Fall;
                let e_exit = match &i.alternate {
                    Some(alt) => {
                        self.written = entry;
                        e_flow = self.stmt(alt);
                        (e_flow == Flow::Fall).then_some(self.written)
                    }
                    None => Some(entry),
                };
                self.written = match (t_exit, e_exit) {
                    (Some(a), Some(b)) => a && b,
                    (Some(a), None) => a,
                    (None, Some(b)) => b,
                    (None, None) => entry, // both branches leave — unreachable past the if
                };
                if t_flow != Flow::Fall && e_flow != Flow::Fall {
                    return t_flow;
                }
                Flow::Fall
            }
            Statement::SwitchStatement(s) => {
                self.expr(&s.discriminant);
                let entry = self.written;
                let mut cur = entry;
                let mut join: Option<bool> = None;
                let mut has_default = false;
                let n = s.cases.len();
                for (idx, case) in s.cases.iter().enumerate() {
                    if case.test.is_none() {
                        has_default = true;
                    }
                    self.written = cur;
                    if let Some(test) = &case.test {
                        self.expr(test);
                    }
                    let mut f = Flow::Fall;
                    for st in &case.consequent {
                        f = self.stmt(st);
                        if f != Flow::Fall {
                            break;
                        }
                    }
                    match f {
                        Flow::Fall => {
                            // falls through to the next arm (or out of the switch)
                            cur = self.written;
                            if idx + 1 == n {
                                join = intersect(join, Some(self.written));
                            }
                        }
                        Flow::Break => {
                            join = intersect(join, Some(self.written));
                            cur = entry;
                        }
                        _ => {
                            // return/throw/continue — no contribution to the join
                            cur = entry;
                        }
                    }
                }
                if !has_default {
                    // the discriminant may match no arm — exits with the entry state
                    join = intersect(join, Some(entry));
                }
                self.written = join.unwrap_or(entry);
                Flow::Fall
            }
            Statement::WhileStatement(w) => {
                // the test re-evaluates every iteration — a condition write
                // re-writes on the second pass, so head-region writes are
                // always mut evidence
                self.head_depth += 1;
                self.expr(&w.test); // condition writes count (the exiting pass ran it)
                self.head_depth -= 1;
                let cond_state = self.written;
                self.loop_stack.push(LoopFrame {
                    active_at_entry: self.active,
                    body_first_write: false,
                    back_edge_write: false,
                    continue_uninit: false,
                });
                let bf = self.stmt(&w.body);
                let frame = self.loop_stack.pop().expect("loop frame");
                self.loop_back_edge_mut(&frame, bf);
                self.written = cond_state; // the loop may exit via the failed test
                                           // body statements may never run (the test can fail first), so
                                           // a `return` inside the body does NOT make the rest of the
                                           // function dead — always complete normally
                Flow::Fall
            }
            Statement::DoWhileStatement(d) => {
                // the FIRST iteration is guaranteed, so a body `return` does
                // make the rest of the function dead; the body + test re-run
                // on every pass — test writes are head-region evidence, body
                // writes go through the back-edge verdict
                self.loop_stack.push(LoopFrame {
                    active_at_entry: self.active,
                    body_first_write: false,
                    back_edge_write: false,
                    continue_uninit: false,
                });
                let bf = self.stmt(&d.body);
                self.head_depth += 1;
                self.expr(&d.test);
                self.head_depth -= 1;
                let frame = self.loop_stack.pop().expect("loop frame");
                self.loop_back_edge_mut(&frame, bf);
                match bf {
                    Flow::Leave => bf,
                    _ => Flow::Fall,
                }
            }
            Statement::ForStatement(f) => {
                self.scopes.push(0);
                if let Some(init) = &f.init {
                    match init {
                        ForStatementInit::VariableDeclaration(d) => self.var_decl(d),
                        _ => walk::walk_for_statement_init(self, init),
                    }
                }
                // init runs once (a write there is a first write), but the
                // test and update re-run every pass — head region
                self.head_depth += 1;
                if let Some(test) = &f.test {
                    self.expr(test);
                }
                self.head_depth -= 1;
                let cond_state = self.written;
                self.loop_stack.push(LoopFrame {
                    active_at_entry: self.active,
                    body_first_write: false,
                    back_edge_write: false,
                    continue_uninit: false,
                });
                let bf = self.stmt(&f.body);
                self.head_depth += 1;
                if let Some(update) = &f.update {
                    self.expr(update);
                }
                self.head_depth -= 1;
                let frame = self.loop_stack.pop().expect("loop frame");
                self.loop_back_edge_mut(&frame, bf);
                self.written = cond_state;
                self.scopes.pop();
                // the body may be skipped entirely whenever the test is
                // present, so its `return` only kills the rest of the fn for
                // the guaranteed-first-iteration `for (;;)` form
                match (f.test.is_none(), bf) {
                    (true, Flow::Leave) => Flow::Leave,
                    _ => Flow::Fall,
                }
            }
            Statement::ForInStatement(f) => self.for_of_in(&f.right, &f.left, &f.body),
            Statement::ForOfStatement(f) => self.for_of_in(&f.right, &f.left, &f.body),
            Statement::TryStatement(t) => self.try_stmt(t),
            Statement::ReturnStatement(r) => {
                if let Some(arg) = &r.argument {
                    self.expr(arg);
                }
                Flow::Leave
            }
            Statement::ThrowStatement(t) => {
                self.expr(&t.argument);
                Flow::Leave
            }
            Statement::BreakStatement(_) => Flow::Break,
            Statement::ContinueStatement(_) => {
                // the edge this `continue` opens carries the state at the
                // continue point — record whether our var was written there
                if let Some(f) = self.loop_stack.last_mut() {
                    if !self.written {
                        f.continue_uninit = true;
                    }
                }
                Flow::Continue
            }
            Statement::LabeledStatement(l) => self.stmt(&l.body),
            Statement::FunctionDeclaration(f) => {
                self.hoisted_fn_body(f);
                Flow::Fall
            }
            _ => Flow::Fall, // Empty/Debugger/With/module-only statements
        }
    }

    fn try_stmt(&mut self, t: &oxc::ast::ast::TryStatement<'a>) -> Flow {
        // the whole try/catch/finally region is wrapped so that every write
        // inside is gated out of the proof (see `write`) — including the
        // early-return path out of the finalizer
        self.try_depth += 1;
        let r = self.try_stmt_inner(t);
        self.try_depth -= 1;
        r
    }

    fn try_stmt_inner(&mut self, t: &oxc::ast::ast::TryStatement<'a>) -> Flow {
        let entry = self.written;
        self.scopes.push(0);
        let t_flow = self.seq(&t.block.body);
        let t_exit = (t_flow == Flow::Fall).then_some(self.written);
        self.scopes.pop();
        let mut c_exit: Option<bool> = None;
        let has_catch = t.handler.is_some();
        if let Some(h) = &t.handler {
            self.scopes.push(0);
            if let Some(p) = &h.param {
                if p.pattern.get_identifier_name().map(|n| n.as_str()) == Some(self.var) {
                    self.shadow_current();
                }
            }
            // the catch may fire at any throw point — only pre-try writes hold
            self.written = entry;
            let c_flow = self.seq(&h.body.body);
            if c_flow == Flow::Fall {
                c_exit = Some(self.written);
            }
            self.scopes.pop();
        }
        // N45 (create_order `rdsCount`): the try gate rejects writes as
        // proof because a throw may skip them. When BOTH the try's FIRST
        // statement and the catch body assign the variable, every exit path
        // has it initialized — the try cannot throw before its first
        // statement, so the normal path wrote it, and the catch path writes
        // it too. Prove it here instead of synthesizing `= None`.
        let first_writes = t
            .block
            .body
            .first()
            .is_some_and(|st| stmt_assigns_var(st, self.var));
        let catch_writes = t
            .handler
            .as_ref()
            .is_some_and(|h| any_stmt_assigns_var(&h.body.body, self.var));
        if first_writes && catch_writes {
            // N45 double-write proof: the generated catch-if only runs on the
            // Err path, and rustc joins the `break '__try` exit (uninit) with
            // the catch assignment — the join reads as possibly-uninit, so a
            // dropped initializer would be E0381. The bare path still needs
            // `written` for the mut verdict; the N49 dead-initializer path
            // must reject outright.
            if self.ignore_init {
                self.unsound = true;
            }
            self.written = true;
            self.force_mut = true;
        } else {
            self.written = match (t_exit, c_exit, has_catch) {
                (Some(a), Some(b), _) => a && b,
                (Some(a), None, true) => a, // the catch never completes normally
                (None, Some(b), _) => b,    // the try never completes normally
                _ => entry,                 // unreachable past the whole try
            };
        }
        if let Some(fin) = &t.finalizer {
            self.scopes.push(0);
            let ff = self.seq(&fin.body); // the finalizer always runs
            self.scopes.pop();
            if ff != Flow::Fall {
                return ff;
            }
        }
        Flow::Fall
    }

    fn for_of_in(
        &mut self,
        right: &Expression<'a>,
        left: &ForStatementLeft<'a>,
        body: &Statement<'a>,
    ) -> Flow {
        self.expr(right); // iterable, at the current state
        let entry = self.written;
        let mut body_scope = 0u8;
        // the left head re-assigns every iteration — head region
        self.head_depth += 1;
        match left {
            ForStatementLeft::VariableDeclaration(d) => {
                // per-iteration bindings — a same-name binding shadows ours
                for decl in &d.declarations {
                    if decl.id.get_identifier_name().map(|n| n.as_str()) == Some(self.var) {
                        body_scope = 2;
                    }
                }
            }
            ForStatementLeft::AssignmentTargetIdentifier(id)
                if id.name.as_str() == self.var && self.cb_depth == 0 && self.try_depth == 0 =>
            {
                // `for (x of ...)` assigns ours every iteration — the second
                // pass re-writes an initialized binding, so `mut` is needed
                self.mut_use = true;
                self.written = true;
            }
            _ => {}
        }
        self.head_depth -= 1;
        self.scopes.push(body_scope);
        self.loop_stack.push(LoopFrame {
            active_at_entry: self.active,
            body_first_write: false,
            back_edge_write: false,
            continue_uninit: false,
        });
        let bf = self.stmt(body);
        self.scopes.pop();
        let frame = self.loop_stack.pop().expect("loop frame");
        self.loop_back_edge_mut(&frame, bf);
        self.written = entry; // the iterable may be empty — body may not run
        Flow::Fall
    }

    /// A function DECLARATION hoists to the top of its enclosing body: even
    /// after an unconditional `return`/`throw` its body is reachable through
    /// a call made earlier, so its reads still count (as reads of a captured
    /// variable at the containing site — see `nested`).
    ///
    /// N49 (`logistics_reserve`): `const LOCK_KEY = ..` is read only inside
    /// `subMain`, which is declared AFTER `return await subMain()`. Stopping
    /// the walk at the `return` hid that read and the dead-init proof then
    /// dropped the initializer of a live binding → E0381.
    /// Mut verdict of a loop's back edge. A body that always leaves the
    /// function (`return`/`throw` on every path) or always breaks can never
    /// re-enter the head, so its body writes are all FIRST writes — no `mut`.
    /// (N49: routes/12d9f `tempDelay` — `let mut tempdelay: i64;` inside a
    /// `for` whose every write is followed by `return` → `unused_mut`.)
    fn loop_back_edge_mut(&mut self, frame: &LoopFrame, body_flow: Flow) {
        if frame.active_at_entry && frame.back_edge_write && !frame.continue_uninit {
            self.mut_use = true; // a written state can reach the next iteration
        }
        let _ = body_flow;
    }

    fn hoisted_fn(&mut self, st: &Statement<'a>) {
        if let Statement::FunctionDeclaration(f) = st {
            self.hoisted_fn_body(f);
        }
    }

    fn hoisted_fn_body(&mut self, f: &oxc::ast::ast::Function<'a>) {
        if let Some(body) = f.body.as_deref() {
            let params: Vec<String> = f
                .params
                .items
                .iter()
                .filter_map(|p| p.pattern.get_identifier_name())
                .map(|n| n.to_string())
                .collect();
            self.nested(params.into_iter(), &body.statements);
        }
    }

    fn nested<I: Iterator<Item = String>>(&mut self, mut params: I, stmts: &[Statement<'a>]) {
        let shadows = params.any(|p| p == self.var);
        self.scopes.push(if shadows { 2 } else { 0 });
        self.cb_depth += 1;
        let mut dead = false;
        for st in stmts {
            if dead {
                // a nested body's own function declarations hoist too
                self.hoisted_fn(st);
                continue;
            }
            if self.stmt(st) != Flow::Fall {
                dead = true;
            }
        }
        self.cb_depth -= 1;
        self.scopes.pop();
    }

    fn assign_expr(&mut self, a: &AssignmentExpression<'a>) {
        if a.operator == AssignmentOperator::Assign {
            self.expr(&a.right);
            self.target_write(&a.left);
        } else {
            // compound (`x += 1`, `x &&= y`) reads the target first
            self.target_read(&a.left);
            self.expr(&a.right);
            self.target_write(&a.left);
        }
    }

    fn update_expr(&mut self, u: &UpdateExpression<'a>) {
        match &u.argument {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => {
                self.read(id.name.as_str());
                self.write(id.name.as_str());
            }
            // `obj.x++` needs `mut obj` and only lands on an initialized obj
            SimpleAssignmentTarget::StaticMemberExpression(m) => {
                if let Expression::Identifier(id) = &m.object {
                    if id.name.as_str() == self.var {
                        self.mark_mut_use();
                    }
                }
                self.expr(&m.object);
            }
            SimpleAssignmentTarget::ComputedMemberExpression(c) => {
                if let Expression::Identifier(id) = &c.object {
                    if id.name.as_str() == self.var {
                        self.mark_mut_use();
                    }
                }
                self.expr(&c.object);
                self.expr(&c.expression);
            }
            SimpleAssignmentTarget::PrivateFieldExpression(p) => {
                if let Expression::Identifier(id) = &p.object {
                    if id.name.as_str() == self.var {
                        self.mark_mut_use();
                    }
                }
                self.expr(&p.object);
            }
            _ => walk::walk_simple_assignment_target(self, &u.argument),
        }
    }

    fn target_read(&mut self, t: &AssignmentTarget<'a>) {
        match t {
            AssignmentTarget::AssignmentTargetIdentifier(id) => self.read(id.name.as_str()),
            // member targets read their base (ToReference) but writing the
            // property does not make the binding itself definitely-written;
            // the generated index/field store DOES need `mut` on the base —
            // and the base must already be initialized here (an uninit store
            // would keep the var off the bare-decl path via the read proof)
            AssignmentTarget::StaticMemberExpression(m) => {
                if let Expression::Identifier(id) = &m.object {
                    if id.name.as_str() == self.var {
                        self.mark_mut_use();
                    }
                }
                self.expr(&m.object);
            }
            AssignmentTarget::ComputedMemberExpression(c) => {
                if let Expression::Identifier(id) = &c.object {
                    if id.name.as_str() == self.var {
                        self.mark_mut_use();
                    }
                }
                self.expr(&c.object);
                self.expr(&c.expression);
            }
            AssignmentTarget::PrivateFieldExpression(p) => {
                if let Expression::Identifier(id) = &p.object {
                    if id.name.as_str() == self.var {
                        self.mark_mut_use();
                    }
                }
                self.expr(&p.object);
            }
            _ => walk::walk_assignment_target(self, t),
        }
    }

    fn target_write(&mut self, t: &AssignmentTarget<'a>) {
        match t {
            AssignmentTarget::AssignmentTargetIdentifier(id) => self.write(id.name.as_str()),
            // member targets read their base (ToReference) but writing the
            // property does not make the binding itself definitely-written;
            // the generated index/field store DOES need `mut` on the base,
            // and only lands on an initialized binding (otherwise the read
            // proof keeps the var off the bare-decl path)
            AssignmentTarget::StaticMemberExpression(m) => {
                if let Expression::Identifier(id) = &m.object {
                    if id.name.as_str() == self.var {
                        self.mark_mut_use();
                    }
                }
                self.expr(&m.object);
            }
            AssignmentTarget::ComputedMemberExpression(c) => {
                if let Expression::Identifier(id) = &c.object {
                    if id.name.as_str() == self.var {
                        self.mark_mut_use();
                    }
                }
                self.expr(&c.object);
                self.expr(&c.expression);
            }
            AssignmentTarget::PrivateFieldExpression(p) => {
                if let Expression::Identifier(id) = &p.object {
                    if id.name.as_str() == self.var {
                        self.mark_mut_use();
                    }
                }
                self.expr(&p.object);
            }
            AssignmentTarget::ArrayAssignmentTarget(a) => {
                for el in a.elements.iter().flatten() {
                    self.maybe_default_write(el);
                }
                if let Some(rest) = &a.rest {
                    self.target_write(&rest.target);
                }
            }
            AssignmentTarget::ObjectAssignmentTarget(o) => {
                for prop in &o.properties {
                    match prop {
                        AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p) => {
                            self.write(p.binding.name.as_str());
                            if let Some(init) = &p.init {
                                self.expr(init); // the default reads
                            }
                        }
                        AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => {
                            self.maybe_default_write(&p.binding);
                        }
                    }
                }
                if let Some(rest) = &o.rest {
                    self.target_write(&rest.target);
                }
            }
            // TS-only wrappers: walked generically so inner reads stay
            // accounted — never produced for a JS corpus
            _ => walk::walk_assignment_target(self, t),
        }
    }

    fn maybe_default_write(&mut self, el: &AssignmentTargetMaybeDefault<'a>) {
        match el {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => {
                self.expr(&d.init); // the default reads
                self.target_write(&d.binding);
            }
            AssignmentTargetMaybeDefault::AssignmentTargetIdentifier(id) => {
                self.write(id.name.as_str());
            }
            AssignmentTargetMaybeDefault::StaticMemberExpression(m) => self.expr(&m.object),
            AssignmentTargetMaybeDefault::ComputedMemberExpression(c) => {
                self.expr(&c.object);
                self.expr(&c.expression);
            }
            AssignmentTargetMaybeDefault::PrivateFieldExpression(p) => self.expr(&p.object),
            _ => walk::walk_assignment_target_maybe_default(self, el),
        }
    }

    fn expr(&mut self, e: &Expression<'a>) {
        match e {
            Expression::AssignmentExpression(a) => self.assign_expr(a),
            Expression::UpdateExpression(u) => self.update_expr(u),
            Expression::CallExpression(call) => {
                // mutating member calls (`x.push(..)`) lower to a `&mut x`
                // hand-off — mut evidence; plain member reads
                // (`x.substring(..)`) lower to an immutable `g(&(x), ..)`
                // borrow, so only the mutating list counts. A method outside
                // the list lowers as a read and would only cost a deferred
                // E0596, caught by the corpus test suite.
                if let Expression::StaticMemberExpression(m) = &call.callee {
                    if MUTATING_MEMBER_METHODS.contains(&m.property.name.as_str()) {
                        if let Expression::Identifier(id) = &m.object {
                            if id.name.as_str() == self.var {
                                self.mark_mut_use();
                            }
                        }
                    }
                    // `Object.assign(a, ..)` mutates its FIRST argument; the
                    // lowering emits `a[k] = v` stores inside a loop, i.e. a
                    // `&mut a` hand-off — even though `a` reaches the AST only
                    // as a plain argument (routes/116 `params`).
                    if m.property.name.as_str() == "assign"
                        && matches!(&m.object, Expression::Identifier(o) if o.name.as_str() == "Object")
                    {
                        let first = call.arguments.first().and_then(|arg| arg.as_expression());
                        if matches!(first, Some(Expression::Identifier(a)) if a.name.as_str() == self.var)
                        {
                            self.mark_mut_use();
                        }
                    }
                }
                walk::walk_expression(self, e);
            }
            Expression::ArrowFunctionExpression(a) => {
                let params: Vec<String> = a
                    .params
                    .items
                    .iter()
                    .filter_map(|p| p.pattern.get_identifier_name())
                    .map(|n| n.to_string())
                    .collect();
                if let Some(body) = a.get_function_body() {
                    self.nested(params.into_iter(), &body.statements);
                }
                if let Some(e2) = a.get_expression() {
                    self.expr(e2);
                }
            }
            Expression::FunctionExpression(f) => {
                if let Some(body) = f.body.as_deref() {
                    let params: Vec<String> = f
                        .params
                        .items
                        .iter()
                        .filter_map(|p| p.pattern.get_identifier_name())
                        .map(|n| n.to_string())
                        .collect();
                    self.nested(params.into_iter(), &body.statements);
                }
            }
            _ => walk::walk_expression(self, e),
        }
    }
}

fn pattern_binds_var(p: &BindingPattern<'_>, var: &str) -> bool {
    match p {
        BindingPattern::BindingIdentifier(id) => id.name.as_str() == var,
        BindingPattern::AssignmentPattern(a) => pattern_binds_var(&a.left, var),
        BindingPattern::ObjectPattern(o) => {
            o.properties
                .iter()
                .any(|prop| pattern_binds_var(&prop.value, var))
                || o.rest
                    .as_ref()
                    .is_some_and(|r| pattern_binds_var(&r.argument, var))
        }
        BindingPattern::ArrayPattern(a) => {
            a.elements
                .iter()
                .any(|el| el.as_ref().is_some_and(|el| pattern_binds_var(el, var)))
                || a.rest
                    .as_ref()
                    .is_some_and(|r| pattern_binds_var(&r.argument, var))
        }
    }
}

// ---------------------------------------------------------------------------
// Visit impl — the walk::walk_* generic children dispatch back into the
// same read/write accounting (callback bodies included)
// ---------------------------------------------------------------------------

impl<'a> oxc::ast_visit::Visit<'a> for DaWalk<'a> {
    fn visit_expression(&mut self, it: &Expression<'a>) {
        self.expr(it);
    }
    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        self.read(it.name.as_str());
    }
    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        self.assign_expr(it);
    }
    fn visit_update_expression(&mut self, it: &UpdateExpression<'a>) {
        self.update_expr(it);
    }
    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        // reached only through default-walked callback bodies: a binding of
        // our var there shadows it; its initializer still reads
        for d in &it.declarations {
            if let Some(init) = &d.init {
                self.expr(init);
            }
            if d.id.get_identifier_name().map(|n| n.as_str()) == Some(self.var) {
                self.shadow_current();
            }
        }
    }
}
