//! Corpus walk: top-level function discovery, per-function slot setup
//! (`begin_fn`), body scanning (`scan_body`) and the callback-expression
//! probe. Pure move out of `infer.rs` (Q1a-5a); behaviour frozen.

use super::*;

pub(crate) enum FnNode<'b> {
    Func(&'b Function<'b>),
    Arrow(&'b ArrowFunctionExpression<'b>),
}

/// Top-level function-ish nodes of one file, keyed by binding name.
pub(crate) fn collect_top_level<'b>(
    body: &'b [Statement<'b>],
    out: &mut HashMap<String, FnNode<'b>>,
) {
    for stmt in body {
        match stmt {
            Statement::FunctionDeclaration(f) => {
                if let Some(id) = &f.id {
                    out.insert(id.name.to_string(), FnNode::Func(f));
                }
            }
            Statement::VariableDeclaration(vd) => {
                for d in &vd.declarations {
                    let Some(name) = d.id.get_identifier_name() else {
                        continue;
                    };
                    match d.init.as_ref() {
                        Some(Expression::ArrowFunctionExpression(a)) => {
                            out.insert(name.to_string(), FnNode::Arrow(a));
                        }
                        Some(Expression::FunctionExpression(f)) => {
                            out.insert(name.to_string(), FnNode::Func(f));
                        }
                        _ => {}
                    }
                }
            }
            Statement::ExportDeclaration(e) => handle_decl(&e.declaration, out),
            _ => {}
        }
    }
}

pub(super) fn handle_decl<'b>(decl: &'b Declaration<'b>, out: &mut HashMap<String, FnNode<'b>>) {
    match decl {
        Declaration::FunctionDeclaration(f) => {
            if let Some(id) = &f.id {
                out.insert(id.name.to_string(), FnNode::Func(f.as_ref()));
            }
        }
        Declaration::VariableDeclaration(vd) => {
            for d in &vd.declarations {
                let Some(name) = d.id.get_identifier_name() else {
                    continue;
                };
                match d.init.as_ref() {
                    Some(Expression::ArrowFunctionExpression(a)) => {
                        out.insert(name.to_string(), FnNode::Arrow(a));
                    }
                    Some(Expression::FunctionExpression(f)) => {
                        out.insert(name.to_string(), FnNode::Func(f));
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// P3-3c-2 (nested evidence): one nested-fn declaration found in a body.
pub(super) struct NestedFn<'b> {
    pub js_name: String,
    pub node: FnNode<'b>,
}

/// The nested-fn declarations of one function body — at ANY block depth
/// (if/for/try), never descending into a nested fn's OWN body (the caller
/// recurses per level). This mirrors the translator's `NestedDeclCollector`
/// (`nested_fn.rs`) exactly: the two hoistable spellings only — a function
/// declaration, and a BLOCK-bodied arrow on a plain identifier binding. A
/// concise-bodied arrow is an expression, not a hoistable local fn, and the
/// two sides must agree on the owner set or the artifact names miss.
/// P3-3c-2 (per-site wires): whether the access path hangs off a
/// wire-forwarder ROOT name (`resp.Results[]` → root `resp`).
fn root_is_wire(wire_roots: &std::collections::HashSet<String>, p: &str) -> bool {
    let root = p.split('.').next().unwrap_or(p);
    wire_roots.contains(root)
}

pub(super) fn collect_nested<'a>(body: &[Statement<'a>]) -> Vec<NestedFn<'a>> {
    struct C<'b> {
        out: Vec<NestedFn<'b>>,
    }
    impl<'b> Visit<'b> for C<'b> {
        fn visit_statement(&mut self, it: &Statement<'b>) {
            match it {
                Statement::FunctionDeclaration(f) => {
                    if f.id.is_some() {
                        let f = self.alloc(&**f);
                        self.out.push(NestedFn {
                            js_name: f
                                .id
                                .as_ref()
                                .map(|i| i.name.to_string())
                                .unwrap_or_default(),
                            node: FnNode::Func(f),
                        });
                    }
                }
                Statement::VariableDeclaration(vd) => {
                    for d in &vd.declarations {
                        let Some(name) = d.id.get_identifier_name() else {
                            continue;
                        };
                        let Some(Expression::ArrowFunctionExpression(a)) = d.init.as_ref() else {
                            continue;
                        };
                        if matches!(a.body, ArrowFunctionBody::FunctionBody(_)) {
                            let a = self.alloc(&**a);
                            self.out.push(NestedFn {
                                js_name: name.to_string(),
                                node: FnNode::Arrow(a),
                            });
                        }
                    }
                }
                // `alloc` extends the node references to the AST's own
                // arena lifetime ('b) — the same idiom the translator's
                // NestedDeclCollector uses.
                _ => oxc::ast_visit::walk::walk_statement(self, it),
            }
        }
        // The caller recurses into these itself — a fn's own body belongs
        // to ITS child registration, not this scan.
        fn visit_function(&mut self, _it: &Function<'b>, _flags: oxc::syntax::scope::ScopeFlags) {}
        fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'b>) {}
    }
    let mut c = C { out: Vec::new() };
    for s in body {
        c.visit_statement(s);
    }
    c.out
}

/// A placeholder initializer: the value says "nothing yet", not a type.
/// `let remark = ""` / `= {}` / `= []` / `= 0` / `= false` / `= null`.
pub(super) fn is_placeholder_init(e: &Expression<'_>) -> bool {
    match e {
        Expression::StringLiteral(l) => l.value.is_empty(),
        Expression::NumericLiteral(n) => n.value == 0.0,
        Expression::BooleanLiteral(b) => !b.value,
        Expression::NullLiteral(_) => true,
        Expression::ObjectExpression(o) => o.properties.is_empty(),
        Expression::ArrayExpression(a) => a.elements.is_empty(),
        Expression::Identifier(id) => id.name == "undefined",
        Expression::TemplateLiteral(t) => {
            t.expressions.is_empty() && {
                t.quasis
                    .iter()
                    .all(|q| q.value.cooked.as_ref().is_none_or(|c| c.is_empty()))
            }
        }
        _ => false,
    }
}

/// Parse a `function(…)` JSDoc signature into `Callback(param types)`.
///
/// `function(numberCard:NumberCard,phoneType:String)` →
/// `Callback([AnyObj, Str])`. Splits the parameter list at TOP-LEVEL commas
/// only (a nested `(id:string)=>void` parameter stays one fragment), and a
/// parameter whose type cannot be read still contributes "that position
/// exists" via ⊥ — the signature stays typed, just that arm unknown. A bare
/// `function`/`function()` has no signature to read and is handled by the
/// caller with `Callback([])`.
pub(super) fn begin_fn(
    b: &mut Builder<'_>,
    fs: &js2rust::symbol_table::FnSymbol,
    node: &FnNode<'_>,
    src: &str,
    slots_only: bool,
) {
    let (params, stmts, expr_ret, is_async, start): (
        &FormalParameters<'_>,
        Option<&[Statement<'_>]>,
        Option<&Expression<'_>>,
        bool,
        u32,
    ) = match node {
        FnNode::Func(f) => (
            &f.params,
            f.body.as_deref().map(|body| &body.statements[..]),
            None,
            f.r#async,
            f.span.start,
        ),
        FnNode::Arrow(a) => {
            let (stmts, expr) = match &a.body {
                ArrowFunctionBody::FunctionBody(body) => (Some(&body.statements[..]), None),
                // `INHERIT(Expression)` flattens every expression variant into
                // this enum, so the catch-all is the expression body.
                other => (None, Some(other.to_expression())),
            };
            (&a.params, stmts, expr, a.r#async, a.span.start)
        }
    };

    b.owner = fs.unique_name.clone();
    b.cur_fn_line = b.lines.line_of(start) as u32;
    b.locals.clear();
    b.path_slots.clear();
    // R42 (Q2 gap 8): per-function throw census — start each fn clean. The
    // collected forms are drained into InferResult at end_fn.
    b.throw_forms.clear();
    // N7b: module-level mutable bindings are file-scoped roots, present in
    // every function of the file.
    b.seed_globals();

    let doc_block = super::super::jsdoc_before(src, start).map(str::to_string);
    let doc_params = doc_block
        .as_deref()
        .map(super::super::jsdoc_params)
        .unwrap_or_default();
    let doc_ret = doc_block.as_deref().and_then(super::super::jsdoc_returns);

    if !slots_only {
        // Pass 2: re-use the slots registered in pass 1 — creating them again
        // would double the parameter count and split the type class.
        let Some(info) = b.fn_index.get(&fs.unique_name).cloned() else {
            return;
        };
        b.param_slots = info.params.clone();
        b.ret_slot = Some(info.ret);
        let names = info.param_names.clone();
        scan_body(b, fs, stmts, expr_ret, &names);
        // R42 (Q2 gap 8): drain this fn's throw-site census into the
        // owner-keyed map for InferResult.
        if !b.throw_forms.is_empty() {
            let forms = std::mem::take(&mut b.throw_forms);
            b.fn_throws.insert(fs.unique_name.clone(), forms);
        }
        // Dotted declarations of LOCAL roots need the body walk first (the
        // local gets its slot there); parameter roots were handled above.
        apply_dotted_decls(b, fs, &doc_params, &names);
        return;
    }
    b.stats.fns_with_slots += 1;
    b.param_slots.clear();

    let mut param_names = Vec::new();
    let mut param_pos = Vec::new();
    for (i, p) in params.items.iter().enumerate() {
        // A destructured parameter (`route(code, {preview})`) binds the object's
        // FIELDS as body names, and the corpus documents each field with its
        // own flat `@param` line. Registering one opaque `arg{i}` slot made
        // every field declaration unreachable (doc key vs `arg1`) and every
        // field read ⊥ — 158 of the 166 argN params in the corpus were this.
        let mut names = Vec::new();
        collect_binding_names(&p.pattern, &mut names);
        if names.is_empty() {
            names.push(format!("arg{i}"));
        }
        for name in names {
            let slot = b.new_slot(SlotRole::Param(i), &name);
            b.param_slots.push(slot);
            param_pos.push(i);
            // R46 (batch 4a): a `= null` parameter default is authoritative
            // nullability — the body's `if (x != null)` branch and the R28
            // nullable wrap turn the typed slot into `Option<T>` without any
            // call-site evidence. A non-null default (`= 0`, `= "text"`) types
            // nothing here: the slot keeps its declaration/body evidence.
            // (oxc 0.149: the default of a formal parameter lives in
            // `initializer`, not in the pattern — `AssignmentPattern` is the
            // array/object destructuring default, a different construct.)
            if matches!(p.initializer.as_deref(), Some(Expression::NullLiteral(_))) {
                b.slots[slot].nullable = true;
            }
            if slots_only {
                b.stats.params += 1;
            }
            if let Some(ty_raw) = doc_params.get(&name) {
                apply_jsdoc_decl(b, slot, &name, ty_raw, &fs.unique_name);
            }
            // Member declarations (`@param {string} extra.remark`) type a member
            // PATH, not the parameter: `extra` is a plain identifier parameter
            // and the doc key is `extra.remark`. Route each such key to its
            // Field slot so the declaration reaches the slot the body reads.
            let prefix = format!("{name}.");
            for (k, ty_raw) in doc_params.range(prefix.clone()..) {
                if !k.starts_with(&prefix) {
                    break;
                }
                let rest = &k[prefix.len()..];
                if rest.is_empty() || rest.contains('[') || rest.contains(']') {
                    continue;
                }
                let path = format!("{name}.{rest}");
                let s = b.slot_for(&path);
                apply_jsdoc_decl(b, s, &path, ty_raw, &fs.unique_name);
            }
            param_names.push(name);
        }
    }

    let ret = b.new_slot(SlotRole::Ret, &fs.js_name);
    b.ret_slot = Some(ret);
    if let Some(ty_raw) = doc_ret {
        let raw_trim = ty_raw
            .trim()
            .trim_matches('\'')
            .trim_matches('"')
            .trim_start_matches('!')
            .trim();
        let says_nothing =
            raw_trim.is_empty() || raw_trim == "*" || raw_trim.eq_ignore_ascii_case("any");
        // Only a declaration that says something is recorded as one; `{*}` /
        // `{any}` leaves the slot in the needs-jsdoc bucket.
        if !says_nothing {
            b.slots[ret].declared_raw = Some(ty_raw.clone());
            if is_union_decl(&ty_raw) {
                b.union_decls
                    .push((fs.unique_name.clone(), "ret".to_string(), ty_raw.clone()));
            }
            if is_sentinel_decl(&ty_raw) {
                b.sentinel_decls
                    .push((fs.unique_name.clone(), "ret".to_string(), ty_raw.clone()));
            }
        }
        // `@returns {any}` marks a pass-through/generic helper (`removeEmpty`
        // recursing over arrays OR objects): its own internal evidence must
        // not flow to callers — treat it like a D7 boundary, the call site
        // keeps whatever its own context proves.
        if says_nothing {
            b.dynamic.insert(fs.unique_name.clone());
        }
        let ty = jsdoc_ty(&ty_raw);
        if !matches!(ty, Ty::Unknown) {
            // Contract only; see the parameter branch for why this must not
            // enter the evidence set.
            b.slots[ret].declared = Some(ty);
            b.stats.jsdoc_slots += 1;
        }
    }
    b.fn_index.insert(
        fs.unique_name.clone(),
        FnSlotInfo {
            is_entry: fs.is_entry,
            is_async,
            params: b.param_slots.clone(),
            param_names: param_names.clone(),
            param_pos: param_pos.clone(),
            ret,
        },
    );

    // Pass 1 ends here — pass 2 branched off at the top of the function.
}

/// Dotted `@param {T} root.member` declarations whose root is a LOCAL. The
/// body walk must run first so the local owns a slot; parameter roots are
/// handled at registration time (a doc cannot invent a binding, so an
/// unknown root gets nothing).
pub(super) fn apply_dotted_decls(
    b: &mut Builder<'_>,
    fs: &js2rust::symbol_table::FnSymbol,
    doc_params: &BTreeMap<String, String>,
    param_names: &[String],
) {
    for (k, ty_raw) in doc_params {
        let Some((root, rest)) = k.split_once('.') else {
            continue;
        };
        if rest.is_empty() || rest.contains('[') || rest.contains(']') {
            continue;
        }
        if param_names.iter().any(|n| n == root) {
            continue;
        }
        if b.get_local(root).is_none() {
            continue;
        }
        let s = b.slot_for(k);
        apply_jsdoc_decl(b, s, k, ty_raw, &fs.unique_name);
    }
}

pub(crate) fn collect_binding_names(pattern: &BindingPattern<'_>, out: &mut Vec<String>) {
    match pattern {
        BindingPattern::BindingIdentifier(id) => {
            if !out.iter().any(|n| n == id.name.as_str()) {
                out.push(id.name.to_string());
            }
        }
        BindingPattern::ObjectPattern(obj) => {
            for prop in &obj.properties {
                collect_binding_names(&prop.value, out);
            }
            if let Some(rest) = &obj.rest {
                collect_binding_names(&rest.argument, out);
            }
        }
        BindingPattern::ArrayPattern(arr) => {
            for el in arr.elements.iter().flatten() {
                collect_binding_names(el, out);
            }
            if let Some(rest) = &arr.rest {
                collect_binding_names(&rest.argument, out);
            }
        }
        BindingPattern::AssignmentPattern(ap) => collect_binding_names(&ap.left, out),
    }
}

/// Projection root struct of a corpus file (`func/ai_gen.js` → `FuncAiGen`),
/// when the codegen emitted one.
pub(super) fn proj_root_for(rel: &str, proj: &Projections) -> Option<String> {
    let name = js2rust::projection::sanitize_struct_name(rel);
    proj.contains_key(&name).then_some(name)
}

/// Pass 2: combinator probe, shape scan + evidence injection, then constraints.
pub(super) fn scan_body(
    b: &mut Builder<'_>,
    fs: &js2rust::symbol_table::FnSymbol,
    stmts: Option<&[Statement<'_>]>,
    expr_ret: Option<&Expression<'_>>,
    param_names: &[String],
) {
    // Combinator detection: does the body call one of its own parameters?
    if let Some(stmts) = stmts {
        let mut probe = CallbackProbe {
            params: param_names,
            hit: false,
        };
        for stmt in stmts {
            probe.visit_statement(stmt);
        }
        if probe.hit {
            b.combinators.insert(fs.unique_name.clone());
        }
    }

    // Stage C shape scan (access chains + literal shapes), then structural
    // evidence injection BEFORE the constraint pass, so member slots exist by
    // the time `expr_ty` walks the body.
    if let Some(stmts) = stmts {
        let mut shape_probe = crate::infer::shape::ShapeProbe::new(param_names, b.wire.js.clone());
        for stmt in stmts {
            shape_probe.visit_statement(stmt);
        }
        // R15: classify dynamic-key sites now that the whole body (and so the
        // keys' own evidence) has been seen.
        shape_probe.finish();
        let shapes = std::mem::take(&mut shape_probe.out);

        // R15 second pass (Q2 gap 3): sites the scan-time evidence could not
        // classify ride along for the post-solve pass, where the key's SOLVED
        // type decides (string ⇒ object, numeric ⇒ array).
        b.dyn_key_pending
            .extend(shapes.dyn_key_pending.iter().cloned());

        // Path with members observed on it → the value is a struct.
        // P3-3c-2 (per-site wires): a path rooted at a wire-forwarder
        // response (`await golang(...)`'s local) names a PER-SITE struct —
        // every such name is recorded for the canon pass to skip, or two
        // endpoints' same-named fields would be merged into one wire by
        // field-set equality alone.
        for p in &shapes.known_paths {
            let slot = b.slot_for(p);
            if shapes.paths.get(p).is_some_and(|fields| !fields.is_empty()) {
                let name = b.struct_name(p);
                if root_is_wire(&shapes.wire_roots, p) {
                    b.wire_structs.insert(name.clone());
                }
                b.add_evidence(slot, Ty::Obj(name.clone()));
                let fields = shapes.paths.get(p).cloned().unwrap_or_default();
                b.structs.entry(name).or_default().extend(fields);
            }
            if shapes.array_paths.contains(p) {
                // Element type from static evidence: strings on elements →
                // Vec<String>, member access on elements → Vec<struct>, else
                // Vec<⊥>.
                let elem_path = format!("{p}[]");
                let elem_ty = if shapes.string_paths.contains(&elem_path) {
                    Ty::Str
                } else if shapes
                    .paths
                    .get(&elem_path)
                    .is_some_and(|fields| !fields.is_empty())
                {
                    let elem_struct = b.struct_name(&elem_path);
                    if root_is_wire(&shapes.wire_roots, p) {
                        b.wire_structs.insert(elem_struct.clone());
                    }
                    Ty::Obj(elem_struct)
                } else {
                    Ty::Unknown
                };
                b.add_evidence(slot, Ty::Array(Box::new(elem_ty)));
            }
            // Strong string evidence (string-only methods). A path proven to
            // be BOTH string and array keeps both → a real conflict.
            if shapes.string_paths.contains(p) {
                b.add_evidence(slot, Ty::Str);
            }
        }
        // Literal evidence (scalar member types, nested objects, arrays).
        for (p, ev) in &shapes.literal_evidence {
            let ty = match ev {
                crate::infer::shape::LitEv::Scalar(t) => t.clone(),
                crate::infer::shape::LitEv::NestedObj => {
                    let name = b.struct_name(p);
                    // register even when the literal is `{}` — an empty field
                    // set must be joinable (subset rule) instead of missing
                    b.structs
                        .entry(name.clone())
                        .or_default()
                        .extend(shapes.paths.get(p).cloned().unwrap_or_default());
                    Ty::Obj(name)
                }
                crate::infer::shape::LitEv::Array => Ty::Array(Box::new(Ty::Unknown)),
            };
            let slot = b.slot_for(p);
            b.add_evidence(slot, ty);
        }

        // Case-driven evidence (decision tree ②③): a strict-equality literal
        // or an arithmetic operand fixes a scalar type. Hard evidence, so a
        // genuine mismatch still joins to a conflict.
        for (p, ty) in &shapes.use_evidence {
            let slot = b.slot_for(p);
            b.add_evidence(slot, ty.clone());
        }
        // ④ Nullability (`??` / `?.` / `== null`): the class becomes
        // `Option<inner present>` only after its inner type is known.
        for p in &shapes.nullable_paths {
            let slot = b.slot_for(p);
            b.slots[slot].nullable = true;
        }

        // Projection layer (D1 §3.4): a field path is typed by
        //   1. this file's schema-expanded struct (exact, preferred), else
        //   2. the GLOBAL projection field table when the name has exactly one
        //      type across all schema structs (unambiguous only).
        // Neither hit leaves the slot untouched — never guessed.
        //
        // R36: the file-root EXACT resolution is scoped to PER-CALLER roots
        // (`shapes.per_caller_roots`): a transport wrapper's result (`order =
        // await load(code, fields)` — the shape follows THIS file's query) or
        // a member/alias of one (`data = queryOrderResp.q?.[0]`). Any other
        // root hangs off a BUSINESS callee (`payDetailResp = await
        // payDetail(…)` — the answer shape is the callee's own, and R36's
        // JSON.parse→Object lets the callee prove it from its body); resolving
        // THAT root against the file root is a same-name guess about a
        // different data source and goes to the approx-marked global fallback.
        // Unscoped, it leaked `payDetailResp.status` → the order query's
        // `status` facet as REAL evidence and manufactured `Obj ⊔ i64`.
        for p in &shapes.known_paths {
            let mut segs: Vec<&str> = p.split('.').collect();
            if segs.len() < 2 {
                continue;
            }
            let root_name = segs.remove(0); // the root value itself is not a schema field
            // `x[].f` — the element marker is not a field name. Strip it and
            // let resolve_path DESCEND through the element type: the
            // projection table records the container as `Vec<Elem>` (or
            // `Option<Vec<Elem>>`), and `descend` unwraps both, so the
            // element's fields resolve exactly like an object's. A resolve
            // hit proves the table really models this path as an array of
            // structs; a miss leaves the slot untouched as always. The
            // EVIDENCE still lands on the original `x[].f` slot — the marker
            // is display/shaper notation, not a different slot.
            if let Some(last) = segs.last_mut() {
                if crate::infer::shape::is_builtin_prop(last.trim_end_matches("[]")) {
                    continue;
                }
            }
            let seg_owned: Vec<String> = segs
                .iter()
                .map(|s| s.trim_end_matches("[]").to_string())
                .collect();
            // Two levels: the file's own projection root is EXACT (R36: only
            // for per-caller roots — see the comment above); the global
            // field-name table is a fallback guess — a same-named field in an
            // unrelated schema struct (business `level: "0"` vs some Int
            // `level`) must never outvote real literal evidence, so the
            // fallback is marked approx (yields on conflict).
            let exact = if shapes.per_caller_roots.contains(root_name) {
                b.proj_root.clone().and_then(|root| {
                    crate::infer::project::resolve_path(&b.proj, &root, &seg_owned)
                })
            } else {
                None
            };
            let resolved = match exact {
                Some(ty) => Some((ty, false)),
                None => seg_owned
                    .last()
                    .and_then(|last| b.global.get(last.as_str()))
                    .and_then(|ts| (ts.len() == 1).then(|| (ts[0].clone(), true))),
            };
            if let Some((mut ty, approx)) = resolved {
                // An element path's SLOT holds an ELEMENT (the shape layer
                // types `x[]` as the element struct). When the path ends at
                // the marker segment itself, resolve yields the CONTAINER
                // (`Option<Vec<Obj>>`); unwrap to the element — nullability
                // of the array belongs to the container slot, not the
                // element. The count is the TRAILING segment's markers only:
                // a `[]` earlier in the path (`x[].a`, the callback and
                // indexed forms) marks a layer descend ALREADY unwrapped as
                // resolve walked through it — stripping that again typed
                // `x[].a` (an array-of-struct field) as the bare struct and
                // conflicted with the shape side's own lift (routes/22
                // attr_list: `Vec<Obj(..)>` vs `Obj(..)` on one slot).
                // A scalar leaf carries nothing to strip and is a no-op.
                let tail_markers = p
                    .rsplit('.')
                    .next()
                    .map(|last| last.matches("[]").count())
                    .unwrap_or(0);
                ty = crate::infer::project::elem_ty(ty, tail_markers);
                // S1: an EXACT resolution whose leaf is a struct-typed value
                // pairs the corpus-side shape of this path (from access-chain
                // + literal evidence) with the schema-side projection struct
                // that resolves to it, so the alignment pass can compare the
                // two field sets. Exact only — the global fallback resolved
                // the LEAF FIELD by name, which knows nothing about the
                // enclosing shape's schema identity.
                if !approx {
                    if let Some(pname) = proj_obj_name(&ty) {
                        b.align_candidates.push(AlignCandidate {
                            owner: b.owner.clone(),
                            infer_name: b.struct_name(p),
                            proj_name: pname.to_string(),
                            path: p.clone(),
                        });
                    }
                }
                let slot = b.slot_for(p);
                let ev_idx = b.slots[slot].evidence.len();
                b.add_evidence(slot, ty.clone());
                b.proj_evs.push((slot, ev_idx, root_name.to_string()));
                if approx {
                    b.slots[slot].mark_approx();
                }
                b.stats.proj_evidence += 1;
            }
        }
    }

    // A statement-body function that never executes a `return` implicitly
    // returns undefined — per the ECMA completion semantics. Leaving it at ⊥
    // made 77 corpus functions look like they needed a JSDoc when the answer
    // was already in the code. This is real evidence, like a bare `return;`,
    // so a `@returns {T}` declaration contradicted by it stays a mismatch.
    b.saw_return = false;
    if let Some(stmts) = stmts {
        for stmt in stmts {
            b.visit_statement(stmt);
        }
        if !b.saw_return {
            if let Some(ret) = b.ret_slot {
                b.add_evidence(ret, Ty::Void);
            }
        }
    }
    // `() => expr` is an implicit return.
    if let Some(expr) = expr_ret {
        if let Some(ret) = b.ret_slot {
            let ty = b.expr_ty(expr);
            b.constrain(ret, ty);
        }
    }
    // A member type projected off a root that itself solved to a D7
    // approximation (`const r = await hostCall(); r.f`) is a guess riding on
    // a guess: downgrade that single evidence so it fills gaps but never
    // accuses the corpus. Runs after the body walk, where the root's
    // approximation flag is known.
    let proj_evs = std::mem::take(&mut b.proj_evs);
    for (slot, k, root) in proj_evs {
        let root_approx = b
            .get_local(&root)
            .map(|l| b.slots[l].approx)
            .unwrap_or(false);
        if root_approx && k < b.slots[slot].approx_ev.len() {
            b.slots[slot].approx_ev[k] = true;
        }
    }
    b.ret_slot = None;
}

/// Detects `fn(...) { return cb(...) }`-style wrappers.
struct CallbackProbe<'a> {
    params: &'a [String],
    hit: bool,
}

impl<'a, 'b> Visit<'b> for CallbackProbe<'a> {
    fn visit_call_expression(&mut self, it: &CallExpression<'b>) {
        if let Expression::Identifier(id) = &it.callee {
            if self.params.iter().any(|p| p == id.name.as_str()) {
                self.hit = true;
                return;
            }
        }
        oxc::ast_visit::walk::walk_call_expression(self, it);
    }
    fn visit_function(&mut self, _it: &Function<'b>, _flags: oxc::syntax::scope::ScopeFlags) {}
    fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'b>) {}
}
