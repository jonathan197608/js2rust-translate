//! Expression typing: the `expr_ty` dispatch, eager folding and binary operators. Pure move out of `infer.rs` (Q1a-3); behaviour frozen.

use super::super::*;

impl<'a> Builder<'a> {
    pub(in crate::infer) fn expr_ty(&mut self, e: &Expression<'_>) -> ExprTy {
        match e {
            Expression::NumericLiteral(n) => ExprTy::Known(number_literal_to_ty(n.value)),
            Expression::StringLiteral(_) | Expression::TemplateLiteral(_) => ExprTy::Known(Ty::Str),
            Expression::BooleanLiteral(_) => ExprTy::Known(Ty::Bool),
            Expression::NullLiteral(_) => ExprTy::Known(Ty::Null),
            Expression::BigIntLiteral(_) => ExprTy::Known(Ty::F64),
            Expression::Identifier(id) => {
                if id.name == "undefined" {
                    ExprTy::Known(Ty::Undefined)
                } else if let Some(s) = self.get_local(id.name.as_str()) {
                    ExprTy::Slot(s)
                } else if let Some(t) = self.global_const_ty(id.name.as_str()) {
                    // R33: an imported/same-file module const is a typed
                    // zero-argument host call (`10 * DAY_MS` is i64).
                    ExprTy::Known(t)
                } else {
                    // R33: a free identifier that resolves to nothing (a
                    // runtime global like `isPreview`) deliberately stays
                    // bottom — the weak-string default (R30) owns it. The
                    // old plan's "N3 reverse inference" was measured empty
                    // on the corpus (top_unknown_fns: 0) and was dropped on
                    // 2026-12-06 rather than kept as dead machinery.
                    ExprTy::Known(Ty::Unknown)
                }
            }
            Expression::ParenthesizedExpression(p) => self.expr_ty(&p.expression),
            Expression::AwaitExpression(a) => self.expr_ty(&a.argument),
            Expression::ArrayExpression(arr) => {
                let mut ty = Ty::Unknown;
                let mut all_known = true;
                for el in &arr.elements {
                    let Some(expr) = el.as_expression() else {
                        continue;
                    };
                    match self.expr_ty(expr) {
                        ExprTy::Known(t) | ExprTy::Approx(t) => {
                            ty = typing::join_shapes(&ty, &t, &mut self.structs)
                        }
                        ExprTy::Slot(_) | ExprTy::CallRet(_) => all_known = false,
                    }
                }
                if all_known {
                    ExprTy::Known(Ty::Array(Box::new(ty)))
                } else {
                    ExprTy::Known(Ty::Unknown)
                }
            }
            Expression::ObjectExpression(obj) => {
                // Literals outside a value position (argument, nested) are named
                // by their field set: same fields → same name, so equal-shape
                // literals join instead of conflicting.
                let mut fields: Vec<String> = obj
                    .properties
                    .iter()
                    .filter_map(|p| match p {
                        ObjectPropertyKind::ObjectProperty(p) => shape::object_key(p),
                        _ => None,
                    })
                    .collect();
                fields.sort();
                let name = if fields.is_empty() {
                    "S_lit_empty".to_string()
                } else {
                    format!("S_lit_{}", fields.join("_"))
                };
                // Register the literal shape (even empty) so struct joins can
                // resolve it — a missing entry would fake a shape conflict.
                let set: BTreeSet<String> = fields.iter().cloned().collect();
                self.structs.entry(name.clone()).or_default().extend(set);
                ExprTy::Known(Ty::Obj(name))
            }
            Expression::UnaryExpression(u) => match u.operator {
                UnaryOperator::Typeof => ExprTy::Known(Ty::Str),
                UnaryOperator::LogicalNot => ExprTy::Known(Ty::Bool),
                UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus => {
                    match self.expr_ty(&u.argument) {
                        ExprTy::Known(t) if t.is_numeric() => ExprTy::Known(t),
                        _ => ExprTy::Known(Ty::Unknown),
                    }
                }
                _ => ExprTy::Known(Ty::Unknown),
            },
            Expression::BinaryExpression(b) => self.binary_ty(b.operator, &b.left, &b.right),
            Expression::LogicalExpression(l) => {
                let left = self.expr_ty(&l.left);
                let right = self.expr_ty(&l.right);
                // Sentinel idioms: `x || false` (redisGet etc.) and the
                // default-fallback `x || {}` / `x || []` — the value may be
                // absent and absence is spelled by the fallback. The result is
                // the value's type wrapped in Option, never a bare bool/array:
                // typing `x || false` as bool made `redisGet` a "scalar
                // boundary" whose bool then accused every caller.
                if l.operator == LogicalOperator::Or
                    && (matches!(&l.right, Expression::BooleanLiteral(b) if !b.value)
                        || matches!(
                            &l.right,
                            Expression::ObjectExpression(o) if o.properties.is_empty()
                        )
                        || matches!(&l.right, Expression::ArrayExpression(a) if a.elements.is_empty()))
                {
                    let inner = match &left {
                        ExprTy::Known(t) | ExprTy::Approx(t) => t.clone(),
                        _ => Ty::Unknown,
                    };
                    return ExprTy::Known(Ty::Opt(Box::new(inner)));
                }
                match (self.eager_known(&left), self.eager_known(&right)) {
                    (Some(a), Some(b)) => {
                        let joined = typing::join_shapes(&a, &b, &mut self.structs);
                        // JS: `a && b` / `a || b` yield ONE OF the two
                        // operands, so a pair join cannot merge is a legal
                        // two-state value, not a hard conflict. Solve decides:
                        // a declared union admits it (D4 revised); an
                        // un-declared one is still reported as a defect.
                        //
                        // R19: the D3 sentinel (`Bool` beside a payload =
                        // absence, `Option<payload>`) is deliberately NOT
                        // applied to an expression FOLD. An arm's boolean can
                        // itself escape as a truthy VALUE (`x && y` yields
                        // `true`), so folding `Bool` with a payload arm into
                        // `Option<payload>` claimed `isPreAudit`'s declared-
                        // boolean chain could return a string — a boolean
                        // mid-chain is a value, not a marker. The sentinel
                        // stays active where a SLOT truly holds either
                        // (`verifyCode` = string producer ⊔ `false` fallback:
                        // class join at solve time), which is a different
                        // code path.
                        let bool_payload_pair = matches!(a, Ty::Bool) != matches!(b, Ty::Bool)
                            && !matches!((&a, &b), (Ty::Bool, Ty::Bool));
                        if joined.is_conflict()
                            || (bool_payload_pair && matches!(joined, Ty::Opt(_)))
                        {
                            ExprTy::Known(typing::union_of(&a, &b))
                        } else {
                            ExprTy::Known(joined)
                        }
                    }
                    _ => ExprTy::Known(Ty::Unknown),
                }
            }
            Expression::ConditionalExpression(c) => {
                let cons = self.expr_ty(&c.consequent);
                let alt = self.expr_ty(&c.alternate);
                match (self.eager_known(&cons), self.eager_known(&alt)) {
                    (Some(a), Some(b)) => {
                        ExprTy::Known(typing::join_shapes(&a, &b, &mut self.structs))
                    }
                    _ => ExprTy::Known(Ty::Unknown),
                }
            }
            Expression::StaticMemberExpression(m) => {
                if m.property.name == "length" {
                    return ExprTy::Known(Ty::I64);
                }
                self.member_expr_ty(e)
            }
            Expression::ComputedMemberExpression(_) => self.member_expr_ty(e),
            Expression::CallExpression(call) => self.call_ty(call),
            Expression::NewExpression(_) => ExprTy::Known(Ty::Unknown),
            Expression::SequenceExpression(_) => ExprTy::Known(Ty::Unknown),
            _ => ExprTy::Known(Ty::Unknown),
        }
    }

    /// The type an expression can already prove, reading slot EVIDENCE only.
    ///
    /// `ExprTy::known()` ignores slots, which made `return (a || b || c)` —
    /// with every local holding bold Bool evidence — still read as ⊥: by the
    /// time the return is visited, the declarations' evidence is already on
    /// the slots. This NEVER creates an edge or flows anything back; it is a
    /// read-only lookup, so the one-directional discipline is preserved
    /// (§11.10). `CallRet` stays unknown here: the callee is solved later and
    /// flows take care of it.
    pub(in crate::infer) fn eager_known(&self, e: &ExprTy) -> Option<Ty> {
        match e {
            ExprTy::Known(t) | ExprTy::Approx(t) => Some(t.clone()),
            ExprTy::Slot(s) => {
                // Approximation-marked slots (projection/global fallback on a
                // non-root path — measured: `billRow.sms` got the ORDER-level
                // `sms` object from the global field-name table although the
                // billRow is an ES row) never feed expression-level typing:
                // at solve() they yield on conflict, and honoring that here
                // too keeps the eager read from fabricating one.
                if self.slots[*s].approx {
                    return None;
                }
                let mut ty = Ty::Unknown;
                for ev in &self.slots[*s].evidence {
                    ty = typing::join(&ty, ev);
                }
                match ty {
                    // Disagreeing evidence is SOLVE's business, with its
                    // approximation-yields rule; fabricating a Known(Conflict)
                    // here bypassed it.
                    Ty::Unknown | Ty::Conflict(_) => None,
                    t => Some(t),
                }
            }
            ExprTy::CallRet(_) => None,
        }
    }

    pub(in crate::infer) fn binary_ty(
        &mut self,
        op: BinaryOperator,
        left: &Expression<'_>,
        right: &Expression<'_>,
    ) -> ExprTy {
        use BinaryOperator::*;
        let comparisons = matches!(
            op,
            Equality
                | Inequality
                | StrictEquality
                | StrictInequality
                | LessThan
                | LessEqualThan
                | GreaterThan
                | GreaterEqualThan
                | In
                | Instanceof
        );
        if comparisons {
            return ExprTy::Known(Ty::Bool);
        }
        let l = self.expr_ty(left);
        let r = self.expr_ty(right);
        // Slot-derived evidence counts here (`return a + b` with both locals
        // typed at declaration): eager_known reads it without edges.
        match op {
            Addition => match (self.eager_known(&l), self.eager_known(&r)) {
                (Some(Ty::Str), _) | (_, Some(Ty::Str)) => ExprTy::Known(Ty::Str),
                (Some(Ty::I64), Some(Ty::I64)) => ExprTy::Known(Ty::I64),
                (Some(a), Some(b)) if a.is_numeric() && b.is_numeric() => ExprTy::Known(Ty::F64),
                _ => ExprTy::Known(Ty::Unknown),
            },
            // N4: integer ops keep i64; `/` is always f64. And per ECMA these
            // operators apply ToNumber to both sides, so the RESULT is always
            // a Number whatever the operands are (`date - date` is ms, even
            // `"x" - 1` is NaN-of-Number). Only `+` carries the concat
            // ambiguity and stays evidence-driven. This is what types
            // `Math.floor((tomorrow - now) / 1000)` without knowing the Dates.
            Subtraction | Multiplication | Remainder => {
                match (self.eager_known(&l), self.eager_known(&r)) {
                    (Some(Ty::I64), Some(Ty::I64)) => ExprTy::Known(Ty::I64),
                    (Some(a), Some(b)) if a.is_numeric() && b.is_numeric() => {
                        ExprTy::Known(Ty::F64)
                    }
                    _ => ExprTy::Known(Ty::I64),
                }
            }
            Division => ExprTy::Known(Ty::F64),
            _ => ExprTy::Known(Ty::Unknown),
        }
    }
}
