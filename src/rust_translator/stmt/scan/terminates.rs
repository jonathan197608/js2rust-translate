// B5 pass 2: control-flow termination analysis ("this statement NEVER
// falls through to the next one"). Powers two emission decisions:
//   1. The entry/func implicit fallback tail (`return Err("route fell
//      through...")` / `return Ok(Value::Null)`): skipped when the
//      body's last meaningful statement never falls through (clippy
//      unreachable expression / statement)); otherwise emitted as a
//      TAIL EXPRESSION (clippy needless_return).
//   2. The try / try-finally / catch block value tails (`Ok(())`):
//      omitted when the block's JS statements cannot complete normally
//      (a trailing `return`, a `throw` — lowered to `break '__try Err`
//      — or an if/else whose every arm is terminal).
//
// The analysis runs on the JS AST — it must answer for the JS control
// flow, not the emitted Rust (the Rust try shell re-enters via labeled
// loops, which is invisible here).
//!
//! Rules (deliberately conservative — every unknown shape falls
//! through). "Terminal" answers the FN-TAIL question only (whether the
//! entry fallback tail may be dropped); the block-level emitters ask
//! the body predicates directly, not this statement predicate:
//!   - return / throw / break / continue        -> terminal
//!   - BlockStatement                           -> its body never falls through
//!   - LabeledStatement                         -> its body never falls through
//!   - IfStatement WITH else, every arm terminal -> terminal (else-if
//!     chains recurse through the alternate; verified rustc-legal in
//!     tail position — E0317 Probe: every-arm-diverging `if` with an
//!     `else` coerces to never)
//!   - TryStatement                            -> NEVER terminal here: the
//!     catch half emits as an `if let .. { .. }` WITHOUT an else, and
//!     rustc hits E0317 on an else-less if-let at tail position even
//!     when the then-body diverges (E0317 Probe #1) — the fn fallback
//!     tail must stay after it to type the body.
//!   - everything else                          -> falls through
//!
//! The try/catch/finalizer block-tail decisions (the `Ok(())` inside
//! the label shells) are SEPARATE: they ask `body_never_falls_through`
//! about `ts.block.body` / `handler.body.body` directly (core.rs),
//! where divergence is genuine — a trailing `throw` (emitted as a
//! break-with-value) really does end that block.
use oxc::ast::ast::Statement;

/// True when `s` never falls through (the next statement is unreachable).
///
/// `FunctionDeclaration` is NOT terminal (it falls through), but it is
/// also not a runtime statement — the hoisting pass moves every nested
/// function out of the body, so a trailing declaration contributes
/// nothing to the emitted fn. [`body_never_falls_through`] skips them
/// before consulting this predicate; a bare `stmt_never_falls_through`
/// on a FunctionDeclaration still answers false (it is a normal
/// fall-through statement in its own right).
pub(crate) fn stmt_never_falls_through(s: &Statement<'_>) -> bool {
    use oxc::ast::ast::Statement as St;
    match s {
        St::ReturnStatement(_)
        | St::ThrowStatement(_)
        | St::BreakStatement(_)
        | St::ContinueStatement(_) => true,
        St::BlockStatement(b) => body_never_falls_through(&b.body),
        St::LabeledStatement(l) => stmt_never_falls_through(&l.body),
        St::IfStatement(it) => {
            // Only a FULL if/else (with the alternate present) can be
            // terminal; every arm of the chain must diverge (the
            // alternate of an else-if is itself an IfStatement, so a
            // chain bottoms out at the final else block).
            let Some(alt) = it.alternate.as_ref() else {
                return false;
            };
            stmt_never_falls_through(&it.consequent) && stmt_never_falls_through(alt)
        }
        // A switch is terminal only when EVERY case (including an explicit
        // `default`) ends in a `return`/`throw` — a `break`-terminated
        // case completes the match normally (the switch falls through),
        // and without a default a non-matching value falls through too.
        St::SwitchStatement(sw) => {
            let has_default = sw.cases.iter().any(|c| c.test.is_none());
            // No case may end in `break` (or `continue`) — that exits the
            // match and lets the switch fall through. Empty cases fall
            // through to the next case, so they are allowed.
            let no_break = sw
                .cases
                .iter()
                .all(|c| !switch_case_ends_in_break(&c.consequent));
            // The LAST non-empty case (the fall-through chain's tail) must
            // diverge from the fn — in practice the `default` arm.
            let tail_diverges = sw
                .cases
                .iter()
                .rev()
                .find(|c| {
                    c.consequent.iter().any(|s| {
                        !matches!(s, Statement::EmptyStatement(_) | St::FunctionDeclaration(_))
                    })
                })
                .map(|c| switch_case_ends_in_divergence(&c.consequent))
                .unwrap_or(false);
            has_default && no_break && tail_diverges
        }
        // Still NEVER terminal (E0317 at fn-tail value position): the catch
        // half emits as an else-less `if` — a diverging else-less if-let
        // cannot be typed as never. N48 tail-c explored terminal-izing this
        // arm (try body AND catch body both diverging); it correctly
        // answers the JS control flow but the EMITTED shape (`let __try =
        // { .. }; if let Err ..` / block-tail if-lets) then fails rustc
        // with E0317 in ~15 places where the divergence sits INSIDE an
        // if-arm — the emitted if-let cannot express it. The tail emitters
        // handle the one shape that is safe (a TRAILING all-diverging
        // try/catch) via try_tail_diverges + `unreachable!()` instead.
        St::TryStatement(_) => false,
        _ => false,
    }
}

/// True when a statement list's LAST meaningful (non-empty, non-hoisted)
/// statement never falls through — the list cannot complete normally.
///
/// Hoisted nested `function`/`async function` declarations are skipped
/// exactly like empty statements: they are lifted out of the emitted fn
/// body, so a trailing declaration is not a runtime statement and must
/// not gate the implicit-return tail. (If a declaration sits in the
/// MIDDLE of the list, the walk still reaches a real statement after it;
/// only a trailing declaration is invisible to the emitted body.)
pub(crate) fn body_never_falls_through(stmts: &[Statement<'_>]) -> bool {
    use oxc::ast::ast::Statement as St;
    stmts
        .iter()
        .rev()
        .find(|s| !matches!(s, Statement::EmptyStatement(_) | St::FunctionDeclaration(_)))
        .is_some_and(stmt_never_falls_through)
}

/// N48 tail-c: true when `s` is a try/CATCH whose try body AND catch body
/// both diverge — every path of the trailing try/catch exits the fn, so
/// the implicit fallback tail after it is UNREACHABLE (clippy unreachable
/// statement, func_control_sms_template:163 / sync.rs:464).
///
/// The tail emitter still cannot simply DROP the fallback: the catch half
/// lowers to an ELSE-LESS `if` (is_err()/if-let) and rustc hits E0317 on a
/// diverging else-less if at fn-tail value position — the fallback must
/// stay to type the body. Instead the emitter swaps the default VALUE for
/// `unreachable!()`: never-typed (coerces into any signature), never
/// reached (every path already returned), no lint.
pub(crate) fn try_tail_diverges(s: &Statement<'_>) -> bool {
    use oxc::ast::ast::Statement as St;
    let St::TryStatement(ts) = s else {
        return false;
    };
    if ts.finalizer.is_some() {
        return false;
    }
    let Some(handler) = ts.handler.as_deref() else {
        return false;
    };
    body_never_falls_through(&ts.block.body) && body_never_falls_through(&handler.body.body)
}

/// True when a switch CASE's statement list ends in a `return` or
/// `throw` — the case diverges from the fn, so the switch itself can be
/// terminal. Deliberately narrower than `body_never_falls_through`:
/// a trailing `break` (or `continue`) completes the match normally and
/// the switch falls through, so those cases do NOT qualify.
fn switch_case_ends_in_divergence(stmts: &[Statement<'_>]) -> bool {
    use oxc::ast::ast::Statement as St;
    let last = stmts
        .iter()
        .rev()
        .find(|s| !matches!(s, Statement::EmptyStatement(_) | St::FunctionDeclaration(_)));
    match last {
        Some(St::ReturnStatement(_)) | Some(St::ThrowStatement(_)) => true,
        // A single-statement case body is the last statement itself; a
        // block / label / if-else chain delegate to the shared predicate
        // (which rejects trailing break/continue).
        Some(St::BlockStatement(b)) => switch_case_ends_in_divergence(&b.body),
        Some(St::LabeledStatement(l)) => switch_stmt_ends_in_divergence(&l.body),
        Some(St::IfStatement(it)) => {
            // An if/else in a switch case: terminal only when every arm
            // diverges from the FN (a return/throw in both arms).
            let Some(alt) = it.alternate.as_ref() else {
                return false;
            };
            switch_stmt_ends_in_divergence(&it.consequent) && switch_stmt_ends_in_divergence(alt)
        }
        _ => false,
    }
}

/// Single-statement form of [`switch_case_ends_in_divergence`].
fn switch_stmt_ends_in_divergence(s: &Statement<'_>) -> bool {
    use oxc::ast::ast::Statement as St;
    match s {
        St::ReturnStatement(_) | St::ThrowStatement(_) => true,
        St::BlockStatement(b) => switch_case_ends_in_divergence(&b.body),
        St::LabeledStatement(l) => switch_stmt_ends_in_divergence(&l.body),
        St::IfStatement(it) => {
            let Some(alt) = it.alternate.as_ref() else {
                return false;
            };
            switch_stmt_ends_in_divergence(&it.consequent) && switch_stmt_ends_in_divergence(alt)
        }
        _ => false,
    }
}

/// True when a switch CASE's statement list ends in a `break` (or
/// `continue`) — the case completes the match normally and the switch
/// falls through (not terminal). Empty cases (fall-through) and
/// return/throw-ending cases do NOT qualify.
fn switch_case_ends_in_break(stmts: &[Statement<'_>]) -> bool {
    use oxc::ast::ast::Statement as St;
    let last = stmts
        .iter()
        .rev()
        .find(|s| !matches!(s, Statement::EmptyStatement(_) | St::FunctionDeclaration(_)));
    match last {
        Some(St::BreakStatement(_)) | Some(St::ContinueStatement(_)) => true,
        Some(St::BlockStatement(b)) => switch_case_ends_in_break(&b.body),
        Some(St::LabeledStatement(l)) => switch_stmt_ends_in_break(&l.body),
        _ => false,
    }
}

/// Single-statement form of [`switch_case_ends_in_break`].
fn switch_stmt_ends_in_break(s: &Statement<'_>) -> bool {
    use oxc::ast::ast::Statement as St;
    match s {
        St::BreakStatement(_) | St::ContinueStatement(_) => true,
        St::BlockStatement(b) => switch_case_ends_in_break(&b.body),
        St::LabeledStatement(l) => switch_stmt_ends_in_break(&l.body),
        _ => false,
    }
}

/// B5 pass 2b (arm value formation): True when the if/else-if/else
/// chain's EVERY arm's LAST meaningful statement is a `return` (or a
/// bare `throw` — B5b lowered a fn-LEVEL throw to the `Err(..)` tail
/// value, so a throw-ending arm is value-formable too) — the chain is
/// then value-formable as the fn's tail expression
/// (`if c { ..; Ok(A) } else { Ok(B) }`, clippy needless_return).
///
/// Only a trailing `return`/`throw` per arm forms the value; a missing
/// `else` or a fall-through arm disqualifies the whole chain. (A throw
/// nested inside a `try` is not a bare trailing throw — the try is its
/// own statement, so it never ends up as an arm's last statement.)
pub(crate) fn every_arm_ends_in_return(it: &oxc::ast::ast::IfStatement<'_>) -> bool {
    let Some(alt) = it.alternate.as_ref() else {
        return false;
    };
    body_ends_in_return(&it.consequent) && body_ends_in_return(alt)
}

fn body_ends_in_return(s: &Statement<'_>) -> bool {
    use oxc::ast::ast::Statement as St;
    match s {
        St::ReturnStatement(_) | St::ThrowStatement(_) => true,
        St::BlockStatement(b) => b
            .body
            .iter()
            .rev()
            .find(|st| !matches!(st, Statement::EmptyStatement(_)))
            .is_some_and(body_ends_in_return),
        // else-if recursion: the chain keeps qualifying while every
        // deeper arm also ends in a return.
        St::IfStatement(it) => every_arm_ends_in_return(it),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc::allocator::Allocator;
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    /// Parse `src` as a statement list and answer whether it never
    /// falls through. Stays inside the borrow — no returned AST.
    /// Parse `<src>` wrapped in a fn body (top-level `return`/`break`
    /// are syntax errors otherwise) and answer whether that statement
    /// list never falls through. Stays inside the borrow.
    fn check(src: &str) -> bool {
        let padded = format!("function __probe__() {{\n{src}\n}}");
        let allocator = Allocator::default();
        let stype = SourceType::default().with_script(true);
        let ret = Parser::new(&allocator, padded.as_str(), stype).parse();
        assert!(ret.diagnostics.is_empty(), "parse: {:?}", ret.diagnostics);
        let wrapped = &ret.program.body.first().expect("one fn statement");
        let Statement::FunctionDeclaration(fd) = wrapped else {
            panic!("expected a function declaration");
        };
        body_never_falls_through(&fd.body.as_ref().expect("fn body").statements)
    }

    #[test]
    fn return_throws_breaks_continue_are_terminal() {
        assert!(check("return x;"));
        assert!(check("throw e;"));
        assert!(check("break;"));
        assert!(check("continue;"));
    }

    #[test]
    fn ordinary_statements_fall_through() {
        assert!(!check("let x = 1;"));
        assert!(!check("f();"));
        assert!(!check("while (c) {}"));
        assert!(!check("switch (x) { default: break; }"));
    }

    #[test]
    fn if_else_full_chain_terminal() {
        // routes/149: every arm returns — the implicit fallback tail
        // after it is unreachable.
        assert!(check(
            "if (a()) { return b; } else if (c()) { return d; } else { return e; }"
        ));
    }

    #[test]
    fn if_without_else_falls_through() {
        assert!(!check("if (a) { return b; }"));
    }

    #[test]
    fn if_with_one_fallthrough_arm_not_terminal() {
        assert!(!check("if (a) { return b; } else { g(); }"));
    }

    #[test]
    fn trailing_empty_statements_do_not_count() {
        assert!(check("return x;;;;"));
        assert!(!check("f();;;"));
    }

    #[test]
    fn block_and_label_delegate_to_inner() {
        assert!(check("{ return 1; }"));
        assert!(!check("{ f(); }"));
        assert!(check("lbl: { return 1; }"));
    }

    #[test]
    fn try_block_tail_terminal_with_catch() {
        // What core.rs asks about is the try BLOCK's own statements:
        // a trailing `throw` means the block cannot complete normally
        // (func_yff) — the block value tail `Ok(())` would be
        // unreachable. The fn-level try still falls through (the
        // catch resumes), so ask the block body directly.
        let padded = "function __probe__() {\ntry { g(); throw e; } catch (x) {}\n}";
        let allocator = Allocator::default();
        let stype = SourceType::default().with_script(true);
        let ret = Parser::new(&allocator, padded, stype).parse();
        assert!(ret.diagnostics.is_empty(), "parse: {:?}", ret.diagnostics);
        let Statement::FunctionDeclaration(fd) = &ret.program.body[0] else {
            panic!("expected a function declaration");
        };
        let Statement::TryStatement(ts) = &fd.body.as_ref().expect("fn body").statements[0] else {
            panic!("expected a try statement");
        };
        assert!(body_never_falls_through(&ts.block.body));
        // The try STATEMENT as a whole still falls through (empty catch).
        assert!(!stmt_never_falls_through(
            &fd.body.as_ref().expect("fn body").statements[0]
        ));
    }

    #[test]
    fn every_arm_ends_in_return_qualifies() {
        // routes_101/67 shape: the trailing if/else-if/else chain with
        // every arm ending in a return is value-formable.
        assert!(check_arm(
            "if (a()) { g(); return b; } else if (c) { return d; } else { return e; }"
        ));
        assert!(check_arm("if (c) { return a; } else { return b; }"));
    }

    #[test]
    fn every_arm_ends_in_return_rejects_non_value_arms() {
        // No else at all.
        assert!(!check_arm("if (c) { return a; }"));
        // A throw-ending arm is now value-formable (B5b tail `Err(..)`).
        assert!(check_arm("if (c) { return a; } else { throw e; }"));
        // A fall-through else.
        assert!(!check_arm("if (c) { return a; } else { g(); }"));
        // else-if chain with one bad arm disqualifies the whole chain.
        assert!(!check_arm(
            "if (a) { return x; } else if (b) { g(); } else { return z; }"
        ));
    }

    /// Parse `<src>` as a fn-body statement and answer
    /// every_arm_ends_in_return on it.
    fn check_arm(src: &str) -> bool {
        let padded = format!("function __probe__() {{\n{src}\n}}");
        let allocator = Allocator::default();
        let stype = SourceType::default().with_script(true);
        let ret = Parser::new(&allocator, padded.as_str(), stype).parse();
        assert!(ret.diagnostics.is_empty(), "parse: {:?}", ret.diagnostics);
        let Statement::FunctionDeclaration(fd) = &ret.program.body[0] else {
            panic!("expected a function declaration");
        };
        let s = &fd.body.as_ref().expect("fn body").statements[0];
        let Statement::IfStatement(it) = s else {
            panic!("expected an if statement");
        };
        every_arm_ends_in_return(it)
    }

    #[test]
    fn try_statement_never_terminal_at_fn_tail() {
        // The catch half emits as an else-less `if let` — E0317 in fn
        // tail position even when the body diverges (E0317 probe #1:
        // rustc rejects `fn g() -> R { if let Err(e) = x { return ..; } }`).
        // Statement-level Try is therefore NEVER terminal (module docs).
        assert!(!check("try { throw a; } catch (e) { return e; }"));
        assert!(!check(
            "try { throw a; } catch (e) {} finally { return 1; }"
        ));
    }

    #[test]
    fn try_with_finalizer_is_not_fn_tail_terminal() {
        // Same rule: keep the fallback after any try.
        assert!(!check("try { g(); } finally { return 1; }"));
    }
}
