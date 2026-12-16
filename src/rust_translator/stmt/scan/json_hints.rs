// JSON-shape body-hint scans (install entry, eval/date/alias/future/sort/vec/null roots, json var/index/member/slot/map/arr). Moved verbatim from scan.rs.
use super::super::*;
use super::*;
use oxc::ast::ast::Statement;

/// Install every body pre-scan hint into `ctx`.
///
/// ONE definition on purpose: the entry path, the P5a helper path and the
/// hoisted nested-fn path (`nested_fn::emit_one`) must all see the same
/// hints, or the same JS shape translates differently depending on which
/// tier picks it up. That divergence was real: a `let xs = []` declared
/// inside a NESTED function never got its JsonVec promotion, so
/// `routes/10.js`, `routes/11.js` and `func/create_intenorder.js` died on
/// `push_arg_type` while the identical shape at entry level translated.
///
/// `extend` (not replace) so nested scopes add to the enclosing scan.
/// `owner` (P3-3c-2) is the body's artifact-side owner name (the entry/
/// helper/nested tier's own unique name; `""` when unknown) — it keys the
/// per-site transport hints and becomes `ctx.owner_fn` for the body's
/// translation (the decl paths resolve transport R evidence through it).
pub(crate) fn install_body_hints<'a>(
    ctx: &RouteCtx<'a>,
    params: Option<&'a oxc::ast::ast::FormalParameters<'a>>,
    stmts: &'a [Statement<'a>],
    nested_wbs: &std::collections::HashMap<String, super::WbEntry>,
    owner: &str,
) {
    // P3-3c-2: the current body's owner — set BEFORE any scan consults it.
    // emit_one saves/restores around its bodies; the entry and helper
    // tiers set it exactly once for their own ctx.
    *ctx.owner_fn.borrow_mut() = owner.to_string();
    ctx.json_vec_hints
        .borrow_mut()
        .extend(scan_json_vec_hints(stmts));
    // Unique rust spellings: same single-definition contract as every other
    // hint — entry, helper and hoisted nested-fn bodies all install here.
    // A JS name already mapped keeps its spelling (extend semantics: first
    // write wins, nested re-declaration stays consistent). Signature params
    // (including destructured route-entry params) join the table so a body
    // declaration colliding with a param name gets the suffix.
    {
        let mut sp = ctx.rust_spelling.borrow_mut();
        for (js, rust) in scan_rust_spelling(params, stmts) {
            sp.entry(js).or_insert(rust);
        }
    }
    ctx.null_arr_hints
        .borrow_mut()
        .extend(scan_null_arr_hints(stmts));
    // B5d pass 8 borrow/use analysis (for-of move safety + dead-after
    // reference table) — same single-definition contract as the hints
    // above: entry, helper and hoisted nested-fn bodies all install
    // here, so every tier sees the same answer for the same JS shape.
    ctx.for_of_consume
        .borrow_mut()
        .extend(super::borrow_use::scan_for_of_consume(stmts));
    for (name, spans) in super::borrow_use::scan_ident_ref_spans(stmts) {
        ctx.ident_ref_spans
            .borrow_mut()
            .entry(name)
            .or_default()
            .extend(spans);
    }
    ctx.num_var_hints
        .borrow_mut()
        .extend(scan_num_var_hints(stmts));
    ctx.json_var_hints
        .borrow_mut()
        .extend(scan_json_var_hints(stmts));
    // P3-3b/P3-3c-2: boundary-row targets — must be installed so the decl
    // paths can OVERRULE the json_var demotion (an `x = await <anything>`
    // also joins json_var_hints; a boundary row's answer is Option<S_..>,
    // not a Value). Transport rows key (owner, var) — the S-row name map
    // keeps its exact P3-3b shape.
    {
        let scan = scan_boundary_var_hints(stmts, owner);
        for (name, struct_name) in scan.name_hits {
            ctx.boundary_var_hints
                .borrow_mut()
                .entry(name)
                .or_insert(struct_name);
        }
        ctx.transport_var_hints
            .borrow_mut()
            .extend(scan.transport_vars);
        ctx.transport_call_sites
            .borrow_mut()
            .extend(scan.transport_sites);
        ctx.transport_discarded
            .borrow_mut()
            .extend(scan.transport_discarded);
        ctx.transport_payload_hints
            .borrow_mut()
            .extend(scan.transport_payloads);
        ctx.payload_completions
            .borrow_mut()
            .extend(scan.payload_completions);
    }
    ctx.str_var_hints
        .borrow_mut()
        .extend(scan_str_var_hints(stmts));
    ctx.json_index_hints
        .borrow_mut()
        .extend(scan_json_index_hints(stmts));
    ctx.member_write_hints
        .borrow_mut()
        .extend(scan_member_write_hints(stmts));
    ctx.json_arr_hints
        .borrow_mut()
        .extend(scan_json_arr_hints(stmts));
    ctx.json_slot_hints
        .borrow_mut()
        .extend(scan_json_slot_hints(stmts));
    ctx.json_map_hints
        .borrow_mut()
        .extend(scan_json_map_hints(stmts));
    ctx.float_var_hints
        .borrow_mut()
        .extend(scan_float_var_hints(stmts));
    ctx.future_list_hints
        .borrow_mut()
        .extend(scan_future_list_hints(stmts));
    // N23: statement-position `<chain>?.sort(cmp)` roots need `let mut`.
    ctx.json_sort_roots
        .borrow_mut()
        .extend(scan_json_sort_roots(stmts));
    // N29: DIRECT projection-field sort roots — expression-position
    // `<root>.<field>.sort(cmp)` where <field> is a STRUCT-LIST projection
    // field. The sort lowering writes the sorted Vec back into the field
    // (JS in-place semantics), so the root binding must emit `let mut` even
    // for a JS `const` (routes/11 `order.accept_complete_values?.sort(..)`).
    ctx.json_sort_roots
        .borrow_mut()
        .extend(scan_proj_sort_roots(stmts, ctx));
    // N23f: projection-struct aliases whose root is dead after the decl bind
    // an owned JSON deep copy (write-through forEach through the alias).
    ctx.alias_copy_hints
        .borrow_mut()
        .extend(scan_alias_json_copy_hints(stmts));
    // N24: regex exec state machine (`.exec` receivers / targets / g-flagged
    // bindings) — the while-exec lowering and the lastIndex/index member
    // intercepts key off these sets.
    crate::rust_translator::nested_fn::scan_regex_state(stmts, ctx);
    // N25: Date-setter receivers need `let mut` (the lowering reassigns).
    ctx.date_set_roots
        .borrow_mut()
        .extend(scan_date_set_roots(stmts));
    // N28: locals live before an awaited `eval(..)` are restored by the
    // eval lowering — `let mut` even though the JS never reassigns them.
    ctx.eval_mut_hints
        .borrow_mut()
        .extend(scan_eval_mut_roots(stmts));
    // Unused-mut kill: the reassignment-target scan. Every `mut` keyword a
    // decl emitter produces for a JS binding keys off `ctx.js_mut_needed`,
    // whose first term is this set — so entry, helper, nested-fn and lib
    // bodies all install it here (the lib path installs by hand next to its
    // other per-body scans).
    // N24 regex shadow: a g-flagged regex binding lowers to a `String` plus a
    // separate `<name>_li` cursor local — the JS `re.lastIndex = ..` write
    // lands on the cursor, never on the binding, so the scan's member-write
    // root for those names is dropped here (a bare reassignment of a shadowed
    // regex does not exist in the corpus; if one ever appears it fails E0384
    // loudly instead of masking).
    {
        let shadows = ctx.regex_global_locals.borrow().clone();
        let is_shadow = |n: &String| shadows.contains(n);
        ctx.mut_targets.borrow_mut().extend(
            super::mut_targets::scan_mut_targets(params, stmts)
                .into_iter()
                .filter(|n| !is_shadow(n)),
        );
        // Span-keyed write layers: push THIS fn's layer, then record its
        // writes. Decl emitters ask "write after me?" over the stack — the
        // nested-fn path pops+DISCARDS its layer on exit (capture writes are
        // parameterized into the helper and never reach the outer binding)
        // while sibling scopes stay isolated.
        ctx.push_mut_span_layer();
        {
            let (mut writes, decls) = super::mut_targets::scan_mut_binding_layout(params, stmts);
            writes.retain(|name, _| !is_shadow(name));
            let mut layers = ctx.mut_target_spans.borrow_mut();
            let layer = layers
                .last_mut()
                .expect("install pushed the fn layer above");
            for (name, spans) in writes {
                layer.writes.entry(name).or_default().extend(spans);
            }
            for (name, spans) in decls {
                layer.decls.entry(name).or_default().extend(spans);
            }
            for (name, span) in super::mut_targets::scan_iter_write_through_roots_spans(stmts) {
                layer.writes.entry(name).or_default().push(span);
            }
            // N25: a Date-setter call is a REAL write to the receiver binding
            // (the lowering rewrites it in place) — install it into the same
            // write layer so the decl gate answers through the standard window
            // rules instead of a name-level short-circuit that over-mutes a
            // same-named read-only sibling instance.
            for (name, span) in scan_date_set_roots_spans(stmts) {
                layer.writes.entry(name).or_default().push(span);
            }
            // Pair-split per-part writes: `x.<field>.push/unshift(..)` mutates
            // the extracted `<x><suffix>` local in place; the split emitter asks
            // per part through `js_mut_needed_at_field`.
            for (name, field, span) in super::mut_targets::scan_member_vec_part_writes(stmts) {
                layer
                    .part_writes
                    .entry(name)
                    .or_default()
                    .push((field, span));
            }
        }
    }
    // Write-THROUGH iteration roots: ONLY forEach — the callback writes the
    // element through a member chain rooted at the receiver, and the lowering
    // rewrites the call through `gm(&mut <root>, ..)`. A for-of body writing
    // the loop element lowers to an OWNED-CLONE traversal (`for mut elem in
    // recv..clone()`) whose writes land on the element COPY, so the receiver
    // needs no `mut` and must NOT be marked here (fee_item_list,
    // create_order's `for (const feeItemObj of feeItemList)`).
    ctx.mut_targets
        .borrow_mut()
        .extend(super::mut_targets::scan_iter_write_through_roots(stmts));
    // Batch3.5 alias write-through: `const item = list[i]` + member writes —
    // the source slot root needs `let mut` (the write-back assigns into it),
    // and the alias->source pairs ride the ctx for the decl registration and
    // the write emitters. The alias's own member-write spans ARE the source
    // slot's writes (the write-back runs right after each), so they hand
    // over into the source's window.
    {
        let (alias_pairs, source_spans) = super::mut_targets::scan_alias_write_pairs(stmts);
        ctx.alias_write_pairs.borrow_mut().extend(alias_pairs);
        ctx.mut_targets
            .borrow_mut()
            .extend(source_spans.iter().map(|(n, _)| n.clone()));
        let mut layers = ctx.mut_target_spans.borrow_mut();
        if let Some(layer) = layers.last_mut() {
            for (name, span) in source_spans {
                layer.writes.entry(name).or_default().push(span);
            }
        }
        drop(layers);
    }
    // Batch3 write-through: roots the call-site write-back will assign (a
    // JS `preAddXxx(orderData)` whose callee mutates the argument) need
    // `let mut` even though no JS assignment spells into them. Both the
    // name-level set AND the current span layer (the decl gate
    // `js_mut_needed_at` reads the layer) — the call span is the write
    // position, so it lands inside the binding's decl window.
    // N48-2c: the CAPTURE write-back names ride the SPAN layer only — a
    // name-level entry would over-mute every same-named binding (the
    // workbench531 ctx_obj dozen). The span window keeps it exact: only
    // the decl whose window contains the call gets mut.
    {
        let (wb_roots, wb_caps) =
            super::mut_targets::scan_writeback_call_roots(ctx, nested_wbs, stmts);
        ctx.mut_targets
            .borrow_mut()
            .extend(wb_roots.iter().map(|(n, _)| n.clone()));
        let mut layers = ctx.mut_target_spans.borrow_mut();
        if let Some(layer) = layers.last_mut() {
            for (name, span) in wb_roots {
                layer.writes.entry(name).or_default().push(span);
            }
            for (name, span) in wb_caps {
                layer.writes.entry(name).or_default().push(span);
            }
        } else {
            // No layer pushed (probe/test paths): the name-level set above
            // already covers the decl gate's no-layer fallback.
        }
    }
}

/// N28: the awaited-`eval` mut roots — every fn-top-level `let` declarator
/// whose binding may be restored after `await eval(script)`. Only fns whose
/// awaited eval sits at the fn top level get hints; an eval nested in a
/// block fails the restore-assignment compile (E0384) and surfaces at the
/// hard gate instead of silently dropping mutations.
pub(crate) fn scan_eval_mut_roots(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use oxc::ast::ast::{BindingPattern, Expression};
    let mut eval_start = None;
    for s in stmts {
        if let Statement::ExpressionStatement(es) = s {
            if let Expression::AwaitExpression(aw) = &es.expression {
                if let Expression::CallExpression(call) = &aw.argument {
                    if let Expression::Identifier(id) = &call.callee {
                        if id.name.as_str() == "eval" {
                            eval_start = Some(call.span.start);
                        }
                    }
                }
            }
        }
    }
    let Some(eval_start) = eval_start else {
        return Default::default();
    };
    let mut roots = std::collections::HashSet::new();
    for s in stmts {
        if let Statement::VariableDeclaration(vd) = s {
            for d in &vd.declarations {
                if d.span.start < eval_start {
                    if let BindingPattern::BindingIdentifier(id) = &d.id {
                        roots.insert(id.name.to_string());
                    }
                }
            }
        }
    }
    roots
}

/// N25: JS Date SETTER method names — receivers of these member calls are
/// reassigned by the lowering (JS setters mutate the Date in place).
const DATE_SETTERS: &[&str] = &[
    "setFullYear",
    "setMonth",
    "setDate",
    "setHours",
    "setMinutes",
    "setSeconds",
    "setMilliseconds",
];

struct DateSetScan {
    roots: Vec<(String, u32)>,
}

impl<'a> oxc::ast_visit::Visit<'a> for DateSetScan {
    fn visit_statement(&mut self, it: &Statement<'_>) {
        // Skip named nested fns: they are hoisted into value-parameterized
        // helpers, so a capture write inside them (including a Date setter)
        // never lands on THIS scope's binding. Arrow callbacks stay walked
        // (the forEach lowering inlines them).
        if matches!(it, Statement::FunctionDeclaration(_)) {
            return;
        }
        oxc::ast_visit::walk::walk_statement(self, it);
    }

    fn visit_static_member_expression(&mut self, it: &oxc::ast::ast::StaticMemberExpression<'a>) {
        if DATE_SETTERS.contains(&it.property.name.as_str()) {
            if let oxc::ast::ast::Expression::Identifier(id) = &it.object {
                self.roots
                    .push((id.name.as_str().to_string(), it.span.start));
            }
        }
        oxc::ast_visit::walk::walk_static_member_expression(self, it);
    }
}

/// Span-keyed Date-setter writes. Each setter call IS a real write to the
/// receiver binding (the lowering rewrites it in place), so these install
/// straight into the fn's write layer and obey the same decl-window rules as
/// every other write (95.js declares `const operatorTimeAt = ..getTime()` in
/// one block and a Date-object `let operatorTimeAt` + `setDate(1)` in a
/// sibling block — the name-level set over-muted the read-only i64 instance).
pub(crate) fn scan_date_set_roots_spans(stmts: &[Statement<'_>]) -> Vec<(String, u32)> {
    use oxc::ast_visit::Visit;

    let mut scan = DateSetScan { roots: Vec::new() };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.roots
}

pub(crate) fn scan_date_set_roots(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    scan_date_set_roots_spans(stmts)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// N23f: alias locals whose ROOT is never referenced after the alias's own
/// declaration (document order; nested fns and assignment targets count as
/// references — conservative). Such an alias can bind an OWNED JSON deep
/// copy instead of a projection-struct borrow: every downstream read goes
/// through the alias (the root is dead), so a write-through forEach receiver
/// through the alias (`once?.attr_list` in routes/32订单修改) mutates the
/// COPY — observably identical to the JS shared-object semantics because the
/// only reader owns the copy. Without this the write-through would need
/// `&mut` struct-element iteration rooted at a borrowed projection chain.
///
/// Exception: a later `let b = root.other` declaration does NOT block `a` —
/// the two aliases hold DIFFERENT sub-objects (`order.once` vs
/// `order.monthly`), so mutations through `a` are never visible through `b`,
/// and `b`'s own copy is taken before any mutation could matter only if its
/// own qualification holds. A same-path alias (`let b = root.x` after
/// `let a = root.x`) DOES block: mutations through `a` would be visible
/// through `b` in JS but not through independent copies.
pub(in crate::rust_translator::stmt) fn scan_alias_json_copy_hints(
    stmts: &[Statement<'_>],
) -> Vec<String> {
    use oxc::ast_visit::{Visit, walk};

    struct AliasCopyScan {
        /// (decl_start, decl_end, alias name, root name, path key)
        decls: Vec<(u32, u32, String, String, String)>,
        /// (span start, referenced name)
        refs: Vec<(u32, String)>,
        /// names used as a MEMBER-CHAIN RECEIVER (`alias?.field` /
        /// `alias[key]`) — the copy conversion is only OBSERVABLY SAFE and
        /// only USEFUL for object aliases; a scalar alias (a comparison
        /// operand, routes/49 `passAt`) must keep its leaf extraction type.
        member_data_hits: std::collections::HashSet<String>,
        /// names that appear as a METHOD-CALL receiver (`alias.replaceAll(..)`,
        /// routes/47 `bankname`) — a string method, NOT data-member usage.
        method_callee_hits: std::collections::HashSet<String>,
    }
    impl<'a> Visit<'a> for AliasCopyScan {
        fn visit_variable_declarator(&mut self, it: &oxc::ast::ast::VariableDeclarator<'a>) {
            if let (Some(name), Some(init)) = (
                it.id.get_identifier_name().map(|n| n.to_string()),
                it.init.as_ref(),
            ) {
                if let Some((root, links)) =
                    crate::rust_translator::expr::member_chain_root_links(init)
                {
                    let path = crate::rust_translator::expr::chain_path(&links);
                    self.decls
                        .push((it.span.start, it.span.end, name, root, path));
                }
            }
            walk::walk_variable_declarator(self, it);
        }
        fn visit_identifier_reference(&mut self, it: &oxc::ast::ast::IdentifierReference<'a>) {
            self.refs.push((it.span.start, it.name.to_string()));
        }
        // Plain walks never see AssignmentTargetIdentifier (it is not an
        // IdentifierReference) — a later `root.x = ..` must still count as a
        // read-after-decl.
        fn visit_simple_assignment_target(
            &mut self,
            it: &oxc::ast::ast::SimpleAssignmentTarget<'a>,
        ) {
            if let oxc::ast::ast::SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = it {
                self.refs.push((id.span.start, id.name.to_string()));
            }
            walk::walk_simple_assignment_target(self, it);
        }
        fn visit_call_expression(&mut self, it: &oxc::ast::ast::CallExpression<'a>) {
            if let oxc::ast::ast::Expression::StaticMemberExpression(m) = &it.callee {
                if let oxc::ast::ast::Expression::Identifier(obj) = &m.object {
                    self.method_callee_hits.insert(obj.name.to_string());
                }
            }
            walk::walk_call_expression(self, it);
        }
        fn visit_static_member_expression(
            &mut self,
            it: &oxc::ast::ast::StaticMemberExpression<'a>,
        ) {
            if let oxc::ast::ast::Expression::Identifier(obj) = &it.object {
                self.member_data_hits.insert(obj.name.to_string());
            }
            walk::walk_static_member_expression(self, it);
        }
        fn visit_computed_member_expression(
            &mut self,
            it: &oxc::ast::ast::ComputedMemberExpression<'a>,
        ) {
            if let oxc::ast::ast::Expression::Identifier(obj) = &it.object {
                self.member_data_hits.insert(obj.name.to_string());
            }
            walk::walk_computed_member_expression(self, it);
        }
    }
    let mut s = AliasCopyScan {
        decls: Vec::new(),
        refs: Vec::new(),
        member_data_hits: std::collections::HashSet::new(),
        method_callee_hits: std::collections::HashSet::new(),
    };
    for stmt in stmts {
        s.visit_statement(stmt);
    }
    let receiver_usage = &s.member_data_hits - &s.method_callee_hits;
    s.decls
        .iter()
        .filter(|(_decl_start, decl_end, alias, root, path)| {
            // Object aliases only — a scalar alias keeps its leaf type.
            if !receiver_usage.contains(alias) {
                return false;
            }
            !s.refs.iter().any(|(ref_start, name)| {
                if name != root || *ref_start < *decl_end {
                    return false;
                }
                // A reference INSIDE another alias declaration of the same
                // root with a DIFFERENT path is the other alias's own init —
                // not an observable read of this alias's sub-object.
                !s.decls.iter().any(|(ds, de, _a2, r2, p2)| {
                    r2 == root && p2 != path && *ref_start >= *ds && *ref_start < *de
                })
            })
        })
        .map(|(_ds, _de, alias, _root, _path)| alias.clone())
        .collect()
}

/// N12: locals consumed by `await Promise.all(<name>)` — their elements are
/// async-fn futures (`X.push(updatePhoneRealname(..))`), so the binding, the
/// pushes and the `Promise.all` lowering must agree on the boxed-future type.
pub(in crate::rust_translator::stmt) fn scan_future_list_hints(
    stmts: &[Statement<'_>],
) -> Vec<String> {
    use oxc::ast_visit::{Visit, walk};

    struct PromiseAllScan {
        names: Vec<String>,
    }
    impl<'a> Visit<'a> for PromiseAllScan {
        fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
            if let Expression::StaticMemberExpression(m) = &it.callee {
                if let Expression::Identifier(obj) = &m.object {
                    if obj.name.as_str() == "Promise" && m.property.name.as_str() == "all" {
                        if let Some(Expression::Identifier(arg)) =
                            it.arguments.first().and_then(|a| a.as_expression())
                        {
                            self.names.push(arg.name.to_string());
                        }
                    }
                }
            }
            walk::walk_call_expression(self, it);
        }
    }
    let mut s = PromiseAllScan { names: Vec::new() };
    for stmt in stmts {
        s.visit_statement(stmt);
    }
    s.names
}

/// N23: roots of statement-position `<jsonChain>?.sort(cmp)` — the in-place
/// sort borrows the root through the `gm` mut chain, so its decl must emit
/// `let mut` even for a JS `const`.
pub(in crate::rust_translator::stmt) fn scan_json_sort_roots(
    stmts: &[Statement<'_>],
) -> Vec<String> {
    let mut roots = Vec::new();
    for stmt in stmts {
        let Statement::ExpressionStatement(es) = stmt else {
            continue;
        };
        let Expression::ChainExpression(chain) = &es.expression else {
            continue;
        };
        let Some(ChainElement::CallExpression(call)) = Some(&chain.expression) else {
            continue;
        };
        let Expression::StaticMemberExpression(m) = &call.callee else {
            continue;
        };
        if m.property.name.as_str() != "sort" {
            continue;
        }
        if let Some((root, _)) = crate::rust_translator::expr::member_chain_root_links(&m.object) {
            roots.push(root);
        }
    }
    roots
}

/// N29: roots of DIRECT projection-field sorts — `<root>.<field>.sort(cmp)`
/// at ANY expression position where the member chain resolves, inside the
/// projection tree, to a STRUCT-LIST field (is_list with a non-empty element
/// projection). JS sort mutates the receiver in place and the
/// expression-position lowering writes the sorted Vec back into the field
/// (array_ops/sort.rs), so the root must be `let mut`.
///
/// Deliberately narrow, mirroring the sort lowering's write-back gate
/// (`JsValue::direct_field`):
/// - `arr.filter(..).sort(..)` and any call-shaped receiver sorts a FRESH
///   copy (member_chain_root_links returns None) — no mut, no write-back;
/// - `(x.f || []).sort(..)` (routes/92) flows through a logical wrapper —
///   the write-back is off, so no mut either;
/// - a non-projection chain (dynamic JSON, routes/44 `query_gql2_resp.q`)
///   never matches the tree — its sort lowers to a pure clone;
/// - bare-identifier receivers (`dates.sort`, 107/188/190) carry no field
///   links and never qualify.
pub(crate) fn scan_proj_sort_roots<'a>(
    stmts: &'a [Statement<'a>],
    ctx: &RouteCtx<'a>,
) -> Vec<String> {
    use crate::rust_translator::expr::member_chain_root_links;
    use oxc::ast::ast::Expression;
    use oxc::ast_visit::{Visit, walk};

    struct ProjSortRoots<'a, 'b> {
        ctx: &'b RouteCtx<'a>,
        roots: Vec<String>,
    }

    impl<'a, 'b> Visit<'a> for ProjSortRoots<'a, 'b> {
        // visit_call_expression (not visit_expression): an optional-chained
        // `?.sort(..)` call is a ChainElement — oxc routes BOTH a plain
        // `Expression::CallExpression` and a `ChainElement::CallExpression`
        // through this hook, so the scan sees `order.f?.sort(..)`
        // (routes/11) and `order.f.sort(..)` alike.
        fn visit_call_expression(&mut self, it: &oxc::ast::ast::CallExpression<'a>) {
            if it.arguments.len() == 1 {
                if let Expression::StaticMemberExpression(m) = &it.callee {
                    if m.property.name.as_str() == "sort" {
                        if let Some((root, links)) = member_chain_root_links(&m.object) {
                            if proj_struct_list(&links, self.ctx) {
                                self.roots.push(root);
                            }
                        }
                    }
                }
            }
            walk::walk_call_expression(self, it);
        }

        // A named nested fn is hoisted to a standalone helper whose
        // captured bindings arrive as VALUE copies (`args.pop()`) — a sort
        // inside it writes the helper's own copy, never THIS scope's
        // binding. The nested tier installs its own scan over its own body.
        fn visit_statement(&mut self, it: &Statement<'a>) {
            if matches!(it, Statement::FunctionDeclaration(_)) {
                return;
            }
            walk::walk_statement(self, it);
        }
    }

    let mut v = ProjSortRoots {
        ctx,
        roots: Vec::new(),
    };
    for s in stmts {
        v.visit_statement(s);
    }
    v.roots
}

/// Does the member-chain links resolve, inside the projection tree, to a
/// STRUCT-LIST leaf (is_list with a non-empty element projection — the same
/// attach condition the OptList elem-chain uses in projection.rs)?
fn proj_struct_list(links: &[crate::rust_translator::expr::ChainLink], ctx: &RouteCtx) -> bool {
    use crate::rust_translator::expr::ChainLink;
    let Some(tree) = ctx.projection_tree.as_ref() else {
        return false;
    };
    let mut nodes: &[crate::projection::ProjectionNode] = tree;
    let mut last: Option<&crate::projection::ProjectionNode> = None;
    for link in links {
        let ChainLink::Field(f) = link else {
            return false;
        };
        let Some(found) = nodes
            .iter()
            .find(|n| n.graphql_name == *f || n.rust_name == *f)
        else {
            return false;
        };
        last = Some(found);
        nodes = &found.children;
    }
    last.is_some_and(|n| n.is_list && !n.children.is_empty())
}

/// Pre-scan the route body for `let X = []` declarations that later
/// `.push(object)` / `.push(...arr)` / `.map(...)` usage requires to be a
/// `Vec<serde_json::Value>` (JsonVec). The empty-array literal alone
/// translates as `&[]` (StrArr) — but pushing a JSON object / member-chain
/// element needs a Value vec.
///
/// Returns the set of variable names to bind as JsonVec. Only names whose
/// FIRST declarator is an empty array literal qualify; other `= []`
/// usages (string collectors like 112/118.js) keep the Vec<String> binding.
pub(crate) fn scan_json_vec_hints(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use std::collections::HashSet;

    // Collect `let X = []` names declared at this level.
    let mut empty_arr_names: HashSet<String> = HashSet::new();
    let mut push_sites: Vec<(String, Vec<&Expression<'_>>)> = Vec::new();
    collect_array_usage(stmts, &mut empty_arr_names, &mut push_sites);

    // A name is JsonVec if any push site pushes an object literal / member
    // chain (non-literal), OR a spread argument (extend), OR a `.map` /
    // `.forEach` is called on the array (elements are read back as values).
    let mut hints: HashSet<String> = HashSet::new();
    for (name, args) in push_sites {
        if !empty_arr_names.contains(&name) {
            continue;
        }
        for a in args {
            match a {
                Expression::ObjectExpression(_) => {
                    hints.insert(name.clone());
                    break;
                }
                Expression::ArrayExpression(arr) if arr.elements.is_empty() => {}
                _ => {
                    // Member chain / identifier / template — a dynamic JSON
                    // element. Treat as JSON-valued.
                    hints.insert(name.clone());
                    break;
                }
            }
        }
    }
    // Also flag names used as `name.map(...)` / `name.forEach(...)` receivers
    // (the elements are read back, needing Value elements).
    for stmt in stmts {
        if let Statement::ExpressionStatement(es) = stmt {
            if let Expression::CallExpression(call) = &es.expression {
                if let Expression::StaticMemberExpression(m) = &call.callee {
                    if let Expression::Identifier(id) = &m.object {
                        if empty_arr_names.contains(id.name.as_str())
                            && matches!(m.property.name.as_str(), "map" | "forEach")
                        {
                            hints.insert(id.name.to_string());
                        }
                    }
                }
            }
        }
    }
    // N12: names ASSIGNED an `await Promise.all(...)` result — the join
    // yields `Vec<serde_json::Value>` (user_control `results` L708/766), so
    // the `= []` decl must not bind a `Vec<String>`. Scoped to Promise.all
    // only: generic awaited-call RHS already has its own hint rules.
    for stmt in stmts {
        if let Statement::ExpressionStatement(es) = stmt {
            if let Expression::AssignmentExpression(asg) = &es.expression {
                if let oxc::ast::ast::AssignmentTarget::AssignmentTargetIdentifier(id) = &asg.left {
                    let name = id.name.as_str();
                    if let Expression::AwaitExpression(aw) = &asg.right {
                        if let Expression::CallExpression(call) = &aw.argument {
                            if let Expression::StaticMemberExpression(m) = &call.callee {
                                if let Expression::Identifier(p) = &m.object {
                                    if p.name.as_str() == "Promise"
                                        && m.property.name.as_str() == "all"
                                        && empty_arr_names.contains(name)
                                    {
                                        hints.insert(name.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // N21: `x = x.concat(<dynamic source>)` — the concat argument's
    // elements flow into the slot; a member-chain source carries JSON-shaped
    // elements (routes/11 `attr_list_last = attr_list_last.concat(
    // accept.attr_list)` where attr_list is a struct list), so the
    // empty-array binding must be Vec<Value>. Walked with a visitor: the
    // concat assignment may sit inside loops/ifs (routes/11 L98).
    {
        use oxc::ast::ast::{AssignmentTarget, Expression as E};
        use oxc::ast_visit::{Visit, walk};
        struct ConcatScan<'h> {
            empty: &'h HashSet<String>,
            hints: &'h mut HashSet<String>,
        }
        impl<'a, 'h> Visit<'a> for ConcatScan<'h> {
            fn visit_assignment_expression(
                &mut self,
                it: &oxc::ast::ast::AssignmentExpression<'a>,
            ) {
                if let (AssignmentTarget::AssignmentTargetIdentifier(id), E::CallExpression(call)) =
                    (&it.left, &it.right)
                {
                    if let E::StaticMemberExpression(m) = &call.callee {
                        if m.property.name.as_str() == "concat"
                            && self.empty.contains(id.name.as_str())
                        {
                            if let Some(arg) =
                                call.arguments.first().and_then(|a| a.as_expression())
                            {
                                if !matches!(
                                    arg,
                                    E::StringLiteral(_)
                                        | E::NumericLiteral(_)
                                        | E::ArrayExpression(_)
                                        | E::TemplateLiteral(_)
                                ) {
                                    self.hints.insert(id.name.to_string());
                                }
                            }
                        }
                    }
                }
                walk::walk_assignment_expression(self, it);
            }
        }
        let mut scan = ConcatScan {
            empty: &empty_arr_names,
            hints: &mut hints,
        };
        for s in stmts {
            scan.visit_statement(s);
        }
    }
    // N22b: `x = <source>.filter(..)?.map(v => { return {..} })` — the map
    // callback returns OBJECT literals, so the assigned elements are JSON
    // values and the `= []` binding must be Vec<Value> (routes/43
    // payItemList). Only an object-yielding map counts: a map over string
    // elements stays Vec<String>.
    {
        use oxc::ast::ast::{AssignmentTarget, Expression as E};
        use oxc::ast_visit::{Visit, walk};

        fn map_cb_returns_object(e: &E<'_>) -> bool {
            let Some(arrow) = (match e {
                E::ArrowFunctionExpression(a) => Some(a),
                _ => None,
            }) else {
                return false;
            };
            match arrow.get_expression() {
                Some(E::ObjectExpression(_)) => return true,
                Some(_) => return false,
                None => {}
            }
            let Some(body) = arrow.get_function_body() else {
                return false;
            };
            body.statements.iter().any(|s| match s {
                oxc::ast::ast::Statement::ReturnStatement(ret) => {
                    matches!(ret.argument.as_ref(), Some(E::ObjectExpression(_)))
                }
                _ => false,
            })
        }

        // The `.map(cb)` may sit at the tail of a chain
        // (`a?.filter(..)?.map(cb)`); walk down the receiver side.
        fn chain_map_returns_object(e: &E<'_>) -> bool {
            match e {
                E::ChainExpression(c) => match &c.expression {
                    oxc::ast::ast::ChainElement::CallExpression(call) => {
                        if let E::StaticMemberExpression(m) = &call.callee {
                            if m.property.name.as_str() == "map" {
                                if let Some(arg) =
                                    call.arguments.first().and_then(|a| a.as_expression())
                                {
                                    return map_cb_returns_object(arg);
                                }
                            }
                            return chain_map_returns_object(&m.object);
                        }
                        false
                    }
                    // A bare tail member (`a?.b`) has no map call — not our
                    // shape (the map tail is always a CallExpression).
                    _ => false,
                },
                E::CallExpression(call) => {
                    if let E::StaticMemberExpression(m) = &call.callee {
                        if m.property.name.as_str() == "map" {
                            if let Some(arg) =
                                call.arguments.first().and_then(|a| a.as_expression())
                            {
                                return map_cb_returns_object(arg);
                            }
                        }
                        return chain_map_returns_object(&m.object);
                    }
                    false
                }
                _ => false,
            }
        }

        struct MapAssignScan<'h> {
            empty: &'h std::collections::HashSet<String>,
            hints: &'h mut std::collections::HashSet<String>,
        }
        impl<'h> Visit<'_> for MapAssignScan<'h> {
            fn visit_assignment_expression(
                &mut self,
                it: &oxc::ast::ast::AssignmentExpression<'_>,
            ) {
                if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
                    if self.empty.contains(id.name.as_str()) && chain_map_returns_object(&it.right)
                    {
                        self.hints.insert(id.name.to_string());
                    }
                }
                walk::walk_assignment_expression(self, it);
            }
        }
        let mut scan = MapAssignScan {
            empty: &empty_arr_names,
            hints: &mut hints,
        };
        for s in stmts {
            scan.visit_statement(s);
        }
    }
    hints
}

/// L7-null: names declared `let x = null` (or bare `let x;`) that are later
/// assigned an ARRAY — in the corpus always a one-element literal
/// (`custCodes = [custCode]`) or a call/await returning a list
/// (`custCodes = await func019(...)`). The default `Option<String>` binding
/// cannot hold either, so these bind as `Vec<serde_json::Value>` instead.
/// A name assigned only scalars keeps the Option<String> reading.
pub(crate) fn scan_null_arr_hints(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use std::collections::HashSet;

    let mut null_names: HashSet<String> = HashSet::new();
    for s in stmts {
        if let Statement::VariableDeclaration(decl) = s {
            for d in &decl.declarations {
                let Some(name) = d.id.get_identifier_name() else {
                    continue;
                };
                let is_null = matches!(&d.init, None | Some(Expression::NullLiteral(_)));
                if is_null {
                    null_names.insert(name.to_string());
                }
            }
        }
    }
    if null_names.is_empty() {
        return HashSet::new();
    }

    use oxc::ast::ast::{AssignmentTarget, Expression as E};
    use oxc::ast_visit::{Visit, walk};

    struct AssignScan<'a, 'b> {
        names: &'a HashSet<String>,
        hits: HashSet<String>,
        _marker: std::marker::PhantomData<&'b ()>,
    }
    impl<'a, 'b> Visit<'b> for AssignScan<'a, 'b> {
        fn visit_assignment_expression(&mut self, it: &oxc::ast::ast::AssignmentExpression<'b>) {
            if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
                let array_rhs = match &it.right {
                    E::ArrayExpression(_) => true,
                    // A plain SYNC call is no evidence of a list: `remark =
                    // toStr(JSON.stringify(resp))` is a string, and promoting
                    // it to `Vec<Value>` made the sibling branch
                    // (`remark = format!(..)`) a type error (routes/69). Only
                    // an AWAITED call counts — the documented shape is
                    // `x = await func019(...)` returning a list.
                    E::CallExpression(_) => false,
                    E::AwaitExpression(aw) => matches!(
                        &aw.argument,
                        E::CallExpression(_) | E::Identifier(_) | E::StaticMemberExpression(_)
                    ),
                    _ => false,
                };
                if array_rhs && self.names.contains(id.name.as_str()) {
                    self.hits.insert(id.name.to_string());
                }
            }
            walk::walk_assignment_expression(self, it);
        }
    }
    let mut scan = AssignScan {
        names: &null_names,
        hits: HashSet::new(),
        _marker: std::marker::PhantomData,
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.hits
}

/// Names declared `let x;` (no init) whose later assignment is an
/// `await <json-host-call>` — `let resp; try { resp = await golang(...) }`.
/// Such a local holds a serde_json::Value at runtime; binding it as a
/// JsonValue local lets `resp.field` walk the JSON (OptStr leaf) instead of
/// erroring as an Option<String> local. Only the well-known JSON-returning
/// host calls are recognized (golang / graphql / funcScript / java / load).
/// The root identifier of a member-chain expression, unwrapping parens,
/// optional chains and `(x || [])` guards. `expr_root_ident(&m.object)`.
pub(in crate::rust_translator::stmt) fn expr_root_ident<'a>(
    expr: &oxc::ast::ast::Expression<'a>,
) -> Option<&'a str> {
    use oxc::ast::ast::Expression as E;
    let mut cur = expr;
    loop {
        match cur {
            E::Identifier(id) => return Some(id.name.as_str()),
            E::StaticMemberExpression(m) => cur = &m.object,
            E::ComputedMemberExpression(m) => cur = &m.object,
            E::ParenthesizedExpression(p) => cur = &p.expression,
            E::ChainExpression(c) => match &c.expression {
                oxc::ast::ast::ChainElement::CallExpression(call) => cur = &call.callee,
                _ => {
                    let me = c.expression.as_member_expression()?;
                    match me {
                        oxc::ast::ast::MemberExpression::StaticMemberExpression(m) => {
                            cur = &m.object
                        }
                        oxc::ast::ast::MemberExpression::ComputedMemberExpression(m) => {
                            cur = &m.object
                        }
                        _ => return None,
                    }
                }
            },
            E::LogicalExpression(l) => cur = &l.left,
            _ => return None,
        }
    }
}

pub(crate) fn scan_json_var_hints(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use std::collections::HashSet;
    let mut decl_names: HashSet<String> = HashSet::new();
    collect_uninit_decls(stmts, &mut decl_names);

    // R1 conflict fallback: an INITIALIZED decl whose initializer binds a
    // narrow type (projection chain / scalar) but which is later assigned a
    // JSON-shaped value cannot keep that binding — `localRoute` in
    // routes/58.js starts as `order...attr_list || []` and is later
    // reassigned `apiRoute` (the awaited local-helper result, a Value).
    // Those names join the hint set; the general decl path then binds a
    // `serde_json::Value` and serializes the initializer.
    //
    // `value_locals`: names whose own initializer already binds a Value-ish
    // shape (await-call / call / object literal) — a later `x = y` with `y`
    // one of these propagates the JSON-ness to `x`.
    let mut conflict_candidates: HashSet<String> = HashSet::new();
    let mut value_locals: HashSet<String> = HashSet::new();
    for s in stmts {
        collect_decl_shapes(
            std::slice::from_ref(s),
            &mut conflict_candidates,
            &mut value_locals,
        );
    }

    let scan_names: HashSet<String> = decl_names
        .iter()
        .chain(conflict_candidates.iter())
        .cloned()
        .collect();
    if scan_names.is_empty() {
        return HashSet::new();
    }

    use oxc::ast::ast::{AssignmentTarget, Expression as E};
    use oxc::ast_visit::{Visit, walk};

    struct AssignScan<'a, 'b> {
        names: &'a HashSet<String>,
        value_locals: &'a HashSet<String>,
        hits: HashSet<String>,
        _marker: std::marker::PhantomData<&'b ()>,
    }
    impl<'a, 'b> Visit<'b> for AssignScan<'a, 'b> {
        fn visit_assignment_expression(&mut self, it: &oxc::ast::ast::AssignmentExpression<'b>) {
            // N24: `x += ...` is an ACCUMULATION, not a type rewrite — the
            // binding keeps its declared narrow type (buildLhText's
            // `let lhText = ""` then `lhText += await ..`, routes/118).
            // Only plain `=` reassigns the variable's shape.
            if it.operator != oxc::syntax::operator::AssignmentOperator::Assign {
                walk::walk_assignment_expression(self, it);
                return;
            }
            if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
                if self.names.contains(id.name.as_str()) {
                    // `x = await f(...)` / `x = f(...)` where `f` is a
                    // JSON-returning host call.
                    let call = match &it.right {
                        E::AwaitExpression(aw) => match &aw.argument {
                            E::CallExpression(c) => Some(c),
                            _ => None,
                        },
                        E::CallExpression(c) => Some(c),
                        _ => None,
                    };
                    if let Some(call) = call {
                        if is_json_returning_callee(&call.callee) {
                            self.hits.insert(id.name.to_string());
                        }
                    }
                    // `x = await <anything>` — helper dispatches are
                    // JSON-typed in this corpus, so the awaited result is a
                    // Value even when the callee is a local nested fn
                    // (routes/58 `localRoute`).
                    if matches!(&it.right, E::AwaitExpression(_)) {
                        self.hits.insert(id.name.to_string());
                    }
                    // `x = {...}` — an object literal makes the local a
                    // JSON object too (`create_order.js::getStatusName`:
                    // `_statusNameCache = {}` then `_statusNameCache[k] = v`).
                    if matches!(&it.right, E::ObjectExpression(_)) {
                        self.hits.insert(id.name.to_string());
                    }
                    // `x = y` where `y` is itself a Value-typed local.
                    if let E::Identifier(rhs) = &it.right {
                        if self.value_locals.contains(rhs.name.as_str()) {
                            self.hits.insert(id.name.to_string());
                        }
                    }
                    // `x = <value-local>.<chain>.find(...)` — an iteration
                    // result over a JSON-typed local is itself JSON-shaped
                    // (queryZDOrder: `ZDOrder = (resp?.["billList"] || [])
                    // .find(item => ...)` then `return ZDOrder`).
                    if let E::CallExpression(c) = &it.right {
                        if let E::StaticMemberExpression(m) = &c.callee {
                            if expr_root_ident(&m.object)
                                .is_some_and(|r| self.value_locals.contains(r))
                            {
                                self.hits.insert(id.name.to_string());
                            }
                        }
                    }
                }
            }
            walk::walk_assignment_expression(self, it);
        }
    }
    let mut scan = AssignScan {
        names: &scan_names,
        value_locals: &value_locals,
        hits: HashSet::new(),
        _marker: std::marker::PhantomData,
    };
    for s in stmts {
        scan.visit_statement(s);
    }

    // `x.field` on an uninitialised local makes it a JSON OBJECT. Without
    // this, `scan_null_arr_hints` (which flags every `x = await <call>` as
    // possibly-array) wins and the local binds `Vec<Value>`, so a later
    // `x?.province` reports `member_on_json_vec` (routes/174
    // `let address_resp; address_resp = await getAddressByGPS(...)`).
    // Method-call receivers (`x.push(..)`, `x.length`) are excluded: those
    // names really are collections.
    {
        struct FieldReadScan<'a> {
            names: &'a HashSet<String>,
            field: HashSet<String>,
            called: HashSet<String>,
        }
        impl<'a, 'b> Visit<'b> for FieldReadScan<'a> {
            fn visit_static_member_expression(
                &mut self,
                it: &oxc::ast::ast::StaticMemberExpression<'b>,
            ) {
                if let E::Identifier(id) = &it.object {
                    if self.names.contains(id.name.as_str()) {
                        self.field.insert(id.name.to_string());
                    }
                }
                walk::walk_static_member_expression(self, it);
            }
            fn visit_computed_member_expression(
                &mut self,
                it: &oxc::ast::ast::ComputedMemberExpression<'b>,
            ) {
                if let E::Identifier(id) = &it.object {
                    if self.names.contains(id.name.as_str()) {
                        self.field.insert(id.name.to_string());
                    }
                }
                walk::walk_computed_member_expression(self, it);
            }
            fn visit_call_expression(&mut self, it: &oxc::ast::ast::CallExpression<'b>) {
                if let E::StaticMemberExpression(m) = &it.callee {
                    if let E::Identifier(id) = &m.object {
                        self.called.insert(id.name.to_string());
                    }
                }
                walk::walk_call_expression(self, it);
            }
        }
        let mut read = FieldReadScan {
            names: &decl_names,
            field: HashSet::new(),
            called: HashSet::new(),
        };
        for s in stmts {
            read.visit_statement(s);
        }
        for name in read.field {
            if !read.called.contains(&name) {
                scan.hits.insert(name);
            }
        }
    }
    scan.hits
}

/// P3-3b + P3-3c-2: the boundary-row body hints.
///
/// S rows (P3-3b): a name whose initializer or later `=` assignment awaits
/// a BOUNDARY-STRUCT lib row (`let address_resp; address_resp = await
/// getAddressByGPS(location)`) maps to that struct — the decl paths bind
/// `Option<S_..>` (VarKind::BoundaryStruct) so the await result never
/// demotes into a Value slot. A name hit by two DIFFERENT rows is dropped
/// (the json_var demotion stays correct for it).
///
/// Transport rows (P3-3c-2, per-site): `x = await golang(..)` resolves the
/// R struct through the typing artifact's `(owner_fn, x)` local — guarded by
/// its `await:<row js name>` source tag. The result keys BOTH maps:
/// `transport_vars` (the decl-side lookup) and `transport_sites` (every
/// transport call site by its span, for the emitter side). A var hit by two
/// DIFFERENT transport rows stays out of `transport_vars` (multi-source —
/// the flip's bridge class owns it); `transport_sites` still records every
/// site. Statement-position awaits (`await golang(..);`) bind no var and
/// land in `transport_discarded` — the pre-registered R = {} class (a
/// ternary/closure init shape falls in NO bucket: the emitter fails it
/// closed, the class audit at flip time owns it).
#[derive(Default)]
pub(crate) struct BoundaryScan {
    /// S-row bindings: JS name -> struct name (P3-3b, unchanged).
    pub name_hits: std::collections::HashMap<String, String>,
    /// Transport bindings: (owner fn, JS name) -> R struct name.
    pub transport_vars: std::collections::HashMap<(String, String), String>,
    /// Transport call sites: (owner fn, await call span start) -> JS name.
    pub transport_sites: std::collections::HashMap<(String, u32), String>,
    /// Statement-position transport awaits: (owner fn, call span start).
    pub transport_discarded: std::collections::HashSet<(String, u32)>,
    /// Ident-payload locals: (owner fn, js var) -> the row's js name. The
    /// payload slot's argument was a plain identifier at a transport site;
    /// the decl path and emitter arm resolve the construction evidence and
    /// fail closed with a classified error when it is not claimable.
    pub transport_payloads: std::collections::HashMap<(String, String), String>,
    /// P3-3c-2 (completing writes): (owner fn, js var) -> the static keys
    /// written onto the payload local after its declaration. The view
    /// types these fields Option-wrapped; the writes lower into struct
    /// field writes.
    pub payload_completions:
        std::collections::HashMap<(String, String), std::collections::BTreeSet<String>>,
}

pub(crate) fn scan_boundary_var_hints(stmts: &[Statement<'_>], owner: &str) -> BoundaryScan {
    use oxc::ast::ast::{AssignmentTarget, Expression as E, VariableDeclarator};
    use oxc::ast_visit::{Visit, walk};

    /// One `await <ident>(..)` row hit: the S row's struct name, or a
    /// transport row (its js name + the CALL span start + the payload-slot's
    /// identifier, when that argument is a plain ident — the ident-payload
    /// claim class).
    enum RowHit {
        Struct(&'static str),
        Transport(String, u32, Option<String>),
    }

    /// `await <ident>(..)` where the ident is an installed boundary row —
    /// the struct's name (S row) or the row's js name + call span start +
    /// payload ident (transport row).
    fn boundary_row(e: &E<'_>) -> Option<RowHit> {
        let E::AwaitExpression(aw) = e else {
            return None;
        };
        let E::CallExpression(call) = &aw.argument else {
            return None;
        };
        let E::Identifier(id) = &call.callee else {
            return None;
        };
        let name = crate::host_table::native_fn_by_js(id.name.as_str())?;
        if !name.ret_boundary_struct.is_empty() {
            Some(RowHit::Struct(name.ret_boundary_struct))
        } else if name.ret_transport {
            Some(RowHit::Transport(
                name.js.unwrap_or_default().to_string(),
                call.span.start,
                transport_payload_ident(name, call),
            ))
        } else {
            None
        }
    }

    /// The identifier at a transport row's payload slot (the one `GenSer`
    /// arg position), if that argument is a plain identifier — the
    /// ident-payload claim class (`await golang(name, params)`). Everything
    /// else (literals, spreads, member chains) is not a claimable local
    /// and returns `None`.
    fn transport_payload_ident(
        row: &crate::host_table::NativeFn,
        call: &CallExpression<'_>,
    ) -> Option<String> {
        let idx = row
            .args
            .iter()
            .position(|a| matches!(a, crate::host_table::Arg::GenSer))?;
        let expr = call.arguments.get(idx)?.as_expression()?;
        match expr {
            E::Identifier(id) => Some(id.name.to_string()),
            _ => None,
        }
    }

    struct Scan {
        owner: String,
        hits: std::collections::HashMap<String, String>,
        conflict: Vec<String>,
        transport_vars: std::collections::HashMap<(String, String), String>,
        /// Vars hit by a DIFFERENT transport row under this owner — dropped
        /// from transport_vars (multi-source), sites stay recorded.
        transport_conflict: Vec<String>,
        transport_sites: std::collections::HashMap<(String, u32), String>,
        /// Statement-position transport awaits (value discarded).
        transport_discarded: std::collections::HashSet<(String, u32)>,
        /// Ident-payload locals: (owner, var) -> row js name. A trigger
        /// only — the decl path resolves the construction evidence.
        transport_payloads: std::collections::HashMap<(String, String), String>,
        /// P3-3c-2 (completing writes): var -> the static keys written onto
        /// it (reported per owner by the pass).
        payload_completions: std::collections::HashMap<String, std::collections::BTreeSet<String>>,
        /// Vars referenced in at least one NON-display context (the
        /// empty-read R guard — see [`scan_display_only_vars`]).
        computed_vars: std::collections::HashSet<String>,
        /// P3-3c-2 (completing writes): EVERY static-key member write
        /// `root.k = v` / `root["k"] = v` in the body, source order
        /// INDEPENDENT — the payload-ident entry may not exist yet when
        /// the write is visited (the await that proves `root` a payload
        /// often comes LATER in the source). Merged into the payload
        /// idents at the end; never reported for a non-payload root.
        pending_completions: std::collections::HashMap<String, std::collections::BTreeSet<String>>,
    }
    impl Scan {
        fn upsert(&mut self, name: &str, struct_name: &str) {
            match self.hits.get(name) {
                Some(s) if s != struct_name => self.conflict.push(name.to_string()),
                Some(_) => {}
                None => {
                    self.hits.insert(name.to_string(), struct_name.to_string());
                }
            }
        }
        /// A transport-row hit on `name` at the await CALL whose span start
        /// is `call_start`: record the site, then resolve the R evidence.
        /// `payload_ident` is the payload slot's identifier, if it is one —
        /// the ident-payload claim trigger.
        fn transport_hit(
            &mut self,
            name: &str,
            row_js: &str,
            call_start: u32,
            payload_ident: Option<&str>,
        ) {
            self.transport_sites
                .insert((self.owner.clone(), call_start), name.to_string());
            if let Some(var) = payload_ident {
                self.transport_payloads
                    .entry((self.owner.clone(), var.to_string()))
                    .or_insert_with(|| row_js.to_string());
                self.payload_completions.entry(var.to_string()).or_default();
            }
            // R evidence: the artifact's (owner, var) local, tagged await:<row>.
            match crate::boundary_sig::boundary_local_origin(&self.owner, name) {
                Some(origin) if origin.source == format!("await:{row_js}") => {
                    match self.transport_vars.insert(
                        (self.owner.clone(), name.to_string()),
                        origin.struct_name.clone(),
                    ) {
                        Some(prev) if prev != origin.struct_name => {
                            self.transport_conflict.push(name.to_string());
                        }
                        _ => {}
                    }
                }
                // P3-3c-2 (empty-read R): no Obj record at all. A SCALAR
                // artifact record (the weak-string default over a local
                // with zero member paths — no read anywhere shaped it)
                // and references ONLY in display contexts take the row's
                // shared empty struct: the plan's no-read-site empty
                // projection. An Obj record tagged to another wire (a
                // reassigned multi-source local) or any computed reference
                // (returned/passed/pushed — its consumers are real) stays
                // the classified failure.
                None if !self.computed_vars.contains(name)
                    && crate::boundary_sig::boundary_local_ty(&self.owner, name).is_some() =>
                {
                    let empty = crate::boundary_sig::ensure_transport_empty(row_js);
                    match self
                        .transport_vars
                        .insert((self.owner.clone(), name.to_string()), empty.clone())
                    {
                        Some(prev) if prev != empty => {
                            self.transport_conflict.push(name.to_string());
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
    impl<'a> Visit<'a> for Scan {
        fn visit_expression_statement(&mut self, it: &oxc::ast::ast::ExpressionStatement<'a>) {
            // `await golang(..);` — the value lands nowhere (W-discarded).
            // Only the DIRECT await statement shape: an await inside an
            // assignment or a call argument never appears here.
            let E::AwaitExpression(aw) = &it.expression else {
                walk::walk_expression_statement(self, it);
                return;
            };
            let E::CallExpression(call) = &aw.argument else {
                walk::walk_expression_statement(self, it);
                return;
            };
            let E::Identifier(id) = &call.callee else {
                walk::walk_expression_statement(self, it);
                return;
            };
            if let Some(n) = crate::host_table::native_fn_by_js(id.name.as_str())
                && n.ret_transport
            {
                self.transport_discarded
                    .insert((self.owner.clone(), call.span.start));
                if let Some(var) = transport_payload_ident(n, call) {
                    self.transport_payloads
                        .entry((self.owner.clone(), var.clone()))
                        .or_insert_with(|| n.js.unwrap_or_default().to_string());
                    self.payload_completions.entry(var).or_default();
                }
            }
            walk::walk_expression_statement(self, it);
        }
        fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
            if it.operator == oxc::syntax::operator::AssignmentOperator::Assign {
                if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
                    match boundary_row(&it.right) {
                        Some(RowHit::Struct(s)) => self.upsert(id.name.as_str(), s),
                        Some(RowHit::Transport(row_js, call_start, payload_ident)) => {
                            self.transport_hit(
                                id.name.as_str(),
                                &row_js,
                                call_start,
                                payload_ident.as_deref(),
                            );
                        }
                        None => {}
                    }
                }
                // P3-3c-2 (completing writes): `<root>.k = v` (static) and
                // `<root>["k"] = v` (static string key) go into the pending
                // map UNCONDITIONALLY — the payload-ident proof (the await
                // call) may be visited later than the write in source
                // order; the merge at the end keeps only payload roots. A
                // DYNAMIC key cannot name a struct field and a whole
                // object-literal reassigned root is the multi-literal
                // class, not a completion.
                if let Some(t) = it.left.as_member_expression() {
                    let key = match t {
                        MemberExpression::StaticMemberExpression(s) => {
                            Some(s.property.name.to_string())
                        }
                        MemberExpression::ComputedMemberExpression(c) => {
                            match (&c.object, &c.expression) {
                                (Expression::Identifier(_), Expression::StringLiteral(s)) => {
                                    Some(s.value.to_string())
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    if let Some(key) = key {
                        if let Expression::Identifier(root) = t.object() {
                            self.pending_completions
                                .entry(root.name.to_string())
                                .or_default()
                                .insert(key);
                        }
                    }
                }
            }
            walk::walk_assignment_expression(self, it);
        }
        // A conditional/ternary initializer (`` let x = c ? await f() : null
        // ``) never matches `boundary_row` — it demands the await BE the
        // initializer itself. Only that exact shape is supported; anything
        // else keeps the json_var Value demotion.
        fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
            if let (Some(name), Some(init)) = (it.id.get_identifier_name(), it.init.as_ref()) {
                match boundary_row(init) {
                    Some(RowHit::Struct(s)) => self.upsert(name.as_str(), s),
                    Some(RowHit::Transport(row_js, call_start, payload_ident)) => {
                        self.transport_hit(
                            name.as_str(),
                            &row_js,
                            call_start,
                            payload_ident.as_deref(),
                        );
                    }
                    None => {}
                }
            }
            walk::walk_variable_declarator(self, it);
        }
    }
    let mut scan = Scan {
        owner: owner.to_string(),
        hits: std::collections::HashMap::new(),
        conflict: Vec::new(),
        transport_vars: std::collections::HashMap::new(),
        transport_conflict: Vec::new(),
        transport_sites: std::collections::HashMap::new(),
        transport_discarded: std::collections::HashSet::new(),
        transport_payloads: std::collections::HashMap::new(),
        payload_completions: std::collections::HashMap::new(),
        pending_completions: std::collections::HashMap::new(),
        computed_vars: scan_computed_vars(stmts),
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    for name in scan.conflict {
        scan.hits.remove(&name);
    }
    for name in scan.transport_conflict {
        // (owner, name) keys on the owner the conflicts were recorded under.
        scan.transport_vars.remove(&(owner.to_string(), name));
    }
    // Completing writes merge: only a PROVEN payload ident keeps its
    // static-key writes (a plain local's member writes are the ordinary
    // json demotion's business, never a view field).
    let mut completions_out =
        std::collections::HashMap::<(String, String), std::collections::BTreeSet<String>>::new();
    for (var, keys) in scan.payload_completions {
        let keys = keys
            .into_iter()
            .chain(scan.pending_completions.remove(&var).into_iter().flatten())
            .collect::<std::collections::BTreeSet<String>>();
        if !keys.is_empty() {
            completions_out.insert((owner.to_string(), var), keys);
        }
    }
    BoundaryScan {
        name_hits: scan.hits,
        transport_vars: scan.transport_vars,
        transport_sites: scan.transport_sites,
        transport_discarded: scan.transport_discarded,
        transport_payloads: scan.transport_payloads,
        payload_completions: completions_out,
    }
}

/// P3-3c-2 (empty-read R): the vars referenced in at least one NON-display
/// context — anywhere outside a template literal and outside a
/// `JSON.stringify(..)` argument. A var whose references are ONLY display
/// (or that is never referenced at all) never enters a computation: a
/// response bound to it may take the EMPTY projection — the log prints `{}`
/// where JS printed the whole body, the same field-narrowing the W2 arm
/// accepts. A var returned / passed as an argument / pushed into a
/// collection (query_b2x `return resp`, func019's
/// `parseEopParam(mapping, respJson)`, routes/164's `push({resp})`) has
/// real consumers and must not take it: their reads would see `{}` as
/// data. Nested fn bodies are their own units (A1 hoisting installs them
/// separately) and are not walked.
fn scan_computed_vars(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use oxc::ast::ast::Expression as E;
    use oxc::ast_visit::{Visit, walk};

    struct Scan {
        computed: std::collections::HashSet<String>,
        display_depth: u32,
    }
    impl<'a> Visit<'a> for Scan {
        fn visit_call_expression(&mut self, it: &oxc::ast::ast::CallExpression<'a>) {
            let stringify = matches!(
                &it.callee,
                E::StaticMemberExpression(m)
                    if m.property.name.as_str() == "stringify"
                        && matches!(&m.object, E::Identifier(o) if o.name == "JSON")
            );
            if stringify {
                self.display_depth += 1;
                walk::walk_call_expression(self, it);
                self.display_depth -= 1;
            } else {
                walk::walk_call_expression(self, it);
            }
        }
        fn visit_template_literal(&mut self, it: &oxc::ast::ast::TemplateLiteral<'a>) {
            self.display_depth += 1;
            walk::walk_template_literal(self, it);
            self.display_depth -= 1;
        }
        fn visit_function_body(&mut self, _it: &oxc::ast::ast::FunctionBody<'a>) {}
        fn visit_identifier_reference(&mut self, it: &oxc::ast::ast::IdentifierReference<'a>) {
            if self.display_depth == 0 {
                self.computed.insert(it.name.to_string());
            }
        }
    }
    let mut scan = Scan {
        computed: std::collections::HashSet::new(),
        display_depth: 0,
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.computed
}

/// P1.5: names that are later indexed with a RUNTIME key — `name[key]` /
/// `name?.[key]` where the key is not a string/numeric literal (数据暂存.js
/// `file_map[file_name]`). Such locals must keep their JSON provenance at
/// binding time (see [`translate_declarator`'s `json_index_hints` hook]);
/// otherwise an `extra.*` chain initializer binds plain OptStr and the later
/// dynamic index fails with `member_on_non_projection_local`.
///
/// Only the bare-identifier form is collected — `a.b[key]` chains route
/// through the dynamic-key machinery in `finish_chain`, not through a local,
/// and a literal key lowers to `Field`/`Index` needing no JSON provenance.
pub(crate) fn scan_json_index_hints(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use oxc::ast::ast::{Expression as E, MemberExpression};
    use oxc::ast_visit::{Visit, walk};
    use std::collections::HashSet;

    /// `object[key]` with a dynamic key whose object (after paren / chain
    /// unwrap) is a bare identifier — the local whose binding we flag.
    fn dyn_indexed_ident(object: &Expression<'_>, key: &Expression<'_>) -> Option<String> {
        if matches!(key, E::StringLiteral(_) | E::NumericLiteral(_)) {
            return None;
        }
        let mut obj = object;
        loop {
            match obj {
                E::ParenthesizedExpression(p) => obj = &p.expression,
                E::ChainExpression(c) => match c.expression.as_member_expression() {
                    Some(MemberExpression::ComputedMemberExpression(m)) => obj = &m.object,
                    _ => return None,
                },
                E::Identifier(id) => return Some(id.name.to_string()),
                _ => return None,
            }
        }
    }

    struct DynIndexScan {
        hits: HashSet<String>,
    }
    impl<'a> Visit<'a> for DynIndexScan {
        fn visit_computed_member_expression(
            &mut self,
            it: &oxc::ast::ast::ComputedMemberExpression<'a>,
        ) {
            if let Some(name) = dyn_indexed_ident(&it.object, &it.expression) {
                self.hits.insert(name);
            }
            walk::walk_computed_member_expression(self, it);
        }
        fn visit_chain_expression(&mut self, it: &oxc::ast::ast::ChainExpression<'a>) {
            // `name?.[key]` — the computed member sits inside a
            // ChainExpression; handle it directly (the walk may or may not
            // descend into the member expression — HashSet dedups).
            if let Some(MemberExpression::ComputedMemberExpression(m)) =
                it.expression.as_member_expression()
            {
                if let Some(name) = dyn_indexed_ident(&m.object, &m.expression) {
                    self.hits.insert(name);
                }
            }
            walk::walk_chain_expression(self, it);
        }
    }
    let mut scan = DynIndexScan {
        hits: HashSet::new(),
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.hits
}

/// P1.11: names that are later written THROUGH a member key —
/// `annex["下单参数"] = x` (create_order.js::saveOrderMinio) or
/// `distributionInfo["GPS坐标"] = y` (::addGpsAddress).
///
/// A `const alias = obj["k"]` declarator lowers to the string-leaf
/// extraction, which has no setter, so the later write reports
/// `assign_member_root_kind`. Knowing up front that the local is a write
/// TARGET lets the declarator bind an owned `serde_json::Value` (the cloned
/// sub-value) instead — the JSON-chain assignment path accepts that as a
/// root.
///
/// Only writes whose target object is a BARE identifier are collected:
/// `a.b.c = v` writes inside `a`'s nested object, so flagging `b` would bind
/// the wrong local.
pub(crate) fn scan_member_write_hints(
    stmts: &[Statement<'_>],
) -> std::collections::HashSet<String> {
    use oxc::ast::ast::{AssignmentTarget, Expression as E};
    use oxc::ast_visit::{Visit, walk};
    use std::collections::HashSet;

    struct WriteScan {
        hits: HashSet<String>,
    }
    impl<'a> Visit<'a> for WriteScan {
        fn visit_assignment_expression(&mut self, it: &oxc::ast::ast::AssignmentExpression<'a>) {
            let object = match &it.left {
                AssignmentTarget::ComputedMemberExpression(m) => Some(&m.object),
                AssignmentTarget::StaticMemberExpression(m) => Some(&m.object),
                _ => None,
            };
            if let Some(E::Identifier(id)) = object {
                self.hits.insert(id.name.to_string());
            }
            walk::walk_assignment_expression(self, it);
        }
    }
    let mut scan = WriteScan {
        hits: HashSet::new(),
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.hits
}

/// N21: locals the body treats as a dynamic JSON ARRAY container even though
/// their declaration reads a single JSON link (`let todayDaily =
/// resp?.entity_eq` then `todayDaily = []; todayDaily.push({...})`,
/// routes/182). Only `.push(...)` on a bare identifier and `x = [...]`
/// (array-literal reassignment) trigger the hint — both are impossible on the
/// string-leaf shape the default single-link read produces, so no file that
/// already translates is affected. Function-scoped bodies are skipped (each
/// hoisted body runs its own scan, mirroring `scan_json_arr_hints`).
pub(crate) fn scan_json_slot_hints(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use oxc::ast::ast::{AssignmentTarget, Expression as E};
    use oxc::ast_visit::{Visit, walk};
    use std::collections::HashSet;

    struct SlotScan {
        hits: HashSet<String>,
    }
    impl<'a> Visit<'a> for SlotScan {
        fn visit_call_expression(&mut self, it: &oxc::ast::ast::CallExpression<'a>) {
            // push plus the ARRAY-EXCLUSIVE methods: a bare identifier
            // receiver of any of these can never be the string-leaf shape
            // (the translator has no such arm — any file that already
            // translates cannot contain them), so flagging them is
            // regression-free. String-only methods (`includes`, `indexOf`,
            // `split`, `slice`, `charAt`) are deliberately NOT triggers.
            if let E::StaticMemberExpression(m) = &it.callee {
                // N24: a spread PUSH argument is an array source
                // (`rows.push(...currentRows)`, routes/118 sql loader) —
                // the pushed name must keep its array shape (Value slot),
                // not collapse to a string leaf.
                if m.property.name.as_str() == "push" {
                    for a in &it.arguments {
                        if let oxc::ast::ast::Argument::SpreadElement(sp) = a {
                            if let E::Identifier(id) = &sp.argument {
                                self.hits.insert(id.name.to_string());
                            }
                        }
                    }
                }
                if matches!(
                    m.property.name.as_str(),
                    "push"
                        | "map"
                        | "filter"
                        | "some"
                        | "every"
                        | "forEach"
                        | "reduce"
                        | "find"
                        | "findIndex"
                        | "flatMap"
                        | "join"
                        | "reverse"
                        | "sort"
                        | "at"
                ) {
                    if let E::Identifier(id) = &m.object {
                        self.hits.insert(id.name.to_string());
                    }
                }
            }
            walk::walk_call_expression(self, it);
        }
        // N26: `for (const x of name)` — the iterated name is an ARRAY
        // source (control_address_include `for (const city of cities)`).
        // Without this trigger the `cities = resp?.k || []` decl collapsed
        // to a string leaf and the loop iterated zero elements.
        fn visit_for_of_statement(&mut self, it: &oxc::ast::ast::ForOfStatement<'a>) {
            if let E::Identifier(id) = &it.right {
                self.hits.insert(id.name.to_string());
            }
            walk::walk_for_of_statement(self, it);
        }
        fn visit_assignment_expression(&mut self, it: &oxc::ast::ast::AssignmentExpression<'a>) {
            if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
                if matches!(&it.right, E::ArrayExpression(_)) {
                    self.hits.insert(id.name.to_string());
                }
                // N20: `x = y.filter(..)` / `x = y.map(..)` — the assigned
                // result is an array. The empty-array declaration
                // (`let rejectedList = []`, logistics.js getDeliveryResult)
                // guesses a string vec by default; the slot must be a
                // `serde_json::Value` to hold the assigned list.
                if let E::CallExpression(c) = &it.right {
                    if let E::StaticMemberExpression(m) = &c.callee {
                        if matches!(
                            m.property.name.as_str(),
                            "filter" | "map" | "flatMap" | "concat" | "reverse" | "sort" | "slice"
                        ) {
                            self.hits.insert(id.name.to_string());
                        }
                    }
                }
            }
            walk::walk_assignment_expression(self, it);
        }
        // N22: DESCEND into closures/callbacks. `attrList.push({...})`
        // inside a `forEach(val => ...)` callback (create_patch.js
        // changeOrder) is exactly the shape the slot hint exists for — the
        // receiver lives in the enclosing fn, the push in the callback.
        // Skipping arrow/fn bodies made every callback-hosted push miss its
        // hint and die as push_on_non_vec (Option<string> receiver).
        // Callback-LOCAL declarations also consult the same hint set (the
        // translating fn binds them), so a same-name shadow that is genuinely
        // a string in one scope is still safe unless it also receives array
        // methods — in which case the Value slot is the correct binding
        // anyway. The per-fn `install_body_hints` scoping limits the blast
        // radius; the compile gate catches mis-bindings.
    }
    let mut scan = SlotScan {
        hits: HashSet::new(),
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.hits
}

/// N20: `new Map()` locals whose `.set(k, v)` stores a JSON VALUE — the
/// second argument is not a string literal and not a bare string-typed
/// expression shape (routes/49: `lastOrderMap.set(.., orderPushAiValues[i])`
/// stores a JSON element). Bound as `Vec<(String, serde_json::Value)>`.
pub(crate) fn scan_json_map_hints(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use oxc::ast::ast::Expression as E;
    use oxc::ast_visit::{Visit, walk};
    use std::collections::HashSet;

    struct MapScan {
        hits: HashSet<String>,
    }
    impl<'a> Visit<'a> for MapScan {
        fn visit_call_expression(&mut self, it: &oxc::ast::ast::CallExpression<'a>) {
            if let E::StaticMemberExpression(m) = &it.callee {
                if m.property.name.as_str() == "set" && it.arguments.len() >= 2 {
                    if let E::Identifier(id) = &m.object {
                        let value_is_stringy = it.arguments[1].as_expression().is_some_and(|e| {
                            matches!(e, E::StringLiteral(_) | E::TemplateLiteral(_))
                        });
                        if !value_is_stringy {
                            self.hits.insert(id.name.to_string());
                        }
                    }
                }
            }
            walk::walk_call_expression(self, it);
        }
        // N23f: do NOT skip callback bodies — routes/92's only non-string
        // `uniqueFilesMap.set(file.file_name, file)` sits inside a forEach
        // arrow, and skipping it classified the map as StrMap (string
        // values), failing the struct-value set. A set with a non-string
        // value anywhere in the fn is evidence the map holds objects.
    }
    let mut scan = MapScan {
        hits: HashSet::new(),
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.hits
}

/// P2 hook #8: names declared from an ARRAY LITERAL that cannot lower to a
/// `Vec<String>`.
///
/// [`crate::rust_translator::expr::translate_expr`]'s array-literal arm builds `vec![...]` of
/// owned strings. Elements that are numbers, nested literals or `Value`-typed
/// expressions have no string form there, so the literal reports
/// `array_element_type` (`array_element_type_json` / `array_element_form`)
/// even though the JS array is a perfectly ordinary heterogeneous array.
/// Knowing up front that the initializer is such a literal lets the
/// declarator take the dynamic-JSON array builder (`Vec<serde_json::Value>`)
/// instead.
///
/// Only `let`/`const`/`var` declarators with a bare identifier binding are
/// collected — a destructuring pattern binds element-wise, not as an array.
/// Function-scoped declarations are skipped on purpose: their bodies are
/// translated in a separate pass, where the enclosing ctx has no such
/// binding to retype.
pub(crate) fn scan_json_arr_hints(stmts: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use oxc::ast_visit::{Visit, walk};
    use std::collections::HashSet;

    struct ArrScan {
        hits: HashSet<String>,
    }
    impl<'a> Visit<'a> for ArrScan {
        fn visit_variable_declarator(&mut self, d: &oxc::ast::ast::VariableDeclarator<'a>) {
            if let Some(name) = d.id.get_identifier_name() {
                if let Some(Expression::ArrayExpression(arr)) = &d.init {
                    if !array_literal_is_all_strings(arr) {
                        self.hits.insert(name.to_string());
                    }
                }
            }
            walk::walk_variable_declarator(self, d);
        }
        fn visit_function(
            &mut self,
            _it: &oxc::ast::ast::Function<'a>,
            _flags: oxc::syntax::scope::ScopeFlags,
        ) {
            // Own pass; see the doc comment.
        }
        fn visit_arrow_function_expression(
            &mut self,
            _it: &oxc::ast::ast::ArrowFunctionExpression<'a>,
        ) {
        }
    }
    let mut scan = ArrScan {
        hits: HashSet::new(),
    };
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.hits
}

/// True when every element of `arr` lowers to an owned `String` in the
/// `vec![...]` literal path.
///
/// A template literal ALWAYS evaluates to a string, with or without
/// interpolations (`[`batch_data:${code}`]` in `routes/113.js` is a
/// `Vec<String>` that is later `.push()`ed), so it counts as a string element.
/// Numbers, booleans, nested objects/arrays, spread and bare identifiers do
/// not.
pub(in crate::rust_translator::stmt) fn array_literal_is_all_strings(
    arr: &oxc::ast::ast::ArrayExpression<'_>,
) -> bool {
    use oxc::ast::ast::ArrayExpressionElement as El;
    if arr.elements.is_empty() {
        // `[]` binds `&[]` (an empty StrArr slice), not a JSON vector.
        return true;
    }
    arr.elements
        .iter()
        .all(|el| matches!(el, El::StringLiteral(_) | El::TemplateLiteral(_)))
}
