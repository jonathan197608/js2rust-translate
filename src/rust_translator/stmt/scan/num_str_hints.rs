// Numeric/string variable hint scans and their usage collectors. Moved verbatim from scan.rs.
use super::super::*;

/// L7: names declared `let x;` (no init) whose every later assignment in the
/// fn body is a numeric literal. Such vars hold NUMBERS at runtime despite
/// the `let x;` -> Option<String> default; binding them as Num keeps
/// downstream arithmetic (`x + 1`, `d.setFullYear(y + x)`) numeric instead
/// of stringifying through the L3 `Num + OptStr` concat path (age_16
/// `let ageRequired; ... ageRequired = 18; ... setFullYear(getFullYear() +
/// ageRequired)`).
pub(crate) fn scan_num_var_hints(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use std::collections::HashSet;

    let mut declared: HashSet<String> = HashSet::new();
    let mut assigned: HashSet<String> = HashSet::new();
    let mut numeric: HashSet<String> = HashSet::new();
    let mut non_numeric: HashSet<String> = HashSet::new();
    collect_num_var_usage(
        stmts,
        &mut declared,
        &mut assigned,
        &mut numeric,
        &mut non_numeric,
    );
    declared
        .into_iter()
        .filter(|name| {
            assigned.contains(name) && numeric.contains(name) && !non_numeric.contains(name)
        })
        .collect()
}

pub(in crate::rust_translator::stmt) fn collect_num_var_usage<'a>(
    stmts: &'a [Statement<'a>],
    declared: &mut std::collections::HashSet<String>,
    assigned: &mut std::collections::HashSet<String>,
    numeric: &mut std::collections::HashSet<String>,
    non_numeric: &mut std::collections::HashSet<String>,
) {
    for stmt in stmts {
        match stmt {
            Statement::VariableDeclaration(decl) => {
                // `let x;` candidates only (const requires an init anyway).
                if !matches!(decl.kind, VariableDeclarationKind::Let) {
                    continue;
                }
                for d in &decl.declarations {
                    if d.init.is_none() {
                        if let Some(name) = d.id.get_identifier_name() {
                            declared.insert(name.to_string());
                        }
                    }
                }
            }
            Statement::ExpressionStatement(es) => {
                if let Expression::AssignmentExpression(assign) = &es.expression {
                    collect_num_assign(assign, assigned, numeric, non_numeric);
                }
            }
            // Recurse into the nested statement containers.
            Statement::BlockStatement(b) => {
                collect_num_var_usage(&b.body, declared, assigned, numeric, non_numeric);
            }
            Statement::IfStatement(i) => {
                collect_num_var_usage(
                    std::slice::from_ref(&i.consequent),
                    declared,
                    assigned,
                    numeric,
                    non_numeric,
                );
                if let Some(alt) = &i.alternate {
                    collect_num_var_usage(
                        std::slice::from_ref(alt),
                        declared,
                        assigned,
                        numeric,
                        non_numeric,
                    );
                }
            }
            Statement::ForStatement(f) => {
                if let Statement::BlockStatement(b) = &f.body {
                    collect_num_var_usage(&b.body, declared, assigned, numeric, non_numeric);
                }
            }
            Statement::ForOfStatement(f) => {
                if let Statement::BlockStatement(b) = &f.body {
                    collect_num_var_usage(&b.body, declared, assigned, numeric, non_numeric);
                }
            }
            Statement::WhileStatement(w) => {
                if let Statement::BlockStatement(b) = &w.body {
                    collect_num_var_usage(&b.body, declared, assigned, numeric, non_numeric);
                }
            }
            Statement::DoWhileStatement(dw) => {
                if let Statement::BlockStatement(b) = &dw.body {
                    collect_num_var_usage(&b.body, declared, assigned, numeric, non_numeric);
                }
            }
            Statement::TryStatement(t) => {
                collect_num_var_usage(&t.block.body, declared, assigned, numeric, non_numeric);
                if let Some(h) = &t.handler {
                    collect_num_var_usage(&h.body.body, declared, assigned, numeric, non_numeric);
                }
                if let Some(f) = &t.finalizer {
                    collect_num_var_usage(&f.body, declared, assigned, numeric, non_numeric);
                }
            }
            // `switch (x) { case 21: outbound = 2; break; ... }` — the corpus
            // assigns the route code inside a switch (跟踪号码状态/提交客资审核
            // `let outbound;`). Without this arm the assignments are invisible
            // to the pre-scan, the var binds as Option<String>, and
            // `newRoute(outbound)` fails `route_ctor_arg_type`.
            Statement::SwitchStatement(s) => {
                for case in &s.cases {
                    collect_num_var_usage(
                        &case.consequent,
                        declared,
                        assigned,
                        numeric,
                        non_numeric,
                    );
                }
            }
            _ => {}
        }
    }
}

pub(in crate::rust_translator::stmt) fn collect_num_assign(
    assign: &AssignmentExpression<'_>,
    assigned: &mut std::collections::HashSet<String>,
    numeric: &mut std::collections::HashSet<String>,
    non_numeric: &mut std::collections::HashSet<String>,
) {
    let name = match &assign.left {
        AssignmentTarget::AssignmentTargetIdentifier(id) => id.name.to_string(),
        _ => return,
    };
    // `x = 2` is numeric; so is `x = -1` — the latter parses as a unary
    // negation wrapping the literal, not as a NumericLiteral itself
    // (跟踪号码状态 `outbound = -1;` in the switch's default branch). Missing
    // this marks the var non-numeric, which disqualifies the hint entirely.
    let is_numeric = match &assign.right {
        Expression::NumericLiteral(_) => true,
        Expression::UnaryExpression(u) => {
            matches!(u.operator, oxc::ast::ast::UnaryOperator::UnaryNegation)
                && matches!(u.argument, Expression::NumericLiteral(_))
        }
        _ => false,
    };
    assigned.insert(name.clone());
    if is_numeric {
        numeric.insert(name);
    } else {
        non_numeric.insert(name);
    }
}

/// P1.15: names declared `let x = <numeric literal>` whose every later
/// assignment in the fn body is a STRING-producing conversion
/// (`x = ((out_province / all_province) * 100).toFixed(2)` —
/// func/control_agent_in_province.js `sendMsg`).
///
/// JS is dynamically typed, so that slot holds a String from the assignment
/// on; the corpus then only interpolates it (`${x}%`). Binding the local
/// `f64` from the initializer makes the assignment itself fail to
/// type-check (`String` into `f64`), which is how this shape first surfaced.
/// Such names bind `String` instead, with the numeric literal stringified —
/// `String(0.0)` in JS is `"0"`, exactly `(0.0).to_string()`.
///
/// Narrow on purpose: the initializer must be a numeric literal and *every*
/// assignment must be `toFixed`/`toString`. A name that is also assigned a
/// number somewhere keeps its numeric binding (and the string assignment
/// then fails as `assign_num_from_str` rather than silently changing the
/// arithmetic).
/// R1: names declared `let x = <numeric literal>` whose later compound
/// assignment accumulates a FLOAT (`total += parseFloat(fee)`).
///
/// JS numbers are all floats; this translator distinguishes i64 (`Num`) from
/// `f64` (`Float`) and picks i64 for an integer literal. A `+=` of a
/// `parseFloat` result into an i64 slot is a type error at the assignment
/// (`assign_add_type`), and truncating the fee breaks the `> 0.01`
/// comparison that follows — so the DECLARATION must bind f64.
///
/// Function depth is tracked so a `total` in one nested fn does not
/// promote an unrelated `total` at another depth.
pub(crate) fn scan_float_var_hints(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use oxc::ast_visit::{Visit, walk};
    use std::collections::HashSet;

    struct FloatScan {
        depth: usize,
        /// (depth, name) -> declared with a numeric-literal initializer.
        declared: HashSet<(usize, String)>,
        /// (depth, name) -> accumulated a float-tainted expression.
        assigned: HashSet<(usize, String)>,
        /// depth -> names touched by ANY non-float assignment, so a slot
        /// that also holds a string stays with the plain rule.
        other: HashSet<(usize, String)>,
        /// N24: names directly assigned a float-tainted expression at any
        /// depth (`currentFee = parseFloat(..)`) — a compound accumulation
        /// over one of these identifiers (`totalFee += currentFee`,
        /// routes/178 L724) is float-tainted even though the identifier
        /// alone carries no syntactic taint.
        float_locals: HashSet<String>,
    }

    /// Does this expression force f64 semantics? A `parseFloat` call, a
    /// decimal literal, or a division — the three shapes the corpus uses to
    /// produce a non-integer. Arithmetic/comparison operands are searched
    /// recursively (`a + parseFloat(b)`, `Math.abs(x - parseFloat(y))`).
    fn float_tainted(expr: &Expression<'_>) -> bool {
        match expr {
            Expression::CallExpression(call) => {
                match &call.callee {
                    // `Number(x)` is ToNumber — a double (Batch4 #2/#4).
                    Expression::Identifier(id)
                        if matches!(id.name.as_str(), "parseFloat" | "Number") =>
                    {
                        return true;
                    }
                    // `Number.parseFloat(..)` is the same function under a
                    // namespace (routes/11 `needFee = needFee +
                    // Number.parseFloat(fee["支付金额"])`); `Number.parseInt`
                    // / `Number.isInteger` stay integer.
                    Expression::StaticMemberExpression(m) => {
                        if let Expression::Identifier(obj) = &m.object {
                            if obj.name.as_str() == "Number"
                                && m.property.name.as_str() == "parseFloat"
                            {
                                return true;
                            }
                        }
                    }
                    _ => {}
                }
                call.arguments
                    .iter()
                    .filter_map(|a| a.as_expression())
                    .any(float_tainted)
            }
            Expression::NumericLiteral(n) => n.value.fract() != 0.0,
            Expression::BinaryExpression(bin) => {
                bin.operator == oxc::syntax::operator::BinaryOperator::Division
                    || float_tainted(&bin.left)
                    || float_tainted(&bin.right)
            }
            Expression::UnaryExpression(un) => float_tainted(&un.argument),
            Expression::ParenthesizedExpression(p) => float_tainted(&p.expression),
            Expression::ConditionalExpression(c) => {
                float_tainted(&c.consequent) || float_tainted(&c.alternate)
            }
            _ => false,
        }
    }

    impl<'a> Visit<'a> for FloatScan {
        fn visit_function(
            &mut self,
            it: &oxc::ast::ast::Function<'a>,
            flags: oxc::syntax::scope::ScopeFlags,
        ) {
            self.depth += 1;
            walk::walk_function(self, it, flags);
            self.depth -= 1;
        }

        fn visit_variable_declarator(&mut self, it: &oxc::ast::ast::VariableDeclarator<'a>) {
            if let (Some(name), Some(Expression::NumericLiteral(_))) =
                (it.id.get_identifier_name(), &it.init)
            {
                self.declared.insert((self.depth, name.to_string()));
            }
            walk::walk_variable_declarator(self, it);
        }

        fn visit_assignment_expression(&mut self, it: &oxc::ast::ast::AssignmentExpression<'a>) {
            use oxc::ast::ast::AssignmentTarget;
            use oxc::syntax::operator::AssignmentOperator;
            if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
                let key = (self.depth, id.name.to_string());
                let compound = matches!(
                    it.operator,
                    AssignmentOperator::Addition
                        | AssignmentOperator::Subtraction
                        | AssignmentOperator::Multiplication
                        | AssignmentOperator::Division
                );
                let tainted = float_tainted(&it.right)
                    // N24: an identifier holding a parseFloat result
                    // propagates its taint to the accumulator.
                    || matches!(&it.right, Expression::Identifier(id)
                        if self.float_locals.contains(id.name.as_str()));
                if compound {
                    if tainted {
                        self.assigned.insert(key);
                    } else {
                        self.other.insert(key);
                    }
                } else {
                    // A plain `x = ...` decides the slot alone: a float keeps
                    // the f64 promotion, anything else vetoes it.
                    if tainted {
                        self.assigned.insert(key);
                        // A direct parseFloat result also marks the local as
                        // a float holder for later identifier-taint checks.
                        if matches!(&it.right, Expression::CallExpression(c)
                            if matches!(&c.callee, Expression::Identifier(callee)
                                if callee.name.as_str() == "parseFloat"))
                        {
                            self.float_locals.insert(id.name.to_string());
                        }
                    } else {
                        self.other.insert(key);
                    }
                }
            }
            walk::walk_assignment_expression(self, it);
        }
    }

    let mut scan = FloatScan {
        depth: 0,
        float_locals: HashSet::new(),
        declared: HashSet::new(),
        assigned: HashSet::new(),
        other: HashSet::new(),
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.declared
        .into_iter()
        .filter(|k| scan.assigned.contains(k) && !scan.other.contains(k))
        .map(|(_, name)| name)
        .collect()
}

pub(crate) fn scan_str_var_hints(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use std::collections::HashSet;

    let mut declared: HashSet<String> = HashSet::new();
    let mut str_assigned: HashSet<String> = HashSet::new();
    let mut other_assigned: HashSet<String> = HashSet::new();
    collect_str_var_usage(stmts, &mut declared, &mut str_assigned, &mut other_assigned);
    declared
        .into_iter()
        .filter(|name| str_assigned.contains(name) && !other_assigned.contains(name))
        .collect()
}

pub(in crate::rust_translator::stmt) fn collect_str_var_usage(
    stmts: &[Statement<'_>],
    declared: &mut std::collections::HashSet<String>,
    str_assigned: &mut std::collections::HashSet<String>,
    other_assigned: &mut std::collections::HashSet<String>,
) {
    for stmt in stmts {
        match stmt {
            Statement::VariableDeclaration(decl) => {
                if !matches!(decl.kind, VariableDeclarationKind::Let) {
                    continue;
                }
                for d in &decl.declarations {
                    if is_numeric_literal_expr(d.init.as_ref()) {
                        if let Some(name) = d.id.get_identifier_name() {
                            declared.insert(name.to_string());
                        }
                    }
                }
            }
            Statement::ExpressionStatement(es) => {
                if let Expression::AssignmentExpression(assign) = &es.expression {
                    if let AssignmentTarget::AssignmentTargetIdentifier(id) = &assign.left {
                        let name = id.name.to_string();
                        if str_producing_expr(&assign.right) {
                            str_assigned.insert(name);
                        } else {
                            other_assigned.insert(name);
                        }
                    }
                }
            }
            Statement::BlockStatement(b) => {
                collect_str_var_usage(&b.body, declared, str_assigned, other_assigned);
            }
            Statement::IfStatement(i) => {
                collect_str_var_usage(
                    std::slice::from_ref(&i.consequent),
                    declared,
                    str_assigned,
                    other_assigned,
                );
                if let Some(alt) = &i.alternate {
                    collect_str_var_usage(
                        std::slice::from_ref(alt),
                        declared,
                        str_assigned,
                        other_assigned,
                    );
                }
            }
            Statement::ForStatement(f) => {
                if let Statement::BlockStatement(b) = &f.body {
                    collect_str_var_usage(&b.body, declared, str_assigned, other_assigned);
                }
            }
            Statement::ForOfStatement(f) => {
                if let Statement::BlockStatement(b) = &f.body {
                    collect_str_var_usage(&b.body, declared, str_assigned, other_assigned);
                }
            }
            Statement::WhileStatement(w) => {
                if let Statement::BlockStatement(b) = &w.body {
                    collect_str_var_usage(&b.body, declared, str_assigned, other_assigned);
                }
            }
            Statement::DoWhileStatement(dw) => {
                if let Statement::BlockStatement(b) = &dw.body {
                    collect_str_var_usage(&b.body, declared, str_assigned, other_assigned);
                }
            }
            Statement::TryStatement(t) => {
                collect_str_var_usage(&t.block.body, declared, str_assigned, other_assigned);
                if let Some(h) = &t.handler {
                    collect_str_var_usage(&h.body.body, declared, str_assigned, other_assigned);
                }
                if let Some(f) = &t.finalizer {
                    collect_str_var_usage(&f.body, declared, str_assigned, other_assigned);
                }
            }
            Statement::SwitchStatement(s) => {
                for case in &s.cases {
                    collect_str_var_usage(&case.consequent, declared, str_assigned, other_assigned);
                }
            }
            _ => {}
        }
    }
}

/// Does this expression always evaluate to a JS string? Only the two
/// `Number.prototype` conversions that cannot return a number:
/// `toFixed(n)` and `toString()`. Everything else counts as "not proven
/// string" so the hint stays conservative.
pub(in crate::rust_translator::stmt) fn str_producing_expr(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::CallExpression(call) => match &call.callee {
            Expression::StaticMemberExpression(m) => {
                matches!(m.property.name.as_str(), "toFixed" | "toString")
            }
            _ => false,
        },
        // `("" + x)` is a string too, but the concat arm already binds the
        // concatenation as String, so a numeric slot never sees it.
        _ => false,
    }
}

/// `let x = 0.0` / `let x = -1` — the literal initializers the
/// `str_var_hints` scan is allowed to retype.
///
/// A ternary whose BOTH arms are numeric also qualifies (Batch4 #2:
/// routes/182 `let lead_target_rate = x ? parseFloat(x) : 0.00`, later
/// overwritten with `.toFixed(2)`). Without it the local stayed numeric and
/// the string assignment was rejected, dropping the whole route.
pub(in crate::rust_translator::stmt) fn is_numeric_literal_expr(
    expr: Option<&Expression<'_>>,
) -> bool {
    match expr {
        Some(Expression::NumericLiteral(_)) => true,
        Some(Expression::UnaryExpression(u)) => {
            matches!(u.operator, oxc::ast::ast::UnaryOperator::UnaryNegation)
        }
        Some(Expression::ConditionalExpression(c)) => {
            numeric_producing_expr(&c.consequent) && numeric_producing_expr(&c.alternate)
        }
        _ => false,
    }
}

/// A JS expression that always yields a NUMBER: a numeric literal, a
/// negated number, the three numeric globals, or a ternary of those.
fn numeric_producing_expr(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::NumericLiteral(_) => true,
        Expression::UnaryExpression(u) => {
            matches!(u.operator, oxc::ast::ast::UnaryOperator::UnaryNegation)
        }
        Expression::CallExpression(call) => matches!(
            &call.callee,
            Expression::Identifier(id)
                if matches!(id.name.as_str(), "Number" | "parseFloat" | "parseInt")
        ),
        Expression::ConditionalExpression(c) => {
            numeric_producing_expr(&c.consequent) && numeric_producing_expr(&c.alternate)
        }
        _ => false,
    }
}
