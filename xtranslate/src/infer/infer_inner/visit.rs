//! The AST walker that turns one top-level function body into slot/evidence
//! edges. Pure move out of `infer.rs` (Q1a-4); behaviour frozen.

use super::*;

impl<'a, 'b> Visit<'b> for Builder<'a> {
    // Never descend into nested functions: their locals are not ours.
    fn visit_function(&mut self, _it: &Function<'b>, _flags: oxc::syntax::scope::ScopeFlags) {}
    fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'b>) {}

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'b>) {
        if let Some(name) = it.id.get_identifier_name() {
            let slot = self.local_or_new(name.as_str());
            if let Some(init) = &it.init {
                // First declaration wins: a later `x = …` (split declaration,
                // `let x; … x = await graphql(...)`) must not overwrite the
                // origin the draft pipeline reads.
                if self.slots[slot].source.is_empty() {
                    self.slots[slot].source = rhs_source(init);
                }
                self.inject_schema_response(name.as_str(), init);
                // A literal feeding a named value adopts that value's struct
                // name (the shape probe already folded its fields in).
                let ty = match init {
                    Expression::ObjectExpression(_) => {
                        ExprTy::Known(Ty::Obj(self.struct_name(name.as_str())))
                    }
                    Expression::ArrayExpression(_) => {
                        ExprTy::Known(Ty::Array(Box::new(Ty::Unknown)))
                    }
                    _ => self.expr_ty(init),
                };
                // A PLACEHOLDER initializer (`let remark = ""`, `let acc = {}`,
                // `let n = 0`, `= []`, `= null`) is a starting value, not a
                // type commitment: `let remark = ""` followed by
                // `remark = {…}` must type as the object, not as a
                // String|Obj variant.
                let ty = if is_placeholder_init(init) {
                    match ty {
                        ExprTy::Known(t) => ExprTy::Approx(t),
                        other => other,
                    }
                } else {
                    ty
                };
                self.constrain(slot, ty);
                // The literal's property values feed the member slots.
                if let Expression::ObjectExpression(obj) = init {
                    self.bind_literal_fields(name.as_str(), obj);
                }
            }
        }
        oxc::ast_visit::walk::walk_variable_declarator(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'b>) {
        match &it.left {
            AssignmentTarget::AssignmentTargetIdentifier(id) => {
                let slot = self.local_or_new(id.name.as_str());
                if self.slots[slot].source.is_empty() {
                    self.slots[slot].source = rhs_source(&it.right);
                }
                let ty = match &it.right {
                    Expression::ObjectExpression(_) => {
                        ExprTy::Known(Ty::Obj(self.struct_name(id.name.as_str())))
                    }
                    Expression::ArrayExpression(_) => {
                        ExprTy::Known(Ty::Array(Box::new(Ty::Unknown)))
                    }
                    _ => self.expr_ty(&it.right),
                };
                self.constrain(slot, ty);
                if let Expression::ObjectExpression(obj) = &it.right {
                    self.bind_literal_fields(id.name.as_str(), obj);
                }
            }
            other => {
                // `x.f = …` / `x["f"] = …` constrain the member path slot.
                if let Some((root, segs)) = crate::infer::shape::target_member_chain(other) {
                    if self.get_local(&root).is_some() {
                        let p = crate::infer::shape::path_of(&root, &segs);
                        let slot = self.slot_for(&p);
                        let ty = self.expr_ty(&it.right);
                        self.constrain(slot, ty);
                    }
                }
            }
        }
        oxc::ast_visit::walk::walk_assignment_expression(self, it);
    }

    /// `for (const x of xs)` / `for (const k in obj)` — the binding's value is
    /// the iterated element, not an initialiser, so `visit_variable_declarator`
    /// leaves its source empty and the diagnostics called it "no assignment
    /// source". Record the origin instead: the fix for a ⊥ root is then the
    /// CONTAINER's type, not a missing assignment. Tagging happens after the
    /// walk so the declarator has created the slot; only existing slots are
    /// tagged (a destructured binding keeps its empty source until something
    /// else names it).
    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'b>) {
        oxc::ast_visit::walk::walk_for_of_statement(self, it);
        let ForStatementLeft::VariableDeclaration(d) = &it.left else {
            return;
        };
        self.tag_iteration_bindings(d, "for-of");
        self.record_iter_bindings(d, &it.right, false);
    }

    fn visit_for_in_statement(&mut self, it: &ForInStatement<'b>) {
        oxc::ast_visit::walk::walk_for_in_statement(self, it);
        let ForStatementLeft::VariableDeclaration(d) = &it.left else {
            return;
        };
        self.tag_iteration_bindings(d, "for-in");
        self.record_iter_bindings(d, &it.right, true);
    }

    fn visit_update_expression(&mut self, it: &UpdateExpression<'b>) {
        // `x++` / `x.f++` are numeric counters.
        match &it.argument {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => {
                let slot = self.local_or_new(id.name.as_str());
                self.add_evidence(slot, Ty::I64);
            }
            other => {
                if let Some((root, segs)) = crate::infer::shape::simple_target_chain(other) {
                    if self.get_local(&root).is_some() {
                        let p = crate::infer::shape::path_of(&root, &segs);
                        let slot = self.slot_for(&p);
                        self.add_evidence(slot, Ty::I64);
                    }
                }
            }
        }
        oxc::ast_visit::walk::walk_update_expression(self, it);
    }

    fn visit_return_statement(&mut self, it: &ReturnStatement<'b>) {
        self.saw_return = true;
        if let Some(ret) = self.ret_slot {
            match &it.argument {
                Some(Expression::ObjectExpression(obj)) => {
                    let ty = ExprTy::Known(Ty::Obj(self.struct_name("ret")));
                    self.constrain(ret, ty);
                    // `return {k: v}` -- each property value types `ret.k`.
                    self.bind_literal_fields("ret", obj);
                }
                Some(Expression::ArrayExpression(_)) => {
                    let ty = ExprTy::Known(Ty::Array(Box::new(Ty::Unknown)));
                    self.constrain(ret, ty);
                }
                Some(arg) => {
                    // P0: the ret slot records where its value came from,
                    // first arm wins — a multi-arm body has several, and any
                    // one of them is a more honest cause than "no source".
                    // The M2 roots report re-attributes boundary fns to the
                    // real producer (host:golang, JSON.parse, corpus fn…).
                    if self.slots[ret].source.is_empty() {
                        self.slots[ret].source = rhs_source(arg);
                    }
                    // `return await graphql(`…`)` — the ret root takes its
                    // fields from the schema like a local `resp` would.
                    self.inject_schema_response("ret", arg);
                    // `cond ? a : b` — BOTH branches are possible return values,
                    // so constrain with each. expr_ty's ConditionalExpression
                    // arm joins only two KNOWN types; with one branch being a
                    // plain variable it dropped to ⊥ and lost the other arm
                    // (measured: `isNaN(num) ? 0 : num` stayed undetermined
                    // although `num` is a typed local).
                    let conditional = match arg {
                        Expression::ParenthesizedExpression(p) => match &p.expression {
                            Expression::ConditionalExpression(c) => Some(c),
                            _ => None,
                        },
                        Expression::ConditionalExpression(c) => Some(c),
                        _ => None,
                    };
                    if let Some(c) = conditional {
                        let cons = self.expr_ty(&c.consequent);
                        self.constrain(ret, cons);
                        let alt = self.expr_ty(&c.alternate);
                        self.constrain(ret, alt);
                        oxc::ast_visit::walk::walk_return_statement(self, it);
                        return;
                    }
                    let ty = self.expr_ty(arg);
                    self.constrain(ret, ty);
                }
                None => self.add_evidence(ret, Ty::Void),
            }
        }
        oxc::ast_visit::walk::walk_return_statement(self, it);
    }

    /// ⑥ Fallback bookkeeping — an argument handed to a function OUTSIDE the
    /// corpus is consumed but carries no type information. Arguments to corpus
    /// functions go through directional propagation instead (not a use).
    fn visit_call_expression(&mut self, it: &CallExpression<'b>) {
        if self.resolve_callee(&it.callee).is_none() {
            for arg in &it.arguments {
                if let Some(e) = arg.as_expression() {
                    self.note_use(e);
                }
            }
        }
        oxc::ast_visit::walk::walk_call_expression(self, it);
    }

    /// `${x}` — interpolation stringifies its operand, so the value is
    /// *consumed* (a use, for the ticket's gap diagnosis) without adding any
    /// type evidence: structural evidence still wins, and R30's weak-string
    /// default covers an otherwise ⊥ slot at the end of the pipeline.
    fn visit_template_literal(&mut self, it: &TemplateLiteral<'b>) {
        for e in &it.expressions {
            self.note_use(e);
        }
        oxc::ast_visit::walk::walk_template_literal(self, it);
    }

    /// R42 (Q2 gap 8): record every `throw` site per function with its
    /// syntactic form, mapped to the JsError variant family the emitter will
    /// switch on (business / business_err / rethrow / host / other). The
    /// infer side only DECIDES throwability + the site census; it never
    /// retypes anything — evidence flow is untouched.
    fn visit_throw_statement(&mut self, it: &ThrowStatement<'b>) {
        let form = match &it.argument {
            // `throw "…"` / `throw \`…\`` — the corpus's dominant business
            // rejection (hand-written prose).
            Expression::StringLiteral(_) | Expression::TemplateLiteral(_) => "business",
            // `throw new Error(...)` — still prose, but the Error shape rides.
            Expression::NewExpression(_) => "business_err",
            // `throw e` — pass-through of whatever `e` is.
            Expression::Identifier(_) => "rethrow",
            // `throw resp.errmsg` — a host-response field blames the host.
            Expression::StaticMemberExpression(_) => "host",
            _ => "other",
        };
        self.throw_forms.push(form.to_string());
        oxc::ast_visit::walk::walk_throw_statement(self, it);
    }

    // Calls inside expressions are handled by `expr_ty` during constraint
    // generation; nothing extra to do here.
}
