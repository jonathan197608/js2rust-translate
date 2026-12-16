//! Member-chain machinery: ChainLink, the chain walker (translate_member_chain /
//! apply_links_on_value / finish_chain) and the JSON value-chain builders
//! (chain_path / build_json_value_chain*). Pure move from expr.rs; the
//! pre-existing pub(crate) items serve stmt.rs and mod.rs via re-export.
use super::*;

// ============================================================================
// ChainExpression — oxc wraps optional-chained member/call chains here
// ============================================================================

/// `a?.b.c?.d` parses as `ChainExpression { expression: ChainElement }`.
///
/// The ChainElement is (for pure member chains) a MemberExpression — the same
/// shape `translate_member_chain` already walks. We unwrap it and dispatch:
/// - MemberExpression  -> reuse the chain walker
/// - CallExpression   -> `a?.b(args)` — callee itself is a member chain
///   (e.g. `order.myself?.area_name.endsWith("x")`); the receiver chain is
///   translated first, then the method call.
pub(super) fn translate_chain_expression(
    chain: &ChainExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    full_expr: &Expression,
) -> Result<JsValue, TranslateError> {
    match &chain.expression {
        ChainElement::CallExpression(call) => {
            // e.g. `order.myself?.area_name.endsWith("营业厅")`:
            // callee = StaticMemberExpression(endsWith) whose object is the
            // optional chain. Reuse translate_call — it re-dispatches on the
            // callee's member structure.
            translate_call(call, ctx, scope, full_expr)
        }
        el => {
            // Member-expression chain (the common case).
            let m = el.as_member_expression().ok_or_else(|| {
                TranslateError::unsupported("chain_element_form", snippet(ctx, full_expr))
            })?;
            match m {
                MemberExpression::StaticMemberExpression(sm) => {
                    translate_member_chain(full_expr, &sm.object, ctx, scope)
                }
                MemberExpression::ComputedMemberExpression(cm) => {
                    // Static AND runtime keys both walk through the chain
                    // walker (Field/Index/KeyDyn links) — translate_computed_static's
                    // identifier-only root handling rejected nested computed
                    // roots like `param["a"]?.["b"]`.
                    translate_member_chain(full_expr, &cm.object, ctx, scope)
                }
                MemberExpression::PrivateFieldExpression(_) => {
                    Err(unsupported("chain_private_field", ctx, full_expr))
                }
            }
        }
    }
}

// ============================================================================
// Member chains rooted at projection variables
// ============================================================================

/// Entry for `a.b`, `a?.b`, and longer chains.
/// `expr` is the full chain (for diagnostics); `object` is the parent node.
///
/// oxc shape note: an optional-chained chain (`a?.b.c`) arrives wrapped in
/// `Expression::ChainExpression` and is unwrapped by `translate_chain_expression`
/// before reaching here — so by the time this walker runs, the outer node is
/// one of the *member* variants directly. HOWEVER, inner nodes of the chain
/// can still be ChainExpression-less plain members OR (for mixed forms like
/// `a.b?.c`) the parser nests deeper `?.` links as plain member nodes with
/// `optional: true`. One subtlety: a ChainExpression may also appear at the
/// ROOT position inside an outer plain chain (e.g. `(a?.b).c` parenthesized)
/// — we unwrap those too.
///
/// Links are collected outermost-first and then REVERSED, so `finish_chain`
/// receives them in source order: [(a,false), (b,true), ...] for `root.a.b?.c`.
/// One link in a projection member chain.
/// `Field(a)` accesses `obj.a` (or `obj?.a`); `Index(0)` accesses
/// `arr[0]` (or `arr?.[0]`) on a list-typed field.
#[derive(Debug, Clone)]
pub(crate) enum ChainLink {
    Field(String),
    Index(i64),
    /// Runtime key: the payload is the translated Rust key expression — a
    /// `String`/`&str` expr for map-style access on a Value, or
    /// `((i) as usize)` for dynamic array indexing. Lowered via
    /// serde_json::Value::get / slice .get (both accept the Index trait).
    /// Cannot cross a ProjectionAlias recording (encode/decode round-trip
    /// is static-only) — aliases never bind dynamic chains in the corpus.
    KeyDyn(String),
}

pub(super) fn translate_member_chain(
    expr: &Expression,
    _object: &Expression,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // `Math.PI` — the only builtin-object non-call member in the corpus
    // (haversine distance). Intercept before the chain walker (Math is not
    // a scope local, so the root resolution would reject it).
    if let Expression::StaticMemberExpression(m) = expr {
        if let Expression::Identifier(obj) = &m.object {
            if obj.name.as_str() == "Math" && m.property.name.as_str() == "PI" {
                return Ok(JsValue::new("std::f64::consts::PI", JsType::Float));
            }
        }
    }
    // Collect the chain: (root, [Field(a), Index(0), Field(b), ...])
    let mut links: Vec<ChainLink> = Vec::new();
    let mut cursor = expr;

    loop {
        match cursor {
            Expression::StaticMemberExpression(m) => {
                links.push(ChainLink::Field(m.property.name.to_string()));
                cursor = &m.object;
            }
            Expression::ComputedMemberExpression(m) => {
                match &m.expression {
                    // Static string key: obj["key"] == obj.key
                    Expression::StringLiteral(key) => {
                        links.push(ChainLink::Field(key.value.to_string()));
                        cursor = &m.object;
                    }
                    // Numeric literal index: arr[0] on a list field.
                    // The `optional` flag (?.[0]) doesn't change the generated
                    // Rust — get() is inherently bounds-safe.
                    Expression::NumericLiteral(lit) => {
                        links.push(ChainLink::Index(lit.value as i64));
                        cursor = &m.object;
                    }
                    // L2: runtime key — obj[keyExpr]. String keys index
                    // Value maps (`map[code]`); numeric keys index arrays
                    // (`arr[i]`, lowered as usize). Both land in
                    // ChainLink::KeyDyn and resolve through the receiver's
                    // finish_chain arm. An OptStr key (a nullable projection
                    // field) reads as the empty string when missing — the
                    // map has no "" entry, so the lookup misses exactly like
                    // JS indexing with undefined.
                    _ => {
                        let key_v = translate_expr(&m.expression, ctx, scope)?;
                        let code = dynamic_key_code(&key_v, ctx.l2.get().json_dynamic_key)
                            .ok_or_else(|| unsupported("computed_member_dynamic_key", ctx, expr))?;
                        links.push(ChainLink::KeyDyn(keydyn_payload(&key_v, code)));
                        cursor = &m.object;
                    }
                }
            }
            Expression::ParenthesizedExpression(p) => {
                cursor = &p.expression;
            }
            // `(a.b || {}).c` — the fallback object is a READ-path identity:
            // a missing `a.b` and an empty object both answer `undefined` for
            // `.c`. Folding it into the chain drops the mid-chain
            // `.unwrap_or(json!({}))` clone and the second evaluation of the
            // base, without changing the result. Writes never reach this
            // walker (they go through the assignment emitter), so the fold
            // cannot retarget one — see DESIGN §3.4 / §6.4.
            Expression::LogicalExpression(log)
                if matches!(log.operator, LogicalOperator::Or)
                    && is_empty_object_literal(&log.right) =>
            {
                cursor = &log.left;
            }
            Expression::ChainExpression(chain) => {
                // Nested chain inside an outer plain member (rare; e.g. the
                // same expression re-parenthesized). Unwrap to its member.
                match chain.expression.as_member_expression() {
                    Some(MemberExpression::StaticMemberExpression(m)) => {
                        links.push(ChainLink::Field(m.property.name.to_string()));
                        cursor = &m.object;
                    }
                    Some(MemberExpression::ComputedMemberExpression(m)) => match &m.expression {
                        Expression::StringLiteral(key) => {
                            links.push(ChainLink::Field(key.value.to_string()));
                            cursor = &m.object;
                        }
                        Expression::NumericLiteral(lit) => {
                            links.push(ChainLink::Index(lit.value as i64));
                            cursor = &m.object;
                        }
                        // L2-3: a runtime key inside an optional-chained
                        // member (`data?.file_map[file_name]`). Same
                        // normalization as L2-2 — the flag is consulted
                        // BEFORE translating the key so L1 behaviour (reject
                        // every non-literal key here) is unchanged.
                        _ => {
                            if !ctx.l2.get().json_dynamic_key {
                                return Err(unsupported("chain_computed_dynamic", ctx, expr));
                            }
                            let key_v = translate_expr(&m.expression, ctx, scope)?;
                            let code = dynamic_key_code(&key_v, true)
                                .ok_or_else(|| unsupported("chain_computed_dynamic", ctx, expr))?;
                            links.push(ChainLink::KeyDyn(keydyn_payload(&key_v, code)));
                            cursor = &m.object;
                        }
                    },
                    _ => return Err(unsupported("chain_element_form", ctx, expr)),
                }
            }
            Expression::Identifier(id) => {
                // Root reached.
                let root_name = id.name.as_str();
                links.reverse();
                return finish_chain(root_name, links, ctx, scope, expr);
            }
            other => {
                // Non-identifier root: an EXPRESSION value used as the chain
                // base — `(x || [])[0]?.f`, `list.filter(...)?.[0]?.f`,
                // `list.find(...)?.f`. Translate the base expression as a
                // value, then apply the collected links to that value.
                // NOTE: CallExpression roots (`.filter(...).f`) must NOT be
                // consumed here piecemeal — the call itself is part of the
                // expression, so translate it whole.
                let _ = other;
                links.reverse();
                let base = translate_expr(cursor, ctx, scope)?;
                return apply_links_on_value(base, links, ctx, expr);
            }
        }
    }
}

/// `{}` — an object literal with no properties and no spread. Used by the
/// `|| {}` chain fold: only the EMPTY object is an identity for a read.
pub(super) fn is_empty_object_literal(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::ObjectExpression(obj) => obj.properties.is_empty(),
        Expression::ParenthesizedExpression(p) => is_empty_object_literal(&p.expression),
        _ => false,
    }
}

/// Apply member/index links to an already-translated VALUE (not a local
/// root). Handles the "(expr || [])[0]?.f" / "list.filter(...)?[0]?.f" /
/// "(expr || []).length" family:
///
/// - OptList (Option<Vec<elem>>) + Index(i): `.as_ref().and_then(|v| v.get(i))`
///   -> Option<&elem>; + Field(f): `.and_then(|x| x.f.clone())` -> Option<T>.
/// - OptList + Field("length"): `.as_ref().map_or(0, |v| v.len() as i64)`.
/// - OptStruct (Option<elem>, find result) + Field(f):
///   `.as_ref().and_then(|x| x.f.clone())` -> Option<T> (schema-typed leaf).
///
/// Containment/leaf typing resolve through the value's elem_chain
/// (projection provenance) — the same walk finish_chain performs for locals.
pub(super) fn apply_links_on_value(
    base: JsValue,
    links: Vec<ChainLink>,
    ctx: &RouteCtx,
    expr: &Expression,
) -> Result<JsValue, TranslateError> {
    // Length on a list value: `(arr || []).length`.
    if links.len() == 1 {
        if let ChainLink::Field(f) = &links[0] {
            if f == "length" {
                return match base.ty {
                    JsType::OptList | JsType::OptStrArr => Ok(JsValue::new(
                        format!("{}.as_ref().map_or(0, |v| v.len() as i64)", base.code),
                        JsType::Num,
                    )),
                    JsType::VecStr => Ok(JsValue::new(
                        format!("{}.len() as i64", base.code),
                        JsType::Num,
                    )),
                    // `(arr || []).filter(pred).length` — the filter result
                    // is a Vec<serde_json::Value> (JsonVec); also a
                    // struct-list filter (`attrList.filter(...).length`).
                    JsType::JsonVec | JsType::StructArr => Ok(JsValue::new(
                        format!("{}.len() as i64", base.code),
                        JsType::Num,
                    )),
                    JsType::StrSet | JsType::StrMap => Ok(JsValue::new(
                        format!("{}.len() as i64", base.code),
                        JsType::Num,
                    )),
                    // Dynamic Value that holds an array at runtime —
                    // `(extra.file_list || []).length` where file_list is a
                    // JSON param. A missing key counts as 0, matching `[]`.
                    JsType::Json | JsType::Any => Ok(JsValue::new(
                        format!("{}.as_array().map_or(0, |a| a.len() as i64)", base.code),
                        JsType::Num,
                    )),
                    // Already-a-count values (Object.keys(x) interception):
                    // `.length` on the key-count is the count itself.
                    JsType::Num => Ok(base),
                    // `.length` on a method-call string result
                    // (`v.trim().length` — util.js isEmpty): a plain
                    // `str::len` (UTF-8 byte count — JS strings in this
                    // corpus are ASCII where it matters).
                    JsType::Str => Ok(JsValue::new(
                        format!("({}.len() as i64)", base.code),
                        JsType::Num,
                    )),
                    JsType::OptStr => Ok(JsValue::new(
                        format!("({}.map_or(0, |s| s.len() as i64))", base.opt_str_ref()),
                        JsType::Num,
                    )),
                    _ => Err(unsupported("value_chain_length", ctx, expr)),
                };
            }
        }
    }

    match base.ty {
        JsType::OptList => {
            // Need the elem provenance for containment + leaf typing.
            let (src_root, path) = base
                .elem_chain
                .clone()
                .ok_or_else(|| unsupported("value_chain_no_provenance", ctx, expr))?;
            let mut code = base.code.clone();
            let mut schema_links: Vec<ChainLink> =
                path.iter().map(|s| decode_chain_link(s)).collect();
            let new_links_enc: Vec<String> = links.iter().map(encode_chain_link).collect();
            // Containment over the EXTENDED chain (before the new links).
            if let Some(tree) = &ctx.projection_tree {
                let mut full: Vec<ChainLink> = schema_links.clone();
                full.extend(links.iter().cloned());
                check_chain_in_projection(tree, &full)?;
            }
            for link in &links {
                match link {
                    ChainLink::Index(i) => {
                        // Option<Vec<elem>> -> Option<&elem> (B5d: an
                        // index-0 access is `first()` — get_first).
                        code =
                            format!("{}.as_ref().and_then(|v| v.{})", code, vec_index_access(*i));
                        schema_links.push(ChainLink::Index(*i));
                    }
                    ChainLink::Field(f) => {
                        // Option<&elem> / Option<elem> -> Option<T>
                        code = format!("{}.and_then(|x| x.{}.clone())", code, f);
                        schema_links.push(ChainLink::Field(f.clone()));
                    }
                    // Runtime keys cannot be schema-checked against the
                    // projection tree — reject.
                    ChainLink::KeyDyn(_) => {
                        return Err(unsupported("value_chain_dynamic_key", ctx, expr));
                    }
                }
            }
            // N22b: a chain ENDING at an index link (`list?.filter(..)?.[0]`)
            // yields the ELEMENT itself. A struct element must come back as
            // OptStruct + elem_chain so the `let` binding registers a
            // StructElemOwned local and later member access
            // (`sceneFile.file_path`, routes/42) extends the projection walk
            // — leaf typing alone would mis-type the element as OptStr and
            // kill the member read.
            if matches!(links.last(), Some(ChainLink::Index(_))) {
                let elem_is_struct = ctx
                    .schema
                    .and_then(|schema| {
                        // schema_links ends with the Index link; resolve the
                        // LIST field it steps into (Index-leaf lookups return
                        // None from resolve_chain_leaf_field by design) and
                        // check the element base type is a schema struct.
                        let field = resolve_chain_leaf_field(
                            schema,
                            &schema_links[..schema_links.len() - 1],
                        )?;
                        if !field.is_list {
                            return None;
                        }
                        Some(schema.types.contains_key(field.base_type.as_str()))
                    })
                    .unwrap_or(false);
                if elem_is_struct {
                    let mut enc = path.clone();
                    enc.extend(new_links_enc);
                    // The composed chain BORROWS the element
                    // (`as_ref().and_then(|v| v.get(i))` -> Option<&elem>).
                    // When the source is a temporary — a block expression
                    // from an inlined callback (routes/42 `sceneFile =
                    // list?.filter(..)?.[0]`) — the borrow E0716s at the let
                    // binding. Own the element instead (projection structs
                    // derive Clone); StructElemOwned locals are `Option<elem>`
                    // either way.
                    let code = format!("{}.cloned()", code);
                    return Ok(JsValue::new(code, JsType::OptStruct).with_elem_chain(src_root, enc));
                }
            }
            // Leaf type via the schema walk of the FULL chain.
            let js_ty = chain_leaf_js_ty(ctx, &schema_links);
            Ok(JsValue::new(code, js_ty))
        }
        JsType::OptStruct => {
            // find-result value + Field: single field access, schema-typed.
            if links.len() != 1 {
                return Err(unsupported("value_chain_on_struct", ctx, expr));
            }
            let field = match &links[0] {
                ChainLink::Field(f) => f.clone(),
                ChainLink::Index(_) => return Err(unsupported("value_chain_on_struct", ctx, expr)),
                ChainLink::KeyDyn(_) => {
                    return Err(unsupported("value_chain_dynamic_key", ctx, expr));
                }
            };
            let (src_root, path) = base
                .elem_chain
                .clone()
                .ok_or_else(|| unsupported("value_chain_no_provenance", ctx, expr))?;
            let _ = src_root;
            let mut schema_links: Vec<ChainLink> =
                path.iter().map(|s| decode_chain_link(s)).collect();
            schema_links.push(ChainLink::Field(field.clone()));
            if let Some(tree) = &ctx.projection_tree {
                check_chain_in_projection(tree, &schema_links)?;
            }
            let leaf_ty = ctx
                .schema
                .and_then(|schema| resolve_chain_leaf_type(schema, &schema_links));
            let js_ty = match leaf_ty {
                Some("Int") | Some("Float") => JsType::OptNum,
                _ => JsType::OptStr,
            };
            // A BORROWED element (`&T` from an owned `Vec<T>` local) has no
            // `Option` layer, so `.as_ref().and_then(...)` is a type error —
            // the field is a plain owned clone.
            if base.struct_ref {
                return Ok(JsValue::new(
                    format!("{}.{}.clone()", base.code, field),
                    js_ty,
                ));
            }
            Ok(JsValue::new(
                format!("{}.as_ref().and_then(|x| x.{}.clone())", base.code, field),
                js_ty,
            ))
        }
        // Dynamic JSON base: `(await graphql(...)).entity_eq?.a_user_type` /
        // `(await graphql(...)).entity_eq`. The base is a serde_json::Value
        // expression (e.g. `host.graphql(...).await?`), not a local name.
        //
        // - Single link: keep the result DYNAMIC (JsType::Json) so the
        //   downstream code can do array ops on it — `entity.length`,
        //   `entity[0].link_phone` — through the JsonValue VarKind arms.
        //   `.get(f)` yields Option<&Value>; clone + Null fallback produces an
        //   owned Value matching the `let employee: serde_json::Value` decl.
        // - Multi-link: descend to a scalar leaf and extract the string
        //   (OptStr) — same as build_json_value_chain on a JsonValue local.
        // `Any` included: JSON.parse results and other opaque JSON-ish
        // values walk the same `.get()` chain (58.js
        // `JSON.parse(queryResp?.result)?.traces`).
        JsType::Json | JsType::Any => {
            if links.len() == 1 {
                let getter = match &links[0] {
                    ChainLink::Field(f) => format!("\"{}\"", f),
                    ChainLink::Index(i) => format!("{}", i),
                    ChainLink::KeyDyn(k) => dyn_get_key(k),
                };
                Ok(JsValue::new(
                    format!(
                        "{}.get({}).cloned().unwrap_or(serde_json::Value::Null)",
                        base.code, getter
                    ),
                    JsType::Json,
                ))
            } else {
                let final_code = build_json_value_chain(&base.code, &links, ctx.in_lib.get());
                Ok(JsValue::new(final_code, JsType::OptStr))
            }
        }
        // find-result VALUE on a dynamic-JSON array (202.js
        // `(...).find(item => ...)?.sms_scene_id`): the base is the
        // translated `Option<Value>` search expression — descend through
        // it with the Option<&Value> link walker.
        JsType::OptJson => {
            if links.is_empty() {
                return Ok(base);
            }
            let final_code = json_member_links(
                &format!("{}.as_ref()", base.code),
                &links,
                false,
                ctx.in_lib.get(),
            );
            let keep = json_member_links(
                &format!("{}.as_ref()", base.code),
                &links,
                true,
                ctx.in_lib.get(),
            );
            Ok(JsValue::new(final_code, JsType::OptStr)
                .with_json_leaf_truthy(format!("{}.unwrap_or(serde_json::Value::Null)", keep)))
        }
        // VecStr VALUE (a sort() block expression, split result): index
        // access `dates.sort(...)[0]` -> `.get(0).cloned()` -> Option<String>
        // (JS out-of-bounds is undefined). Other links are not meaningful
        // on a string vec.
        JsType::VecStr | JsType::StrSet => {
            // `s.split('.')[1].length` — index then `.length` on the element
            // (routes/178 moneyAdd counts decimal digits).
            if links.len() == 2 {
                if let (ChainLink::Index(i), ChainLink::Field(f)) = (&links[0], &links[1]) {
                    if f == "length" {
                        return Ok(JsValue::new(
                            format!(
                                "{}.{}.map_or(0, |s| s.len() as i64)",
                                base.code,
                                vec_index_access(*i)
                            ),
                            JsType::Num,
                        ));
                    }
                }
            }
            if links.len() != 1 {
                return Err(unsupported("value_chain_on_str_vec", ctx, expr));
            }
            match &links[0] {
                ChainLink::Index(i) => Ok(JsValue::new(
                    format!("{}.{}.cloned()", base.code, vec_index_access(*i)),
                    JsType::OptStr,
                )),
                ChainLink::KeyDyn(k) => Ok(JsValue::new(
                    format!("{}.get({}).cloned()", base.code, k),
                    JsType::OptStr,
                )),
                // S1 anchor (emitted): ES 24.1.4 .size on the StrSet/StrMap
                // representation — entry count (len as i64); corpus shape
                // `map.size === 0`.
                ChainLink::Field(f) if f == "length" || f == "size" => Ok(JsValue::new(
                    format!("{}.len() as i64", base.code),
                    JsType::Num,
                )),
                ChainLink::Field(_) => Err(unsupported("value_chain_on_str_vec", ctx, expr)),
            }
        }
        // Vec<serde_json::Value> VALUE (filter/map result on a JSON array —
        // L3 loose typing): `queryResult["q10"]?.filter(...)[0]
        // ?.["a_link_agent_subject_entity"]`. Walk with Option<&Value>
        // adapters; the terminal link yields the owned Value (Null
        // fallback = JS undefined), so downstream code treats it as Json.
        JsType::JsonVec => {
            // The first link indexes the Vec (`Vec::get` -> Option<&Value>);
            // the rest walk it as a Value. A leading Field would be indexing
            // a Vec by string, which the corpus never produces — keep the
            // step-by-step shape for that (unreachable) case.
            let owned = match links.split_first() {
                Some((ChainLink::Index(i), rest)) => {
                    let base = format!("{}.{}", base.code, vec_index_access(*i));
                    if rest.is_empty() {
                        format!("j({base})")
                    } else {
                        format!("j(go({base}, {}))", chain_path(rest))
                    }
                }
                _ => {
                    let mut code = base.code.clone();
                    for link in &links {
                        let getter = match link {
                            ChainLink::Index(i) => format!("{}", i),
                            ChainLink::Field(f) => format!("\"{}\"", f),
                            ChainLink::KeyDyn(k) => dyn_get_key(k),
                        };
                        code = if matches!(link, ChainLink::Index(_)) {
                            format!("{}.get({})", code, getter)
                        } else {
                            format!("{}.and_then(|v| v.get({}))", code, getter)
                        };
                    }
                    format!("{}.cloned()", code)
                }
            };
            Ok(JsValue::new(
                format!("{owned}.unwrap_or(serde_json::Value::Null)"),
                JsType::Json,
            ))
        }
        _ => Err(unsupported("value_chain_recv_type", ctx, expr)),
    }
}

/// Build the typed access chain from root + links.
pub(super) fn finish_chain(
    root: &str,
    links: Vec<ChainLink>,
    ctx: &RouteCtx,
    scope: &Scope,
    expr: &Expression,
) -> Result<JsValue, TranslateError> {
    if links.is_empty() {
        return translate_identifier_name(root, ctx, scope);
    }

    // `root` is the JS name (the scope key); everything emitted below must use
    // the escaped spelling, otherwise a closure parameter named `o` would bind
    // the imported literal builder and `g(&(o), ..)` would take a fn item.
    let js_root = root;
    let root_escaped = ctx.rust_name(js_root);
    let root = root_escaped.as_str();

    // Helper: single Field("length") link?
    let is_length =
        links.len() == 1 && matches!(links[0], ChainLink::Field(ref f) if f == "length");

    match scope.lookup(js_root) {
        Some(VarKind::Projection { struct_name }) => {
            let struct_name = struct_name.clone();
            chain_from_projection(root, &struct_name, links, ctx)
        }
        // S2 gray-release typed entry binding: `extra.f` is a DIRECT field
        // read on the generated struct (`Option<Ident>`), typed by the
        // `[typed_entries]` spec's field table — never a schema walk. Only
        // single static fields are gray-releasable today; anything else
        // (nested chains, dynamic keys) is rejected fail-closed so the file
        // falls back rather than emitting a wrong shape.
        Some(VarKind::TypedStruct { .. }) => {
            if links.len() == 1 {
                if let ChainLink::Field(f) = &links[0] {
                    if let Some(js_ty) = ctx.typed_field_js_ty(js_root, f) {
                        let field = crate::rust_translator::expr::rust_ident(f);
                        return Ok(JsValue::new(
                            format!("{}.as_ref().and_then(|x| x.{}.clone())", root, field),
                            js_ty,
                        ));
                    }
                }
            }
            Err(unsupported("member_on_typed_entry", ctx, expr))
        }
        // P3-3b: a boundary-struct local — `x?.province` on the
        // `Option<S_..>` slot. Single static field only; the field's type
        // comes from the process-wide boundary tables (typing artifact),
        // never a schema walk. Optional fields read through
        // `and_then(|x| x.f.clone())` (Option<String> flattens); a
        // non-optional one maps the Option once (`map(|x| x.f.clone())`).
        //
        // P3-3c-2 (C2): multi-link chains — nested structs, array indexes
        // and string bracket keys on struct/map fields — walk through
        // `boundary_struct_chain` (same step-adapter idioms as the
        // projection engine, table-driven by the artifact field types).
        // The four single-field P3-3b shapes keep their EXACT historical
        // emission (A/B byte-neutrality for the flipped S rows); every
        // other shape is new surface and fails closed until the golang-row
        // flip materializes its consumers.
        Some(VarKind::BoundaryStruct { name }) => {
            let name = name.clone();
            if links.len() == 1 {
                if let ChainLink::Field(f) = &links[0] {
                    if let Some(fields) = crate::boundary_sig::boundary_field_table(&name) {
                        if let Some(ty_text) = fields.get(f) {
                            // The struct DEF spells fields with
                            // boundary_emit's `field_ident` (raw names —
                            // `OrderState` stays `OrderState`); the read
                            // must use the SAME ident or it names a field
                            // the def never declared (E0609).
                            let field = crate::boundary_emit::field_ident(f).0;
                            match ty_text.as_str() {
                                "Option<String>" => {
                                    return Ok(JsValue::new(
                                        format!(
                                            "{}.as_ref().and_then(|x| x.{}.clone())",
                                            root, field
                                        ),
                                        JsType::OptStr,
                                    ));
                                }
                                "Option<i64>" => {
                                    return Ok(JsValue::new(
                                        format!(
                                            "{}.as_ref().and_then(|x| x.{}.clone())",
                                            root, field
                                        ),
                                        JsType::OptNum,
                                    ));
                                }
                                // S2B: a REQUIRED field on the Option<struct>
                                // slot maps once then materializes the
                                // default — `unwrap_or_default()` / 0, the
                                // same absent-value defaults the Value
                                // domain always used (`u(..).unwrap_or("")`).
                                // The emitted code is a plain `String`/i64,
                                // so the declared JsType is true (the pre-fix
                                // `map(..)`-only emission handed an
                                // Option<String> to a Str-typed consumer).
                                "String" => {
                                    return Ok(JsValue::new(
                                        format!(
                                            "{}.as_ref().map(|x| x.{}.clone()).unwrap_or_default()",
                                            root, field
                                        ),
                                        JsType::Str,
                                    ));
                                }
                                "i64" => {
                                    return Ok(JsValue::new(
                                        format!(
                                            "{}.as_ref().map(|x| x.{}).unwrap_or(0)",
                                            root, field
                                        ),
                                        JsType::Num,
                                    ));
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            boundary_struct_chain(root, &name, links, ctx, expr)
        }
        // P3-3c-2 (ident payloads): a payload-struct local's field reads —
        // the root is the ownED struct (NOT Option-wrapped), so the leaf is
        // a direct typed access. Single static fields only; deeper chains
        // and nested structs are not in the claim surface (whole-literal
        // payloads have no field consumers besides stringify) and fail
        // closed.
        Some(VarKind::PayloadStruct { name }) => {
            let name = name.clone();
            if links.len() == 1 {
                if let ChainLink::Field(f) = &links[0] {
                    if let Some(fields) = crate::boundary_sig::boundary_field_table(&name) {
                        if let Some(ty_text) = fields.get(f) {
                            let field = crate::boundary_emit::field_ident(f).0;
                            let js = match ty_text.as_str() {
                                "Option<String>" => {
                                    (format!("{root}.{field}.clone()"), JsType::OptStr)
                                }
                                "Option<i64>" => {
                                    (format!("{root}.{field}.clone()"), JsType::OptNum)
                                }
                                "String" => (format!("{root}.{field}.clone()"), JsType::Str),
                                "i64" => (format!("{root}.{field}"), JsType::Num),
                                "bool" => (format!("{root}.{field}"), JsType::Bool),
                                "f64" => (format!("{root}.{field}"), JsType::Float),
                                _ => {
                                    return Err(unsupported("member_on_payload_struct", ctx, expr));
                                }
                            };
                            return Ok(JsValue::new(js.0, js.1));
                        }
                    }
                }
            }
            Err(unsupported("member_on_payload_struct", ctx, expr))
        }
        // P3-3c: a generic transport payload has no member surface — only
        // `JSON.stringify(x)` consumes it (single supported sink).
        Some(VarKind::GenericSer) => Err(unsupported("member_on_generic_payload", ctx, expr)),
        // Closure parameter over Vec<String> — `d.length` etc. inside a
        // find predicate; member access on the string element is not needed
        // by the corpus (only `d === code` comparisons), reject.
        Some(VarKind::ClosureStrElem) => {
            let _ = &links;
            Err(unsupported("member_on_str_elem_param", ctx, expr))
        }
        // N20: member chain rooted at a JSON-value map — maps are reached
        // through .set/.get. N22: `.size` is the one corpus member
        // (control_query_nums `map.size === 0`) — the entry count.
        Some(VarKind::JsonMap) => {
            if is_length
                || (links.len() == 1 && matches!(links[0], ChainLink::Field(ref f) if f == "size"))
            {
                Ok(JsValue::new(
                    format!("({}).len() as i64", root),
                    JsType::Num,
                ))
            } else {
                Err(unsupported("member_on_json_map", ctx, expr))
            }
        }
        // ProjectionAlias: the local is an intermediate projection-chain
        // value (e.g. `latestWaybill` = order.order_waybill_values?.[0]
        // ?.waybill_code_entity). Extend the recorded path with the new
        // links and re-run the full projection walk from the original
        // root — identical result to writing the chain in one expression.
        Some(VarKind::ProjectionAlias {
            root: src_root,
            path,
        }) => {
            let src_root = src_root.clone();
            let path = path.clone();
            // The original root must still be in scope as a Projection.
            let struct_name = match scope.lookup(&src_root) {
                Some(VarKind::Projection { struct_name }) => struct_name.clone(),
                _ => return Err(unsupported("projection_alias_root_lost", ctx, expr)),
            };
            let mut full_links: Vec<ChainLink> =
                path.iter().map(|s| decode_chain_link(s)).collect();
            full_links.extend(links);
            chain_from_projection(&src_root, &struct_name, full_links, ctx)
        }
        Some(VarKind::Str) => {
            // e.g. `s.length` — M1: length on a string local
            if is_length {
                return Ok(JsValue::new(format!("{}.len() as i64", root), JsType::Num));
            }
            // `code[10]` — single char index on a string. JS returns a
            // 1-char string; the corpus only compares with a char literal.
            if links.len() == 1 {
                if let ChainLink::Index(i) = &links[0] {
                    return Ok(JsValue::new(
                        format!(
                            "{}.chars().nth({}).map(|c| c.to_string()).unwrap_or_default()",
                            root,
                            as_usize(&i.to_string())
                        ),
                        JsType::Str,
                    ));
                }
                // N18b: `row[j]` — the same char read with a RUNTIME index
                // (`for (const row of rows) { row[j] }`, routes/118). JS
                // indexes a string by UTF-16 code unit; the corpus compares
                // ASCII CSV cells, so the char read is exact here.
                if let ChainLink::KeyDyn(k) = &links[0] {
                    return Ok(JsValue::new(
                        format!(
                            "{}.chars().nth({}).map(|c| c.to_string()).unwrap_or_default()",
                            root,
                            as_usize_wrapped(k)
                        ),
                        JsType::Str,
                    ));
                }
            }
            Err(unsupported("string_method_in_chain", ctx, expr))
        }
        // N11b: property access on a PRIMITIVE local (number/bool/float).
        // JS primitives carry no dynamic properties — `num.field`,
        // `num?.field`, `num[0]` all read `undefined` (acc?.number in the
        // logistics_reserve reducer, where the accumulator is a number).
        // Lower to the falsy `None` leaf the other undefined reads use.
        // The turbofish pins the element type — a bare `None` flowing into
        // `.as_deref()`/`.parse()` chains is E0282.
        Some(VarKind::Num) | Some(VarKind::Float) | Some(VarKind::Bool) => {
            // `borrowed_str`: the literal is `Option<&str>` — a `.as_deref()`
            // consumer on it is the identity (clippy needless_option_as_deref).
            Ok(JsValue::new("None::<&str>", JsType::OptStr).with_borrowed_str())
        }
        // serde_json::Value locals: `await graphql(...)` / `await golang(...)`
        // / `await java(...)` return values, and JSDoc `{Object}`/custom-typed
        // destructured params.  Member access `res.field` or `res?.field` maps
        // to `.get("field")` on serde_json::Value, with the last link
        // extracting a string leaf (OptStr) — same pattern as `VarKind::Extra`.
        //
        // Multi-link chains (e.g. `resp.result.freezeStatus`) compose by
        // nesting `.and_then(|v| v.get("next"))`:
        //   resp.get("result")
        //     .and_then(|v| v.get("freezeStatus"))
        //     .and_then(|v| v.as_str())
        //     .map(|s| s.to_string())
        //
        // Index access (e.g. `data?.[0]`) maps to `.get(0)` on a Value array.
        // A `pair_split` result — `<var>.<key>` redirects to the split local
        // `<var><suffix>`, and a `vec_str` part additionally answers
        // `.length`. Both the keys and the suffixes come from the mapping's
        // `parts`, not from this file.
        Some(VarKind::SplitPair { lib }) => {
            let parts = crate::host_table::call_mapping(lib)
                .map(|m| m.parts.as_slice())
                .unwrap_or_default();
            if let Some(ChainLink::Field(f)) = links.first() {
                if let Some(p) = parts.iter().find(|p| p.key == *f) {
                    // Same construction as the binding side (stmt.rs
                    // SplitPair): a JS name colliding with a chain primitive
                    // is renamed by `rust_ident`, so both sides must map it.
                    let local = format!("{}{}", rust_ident(root), p.suffix);
                    match p.kind {
                        crate::host_table::SplitKind::VecStr => {
                            if links.len() == 2
                                && matches!(links[1], ChainLink::Field(ref g) if g == "length")
                            {
                                return Ok(JsValue::new(
                                    format!("({}.len() as i64)", local),
                                    JsType::Num,
                                ));
                            }
                            if links.len() == 1 {
                                return Ok(JsValue::new(local, JsType::VecStr));
                            }
                        }
                        crate::host_table::SplitKind::Json => {
                            if links.len() == 1 {
                                return Ok(JsValue::new(local, JsType::Json));
                            }
                        }
                    }
                }
            }
            Err(unsupported("member_on_split_pair", ctx, expr))
        }
        Some(VarKind::JsonValue) => {
            chain_json_value(root, links, is_length, ctx, scope.is_ref(js_root))
        }
        // JSON-chain leaf local (83.js `order83FirstOrder?.myself?.code`):
        // the local bound the OptStr extraction, but member access must
        // descend through the RECORDED kept Value chain (`keep` is rooted
        // at the source, not the local, so it re-reads the original JSON).
        Some(VarKind::JsonLeaf { keep }) => {
            if links.is_empty() {
                return Ok(JsValue::new(root.to_string(), JsType::OptStr));
            }
            // The recorded keep is an OWNED `Option<Value>` expression
            // (`j(g(..))`, or a legacy `.cloned()` chain). `go` takes
            // `Option<&Value>`, so an owned base is borrowed first; a keep
            // that already yields a reference (`g(..)`) chains as-is.
            let inner = strip_outer_parens(keep).to_string();
            let owned =
                inner.contains(".cloned()") || inner.starts_with("j(") || inner.starts_with("w(");
            let deref = if owned { ".as_ref()" } else { "" };
            let base = format!("({}){}", inner, deref);
            // N31: `.length` here is TYPE-AGNOSTIC (string chars / array
            // elements) and covers BOTH shapes — the single `length` link
            // (`reqCode.length`, 118: a STRING leaf, the array-only form
            // returned 0) AND a trailing `length` on a multi-link chain
            // (`fields["myself.code"].length`, gps_limit: an ARRAY leaf
            // that previously fell through as a phantom JSON field).
            let trailing_length = links.len() >= 2
                && matches!(links.last(), Some(ChainLink::Field(f)) if f == "length");
            if is_length || trailing_length {
                let len_base = if is_length {
                    // base is already `Option<&Value>`.
                    base
                } else {
                    // Keep-form to the links BEFORE the trailing `.length`
                    // (an owned `Option<Value>`) — borrow it for the read.
                    format!(
                        "{}.as_ref()",
                        json_member_links(&base, &links[..links.len() - 1], true, ctx.in_lib.get())
                    )
                };
                return Ok(JsValue::new(js_len_of_opt_value(&len_base), JsType::Num));
            }
            let final_code = json_member_links(&base, &links, false, ctx.in_lib.get());
            let keep_code = json_member_links(&base, &links, true, ctx.in_lib.get());
            Ok(JsValue::new(final_code, JsType::OptStr)
                .with_json_leaf_truthy(format!("{}.unwrap_or(serde_json::Value::Null)", keep_code)))
        }
        // iter_callback callback param — `&serde_json::Value` card object.
        // Member chains map to the same .get("field") chain as JsonValue:
        // `numberCard.warehouse_product_name` ->
        //   numberCard.get("warehouse_product_name")
        //       .and_then(|v| v.as_str()).map(|s| s.to_string())
        // (OptStr — nullable regardless of `?.`, matching JS semantics where
        // order[phoneType] may lack the field entirely).
        Some(VarKind::CardJson) => chain_card_json(root, links, is_length, ctx, false),
        // An OWNED element (a writes-the-element map callback, the thunk
        // LIST combinator): the chain builders must keep the `g(&root, ..)`
        // borrow — the local is a moved `Value`, not a `&Value`.
        Some(VarKind::CardJsonOwned) => chain_card_json(root, links, is_length, ctx, true),
        // `TemplateClear`: the counting receiver reached through a member
        // chain means the call was NOT its own conditional method
        // (`clearFunc.count` etc.) — it has no Rust value, so this stays a
        // hard failure like any other non-projection local.
        Some(VarKind::Opaque)
        | Some(VarKind::OptStr)
        | Some(VarKind::TemplateClear)
        | Some(VarKind::OptNum) => {
            // e.g. `optStr.length` — Option<String>.len()?
            if is_length {
                if let Some(VarKind::OptStr) = scope.lookup(js_root) {
                    return Ok(JsValue::new(
                        format!("{}.as_ref().map_or(0, |s| s.len() as i64)", root),
                        JsType::Num,
                    ));
                }
            }
            Err(unsupported("member_on_non_projection_local", ctx, expr))
        }
        // JSON-array find result local (Option<Value>): member access
        // `acceptingValue.ai_serial_num` descends through the Value with
        // as_str leaf extraction, all under the Option:
        //   x.as_ref().and_then(|v| v.get("f")).and_then(|v| v.as_str())
        //       .map(|s| s.to_string())
        // The keep-form (for json_leaf_truthy) wraps under the same Option.
        Some(VarKind::JsonFindOpt) => {
            // N31: `.length` — type-agnostic JS semantics; a find result
            // element may be a string OR an array (the old array-only form
            // returned 0 for string elements). The trailing-link form
            // covers `x.a.length` (previously a phantom JSON field).
            let trailing_length = links.len() >= 2
                && matches!(links.last(), Some(ChainLink::Field(f)) if f == "length");
            if is_length || trailing_length {
                let len_base = if is_length {
                    format!("{}.as_ref()", root)
                } else {
                    format!(
                        "({}).as_ref()",
                        json_member_links(
                            &format!("{}.as_ref()", root),
                            &links[..links.len() - 1],
                            true,
                            ctx.in_lib.get()
                        )
                    )
                };
                return Ok(JsValue::new(js_len_of_opt_value(&len_base), JsType::Num));
            }
            let final_code = json_member_links(
                &format!("{}.as_ref()", root),
                &links,
                false,
                ctx.in_lib.get(),
            );
            let keep = json_member_links(
                &format!("{}.as_ref()", root),
                &links,
                true,
                ctx.in_lib.get(),
            );
            Ok(JsValue::new(final_code, JsType::OptStr)
                .with_json_leaf_truthy(format!("{}.unwrap_or(serde_json::Value::Null)", keep)))
        }
        // JSON-array filter result local (Vec<Value>): indexed access
        // `pushAIValue[0]?.ai_status` — get(i) then descend the links on
        // the Option<Value> element.
        Some(VarKind::JsonVec) => {
            if is_length {
                return Ok(JsValue::new(
                    format!("({}.len() as i64)", root),
                    JsType::Num,
                ));
            }
            // Leading index link: `v[0].a.b` — and a RUNTIME index
            // (`phones[i]`, `tempMobile[i]`, `list[i]["实名token"]`): the
            // KeyDyn payload is already `((i) as usize)`, which `Vec::get`
            // accepts, so both forms share one lowering.
            let leading_index = match links.first() {
                Some(ChainLink::Index(i)) => Some(i.to_string()),
                Some(ChainLink::KeyDyn(k)) => Some(vec_index_code(k)),
                _ => None,
            };
            if let Some(index) = leading_index {
                let rest = &links[1..];
                // B5d: a literal `0` index is `first()` (get_first); the
                // receiver is always a Vec<Value> local here.
                let elem = format!("{}.{}.cloned()", root, vec_index_access_str(&index));
                if rest.is_empty() {
                    return Ok(JsValue::new(elem, JsType::OptJson));
                }
                let base = format!("{}.as_ref()", elem);
                let final_code = json_member_links(&base, rest, false, ctx.in_lib.get());
                let keep = json_member_links(&base, rest, true, ctx.in_lib.get());
                return Ok(
                    JsValue::new(final_code, JsType::OptStr).with_json_leaf_truthy(format!(
                        "{}.unwrap_or(serde_json::Value::Null)",
                        keep
                    )),
                );
            }
            // Field-first chain on a Vec<Value> is not valid JS — reject.
            Err(unsupported("member_on_json_vec", ctx, expr))
        }
        // Array locals (M2 batch3): `arr.length` — membership via the
        // identifier; only `.length` is a meaningful member on arrays here.
        Some(kind @ (VarKind::VecStr | VarKind::StrSet | VarKind::StrMap)) => {
            chain_array_local(root, kind, links, is_length, ctx, expr)
        }
        Some(VarKind::OptStrArr) => {
            if is_length {
                return Ok(JsValue::new(
                    format!("{}.as_ref().map_or(0, |v| v.len() as i64)", root),
                    JsType::Num,
                ));
            }
            // `optVec?.[0]` — indexed access on Option<Vec<String>>.
            if links.len() == 1 {
                if let ChainLink::Index(i) = links[0] {
                    return Ok(JsValue::new(
                        format!(
                            "{}.as_ref().and_then(|v| v.{}.cloned())",
                            root,
                            vec_index_access(i)
                        ),
                        JsType::OptStr,
                    ));
                }
            }
            Err(unsupported("member_on_nullable_array_local", ctx, expr))
        }
        // `Vec<Option<String>>` local (a `map` over a projection struct list
        // with a nullable leaf). Only `.length` is supported: JS array length
        // counts every slot, including the ones that held `undefined`.
        Some(VarKind::VecOptStr) => {
            if is_length {
                return Ok(JsValue::new(format!("{}.len() as i64", root), JsType::Num));
            }
            Err(unsupported("member_on_vec_opt_str", ctx, expr))
        }
        // Struct-list local (e.g. `attr_list` from `order.attr_info?.
        // attr_list || []`): extend the recorded chain with the new links
        // and re-run the full projection walk from the original root —
        // identical to writing the chain in one expression. This handles
        // `attrList[0].field`-style access on the bound list local.
        Some(VarKind::OptStructList {
            root: src_root,
            path,
            owned,
        }) => chain_struct_list(
            root, src_root, path, owned, links, is_length, ctx, scope, expr,
        ),
        // find-result ELEMENT local (e.g. `fkbObj.attr_value`): the local is
        // `Option<elem>`; a single field link resolves through the original
        // projection walk + the field access wrapped in as_ref().and_then:
        //   fkbObj.as_ref().and_then(|x| x.attr_value.clone())
        // The leaf type comes from the schema walk (OptStr for scalar
        // leaves — the element struct fields are all Option<String> in
        // practice; numeric leaves resolve to OptNum).
        Some(VarKind::StructElemOwned {
            root: src_root,
            path,
        }) => {
            if links.len() != 1 {
                return Err(unsupported("member_on_find_result", ctx, expr));
            }
            let field = match &links[0] {
                ChainLink::Field(f) => f.clone(),
                ChainLink::Index(_) => return Err(unsupported("member_on_find_result", ctx, expr)),
                ChainLink::KeyDyn(_) => {
                    return Err(unsupported("member_on_find_result", ctx, expr));
                }
            };
            let src_root = src_root.clone();
            let path = path.clone();
            let _struct_name = match scope.lookup(&src_root) {
                Some(VarKind::Projection { struct_name }) => struct_name.clone(),
                _ => return Err(unsupported("find_result_root_lost", ctx, expr)),
            };
            // Containment: the element's own projected sub-fields.
            if let Some(tree) = &ctx.projection_tree {
                let mut full_links: Vec<ChainLink> =
                    path.iter().map(|s| decode_chain_link(s)).collect();
                full_links.push(ChainLink::Field(field.clone()));
                check_chain_in_projection(tree, &full_links)?;
            }
            // Leaf type via the schema walk.
            let mut schema_links: Vec<ChainLink> =
                path.iter().map(|s| decode_chain_link(s)).collect();
            schema_links.push(ChainLink::Field(field.clone()));
            let js_ty = chain_leaf_js_ty(ctx, &schema_links);
            Ok(JsValue::new(
                format!("{}.as_ref().and_then(|x| x.{}.clone())", root, field),
                js_ty,
            ))
        }
        Some(VarKind::ClosureElemRef {
            root: src_root,
            path,
        }) => chain_closure_elem(root, src_root, path, links, ctx, expr),
        Some(VarKind::Operator { lib, .. }) => {
            // `operator.name` / `.account` / `.from` — the locals synthesized
            // by the `field_extract` inline emitter in stmt.rs. The suffix
            // table comes from the entry's config, not from this file.
            if links.len() == 1 {
                if let ChainLink::Field(ref f) = links[0] {
                    if let Some(spec) = inline_libraries::field_extract(lib) {
                        if spec.bindings.iter().any(|b| &b.local_suffix == f) {
                            return Ok(JsValue::new(format!("{}_{}", root, f), JsType::Str));
                        }
                    }
                }
            }
            Err(unsupported("member_on_operator_local", ctx, expr))
        }
        Some(VarKind::Extra) => {
            // `extra.xxx` or `extra?.xxx` — extract from serde_json::Value.
            // String fields: extra.get("xxx").and_then(|v| v.as_str()).map(|s| s.to_string())
            // Nested chains (`extra.cust?.num`) descend link-by-link via
            // build_json_value_chain. A trailing `.length` on an array
            // field maps to the array length (JS `arr?.length || 0`).
            if !links.is_empty() {
                // `extra.x.length` (2 links, last = "length") — array length.
                let trailing_length = links
                    .last()
                    .map(|l| matches!(l, ChainLink::Field(f) if f == "length"))
                    .unwrap_or(false);
                if trailing_length && links.len() >= 2 {
                    let inner = &links[..links.len() - 1];
                    // Ref chain: `extra.get("file_list")` is Option<&Value>;
                    // map to the array length via and_then (the owned
                    // `.cloned()` form would need an extra .as_ref()).
                    let base = build_json_value_chain_ref(root, inner);
                    return Ok(JsValue::new(
                        format!(
                            "{}.and_then(|v| v.as_array()).map_or(0, |a| a.len() as i64)",
                            base
                        ),
                        JsType::Num,
                    ));
                }
                return Ok(JsValue::new(
                    build_json_value_chain(root, &links, ctx.in_lib.get()),
                    JsType::OptStr,
                ));
            }
            Err(unsupported("member_on_extra", ctx, expr))
        }
        Some(VarKind::JsonTextLocal) => {
            // N17b: a literal-const local (`const fieldMapping = {...}` bound
            // as JSON text for the pair_split first arg) may ALSO be read
            // dynamically (`fieldMapping[orderType]`, js/order_data.js
            // queryZDOrder). Parse the text back into a Value and walk the
            // links dynamically — the literal is compile-time-constant so the
            // parse is semantically exact. Pure pass-through sites (no member
            // access) keep the `&str` binding at expr.rs:1150.
            if !links.is_empty() {
                // The text is a compile-time-constant object literal, so the
                // parse cannot fail in practice; a Null base makes any
                // miss-descent yield Null, matching JS `undefined` chains.
                let chain = format!(
                    "{{ let __lit = serde_json::from_str::<serde_json::Value>({root}).unwrap_or(serde_json::Value::Null); j(g(&__lit, {})).unwrap_or(serde_json::Value::Null) }}",
                    chain_path(&links)
                );
                return Ok(JsValue::new(chain, JsType::Json));
            }
            Err(unsupported("member_on_literal_const", ctx, expr))
        }
        // The undeclared-root fallback resolves MODULE-LEVEL consts and
        // globals — those tables are keyed by the JS name, so pass `js_root`
        // (the emitted `root` is the rust spelling and misses the lookup,
        // dropping the file at `string_method_in_chain` /
        // `find_recv_type`: routes/118 protocolConfig, func/user_control
        // ExamineConfig.businessTypeMapping.find).
        None => chain_undefined_root(js_root, links, ctx),
    }
}

// ============================================================================
// P3-3c-2: boundary-struct chains (C2 full depth)
// ============================================================================

/// The leaf kind of an accumulated boundary-chain value. Every value the
/// walker holds is `Option<leaf>` (the var binding starts `Option<S>` and
/// each step re-wraps), so a bare struct/array/map only appears as the
/// innermost shape here.
#[derive(Debug, Clone)]
enum BoundLeaf {
    Struct(String),
    Vec(Box<BoundLeaf>),
    MapV(Box<BoundLeaf>),
    /// A scalar leaf, with its Clone-vs-Copy materialisation flag.
    Scalar(BoundScalar),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundScalar {
    Str,
    I64,
    F64,
    Bool,
}

impl BoundScalar {
    /// `true` when moving a value of this kind needs no `.clone()` (the
    /// Copy kinds; String/Vec/struct/map leaves clone inside the adapter).
    fn is_copy(self) -> bool {
        !matches!(self, BoundScalar::Str)
    }
}

/// Map an artifact `Shape` (already Option-unwrapped by the step adapter)
/// to the chain's leaf kind. Every scalar kind the boundary tables carry is
/// structural; `Dynamic`/`Unstructured` never reach here (the field table
/// only holds complete-struct fields).
fn bound_leaf_of_shape(shape: &crate::boundary_sig::Shape) -> Result<BoundLeaf, String> {
    use crate::boundary_sig::Shape;
    Ok(match shape {
        Shape::Struct(s) => BoundLeaf::Struct(s.clone()),
        Shape::Arr(inner) => BoundLeaf::Vec(Box::new(bound_leaf_of_shape(inner)?)),
        Shape::MapV(inner) => BoundLeaf::MapV(Box::new(bound_leaf_of_shape(inner)?)),
        Shape::Scalar(crate::boundary_sig::ScalarKind::I64) => BoundLeaf::Scalar(BoundScalar::I64),
        Shape::Scalar(crate::boundary_sig::ScalarKind::F64) => BoundLeaf::Scalar(BoundScalar::F64),
        Shape::Scalar(crate::boundary_sig::ScalarKind::Str) => BoundLeaf::Scalar(BoundScalar::Str),
        Shape::Scalar(crate::boundary_sig::ScalarKind::Bool) => {
            BoundLeaf::Scalar(BoundScalar::Bool)
        }
        Shape::Scalar(crate::boundary_sig::ScalarKind::Unit) => {
            return Err("unit-typed leaf".to_string());
        }
        Shape::Opt(_) => return Err("double-Option shape".to_string()),
        Shape::Dynamic | Shape::Unstructured => {
            return Err("dynamic/un-derivable shape".to_string());
        }
    })
}

/// Deep member chain on a boundary-struct local (P3-3c-2 / C2): nested
/// structs, array indexes (`x.f?.[0]?.g`), string bracket keys on struct
/// fields and dynamic keys on `Map<..>` fields. Step typing is
/// table-driven: each Field link resolves in the process-wide boundary
/// field table of the CURRENT struct and its artifact type drives the
/// Option adapter — the same idioms the projection engine uses
/// (`as_ref().and_then(..)` for optional fields, `as_deref().and_then(|v|
/// v.get(i)).cloned()` for element reads). Nothing demotes into the Value
/// domain: a shape the tables cannot type is a hard error.
pub(super) fn boundary_struct_chain(
    root: &str,
    struct_name: &str,
    links: Vec<ChainLink>,
    ctx: &RouteCtx,
    expr: &Expression,
) -> Result<JsValue, TranslateError> {
    if links.is_empty() {
        // A bare identifier reached the chain walker — the identifier path
        // owns that (OptStruct value), not this arm.
        return Err(unsupported("boundary_chain_empty", ctx, expr));
    }

    // Trailing `.length` / `.size` — resolve the prefix chain, then read
    // the length off the resulting leaf (JS `undefined` counts as 0; the
    // corpus guards every such read with a falsy test).
    if let Some(ChainLink::Field(name)) = links.last() {
        if name == "length" && links.len() >= 2 {
            let prefix = links[..links.len() - 1].to_vec();
            let base = boundary_struct_chain(root, struct_name, prefix, ctx, expr)?;
            return match base.ty {
                JsType::OptList | JsType::OptStrArr => Ok(JsValue::new(
                    format!("{}.as_ref().map_or(0, |v| v.len() as i64)", base.code),
                    JsType::Num,
                )),
                JsType::OptStr => Ok(JsValue::new(
                    format!("{}.map_or(0, |s| s.len() as i64)", base.code),
                    JsType::Num,
                )),
                _ => Err(unsupported("boundary_length_on_leaf", ctx, expr)),
            };
        }
    }

    let mut code = root.to_string();
    let mut leaf = BoundLeaf::Struct(struct_name.to_string());

    for (i, link) in links.iter().enumerate() {
        match (link, &leaf) {
            (ChainLink::Field(f), BoundLeaf::Struct(s)) => {
                let fields = crate::boundary_sig::boundary_field_table(s)
                    .ok_or_else(|| unsupported("boundary_chain_struct_unresolved", ctx, expr))?;
                let ty_text = fields.get(f).ok_or_else(|| {
                    TranslateError::unsupported(
                        "boundary_chain_field",
                        format!("`{s}.{f}` has no typed access path (struct `{s}`, link {i})"),
                    )
                })?;
                let shape = crate::boundary_sig::Shape::parse(ty_text);
                // Same ident rule as the struct def (field_ident — raw
                // names), NOT rust_ident's snake-casing.
                let field = crate::boundary_emit::field_ident(f).0;
                match shape {
                    crate::boundary_sig::Shape::Opt(ref inner) => {
                        // Optional field: the and_then adapter flattens the
                        // field's own Option into the chain's.
                        let inner_leaf = bound_leaf_of_shape(inner).map_err(|why| {
                            TranslateError::unsupported(
                                "boundary_chain_shape",
                                format!("`{s}.{f}`: {why}"),
                            )
                        })?;
                        let owned = if matches!(inner_leaf, BoundLeaf::Scalar(k) if k.is_copy()) {
                            String::new()
                        } else {
                            ".clone()".to_string()
                        };
                        code = format!("{}.as_ref().and_then(|x| x.{field}{owned})", code);
                        leaf = inner_leaf;
                    }
                    ref other => {
                        // Non-optional field: map wraps the value in the
                        // chain's own Option once.
                        let inner_leaf = bound_leaf_of_shape(other).map_err(|why| {
                            TranslateError::unsupported(
                                "boundary_chain_shape",
                                format!("`{s}.{f}`: {why}"),
                            )
                        })?;
                        let owned = if matches!(inner_leaf, BoundLeaf::Scalar(k) if k.is_copy()) {
                            String::new()
                        } else {
                            ".clone()".to_string()
                        };
                        code = format!("{}.as_ref().map(|x| x.{field}{owned})", code);
                        leaf = inner_leaf;
                    }
                }
            }
            (ChainLink::Index(idx), BoundLeaf::Vec(elem)) => {
                let access = vec_index_access(*idx);
                let owned = match **elem {
                    BoundLeaf::Scalar(k) if k.is_copy() => ".copied()",
                    _ => ".cloned()",
                };
                code = format!("{}.as_deref().and_then(|v| v.{access}){owned}", code);
                leaf = (**elem).clone();
            }
            (ChainLink::KeyDyn(_), _) => {
                // Dynamic keys on a boundary `Map<..>` leaf await the W3
                // inference batch (dyn-key read recording); the key
                // expression's payload form (String vs &str) needs its
                // typed accessor decided together with the Map leaf arms.
                return Err(TranslateError::unsupported(
                    "boundary_chain_dynamic_key",
                    format!("dynamic key (link {i}) on a boundary leaf - pending dyn-key evidence"),
                ));
            }
            (ChainLink::Field(_), other) => {
                return Err(TranslateError::unsupported(
                    "boundary_chain_field_on_leaf",
                    format!("a field access (link {i}) on leaf {:?}", other),
                ));
            }
            (ChainLink::Index(_), other) => {
                return Err(TranslateError::unsupported(
                    "boundary_chain_index_on_leaf",
                    format!("an index read (link {i}) on leaf {:?}", other),
                ));
            }
        }
    }

    // Terminal JsType: the leaf decides what the consumers see.
    match leaf {
        BoundLeaf::Scalar(BoundScalar::Str) => Ok(JsValue::new(code, JsType::OptStr)),
        BoundLeaf::Scalar(BoundScalar::I64) => Ok(JsValue::new(code, JsType::OptNum)),
        BoundLeaf::Scalar(BoundScalar::F64) => Err(TranslateError::unsupported(
            "boundary_chain_f64_leaf",
            "an f64 leaf has no bounded JsType carrier - audit at row flip",
        )),
        BoundLeaf::Scalar(BoundScalar::Bool) => {
            // JS falsy semantics on a possibly-absent bool (`!resp.ok`):
            // undefined reads false — the projection engine's bool-leaf rule.
            Ok(JsValue::new(
                format!("{}.unwrap_or(false)", code),
                JsType::Bool,
            ))
        }
        BoundLeaf::Struct(_) => Ok(JsValue::new(code, JsType::OptStruct)),
        BoundLeaf::Vec(inner) => match *inner {
            BoundLeaf::Scalar(BoundScalar::Str) => Ok(JsValue::new(code, JsType::OptStrArr)),
            BoundLeaf::Struct(_) => Ok(JsValue::new(code, JsType::OptList)),
            other => Err(TranslateError::unsupported(
                "boundary_chain_list_leaf",
                format!("list leaf {:?} is not a boundary call-site type", other),
            )),
        },
        // A bare Map leaf reached as a chain TERMINAL — the consumption
        // arms land with the W3 (dyn-key) batch; fail closed until then.
        BoundLeaf::MapV(inner) => Err(TranslateError::unsupported(
            "boundary_chain_map_leaf",
            format!("a bare Map leaf ({inner:?}) has no chain consumer yet - pending W3 batch"),
        )),
    }
}

/// Normalize a runtime member key (`obj[key]`) into a code fragment that is
/// indexable by reference (the chain builders wrap it as `&(<code>)`).
///
/// L1 accepts the four shapes the corpus uses with a static type:
/// - `Str`          -> the String local itself
/// - `OptStr`       -> `.as_deref().unwrap_or("")` (a nullable projection
///   field reads as the empty string when missing — the map has no `""`
///   entry, so the lookup misses exactly like JS indexing undefined)
/// - `VecStrElem`   -> `AsRef::<str>::as_ref(x)`; a `&String` closure element
///   (`PHONE_TYPES.filter(t => order[t]?.order_type)`) derefs to `&str` so
///   the dynamic-key lookup (`order.get(t)`) resolves. `AsRef` rather than
///   `.as_str()`, which is unstable when the receiver is a `str` through an
///   extra auto-deref.
/// - `Num`          -> `(x as usize)` (array index)
///
/// `l2` additionally accepts the JSON-ish / optional-numeric leftovers
/// (`Json` / `Any` / `OptJson` / `OptNum`) by stringifying them; those are
/// shapes whose Rust type carries no static key form, so the string form is
/// the only faithful lowering. Returns `None` when no key form exists — the
/// caller then keeps its own L1/L2 error.
/// N11b: JS `arr[key]` on an ARRAY coerces the key to a slot index. A
/// `dynamic_key_code` Num payload is already a `usize` — keep it verbatim;
/// anything else (a string index from `template.list`, a JSON leaf) parses
/// as usize, and a non-numeric key misses (JS undefined) like any OOB read.
pub(crate) fn vec_index_code(k: &str) -> String {
    if k.trim_end().ends_with("as usize") {
        k.to_string()
    } else {
        format!("({k}).parse::<usize>().unwrap_or(usize::MAX)")
    }
}

pub(crate) fn dynamic_key_code(key_v: &JsValue, l2: bool) -> Option<String> {
    Some(match key_v.ty {
        JsType::Str => key_v.code.clone(),
        JsType::OptStr => key_v.unwrap_str_or_empty(),
        JsType::VecStrElem => format!("AsRef::<str>::as_ref({})", key_v.code),
        // A runtime numeric key stays BARE: `i as usize` parses in every
        // consumer slot (`.get(..)`, `X(..)`, `[..]`) — the wrap was clippy
        // unused_parens on the generated output.
        JsType::Num => format!("{} as usize", key_v.code),
        // B1: `o?.[parseInt(k.slice(1, -1))]` (remind_task getNestedValue) —
        // a Float key. JS ToPropertyKey on a Number is its digit string and
        // the corpus slot is array-INDEX-shaped; truncate to i64 exactly the
        // way the index is consumed (parseInt values are integral).
        JsType::Float => format!("({} as i64) as usize", key_v.code),
        // L2: a JSON value used as a key — `routeAndDelayMapping[order.status
        // ?.status_id]` where the status id reads back as a Value. Its string
        // form when it is a string, else its JSON text (JS ToPropertyKey).
        JsType::Json | JsType::Any | JsType::OptJson if l2 => format!(
            "({k}).as_str().map(|s| s.to_string()).unwrap_or_else(|| ({k}).to_string())",
            k = key_v.code
        ),
        // L2: `Option<i64>` — an optional numeric projection leaf
        // (`targetMapping[order.status?.status_id]`). Absent = JS
        // `undefined` -> the "" key, which misses like any missing entry.
        JsType::OptNum if l2 => {
            format!("{}.map(|n| n.to_string()).unwrap_or_default()", key_v.code)
        }
        _ => return None,
    })
}

/// Pre-shape a KeyDyn payload: a reference-typed key renders as
/// `AsRef::<str>::as_ref(ident)` — the established borrow-form
/// `dyn_key_arg` passes BARE (a leading `&` at the key slot would
/// re-borrow a reference — clippy needless_borrow; a bare ident would
/// be re-wrapped by dyn_key_arg; `&**` would trip explicit_auto_deref
/// at the `&str` key slot). Covers:
/// - a `VecStrElem` key (a `&String` closure element,
///   `Object.keys(x).map(item => x[item])`);
/// - a borrowed `&str` ident (a map param over `.iter().copied()`, the
///   scope ref-set).
///
/// Every other key shape keeps its `dynamic_key_code` text.
fn keydyn_payload(key_v: &JsValue, code: String) -> String {
    if crate::rust_translator::jsvalue::is_rust_identifier(code.trim())
        && (key_v.ty == JsType::VecStrElem || (key_v.ty == JsType::Str && key_v.borrowed_str))
    {
        return format!("AsRef::<str>::as_ref({code})");
    }
    code
}

/// Render a runtime member key for a key-taking slot: `K(..)` inside a
/// chain path, `Value::get(..)` / `get_mut(..)`. A key expression that
/// already yields `&str` (a string literal, an `as_deref` / `AsRef`
/// coercion from `dynamic_key_code`, a pre-shaped `&**item` reference,
/// a borrow-wise `unwrap_or("")` chain read) passes BARE — `&(..)` would
/// re-borrow a reference (clippy `needless_borrow` on the generated
/// output, and serde `Index` already covers `&str`). A String local
/// keeps the borrow: the `&String` deref coercion is load-bearing.
pub(crate) fn dyn_key_arg(k: &str) -> String {
    let t = k.trim();
    let already_str_ref = (t.len() >= 2 && t.starts_with('"') && t.ends_with('"'))
        || t.ends_with(".as_deref().unwrap_or(\"\")")
        || t.ends_with(".unwrap_or(\"\")")
        || t.contains("AsRef::<str>::as_ref")
        || t.starts_with("&**")
        // A runtime NUMERIC key (`(i as usize)`): the `.get(..)` slot
        // takes the usize by VALUE — `&(..)` is
        // needless_borrows_for_generic_args.
        || t.contains(" as usize");
    if already_str_ref {
        k.to_string()
    } else {
        format!("&({})", k)
    }
}

/// The `serde_json::Value::get(..)` flavour of [`dyn_key_arg`]: the slot
/// takes `I: Index` BY VALUE, and serde_json implements Index for
/// `String`, `&str` and `usize` alike. A TEMPORARY key (a call result —
/// format!/to_string()/map().unwrap_or_default() chains, the borrow-wise
/// `unwrap_or("")` reads, casts) therefore passes BARE: the `&(..)` wrap
/// was clippy needless_borrows_for_generic_args on the generated output
/// (moving a temporary is free). A PLACE keeps the borrow — a bare
/// identifier is a String local whose move could break later reads, a
/// field path (`a.b`) or index (`a[i]`) cannot move out at all. The
/// movability test runs on the text WITHOUT fully-wrapping outer parens
/// so `(a.b)` classifies like `a.b`.
pub(crate) fn dyn_get_key(k: &str) -> String {
    let t = crate::rust_translator::expr::unwrap_outer_parens(k.trim()).trim();
    let bare = (t.len() >= 2 && t.starts_with('"') && t.ends_with('"'))
        || t.ends_with(".unwrap_or(\"\")")
        || t.contains("AsRef::<str>::as_ref")
        || t.starts_with("&**")
        || t.contains(" as usize")
        || t.ends_with(')');
    if bare {
        k.to_string()
    } else {
        format!("&({})", k)
    }
}

/// Emit the runtime path literal a chain primitive walks:
/// `&[K("a"), K("b"), X(0)]`.
///
/// `Field` -> `K("f")` (a static field), `Index` -> `X(i)`, `KeyDyn` ->
/// `K(&(expr))` — a runtime STRING key (the `&String`/`&&str` at the variant
/// constructor coerces to `&str`), or `X(expr)` for a runtime NUMERIC key
/// (`dynamic_key_code` renders `Num` as `(x as usize)`, which `K` cannot
/// express).
///
/// The slice is always built inline, in the same expression as the call: a
/// `let path = &[K(&k)];` hoisted across statements would die at the end of
/// the block (E0716) as soon as `k` is a temporary.
pub(crate) fn chain_path(links: &[ChainLink]) -> String {
    let segs: Vec<String> = links
        .iter()
        .map(|link| match link {
            ChainLink::Field(f) => format!("K(\"{}\")", f),
            ChainLink::Index(i) => format!("X({})", i),
            ChainLink::KeyDyn(k) => {
                // A NUMERIC runtime key is already `((i) as usize)` —
                // `dynamic_key_code` renders `Num` that way, and `K(&str)`
                // cannot express it. A string key is a local or a `String`
                // expression, passed by reference so the local is not moved.
                // A NUMERIC runtime key is already `i as usize` — BARE
                // from `dynamic_key_code` — possibly still wrapped by older
                // emit sites; `X(&str)` cannot express it, `K` cannot take it.
                if k.trim_end().ends_with("as usize") {
                    format!("X({})", unwrap_outer_parens(k))
                } else {
                    format!("K({})", dyn_key_arg(k))
                }
            }
        })
        .collect();
    format!("&[{}]", segs.join(", "))
}

/// Build a Rust access chain for `root.link0.link1...linkN` on a
/// `serde_json::Value` local, extracting a STRING leaf:
/// `u(g(&root, &[K("a"), K("b")]))`.
///
/// `total` (lib layer) selects `ut` instead: a non-string leaf renders as its
/// JSON text rather than collapsing to `None` (redis `res.incr` / `res.lrange`).
/// Normalize a chain ROOT for emission: a BARE identifier is a JS name
/// and gets the rust spelling ([`rust_ident`] — snake_case, keyword
/// escaping; idempotent); anything else is already-rendered code (a call
/// result, an `.await` chain) and passes through untouched. The callers
/// pass both kinds — the decl/loop sites hand over the JS root identifier,
/// the chain walker hands over a rendered base expression.
fn chain_root(root: &str) -> std::borrow::Cow<'_, str> {
    let t = root.trim();
    if crate::rust_translator::jsvalue::is_rust_identifier(t) {
        std::borrow::Cow::Owned(rust_ident(t))
    } else {
        std::borrow::Cow::Borrowed(root)
    }
}

pub(crate) fn build_json_value_chain(root: &str, links: &[ChainLink], total: bool) -> String {
    let root = chain_root(root);
    let leaf = if total { "ut" } else { "u" };
    format!("{}(g(&({}), {}))", leaf, root, chain_path(links))
}

/// Build the member-descend expression applied to an `Option<&Value>` base
/// (an `.as_ref()`-ed local, a `find()` result, a `Vec<Value>` element).
/// `keep=false` extracts a string leaf; `keep=true` keeps an owned `Value`.
///
/// The base is passed WHOLE to `go` rather than spliced into the path: the
/// four call sites all start from an `Option<&Value>`, which `g` cannot take.
pub(super) fn json_member_links(
    base: &str,
    links: &[ChainLink],
    keep: bool,
    total: bool,
) -> String {
    let leaf = if keep {
        "j"
    } else if total {
        "ut"
    } else {
        "u"
    };
    format!("{}(go({}, {}))", leaf, base, chain_path(links))
}

/// Turn a recorded "kept Value" expression into a BORROWED
/// `Option<&Value>`-producing prefix. `as_ref()` is uniformly safe: on an
/// OWNED `Option<Value>` chain (one that ends in `.cloned()`) it is what
/// stops every downstream `v.get(..)` from borrowing a temporary (E0515);
/// on an already-borrowed `Option<&Value>` it yields `Option<&&Value>`,
/// which auto-derefs to the same `Value`.
pub(super) fn json_keep_borrow(keep: &str) -> String {
    format!("({}).as_ref()", strip_outer_parens(keep))
}

/// N31: JS `.length` is TYPE-AGNOSTIC — a string leaf counts characters
/// (UTF-16 code units in JS; `chars().count()` matches for the corpus's
/// ASCII/BMP content), an array leaf counts elements, anything else is 0.
/// The earlier array-only forms returned 0 for STRING leaves (118
/// `reqCode.length >= 16` — a CRM code string — never fired) and the
/// JsonLeaf multi-link form fell through with `.length` as a phantom JSON
/// field (gps_limit `fields["myself.code"].length`, an ES fields ARRAY).
/// `opt_ref` must be an `Option<&Value>` expression.
fn js_len_of_opt_value(opt_ref: &str) -> String {
    // S1 anchor (emitted): ES 22.1.4.1 String instance length — chars().count()
    // (BMP-exact vs UTF-16 units; astral chars count 1 vs 2 — registered).
    // Array leaves fall back to the element count (ES 23.1.4.1).
    format!(
        "{}.and_then(|v| v.as_str().map(|s| s.chars().count() as i64).or_else(|| v.as_array().map(|a| a.len() as i64))).unwrap_or(0)",
        opt_ref
    )
}

/// N31 direct-`&Value` variant of [`js_len_of_opt_value`].
fn js_len_of_value(v: &str) -> String {
    format!(
        "({v}).as_str().map(|s| s.chars().count() as i64).or_else(|| ({v}).as_array().map(|a| a.len() as i64)).unwrap_or(0)",
        v = v
    )
}

/// Like `build_json_value_chain` but KEEPS the final link as an owned
/// `serde_json::Value` instead of extracting a string leaf.
/// Used by the JsonProj host-call marshal: the library fn reads arbitrary
/// fields off the argument (e.g. updateSignComplete's signDetailElement),
/// so the object must cross the boundary as JSON, not as a string.
///
/// `signResp.signDataInfo.signDetail[0]` ->
///   j(g(&signResp, &[K("signDataInfo"), K("signDetail"), X(0)]))
pub(crate) fn build_json_value_chain_keep(root: &str, links: &[ChainLink]) -> String {
    let root = chain_root(root);
    format!("j(g(&({}), {}))", root, chain_path(links))
}

/// Borrowed form of [`build_json_value_chain_keep`]: the chain resolves to
/// `Option<&Value>` (no `.cloned()` on the leaf). Used where the caller only
/// needs to RE-READ the Value (e.g. a for-of guard
/// `if let Some(list) = chain.and_then(|v| v.as_array())` — an owned leaf
/// would make the closure borrow its own local, a compile error E0515).
pub(crate) fn build_json_value_chain_ref(root: &str, links: &[ChainLink]) -> String {
    let root = chain_root(root);
    format!("g(&({}), {})", root, chain_path(links))
}

/// Borrowed-root form of [`build_json_value_chain`]: the root local is
/// already a `&Value` (a CardJson loop / find-closure variable), so
/// `g(&root)` would re-borrow a reference (`&&Value`) — clippy
/// `needless_borrow` on the generated output, while the `g` family takes
/// `&Value` directly.
pub(crate) fn build_json_value_chain_borrowed(
    root: &str,
    links: &[ChainLink],
    total: bool,
) -> String {
    let root = chain_root(root);
    let leaf = if total { "ut" } else { "u" };
    format!("{}(g({}, {}))", leaf, root, chain_path(links))
}

/// Borrowed-root [`build_json_value_chain_keep`].
pub(crate) fn build_json_value_chain_keep_borrowed(root: &str, links: &[ChainLink]) -> String {
    let root = chain_root(root);
    format!("j(g({}, {}))", root, chain_path(links))
}

/// Borrowed-root [`build_json_value_chain_ref`].
pub(crate) fn build_json_value_chain_ref_borrowed(root: &str, links: &[ChainLink]) -> String {
    let root = chain_root(root);
    format!("g({}, {})", root, chain_path(links))
}

/// Mutable form of [`build_json_value_chain_ref`]: the chain resolves to
/// `Option<&mut Value>`, so a nested slot can be written in place
/// (`allRoute[scene][status] = []`, `…​.push(x)`). Same link encodings.
pub(crate) fn build_json_value_chain_mut(root: &str, links: &[ChainLink]) -> String {
    let root = chain_root(root);
    // The empty path is the root itself — an owned `Some(&mut root)` rather
    // than a zero-length walk, so callers keep the same shape.
    if links.is_empty() {
        return format!("Some(&mut {root})");
    }
    format!("gm(&mut ({root}), {})", chain_path(links))
}

/// [`member_chain_root_links`] plus RUNTIME keys: `obj[keyExpr]` becomes
/// [`ChainLink::KeyDyn`]. Used by the mutable JSON paths, where the corpus
/// indexes with a loop variable (`allRoute[scene][route.nextStatus]`).
pub(super) fn member_chain_root_links_dyn(
    expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Option<(String, Vec<ChainLink>)> {
    let mut links: Vec<ChainLink> = Vec::new();
    let mut cursor = expr;
    loop {
        match cursor {
            Expression::StaticMemberExpression(m) => {
                links.push(ChainLink::Field(m.property.name.to_string()));
                cursor = &m.object;
            }
            Expression::ComputedMemberExpression(m) => {
                match &m.expression {
                    Expression::StringLiteral(key) => {
                        links.push(ChainLink::Field(key.value.to_string()));
                    }
                    Expression::NumericLiteral(lit) => {
                        links.push(ChainLink::Index(lit.value as i64));
                    }
                    _ => {
                        let key_v = translate_expr(&m.expression, ctx, scope).ok()?;
                        let code = dynamic_key_code(&key_v, true)?;
                        links.push(ChainLink::KeyDyn(keydyn_payload(&key_v, code)));
                    }
                }
                cursor = &m.object;
            }
            Expression::ParenthesizedExpression(p) => cursor = &p.expression,
            Expression::Identifier(id) => {
                links.reverse();
                return Some((id.name.to_string(), links));
            }
            _ => return None,
        }
    }
}

/// If `expr` is a (possibly optional-chained / parenthesized) member chain,
/// return its (root identifier, links) — mirroring the collection loop in
/// `translate_member_chain` without producing code. None for non-chains.
pub(crate) fn member_chain_root_links(expr: &Expression<'_>) -> Option<(String, Vec<ChainLink>)> {
    let mut links: Vec<ChainLink> = Vec::new();
    let mut cursor = expr;
    loop {
        match cursor {
            Expression::StaticMemberExpression(m) => {
                links.push(ChainLink::Field(m.property.name.to_string()));
                cursor = &m.object;
            }
            Expression::ComputedMemberExpression(m) => match &m.expression {
                Expression::StringLiteral(key) => {
                    links.push(ChainLink::Field(key.value.to_string()));
                    cursor = &m.object;
                }
                Expression::NumericLiteral(lit) => {
                    links.push(ChainLink::Index(lit.value as i64));
                    cursor = &m.object;
                }
                // A runtime key (`obj[key]`) — same KeyDyn recording.
                Expression::Identifier(k) => {
                    links.push(ChainLink::KeyDyn(rust_ident(&k.name)));
                    cursor = &m.object;
                }
                _ => return None,
            },
            Expression::ParenthesizedExpression(p) => {
                cursor = &p.expression;
            }
            Expression::ChainExpression(chain) => match chain.expression.as_member_expression() {
                Some(MemberExpression::StaticMemberExpression(m)) => {
                    links.push(ChainLink::Field(m.property.name.to_string()));
                    cursor = &m.object;
                }
                Some(MemberExpression::ComputedMemberExpression(m)) => match &m.expression {
                    Expression::StringLiteral(key) => {
                        links.push(ChainLink::Field(key.value.to_string()));
                        cursor = &m.object;
                    }
                    Expression::NumericLiteral(lit) => {
                        links.push(ChainLink::Index(lit.value as i64));
                        cursor = &m.object;
                    }
                    // A runtime key (`obj[key]` — util.js removeEmpty):
                    // recorded as KeyDyn so JSON-mutating consumers can
                    // lower it via the dynamic getters.
                    Expression::Identifier(k) => {
                        links.push(ChainLink::KeyDyn(rust_ident(&k.name)));
                        cursor = &m.object;
                    }
                    _ => return None,
                },
                _ => return None,
            },
            Expression::Identifier(id) => {
                if links.is_empty() {
                    return None;
                }
                links.reverse();
                return Some((id.name.to_string(), links));
            }
            _ => return None,
        }
    }
}

fn chain_json_value(
    root: &str,
    links: Vec<ChainLink>,
    is_length: bool,
    ctx: &RouteCtx,
    root_ref: bool,
) -> Result<JsValue, TranslateError> {
    // An owned `Value` root needs the real `g(&root, ..)` borrow; an
    // `&serde_json::Value` lib-fn param (the scope ref-set) passes bare
    // — a leading `&` re-borrows a reference (clippy needless_borrow on
    // the generated output). Same pick pattern as `chain_card_json`.
    let pick_chain: fn(&str, &[ChainLink], bool) -> String = if root_ref {
        build_json_value_chain_borrowed
    } else {
        build_json_value_chain
    };
    let pick_keep: fn(&str, &[ChainLink]) -> String = if root_ref {
        build_json_value_chain_keep_borrowed
    } else {
        build_json_value_chain_keep
    };
    if links.is_empty() {
        let v = JsValue::new(root.to_string(), JsType::Json);
        return Ok(if root_ref { v.with_borrowed_str() } else { v });
    }
    // `jsonArr.length` — JS array length on a dynamic Value local
    // (e.g. `employee.length > 0` where employee = (await
    // graphql(...)).entity_eq, an array). N31: TYPE-AGNOSTIC — a string
    // leaf counts characters, an array leaf counts elements; a non-
    // string non-array Value yields 0 (JS undefined.length is NaN,
    // which compares false — same verdict).
    if is_length {
        return Ok(JsValue::new(js_len_of_value(root), JsType::Num));
    }
    // N21: consumer-driven dynamic slot (`json_slot_hints`) — a local
    // declared from a single JSON link that the body later treats as
    // an array container (`todayDaily = []; todayDaily.push({...})`,
    // routes/182). The default single-link read extracts a string
    // leaf; here the whole Value is kept so the array ops compile.
    // Only `.push` / `x = [...]` set the hint, which the string-leaf
    // shape can never satisfy — files that already translate are
    // unaffected.
    if links.len() == 1 && ctx.json_slot_hints.borrow().contains(root) {
        let getter = match &links[0] {
            ChainLink::Field(f) => crate::rust_translator::jsvalue::rust_string_lit(f),
            ChainLink::Index(i) => format!("{}", i),
            ChainLink::KeyDyn(k) => dyn_get_key(k),
        };
        return Ok(JsValue::new(
            format!(
                "{}.get({}).cloned().unwrap_or(serde_json::Value::Null)",
                root, getter
            ),
            JsType::Json,
        ));
    }
    // Trailing `.length` on a multi-link chain (e.g.
    // `signResp.signDataInfo.signDetail?.length`): JS length of the
    // Value the chain resolves to — N31 type-agnostic (string chars /
    // array elements). Build the chain to the leaf, keep-form, then
    // take the JS length.
    if let Some(last) = links.last() {
        if matches!(last, ChainLink::Field(f) if f == "length") && links.len() >= 2 {
            let arr_chain = pick_keep(root, &links[..links.len() - 1]);
            return Ok(JsValue::new(
                js_len_of_opt_value(&format!("({}).as_ref()", arr_chain)),
                JsType::Num,
            ));
        }
    }
    // L2: a TERMINAL runtime key (`map[key]`) yields the raw Value —
    // JS indexing can return a string, array, or object, so the
    // string-leaf extraction would be wrong. Missing keys read as
    // Value::Null: falsy, and member chains / comparisons on it
    // behave exactly like JS undefined for the corpus patterns.
    if let Some(ChainLink::KeyDyn(_)) = links.last() {
        return Ok(JsValue::new(
            format!(
                "{}.unwrap_or(serde_json::Value::Null)",
                pick_keep(root, &links)
            ),
            JsType::Json,
        ));
    }
    // Lib return position with a declared JSON kind: the whole chain
    // is the returned Value (`return resp?.query_sign_by_seq`) —
    // keep the leaf as an owned Value instead of the default string
    // leaf. Missing key reads as Null (JS undefined serializes the
    // same way at the boundary).
    if ctx.lib_ret_wants_value.get() {
        return Ok(JsValue::new(
            format!(
                "{}.unwrap_or(serde_json::Value::Null)",
                pick_keep(root, &links)
            ),
            JsType::Json,
        ));
    }
    let final_code = pick_chain(root, &links, ctx.in_lib.get());
    // Attach the "kept Value" expression for truthiness: JS
    // `x.a.b` where b is an object must be truthy=true (the
    // as_str extraction is None, but the Value exists).
    let keep = pick_keep(root, &links);
    Ok(JsValue::new(final_code, JsType::OptStr)
        .with_json_leaf_truthy(format!("({}).unwrap_or(serde_json::Value::Null)", keep)))
}

fn chain_card_json(
    root: &str,
    links: Vec<ChainLink>,
    is_length: bool,
    ctx: &RouteCtx,
    root_owned: bool,
) -> Result<JsValue, TranslateError> {
    // An owned `Value` root needs the real `g(&root, ..)` borrow; a
    // `&Value` loop/closure variable passes bare (a leading `&` is clippy
    // `needless_borrow` on the generated output).
    let pick_chain: fn(&str, &[ChainLink], bool) -> String = if root_owned {
        build_json_value_chain
    } else {
        build_json_value_chain_borrowed
    };
    let pick_keep: fn(&str, &[ChainLink]) -> String = if root_owned {
        build_json_value_chain_keep
    } else {
        build_json_value_chain_keep_borrowed
    };
    if links.is_empty() {
        // A bare `&Value` use is a reference (borrowed_str) — truthiness
        // and &str/&Value sinks pass it bare.
        let v = JsValue::new(root.to_string(), JsType::Json);
        return Ok(if root_owned { v } else { v.with_borrowed_str() });
    }
    // Trailing `.length` — N31: TYPE-AGNOSTIC JS semantics (string chars /
    // array elements). Covers the single `length` link AND a trailing
    // `length` on a multi-link chain (which previously fell through with
    // `.length` as a phantom JSON field — unreachable under the old
    // `is_length` gate because that requires links == ["length"]).
    if is_length {
        return Ok(JsValue::new(js_len_of_value(root), JsType::Num));
    }
    if links.len() >= 2 && matches!(links.last(), Some(ChainLink::Field(f)) if f == "length") {
        let arr_chain = pick_keep(root, &links[..links.len() - 1]);
        return Ok(JsValue::new(
            js_len_of_opt_value(&format!("({}).as_ref()", arr_chain)),
            JsType::Num,
        ));
    }
    // L2: terminal runtime key yields the raw Value (see the
    // JsonValue arm above).
    if let Some(ChainLink::KeyDyn(_)) = links.last() {
        return Ok(JsValue::new(
            format!(
                "{}.unwrap_or(serde_json::Value::Null)",
                pick_keep(root, &links)
            ),
            JsType::Json,
        ));
    }
    let final_code = pick_chain(root, &links, ctx.in_lib.get());
    // Attach "kept Value" expression for truthiness (same as
    // JsonValue): `phone.warehouse_serial_num_entity` is an object
    // — as_str() is None, but the Value exists and must be truthy.
    let keep = pick_keep(root, &links);
    Ok(JsValue::new(final_code, JsType::OptStr)
        .with_json_leaf_truthy(format!("({}).unwrap_or(serde_json::Value::Null)", keep)))
}

fn chain_array_local(
    root: &str,
    kind: &VarKind,
    links: Vec<ChainLink>,
    is_length: bool,
    ctx: &RouteCtx,
    expr: &Expression,
) -> Result<JsValue, TranslateError> {
    // JS Set/Map `.size` -> element count (corpus:
    // `existCodes.size > 0`, `map.size === 0`).
    if links.len() == 1 {
        if let ChainLink::Field(k) = &links[0] {
            if k == "size" && matches!(kind, VarKind::StrSet | VarKind::StrMap) {
                return Ok(JsValue::new(
                    format!("({}.len() as i64)", root),
                    JsType::Num,
                ));
            }
        }
    }
    if is_length {
        return Ok(JsValue::new(format!("{}.len() as i64", root), JsType::Num));
    }
    // `vec[0]` / `vec[i]` — indexed access on Vec<String> (or a
    // `&[&str]` slice literal bound via this VarKind). OOB reads
    // bind None (JS undefined) via the OptStr type.
    if links.len() == 1 {
        match &links[0] {
            ChainLink::Index(i) => {
                return Ok(JsValue::new(
                    format!("{}.{}.cloned()", root, vec_index_access(*i)),
                    JsType::OptStr,
                ));
            }
            ChainLink::KeyDyn(k) if matches!(kind, VarKind::VecStr) => {
                // N11b: JS `arr[key]` on an ARRAY coerces the key to
                // a slot index (logistics_reserve
                // `waitInvalids[i]` with the `template.list` index
                // string). A non-numeric key misses (JS undefined)
                // like any OOB read. `dynamic_key_code`'s Num arm
                // already emits a `usize` — keep it verbatim.
                return Ok(JsValue::new(
                    format!("{}.get({}).cloned()", root, vec_index_code(k)),
                    JsType::OptStr,
                ));
            }
            ChainLink::KeyDyn(k) => {
                return Ok(JsValue::new(
                    format!("{}.get({}).cloned()", root, k),
                    JsType::OptStr,
                ));
            }
            _ => {}
        }
    }
    Err(unsupported("member_on_array_local", ctx, expr))
}

#[allow(clippy::too_many_arguments)]
fn chain_struct_list(
    root: &str,
    src_root: &str,
    path: &[String],
    owned: &bool,
    links: Vec<ChainLink>,
    is_length: bool,
    ctx: &RouteCtx,
    scope: &Scope,
    expr: &Expression,
) -> Result<JsValue, TranslateError> {
    let owned = *owned;
    // `listLocal.length` — JS array length. `length` is never part
    // of the projection tree; handle BEFORE the chain extension.
    if is_length {
        return Ok(JsValue::new(
            if owned {
                format!("({}.len() as i64)", root)
            } else {
                format!("{}.as_ref().map_or(0, |v| v.len() as i64)", root)
            },
            JsType::Num,
        ));
    }
    // An OWNED `Vec<T>` binds the element directly on index
    // (`sorted[0].field` is `&T`, not `Option<&T>`).
    if owned {
        if let Some(ChainLink::Index(i)) = links.first() {
            if links.len() == 1 {
                let mut schema_links: Vec<ChainLink> =
                    path.iter().map(|s| decode_chain_link(s)).collect();
                schema_links.push(ChainLink::Index(*i));
                if let Some(tree) = &ctx.projection_tree {
                    check_chain_in_projection(tree, &schema_links)?;
                }
                return Ok(JsValue::new(
                    format!("{}.{}", root, vec_index_access(*i)),
                    JsType::OptStruct,
                )
                .with_elem_chain(src_root, path.to_vec())
                .with_struct_ref());
            }
        }
    }
    let struct_name = match scope.lookup(src_root) {
        Some(VarKind::Projection { struct_name }) => struct_name.clone(),
        _ => return Err(unsupported("struct_list_root_lost", ctx, expr)),
    };
    let mut full_links: Vec<ChainLink> = path.iter().map(|s| decode_chain_link(s)).collect();
    full_links.extend(links);
    chain_from_projection(src_root, &struct_name, full_links, ctx)
}

fn chain_closure_elem(
    root: &str,
    src_root: &str,
    path: &[String],
    links: Vec<ChainLink>,
    ctx: &RouteCtx,
    expr: &Expression,
) -> Result<JsValue, TranslateError> {
    // N18a: `item.attr_list.length` (routes/27, routes/42) — the
    // borrowed element's projected LIST field, read for its length.
    // The borrow stays a borrow: clone the `Option<Vec<T>>` field and
    // count it. A non-list field keeps the old error.
    if links.len() == 2 && matches!(&links[1], ChainLink::Field(f) if f == "length") {
        if let ChainLink::Field(field) = &links[0] {
            let mut schema_links: Vec<ChainLink> =
                path.iter().map(|s| decode_chain_link(s)).collect();
            schema_links.push(ChainLink::Field(field.clone()));
            let is_list = ctx
                .schema
                .map(|s| chain_leaf_is_list(s, &schema_links))
                .unwrap_or(false);
            if is_list {
                // The element is a BORROW (`&elem`), so the field is
                // read straight off the bound param — the closure's
                // original root must NOT be re-entered (it ignores
                // the element identity and re-assumes an Option
                // root: `order.as_ref()` on a bare Route27 E0599s).
                let non_null = ctx
                    .schema
                    .map(|s| {
                        chain_step_kinds(s, &schema_links)
                            .last()
                            .copied()
                            .map(|k| k == StepKind::NonNullableList)
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                let code = if non_null {
                    format!("{}.{}.len() as i64", root, field)
                } else {
                    // `Option<Vec<_>>` field on the borrowed elem:
                    // borrow it for the count, no clone needed.
                    format!("{}.{}.as_ref().map_or(0, |v| v.len() as i64)", root, field)
                };
                return Ok(JsValue::new(code, JsType::Num));
            }
        }
    }
    // `item.field` inside a find/some/filter predicate: the closure
    // parameter is a REFERENCE into the list (`&elem` from
    // iter().find). Field access must stay a borrow —
    // `item.attr_name.clone()` — so the closure keeps capturing by
    // reference (consuming clones inside Iterator predicates fails
    // E0507). The leaf type resolves through the schema walk of the
    // original list chain + the new field link.
    if links.len() != 1 {
        return Err(unsupported("member_on_closure_elem", ctx, expr));
    }
    let field = match &links[0] {
        ChainLink::Field(f) => f.clone(),
        ChainLink::Index(_) => return Err(unsupported("member_on_closure_elem", ctx, expr)),
        ChainLink::KeyDyn(_) => return Err(unsupported("member_on_closure_elem", ctx, expr)),
    };
    // Containment: the element's own projected sub-fields.
    if let Some(tree) = &ctx.projection_tree {
        let mut full_links: Vec<ChainLink> = path.iter().map(|s| decode_chain_link(s)).collect();
        full_links.push(ChainLink::Field(field.clone()));
        check_chain_in_projection(tree, &full_links)?;
    }
    // Leaf type via the schema walk.
    let mut schema_links: Vec<ChainLink> = path.iter().map(|s| decode_chain_link(s)).collect();
    schema_links.push(ChainLink::Field(field.clone()));
    let leaf_ty = ctx
        .schema
        .and_then(|schema| resolve_chain_leaf_type(schema, &schema_links));
    // A non-null list field (`[T!]!`) is a bare `Vec<T>` — `.clone()`
    // already yields an owned Vec, so the list adapters must NOT add
    // `.as_ref()`/`.as_deref()` (there is no Option to unwrap).
    let non_null_list = ctx
        .schema
        .map(|s| {
            chain_step_kinds(s, &schema_links)
                .last()
                .copied()
                .map(|k| k == StepKind::NonNullableList)
                .unwrap_or(false)
        })
        .unwrap_or(false);
    let js_ty = match leaf_ty {
        Some("Int") | Some("Float") => JsType::OptNum,
        _ => {
            // A LIST leaf: `[String!]` is Option<Vec<String>>
            // (OptStrArr), but `[CompositeAttr!]!` is
            // Option<Vec<Struct>> (OptList) — the two take different
            // iterators (`map(|s| s.to_string())` vs `.iter()` with
            // struct field access), so the element base type decides.
            // Typing a struct list as OptStrArr produced
            // `Vec<Composite..>.as_deref()` (E0599).
            let is_list = ctx
                .schema
                .map(|s| chain_leaf_is_list(s, &schema_links))
                .unwrap_or(false);
            if is_list {
                match ctx
                    .schema
                    .and_then(|s| chain_leaf_list_elem_type(s, &schema_links))
                {
                    Some("String") => JsType::OptStrArr,
                    Some("Int") | Some("Float") => JsType::NumArr,
                    _ => JsType::OptList,
                }
            } else {
                JsType::OptStr
            }
        }
    };
    // A struct list carries the chain provenance so a nested
    // `.forEach` / `.find` on it can resolve element members.
    let v = JsValue::new(format!("{}.{}.clone()", root, field), js_ty);
    Ok(if v.ty == JsType::OptList {
        // The provenance must name the LIST, not the element it was
        // read from: `item.attr_list` inside a forEach over
        // `order.accept_complete_values` extends the element path with
        // the new field, so a nested `value.crm_req_code` walks
        // `accept_complete_values.attr_list.crm_req_code`. Reusing the
        // bare element path dropped `attr_list` and the nested member
        // failed containment (`chain_outside_projection`) — that is
        // what pushed `value.crm_req_code` (routes/22.js) into L3.
        let mut list_path = path.to_vec();
        list_path.push(encode_chain_link(&ChainLink::Field(field.clone())));
        // Direct `<root>.<field>` field read — an expression-position sort on
        // this value writes the sorted Vec back into the field (JS in-place
        // semantics, see JsValue::direct_field).
        let mut v = v.with_elem_chain(src_root, list_path).with_direct_field();
        // Carry the bare-`Vec` marker: a `[T!]!` leaf must NOT be
        // unwrapped as an Option at the consumer (`for … in
        // x.as_ref()` on a Vec is E0277).
        if non_null_list {
            v = v.with_non_null_list();
        }
        v
    } else {
        v
    })
}

fn chain_undefined_root(
    root: &str,
    links: Vec<ChainLink>,
    ctx: &RouteCtx,
) -> Result<JsValue, TranslateError> {
    // A module-level `const X = { ... }` object (`const_lookup`
    // kind "json"): the literal inlines as an `o([..])` Value
    // expression, so
    // member access must descend into that Value. Without this the
    // chain fell through to the undeclared-root fallback below and
    // returned `""` (Str), so `const c = MAP[key]; c.days` reported
    // `string_method_in_chain` (control_not_repeat_handling.js).
    if let Some(info) = ctx.const_lookup.get(root) {
        if info.kind == "json" {
            if links.len() == 1 {
                let getter = match &links[0] {
                    ChainLink::Field(f) => format!("\"{}\"", f),
                    ChainLink::Index(i) => format!("{}", i),
                    ChainLink::KeyDyn(k) => dyn_get_key(k),
                };
                // Same rule as `apply_links_on_value` on a JSON
                // base: a single link keeps the result DYNAMIC.
                return Ok(JsValue::new(
                    format!(
                        "{}.get({}).cloned().unwrap_or(serde_json::Value::Null)",
                        info.code, getter
                    ),
                    JsType::Json,
                ));
            }
            let keep = build_json_value_chain_keep(&info.code, &links);
            return Ok(JsValue::new(
                build_json_value_chain(&info.code, &links, ctx.in_lib.get()),
                JsType::OptStr,
            )
            .with_json_leaf_truthy(format!("({}).unwrap_or(serde_json::Value::Null)", keep)));
        }
        // N26: a MODULE-GLOBAL root (`let allProvinceMap = null;` at
        // module scope, control_address_include) — the value lives
        // behind `host.global_get`. A single link stays DYNAMIC (the
        // slot shape is unknown at translate time: the
        // `currentCityList[deliveryProvince]` slot holds an array);
        // deeper chains keep the Value via the same keep-chain the
        // "json" root uses. Without this arm the global root fell
        // through to the undeclared-root `""` fallback below and the
        // read silently produced an empty string.
        if info.kind == "global" {
            let root_expr = format!("host.global_get(\"{}\")", info.code);
            if links.len() == 1 {
                let getter = match &links[0] {
                    ChainLink::Field(f) => format!("\"{}\"", f),
                    ChainLink::Index(i) => format!("{}", i),
                    ChainLink::KeyDyn(k) => dyn_get_key(k),
                };
                return Ok(JsValue::new(
                    format!(
                        "{}.get({}).cloned().unwrap_or(serde_json::Value::Null)",
                        root_expr, getter
                    ),
                    JsType::Json,
                ));
            }
            let keep = build_json_value_chain_keep(&root_expr, &links);
            return Ok(JsValue::new(
                build_json_value_chain(&root_expr, &links, ctx.in_lib.get()),
                JsType::OptStr,
            )
            .with_json_leaf_truthy(format!("({}).unwrap_or(serde_json::Value::Null)", keep)));
        }
        // L5c: a module-level all-string-array const (`const CARDS =
        // ["master", ...]`, kind "str_arr"). The vec literal inlines at
        // the use site, so member chains on it are statically known:
        // - `CARDS.length`  -> `([..].len() as i64)` (Num)
        // - `CARDS[0]` / `CARDS[i]` -> `([..].get(<idx>).cloned())`
        //   (OptStr — an out-of-bounds runtime index reads as None,
        //   exactly JS `undefined`; mirrors the VecStr-value index at
        //   apply_links_on_value)
        // Both are read-only receiver positions, so the shared `vec![..]`
        // const code rebases to the plain `[..]` array literal
        // (`vec_lit_as_slice`, the B5d-pass-5 rule — a slice len/get needs
        // no heap vector, and clippy useless_vec stays silent).
        // Before this arm a str_arr root fell through to the
        // undeclared-root `""` fallback below: `i < CARDS.length`
        // became `i < ""` (silently dead loops, the `for i in 0..""`
        // E0308s of the range rework) and `CARDS[i]` hollowed to
        // `""` — a translation bug, not a source typo. Any other
        // member shape fails loudly instead of silently inlining "".
        if info.kind == "str_arr" {
            let arr_code = vec_lit_as_slice(&info.code);
            if links.len() == 1 {
                match &links[0] {
                    ChainLink::Field(f) if f == "length" => {
                        return Ok(JsValue::new(
                            format!("({}.len() as i64)", arr_code),
                            JsType::Num,
                        ));
                    }
                    ChainLink::Index(i) => {
                        return Ok(JsValue::new(
                            format!("{}.get({}).cloned()", arr_code, i),
                            JsType::OptStr,
                        ));
                    }
                    ChainLink::KeyDyn(k) if k.trim_end().ends_with("as usize") => {
                        return Ok(JsValue::new(
                            format!("{}.get({}).cloned()", arr_code, k),
                            JsType::OptStr,
                        ));
                    }
                    _ => {}
                }
            }
            return Err(TranslateError::unsupported(
                "str_arr_const_member",
                format!(
                    "unsupported member chain on all-string-array const `{root}` (only .length / [index])"
                ),
            ));
        }
    }
    // Unknown root: an undeclared identifier. In JS this would throw
    // a ReferenceError at runtime. In the corpus this only occurs as a
    // source-code typo (e.g. `ctord_cancel.reason` in 119整单作废.js
    // where the intended root is `resp`). Map to an empty string so
    // that string-concatenation contexts still compile; the value is
    // never meaningful at runtime (the JS would have thrown).
    Ok(JsValue::new("\"\"".to_string(), JsType::Str))
}

#[cfg(test)]
mod str_arr_const_tests {
    use super::*;
    use crate::rust_translator::env::ConstLookupInfo;
    use crate::rust_translator::env::VarKind;

    /// Parse `src` as a single expression statement and translate it
    /// through the L2 boundary entry (the path a real route takes) with
    /// the given const_lookup entries and scope locals bound.
    fn translate_const_chain(
        src: &str,
        consts: &[(&str, &str, &str)],
        locals: &[(&str, VarKind)],
    ) -> Result<JsValue, String> {
        let allocator = oxc::allocator::Allocator::default();
        let stype = oxc::span::SourceType::from_path("probe.js").unwrap_or_default();
        let ret = oxc::parser::Parser::new(&allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "{:?}", ret.diagnostics);
        let stmt: &oxc::ast::ast::Statement = ret.program.body.first().expect("one statement");
        let oxc::ast::ast::Statement::ExpressionStatement(es) = stmt else {
            panic!("expected an expression statement");
        };
        let mut ctx = RouteCtx::new("routes/probe.js", src, None);
        for (name, kind, code) in consts {
            ctx.const_lookup.insert(
                name.to_string(),
                ConstLookupInfo {
                    kind: kind.to_string(),
                    code: code.to_string(),
                },
            );
        }
        let mut scope = Scope::new();
        for (n, k) in locals {
            scope.declare(n, k.clone());
        }
        crate::rust_translator::defer::resolve_expr_owned(&es.expression, &ctx, &scope)
            .map_err(|e| e.to_string())
    }

    #[test]
    fn str_arr_const_length_is_num() {
        // `CARDS.length` (routes/177.js loop bound
        // `for (let i = 0; i < CARDS.length; i++)`): must be a Num so the
        // native-range lowering applies — NOT the silent `""` placeholder
        // that dead-looped the whole for.
        let v = translate_const_chain(
            "CARDS.length",
            &[(
                "CARDS",
                "str_arr",
                "vec![\"master\".to_string(), \"slave1\".to_string()]",
            )],
            &[],
        )
        .expect("str_arr .length translates");
        assert_eq!(v.ty, JsType::Num, "{}", v.code);
        // Read-only receiver: the shared `vec![..]` const code rebases to
        // the plain array literal (vec_lit_as_slice, B5d pass 5) so clippy
        // useless_vec stays silent.
        assert_eq!(
            v.code,
            "([\"master\".to_string(), \"slave1\".to_string()].len() as i64)"
        );
    }

    #[test]
    fn str_arr_const_literal_index_is_opt_str() {
        // `CARDS[0]` — bounds-safe element read; OOB stays None, exactly
        // JS `undefined`.
        let v = translate_const_chain(
            "CARDS[0]",
            &[("CARDS", "str_arr", "vec![\"master\".to_string()]")],
            &[],
        )
        .expect("str_arr literal index translates");
        assert_eq!(v.ty, JsType::OptStr, "{}", v.code);
        assert_eq!(v.code, "[\"master\".to_string()].get(0).cloned()");
    }

    #[test]
    fn str_arr_const_runtime_index_is_opt_str() {
        // `CARDS[i]` with a runtime Num index (routes/177.js body:
        // `const name = CARDS[i]`).
        let v = translate_const_chain(
            "CARDS[i]",
            &[("CARDS", "str_arr", "vec![\"master\".to_string()]")],
            &[("i", VarKind::Num)],
        )
        .expect("str_arr runtime index translates");
        assert_eq!(v.ty, JsType::OptStr, "{}", v.code);
        assert!(
            v.code.contains(".get(") && v.code.contains("as usize") && v.code.contains(".cloned()"),
            "{}",
            v.code
        );
    }

    #[test]
    fn str_arr_const_other_member_rejected() {
        // Unsupported shapes reject loudly — no silent "" (the "" fallback
        // stays reserved for genuinely undeclared roots).
        let err = translate_const_chain(
            "CARDS.bogus",
            &[("CARDS", "str_arr", "vec![\"a\".to_string()]")],
            &[],
        )
        .expect_err("unsupported member must reject");
        assert!(err.contains("str_arr_const_member"), "{err}");
        let err = translate_const_chain(
            "CARDS[i].length",
            &[("CARDS", "str_arr", "vec![\"a\".to_string()]")],
            &[("i", VarKind::Num)],
        )
        .expect_err("a multi-link chain on a str_arr const must reject");
        assert!(err.contains("str_arr_const_member"), "{err}");
    }

    #[test]
    fn undeclared_root_keeps_the_typo_fallback() {
        // The documented policy above: a genuinely undeclared root keeps
        // the "" placeholder (JS would throw a ReferenceError; M1
        // approximates so typo'd sources still compile).
        let v =
            translate_const_chain("NOT_DEFINED.anything", &[], &[]).expect("typo fallback holds");
        assert_eq!(v.ty, JsType::Str, "{}", v.code);
        assert_eq!(v.code, "\"\"");
    }
}
