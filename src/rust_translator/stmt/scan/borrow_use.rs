// Borrow/use analysis (B5d pass 8): the shared pre-scan that answers
// "may this local be MOVED at this point instead of borrowed/clone
// iterated?" for the emission sites. Two consumers:
//   1. for-of over a bare `Vec<Value>` local — when the loop is the
//      variable's LAST use, `.into_iter()` (a move) replaces the
//      `.iter().cloned()` shape and drops clippy useless_cloned.
//   2. `serde_json::to_value(<sink>)` — when an owned local is dead
//      after the enclosing call, the value can pass by move (the
//      needless_borrow suggestion) instead of `&local`.
//
// Soundness model (flat, name-based — deliberately over-conservative):
//   - All IdentifierReference occurrences of the name are considered
//     uses, regardless of scope shadowing. A shadowed later binding
//     therefore suppresses the optimization (we keep the clone/borrow),
//     never the other way round.
//   - A move inside the statement is only allowed when NO occurrence of
//     the name exists at or after the loop body start (inside the body
//     or after the loop).
//   - Loop nesting: when the for-of sits inside an outer loop, the
//     declaration must sit INSIDE that outer loop too (each pass
//     re-executes the `let`), otherwise the second pass would move an
//     already-moved value (E0382).
//   - Closure nesting: when the for-of sits inside a nested function,
//     the declaration must sit inside that closure too (capture
//     semantics depend on the hoisted-fn marshallers; the owner-ship
//     of the outer binding is not ours to take).
use super::super::*;
use oxc::ast::ast::{Expression, ForOfStatement, Statement};
use oxc::ast_visit::{Visit, walk};
use std::collections::{HashMap, HashSet};

/// Span key for a for-of loop in `for_of_consume`.
pub(crate) type SpanKey = (u32, u32);

/// One recorded identifier reference: its start offset and the nesting
/// depth of the enclosing function (0 = these statements' own body).
/// A reference at a DIFFERENT depth than the binding crosses a closure
/// boundary — JS executes the closure body after its lexical position,
/// so it keeps the binding alive regardless of span order (the
/// `isSaved`-before-`copyOrderEvents` capture in routes/b0695 整单作废).
/// Same-depth references (binding and read inside the SAME closure) are
/// plain local reads and follow normal span order.
pub(crate) type RefSite = (u32, usize);

/// One `for (const x of v)` loop whose source is a bare identifier.
struct ForOfSite {
    span: SpanKey,
    ident: String,
    /// Start offset of the loop BODY (everything from here on is
    /// "inside or after" — the source read sits before it).
    body_start: u32,
    /// Spans of every enclosing loop (outermost first).
    loop_ancestors: Vec<SpanKey>,
    /// Spans of every enclosing nested function (outermost first).
    fn_ancestors: Vec<SpanKey>,
}

struct Scan {
    refs: HashMap<String, Vec<RefSite>>,
    binds: Vec<(String, SpanKey, usize)>,
    for_ofs: Vec<ForOfSite>,
    loop_stack: Vec<SpanKey>,
    fn_stack: Vec<SpanKey>,
}

impl<'a> Visit<'a> for Scan {
    fn visit_identifier_reference(&mut self, it: &oxc::ast::ast::IdentifierReference<'a>) {
        self.refs
            .entry(it.name.as_str().to_string())
            .or_default()
            .push((it.span.start, self.fn_stack.len()));
    }

    fn visit_variable_declarator(&mut self, it: &oxc::ast::ast::VariableDeclarator<'a>) {
        if let Some(name) = it.id.get_identifier_name() {
            self.binds.push((
                name.to_string(),
                (it.span.start, it.span.end),
                self.fn_stack.len(),
            ));
        }
        walk::walk_variable_declarator(self, it);
    }

    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
        // Record the site BEFORE pushing self onto the loop stack: the
        // ancestors snapshot must not contain the loop itself.
        if let Expression::Identifier(id) = &it.right {
            self.for_ofs.push(ForOfSite {
                span: (it.span.start, it.span.end),
                ident: id.name.as_str().to_string(),
                body_start: it.body.span().start,
                loop_ancestors: self.loop_stack.clone(),
                fn_ancestors: self.fn_stack.clone(),
            });
        }
        self.loop_stack.push((it.span.start, it.span.end));
        walk::walk_for_of_statement(self, it);
        self.loop_stack.pop();
    }

    fn visit_for_statement(&mut self, it: &oxc::ast::ast::ForStatement<'a>) {
        self.loop_stack.push((it.span.start, it.span.end));
        walk::walk_for_statement(self, it);
        self.loop_stack.pop();
    }

    fn visit_for_in_statement(&mut self, it: &oxc::ast::ast::ForInStatement<'a>) {
        self.loop_stack.push((it.span.start, it.span.end));
        walk::walk_for_in_statement(self, it);
        self.loop_stack.pop();
    }

    fn visit_while_statement(&mut self, it: &oxc::ast::ast::WhileStatement<'a>) {
        self.loop_stack.push((it.span.start, it.span.end));
        walk::walk_while_statement(self, it);
        self.loop_stack.pop();
    }

    fn visit_do_while_statement(&mut self, it: &oxc::ast::ast::DoWhileStatement<'a>) {
        self.loop_stack.push((it.span.start, it.span.end));
        walk::walk_do_while_statement(self, it);
        self.loop_stack.pop();
    }

    fn visit_function(
        &mut self,
        it: &oxc::ast::ast::Function<'a>,
        _flags: oxc::semantic::ScopeFlags,
    ) {
        self.fn_stack.push((it.span.start, it.span.end));
        walk::walk_function(self, it, _flags);
        self.fn_stack.pop();
    }

    fn visit_arrow_function_expression(&mut self, it: &oxc::ast::ast::ArrowFunctionExpression<'a>) {
        self.fn_stack.push((it.span.start, it.span.end));
        walk::walk_arrow_function_expression(self, it);
        self.fn_stack.pop();
    }
}

fn scan(stmts: &[Statement<'_>]) -> Scan {
    use oxc::ast_visit::Visit;
    let mut s = Scan {
        refs: HashMap::new(),
        binds: Vec::new(),
        for_ofs: Vec::new(),
        loop_stack: Vec::new(),
        fn_stack: Vec::new(),
    };
    for st in stmts {
        s.visit_statement(st);
    }
    s
}

/// Spans of for-of loops whose bare-identifier source is provably
/// dead after the loop (see the module docs for the soundness rules).
pub(crate) fn scan_for_of_consume(stmts: &[Statement<'_>]) -> HashSet<SpanKey> {
    let s = scan(stmts);
    let mut ok: HashSet<SpanKey> = HashSet::new();
    for fo in &s.for_ofs {
        // (2) The for-of MUST sit inside a real JS loop: the translator
        // wraps EVERY for-of body in a labeled `'__loop_N: loop { .. break }`
        // shell (N24, for_of_in emit_for_of_body) — rustc therefore sees
        // any move as re-executed. Without an enclosing JS loop that
        // re-declares the source per pass, the move is a second-pass
        // use-of-moved (E0382, routes/71).
        let Some(innermost_loop) = fo.loop_ancestors.last() else {
            continue;
        };
        // (3) The variable must be declared in these statements (a
        // param / outer binding is not ours to move) — take the LAST
        // declaration that starts before the loop.
        let Some(decl) = s
            .binds
            .iter()
            .filter(|(n, (bs, _), _)| n == &fo.ident && *bs < fo.span.0)
            .map(|(_, span, depth)| (*span, *depth))
            .max_by_key(|((_, be), _)| *be)
        else {
            continue;
        };
        // (1) Live references: any same-depth reference at/after the loop
        // body start (inside the body or later), and ANY reference at a
        // different closure depth — a closure free-variable read runs
        // after its lexical position (capture semantics).
        let later = s.refs.get(&fo.ident).is_some_and(|rs| {
            rs.iter()
                .any(|&(start, depth)| depth != decl.1 || start >= fo.body_start)
        });
        if later {
            continue;
        }
        // (4) The declaration must sit INSIDE every enclosing loop — the
        // binding witness. A declaration before an enclosing loop would
        // be moved on the first pass and used-moved on the second.
        let decl_span = decl.0;
        if fo.loop_ancestors.iter().any(|(ls, _)| decl_span.0 < *ls) {
            continue;
        }
        let _ = innermost_loop;
        // (5) Closure nesting: a declaration at a shallower closure depth
        // than the loop crosses the capture boundary — keep the borrow
        // shape.
        if fo.fn_ancestors.iter().any(|(fs, _)| decl_span.0 < *fs) {
            continue;
        }
        ok.insert(fo.span);
    }
    ok
}

/// Flat per-name references (start offset, in-closure flag), for
/// `ident_dead_after`.
pub(crate) fn scan_ident_ref_spans(stmts: &[Statement<'_>]) -> HashMap<String, Vec<RefSite>> {
    scan(stmts).refs
}

/// True when `name` is provably dead past `after_end` — no reference
/// starts after it AND no reference lives inside a nested function (a
/// closure free-variable read captures the binding regardless of
/// lexical order). Flat and name-based: a shadowed different binding
/// of the same name in a later function yields `false` (conservative).
pub(crate) fn ident_dead_after(
    refs: &HashMap<String, Vec<RefSite>>,
    name: &str,
    after_end: u32,
) -> bool {
    // Live when: any reference starts after `after_end`, or any
    // reference sits at a deeper closure depth (a capture read — it
    // runs after its lexical position regardless of span order).
    refs.get(name)
        .map(|rs| {
            rs.iter()
                .all(|&(start, depth)| depth == 0 && start <= after_end)
        })
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc::allocator::Allocator;
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    fn parse_consume(src: &str) -> HashSet<SpanKey> {
        let allocator = Allocator::default();
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let ret = Parser::new(&allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "parse: {:?}", ret.diagnostics);
        scan_for_of_consume(&ret.program.body)
    }

    fn consume_count(src: &str) -> usize {
        parse_consume(src).len()
    }

    #[test]
    fn sequential_no_loop_keeps_clone() {
        // No enclosing JS loop: every for-of is wrapped in a labeled
        // `'__loop_N: loop { .. break }` shell on the Rust side (N24),
        // so a move is a second-pass use-of-moved (routes/71).
        assert_eq!(consume_count("let v = f(); for (const x of v) {}"), 0);
    }

    #[test]
    fn used_after_loop_keeps_clone() {
        assert_eq!(
            consume_count("while (c) { let v = f(); for (const x of v) {} g(v); }"),
            0
        );
    }

    #[test]
    fn used_inside_body_keeps_clone() {
        assert_eq!(
            consume_count("while (c) { let v = f(); for (const x of v) { g(v); } }"),
            0
        );
    }

    #[test]
    fn outer_loop_decl_outside_keeps_clone() {
        // v is declared BEFORE the while: the second pass would move a
        // value already moved on the first pass (E0382).
        assert_eq!(
            consume_count("let v = f(); while (c) { for (const x of v) {} }"),
            0
        );
    }

    #[test]
    fn outer_loop_decl_inside_consumes() {
        // The let re-executes per pass, so each pass owns a fresh v.
        assert_eq!(
            consume_count("while (c) { let v = f(); for (const x of v) {} }"),
            1
        );
    }

    #[test]
    fn undeclared_source_keeps_clone() {
        // v is a param / outer binding — not ours to move.
        assert_eq!(consume_count("while (c) { for (const x of v) {} }"), 0);
    }

    #[test]
    fn closure_captures_outer_decl_keeps_clone() {
        // The closure reads `w` (captured from the loop's binding) —
        // the loop may not move it.
        assert_eq!(
            consume_count(
                "let cb = () => { g(w); }; while (c) { let w = f(); for (const x of w) {} }"
            ),
            0
        );
    }

    #[test]
    fn closure_ref_inside_body_keeps_clone() {
        // g(v) inside the body (a closure or an ordinary read — either
        // way a live reference at/after the body start).
        assert_eq!(
            consume_count("while (c) { let v = f(); for (const x of v) { g(v); } }"),
            0
        );
    }

    #[test]
    fn closure_local_decl_consumes() {
        assert_eq!(
            consume_count("let seq = () => { while (c) { let v = f(); for (const x of v) {} } };"),
            1
        );
    }

    #[test]
    fn closure_earlier_lexical_read_keeps_clone() {
        // The closure body reads v BEFORE the loop's lexical position
        // but AFTER in execution order (capture) — the source may not
        // move (routes/b0695 isSaved/copyOrderEvents).
        assert_eq!(
            consume_count(
                "let cb = () => { let r = f(); g(v); }; while (c) { let v = f(); for (const x of v) {} }"
            ),
            0
        );
    }

    #[test]
    fn reads_before_loop_do_not_block() {
        // Pre-loop reads (the pushes) happen before the move point.
        assert_eq!(
            consume_count("while (c) { let v = []; v.push(1); for (const x of v) {} }"),
            1
        );
    }

    #[test]
    fn dead_after_by_ref_spans() {
        let mut refs: HashMap<String, Vec<RefSite>> = HashMap::new();
        refs.insert("v".to_string(), vec![(10, 0), (30, 0)]);
        assert!(ident_dead_after(&refs, "v", 30));
        assert!(!ident_dead_after(&refs, "v", 20));
        // A closure reference anywhere keeps the binding alive —
        // even when its span is before the sink (capture semantics).
        let mut cap = HashMap::new();
        cap.insert("v".to_string(), vec![(5, 1), (30, 0)]);
        assert!(!ident_dead_after(&cap, "v", 100));
        // No refs recorded: never referenced after (or at all).
        assert!(ident_dead_after(&refs, "w", 5));
    }
}
