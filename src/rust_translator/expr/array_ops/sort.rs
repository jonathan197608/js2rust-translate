// Array-sort lowering and the comparator operands. Moved verbatim from array_ops.rs.
use super::super::*;
use super::*;

/// find on a `Vec<String>` receiver (split result): predicate is a direct
/// equality against the parameter (`d === code`). Result: Option<String>.
/// `arr.sort(cmp)` — JS sorts in place and returns the same array.
/// Model as a block expression: `{ let mut v = <recv>.clone(); v.sort_by(cmp); v }`
/// keeping the receiver's type, so chained `[0]` indexing and later uses
/// keep working. Receiver kinds:
/// - VecStr (`dates.sort((a,b) => new Date(a) - new Date(b))[0]` in
///   107/188/190): comparator params bind as VecStrElem (&String).
///
/// Comparator forms (single-expression body):
/// - Date difference: `new Date(a) - new Date(b)` -> i64 partial_cmp.
pub(in crate::rust_translator::expr) fn translate_vec_sort(
    recv: &JsValue,
    method: &str,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 23.1.3.30 sort — comparator forms lower to
    // sort_by over a clone (date difference / localeCompare / ternary key /
    // numeric difference; NaN sorts Equal). Registered: the in-place
    // aliasing of the receiver local is not modeled (corpus reads only the
    // returned array), and a NUMERIC default sort() — which JS would do
    // STRING-lexicographically — is rejected rather than mis-sorted.
    // `.sort()` with NO comparator — JS default sort (ascending, by the
    // elements' ToString). On a plain string list Rust's `Vec<String>::sort()`
    // (Ord, byte-lexicographic) is the same ordering as JS's UTF-16 code-unit
    // sort for well-formed strings (routes/118 live corpus:
    // `[...new Set(aiOfferList)].sort()`). A dynamic JSON receiver keeps the
    // unsupported error — Value has no Ord and the corpus never sorts one
    // without a comparator.
    if args.is_empty() {
        return match recv.ty {
            JsType::VecStr => Ok(JsValue::new(
                format!(
                    "{{ let mut sorted = {}.clone(); sorted.sort(); sorted }}",
                    recv.code
                ),
                JsType::VecStr,
            )),
            _ => Err(TranslateError::unsupported(
                format!("{}_no_arg", method),
                "sort() without a comparator is only supported for string lists",
            )),
        };
    }
    // The comparator arrow: two identifier params, expression body.
    let arg = args
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported(
                format!("{}_arg_form", method),
                "expected a comparator arrow function argument",
            )
        })?;
    let arrow = match arg {
        Expression::ArrowFunctionExpression(arrow) => arrow,
        _ => {
            return Err(TranslateError::unsupported(
                format!("{}_arg_form", method),
                format!(
                    "arg is not an arrow function: {} [{}]",
                    expr_variant_name(arg),
                    snippet(ctx, arg)
                ),
            ))
        }
    };
    // Two identifier comparator params, shared by every receiver arm.
    let names = two_cmp_params(arrow, method)?;

    match recv.ty {
        JsType::VecStr => {
            let (decls, ord) =
                lower_sort_comparator(arrow, method, &names, ctx, scope, &|s, n| {
                    s.declare(n, VarKind::ClosureStrElem)
                })?;
            // JS comparator: negative -> a before b. A numeric difference
            // (e.g. parse_date_ms(a) - parse_date_ms(b)) converts to
            // Ordering via .cmp(&0); descending comparators (190.js
            // `new Date(b) - new Date(a)`) fall out naturally.
            let code = format!(
                "{{ let mut sorted = {}.clone(); sorted.sort_by(|{a}, {b}| {{ {decls}{ord} }}); sorted }}",
                recv.code,
                a = names[0],
                b = names[1],
            );
            Ok(JsValue::new(code, JsType::VecStr))
        }
        // A PROJECTION STRUCT LIST (`order.order_push_ai_result_values
        // .filter(...).sort((a, b) => (a.ai_push_time || "") > (b.ai_push_time
        // || "") ? 1 : -1)`, routes/32.js).
        //
        // The list is collected first so the receiver (a filter result)
        // stays borrowed, matching JS `sort` semantics (in place, returns
        // the same array).
        JsType::OptList if recv.elem_chain.is_some() => {
            let (src_root, path) = recv.elem_chain.clone().expect("checked above");
            let (decls, ord) =
                lower_sort_comparator(arrow, method, &names, ctx, scope, &|s, n| {
                    s.declare(
                        n,
                        VarKind::ClosureElemRef {
                            root: src_root.clone(),
                            path: path.clone(),
                        },
                    )
                })?;
            // The element struct is resolved from the ORIGINAL projection
            // chain; the sort result is an OWNED `Vec<T>` (JS `sort` returns
            // the array itself, and a collected local is the faithful model),
            // so the caller must not add `.as_ref()` to `.length` / `[i]`.
            let struct_name = projection_elem_struct_name(&path, ctx).ok_or_else(|| {
                TranslateError::unsupported(
                    format!("{}_elem_struct", method),
                    format!("list element struct of `{}`", src_root),
                )
            })?;
            // `Option<Vec<T>>` must be OWNED before iterating: the receiver
            // here is usually a temporary (a `filter()` chain), so a borrowed
            // `.as_deref().unwrap_or(&[])` would only live to the end of the
            // statement.
            let iter = if recv.non_null_list {
                format!("{}.into_iter()", recv.code)
            } else {
                format!("{}.unwrap_or_default().into_iter()", recv.code)
            };
            // JS sort mutates the receiver IN PLACE — for a DIRECT field
            // access (`<root>.<field>?.sort(cmp)`, no filter/map/logical
            // wrapper) the sorted Vec must be written back so later reads of
            // the field observe the new order (routes/11
            // `order.accept_complete_values?.sort(..)` feeding both
            // `sorted[0]` and a follow-up for-of walk). The root's `mut` is
            // pre-marked by scan_proj_sort_roots (-> json_sort_roots).
            // Filtered/mapped receivers carry no direct_field flag: JS
            // `arr.filter(..).sort(..)` sorts the fresh copy and leaves the
            // source untouched, so those keep the pure clone-and-sort block.
            let writeback = if recv.direct_field {
                rust_field_path(&path, ctx)
                    .map(|fields| {
                        let field_expr =
                            format!("{}.{}", ctx.rust_name(&src_root), fields.join("."));
                        if recv.non_null_list {
                            format!("{} = sorted.clone(); ", field_expr)
                        } else {
                            format!("{} = Some(sorted.clone()); ", field_expr)
                        }
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let v_writeback = !writeback.is_empty();
            let code = format!(
                "{{ let mut sorted: Vec<types::{struct_name}> = {iter}.collect(); \
                 sorted.sort_by(|{a}, {b}| {{ {decls}{ord} }}); {writeback}sorted }}",
                iter = iter,
                a = names[0],
                b = names[1],
                struct_name = struct_name,
                writeback = writeback,
            );
            let out = JsValue::new(code, JsType::OptList)
                .with_elem_chain(src_root, path)
                .with_non_null_list();
            // N43: flag the write-back form so the decl site can underscore
            // the dead binding (all JS reads re-query the field).
            let out = if v_writeback {
                out.with_sorted_writeback()
            } else {
                out
            };
            Ok(out)
        }
        // A `Vec<serde_json::Value>` (the result of `.map(...)` over a
        // dynamic-JSON array — `getPushAIValue` in ai.js). Elements are
        // opaque Values, so the comparator binds each param as a `&Value`
        // (CardJson) and reads keys through the same `.get("k")` chain as
        // everywhere else; only string keys have an unambiguous ordering.
        JsType::JsonVec => {
            let (decls, ord) =
                lower_sort_comparator(arrow, method, &names, ctx, scope, &|s, n| {
                    s.declare(n, VarKind::CardJson)
                })?;
            let code = format!(
                "{{ let mut sorted = {}.clone(); sorted.sort_by(|{a}, {b}| {{ {decls}{ord} }}); sorted }}",
                recv.code,
                a = names[0],
                b = names[1],
            );
            Ok(JsValue::new(code, JsType::JsonVec))
        }
        // N38 (routes/118 `[...queryResp.query].sort((a, b) => ...)`): a
        // spread literal lowers to a `Value::Array` (Json). Narrow through
        // `as_array()`, sort in place on the owned copy, and re-wrap as a
        // Value so the downstream dynamic-JSON methods (`map`, indexing)
        // keep their receiver shape.
        JsType::Json => {
            let (decls, ord) =
                lower_sort_comparator(arrow, method, &names, ctx, scope, &|s, n| {
                    s.declare(n, VarKind::CardJson)
                })?;
            let code = format!(
                "{{ let mut sorted: Vec<serde_json::Value> = {}.as_array().cloned().unwrap_or_default(); sorted.sort_by(|{a}, {b}| {{ {decls}{ord} }}); serde_json::Value::Array(sorted) }}",
                recv.code,
                a = names[0],
                b = names[1],
            );
            Ok(JsValue::new(code, JsType::Json))
        }
        _ => Err(TranslateError::unsupported(
            format!("{}_recv_type", method),
            format!("receiver: {}", recv.ty.name()),
        )),
    }
}

/// The Rust struct name of the ELEMENT type of a projection list, located by
/// the encoded chain links of `elem_chain`.
///
/// The child struct name is content-derived (see `projection::struct_name_for`),
/// so it must be recomputed from the projection tree rather than guessed from
/// the field name — several routes declare `order_push_ai_result_values` with
/// DIFFERENT selections, hence different struct names.
pub(in crate::rust_translator::expr) fn projection_elem_struct_name(
    path: &[String],
    ctx: &RouteCtx,
) -> Option<String> {
    let tree = ctx.projection_tree.as_ref()?;
    let mut nodes: &[crate::projection::ProjectionNode] = tree;
    let mut node: Option<&crate::projection::ProjectionNode> = None;
    for (i, link) in path.iter().enumerate() {
        let ChainLink::Field(f) = decode_chain_link(link) else {
            return None;
        };
        let found = nodes
            .iter()
            .find(|n| n.graphql_name == f || n.rust_name == f)?;
        node = Some(found);
        if i + 1 < path.len() {
            nodes = &found.children;
        }
    }
    node.map(crate::projection::struct_name_for)
}

/// Decode the encoded elem_chain links into the RUST field spellings of
/// the projection walk (the encoded links carry JS/graphql names; the tree
/// nodes carry the rust field names the generated struct uses). Used by the
/// expression-position sort write-back: `order.accept_complete_values` ->
/// `["accept_complete_values"]` -> `order.accept_complete_values`.
/// Returns None when the chain is not a pure field walk of the projection
/// tree (indices/dynamic keys/unresolved links never write back).
pub(in crate::rust_translator::expr) fn rust_field_path(
    path: &[String],
    ctx: &RouteCtx,
) -> Option<Vec<String>> {
    let tree = ctx.projection_tree.as_ref()?;
    let mut nodes: &[crate::projection::ProjectionNode] = tree;
    let mut out = Vec::new();
    for link in path {
        let ChainLink::Field(f) = decode_chain_link(link) else {
            return None;
        };
        let found = nodes
            .iter()
            .find(|n| n.graphql_name == f || n.rust_name == f)?;
        out.push(found.rust_name.clone());
        nodes = &found.children;
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Recognize the JS comparator ternary `a.x OP b.x ? 1 : -1` (either
/// operator direction, either literal polarity — `(a.x < b.x) ? 1 : -1`
/// and `(a.x > b.x) ? -1 : 1` are both corpus forms), returning the two
/// test operands, the operator, and whether the CONSEQUENT is `1`.
pub(in crate::rust_translator::expr) fn ternary_cmp_operands<'a, 'b>(
    body: &'b Expression<'a>,
) -> Option<(&'b Expression<'a>, &'b Expression<'a>, BinaryOperator, bool)> {
    let Expression::ConditionalExpression(cond) = body else {
        return None;
    };
    let Expression::BinaryExpression(cmp) = &cond.test else {
        return None;
    };
    if !matches!(
        cmp.operator,
        BinaryOperator::GreaterThan | BinaryOperator::LessThan
    ) {
        return None;
    }
    let lit =
        |e: &Expression<'_>, v: f64| matches!(e, Expression::NumericLiteral(n) if n.value == v);
    let then_is_one = lit(&cond.consequent, 1.0) && lit(&cond.alternate, -1.0);
    let then_is_minus_one = lit(&cond.consequent, -1.0) && lit(&cond.alternate, 1.0);
    if !(then_is_one || then_is_minus_one) {
        return None;
    }
    Some((&cmp.left, &cmp.right, cmp.operator, then_is_one))
}

/// `a.cmp(b)` with the reference shape the key type demands:
/// `str::cmp` takes `&str` by value; `Ord::cmp` (i64 / Option<&str>)
/// takes `&Self`.
pub(in crate::rust_translator::expr) fn cmp_expr(a: &str, b: &str, borrowed_str: bool) -> String {
    if borrowed_str {
        format!("{a}.cmp({b})")
    } else {
        format!("{a}.cmp(&{b})")
    }
}

/// Lower a JS sort comparator to a Rust `Ordering` expression, returning
/// `(decls, ord)` — the leading declarations to emit INSIDE the `sort_by`
/// closure (may be empty) and the `Ordering` expression itself.
///
/// Accepts both the expression form (`(a, b) => new Date(b) - new Date(a)`)
/// and the block form (leading `const`/`let` declarations + a final
/// `return` — `let dateA = new Date(a.operating_time); ... return dateB -
/// dateA;`).
///
/// Two comparator shapes:
/// - a numeric difference: the sign IS the ordering, so it lowers to
///   `(diff).cmp(&0)`;
/// - the ternary key idiom (`a.k > b.x ? 1 : -1`): lowered to `str::cmp`
///   on the two keys, with the direction taken from the operator and the
///   then/else polarity (JS `cmp > 0` sorts b before a).
///
/// `bind` declares each comparator parameter in a fresh scope frame — the
/// element binding kind is the receiver arm's choice (string element,
/// projection element reference, dynamic-JSON card).
pub(in crate::rust_translator::expr) fn lower_sort_comparator(
    arrow: &ArrowFunctionExpression<'_>,
    method: &str,
    names: &[String],
    ctx: &RouteCtx,
    scope: &Scope,
    bind: &dyn Fn(&mut Scope, &str),
) -> Result<(String, String), TranslateError> {
    let mut cmp_scope = scope.clone();
    cmp_scope.push();
    for n in names {
        bind(&mut cmp_scope, n);
    }

    let mut decls = String::new();
    let mut returned: Option<&Expression<'_>> = None;
    if let Some(e) = arrow.get_expression() {
        // Expression form (`a => a - b`).
        returned = Some(e);
    } else {
        let fn_body = arrow.get_function_body().ok_or_else(|| {
            TranslateError::unsupported(format!("{method}_cmp_body"), "comparator has no body")
        })?;
        for stmt in &fn_body.statements {
            match stmt {
                Statement::ReturnStatement(ret) => {
                    let e = ret.argument.as_ref().ok_or_else(|| {
                        TranslateError::unsupported(
                            format!("{method}_cmp_return"),
                            "bare `return` in comparator",
                        )
                    })?;
                    returned = Some(e);
                }
                _ => {
                    let code = crate::rust_translator::stmt::translate_stmt(
                        stmt,
                        ctx,
                        &mut cmp_scope,
                        &None::<String>,
                    )?;
                    decls.push_str(&code);
                }
            }
        }
    }
    let body = returned.ok_or_else(|| {
        TranslateError::unsupported(
            format!("{method}_cmp_body"),
            "comparator has no return value",
        )
    })?;

    // Ternary key idiom first — the test is not itself a Num expression.
    if let Some((lhs, rhs, op, then_is_one)) = ternary_cmp_operands(body) {
        let key = |e: &Expression<'_>| -> Result<(String, bool), TranslateError> {
            let v = translate_expr(e, ctx, &cmp_scope)?;
            // (code, is_borrowed_str): `str::cmp` takes `&str` by value while
            // `Ord::cmp` (i64 / Option<&str>) takes `&Self` — the ord builder
            // needs to know which side gets the `&`.
            match v.ty {
                // Str is an owned String; OptStr is an Option<String> —
                // `as_deref` turns it into Option<&str>, which Ord provides
                // (a borrow-wise origin already IS Option<&str>).
                JsType::Str => Ok((format!("({}).as_str()", v.code), true)),
                JsType::OptStr => Ok((format!("({})", v.opt_str_ref()), false)),
                // Numeric key (`aAt > bAt ? -1 : 1` over getTime() results):
                // the i64 value compares directly.
                JsType::Num => Ok((v.code, false)),
                other => Err(TranslateError::unsupported(
                    format!("{method}_cmp_key"),
                    format!("comparator operand is {}", other.name()),
                )),
            }
        };
        let (kl, kl_borrowed) = key(lhs)?;
        let (kr, kr_borrowed) = key(rhs)?;
        if kl_borrowed != kr_borrowed {
            return Err(TranslateError::unsupported(
                format!("{method}_cmp_key"),
                format!("comparator key kinds differ: {kl} vs {kr}"),
            ));
        }
        // JS `cmp(a, b) > 0` sorts b before a. `(a OP b) ? 1 : -1` is
        // therefore ascending for `>` and descending for `<`; flipping
        // the literal polarity flips the direction.
        let ascending = (op == BinaryOperator::GreaterThan) == then_is_one;
        let ord = if ascending {
            cmp_expr(&kl, &kr, kl_borrowed)
        } else {
            cmp_expr(&kr, &kl, kl_borrowed)
        };
        return Ok((decls, ord));
    }

    // localeCompare form: `x.k.localeCompare(y.k)` — an ordinal string
    // comparison, so str::cmp on the two keys. Ascending iff the receiver
    // of localeCompare is the FIRST param (`b.k.localeCompare(a.k)` is the
    // descending spelling).
    if let Expression::CallExpression(call) = body {
        if let Expression::StaticMemberExpression(lc) = &call.callee {
            if lc.property.name.as_str() == "localeCompare" && call.arguments.len() == 1 {
                let key = |e: &Expression<'_>| -> Result<(String, bool), TranslateError> {
                    // (code, is_borrowed_str) — see the ternary key above.
                    let v = translate_expr(e, ctx, &cmp_scope)?;
                    match v.ty {
                        JsType::Str => Ok((format!("({}).as_str()", v.code), true)),
                        JsType::OptStr => Ok((format!("({})", v.opt_str_ref()), false)),
                        other => Err(TranslateError::unsupported(
                            format!("{method}_cmp_key"),
                            format!("comparator operand is {}", other.name()),
                        )),
                    }
                };
                let arg = call.arguments.first().and_then(|a| a.as_expression());
                if let (Some((lp, _)), Some((rp, _)), Some(arg)) = (
                    member_chain_root_links(&lc.object),
                    arg.and_then(member_chain_root_links),
                    arg,
                ) {
                    if lp != rp && names.contains(&lp) && names.contains(&rp) {
                        let (kl, kl_borrowed) = key(&lc.object)?;
                        let (kr, kr_borrowed) = key(arg)?;
                        if kl_borrowed != kr_borrowed {
                            return Err(TranslateError::unsupported(
                                format!("{method}_cmp_key"),
                                format!("comparator key kinds differ: {kl} vs {kr}"),
                            ));
                        }
                        let ord = if lp == names[0] {
                            cmp_expr(&kl, &kr, kl_borrowed)
                        } else {
                            cmp_expr(&kr, &kl, kl_borrowed)
                        };
                        return Ok((decls, ord));
                    }
                }
            }
        }
    }

    let v = translate_expr(body, ctx, &cmp_scope)?;
    // The numeric-difference path accepts Float as well as Num: a JSON
    // string leaf coerced through the arithmetic arms parses as f64
    // (`b.score - a.score` over a dynamic element). f64 has no Ord, so the
    // ordering goes through partial_cmp with NaN sorted equal (JS: any
    // comparison with NaN is false, so the comparator "keeps order" — the
    // same practical effect for the corpus's guarded keys).
    match v.ty {
        JsType::Num => Ok((decls, format!("({}).cmp(&0)", v.code))),
        JsType::Float => Ok((
            decls,
            format!(
                "({}.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal))",
                v.code
            ),
        )),
        other => Err(TranslateError::unsupported(
            format!("{method}_cmp_body_type"),
            format!("comparator returned {}", other.name()),
        )),
    }
}

pub(in crate::rust_translator::expr) fn translate_vec_str_search(
    recv: &JsValue,
    method: &str,
    arrow: &ArrowFunctionExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let js_param = single_arrow_param(arrow, method)?;
    // Only the expression form can be the bare truthiness shorthand.
    let bare_param = arrow
        .get_expression()
        .is_some_and(|e| matches!(e, Expression::Identifier(id) if id.name.as_str() == js_param));
    // JS truthiness on the bare element param (`filter(d => d)` in
    // 107.js): a non-empty string is truthy. The identifier alone
    // translates as VecStrElem, not Bool — special-case before the
    // predicate type check. Applies to find/some/findIndex too.
    let pred_code = if bare_param {
        format!("!{}.is_empty()", ctx.rust_name(&js_param))
    } else {
        let mut pred_scope = scope.clone();
        pred_scope.push();
        pred_scope.declare(&js_param, VarKind::ClosureStrElem);
        let pred = translate_predicate_body(arrow, method, ctx, &mut pred_scope)?;
        pred_bool(&pred, method, ctx, arrow.span)?
    };
    // Escaped spelling for the emitted binder (see the sibling above).
    let param = ctx.rust_name(&js_param);

    // B5d pass 5: a `vec![...]` literal receiver emits as the `[...]`
    // slice — it iterates/finds/filters identically and drops useless_vec.
    let recv_s = crate::rust_translator::expr::vec_lit_as_slice(&recv.code);
    // Vec<String> receiver (non-nullable, e.g. split result):
    //   find  -> .iter().find(|d| <pred>).cloned()   -> Option<String>
    //   some  -> .iter().any(|d| <pred>)            -> bool
    //   findIndex -> .iter().position(|d| <pred>)   -> Num (-1 if none)
    let out_code = match method {
        "find" => format!(
            "{}.iter().find(|{param}| {pred}).cloned()",
            recv_s,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "some" => format!(
            "{}.iter().any(|{param}| {pred})",
            recv_s,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "every" => format!(
            "{}.iter().all(|{param}| {pred})",
            recv_s,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "filter" => format!(
            "{}.iter().filter(|{param}| {pred}).cloned().collect::<Vec<String>>()",
            recv_s,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        "findIndex" => format!(
            "{}.iter().position(|{param}| {pred}).map_or(-1, |i| i as i64)",
            recv_s,
            param = bound_cb_param(&param, &pred_code),
            pred = pred_code,
        ),
        _ => unreachable!(),
    };
    let ty = match method {
        "find" => JsType::OptStr,
        "some" | "every" => JsType::Bool,
        "filter" => JsType::VecStr,
        "findIndex" => JsType::Num,
        _ => unreachable!(),
    };
    Ok(JsValue::new(out_code, ty))
}

/// `<jsonArray>.sort((a, b) => …)` where the receiver is a dynamic JSON
/// array whose shape would be lost by translating it (`query_gql2_resp.q?.sort(...)`,
/// routes/44.js; `getLatestWaybill`'s `orderWaybillValues` param). The
/// receiver is rebuilt as an `Option<&Vec<serde_json::Value>>` source, the
/// comparator binds each param as a `&Value` (CardJson) and is lowered by
/// the shared [`lower_sort_comparator`] (localeCompare / ternary / numeric
/// shapes). The result mirrors JS `sort` (in place, returns the same
/// array) as a block expression over a materialized clone.
pub(in crate::rust_translator::expr) fn translate_json_arr_sort(
    recv_code: String,
    arrow: &ArrowFunctionExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let names = two_cmp_params(arrow, "sort")?;
    let (decls, ord) = lower_sort_comparator(arrow, "sort", &names, ctx, scope, &|s, n| {
        s.declare(n, VarKind::CardJson)
    })?;
    Ok(JsValue::new(
        format!(
            "{{ let mut sorted = {}.map_or(Vec::new(), |v| v.to_vec()); \
             sorted.sort_by(|{a}, {b}| {{ {decls}{ord} }}); sorted }}",
            recv_code,
            a = names[0],
            b = names[1],
        ),
        JsType::JsonVec,
    ))
}

/// N23: statement-position `<jsonChain>?.sort(cmp)` — an IN-PLACE sort of a
/// dynamic-JSON array member (routes/140 `res?.data?.voiceModelRes?.sort((a,
/// b) => { const dateA = new Date(a.voiceCreationTime); ... return dateB -
/// dateA; })`; later `voiceModelRes?.[0]` reads must observe the new order).
///
/// The receiver goes through the `gm` MUT chain rooted at an owned JSON
/// local (`json_array_source_mut`), so `sort_by` permutes the actual member,
/// not a clone. The comparator reuses [`lower_sort_comparator`] with both
/// parameters bound as `CardJson` — the corpus's date-difference comparator
/// lowers through the existing `new Date(str)` → `parse_date_ms` arm and the
/// numeric-difference ordering (`(b - a).cmp(&0)`).
///
/// Returns `None` when the chain is not a sort call over a mutable JSON
/// array — the caller falls through to the ordinary paths.
pub(crate) fn translate_json_chain_sort_stmt(
    chain: &ChainExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<String>, TranslateError> {
    let Some(ChainElement::CallExpression(call)) = Some(&chain.expression) else {
        return Ok(None);
    };
    let Expression::StaticMemberExpression(m) = &call.callee else {
        return Ok(None);
    };
    if m.property.name.as_str() != "sort" {
        return Ok(None);
    }
    let Some(arrow) = call_arrow_arg(call) else {
        return Ok(None);
    };
    let Some(mut_src) = json_array_source_mut(&m.object, ctx, scope)? else {
        return Ok(None);
    };
    let names = two_cmp_params(arrow, "sort")?;
    let (decls, ord) = lower_sort_comparator(arrow, "sort", &names, ctx, scope, &|s, n| {
        s.declare(n, VarKind::CardJson)
    })?;
    // `mut_src` already ends with `.and_then(|v| v.as_array_mut())` —
    // json_array_source_mut's contract.
    Ok(Some(format!(
        "if let Some(list) = {mut_src} {{ \
         list.sort_by(|{a}, {b}| {{ {decls}{ord} }}); }}",
        mut_src = mut_src,
        a = ctx.rust_name(&names[0]),
        b = ctx.rust_name(&names[1]),
        decls = decls,
        ord = ord,
    )))
}

/// The two identifier comparator parameters of a sort arrow.
pub(in crate::rust_translator::expr) fn two_cmp_params(
    arrow: &ArrowFunctionExpression<'_>,
    method: &str,
) -> Result<Vec<String>, TranslateError> {
    let names: Vec<String> = arrow
        .params
        .items
        .iter()
        .map(|it| {
            it.pattern
                .get_identifier_name()
                .map(|n| n.to_string())
                .ok_or_else(|| {
                    TranslateError::unsupported(
                        format!("{method}_cmp_param_form"),
                        "non-identifier comparator parameter",
                    )
                })
        })
        .collect::<Result<Vec<String>, TranslateError>>()?;
    if names.len() != 2 {
        return Err(TranslateError::unsupported(
            format!("{method}_cmp_params"),
            format!("{} params", names.len()),
        ));
    }
    Ok(names)
}
