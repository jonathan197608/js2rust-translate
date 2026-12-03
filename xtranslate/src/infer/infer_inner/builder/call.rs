//! Call typing: callee resolution and the `call_ty` result/callback/transport rules. Pure move out of `infer.rs` (Q1a-3); behaviour frozen.

use super::super::*;

impl<'a> Builder<'a> {
    pub(in crate::infer) fn call_ty(&mut self, call: &CallExpression<'_>) -> ExprTy {
        if let Some(unique) = self.resolve_callee(&call.callee) {
            if self.combinators.contains(&unique) {
                // Result depends on the callback's return; stay ⊥ rather than
                // merging unrelated call sites into one type class.
                return ExprTy::Known(Ty::Unknown);
            }
            if self.dynamic.contains(&unique) {
                // D7 boundary. Two shapes, decided by what the function
                // itself can prove:
                //
                // SCALAR returns (`newID` -> `new_id`): a scalar's type does
                // not depend on which file made the call, so the function's
                // own evidence (JSDoc etc.) is the answer — flow it one way
                // via CallRet. Giving the caller the FILE projection here was
                // a measured bug: `save(newId, …)` reported the argument as
                // `Obj(Route183)` although `newID()` returns a String.
                //
                // STRUCTURE returns (`load`, `golang`, …): the field set
                // follows the caller's own query/command, so the call site's
                // projection root types it. That stays an approximation —
                // flagged `approx` so it never lands in the defect list.
                let info = self.fn_index.get(&unique).cloned();
                if let Some(info) = &info {
                    let evs = &self.slots[info.ret].evidence;
                    if !evs.is_empty() && evs.iter().all(|t| t.is_scalar()) {
                        return ExprTy::CallRet(info.ret);
                    }
                }
                return ExprTy::Approx(match &self.proj_root {
                    Some(root) => Ty::Obj(root.clone()),
                    None => Ty::Unknown,
                });
            }
            let info = self.fn_index.get(&unique).cloned();
            if let Some(info) = info {
                let site = format!("{}:{}", self.cur_file, self.lines.line_of(call.span.start));
                for (i, arg) in call.arguments.iter().enumerate() {
                    let Some(expr) = arg.as_expression() else {
                        continue;
                    };
                    // One argument feeds one position. A destructured position
                    // binds several names: the argument is the whole object and
                    // must not be pushed into any single field slot.
                    let at_pos: Vec<usize> = info
                        .params
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| info.param_pos.get(*j) == Some(&i))
                        .map(|(_, &s)| s)
                        .collect();
                    if at_pos.len() != 1 {
                        continue;
                    }
                    let param_slot = at_pos[0];
                    let ty = self.expr_ty(expr);
                    // DIRECTIONAL propagation: an argument never unifies with
                    // its parameter. Different call sites may pass different
                    // types to the same shared JS function — that is a corpus
                    // defect (the business allows no variants), reported with
                    // its call sites, never silently merged or specialized.
                    let cand = match ty {
                        ExprTy::Known(t) => ArgTy::Known(t),
                        ExprTy::Approx(t) => ArgTy::Approx(t),
                        ExprTy::Slot(s) | ExprTy::CallRet(s) => ArgTy::Slot(s),
                    };
                    self.param_args.push((param_slot, cand, site.clone()));
                }
                return ExprTy::CallRet(info.ret);
            }
        }
        // Builtins with a well-known shape.
        let name = self.callee_name(&call.callee);
        match name.as_str() {
            "String" => ExprTy::Known(Ty::Str),
            "Number" | "parseFloat" | "parseInt" => ExprTy::Known(Ty::F64),
            "Boolean" => ExprTy::Known(Ty::Bool),
            "Math.floor" | "Math.ceil" | "Math.round" | "Math.trunc" | "Math.abs" => {
                // Integer-preserving when the argument is i64.
                match call.arguments.first().and_then(|a| a.as_expression()) {
                    Some(arg) => match self.expr_ty(arg).known().cloned() {
                        Some(Ty::I64) => ExprTy::Known(Ty::I64),
                        Some(t) if t.is_numeric() => ExprTy::Known(Ty::F64),
                        _ => ExprTy::Known(Ty::Unknown),
                    },
                    None => ExprTy::Known(Ty::Unknown),
                }
            }
            "Math.max" | "Math.min" => {
                let mut ty = Ty::I64;
                let mut any_f64 = false;
                for arg in &call.arguments {
                    let Some(expr) = arg.as_expression() else {
                        continue;
                    };
                    match self.expr_ty(expr).known().cloned() {
                        Some(Ty::I64) => {}
                        Some(Ty::F64) => any_f64 = true,
                        _ => return ExprTy::Known(Ty::Unknown),
                    }
                }
                if any_f64 {
                    ty = Ty::F64;
                }
                ExprTy::Known(ty)
            }
            "Object.keys" | "Object.values" => {
                self.note_object_argument(call);
                ExprTy::Known(Ty::Array(Box::new(Ty::Str)))
            }
            "Object.entries" => {
                self.note_object_argument(call);
                ExprTy::Known(Ty::Array(Box::new(Ty::Array(Box::new(Ty::Str)))))
            }
            // JSON.stringify serializes to a STRING. Grouping it with
            // Object.keys made every `newRoute(1, JSON.stringify(x))` call
            // site pass a `Vec<String>` — 15 phantom defects.
            "JSON.stringify" => ExprTy::Known(Ty::Str),
            "Array.isArray" | "Number.isInteger" | "Number.isNaN" | "isNaN" => {
                ExprTy::Known(Ty::Bool)
            }
            // R43: `JSON.parse` returns an OBJECT, not an opaque ⊥. The JSDoc
            // reading is `{Object}` — "some object" — and its fields are
            // discovered by the access chain like any other struct. Keeping it
            // dynamic made every payload-parsing wrapper a D7 boundary that
            // had to be typed by a projection guess at each call site.
            "JSON.parse" => ExprTy::Known(Ty::AnyObj),
            // `Math.sign` answers -1/0/1 — integer regardless of argument
            // (the argument-sensitive arms above own floor/ceil/round/…).
            // `Math.random` is always fractional.
            "Math.sign" => ExprTy::Known(Ty::I64),
            "Math.random" => ExprTy::Known(Ty::F64),
            // Receiver-agnostic method predicates: `callee_name` renders a
            // method call as `<receiver>.<method>` (`attrList.some`, `a
            // .includes` …), so matching the bare name never fired. All
            // these methods return a strict boolean on every receiver type
            // that has them (array or string or Map/Set), and the module
            // builtins above (JSON./Math./Object.) own none of the names.
            n => match n.rsplit('.').next().unwrap_or(n) {
                "some" | "every" | "includes" | "startsWith" | "endsWith" | "has"
                | "hasOwnProperty" => ExprTy::Known(Ty::Bool),
                _ => ExprTy::Known(Ty::Unknown),
            },
        }
    }

    /// Resolve a callee to a corpus function's unique name.
    pub(in crate::infer) fn resolve_callee(&self, callee: &Expression<'_>) -> Option<String> {
        resolve_callee_in(self.st, &self.imports, &self.local_fns, callee)
    }

    pub(in crate::infer) fn callee_name(&self, callee: &Expression<'_>) -> String {
        callee_display(callee)
    }

    // ---- expression typing ------------------------------------------------
}
