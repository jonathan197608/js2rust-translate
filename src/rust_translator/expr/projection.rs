//! Chain-from-projection / schema-leaf resolution: chain_str_borrowed,
//! chain_from_projection, projection leaf types, chain_via projection/json,
//! StepKind and the schema link kinds. Pure move from expr.rs.
use super::*;

// ============================================================================
// Typed chain generation against the projection struct
// ============================================================================

/// Generate Rust code for a projection member chain, e.g.
/// `root.a.b?.c`, `root.list?.[0]?.name`, `root.monthly.attr_list?.[0]?.x`.
///
/// Projection struct field shapes (from the generator):
/// - scalar leaf  -> `Option<String>` / `Option<i64>`
/// - sub-struct   -> `Option<FacetXxx>` (nullable parent)
/// - list field   -> `Option<Vec<FacetXxx>>` (nullable list) or
///   `Vec<FacetXxx>` (schema `!` list, e.g. attr_list)
///
/// Generated shape — every step after the first is a zero-panic Option flow:
/// - Field step: `.as_ref().and_then(|x| x.name.clone())` for nullable structs;
///   `.and_then(|v| v.get(i).cloned())` after list indexing.
/// - Index step (M2 batch4): list access with bounds safety —
///   `Option<Vec<T>>` field: `.as_deref().and_then(|v| v.get(0))`
///   `Vec<T>` field:          `.get(0)`
///   JS `arr?.[0]` semantics: null array or out-of-bounds -> undefined (None).
///
/// `.clone()` on the final link is REQUIRED (E0507 avoidance) — closures
/// receive shared references, so cloning yields owned Option values.
///
/// JS optional-chaining semantics note: `?.` short-circuits to undefined,
/// while plain `.a` on null/undefined throws. In our typed projection every
/// field is Option, so a plain `.a` on a None struct is impossible — the
/// struct itself is only present when the parent was Some. Therefore plain
/// and optional links generate identical safe Rust. (A plain link between
/// two nullable structs in JS would throw TypeError at runtime; the
/// projection model treats the data as always well-formed, same as the
/// hand-written baseline.)
/// Borrow-wise emission of a projection chain whose leaf is a schema
/// `String`: the result is `Option<&str>` borrowed from the root local.
///
/// Owned form (every other leaf):
/// `order.import.as_ref().and_then(|x| x.staff_code.clone())`
/// Borrowed form:
/// `order.import.as_ref().and_then(|x| x.staff_code.as_deref())`
///
/// Struct and list steps stay references too (`&x.f` / `v.get(i)`), so a
/// chain of any depth allocates nothing — there is no intermediate owned
/// struct for the last step to borrow from. That is also why the result must
/// not escape the statement: sinks that store it call
/// [`JsValue::into_opt_str`] to materialise one owned `String`.
pub(super) fn chain_str_borrowed(
    root: &str,
    links: &[ChainLink],
    schema_steps: Option<&[StepKind]>,
) -> Result<String, TranslateError> {
    let non_null = |i: usize| {
        matches!(
            schema_steps.and_then(|k| k.get(i).copied()),
            Some(StepKind::NonNullableStruct) | Some(StepKind::NonNullableList)
        )
    };
    let last = links.len() - 1;
    let mut code = match &links[0] {
        // Single field: the leaf itself.
        ChainLink::Field(name) if last == 0 => {
            if non_null(0) {
                format!("Some({}.{}.as_str())", root, name)
            } else {
                format!("{}.{}.as_deref()", root, name)
            }
        }
        // Root field: `Option<T>.as_ref()` -> `Option<&T>`.
        ChainLink::Field(name) => format!("{}.{}.as_ref()", root, name),
        // `get` on a list already yields the borrow.
        ChainLink::Index(i) => format!("{}.{}", root, vec_index_access(*i)),
        ChainLink::KeyDyn(_) => {
            return Err(TranslateError::unsupported(
                "projection_chain_dynamic_key",
                "dynamic key on a typed projection chain",
            ));
        }
    };
    if last == 0 {
        return Ok(code);
    }
    for (i, link) in links.iter().enumerate().skip(1) {
        code = match link {
            // String leaf: one deref, no allocation.
            ChainLink::Field(name) if i == last => {
                if non_null(i) {
                    format!("{}.map(|x| x.{}.as_str())", code, name)
                } else {
                    format!("{}.and_then(|x| x.{}.as_deref())", code, name)
                }
            }
            ChainLink::Field(name) => {
                if non_null(i) {
                    format!("{}.map(|x| &x.{})", code, name)
                } else {
                    format!("{}.and_then(|x| x.{}.as_ref())", code, name)
                }
            }
            ChainLink::Index(idx) => format!("{}.and_then(|v| v.{})", code, vec_index_access(*idx)),
            ChainLink::KeyDyn(_) => {
                return Err(TranslateError::unsupported(
                    "projection_chain_dynamic_key",
                    "dynamic key on a typed projection chain",
                ));
            }
        };
    }
    Ok(code)
}

pub(super) fn chain_from_projection(
    root: &str,
    struct_name: &str,
    links: Vec<ChainLink>,
    ctx: &RouteCtx,
) -> Result<JsValue, TranslateError> {
    if links.is_empty() {
        return Err(TranslateError::unsupported(
            "empty_projection_chain",
            "links empty",
        ));
    }

    // Trailing `.length` on a projected LIST value (`order.a.length`,
    // `order.a?.b.length`): the projection tree has no `length` field, so
    // strip it, generate the prefix chain as a VALUE, then extract the
    // length from the resulting list. This also covers ProjectionAlias
    // locals bound to a list leaf (`const l = order.a; l.length`).
    if let Some(ChainLink::Field(name)) = links.last() {
        if name == "length" {
            let prefix = links[..links.len() - 1].to_vec();
            let base = chain_from_projection(root, struct_name, prefix.clone(), ctx)?;
            return match base.ty {
                JsType::OptList | JsType::OptStrArr => Ok(JsValue::new(
                    format!("{}.as_ref().map_or(0, |v| v.len() as i64)", base.code),
                    JsType::Num,
                )),
                JsType::VecStr | JsType::StrArr | JsType::NumArr | JsType::StrArrRef => Ok(
                    JsValue::new(format!("({}.len() as i64)", base.code), JsType::Num),
                ),
                // Nullable string field length — `order?.detail?.deliv_type
                // .length !== 0` (routes/40配送异常.js). JS would read the
                // length of a string; a missing field is `undefined` and
                // `.length` on it would throw, but every corpus use is
                // guarded by `x && x.length`, so absent counts as 0.
                JsType::OptStr => Ok(JsValue::new(
                    format!("{}.map_or(0, |s| s.len() as i64)", base.opt_str_ref()),
                    JsType::Num,
                )),
                JsType::OptStruct => {
                    // Unknown-field leaf (`serde_json::Value`, e.g.
                    // `act_day_list`) that is an ARRAY at runtime: `.length`
                    // reads the JSON array length.
                    if let Some(tree) = &ctx.projection_tree {
                        if projection_leaf_is_unknown(tree, &prefix) {
                            return Ok(JsValue::new(
                                format!(
                                    "{}.as_ref().and_then(|v| v.as_array()).map_or(0, |a| a.len() as i64)",
                                    base.code
                                ),
                                JsType::Num,
                            ));
                        }
                        // ALIASED list leaf (`eq_file_list:file_list_values`,
                        // routes/59): the schema walks by the real GraphQL
                        // name and misses, so the prefix types as OptStruct
                        // — but the runtime value is Option<Vec<_>> and
                        // JS `.length` is the list length. The tree keys
                        // the node by ALIAS, so is_list resolves where the
                        // schema cannot. Without this the value falls to
                        // the struct-undefined Null approximation and
                        // `order["eq_file_list"].length === 3` silently
                        // never matches (a dead branch).
                        if projection_leaf_is_list(tree, &prefix) {
                            return Ok(JsValue::new(
                                format!("{}.as_ref().map_or(0, |v| v.len() as i64)", base.code),
                                JsType::Num,
                            ));
                        }
                    }
                    // N18a: a COMPOSITE facet read for length (`order.gift1
                    // .length`, routes/176) has no length in JS — the read
                    // is `undefined`, which never equals a number and is
                    // always falsy. `Value::Null` reproduces exactly that:
                    // `Null == 0` is false, `Null == 3` is false.
                    Ok(JsValue::new(
                        "serde_json::Value::Null".to_string(),
                        JsType::Json,
                    ))
                }
                _ => Err(TranslateError::unsupported(
                    "length_on_projection_non_list",
                    format!("prefix of `{}`", root),
                )),
            };
        }
    }

    // Schema-driven step typing: for each link we need to know whether the
    // *current* value is a nullable struct (Option<Facet>), a nullable list
    // (Option<Vec<T>>), or a non-null list (Vec<T>) so the next access uses
    // the right Option adapter.
    let schema_steps = ctx.schema.map(|schema| chain_step_kinds(schema, &links));

    // Leaf type: resolve through the schema when available — the projection
    // struct's leaf field type must match the JsType we report, otherwise
    // `[0,27,42].includes(order.status?.status_id)` type-mismatches
    // (recv &[i64] vs arg Option<String>).
    //
    // N14 fallback: schema lookups go by GraphQL field name, but an ALIASED
    // selection (`source_code_id:source_code @to_order_id`, 531触客失败
    // L172) is keyed in the projection tree by its ALIAS. The tree node
    // carries the real schema base_type — consult it before giving up, so
    // the leaf types as OptStr/Num instead of a bogus OptStruct.
    let leaf_ty = ctx
        .schema
        .and_then(|schema| resolve_chain_leaf_type(schema, &links))
        .or_else(|| {
            ctx.projection_tree
                .as_ref()
                .and_then(|tree| projection_leaf_scalar_type(tree, &links, ctx.schema))
        });

    // Projection containment (M2 batch4): the chain must stay inside the
    // route's OWN `const fields` selection — the generated projection struct
    // only has those fields. Walk the projection tree alongside the links:
    //   - a Field link must exist in the current node's children
    //     (or at the root for link 0);
    //   - an Index link consumes the current list node (step into elements);
    //   - a scalar leaf terminates the walk (deeper access -> reject).
    // Failing this, the generated Rust references a field absent from the
    // struct -> compile error reported as "translated OK" by the scan.
    //
    // FALLBACK: when the chain is NOT in the projection tree but IS
    // resolvable through the schema (all Field links name real schema
    // fields on Event/Facet), the JS code accesses a field that exists
    // in the GraphQL schema but was omitted from this route's `const fields`.
    // The projection struct doesn't have the field, so typed `.field` access
    // would not compile. Degrade to DYNAMIC JSON access: serialize the
    // projection struct to a serde_json::Value, then walk the chain with
    // `.get("field")` calls. This preserves the JS semantics (the field
    // value IS present in the loaded data, just not in the typed struct).
    if let Some(tree) = &ctx.projection_tree {
        if check_chain_in_projection(tree, &links).is_err() {
            // A dynamic key (`order[phoneType]?.order_type`) can never be
            // schema-checked statically — the typed projection struct has no
            // way to name the field. Degrade to the SAME dynamic-JSON walk the
            // schema-fallback uses: serialize the projection to a Value and
            // walk `.get(key)` — exactly the JS property lookup semantics.
            if links.iter().any(|l| matches!(l, ChainLink::KeyDyn(_))) {
                // P1.6: prefer the typed projection `match` (exact leaf type,
                // no serialization); fall back to the JSON walk when the
                // dynamic key is not a root-level string key.
                if let Ok(v) = chain_via_projection_match(root, struct_name, tree, &links, ctx) {
                    return Ok(v);
                }
                return chain_via_json(root, &links, ctx);
            }
            // Check if the chain is schema-resolvable.
            if ctx.schema.is_some() && chain_resolvable_in_schema(ctx.schema.unwrap(), &links) {
                return chain_via_json(root, &links, ctx);
            }
            // N11b: a field outside the projection AND the schema
            // (`order.order_product_name`, routes/11 — the projection only
            // carries `myself.order_product_name`) is a JS `undefined` read:
            // the runtime lookup finds nothing, every consumer sees the
            // falsy `None`. The dynamic-JSON walk IS that semantics (present
            // in the loaded data -> the value; absent -> None), so degrade
            // to it instead of failing the file.
            return chain_via_json(root, &links, ctx);
        }
    }

    // String leaf: build the chain BORROW-WISE. The owned form clones the
    // String at every step only for the caller to re-borrow it instantly
    // (`….and_then(|x| x.f.clone()).as_deref()` — 479 times in the corpus).
    // `Option<&str>` tied to the root local drops every clone in the chain
    // *and* the `.as_deref()` the consumer had to add.
    if leaf_ty == Some("String") {
        let code = chain_str_borrowed(root, &links, schema_steps.as_deref())?;
        return Ok(JsValue::new(code, JsType::OptStr).with_borrowed_str());
    }

    // Build from the root forward.
    // links in source order: [Field(a), Index(0), Field(b)] => root.a[0].b
    let mut code = match &links[0] {
        ChainLink::Field(name) => format!("{}.{}", root, name),
        ChainLink::Index(i) => format!("{}.{}", root, vec_index_access(*i)),
        // Runtime keys on typed projection chains cannot be schema-checked.
        ChainLink::KeyDyn(_) => {
            return Err(TranslateError::unsupported(
                "projection_chain_dynamic_key",
                "dynamic key on a typed projection chain",
            ));
        }
    };

    // Steps 1..: each wraps the accumulated code in the Option adapter for
    // the PREVIOUS step's kind.
    for (i, link) in links.iter().enumerate().skip(1) {
        code = proj_step_code(code, link, i, &links, schema_steps.as_deref(), ctx)?;
    }

    // Single-field chains never went through and_then -> clone the Option.
    // (Index-only or mixed chains already yield Option<&T>/Option<T>;
    // cloned() after get() gives owned values.) A Copy scalar leaf is
    // already an owned `Option<i64>`/`Option<bool>` — no clone needed.
    if links.len() == 1 {
        if let ChainLink::Field(_) = links[0] {
            if !matches!(leaf_ty, Some("Int" | "Float" | "Boolean")) {
                code = format!("{}.clone()", code);
            }
        }
    }
    // Index-terminal chains (e.g. `order.list?.[0]`) hold Option<&T> —
    // callers only use them as struct roots, so leave the reference form;
    // for scalar leaves make it owned via cloned().
    if let Some(ChainLink::Index(_)) = links.last() {
        // `code` ends with v.get(i) -> Option<&T>; make owned.
        code = format!("{}.cloned()", code);
    }

    // Also check the last step's StepKind: if the leaf is a struct or list
    // (not a scalar), the Rust type is a projection struct/Vec — use Any
    // so the declaration omits the type annotation and lets Rust infer.
    let last_step_kind = schema_steps.as_ref().and_then(|k| k.last().copied());
    let js_ty = proj_leaf_js_ty(leaf_ty, &links, ctx, last_step_kind)?;

    // Boolean leaf chains always yield Option<bool> (every projection bool
    // field is `Option<bool>`; the and_then/map adapters wrap it). Flatten
    // with JS falsy semantics: undefined -> false (192.js `!staffEnable`).
    if leaf_ty == Some("Boolean") && !code.ends_with(".unwrap_or(false)") {
        code = format!("{}.unwrap_or(false)", code);
    }

    // Struct leaf: attach chain provenance so a `let` binding can become a
    // ProjectionAlias local and later member accesses extend this chain.
    if js_ty == JsType::OptStruct {
        return Ok(JsValue::new(code, js_ty).with_proj_chain(
            root.to_string(),
            links.iter().map(encode_chain_link).collect(),
        ));
    }

    // Struct-list leaf: attach the elem-chain so `let` bindings can become
    // OptStructList locals — find/some/filter predicates and the found
    // ELEMENT re-resolve fields through the original walk. ONLY for struct
    // lists: a `[String!]` list (e.g. `bk_staff_code_list`) has no element
    // projection to resolve, and attaching the chain makes for-of reject it
    // as `for_of_struct_list` (26.js). Scalar-list leaves therefore keep a
    // bare OptList value (truthy/length/iteration all work on Vec<String>).
    if js_ty == JsType::OptList {
        let elem_is_struct = ctx
            .schema
            .and_then(|schema| {
                let leaf = resolve_chain_leaf_field(schema, &links)?;
                // A list leaf: the ELEMENT type is the field's base_type.
                // Struct element -> attach; scalar (String/Int/...) -> bare.
                if leaf.is_list {
                    Some(schema.types.contains_key(&leaf.base_type))
                } else {
                    None
                }
            })
            .unwrap_or(false);
        if elem_is_struct {
            return Ok(JsValue::new(code, js_ty)
                .with_elem_chain(
                    root.to_string(),
                    links.iter().map(encode_chain_link).collect(),
                )
                // Direct `<root>.<field>` projection read — an expression-
                // position sort on it writes the sorted Vec back into the
                // field (JS in-place semantics, see JsValue::direct_field).
                .with_direct_field());
        }
    }

    Ok(JsValue::new(code, js_ty))
}

fn proj_step_code(
    code: String,
    link: &ChainLink,
    i: usize,
    links: &[ChainLink],
    schema_steps: Option<&[StepKind]>,
    ctx: &RouteCtx,
) -> Result<String, TranslateError> {
    Ok(match link {
        ChainLink::Field(name) => {
            // What is `code` (the value after step i-1)?
            let prev_kind = schema_steps
                .as_ref()
                .and_then(|k| k.get(i - 1).copied())
                .unwrap_or(StepKind::OptStruct);
            // What kind is the CURRENT field? This determines whether
            // `x.{name}` is Option<T> (use and_then to flatten) or T
            // (use map + Some to wrap).
            let curr_kind = schema_steps.as_ref().and_then(|k| k.get(i).copied());
            let curr_is_nullable = match curr_kind {
                Some(StepKind::NonNullableList) | Some(StepKind::NonNullableStruct) => false,
                _ => true, // OptStruct, OptList, Indexed, unknown → nullable
            };
            // Copy leaf (`status_id: Option<i64>`, `is_x: bool`): the
            // field moves out of `&Struct` by copy, so `.clone()` is
            // structural noise — `and_then(|x| x.status_id)` is the
            // whole step. Only scalars the schema types as Int/Float/
            // Boolean qualify; String and every struct field still need
            // the owned clone.
            let copy_leaf = ctx
                .schema
                .and_then(|s| resolve_chain_leaf_type(s, &links[..=i]))
                .is_some_and(|t| matches!(t, "Int" | "Float" | "Boolean"));
            let owned = if copy_leaf { "" } else { ".clone()" };
            match prev_kind {
                StepKind::OptStruct => {
                    if curr_is_nullable {
                        format!("{}.as_ref().and_then(|x| x.{}{})", code, name, owned)
                    } else {
                        format!("{}.as_ref().map(|x| x.{}{})", code, name, owned)
                    }
                }
                // After indexing a list we hold Option<&T> (from get());
                // convert to owned and continue. `v.get(i)` yields
                // Option<&T>, `.cloned()` gives Option<T> — but we then
                // need `.as_ref()` again for the next field access.
                StepKind::Indexed => {
                    if curr_is_nullable {
                        format!("{}.as_ref().and_then(|x| x.{}{})", code, name, owned)
                    } else {
                        format!("{}.as_ref().map(|x| x.{}{})", code, name, owned)
                    }
                }
                StepKind::NonNullableStruct => {
                    if curr_is_nullable {
                        format!("{}.and_then(|x| x.{}{})", code, name, owned)
                    } else {
                        format!("{}.map(|x| x.{}{})", code, name, owned)
                    }
                }
                // List-typed previous step followed by a Field link:
                // field access on a Vec directly is a schema shape we
                // don't model — reject rather than emit bad Rust.
                StepKind::OptList | StepKind::NonNullableList => {
                    return Err(TranslateError::unsupported(
                        "field_on_list",
                        format!("field {} on list value", name),
                    ));
                }
            }
        }
        ChainLink::Index(idx) => {
            let prev_kind = schema_steps
                .as_ref()
                .and_then(|k| k.get(i - 1).copied())
                .unwrap_or(StepKind::OptStruct);
            // At i == 1 the accumulated `code` is the BARE root field
            // access (`order.list`) — its shape follows the schema
            // (Option<Vec<T>> vs Vec<T>). At i > 1 every previous step
            // went through an and_then adapter, so the accumulated value
            // is ALWAYS Option-wrapped:
            //   OptList  -> Option<Option<Vec<T>>> flattened to Option<Vec<T>>
            //              via .and_then(|x| x.list.clone())  -- still a
            //              Vec inside, so as_deref().and_then(get) works.
            //   NonNullableList -> Option<Vec<T>> likewise (the and_then
            //              step above wrapped the whole Vec in Option).
            // Hence for i > 1 both list kinds use the Option adapter —
            // only the bare i == 1 step distinguishes them.
            match prev_kind {
                StepKind::OptList => {
                    format!(
                        "{}.as_deref().and_then(|v| v.{})",
                        code,
                        vec_index_access(*idx)
                    )
                }
                StepKind::NonNullableList if i == 1 => {
                    // Bare Vec<T> field (schema non-null list): direct get.
                    format!("{}.{}", code, vec_index_access(*idx))
                }
                StepKind::NonNullableList => {
                    // and_then-wrapped Vec<T>: Option<Vec<T>> shape.
                    format!(
                        "{}.as_deref().and_then(|v| v.{})",
                        code,
                        vec_index_access(*idx)
                    )
                }
                _ => {
                    return Err(TranslateError::unsupported(
                        "index_on_non_list",
                        format!("index {} on {}", idx, code),
                    ));
                }
            }
        }
        ChainLink::KeyDyn(_) => {
            // Runtime keys on typed projection chains cannot be
            // schema-checked against the projection tree — reject.
            return Err(TranslateError::unsupported(
                "projection_chain_dynamic_key",
                "dynamic key on a typed projection chain",
            ));
        }
    })
}

fn proj_leaf_js_ty(
    leaf_ty: Option<&str>,
    links: &[ChainLink],
    ctx: &RouteCtx,
    last_step_kind: Option<StepKind>,
) -> Result<JsType, TranslateError> {
    Ok(match leaf_ty {
        Some("Int") | Some("Float") => JsType::OptNum,
        Some("String") => JsType::OptStr,
        Some("Boolean") => JsType::Bool,
        // Unknown-scalar facets leaf: the generated struct field is
        // `Option<serde_json::Value>` (see projection_leaf_scalar_type).
        Some("Json") => JsType::OptJson,
        _ => {
            // No scalar leaf type. If the last step is a list/struct,
            // the value is a projection struct or Vec — use OptList for
            // list leaves (truthy/length work), OptStruct for struct
            // leaves so truthiness (`!latestWaybill`) is is_some().
            match last_step_kind {
                Some(StepKind::OptList) | Some(StepKind::NonNullableList) => {
                    // A `[String!]` / `[Int]` leaf is a plain scalar LIST
                    // (Option<Vec<String>> = OptStrArr), not a struct list —
                    // typing it OptStrArr unlocks `new Set(x)`, `join`, and
                    // `.length` without the struct-list machinery.
                    match ctx.schema.and_then(|s| chain_leaf_list_elem_type(s, links)) {
                        Some("String") => JsType::OptStrArr,
                        Some("Int") | Some("Float") => JsType::NumArr,
                        _ => JsType::OptList,
                    }
                }
                Some(StepKind::Indexed) => {
                    // `x?.[0]` on a STRUCT list ([Facet!], 65.js
                    // `order?.ai_fail_distribution_values?.[0]`): the emitted
                    // code is `….as_deref().and_then(|v| v.get(0))` — an
                    // Option<&Facet>, i.e. the ELEMENT. Typing it OptList
                    // mislabels every consumer; type it OptStruct (the
                    // trailing `js_ty == OptStruct` return attaches the
                    // chain provenance incl. the Index link). Scalar lists
                    // keep the OptList label (unchanged behaviour).
                    let elem_is_struct = links.split_last().is_some_and(|(_, prefix)| {
                        ctx.schema
                            .and_then(|schema| {
                                resolve_chain_leaf_field(schema, prefix).map(|f| {
                                    f.is_list && schema.types.contains_key(f.base_type.as_str())
                                })
                            })
                            .unwrap_or(false)
                    });
                    if elem_is_struct {
                        JsType::OptStruct
                    } else {
                        JsType::OptList
                    }
                }
                Some(StepKind::OptStruct) | Some(StepKind::NonNullableStruct) => {
                    // Schema-unknown leaf masquerading as OptStruct (the
                    // schema parser returns StepKind::OptStruct for fields
                    // it cannot resolve — e.g. `act_day_list`). The
                    // projection tree marks these as `is_unknown`; check
                    // it BEFORE defaulting to OptStruct.
                    let is_unknown = ctx
                        .projection_tree
                        .as_ref()
                        .map(|tree| projection_leaf_is_unknown(tree, links))
                        .unwrap_or(false);
                    if is_unknown {
                        JsType::OptJson
                    } else {
                        JsType::OptStruct
                    }
                }
                None => {
                    // Schema-unknown leaf: the generated projection struct
                    // field is `Option<serde_json::Value>` (schema gap, e.g.
                    // `act_day_list`, `ct_realname_token`). Typing it OptStr
                    // would annotate the Rust local `Option<String>` while
                    // the runtime value is a JSON Value — a type mismatch.
                    // Keep it DYNAMIC (OptJson -> Option<serde_json::Value>
                    // declaration, member/array access through the JSON
                    // walker like a find-result local).
                    if ctx
                        .projection_tree
                        .as_ref()
                        .map(|tree| projection_leaf_is_unknown(tree, links))
                        .unwrap_or(false)
                    {
                        JsType::OptJson
                    } else {
                        JsType::OptStr // truly unknown — safe default
                    }
                }
            }
        }
    })
}

/// Projection containment walk (M2 batch4): the chain must stay inside the
/// route's OWN `const fields` selection. Shared by chain_from_projection and
/// the find/some/filter predicate path (which synthesizes chains relative to
/// an element). `links` are in source order.
pub(super) fn check_chain_in_projection(
    tree: &[crate::projection::ProjectionNode],
    links: &[ChainLink],
) -> Result<(), TranslateError> {
    // Cursor: None = at the root (link 0 looks up tree), Some(node) =
    // the node produced by the previous link (children of it next).
    let mut cursor: Option<&crate::projection::ProjectionNode> = None;
    for (i, link) in links.iter().enumerate() {
        match link {
            ChainLink::Field(name) => {
                let children: &[crate::projection::ProjectionNode] = match cursor {
                    None => tree,
                    Some(node) => &node.children,
                };
                // NOTE: the JS member names the GraphQL field, but the
                // projection may ALIAS it (`tm_phone:phone`); compare
                // against both alias and real name.
                let found = children
                    .iter()
                    .find(|c| c.graphql_name == name.as_str() || c.rust_name == name.as_str());
                match found {
                    Some(node) => cursor = Some(node),
                    None => {
                        // Unknown/beyond-projection field: reject with a
                        // dedicated tag (distinguishable from the schema
                        // chain_step_kinds fallbacks).
                        return Err(TranslateError::unsupported(
                            "chain_outside_projection",
                            format!("field #{} `{}` not in this route's fields", i, name),
                        ));
                    }
                }
            }
            ChainLink::Index(_) => match cursor {
                Some(node) if node.is_list => {
                    // Step into the element struct; the element's own
                    // sub-projection is node.children — continue with it.
                    cursor = Some(node);
                }
                _ => {
                    return Err(TranslateError::unsupported(
                        "chain_index_outside_projection",
                        format!("index #{} not on a projected list", i),
                    ));
                }
            },
            ChainLink::KeyDyn(_) => {
                return Err(TranslateError::unsupported(
                    "chain_dynamic_key_outside_projection",
                    format!(
                        "dynamic key #{} cannot be checked against the projection",
                        i
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Walk a projection chain against the projection tree and report whether the
/// LEAF node is an unknown (schema-less) field. Unknown fields compile to
/// `Option<serde_json::Value>`; callers can then apply JSON-specific access
/// (e.g. `.as_array()` for `.length` on a runtime array).
/// N14: resolve a projection chain's leaf to a SCALAR type via the
/// projection tree. The schema lookup (`resolve_chain_leaf_type`) walks by
/// GraphQL field name, so an aliased selection
/// (`source_code_id:source_code @to_order_id`) misses; the tree is keyed by
/// the alias and carries the real `base_type`. Returns the base type only
/// for genuine scalar leaves (known, non-list, non-struct, non-circular).
pub(super) fn projection_leaf_scalar_type<'a>(
    tree: &'a [crate::projection::ProjectionNode],
    links: &[ChainLink],
    schema: Option<&crate::schema_parser::Schema>,
) -> Option<&'a str> {
    let mut cursor: Option<&crate::projection::ProjectionNode> = None;
    for link in links {
        match link {
            ChainLink::Field(name) => {
                let children: &[crate::projection::ProjectionNode] = match cursor {
                    None => tree,
                    Some(node) => &node.children,
                };
                cursor =
                    Some(children.iter().find(|c| {
                        c.graphql_name == name.as_str() || c.rust_name == name.as_str()
                    })?);
            }
            ChainLink::Index(_) => match cursor {
                Some(node) if node.is_list => {}
                _ => return None,
            },
            // A dynamic key cannot be resolved against the projection tree.
            ChainLink::KeyDyn(_) => return None,
        }
    }
    let node = cursor?;
    if node.is_unknown || node.is_list || node.is_circular {
        return None;
    }
    // A struct base type (Facet & friends) is not a scalar leaf.
    if schema.is_some_and(|s| s.types.contains_key(node.base_type.as_str())) {
        return None;
    }
    match node.base_type.as_str() {
        "String" | "Int" | "Float" | "Boolean" => Some(node.base_type.as_str()),
        // A scalar-shaped leaf whose base_type is neither one of the four
        // schema scalars nor a schema type: the struct generator's fallback
        // types the field `serde_json::Value` (projection.rs
        // field_rust_type, the `_` arm) — the typical shape is an unknown
        // facet sub-field (`order.import?.appointment_starttime`). Report
        // "Json" so the chain reader labels the leaf OptJson (Option<Value>,
        // what the struct REALLY carries); the old OptStr default made
        // `str === <leaf>` emit `String == Option<Value>` and fail to
        // compile. Childed nodes stay None — they reference a sub-struct.
        _ if node.children.is_empty() => Some("Json"),
        _ => None,
    }
}

pub(super) fn projection_leaf_is_unknown(
    tree: &[crate::projection::ProjectionNode],
    links: &[ChainLink],
) -> bool {
    let mut cursor: Option<&crate::projection::ProjectionNode> = None;
    for link in links {
        match link {
            ChainLink::Field(name) => {
                let children: &[crate::projection::ProjectionNode] = match cursor {
                    None => tree,
                    Some(node) => &node.children,
                };
                match children
                    .iter()
                    .find(|c| c.graphql_name == name.as_str() || c.rust_name == name.as_str())
                {
                    Some(node) => cursor = Some(node),
                    None => return false,
                }
            }
            ChainLink::Index(_) => match cursor {
                Some(node) if node.is_list => cursor = Some(node),
                _ => return false,
            },
            // A dynamic key cannot be resolved against the projection —
            // treat as unknown leaf (conservative).
            ChainLink::KeyDyn(_) => return false,
        }
    }
    cursor.is_some_and(|n| n.is_unknown)
}

/// Walk a projection chain against the projection tree and report whether
/// the LEAF node IS a list (alias-resolved: the tree keys aliased
/// selections by alias, `eq_file_list:file_list_values`, while the schema
/// lookups walk by the real GraphQL name and miss). Callers use this to
/// give `.length` the list semantics instead of the struct-undefined
/// approximation.
pub(super) fn projection_leaf_is_list(
    tree: &[crate::projection::ProjectionNode],
    links: &[ChainLink],
) -> bool {
    let mut cursor: Option<&crate::projection::ProjectionNode> = None;
    for link in links {
        match link {
            ChainLink::Field(name) => {
                let children: &[crate::projection::ProjectionNode] = match cursor {
                    None => tree,
                    Some(node) => &node.children,
                };
                match children
                    .iter()
                    .find(|c| c.graphql_name == name.as_str() || c.rust_name == name.as_str())
                {
                    Some(node) => cursor = Some(node),
                    None => return false,
                }
            }
            ChainLink::Index(_) => match cursor {
                Some(node) if node.is_list => cursor = Some(node),
                _ => return false,
            },
            ChainLink::KeyDyn(_) => return false,
        }
    }
    cursor.is_some_and(|n| n.is_list)
}

/// Check whether all Field links in a chain can be resolved through the
/// schema (starting from the Event type). This determines whether a chain
/// that falls outside the route's projection tree can still be translated
/// as a dynamic JSON access (the field exists in the schema → the data
/// will be present at runtime, just not in the typed projection struct).
pub(super) fn chain_resolvable_in_schema(
    schema: &crate::schema_parser::Schema,
    links: &[ChainLink],
) -> bool {
    let mut current_type = "Event";
    for link in links {
        match link {
            ChainLink::KeyDyn(_) => return false,
            ChainLink::Field(name) => {
                let ty = match schema.types.get(current_type) {
                    Some(t) => t,
                    None => return false,
                };
                let field = match ty
                    .field_map
                    .get(name.as_str())
                    .and_then(|&idx| ty.fields.get(idx))
                {
                    Some(f) => f,
                    None => return false,
                };
                if schema.types.contains_key(&field.base_type) {
                    current_type = field.base_type.as_str();
                }
            }
            ChainLink::Index(_) => {
                // Index consumes a list; current_type already holds the
                // element base_type (set by the preceding Field link).
            }
        }
    }
    true
}

/// P1.6 — dynamic field selection on a typed projection root
/// (`order[phone_type]?.phone_uim_serial`, `order?.[business_number]`).
///
/// The projection tree knows the FINITE set of fields this route's
/// `const fields` selected, so instead of serializing the whole projection
/// to a `serde_json::Value` (the [`chain_via_json`] fallback — which loses
/// the leaf type and forces `Option<Json>` on every consumer, e.g. an array
/// literal element), emit a `match` over those field names. Each arm re-runs
/// the typed projection walk with the dynamic key replaced by that field, so
/// the arm's leaf type is exactly what the equivalent static chain would
/// produce. `_ => None` covers keys the route did not select, which is JS
/// `undefined` — the same answer the projection model gives for a field that
/// was never queried.
///
/// Applicability is deliberately narrow; anything outside it returns Err so
/// the caller keeps its existing `chain_via_json` fallback:
/// - the dynamic key must sit on the projection ROOT (`links[0]`);
/// - the key must lower to a string form (`dynamic_key_code` already did);
/// - every arm must share one `Option<_>` type and carry no chain-tracking
///   metadata (`proj_chain` / `elem_chain` / `json_leaf_truthy`), since a
///   `match` has no single source chain to record.
pub(super) fn chain_via_projection_match(
    root: &str,
    struct_name: &str,
    tree: &[crate::projection::ProjectionNode],
    links: &[ChainLink],
    ctx: &RouteCtx,
) -> Result<JsValue, TranslateError> {
    let reject = || {
        TranslateError::unsupported(
            "projection_match_unavailable",
            "dynamic key not lowerable to a projection match",
        )
    };

    // (1) Dynamic key on the projection root only.
    let key_code = match links.first() {
        Some(ChainLink::KeyDyn(k)) => k.clone(),
        _ => return Err(reject()),
    };

    let rest = &links[1..];
    let mut arms: Vec<(String, JsValue)> = Vec::new();
    let mut arm_ty: Option<JsType> = None;

    for cand in tree {
        if cand.is_unknown {
            continue;
        }
        // JS indexes the RESPONSE key (the alias, unsnaked). `rust_name` is
        // the snake_cased form — accept only when they agree, else we cannot
        // name the key JS actually uses (the corpus card slots agree).
        if cand.rust_name != cand.graphql_name {
            continue;
        }
        // The arm must resolve the remaining links inside this candidate's
        // own sub-projection — a field the candidate does not carry is a
        // `_ => None` case, not a `Value` walk.
        if check_chain_in_projection(&cand.children, rest).is_err() {
            continue;
        }
        let mut replaced: Vec<ChainLink> = Vec::with_capacity(links.len());
        replaced.push(ChainLink::Field(cand.rust_name.clone()));
        replaced.extend(rest.iter().cloned());
        let v = match chain_from_projection(root, struct_name, replaced, ctx) {
            Ok(v) => v,
            Err(_) => continue,
        };
        // A match has no single source chain to record for the alias/elem
        // machinery, and a kept-Value truthiness would need match-aware
        // wrapping — refuse rather than silently drop them.
        if v.proj_chain.is_some() || v.elem_chain.is_some() || v.json_leaf_truthy.is_some() {
            return Err(reject());
        }
        match &arm_ty {
            None => arm_ty = Some(v.ty.clone()),
            Some(t) if *t == v.ty => {}
            Some(_) => return Err(reject()),
        }
        arms.push((cand.rust_name.clone(), v));
    }

    if arms.is_empty() {
        return Err(reject());
    }
    // `_ => None` needs every arm to be an Option.
    let ty = arm_ty.unwrap();
    if !matches!(
        ty,
        JsType::OptStr
            | JsType::OptNum
            | JsType::OptJson
            | JsType::OptStruct
            | JsType::OptList
            | JsType::OptStrArr
    ) {
        return Err(reject());
    }

    let mut code = String::from("(match AsRef::<str>::as_ref(&(");
    code.push_str(&key_code);
    code.push_str(")) {");
    for (key, v) in &arms {
        // All arms must be the same Option type: a borrow-wise chain read
        // (`Option<&str>`) is materialised so it unifies with an owned arm.
        let arm = if v.borrowed_str {
            format!("{}.map(|s| s.to_string())", v.code)
        } else {
            v.code.clone()
        };
        code.push_str(&format!(" \"{}\" => {},", key, arm));
    }
    code.push_str(" _ => None })");
    Ok(JsValue::new(code, ty))
}

/// Generate dynamic JSON access for a chain that is schema-resolvable but
/// not in the route's projection tree. Serializes the projection root to
/// serde_json::Value and walks it with `.get(key)` calls.
pub(super) fn chain_via_json(
    root: &str,
    links: &[ChainLink],
    ctx: &RouteCtx,
) -> Result<JsValue, TranslateError> {
    // Resolve the leaf type from the schema for proper JsType annotation.
    let leaf_ty = ctx
        .schema
        .and_then(|schema| resolve_chain_leaf_type(schema, links));
    let js_ty = match leaf_ty {
        Some("Int") | Some("Float") => JsType::OptNum,
        Some("String") | Some("Boolean") => JsType::OptStr,
        _ => JsType::OptJson,
    };

    // `un` reproduces the numeric leaf exactly: `as_i64`, else `as_f64`
    // truncated toward zero.
    let leaf = match js_ty {
        JsType::OptStr => "u",
        JsType::OptNum => "un",
        _ => "j",
    };
    // The root is serialized (a projection struct, not a Value), so `.ok()`
    // yields an owned `Option<Value>` that must be borrowed before entering
    // `go` — assembling it inline keeps the temporary alive for the whole
    // statement, which is the only lifetime this needs.
    let code = format!(
        "{}(go(serde_json::to_value(&{}).ok().as_ref(), {}))",
        leaf,
        root,
        chain_path(links)
    );

    Ok(JsValue::new(code, js_ty))
}

/// Encode a ChainLink for VarKind::ProjectionAlias: "f:name" / "i:0".
pub(super) fn encode_chain_link(link: &ChainLink) -> String {
    match link {
        ChainLink::Field(f) => format!("f:{}", f),
        ChainLink::Index(i) => format!("i:{}", i),
        // Runtime keys never appear in ProjectionAlias paths (the alias
        // init would have to be a dynamic chain — rejected at binding).
        ChainLink::KeyDyn(k) => format!("d:{}", k),
    }
}

/// Decode a ProjectionAlias path entry back into a ChainLink.
pub(super) fn decode_chain_link(s: &str) -> ChainLink {
    if let Some(f) = s.strip_prefix("f:") {
        ChainLink::Field(f.to_string())
    } else if let Some(i) = s.strip_prefix("i:") {
        ChainLink::Index(i.parse().unwrap_or(0))
    } else if let Some(k) = s.strip_prefix("d:") {
        ChainLink::KeyDyn(k.to_string())
    } else {
        ChainLink::Field(s.to_string())
    }
}

/// The structural kind of the value produced by each chain step — drives
/// which Option adapter the next access uses. pub(super): chain.rs's
/// finish_chain also tests StepKind::NonNullableList.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum StepKind {
    /// `Option<FacetXxx>` — nullable sub-struct field.
    OptStruct,
    /// `Option<Vec<T>>` — nullable list field.
    OptList,
    /// `Vec<T>` — schema non-null list field.
    NonNullableList,
    /// `FacetXxx` — schema non-null object field (rare).
    NonNullableStruct,
    /// `Option<T>` where T is a list element struct — the value AFTER an
    /// Index step (get()). Field access on it uses as_ref().and_then.
    Indexed,
}

/// Resolve each step's kind through the schema: for link i (a Field), look
/// up the field's list/nullability; for Index links the result is Indexed.
pub(super) fn chain_step_kinds(
    schema: &crate::schema_parser::Schema,
    links: &[ChainLink],
) -> Vec<StepKind> {
    let mut kinds = Vec::with_capacity(links.len());
    let mut current_type = "Event";
    for (i, link) in links.iter().enumerate() {
        match link {
            ChainLink::Index(_) => {
                // If the previous field was a list, this consumes it.
                kinds.push(StepKind::Indexed);
                // Element type: the list's base_type — current_type already
                // holds the element base type (lists use base_type for
                // elements), continue from it.
                let _ = i;
            }
            // Dynamic keys cannot be schema-walked — mark Indexed like a
            // list-index step (callers reject KeyDyn chains before this).
            ChainLink::KeyDyn(_) => kinds.push(StepKind::Indexed),
            ChainLink::Field(name) => {
                let ty = match schema.types.get(current_type) {
                    Some(t) => t,
                    None => {
                        kinds.push(StepKind::OptStruct);
                        continue;
                    }
                };
                let field = match ty
                    .field_map
                    .get(name.as_str())
                    .and_then(|&idx| ty.fields.get(idx))
                {
                    Some(f) => f,
                    None => {
                        kinds.push(StepKind::OptStruct);
                        continue;
                    }
                };
                let kind = if field.is_list {
                    if field.is_non_null {
                        StepKind::NonNullableList
                    } else {
                        StepKind::OptList
                    }
                } else if field.base_type == "Facet" || schema.types.contains_key(&field.base_type)
                {
                    if field.is_non_null {
                        StepKind::NonNullableStruct
                    } else {
                        StepKind::OptStruct
                    }
                } else {
                    // Scalar leaf — kind irrelevant after the last step, but
                    // intermediate scalars can't be extended; OptStruct is a
                    // safe placeholder that yields an error on next access.
                    StepKind::OptStruct
                };
                kinds.push(kind);
                // Continue into object fields (Facet or other types).
                if schema.types.contains_key(&field.base_type) {
                    current_type = field.base_type.as_str();
                }
            }
        }
    }
    kinds
}

/// Resolve the LAST link of a projection chain to its schema field
/// definition. Returns None when the chain steps through unknown fields or
/// resolves to an object type (the projection struct leaf isn't a schema
/// field, or an Index consumed a list). The caller inspects `is_list` and
/// `base_type` on the returned field.
pub(super) fn resolve_chain_leaf_field<'a>(
    schema: &'a crate::schema_parser::Schema,
    links: &[ChainLink],
) -> Option<&'a crate::schema_parser::SchemaField> {
    let mut current_type = "Event";
    let last = links.len().saturating_sub(1);
    for (i, link) in links.iter().enumerate() {
        match link {
            ChainLink::Index(_) => {
                // Step into the element type — current_type is already the
                // element base type (list fields carry element base_type).
                if i == last {
                    // Leaf is an indexed element struct — not a schema field.
                    return None;
                }
                continue;
            }
            // Dynamic keys have no static schema field.
            ChainLink::KeyDyn(_) => return None,
            ChainLink::Field(name) => {
                let ty = schema.types.get(current_type)?;
                let idx = *ty.field_map.get(name.as_str())?;
                let field = &ty.fields[idx];
                if i == last {
                    return Some(field);
                }
                current_type = field.base_type.as_str();
            }
        }
    }
    None
}

/// Walk a projection chain (`order.a[0].b`) through the schema and return the
/// leaf field's base scalar type ("Int" / "String" / "Boolean" / "Float"),
/// or None if it resolves to a sub-object / unknown field (default OptStr).
///
/// The chain root is always the `Event` type (every projection struct is rooted
/// at Event); Field links name a field; Index links step into a list's element
/// type (the base_type of the list field). A leaf that is itself an object
/// type (Facet) yields None — the generated Rust is an Option<SubStruct> whose
/// scalar JS type we don't model.
pub(super) fn resolve_chain_leaf_type<'a>(
    schema: &'a crate::schema_parser::Schema,
    links: &[ChainLink],
) -> Option<&'a str> {
    // Derived from the shared leaf-field walk: a LIST leaf (`[String!]`,
    // `[Int]`) is NOT a scalar — the generated Rust is Option<Vec<T>> /
    // Vec<T>, so report None and let the caller fall through to the OptList
    // branch (truthy/length/iteration all work there). Non-scalar base
    // types (object/unknown) report None the same way.
    match resolve_chain_leaf_field(schema, links) {
        Some(field) if !field.is_list => match field.base_type.as_str() {
            "Int" | "Float" | "String" | "Boolean" => Some(field.base_type.as_str()),
            _ => None,
        },
        _ => None,
    }
}

/// Shared JsType annotation for a projection-chain value access: a schema
/// scalar leaf (Int/Float) types OptNum; a list leaf types OptStrArr
/// (`[String!]` -> `Option<Vec<String>>`, so `.length` / `new Set(x)` /
/// `x[i]` all work); everything else stays OptStr.
pub(super) fn chain_leaf_js_ty(ctx: &RouteCtx, schema_links: &[ChainLink]) -> JsType {
    let leaf_ty = ctx
        .schema
        .and_then(|schema| resolve_chain_leaf_type(schema, schema_links));
    match leaf_ty {
        Some("Int") | Some("Float") => JsType::OptNum,
        _ => {
            let is_list = ctx
                .schema
                .map(|s| chain_leaf_is_list(s, schema_links))
                .unwrap_or(false);
            if is_list {
                JsType::OptStrArr
            } else {
                JsType::OptStr
            }
        }
    }
}

/// Does the chain's LEAF resolve to a list field in the schema?
///
/// `resolve_chain_leaf_type` reports None for BOTH a list leaf and an
/// object/unknown leaf, so callers that need to tell them apart (a `[String!]`
/// leaf becomes `Option<Vec<String>>` = `OptStrArr`, an object leaf stays
/// `OptStr`) ask here. Only a Field leaf can be a list — an Index leaf is an
/// element struct.
pub(super) fn chain_leaf_is_list(
    schema: &crate::schema_parser::Schema,
    links: &[ChainLink],
) -> bool {
    resolve_chain_leaf_field(schema, links).is_some_and(|f| f.is_list)
}

/// The list element's base type at the chain LEAF (`[String!]` -> "String"),
/// when the leaf is a list. Used to pick the Rust value type of a list leaf.
pub(super) fn chain_leaf_list_elem_type<'a>(
    schema: &'a crate::schema_parser::Schema,
    links: &[ChainLink],
) -> Option<&'a str> {
    resolve_chain_leaf_field(schema, links)
        .filter(|f| f.is_list)
        .map(|f| f.base_type.as_str())
}
