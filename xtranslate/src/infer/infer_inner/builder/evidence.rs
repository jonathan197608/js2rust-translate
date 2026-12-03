//! Evidence intake: literal/JSDoc evidence, `constrain` edges and usage notes. Pure move out of `infer.rs` (Q1a-3); behaviour frozen.

use super::super::*;

impl<'a> Builder<'a> {
    pub(in crate::infer) fn add_evidence(&mut self, slot: usize, ty: Ty) {
        self.push_ev(slot, ty, false);
    }

    /// Approximate evidence: types the slot only when it would not conflict
    /// with real evidence. Kept per-evidence so a guess riding on a guessed
    /// root (`const r = await hostCall(); r.f`) cannot accuse the corpus while
    /// the same slot's real evidence still holds.
    pub(in crate::infer) fn add_evidence_approx(&mut self, slot: usize, ty: Ty) {
        self.push_ev(slot, ty, true);
    }

    pub(in crate::infer) fn push_ev(&mut self, slot: usize, ty: Ty, approx: bool) {
        if matches!(ty, Ty::Unknown) {
            return;
        }
        // R39 (2026-12-01): a null/undefined literal says the value CAN be
        // absent — never what it is when present. Joining it as a type made a
        // slot whose only evidence was `x === null` solve to `null` (10 slots:
        // 1 parameter, 2 returns, 7 `Promise<null>`), which no corpus author
        // can write in a JSDoc. Raise the nullability flag instead: a concrete
        // type pairs with it into `Option<T>` in the nullable wrap, and a
        // null-only slot stays ⊥ so R37's default or the entry contract
        // decides it.
        if matches!(ty, Ty::Null | Ty::Undefined) {
            self.slots[slot].nullable = true;
            return;
        }
        let s = &mut self.slots[slot];
        let slot_approx = s.approx;
        while s.approx_ev.len() < s.evidence.len() {
            s.approx_ev.push(slot_approx);
        }
        s.evidence.push(ty);
        s.approx_ev.push(approx || slot_approx);
        self.stats.evidence += 1;
    }

    /// ⑥ Fallback bookkeeping: the value is *consumed* somewhere that says
    /// nothing about its type (extern call argument, template interpolation).
    /// Passing it along (`return x`, `y = x`, corpus-call argument) is not a
    /// use — the equality edge already carries whatever type the other side
    /// has, and a pure through-pass must stay ⊥ (boundary A).
    pub(in crate::infer) fn note_use(&mut self, e: &Expression<'_>) {
        let Some((root, segs)) = shape::member_chain(e) else {
            return;
        };
        if self.get_local(&root).is_none() {
            return;
        }
        // `x[i]` is an index read — counted separately (boundary B).
        if segs
            .iter()
            .any(|s| matches!(s, shape::Seg::IndexNum | shape::Seg::IndexDyn))
        {
            return;
        }
        if let Some(shape::Seg::Field(f)) = segs.last() {
            if shape::is_builtin_prop(f) {
                return;
            }
        }
        let p = shape::path_of(&root, &segs);
        let s = self.slot_for(&p);
        self.slots[s].uses += 1;
    }

    pub(in crate::infer) fn constrain(&mut self, slot: usize, src: ExprTy) {
        match src {
            ExprTy::Known(t) => self.add_evidence(slot, t),
            // Projection approximation: contributes a type, but marks the slot
            // so the value is never used as evidence of a corpus defect.
            ExprTy::Approx(t) => {
                self.add_evidence_approx(slot, t);
                self.slots[slot].mark_approx();
            }
            // Same value flowing between locals/params — a real equality.
            ExprTy::Slot(other) => {
                if other != slot {
                    self.eqs.push((slot, other));
                    self.stats.eqs += 1;
                }
            }
            // A call result is a SOURCE only: its type flows into the consumer
            // and never back. Otherwise a consumer that later holds an object
            // retypes the callee's signature (measured: one route local named
            // `saveResult` retyped two dozen functions' returns).
            ExprTy::CallRet(src) => {
                if src != slot {
                    self.flows.push((slot, src));
                }
            }
        }
    }

    /// `Object.keys/values/entries(x)` all start with ToObject(x): the
    /// argument IS an object, whatever its exact shape. Without this, a map
    /// walked by `Object.entries` was typed by the ⑥ fallback as a String —
    /// the map VALUE's type leaking onto the map itself (measured on
    /// `orderData["附件"]`, a `{name: path}` map).
    pub(in crate::infer) fn note_object_argument(&mut self, call: &CallExpression<'_>) {
        let Some(arg) = call.arguments.first().and_then(|a| a.as_expression()) else {
            return;
        };
        let Some((root, segs)) = shape::member_chain(arg) else {
            return;
        };
        if self.get_local(&root).is_none() {
            return;
        }
        let p = shape::path_of(&root, &segs);
        let slot = self.slot_for(&p);
        self.add_evidence(slot, Ty::AnyObj);
    }
}
