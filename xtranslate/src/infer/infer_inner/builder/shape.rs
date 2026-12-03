//! Shape sources: schema responses, object/array literals, iteration bindings, member reads. Pure move out of `infer.rs` (Q1a-3); behaviour frozen.

use super::super::*;

impl<'a> Builder<'a> {
    /// `const resp = await graphql(`query { q: orders(...) }`)`: response root
    /// fields are typed by the SCHEMA — the query text is the contract and a
    /// hand-written JSDoc for them would drift from it. Only statically-known
    /// roots: an interpolated selection set stops the descent.
    pub(in crate::infer) fn inject_schema_response(&mut self, root: &str, init: &Expression<'_>) {
        let mut injects: Vec<(String, Ty)> = Vec::new();
        {
            let Some(schema) = self.schema.as_ref() else {
                return;
            };
            if !schema.is_ready() {
                return;
            }
            let Some(text) = graphql_query_text(init) else {
                return;
            };
            let Some((kind, fields)) = schema::query_root_fields(&text) else {
                return;
            };
            for (alias, field) in fields {
                if let Some(ty) = schema.root_field_ty(kind, &field) {
                    injects.push((format!("{root}.{alias}"), ty));
                }
            }
        }
        for (path, ty) in injects {
            let s = self.slot_for(&path);
            self.add_evidence(s, ty);
            self.stats.schema_evidence += 1;
        }
    }

    /// An object literal's property value IS the field's value, so the field
    /// is typed from it. Scalar properties (`{a: 1}`) already carry shape-probe
    /// evidence, but a *variable* (`{a: total}`) had no edge at all: the field
    /// stayed ⊥ although the variable was typed. Nested object literals are
    /// left to the shape probe (it folds them recursively); computed keys and
    /// spreads say nothing about a field.
    ///
    /// The edge is ONE-WAY (value → field). An equality edge let the field's
    /// other evidence flow back into the value: measured 59 parameters turned
    /// `String` into `Option<String>` because some *other* write of the same
    /// field name was optional. A field receives the value; it does not
    /// redefine it.
    pub(in crate::infer) fn bind_literal_fields(
        &mut self,
        target: &str,
        obj: &ObjectExpression<'_>,
    ) {
        for prop in &obj.properties {
            let ObjectPropertyKind::ObjectProperty(p) = prop else {
                continue;
            };
            if matches!(&p.value, Expression::ObjectExpression(_)) {
                continue;
            }
            let Some(key) = shape::object_key(p) else {
                continue;
            };
            let slot = self.slot_for(&format!("{target}.{key}"));
            match self.expr_ty(&p.value) {
                ExprTy::Known(t) => self.add_evidence(slot, t),
                ExprTy::Approx(t) => {
                    self.add_evidence_approx(slot, t);
                    self.slots[slot].mark_approx();
                }
                ExprTy::Slot(var) => self.flows.push((slot, var)),
                ExprTy::CallRet(src) => self.flows.push((slot, src)),
            }
        }
    }

    /// Mark the bindings of a for-of / for-in head with their origin. Existing
    /// slots only: creating one here would add an untyped slot for an unused
    /// binding, and a destructured binding gets its slot from its first use.
    pub(in crate::infer) fn tag_iteration_bindings(
        &mut self,
        d: &VariableDeclaration<'_>,
        origin: &str,
    ) {
        for decl in &d.declarations {
            let mut names = Vec::new();
            collect_binding_names(&decl.id, &mut names);
            for name in names {
                if let Some(slot) = self.get_local(&name) {
                    if self.slots[slot].source.is_empty() {
                        self.slots[slot].source = origin.to_string();
                    }
                }
            }
        }
    }

    /// P4: pair each iteration binding with its CONTAINER slot, when both
    /// slots already exist. The container is the element source: after the
    /// solve, an `Array(elem)` container types the binding `elem` and a
    /// for-in container types it `Str` (for-in yields string keys). Existing
    /// slots only — the binding from an earlier use, the container from the
    /// shape scan's chain registration. A call-result container
    /// (`Object.keys(o)`) has no slot here and is skipped.
    pub(in crate::infer) fn record_iter_bindings(
        &mut self,
        d: &VariableDeclaration<'_>,
        right: &Expression<'_>,
        for_in: bool,
    ) {
        // The container must be an own-root member chain (`xs`, `order.a.b`).
        let Some((root, segs)) = shape::member_chain(right) else {
            return;
        };
        let container_path = shape::path_of(&root, &segs);
        let Some(&container) = self.path_slots.get(&container_path) else {
            return;
        };
        if self.get_local(&root).is_none() {
            return;
        }
        for decl in &d.declarations {
            let mut names = Vec::new();
            collect_binding_names(&decl.id, &mut names);
            for name in names {
                if let Some(binding) = self.get_local(&name) {
                    self.iter_bindings.push((binding, container, for_in));
                }
            }
        }
    }

    /// Access chains: `x.a.b` / `x["a"]` rooted at a param or local of the
    /// current fn resolves to that path's slot (stage C struct member).
    pub(in crate::infer) fn member_expr_ty(&mut self, e: &Expression<'_>) -> ExprTy {
        let Some((root, segs)) = shape::member_chain(e) else {
            return ExprTy::Known(Ty::Unknown);
        };
        if self.get_local(&root).is_none() {
            // root is a global/import alias — not this fn's shape.
            return ExprTy::Known(Ty::Unknown);
        }
        let p = shape::path_of(&root, &segs);
        let s = self.slot_for(&p);
        ExprTy::Slot(s)
    }
}
