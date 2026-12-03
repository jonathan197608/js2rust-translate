//! Switch lowering: `switch (true)` chains and the classic switch with
//! fallthrough-escape analysis. Pure move from stmt.rs.
use super::*;

// ============================================================================
// Switch statements
// ============================================================================

/// `switch (true)` — the JS spelling of an if/else-if chain.
///
/// In this form the discriminant carries no information; each `case` holds a
/// boolean EXPRESSION and the first truthy one runs (`switch (true) { case
/// a.includes(x): ... }`). The corpus uses it in `routes/32.js::getInvalidTime`.
///
/// Rust's `match` matches patterns, not predicates, so the chain lowers to
/// `if <test> { .. } else if <test> { .. } else { .. }`. Consequences keep the
/// same `break`-skips-to-the-end semantics as `match` arms: an explicit
/// `break` is dropped and the surrounding `if` already stops the chain.
pub(super) fn translate_switch_true(
    sw: &SwitchStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    // N21: the if-chain is wrapped in a labeled block so a `break` nested
    // inside a case body exits the whole switch (JS break binds to the
    // switch from any depth).
    let sw_label_true = {
        let n = ctx.loop_counter.get();
        ctx.loop_counter.set(n + 1);
        format!("__sw_{}", n)
    };
    // Each entry is (test code, body code). `None` test = the default arm.
    let mut branches: Vec<(Option<String>, String)> = Vec::new();

    for case in sw.cases.iter() {
        let test = match &case.test {
            Some(expr) => {
                // The case test is a condition position (hook #5 shape): it
                // must lower to a Rust `bool`, and gets the same L1 -> L2
                // treatment as an `if` test.
                let v = crate::rust_translator::defer::resolve_expr_owned(expr, ctx, scope)?;
                if v.ty != JsType::Bool {
                    return Err(TranslateError::unsupported(
                        "switch_true_case_type",
                        format!("switch (true) case of type {}", v.ty.name()),
                    ));
                }
                Some(v.truthy())
            }
            None => None,
        };

        // Same `break` handling as the match form: drop it, and push a Switch
        // frame so a `break` nested deeper exits the labeled block wrapper
        // (N21) instead of mis-binding to an enclosing loop.
        ctx.loop_stack.borrow_mut().push(Breakable::Switch {
            switch_label: sw_label_true.clone(),
        });
        scope.push();
        let mut body = String::new();
        for s in case.consequent.iter() {
            if let Statement::BreakStatement(_) = s {
                continue;
            }
            let inner = translate_stmt(s, ctx, scope, fields_literal)?;
            for line in inner.lines() {
                body.push_str("    ");
                body.push_str(line);
                body.push('\n');
            }
        }
        scope.pop();
        ctx.loop_stack.borrow_mut().pop();

        if body.trim().is_empty() {
            // An empty consequence in the `switch (true)` form does NOT fall
            // through to the next case (there are no values to share, only
            // predicates), so it is simply no branch at all.
            continue;
        }
        branches.push((test, body));
    }

    // `switch (true)` with nothing to do: emit an empty block so the caller
    // still gets a statement.
    if branches.is_empty() {
        return Ok("    {}\n".to_string());
    }

    // B6c: fold ADJACENT identical-body branches — `case A: X; case B: X`
    // lowers to `if A || B { X }` (clippy if_same_then_else on the emitted
    // chain). The disjunction keeps the evaluation order and the
    // short-circuit skip of B once A held — behaviour-equivalent to the
    // chain. The default arm (None test) never merges.
    let mut folded: Vec<(Option<String>, String)> = Vec::with_capacity(branches.len());
    for (test, body) in branches {
        let can_merge = test.is_some()
            && folded
                .last()
                .is_some_and(|(pt, pb)| pt.is_some() && *pb == body);
        if can_merge {
            let prev = folded.last_mut().expect("just checked");
            let prev_cond = prev.0.take().expect("some by the merge check");
            let this_cond = test.expect("some by the merge check");
            *prev = (
                Some(format!(
                    "{} || {}",
                    crate::rust_translator::expr::unwrap_outer_parens(&prev_cond),
                    crate::rust_translator::expr::unwrap_outer_parens(&this_cond)
                )),
                body,
            );
        } else {
            folded.push((test, body));
        }
    }

    let mut out = String::new();
    let mut first = true;
    let mut has_default = false;
    for (test, body) in folded {
        match test {
            Some(cond) => {
                out.push_str(&format!(
                    "    {}if {} {{\n{}    }}\n",
                    if first { "" } else { "else " },
                    crate::rust_translator::expr::unwrap_outer_parens(&cond),
                    body
                ));
                first = false;
            }
            None => {
                // `default:` — in `switch (true)` it always runs when reached.
                out.push_str(&format!("    else {{\n{}}}\n", body));
                has_default = true;
                break;
            }
        }
    }
    // A JS `switch (true)` without a matching case and without `default`
    // does nothing, which the chain already expresses — no trailing else.
    let _ = has_default;
    // N21: labeled block wrapper for nested `break` statements.
    Ok(format!("    '{}: {{\n{}}}\n", sw_label_true, out))
}

/// Translate `switch (discriminant) { case A: ...; case B: ...; default: ... }`
/// into Rust `match` arms.
///
/// Corpus patterns (from 5 switch files):
/// - `switch (order.status.status_id)` — numeric discriminant, integer cases
/// - Fall-through cases: `case 51: case 114: outbound = 4;` → multi-pattern arm
/// - `break` after each arm (no C-style fall-through)
/// - `default: break;` → `_ => {}`
/// - No default in some files (设置驱动时间.js) → match is exhaustive via
///   the discriminant type (i64) so we emit a `_ => {}` trailing arm.
///
/// The JS `switch` uses strict equality (`===`). The Rust `match` on i64
/// uses structural equality, which is equivalent for integers.
/// B5 pass 2b analogue for `switch`: every arm (after the fall-through
/// merge) is exactly one `return` statement. Consecutive empty-consequent
/// cases fall through to the next non-empty one; a trailing run of empty
/// cases with no landing body merges into an EMPTY arm (`pat => {}`),
/// which is not value-formable. Used by `tail_return_index` to treat such
/// a switch as the fn's tail return.
pub(crate) fn switch_all_arms_single_return(sw: &SwitchStatement<'_>) -> bool {
    use oxc::ast::ast::Statement as St;
    let mut pending_empty = false;
    for case in sw.cases.iter() {
        let mut stmts = case
            .consequent
            .iter()
            .filter(|s| !matches!(s, St::BreakStatement(_)));
        match (stmts.next(), stmts.next()) {
            (None, None) => pending_empty = true,
            (Some(St::ReturnStatement(_)), None) => pending_empty = false,
            _ => return false,
        }
    }
    !pending_empty
}

pub(super) fn translate_switch(
    sw: &SwitchStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    // `switch (true) { case <cond>: ... }` is JS's idiom for an if/else-if
    // chain: the first case whose TEST is truthy wins, and the case tests are
    // arbitrary boolean expressions rather than values comparable against a
    // discriminant. `match` cannot express that (its arms are patterns, not
    // predicates), so this form lowers to a chain of `if` blocks instead.
    if is_true_literal(&sw.discriminant) {
        return translate_switch_true(sw, ctx, scope, fields_literal);
    }

    // Translate the discriminant expression.
    // N21: the match is wrapped in a labeled block so a `break` nested
    // inside a case body exits the whole switch (JS break binds to the
    // switch from any depth — routes/整单作废).
    let sw_label_match = {
        let n = ctx.loop_counter.get();
        ctx.loop_counter.set(n + 1);
        format!("__sw_{}", n)
    };
    let disc = translate_expr(&sw.discriminant, ctx, scope)?;
    // JS switch uses ===; a nullable String discriminant (`blackInfo.black_info_pk`)
    // compares against string cases — lower to the unwrapped String local and
    // match on `case` literals (None never equals a non-empty case, so
    // `unwrap_or_default()` matches JS === undefined semantics for ""-cases
    // only, which the corpus does not use).
    let str_disc = matches!(disc.ty, JsType::OptStr);
    let disc_code = match disc.ty {
        JsType::Num => disc.code.clone(),
        JsType::OptNum => format!("{}.unwrap_or(0)", disc.code),
        // `unwrap_or_default()` yields an owned String; borrow to &str so the
        // string-literal case patterns unify.
        JsType::OptStr => {
            // N22: BORROW — `unwrap_or_default()` consumes the Option, which
            // moves a local held across the match (func_create_patch
            // `match route.unwrap_or_default()` with `route` read later in a
            // case arm). `as_deref().unwrap_or("")` compares by reference;
            // None never equals a non-empty case literal, matching JS ===.
            // A borrow-wise `Option<&str>` discriminant skips the identity
            // `.as_deref()` (clippy needless_option_as_deref).
            disc.unwrap_str_or_empty()
        }
        JsType::Str => {
            // An owned String discriminant: match on a &str borrow so the
            // string-literal case patterns (`"黑名单证件号头"`) unify.
            if is_rust_str_literal(&disc.code) {
                disc.code.clone()
            } else {
                format!("{}.as_str()", disc.code)
            }
        }
        // N22: a JSON-leaf discriminant (`callNumber[i]` over a config JSON
        // list, remind_task getCallInfo). JS switch is ===; a non-string
        // runtime value never equals a string case — `unwrap_or("")` would
        // only false-match an empty-string case, which the corpus does not
        // use.
        JsType::Json => format!("{}.as_str().unwrap_or(\"\")", disc.code),
        _ => {
            return Err(TranslateError::unsupported(
                "switch_discriminant_type",
                format!("switch on {}", disc.ty.name()),
            ));
        }
    };

    // Group cases: consecutive `case X:` with empty consequent (fall-through)
    // merge into a multi-pattern arm with the first non-empty consequent.
    // JS switch cases are ordered; Rust match arms are not, but we preserve
    // source order for readability.
    //
    // Each "arm" collects:
    //   - patterns: Vec<String>  (e.g. ["73", "51", "114"])
    //   - body: String           (translated statements)
    //   - is_default: bool
    //   - is_single_return: the consequent (after skipping `break`) is
    //     exactly one `return` statement. Such an arm emits as
    //     `pat => return expr,` — the bare-return expression arm keeps the
    //     exact statement semantics (the arm's value type is `!`) while
    //     avoiding the `{ return ..; }` block form that clippy
    //     needless_return flags on the generated output (func_ai_gen
    //     getCertMapValue). An expression VALUE arm (`pat => expr`) is NOT
    //     safe here: the match sits in statement position, so the arm value
    //     would be discarded instead of returning.
    struct Arm {
        patterns: Vec<String>,
        body: String,
        is_default: bool,
        is_single_return: bool,
        /// clippy collapsible_match: a case whose whole consequent is a
        /// single else-less `if` — its condition becomes the match GUARD and
        /// the if body becomes the arm body. A guard failure moves to the
        /// next arm; switch case values are mutually exclusive, so that is
        /// exactly the JS fall-out.
        guard: Option<String>,
    }

    let mut arms: Vec<Arm> = Vec::new();
    let mut current_patterns: Vec<String> = Vec::new();
    let mut has_default = false;

    for case in sw.cases.iter() {
        match &case.test {
            Some(expr) => {
                // `case <expr>:` — translate the literal.
                let v = translate_expr(expr, ctx, scope)?;
                let pat = match (str_disc, v.ty.clone()) {
                    (true, JsType::Str) => {
                        // Match arm on the unwrapped String discriminant:
                        // a plain string literal works as a &str pattern.
                        v.code.clone()
                    }
                    (true, JsType::VecStrElem) => v.code.clone(),
                    (_, JsType::Num) => v.code.clone(),
                    // N18b: an OWNED-String discriminant (`switch
                    // (closure_action)` where the local holds a string,
                    // create_workbench531) lowers to `{disc}.as_str()`, so a
                    // string-literal case pattern unifies exactly like the
                    // Option<String> form. Only a literal pattern is accepted
                    // — a computed value would be a binding, not a pattern.
                    (false, JsType::Str) if is_rust_str_literal(&v.code) => v.code.clone(),
                    _ => {
                        return Err(TranslateError::unsupported(
                            "switch_case_pattern",
                            format!("case {}", v.ty.name()),
                        ));
                    }
                };
                current_patterns.push(pat);
            }
            None => {
                // `default:` — flush any pending patterns as a normal arm,
                // then the default arm.
                has_default = true;
            }
        }

        // Translate consequent statements (skip `break` — Rust match arms
        // don't fall through, so break is implicit).
        //
        // L6: push a Switch ctx so a `break` nested deeper (inside an `if`
        // inside a case) exits the labeled block wrapper (N21); `continue`
        // skips past the switch to the enclosing loop (JS semantics).
        ctx.loop_stack.borrow_mut().push(Breakable::Switch {
            switch_label: sw_label_match.clone(),
        });
        scope.push();
        // AST-level single-return probe: every non-`break` consequent
        // statement must be THE one `return` (exactly one statement total).
        let single_return = {
            let mut stmts = case
                .consequent
                .iter()
                .filter(|s| !matches!(s, Statement::BreakStatement(_)));
            matches!(
                (stmts.next(), stmts.next()),
                (Some(Statement::ReturnStatement(_)), None)
            )
        };
        let mut body = String::new();
        let mut guard: Option<String> = None;
        // clippy collapsible_match detection: the whole consequent (break
        // statements excluded) is ONE else-less `if` — its condition lifts
        // to the match guard and its body becomes the arm body.
        let guard_src = {
            let stmts: Vec<&Statement> = case
                .consequent
                .iter()
                .filter(|s| !matches!(s, Statement::BreakStatement(_)))
                .collect();
            match stmts.as_slice() {
                [Statement::IfStatement(inner)] if inner.alternate.is_none() => Some(inner),
                _ => None,
            }
        };
        if let Some(inner) = guard_src {
            let v = translate_expr(&inner.test, ctx, scope)?;
            guard = Some(crate::rust_translator::expr::unwrap_cond_parens(&v.truthy()).to_string());
            let push = |body: &mut String, tr: String| {
                for line in tr.lines() {
                    body.push_str("        ");
                    body.push_str(line);
                    body.push('\n');
                }
            };
            if let Statement::BlockStatement(blk) = &inner.consequent {
                for s in blk.body.iter() {
                    let tr = translate_stmt(s, ctx, scope, fields_literal)?;
                    push(&mut body, tr);
                }
            } else {
                let tr = translate_stmt(&inner.consequent, ctx, scope, fields_literal)?;
                push(&mut body, tr);
            }
        } else {
            for s in case.consequent.iter() {
                // Skip `break;` statements — in Rust, match arms don't fall through.
                if let Statement::BreakStatement(_) = s {
                    continue;
                }
                let inner = translate_stmt(s, ctx, scope, fields_literal)?;
                for line in inner.lines() {
                    body.push_str("        ");
                    body.push_str(line);
                    body.push('\n');
                }
            }
        }
        scope.pop();
        ctx.loop_stack.borrow_mut().pop();

        // Text-level confirmation for the expression-arm form: the body must
        // be exactly one `return ..;` statement (the AST probe guarantees the
        // shape; the text check guards against any emitter that expanded the
        // return into multiple statements).
        let t = body.trim();
        // The arm body is ONE return statement in either spelling: the
        // keyword form (`return ..;`, mid-block) or the already-value-formed
        // tail spelling (`..;` — tail_expr_ret stripped the keyword). The
        // AST probe guarantees single-statement; the text checks guard
        // against any emitter that expanded the return into several.
        let is_single_return =
            single_return && t.ends_with(';') && !t[..t.len() - 1].contains(";\n");

        if case.test.is_none() {
            // default arm
            arms.push(Arm {
                patterns: Vec::new(),
                body,
                is_default: true,
                is_single_return,
                guard,
            });
        } else if !body.trim().is_empty() {
            // Non-empty consequent: flush accumulated patterns + this body.
            arms.push(Arm {
                patterns: std::mem::take(&mut current_patterns),
                body,
                is_default: false,
                is_single_return,
                guard,
            });
        }
        // If body is empty and test is Some, this is a fall-through case —
        // patterns accumulate into current_patterns for the next non-empty arm.
    }

    // If there are leftover patterns with no body (all fall-through, no
    // default, no trailing non-empty case), emit them as an empty arm.
    if !current_patterns.is_empty() {
        arms.push(Arm {
            patterns: current_patterns,
            body: String::new(),
            is_default: false,
            is_single_return: false,
            guard: None,
        });
    }

    // If no default arm was present, emit a trailing `_ => {}` to make the
    // match exhaustive (JS switch with no default simply does nothing for
    // unmatched values).
    if !has_default {
        arms.push(Arm {
            patterns: Vec::new(),
            body: String::new(),
            is_default: true,
            is_single_return: false,
            guard: None,
        });
    }

    // SEMANTIC FIX: JS `default:` runs only when NO case matches — its
    // source POSITION is irrelevant (JS scans the cases first, the default
    // wherever it sits). A Rust `_` arm must come LAST: anywhere earlier it
    // swallows every concrete pattern after it (rustc unreachable_patterns,
    // and WRONG semantics — a value hitting an explicit empty case fell into
    // the default body instead of skipping it; create_workbench531 check():
    // `case "万号拆挽下单": ... break;` before `default:` meant "skip the
    // param validation", the emitted `_` ran it anyway). The arm collection
    // can produce that order when fall-through patterns are still pending at
    // the `default:` keyword — the leftover flush below lands them AFTER the
    // default arm. Stable-partition: concrete arms keep source order, the
    // default arm moves last. String-literal patterns are mutually
    // exclusive, so reordering among them is behaviour-preserving.
    arms.sort_by_key(|a| a.is_default);

    // Generate the match expression.
    let mut out = String::new();
    // ALL-SINGLE-RETURN switch, MID-BLOCK: every arm (default included) is
    // exactly one `return` statement, and the switch is NOT the fn's tail
    // (a tail switch value-forms through the plain template below — the
    // tail_expr_ret flag has already stripped the arm returns' keyword, so
    // the labeled-block match IS the fn's tail expression). Mid-block, emit
    // ONE `return match disc { pat => expr, .. };` — arms as VALUE
    // expressions, the match value returned wholesale (the arm value types
    // already unify: each was a return expression). Per-arm `return`
    // expressions are clippy needless_return on the generated output; a
    // single explicit return is not (non-tail returns are never flagged).
    // A value match WITHOUT the return in statement position would DISCARD
    // the Result, so the keyword is load-bearing here.
    if !arms.is_empty() && arms.iter().all(|a| a.is_single_return) && !ctx.tail_expr_ret.get() {
        out.push_str(&format!("    return match {} {{\n", disc_code));
        for arm in &arms {
            let pat = if arm.is_default {
                "_".to_string()
            } else {
                fold_patterns(&arm.patterns)
            };
            let guard = arm
                .guard
                .as_ref()
                .map(|g| format!(" if {}", g))
                .unwrap_or_default();
            let expr = arm.body.trim().trim_end_matches(';').trim_end();
            out.push_str(&format!("        {}{} => {},\n", pat, guard, expr));
        }
        out.push_str("    };\n");
        return Ok(out);
    }
    // clippy single_match: ONE concrete arm + the auto-added empty `_`
    // fallback (JS switch whose single case body is the whole behaviour,
    // routes/531) lowers to `if let pat = disc { body }` — the `_ => {}`
    // arm is the if-let's skipped case. A nested `break` in the body would
    // bind the labeled wrapper the if-let drops, so that shape keeps the
    // wrapper+match form below.
    if arms.len() == 2
        && !arms[0].is_default
        && arms[1].is_default
        && arms[1].body.trim().is_empty()
        && !arms[0].is_single_return
        && !arms[0].body.contains("break")
    {
        out.push_str(&format!(
            "    if let {} = {} {{\n",
            fold_patterns(&arms[0].patterns),
            disc_code
        ));
        out.push_str(&arms[0].body);
        out.push_str("    }\n");
        return Ok(out);
    }
    // N21: labeled block wrapper for nested `break` statements. As the fn's
    // TAIL (tail_expr_ret), the match below is the block's tail expression
    // and the block is the fn's tail statement — the match value becomes
    // the fn's return value (B5 pass 2b, switch form).
    out.push_str(&format!("    '{}: {{\n", sw_label_match));
    out.push_str(&format!("    match {} {{\n", disc_code));

    for arm in &arms {
        // A single-return arm emits `pat => return expr,` — no block, no
        // block-tail return (clippy needless_return). The trailing `;` of the
        // statement text is dropped; `return` is itself an expression, so the
        // arm's `!` value type keeps statement-position semantics identical.
        if arm.is_single_return {
            let pat = if arm.is_default {
                "_".to_string()
            } else {
                fold_patterns(&arm.patterns)
            };
            let expr = arm.body.trim().trim_end_matches(';').trim_end();
            out.push_str(&format!("        {} => {},\n", pat, expr));
            continue;
        }
        if arm.is_default {
            out.push_str("        _ => {\n");
        } else {
            // Multi-pattern: `73 | 51 | 114 => { ... }` — a consecutive
            // integer run folds to `179..=181` (clippy
            // manual_range_patterns on the generated output).
            let pat = fold_patterns(&arm.patterns);
            match &arm.guard {
                Some(g) => out.push_str(&format!("        {} if {} => {{\n", pat, g)),
                None => out.push_str(&format!("        {} => {{\n", pat)),
            }
        }
        out.push_str(&arm.body);
        out.push_str("        }\n");
    }

    out.push_str("    }\n");
    out.push_str("    }\n");
    Ok(out)
}

/// Fold consecutive integer OR patterns into inclusive ranges
/// (`179 | 180 | 181` -> `179..=181`); a mixed or non-numeric list keeps
/// the verbatim ` | ` join. match OR patterns are order-insensitive, so
/// the fold sorts first.
fn fold_patterns(patterns: &[String]) -> String {
    let nums: Vec<i64> = patterns
        .iter()
        .filter_map(|p| p.trim().parse().ok())
        .collect();
    if nums.len() == patterns.len() && nums.len() >= 2 {
        let mut sorted = nums;
        sorted.sort_unstable();
        let mut parts: Vec<String> = Vec::new();
        let mut i = 0;
        while i < sorted.len() {
            let mut j = i;
            while j + 1 < sorted.len() && sorted[j + 1] == sorted[j] + 1 {
                j += 1;
            }
            if j > i {
                parts.push(format!("{}..={}", sorted[i], sorted[j]));
            } else {
                parts.push(sorted[i].to_string());
            }
            i = j + 1;
        }
        return parts.join(" | ");
    }
    patterns.join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust_translator::env::VarKind;
    use oxc::allocator::Allocator;
    use oxc::ast::ast::Statement;
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    /// SEMANTIC regression: `default:` sits AFTER fall-through EMPTY cases
    /// (create_workbench531 check() — `case "万号拆挽下单": ... break;` before
    /// `default:` means "skip the validation body"). The empty-case patterns
    /// were still pending in `current_patterns` when the default arm was
    /// pushed, so the leftover flush landed them AFTER `_` — rustc
    /// unreachable_patterns, and WRONG behaviour: a "skip" value fell into
    /// the default body instead of matching its own empty case. The default
    /// arm must be emitted LAST.
    #[test]
    fn default_arm_is_emitted_last_after_pending_fallthrough() {
        let src = r#"
switch (action) {
    case "a":
        total = 1;
        break;
    case "skip":
    case "skip2":
        break;
    default:
        total = 2;
}
"#;
        let allocator = Allocator::default();
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let ret = Parser::new(&allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "parse: {:?}", ret.diagnostics);
        let stmt = ret.program.body.first().expect("one statement");
        let Statement::SwitchStatement(sw) = stmt else {
            panic!("expected a switch statement");
        };
        let ctx = RouteCtx::new("routes/probe.js", src, None);
        let mut scope = Scope::new();
        scope.declare("action", VarKind::Str);
        scope.declare("total", VarKind::Num);
        let out = translate_switch(sw, &ctx, &mut scope, &None).expect("switch must translate");
        let pat_at = out
            .find("\"skip2\"")
            .expect("the pending fall-through pattern must survive");
        let default_at = out.find("_ =>").expect("the default arm must survive");
        assert!(
            pat_at < default_at,
            "concrete patterns must precede `_ =>`:\n{out}"
        );
    }
}
