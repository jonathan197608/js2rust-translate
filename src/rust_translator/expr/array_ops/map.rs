// Array-map lowering and the receiver-shape dispatch. Moved verbatim from array_ops.rs.
use super::super::*;
use super::*;

/// `arr.map(arrow)` / `arr.flatMap(arrow)` — element-wise transform on an
/// array receiver. Three receiver shapes are supported:
///
/// 1. **Vec<Value> (JsonVec)** — `(resp?.q || []).filter(...).map(...)` or
///    a filter-result local. Element binds as CardJson (&Value), so
///    `item.field` / `item[1]` resolve via the JSON chain walker. The
///    mapped leaf may be a string (`o.myself?.code` -> OptStr) or a JSON
///    object (13/过收费 `item => ({...})`). Result: Vec<Value> (JsonVec)
///    when the mapped value is JSON, Vec<String> when it is a string.
/// 2. **Vec<String> (VecStr)** — `dates.map(d => d.trim())`. Element is
///    `&String` (VecStrElem); the map closure is an expression returning
///    a string; result Vec<String>.
/// 3. **Option<Vec<String>> (OptStrArr)** — `(arr || []).map(...)` on a
///    nullable string-array param; same element as VecStr.
///
/// flatMap additionally expects the closure body to be a `.split(...)`
/// producing a Vec<String> (107/188/190 `String(d).split(",")`) —
/// `flat_map` flattens the inner vecs. The inner value translates as a
/// VecStr expression, and the emitter appends `.to_string()` for the
/// split elements.
pub(in crate::rust_translator::expr) fn translate_array_map(
    recv: &JsValue,
    method: &str,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 23.1.3.21 map — element-wise transform, index
    // param supported where corpus uses it.
    // S1 anchor (emitted): ES 23.1.3.14 flatMap — split-body flatten; the
    // optional array callback argument is never read.
    let arg = args
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported(
                format!("{}_arg_form", method),
                "expected an arrow function argument",
            )
        })?;
    let arrow = match arg {
        Expression::ArrowFunctionExpression(arrow) => {
            if arrow.r#async {
                return Err(TranslateError::unsupported(
                    format!("{}_async_map", method),
                    "async arrow map is not supported",
                ));
            }
            arrow
        }
        // N23g: `arr.map(namedLocalFn)` — the callback is a (possibly
        // RECURSIVE) hoisted nested-fn reference (routes/91
        // `obj.map(removeEmpty)`). Lowered as a BLOCK for-loop (the N12
        // await-in-callback pattern): hoisted helpers are `async fn`s, so
        // the call needs `.await`, which a sync `map` closure cannot host —
        // a block expression inside the enclosing async fn body can. `Err`
        // maps to Null (the corpus fn is a pure JSON transform, and its
        // result feeds a null-filtering `.filter` right after). Only
        // Json/JsonVec receivers — a scalar element shape has no JSON
        // marshalling here.
        // N26: also accepts a MODULE-LEVEL helper reference
        // (`keywords.map(toHexOwned)`, control_school_location_check) —
        // same block for-loop; a Vec<String> receiver marshals each element
        // as `Value::String` and reads the helper's `Value` result back as
        // a string (`""` on Err, matching the JS `undefined` coercion of a
        // failed element).
        Expression::Identifier(id)
            if method == "map"
                && (ctx.lookup_nested(id.name.as_str()).is_some()
                    || ctx.fn_lookup.contains_key(id.name.as_str())) =>
        {
            return map_fn_ref_recv(id, recv, method, ctx, scope);
        }
        _ => {
            return Err(TranslateError::unsupported(
                format!("{}_map_arg_form", method),
                format!(
                    "arg is not an arrow function: {} [{}]",
                    expr_variant_name(arg),
                    snippet(ctx, arg)
                ),
            ));
        }
    };
    // `.map(cb)` / `.map((item, index) => …)`: the second callback param is
    // the element index (JS `Array.prototype.map`). Only the JsonVec branch
    // below binds it — the other element shapes keep the single-param
    // contract and report it rather than emitting an undeclared identifier.
    let (param, index_param) = {
        let items = &arrow.params.items;
        match items.len() {
            1 => (single_arrow_param(arrow, method)?, None),
            2 => {
                let first = items[0]
                    .pattern
                    .get_identifier_name()
                    .map(|n| n.to_string())
                    .ok_or_else(|| {
                        TranslateError::unsupported(
                            format!("{}_params", method),
                            "element param must be an identifier",
                        )
                    })?;
                let second = items[1]
                    .pattern
                    .get_identifier_name()
                    .map(|n| n.to_string())
                    .ok_or_else(|| {
                        TranslateError::unsupported(
                            format!("{}_params", method),
                            "index param must be an identifier",
                        )
                    })?;
                (first, Some(second))
            }
            n => {
                return Err(TranslateError::unsupported(
                    format!("{}_params", method),
                    format!("{n} params"),
                ));
            }
        }
    };
    if index_param.is_some() && !matches!(recv.ty, JsType::JsonVec | JsType::Json | JsType::OptJson)
    {
        return Err(TranslateError::unsupported(
            format!("{}_params", method),
            format!("2 params on receiver: {}", recv.ty.name()),
        ));
    }
    // The map body may be a multi-statement arrow block; resolve it with a
    // helper so each receiver branch supplies its own element `VarKind` in
    // an already-pushed scope frame.
    let map_body = |the_scope: &mut Scope| {
        translate_arrow_block(arrow, method, ctx, the_scope).map(|(v, _)| v)
    };

    match recv.ty {
        JsType::JsonVec => map_recv_jsonvec(recv, method, ctx, scope, param, index_param, map_body),
        JsType::VecStr => map_recv_vecstr(recv, method, ctx, scope, param, map_body),
        // OptStrArr: nullable string array local (route param): as_ref() -> Option<&Vec<String>>.
        JsType::OptStrArr => {
            let mut the_scope = scope.clone();
            the_scope.push();
            the_scope.declare(&param, VarKind::ClosureStrElem);
            let mapped = map_body(&mut the_scope)?;
            let body_code = &mapped.code;
            let iter_code = if method == "flatMap" {
                "flat_map"
            } else {
                "map"
            };
            let out_code = format!(
                "{}.as_ref().map(|v| v.iter().{}(|{param}| {body}).collect::<Vec<String>>()).unwrap_or_default()",
                recv.code,
                iter_code,
                param = ctx.rust_name(&param),
                body = body_code,
            );
            Ok(JsValue::new(out_code, JsType::VecStr))
        }
        // OptJson: an Option<serde_json::Value> local holding a RUNTIME
        // array (schema-gap leaf, e.g. `act_day_list` = ["a,b", "c"]).
        // Re-shape as an Option<&Vec<Value>> source and reuse the
        // dynamic-JSON array map (translate_json_arr_map).
        JsType::OptJson => {
            let recv_src = format!("{}.as_ref().and_then(|v| v.as_array())", recv.code);
            translate_json_arr_map(recv_src, method, arrow, ctx, scope)
        }
        // Json: a serde_json::Value expected to hold a runtime array
        // (routes/195 `attrs.map(...)` on a Value local). Narrow via
        // `.as_array()` and reuse the dynamic-JSON array map.
        JsType::Json => {
            let recv_src = format!("({}).as_array()", recv.code);
            translate_json_arr_map(recv_src, method, arrow, ctx, scope)
        }
        // StrArr: a static `&["a", "b"]` literal — L7 (control_age_16
        // `["master",...].map(item => orderData[item])`). `iter()` yields
        // `&&str`; `.copied()` makes the param a `&str` so it can index a
        // JSON object (Value::get(&(item)) — &str/&&str both Index). The
        // mapped value is usually a Json Value (dynamic key on the order
        // object) -> Vec<Value> (JsonVec); string leaves -> Vec<String>.
        JsType::StrArr => map_recv_strarr(recv, ctx, scope, param, map_body),
        // A PROJECTION STRUCT LIST (`order.accept_complete_values?.map(...)`,
        // `order.file_list_values?.filter(...)?.map(...)`). The element is a
        // generated struct, so the closure binds the same borrowing
        // `ClosureElemRef` the search methods use — member access then runs the
        // projection walk (`item.operate_type` becomes
        // `item.operate_type.clone()`, an `Option<String>`) instead of
        // `.get("...")` on a Value.
        //
        // This arm is what keeps `const attr_list_last = order
        // .accept_complete_values?.map(item => item.operate_type) || []`
        // (routes/17.js) in the Rust tier: without it the struct-list receiver
        // had no map branch at all, the whole initialiser was deferred to L3,
        // and the local was then bound as `serde_json::Value`.
        JsType::OptList if recv.elem_chain.is_some() => {
            map_recv_optlist(recv, method, ctx, scope, param, map_body)
        }
        _ => Err(TranslateError::unsupported(
            format!("{}_recv_type", method),
            format!("receiver: {}", recv.ty.name()),
        )),
    }
}

fn map_fn_ref_recv(
    id: &IdentifierReference<'_>,
    recv: &JsValue,
    method: &str,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let nested = ctx.lookup_nested(id.name.as_str());
    let info = ctx.fn_lookup.get(id.name.as_str());
    let known = nested.is_some() || info.is_some();
    if !known {
        return Err(TranslateError::unsupported(
            format!("{}_map_arg_form", method),
            format!("unknown fn reference `{}`", id.name.as_str()),
        ));
    }
    // Entry-scope captures of a module-level helper become trailing
    // args (same as the bare-call direct path); nested fns carry
    // their captures in the signature instead.
    // A Vec<String> receiver marshals each element as
    // `Value::String` (the unified helper arg is a `Value`).
    let elem_expr_src = if recv.ty == JsType::VecStr {
        "serde_json::Value::String(item.clone())"
    } else {
        "item.clone()"
    };
    let mut cb_args: Vec<String> = vec![elem_expr_src.to_string()];
    if nested.is_none() {
        if let Some(info) = info {
            if info.rust_fn.is_some() {
                let mut caps = Vec::new();
                append_capture_args(&mut caps, &info.unique_name, ctx, scope);
                cb_args.extend(caps);
            }
        }
    }
    let cb_args_list = cb_args
        .iter()
        .map(|a| unwrap_outer_parens(a))
        .collect::<Vec<_>>()
        .join(", ");
    // Self-recursive map callback (`obj.map(removeEmpty)`) — box the
    // future like the self-call sites (E0733).
    let call_code = if let Some(b) = &nested {
        if ctx.current_nested_fn.borrow().as_deref() == Some(b.rust_name.as_str()) {
            format!(
                "Box::pin({}(host, vec![{cb_args_list}])).await",
                b.rust_name
            )
        } else {
            format!("{}(host, vec![{cb_args_list}]).await", b.rust_name)
        }
    } else if let Some(rust_fn) = info.and_then(|i| i.rust_fn.as_ref()) {
        format!("{}(host, vec![{cb_args_list}]).await", rust_fn)
    } else {
        // Helper pass: `rust_helpers` is not threaded into the
        // helper translation, so the direct name is unknown here —
        // dispatch by name through `run_fn_dyn` (the bare-call
        // ladder's untranslated-callee path). The name is a unique
        // module symbol, so the dispatch is exact.
        format!(
            "host.run_fn_dyn(\"{}\", vec![{cb_args_list}]).await",
            info.map(|i| i.unique_name.as_str()).unwrap_or_default()
        )
    };
    let elem_expr = |recv_code: &str, json_recv: bool| -> String {
        if json_recv {
            format!(
                concat!(
                    "{{ let mut __mapped: Vec<serde_json::Value> = Vec::new(); ",
                    "if let Some(__list) = ({recv}).as_array() {{ for item in __list {{ __mapped.push(match {call} {{ Ok(v) => v, Err(_) => serde_json::Value::Null }}); }} }} __mapped }}"
                ),
                recv = recv_code,
                call = call_code,
            )
        } else {
            format!(
                "{{ let mut __mapped: Vec<serde_json::Value> = Vec::new(); for item in ({recv}).iter() {{ __mapped.push(match {call} {{ Ok(v) => v, Err(_) => serde_json::Value::Null }}); }} __mapped }}",
                recv = recv_code,
                call = call_code,
            )
        }
    };
    match recv.ty {
        JsType::Json => Ok(JsValue::new(elem_expr(&recv.code, true), JsType::JsonVec)),
        JsType::JsonVec => Ok(JsValue::new(elem_expr(&recv.code, false), JsType::JsonVec)),
        JsType::VecStr => {
            // N26: string elements marshal as `Value::String`; the
            // helper's `Value` result reads back as a JS string
            // (`""` on Err — the JS `undefined`-element coercion).
            let code = format!(
                concat!(
                    "{{ let mut __mapped: Vec<String> = Vec::new(); ",
                    "for item in ({recv}).iter() {{ match {call} {{ Ok(v) => __mapped.push(v.as_str().unwrap_or(\"\").to_string()), Err(_) => __mapped.push(String::new()) }} }} __mapped }}"
                ),
                recv = recv.code,
                call = call_code,
            );
            Ok(JsValue::new(code, JsType::VecStr))
        }
        _ => Err(TranslateError::unsupported(
            format!("{}_map_arg_form", method),
            format!("fn-reference callback on receiver: {}", recv.ty.name()),
        )),
    }
}

fn map_recv_jsonvec(
    recv: &JsValue,
    method: &str,
    ctx: &RouteCtx,
    scope: &Scope,
    param: String,
    index_param: Option<String>,
    map_body: impl Fn(&mut Scope) -> Result<JsValue, TranslateError>,
) -> Result<JsValue, TranslateError> {
    let mut map_scope = scope.clone();
    map_scope.push();
    map_scope.declare(&param, VarKind::CardJson);
    if let Some(idx) = &index_param {
        map_scope.declare(idx, VarKind::Num);
    }
    let mapped = map_body(&mut map_scope)?;
    // flatMap whose body is a dynamic-JSON ARRAY leaf
    // (`attrList.flatMap(item => item.attr_list)`): the leaf types
    // as OptStr (string extraction) but the runtime value is an
    // array of objects. Flatten the kept Value's array elements so
    // the result is Vec<Value> and downstream for-of binds each
    // element as a JSON object (`attr.crm_req_code`). A `.split()`
    // body keeps the string flattening path below.
    if method == "flatMap" {
        if let Some(truthy) = mapped.json_leaf_truthy.as_ref() {
            let out_code = format!(
                "{}.iter().flat_map(|{param}| {truthy}.as_array().cloned().unwrap_or_default()).collect::<Vec<serde_json::Value>>()",
                recv.code,
                param = ctx.rust_name(&param),
                truthy = truthy,
            );
            return Ok(JsValue::new(out_code, JsType::JsonVec));
        }
    }
    let map_closure = |body_code: &str| {
        // `iter()` yields `&Value`; the closure binds by reference — do
        // NOT destructure with `|&param|` (Value is not Copy).
        match &index_param {
            Some(idx) => format!(
                ".iter().enumerate().map(|(__map_idx, {param})| {{ let {idx}: i64 = __map_idx as i64; {body} }}).collect::<Vec<_>>()",
                param = ctx.rust_name(&param),
                idx = ctx.rust_name(idx),
                body = body_code
            ),
            None => format!(
                ".iter().map(|{param}| {body}).collect::<Vec<_>>()",
                param = ctx.rust_name(&param),
                body = body_code
            ),
        }
    };
    let body_code = &mapped.code;
    // N12b: the map body awaits a helper (sync JS helper → async Rust
    // fn). A `.map(|item| ..)` closure is sync and cannot host the
    // await (E0728), so lower to a for-loop that pushes the block —
    // a block expression with a tail IS the element value.
    if method == "map" && body_code.contains(".await") && index_param.is_none() {
        let elem = match mapped.ty {
            JsType::OptStr => {
                format!("{}.unwrap_or(\"\").to_string()", mapped.opt_str_ref())
            }
            _ => body_code.clone(),
        };
        let out_ty = match mapped.ty {
            JsType::OptStr | JsType::Str => JsType::VecStr,
            _ => JsType::JsonVec,
        };
        return Ok(JsValue::new(
            format!(
                "{{ let mut __mapped: Vec<_> = Vec::new(); for {param} in ({recv}).iter() {{ __mapped.push({elem}); }} __mapped }}",
                param = ctx.rust_name(&param),
                recv = recv.code,
                elem = elem,
            ),
            out_ty,
        ));
    }
    let out_code = match mapped.ty {
        // `o => o.myself?.code` — a string leaf (OptStr). The
        // result is Vec<Option<String>> (JS: array of strings).
        // Str body (e.g. a format!() template) is already an owned
        // String — use verbatim; only OptStr needs unwrap_or("").
        JsType::OptStr => format!(
            "{}{}",
            recv.code,
            map_closure(&format!(
                "{}.unwrap_or(\"\").to_string()",
                mapped.opt_str_ref()
            ))
        ),
        JsType::Str => format!("{}{}", recv.code, map_closure(body_code)),
        // `item => item[1]` — an OptStr index leaf on a JSON array
        // element (202.js uplinks). Same Vec<String> mapping.
        _ if method == "map" && matches!(mapped.ty, JsType::OptStr) => {
            format!(
                "{}{}",
                recv.code,
                map_closure(&format!(
                    "{}.unwrap_or(\"\").to_string()",
                    mapped.opt_str_ref()
                ))
            )
        }
        // JSON object / other -> keep Vec<Value> (JsonVec).
        _ => format!("{}{}", recv.code, map_closure(body_code)),
    };
    let out_ty = match mapped.ty {
        JsType::OptStr | JsType::Str => JsType::VecStr,
        _ => JsType::JsonVec,
    };
    Ok(JsValue::new(out_code, out_ty))
}

fn map_recv_vecstr(
    recv: &JsValue,
    method: &str,
    ctx: &RouteCtx,
    scope: &Scope,
    param: String,
    map_body: impl Fn(&mut Scope) -> Result<JsValue, TranslateError>,
) -> Result<JsValue, TranslateError> {
    let mut the_scope = scope.clone();
    the_scope.push();
    the_scope.declare(&param, VarKind::ClosureStrElem);
    let mapped = map_body(&mut the_scope)?;
    let body_code = &mapped.code;
    // map: `vec.iter().map(|d| body).collect::<Vec<String>>()`
    // flatMap: `vec.iter().flat_map(|d| body).collect::<Vec<String>>()`
    let _iter_method = if method == "flatMap" {
        "flat_map"
    } else {
        "map"
    };
    // An optional-string leaf body (`item => order[item]?.phone_access`
    // on a local string-array) must fold None to "" so the collected
    // element type is String, not Option<String>.
    let body_code_owned = match mapped.ty {
        JsType::OptStr => format!("{}.unwrap_or_default()", body_code),
        _ => body_code.clone(),
    };
    let body_code = &body_code_owned;
    // The collected element type follows the BODY, not the receiver:
    // `keys.map(k => date.parse(k))` collects i64, not String. Getting
    // this wrong only shows up as a generated-code type error (a
    // `Vec<String>` collector over an i64 iterator), so it is decided
    // here rather than assumed.
    let (elem_ty, out_ty) = match mapped.ty {
        JsType::Str | JsType::OptStr => ("String", JsType::VecStr),
        JsType::Num => ("i64", JsType::NumArr),
        // `map(val => parseInt(val))` over a filtered string list
        // (create_order::sumAgentFee): the elements are JS Numbers — f64 so
        // a NaN created by parseInt survives into the fold (i64 elements
        // would fold it to 0 and silently change `amount === 0`).
        JsType::Float => ("f64", JsType::FloatArr),
        // An optional JSON leaf: JS `undefined` becomes `null`, so the
        // collected element is an owned `Value`.
        JsType::OptJson => ("serde_json::Value", JsType::JsonVec),
        // `cardTypeList.map(item => order[item])` (routes/4): a
        // dynamic member over a JSON projection yields a `Value`
        // (borrowed from the projection local — clone to own).
        JsType::Json => ("serde_json::Value", JsType::JsonVec),
        other => {
            return Err(TranslateError::unsupported(
                format!("{}_leaf", method),
                format!("mapped element type {} on a string list", other.name()),
            ));
        }
    };
    let body_code = match mapped.ty {
        JsType::OptJson => &format!("{}.unwrap_or(serde_json::Value::Null)", body_code),
        JsType::Json => &format!("{}.clone()", body_code),
        _ => body_code,
    };
    let out_code = match method {
        "flatMap" => format!(
            "{}.iter().flat_map(|{param}| {body}).collect::<Vec<{elem_ty}>>()",
            vec_lit_as_slice(&recv.code),
            param = ctx.rust_name(&param),
            body = body_code,
            elem_ty = elem_ty,
        ),
        _ => format!(
            "{}.iter().map(|{param}| {body}).collect::<Vec<{elem_ty}>>()",
            vec_lit_as_slice(&recv.code),
            param = ctx.rust_name(&param),
            body = body_code,
            elem_ty = elem_ty,
        ),
    };
    Ok(JsValue::new(out_code, out_ty))
}

fn map_recv_strarr(
    recv: &JsValue,
    ctx: &RouteCtx,
    scope: &Scope,
    param: String,
    map_body: impl Fn(&mut Scope) -> Result<JsValue, TranslateError>,
) -> Result<JsValue, TranslateError> {
    let mut map_scope = scope.clone();
    map_scope.push();
    // The param iterates `.copied()` — a `&str` REFERENCE: declare_ref
    // so &str-parameter sinks (JSON keys, host args) pass it bare instead
    // of re-borrowing (clippy needless_borrow on the generated output).
    map_scope.declare_ref(&param, VarKind::Str);
    let mapped = map_body(&mut map_scope)?;
    let body_code = &mapped.code;
    // The static literal is a borrowed `&[&str]` — strip the leading `&`
    // (method call auto-refs to the slice); `(&[..]).iter()` re-borrowed
    // a reference (clippy needless_borrow).
    let recv_code = crate::rust_translator::expr::strip_slice_amp(&recv.code);
    let out_code = match mapped.ty {
        JsType::Str => format!(
            "({}).iter().copied().map(|{param}| {body}).collect::<Vec<String>>()",
            recv_code,
            param = ctx.rust_name(&param),
            body = body_code
        ),
        // Optional string leaf (`orderData[item]` on a missing key):
        // JS yields undefined -> Array.join renders "" — fold to "".
        JsType::OptStr => format!(
            "({}).iter().copied().map(|{param}| {body}.unwrap_or_default()).collect::<Vec<String>>()",
            recv_code,
            param = ctx.rust_name(&param),
            body = body_code
        ),
        JsType::Num => format!(
            "({}).iter().copied().map(|{param}| {body}).collect::<Vec<i64>>()",
            recv_code,
            param = ctx.rust_name(&param),
            body = body_code
        ),
        // Optional JSON element (`order[item]` on a dynamic key the
        // schema could not resolve): `Option<Value>` -> Value, with
        // JS `undefined` -> null (routes/42配送异常.js
        // `cardTypeList.map(item => order[item])`).
        JsType::OptJson => format!(
            "({}).iter().copied().map(|{param}| {body}.unwrap_or(serde_json::Value::Null)).collect::<Vec<serde_json::Value>>()",
            recv_code,
            param = ctx.rust_name(&param),
            body = body_code
        ),
        _ => format!(
            "({}).iter().copied().map(|{param}| {body}).collect::<Vec<serde_json::Value>>()",
            recv_code,
            param = ctx.rust_name(&param),
            body = body_code
        ),
    };
    let out_ty = match mapped.ty {
        JsType::Str | JsType::OptStr => JsType::VecStr,
        JsType::Num => JsType::NumArr,
        _ => JsType::JsonVec,
    };
    Ok(JsValue::new(out_code, out_ty))
}

fn map_recv_optlist(
    recv: &JsValue,
    method: &str,
    ctx: &RouteCtx,
    scope: &Scope,
    param: String,
    map_body: impl Fn(&mut Scope) -> Result<JsValue, TranslateError>,
) -> Result<JsValue, TranslateError> {
    let (src_root, path) = recv.elem_chain.clone().expect("checked above");
    let mut map_scope = scope.clone();
    map_scope.push();
    map_scope.declare(
        &param,
        VarKind::ClosureElemRef {
            root: src_root.clone(),
            path: path.clone(),
        },
    );
    let mapped = map_body(&mut map_scope)?;
    // `Option<Vec<T>>` iterates as `&T`; `[T!]!` is a bare `Vec<T>`.
    let iter = if recv.non_null_list {
        format!("{}.iter()", recv.code)
    } else {
        format!("{}.as_deref().unwrap_or(&[]).iter()", recv.code)
    };
    // The collected element type follows the mapped leaf. A nullable
    // string leaf stays `Option<String>` — `map` must not invent a
    // value JS does not have. Anything else (a struct/JSON leaf) is not
    // a corpus shape here; reject rather than guess.
    let (body, elem_ty) = match mapped.ty {
        JsType::Str => (mapped.code.clone(), "String"),
        JsType::OptStr => (mapped.code.clone(), "Option<String>"),
        JsType::Num => (mapped.code.clone(), "i64"),
        JsType::OptNum => (mapped.code.clone(), "Option<i64>"),
        // flatMap whose body yields a LIST OF THE SAME STRUCT
        // (`acc.concat(item.attr_list || [])`, routes/81.js): the
        // flattened result keeps the element struct, which is exactly
        // what JS `reduce` into a concatenated accumulator produces —
        // `flatMap` is the one-step equivalent.
        JsType::OptList if method == "flatMap" && mapped.elem_chain.is_some() => {
            let iter_body = if mapped.non_null_list {
                format!("{}.into_iter()", mapped.code)
            } else {
                format!("{}.unwrap_or_default().into_iter()", mapped.code)
            };
            let out_code = format!(
                "{iter}.flat_map(|{param}| {iter_body}).collect::<Vec<_>>()",
                iter = iter,
                param = ctx.rust_name(&param),
                iter_body = iter_body
            );
            return Ok(JsValue::new(out_code, JsType::OptList)
                .with_elem_chain(src_root.clone(), path.clone())
                .with_non_null_list());
        }
        // N37 (routes/13过收费成功 `order_push_ai_result_values.map(r =>
        // r?.crm_req_code)`): the schema field is itself `[String!]`, so the
        // mapped element is a NULLABLE STRING LIST. JS `join(",")` over
        // nested arrays flattens each element through its own join
        // (`[["a","b"],["c"]].join(",") === "a,b,c"`), so collapse each row
        // to its comma-joined codes (missing -> ""). Rows that JS keeps as
        // an empty ARRAY (truthy) fold to "" and drop at the downstream
        // `filter(r => r)` — the standing empty-collection approximation this
        // translator applies to list joins.
        JsType::OptStrArr => (
            format!("{}.unwrap_or_default().join(\",\")", mapped.code),
            "String",
        ),
        other => {
            return Err(TranslateError::unsupported(
                "struct_list_map_leaf",
                format!("mapped element type {}", other.name()),
            ));
        }
    };
    let out_code = format!(
        "{iter}.map(|{param}| {body}).collect::<Vec<{elem_ty}>>()",
        iter = iter,
        param = ctx.rust_name(&param),
        body = body,
        elem_ty = elem_ty
    );
    // The collected element type must be declared faithfully — a
    // `Vec<Option<String>>` is NOT a `Vec<serde_json::Value>`.
    let out_ty = match elem_ty {
        "String" => JsType::VecStr,
        "i64" => JsType::NumArr,
        "Option<i64>" => JsType::Any,
        _ => JsType::VecOptStr,
    };
    Ok(JsValue::new(out_code, out_ty))
}
