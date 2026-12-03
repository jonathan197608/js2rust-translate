// for-of / for-in lowering plus the shared for-of body emitter and the private for_of_iterate core. Moved verbatim from loop_stmt.rs.
use super::super::*;
use super::*;

/// Translate a `for (const x of <iterable>) { ... }` statement (M2 batch6).
///
/// The corpus shows four iterable shapes; each maps to a Rust for-loop with
/// the element bound under the JS name:
///
/// 1. `Vec<String>` local (113.js `phoneList`) — `for x in &list` (element
///    `&String`, bound as VarKind::Str so template interpolation / host
///    `&str` args deref-coerce).
/// 2. `Option<Vec<String>>` local (OptStrArr route param) — guard with
///    `if let Some(list) = x.as_deref() { for item in list ... }` (element
///    `&String`).
/// 3. `Option<Vec<T>>` projection list (26.js `bk_staff_code_list`,
///    `[String!]`) — `if let Some(list) = x.as_ref() { for item in list ... }`
///    (element `&String` for String lists; struct lists bind the element as
///    CardJson so member chains resolve).
/// 4. JSON array on a serde_json::Value local (148.js `query_resp.q`,
///    `extra.file_list`) — `if let Some(list) = root.get("q")...as_array()`
///    (element `&Value`, bound as CardJson).
pub(in crate::rust_translator::stmt) fn translate_for_of_stmt(
    for_of: &ForOfStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    use oxc::ast::ast::ForStatementLeft;

    if for_of.r#await {
        return Err(TranslateError::unsupported(
            "for_await",
            "M1: for await unsupported",
        ));
    }
    // `for (const [k, v] of Object.entries(obj))` — the corpus's single
    // destructuring loop form (P1.12). Lowered to a `map.iter()` walk so
    // both bindings are direct references into the object (no per-pair
    // `json!([k, v])` allocation that the generic `Object.entries`
    // expression would build).
    if let Some((key_name, val_name)) = pair_pattern_names(&for_of.left) {
        if let Some(entries_arg) = object_entries_arg(&for_of.right) {
            return translate_object_entries_loop(
                &key_name,
                &val_name,
                entries_arg,
                &for_of.body,
                ctx,
                scope,
                fields_literal,
            );
        }
    }
    // Left: `const x` / `let x` — single identifier binding.
    //
    // N19/G2: an OBJECT pattern (`for (const {key, data} of targets)`,
    // routes/54.js) binds one local per property of the JSON element. The
    // element keeps an internal name and each property is read from it.
    let mut destructure_props: Vec<(String, String)> = Vec::new();
    let elem = match &for_of.left {
        ForStatementLeft::VariableDeclaration(decl) if decl.declarations.len() == 1 => {
            let id = &decl.declarations[0].id;
            match id {
                BindingPattern::BindingIdentifier(bid) => bid.name.to_string(),
                BindingPattern::ObjectPattern(op) => {
                    for bp in &op.properties {
                        let field = match &bp.key {
                            PropertyKey::StaticIdentifier(sid) => sid.name.to_string(),
                            PropertyKey::StringLiteral(s) => s.value.to_string(),
                            _ => {
                                return Err(TranslateError::unsupported(
                                    "for_of_left_form",
                                    "computed property key in pattern",
                                ));
                            }
                        };
                        let BindingPattern::BindingIdentifier(bid) = &bp.value else {
                            return Err(TranslateError::unsupported(
                                "for_of_left_form",
                                "nested pattern in for-of left",
                            ));
                        };
                        destructure_props.push((bid.name.to_string(), field));
                    }
                    format!("__forof_elem_{}", for_of.span.start)
                }
                _ => {
                    return Err(TranslateError::unsupported(
                        "for_of_left_form",
                        "destructuring",
                    ));
                }
            }
        }
        _ => {
            return Err(TranslateError::unsupported(
                "for_of_left_form",
                "left is not a single variable declaration",
            ));
        }
    };

    // N19/G2: the destructured property bindings. The element is a JSON
    // value, so each property is a `.get(..)` read; the locals are
    // declared in the enclosing scope so the body sees them.
    let destructure_bindings = if destructure_props.is_empty() {
        String::new()
    } else {
        let mut binds = String::new();
        for (name, field) in &destructure_props {
            scope.declare(name, VarKind::JsonValue);
            // Unused-mut kill: the per-property slot needs `mut` only when
            // the body reassigns or writes through it after the loop head
            // (the loop itself is the decl site).
            let kw = if ctx.js_mut_needed_at(name, for_of.span.start) {
                "let mut"
            } else {
                "let"
            };
            binds.push_str(&format!(
                "{kw} {n} = {e}.get(\"{f}\").cloned().unwrap_or(serde_json::Value::Null); ",
                n = ctx.rust_name(name),
                e = ctx.rust_name(&elem),
                f = field
            ));
        }
        binds
    };

    // Iterable expression: the `right` of the for-of.
    let right = &for_of.right;

    // JSON chain on a Value local: `query_resp.q` / `extra.file_list` —
    // the receiver is a JsonValue/CardJson/Extra local; rebuild the chain
    // as a `.get(...).and_then(|v| v.as_array())` guard and bind elements
    // as &Value (CardJson).
    if let Some((root, links)) = crate::rust_translator::expr::member_chain_root_links(right) {
        if !links.is_empty() {
            let root_kind = scope.lookup(&root);
            if matches!(
                root_kind,
                Some(VarKind::JsonValue)
                    | Some(VarKind::CardJson)
                    | Some(VarKind::CardJsonOwned)
                    | Some(VarKind::Extra)
            ) {
                // `extra.file_list?.length` etc. not needed here; the for-of
                // receiver must be the ARRAY itself — keep the .get() chain
                // WITHOUT the trailing .length link (a bare field access).
                // Use the REF (borrowed) chain: the guard closure
                // `|v| v.as_array()` must NOT return a reference to a local
                // owned clone (E0515); root.get("k") is Option<&Value> and
                // as_array() borrows that, staying valid. An `&Value`
                // lib-fn param (the ref-set) is ALSO a reference root —
                // the borrowed builder passes it BARE.
                let keep = if matches!(root_kind, Some(VarKind::CardJson))
                    || (matches!(root_kind, Some(VarKind::JsonValue)) && scope.is_ref(&root))
                {
                    // The root is already a `&Value` reference.
                    crate::rust_translator::expr::build_json_value_chain_ref_borrowed(&root, &links)
                } else {
                    crate::rust_translator::expr::build_json_value_chain_ref(&root, &links)
                };
                let guard = format!(
                    "if let Some(list) = {}.and_then(|v| v.as_array()) {{\n    for {} in list {{",
                    keep,
                    ctx.rust_name(&elem)
                );
                return emit_for_of_body(
                    &guard,
                    &elem,
                    &for_of.body,
                    VarKind::CardJson,
                    ctx,
                    scope,
                    fields_literal,
                );
            }
        }
    }

    // Other iterables: translate the expression and dispatch on its static
    // type. Note `(arr || [])` on a nullable list is a LogicalExpression;
    // translate_logical handles OptList/OptStrArr + [] -> same list type.
    // All string-list branches iterate with `.iter().map(|s| s.to_string())`
    // so the element is an owned `String` — this works uniformly for
    // `Vec<String>` (113.js), `&[&str]` slices (113.js phoneList) and
    // `&[String]` (StrArrRef), and the body binds the element as VarKind::Str
    // (host-call marshalling expects an owned String behind `&elem`).
    let v = translate_expr(right, ctx, scope)?;
    // Strip the leading slice `&` instead of parenthesizing: a method
    // call on the array auto-refs to the slice (same element shape),
    // while `(&[..]).iter()` re-borrows a reference — clippy
    // needless_borrow on the generated output. A bare `vec![...]`
    // literal is also collapsed to `[...]` (clippy::useless_vec).
    let it = |base: &String| -> String {
        let stripped = base.strip_prefix('&').unwrap_or(base.as_str());
        crate::rust_translator::expr::vec_lit_as_slice(stripped)
    };
    for_of_iterate(
        v,
        elem,
        destructure_bindings,
        it,
        ctx,
        scope,
        fields_literal,
        for_of,
    )
}

#[allow(clippy::too_many_arguments)]
fn for_of_iterate(
    v: JsValue,
    elem: String,
    destructure_bindings: String,
    it: impl Fn(&String) -> String,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
    for_of: &ForOfStatement<'_>,
) -> Result<String, TranslateError> {
    match v.ty {
        // Vec<String> local or &[&str] slice (113.js) — iterate owned Strings.
        JsType::VecStr => {
            let guard = format!(
                "for {} in {}.iter().map(|s| s.to_string()) {{",
                ctx.rust_name(&elem),
                it(&v.code)
            );
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                VarKind::Str,
                ctx,
                scope,
                fields_literal,
            )
        }
        // StrArrRef from `(arr || [])` — `&[String]` slice; iterate owned.
        JsType::StrArrRef => {
            let guard = format!(
                "for {} in {}.iter().map(|s| s.to_string()) {{",
                ctx.rust_name(&elem),
                it(&v.code)
            );
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                VarKind::Str,
                ctx,
                scope,
                fields_literal,
            )
        }
        // Str local iterated directly: JS `for (const c of s)` and — far
        // more common in the corpus — `for (const p of s.split(","))`. The
        // split produces a Vec<&str>/Vec<String>; iterate owned Strings so
        // the body binds them as VarKind::Str.
        JsType::Str => {
            let guard = format!(
                "for {} in {}.split(',').map(|s| s.to_string()) {{",
                ctx.rust_name(&elem),
                it(&v.code)
            );
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                VarKind::Str,
                ctx,
                scope,
                fields_literal,
            )
        }
        // OptStr iterable: `for (const p of maybeStr.split(","))` where the
        // receiver is a nullable param/local. JS would THROW on null; the
        // corpus guards (`if (!blackInfoValue) return ""`) so the empty
        // string default is unreachable in practice and keeps the type
        // closed. `split("")` yields [""] — one empty element, matching JS
        // `"".split(",")`. The json-leaf variant above takes precedence
        // (its Option statically hides a runtime ARRAY).
        JsType::OptStr if v.json_leaf_truthy.is_none() => {
            let guard = format!(
                "for {} in {}.as_deref().unwrap_or(\"\").split(',').map(|s| s.to_string()) {{",
                ctx.rust_name(&elem),
                v.code
            );
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                VarKind::Str,
                ctx,
                scope,
                fields_literal,
            )
        }
        // OptStrArr local: Option<Vec<String>> — as_deref() guard.
        // A slice VIEW of the same JS shape (`(p || [])` on an `OptStrArr`
        // param) is `Option<&[String]>`, which has no `.as_deref()` — own it
        // first so both reach the same `Option<Vec<String>>` adapter.
        JsType::OptStrArr => {
            let list_code = if v.ty == JsType::StrArrRef {
                crate::rust_translator::expr::own_slice_view(&v.code)
            } else {
                v.code.clone()
            };
            let guard = format!(
                "if let Some(list) = {}.as_deref() {{\n    for {} in list.iter().map(|s| s.to_string()) {{",
                list_code,
                ctx.rust_name(&elem)
            );
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                VarKind::Str,
                ctx,
                scope,
                fields_literal,
            )
        }
        // OptList: Option<Vec<T>> — as_ref() guard. String-list elements
        // iterate as owned Strings; a STRUCT list iterates by reference with
        // the loop var bound as ClosureElemRef, so member access on it runs the
        // projection walk (`for (const value of item.attr_list)` then
        // `value.crm_req_code` → `value.crm_req_code.clone()`, an
        // `Option<String>`) instead of being rejected.
        JsType::OptList => {
            if let Some((src_root, path)) = v.elem_chain.clone() {
                // `(order.accept_complete_values || [])` produces a SLICE VIEW
                // (`Option<&[T]>`) even for a `[T!]!` field — `.as_ref()`
                // would ask `Vec<T>` for `AsRef<Option<_>>`. Own it first so
                // the guard's type matches the `Option<Vec<T>>` shape.
                let list_code = if v.slice_view {
                    crate::rust_translator::expr::own_slice_view(&v.code)
                } else {
                    v.code.clone()
                };
                let guard = if v.non_null_list && !v.slice_view {
                    format!("for {} in {}.iter() {{", ctx.rust_name(&elem), list_code)
                } else {
                    format!(
                        "if let Some(list) = {}.as_ref() {{\n        for {} in list.iter() {{",
                        list_code,
                        ctx.rust_name(&elem)
                    )
                };
                return emit_for_of_body(
                    &guard,
                    &elem,
                    &for_of.body,
                    VarKind::ClosureElemRef {
                        root: src_root,
                        path,
                    },
                    ctx,
                    scope,
                    fields_literal,
                );
            }
            let guard = format!(
                "if let Some(list) = {}.as_ref() {{\n    for {} in list.iter().map(|s| s.to_string()) {{",
                v.code,
                ctx.rust_name(&elem)
            );
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                VarKind::Str,
                ctx,
                scope,
                fields_literal,
            )
        }
        // Dynamic-JSON array iteration: `for (const item of resp.list)` —
        // the chain leaf is a JSON ARRAY at runtime (L4). Iterate owned
        // Values; the element binds as a JsonValue local so member access
        // goes through the JSON walker (`item.offerName`).
        JsType::Json | JsType::Any => {
            let guard = format!(
                "for {} in {}.as_array().map_or(Vec::new(), |a| a.clone()) {{",
                ctx.rust_name(&elem),
                v.code
            );
            let guard = format!("{}{}", guard, destructure_bindings);
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                VarKind::JsonValue,
                ctx,
                scope,
                fields_literal,
            )
        }
        // Vec<serde_json::Value> (filter/map result local): iterate owned.
        JsType::JsonVec => {
            // B5d pass 7: a TEMPORARY (non-variable) iteration source is
            // consumed once — `.into_iter()` yields the same owned values
            // and drops the useless `iter().cloned()` (clippy
            // unnecessary_clone / cloned).
            // B5d pass 8: a bare-identifier VARIABLE qualifies too when the
            // borrow/use analysis proves the loop is its LAST use —
            // `ctx.for_of_consume` (scan/borrow_use.rs: no references at/
            // after the body start, declaration inside every enclosing
            // loop and closure). Otherwise the identifier keeps
            // `iter().cloned()`: it may be borrowed again later, so the
            // clone stays load-bearing (no ownership loss). A borrowed
            // view (slice_view) never moves.
            let is_ident =
                crate::rust_translator::jsvalue::is_rust_identifier(v.code.trim()) && !v.slice_view;
            let consume = is_ident
                && ctx
                    .for_of_consume
                    .borrow()
                    .contains(&(for_of.span.start, for_of.span.end));
            // B6d (cloned): a non-consumed VARIABLE source cannot move
            // (later uses borrow it), but its loop body only ever BORROWS
            // each element — clippy `unnecessary_cloned` on the emitted
            // `.iter().cloned()`. A `.iter()` borrow yields the same
            // `&Value` the body reads (member chains auto-derive the
            // borrowed-root `g(elem, ..)` via the CardJson binding instead
            // of `g(&elem, ..)`), so the clone is dropped with no ownership
            // loss. Bound as CardJson (a `&Value` element reference).
            let borrow_elem = is_ident && !consume;
            let iter = if !is_ident || consume {
                format!("{}.into_iter()", v.code)
            } else if borrow_elem {
                format!("{}.iter()", v.code)
            } else {
                format!("{}.iter().cloned()", v.code)
            };
            let bind_kind = if borrow_elem {
                VarKind::CardJson
            } else {
                VarKind::JsonValue
            };
            let guard = format!("for {} in {iter} {{", ctx.rust_name(&elem));
            let guard = format!("{}{}", guard, destructure_bindings);
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                bind_kind,
                ctx,
                scope,
                fields_literal,
            )
        }
        // JSON-leaf chain (Option<String> statically, an ARRAY at runtime —
        // control_product_to_sale `for (const item of salesProductsList)`).
        // Iterate the kept Value's array elements.
        JsType::OptStr if v.json_leaf_truthy.is_some() => {
            let keep = v.json_leaf_truthy.as_ref().unwrap();
            let guard = format!(
                "for {} in ({}).as_array().map_or(Vec::new(), |a| a.clone()) {{",
                elem, keep
            );
            let guard = format!("{}{}", guard, destructure_bindings);
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                VarKind::JsonValue,
                ctx,
                scope,
                fields_literal,
            )
        }
        // Option<Value> (unknown-leaf chain local): borrow-and-iterate.
        JsType::OptJson => {
            let guard = format!(
                "if let Some(arr) = {}.as_ref().and_then(|v| v.as_array()) {{\n    for {} in arr.iter().cloned() {{",
                v.code,
                ctx.rust_name(&elem)
            );
            let guard = format!("{}{}", guard, destructure_bindings);
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                VarKind::JsonValue,
                ctx,
                scope,
                fields_literal,
            )
        }
        // String-literal array (`for (const t of ["a","b","c"])` — the
        // corpus's own list of fail-strategy names). The literal is a
        // borrowed `&[&str]`; iterate owned Strings so the body binds a Str.
        JsType::StrArr => {
            let guard = format!(
                "for {} in {}.iter().map(|s| (*s).to_string()) {{",
                ctx.rust_name(&elem),
                it(&v.code)
            );
            emit_for_of_body(
                &guard,
                &elem,
                &for_of.body,
                VarKind::Str,
                ctx,
                scope,
                fields_literal,
            )
        }
        _ => Err(TranslateError::unsupported(
            "for_of_iterable",
            format!("iterable is {}", v.ty.name()),
        )),
    }
}

/// `for (const k in obj)` — iterate the OWN keys of a JSON object.
///
/// Order caveat: serde_json's default `Map` is a `BTreeMap`, so keys come out
/// sorted rather than in JS insertion order. Every corpus use is
/// order-insensitive (`objectToScript` builds a GraphQL input field set,
/// `getPushAIValue` copies keys onto another object, `flattenFieldMapping`
/// builds a lookup, `orderEQ` compares key sets), so the difference is not
/// observable. A future order-dependent use would need `preserve_order` on
/// serde_json.
///
/// The keys are SNAPSHOT before the loop: bodies delete keys or mutate the
/// object (`delete obj[key]` in `531触客成功`), which would otherwise fight
/// the immutable borrow behind `as_object()`.
pub(in crate::rust_translator::stmt) fn translate_for_in_stmt(
    for_in: &ForInStatement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    use oxc::ast::ast::ForStatementLeft;

    let key_name = match &for_in.left {
        ForStatementLeft::VariableDeclaration(decl) if decl.declarations.len() == 1 => decl
            .declarations[0]
            .id
            .get_identifier_name()
            .map(|n| n.to_string()),
        _ => None,
    }
    .ok_or_else(|| {
        TranslateError::unsupported(
            "for_in_left_form",
            "left is not a single identifier binding",
        )
    })?;

    let recv = translate_expr(&for_in.right, ctx, scope)?;
    // The receiver must be a JSON OBJECT at runtime, or an ARRAY whose
    // `for..in` yields its INDEX keys. `OptJson` is an unknown
    // member chain (`orderData[k].steps`), `OptStr` with a kept Value is a
    // JSON leaf that statically looks like a string.
    let keys_code = match recv.ty {
        JsType::Json | JsType::Any => format!(
            "({}).as_object().map(|m| m.keys().cloned().collect::<Vec<String>>()).unwrap_or_default()",
            recv.code
        ),
        JsType::OptJson => {
            // A bare owned local (`let resultItem: Option<Value> = ...`) is
            // consumed by `unwrap_or` — the loop body may still read the
            // source (`getPushAIValue` reads `resultItem[key]` inside), so
            // clone it. Chain expressions are temporaries; moving is fine.
            let inner = crate::rust_translator::expr::clone_if_bare_ident(&recv.code);
            format!(
                "({inner}).unwrap_or(serde_json::Value::Null).as_object().map(|m| m.keys().cloned().collect::<Vec<String>>()).unwrap_or_default()",
                inner = inner
            )
        }
        JsType::OptStr if recv.json_leaf_truthy.is_some() => format!(
            "({}).as_object().map(|m| m.keys().cloned().collect::<Vec<String>>()).unwrap_or_default()",
            recv.json_leaf_truthy.clone().unwrap_or_default()
        ),
        // N18b: `for (const k in array)` — JS enumerates the array's index
        // keys as strings ("0", "1", …), not its elements
        // (create_workbench531).
        JsType::VecStr | JsType::StrArr | JsType::StrSet | JsType::StrArrRef => format!(
            "(0..({}).len()).map(|__i| __i.to_string()).collect::<Vec<String>>()",
            recv.code
        ),
        _ => {
            return Err(TranslateError::unsupported(
                "for_in_iterable",
                format!(
                    "iterable is {} (`{}` at L{})",
                    recv.ty.name(),
                    recv.code,
                    line_of(ctx.source, for_in.right.span().start)
                ),
            ));
        }
    };

    let n = ctx.loop_counter.get();
    ctx.loop_counter.set(n + 1);
    let guard = format!(
        "let __keys_{n}: Vec<String> = {keys};\n    for {key} in __keys_{n} {{",
        keys = keys_code,
        key = ctx.rust_name(&key_name),
    );
    emit_for_of_body(
        &guard,
        &key_name,
        &for_in.body,
        VarKind::Str,
        ctx,
        scope,
        fields_literal,
    )
}

/// Emit the `for` loop skeleton + body for a for-of statement.
///
/// `guard` is the opening line(s): either a plain `for x in list {` or an
/// `if let Some(list) = ... {` + `for x in list {` pair (caller passes the
/// full leading text, already indented).  `bind_kind` is the VarKind bound
/// to `left`; the loop body statements are translated in a fresh scope with
/// `left` declared.
pub(in crate::rust_translator::stmt) fn emit_for_of_body(
    guard: &str,
    left: &str,
    body: &Statement<'_>,
    bind_kind: VarKind,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    let mut out = String::new();
    // N22: a pending JS label (`outFor: for ...`) binds the Rust label to
    // the `for` keyword inside the guard. The generated guard never
    // contains the word `for` except as the loop keyword itself.
    let js_label = ctx.pending_loop_label.borrow_mut().take();
    // N24: with no JS label the loop still carries a generated Rust label:
    // a bare `continue`/`break` in the body (which must be labeled to
    // diverge through a try's labeled block, core.rs) resolves against it
    // ON THE FOR ITSELF — `continue` there is the next element, the true
    // JS semantics (the old `'__loop_N: loop { for .. ; break }` wrapper
    // sent it back to the wrapper head, which re-collected the keys).
    let n = ctx.loop_counter.get();
    ctx.loop_counter.set(n + 1);
    let rust_label = js_label.clone().unwrap_or_else(|| format!("__loop_{}", n));
    let guard_owned_mut;
    let guard = if loop_body_writes_elem(body, left) {
        guard_owned_mut = guard.replacen(
            &format!("for {} in", ctx.rust_name(left)),
            &format!("for mut {} in", ctx.rust_name(left)),
            1,
        );
        guard_owned_mut.as_str()
    } else {
        guard
    };
    let guard_owned;
    let guard = if let Some(l) = &js_label {
        guard_owned = guard.replacen("for ", &format!("'{}: for ", l), 1);
        guard_owned.as_str()
    } else {
        // Same insertion point as the js_label arm (the for keyword — a
        // leading `'L:` must never land on a wrapping if-let guard).
        guard_owned = guard.replacen("for ", &format!("'{}: for ", rust_label), 1);
        guard_owned.as_str()
    };
    out.push_str(&format!("{}\n", guard));

    scope.push();
    scope.declare(left, bind_kind);
    // The emitted `for elem in list` is a real Rust loop: `break`/`continue`
    // in the body bind to it. N24: the loop carries a generated Rust label —
    // a continue/bare break inside a try must name it (a bare form cannot
    // diverge through the try's labeled block).
    ctx.loop_stack.borrow_mut().push(Breakable::Loop {
        break_label: None,
        continue_label: None,
        js_label,
        rust_label: Some(rust_label.clone()),
    });

    // Re-indent the body: translate_stmt emits 4-space lines; the for body
    // is nested one level deeper (8 spaces).
    let reindent = |inner: &str, out: &mut String| {
        for line in inner.lines() {
            let trimmed = line.strip_prefix("    ").unwrap_or(line);
            out.push_str("    ");
            out.push_str(trimmed);
            out.push('\n');
        }
    };
    match body {
        Statement::BlockStatement(block) => {
            let inner = translate_stmt_seq(&block.body, ctx, scope, fields_literal)?;
            reindent(&inner, &mut out);
        }
        other => {
            let inner = translate_stmt(other, ctx, scope, fields_literal)?;
            reindent(&inner, &mut out);
        }
    }
    scope.pop();
    ctx.loop_stack.borrow_mut().pop();

    // Close the loop, then (if the guard was an if-let) the guard block.
    if guard.contains("if let Some") {
        out.push_str("    }\n    }\n");
    } else {
        out.push_str("    }\n");
    }
    // N24 rework: the wrapper loop is GONE. The old form kept a
    // `'label: loop { guard-for; break }` shell alive whenever the body
    // referenced the loop's labels — but the label now sits on the `for`
    // itself, so `break '{label}` exits the iteration loop and
    // `continue '{label}` takes the NEXT element (the JS semantics; the
    // shell sent continue back to a keys re-collection). The trailing
    // unconditional `break` that made the shell single-pass also
    // disappeared — that is exactly what clippy never_loop was reporting
    // on every retained shell. Scope the guard's let-bindings in a plain
    // block; an EMPTY body folds to nothing (the guard's side-effecting
    // keys expression is dropped with it, same as before).
    if out.trim().is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("{{\n{}    }}\n", out))
    }
}

#[cfg(test)]
mod n24_label_tests {
    use super::*;
    use crate::rust_translator::env::VarKind;
    use crate::rust_translator::stmt::translate_stmt;
    use oxc::allocator::Allocator;
    use oxc::ast::ast::Statement;
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    /// Translate `src`'s single top-level statement with the given locals
    /// pre-declared (statement-level entry — the loop label plumbing runs
    /// through translate_stmt's LabeledStatement dispatch, just like a
    /// real route body).
    fn translate_stmt_js(src: &str, locals: &[(&str, VarKind)]) -> String {
        let allocator = Allocator::default();
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let ret = Parser::new(&allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "parse: {:?}", ret.diagnostics);
        let stmt: &Statement = ret.program.body.first().expect("one statement");
        let ctx = RouteCtx::new("routes/probe.js", src, None);
        let mut scope = Scope::new();
        for (n, k) in locals {
            scope.declare(n, k.clone());
        }
        translate_stmt(stmt, &ctx, &mut scope, &None).expect("translate")
    }

    #[test]
    fn for_of_bare_break_carries_the_loop_label_no_shell() {
        // N24: the generated label sits ON the `for` — a bare `break` in
        // the body emits `break '__loop_0` and resolves against the
        // iteration loop itself. No `'..: loop { .. ; break }` wrapper
        // (the never_loop source — every such shell was a clippy error).
        let out = translate_stmt_js(
            r#"for (const x of list) { if (x == "a") { break; } }"#,
            &[("list", VarKind::VecStr)],
        );
        assert!(out.contains("'__loop_0: for x in"), "{out}");
        assert!(out.contains("break '__loop_0;"), "{out}");
        assert!(!out.contains(": loop {"), "{out}");
    }

    #[test]
    fn for_of_bare_continue_targets_the_for_itself() {
        // The labeled continue is the NEXT ELEMENT (JS semantics). The
        // retired wrapper shape sent `continue '__loop_0` back to its own
        // head — a keys re-collection restart, an infinite loop whenever
        // the first skipped element kept matching.
        let out = translate_stmt_js(
            r#"for (const x of list) { if (x == "a") { continue; } }"#,
            &[("list", VarKind::VecStr)],
        );
        assert!(out.contains("'__loop_0: for x in"), "{out}");
        assert!(out.contains("continue '__loop_0;"), "{out}");
        assert!(!out.contains(": loop {"), "{out}");
    }

    #[test]
    fn for_of_js_label_binds_to_the_for() {
        // N22: `outFor: for (..)` — the JS label names the Rust `for`
        // directly; a labeled break exits it and no wrapper remains.
        let out = translate_stmt_js(
            r#"outFor: for (const x of list) { break outFor; }"#,
            &[("list", VarKind::VecStr)],
        );
        assert!(out.contains("'outFor: for x in"), "{out}");
        assert!(out.contains("break 'outFor;"), "{out}");
        assert!(!out.contains(": loop {"), "{out}");
    }

    #[test]
    fn object_entries_loop_carries_label_on_the_for() {
        // `for (const [k, v] of Object.entries(m))` — the entries-loop
        // label also sits on the `for`; the old unconditional wrap shell
        // is gone entirely.
        let out = translate_stmt_js(
            r#"for (const [k, v] of Object.entries(m)) { if (v == 1) { break; } }"#,
            &[("m", VarKind::JsonValue)],
        );
        assert!(out.contains(": for (__k, __v) in __map.iter()"), "{out}");
        assert!(!out.contains(": loop {"), "{out}");
    }
}
