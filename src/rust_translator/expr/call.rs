//! Nested-call plumbing (arrow body / emit_nested_call / capture args /
//! free-var lowering, pair-split and host-cb emit, call mapping, the
//! fallible-call wrapper) and the main translate_call dispatcher.
//! Pure move from expr.rs in two slices; fallible_call is consumed by
//! stmt.rs so it needs pub(crate) beyond its old pub(super).
use super::*;

/// Translate an arrow function's EXPRESSION body with no parameter bound
/// (the thunk combinators' callbacks take no captured locals beyond the
/// enclosing scope).
pub(super) fn translate_arrow_expression_body(
    body: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<String, TranslateError> {
    let v = translate_expr(body, ctx, scope)?;
    Ok(v.code)
}

pub(super) fn emit_nested_call(
    call: &CallExpression<'_>,
    binding: &crate::rust_translator::env::NestedBinding,
    ctx: &RouteCtx,
    scope: &Scope,
    full_expr: &Expression<'_>,
) -> Result<String, TranslateError> {
    let (mut arg_dyn, fn_ref) = marshal_fn_args(call, ctx, scope, full_expr)?;
    if let Some(fn_name) = fn_ref {
        return Err(TranslateError::unsupported(
            "fn_reference_arg",
            format!("fn `{}` passed as arg to a nested fn", fn_name),
        ));
    }
    // Pad omitted JS params (JS undefined === JSON null).
    while arg_dyn.len() < binding.js_arity {
        arg_dyn.push("serde_json::Value::Null".to_string());
    }
    arg_dyn.truncate(binding.js_arity);
    // Append captured free vars (read from the enclosing locals). The marshalling
    // shape was fixed at the definition site, so a local whose VarKind differs
    // (e.g. an `Option<String>` route param captured where the nested fn reads
    // it as a plain string) still converts correctly.
    for (i, fv) in binding.free.iter().enumerate() {
        let kind = binding
            .free_kinds
            .get(i)
            .copied()
            .unwrap_or(crate::rust_translator::env::FreeKind::FALLBACK);
        arg_dyn.push(free_var_to_value(fv, kind, ctx, scope));
    }
    // N23g: a SELF-RECURSIVE call (the callee is the fn whose body is being
    // translated) must box its future — bare `async fn` self-`.await` is
    // E0733 (routes/91 removeEmpty). The `.await` itself is appended by the
    // caller (`fallible_call`).
    if ctx.current_nested_fn.borrow().as_deref() == Some(binding.rust_name.as_str()) {
        return Ok(format!(
            "Box::pin({}(host, vec![{}]))",
            binding.rust_name,
            arg_dyn.join(", ")
        ));
    }
    Ok(format!(
        "{}(host, vec![{}])",
        binding.rust_name,
        arg_dyn.join(", ")
    ))
}

/// Batch3 write-through: the call-site block for a callee whose returns carry
/// its mutated Json params — `[ret, wb0, wb1, ..]` (array position 0 is the
/// JS return value, then one slot per write-back param in list order). The
/// block unwraps the array and assigns each slot back into the caller's
/// binding, then yields `__wb[0]` as the expression value.
///
/// `fallible` is the already-`fallible_call`-wrapped invocation (`.await?` or
/// the try-label match), so error propagation keeps its exact shape inside
/// the block. Rust evaluates an assignment's RHS before the LHS place, so
/// the block is safe even when the LHS root IS the write-back target
/// (`orderData["业务场景ID"] = selectSceneStatus(orderData, ..)` — the
/// block finishes mutating `order_data` before the outer slot write borrows
/// it).
///
/// Per-param write-back forms:
/// - identifier argument bound as `JsonValue`/`Extra`: `x = __wb[i].clone();`
/// - member-chain argument with a JSON-mutable root: a NULL-guarded slot
///   write `if !__wb[i].is_null() { root[..] = __wb[i].clone(); }` — a null
///   write-back means the callee never reached the mutation (a `?.` chain
///   short-circuited or an early return), and JS wrote nothing there;
/// - anything else (spread, call, non-JSON kind): the slot is DROPPED — the
///   array unwrap below still keeps the JS return value faithful.
pub(crate) fn writeback_call_block(
    fallible: String,
    call: &CallExpression<'_>,
    writeback_params: &[usize],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    writeback_call_block_with_captures(fallible, call, writeback_params, &[], ctx, scope)
}

/// N48-2c: the capture-aware wrapper — `writeback_captures` are the callee's
/// free-var JS names whose contents it mutated (see `nested_writeback_
/// captures`). Their `__wb` slots ride AFTER the param write-backs
/// (`[ret, wb_params.., wb_captures..]` — the definition-site emission
/// order), and each slot assigns back into the CALLER's same-named binding
/// (JS reference semantics: the caller sees the mutation through the
/// capture chain).
pub(crate) fn writeback_call_block_with_captures(
    fallible: String,
    call: &CallExpression<'_>,
    writeback_params: &[usize],
    writeback_captures: &[String],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let mut stmts: Vec<String> = Vec::new();
    // N48-2c: the JS names whose loads end up in `stmts` — the wb_tail
    // variant strips them, and the try-finally capture path must prove no
    // enclosing finalizer reads any of them before doing so.
    let mut load_names: Vec<String> = Vec::new();
    // N48-2c dead-slot suppression: the install-time scan recorded every
    // slot whose target binding is dead after this call (the caller's own
    // body never reads it again — JS cannot observe the mutation). Drop
    // those loads: the assignment would be unused, and the scan already
    // skipped their `mut` mark off the SAME set.
    let dead: std::collections::HashSet<(String, u32)> = ctx.wb_dead_slots.borrow().clone();
    let is_dead = |name: &str| dead.contains(&(name.to_string(), call.span.start));
    for (slot, pi) in writeback_params.iter().enumerate() {
        let idx = slot + 1;
        let Some(arg_expr) = call.arguments.get(*pi).and_then(|a| a.as_expression()) else {
            continue;
        };
        if let Expression::Identifier(id) = arg_expr {
            if is_dead(id.name.as_str()) {
                continue;
            }
            match scope.lookup(id.name.as_str()) {
                Some(VarKind::JsonValue) | Some(VarKind::Extra) => {
                    stmts.push(format!(
                        "{} = __wb[{idx}].clone();",
                        ctx.rust_name(id.name.as_str())
                    ));
                    load_names.push(id.name.to_string());
                    continue;
                }
                // N48-2b: a `Vec<String>` binding round-trips the write-back
                // through from_value — the helper's Value copy carries the
                // mutations (man_set_status's verifyScene splices its
                // orderList copy; the caller's subsequent length check reads
                // the spliced list, per JS reference semantics). The helper
                // returns exactly that binding's own JSON form, so the
                // round-trip cannot fail in practice.
                Some(VarKind::VecStr) => {
                    stmts.push(format!(
                        "{} = serde_json::from_value(__wb[{idx}].clone()).unwrap_or_default();",
                        ctx.rust_name(id.name.as_str())
                    ));
                    load_names.push(id.name.to_string());
                    continue;
                }
                _ => {}
            }
        }
        if let Some((root, links)) = writeback_chain_links(arg_expr) {
            if is_dead(&root) {
                continue;
            }
            if let Some(target) = writeback_slot_target(&root, &links, ctx, scope) {
                stmts.push(format!(
                    "if !__wb[{idx}].is_null() {{ {target} = __wb[{idx}].clone(); }}"
                ));
                load_names.push(root.clone());
            }
        }
    }
    for (ci, cap_js) in writeback_captures.iter().enumerate() {
        // The caller's binding for the capture name — must be a JSON slot
        // (a capture mutated through members arrives as a Value copy;
        // anything else has no faithful write-back target and the slot is
        // dropped, the array's return value staying faithful).
        if is_dead(cap_js) {
            continue;
        }
        match scope.lookup(cap_js.as_str()) {
            Some(VarKind::JsonValue) | Some(VarKind::Extra) => {
                let idx = 1 + writeback_params.len() + ci;
                stmts.push(format!(
                    "{} = __wb[{idx}].clone();",
                    ctx.rust_name(cap_js.as_str())
                ));
                load_names.push(cap_js.clone());
            }
            _ => {}
        }
    }
    let tail_block = if stmts.is_empty() {
        None
    } else {
        // N47 表现二：函数级 return 尾位置的调用——写回装载的值其后没有
        // 任何路径可读（return 终止函数），附带剥除装载、只取 `__wb[0]`
        // 的变体；`translate_return_stmt` 在确认函数级 return 后换用。
        // 嵌套在实参里的内层调用块不受影响（它们的装载是否可剥由各自的
        // 返回位置决定，本变体只覆盖本块自身的装载）。
        Some(format!("{{ let __wb = {fallible}; __wb[0].clone() }}"))
    };
    let mut block = format!("{{ let __wb = {fallible}; ");
    for s in &stmts {
        block.push_str(s);
        block.push(' ');
    }
    block.push_str("__wb[0].clone() }");
    let mut out = JsValue::new(block, JsType::Json);
    if let Some(tail) = tail_block {
        out = out.with_wb_tail(tail).with_wb_tail_names(load_names);
    }
    Ok(out)
}

/// A member-chain argument (`data.attr_info?.attr_list`) flattened into its
/// identifier root plus string-literal links. Numeric computed links and
/// non-member forms return None (no static slot target).
fn writeback_chain_links(e: &Expression<'_>) -> Option<(String, Vec<String>)> {
    use oxc::ast::ast::ChainElement;
    let mut links: Vec<String> = Vec::new();
    let mut cursor = e;
    loop {
        match cursor {
            Expression::ChainExpression(c) => match &c.expression {
                ChainElement::StaticMemberExpression(m) => {
                    links.push(m.property.name.to_string());
                    cursor = &m.object;
                }
                ChainElement::ComputedMemberExpression(m) => {
                    let Expression::StringLiteral(s) = &m.expression else {
                        return None;
                    };
                    links.push(s.value.to_string());
                    cursor = &m.object;
                }
                _ => return None,
            },
            Expression::StaticMemberExpression(m) => {
                links.push(m.property.name.to_string());
                cursor = &m.object;
            }
            Expression::ComputedMemberExpression(m) => {
                let Expression::StringLiteral(s) = &m.expression else {
                    return None;
                };
                links.push(s.value.to_string());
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

/// The Rust slot-write target for a flattened chain: the root must be a
/// JSON-mutable local (`IndexMut` works on owned `Value` and on borrowed
/// card refs alike — same rule as the member-assign path), and at least one
/// link must survive. Emits `root[&("a")][&("b")]`.
fn writeback_slot_target(
    root: &str,
    links: &[String],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Option<String> {
    if links.is_empty() {
        return None;
    }
    if !matches!(
        scope.lookup(root),
        Some(VarKind::JsonValue)
            | Some(VarKind::Extra)
            | Some(VarKind::CardJson)
            | Some(VarKind::CardJsonOwned)
    ) {
        return None;
    }
    let path = links
        .iter()
        .map(|k| format!("[&({})]", rust_string_lit(k)))
        .collect::<String>();
    Some(format!("{}{path}", ctx.rust_name(root)))
}

/// Batch 10 (cross-fn captures): append the capturing helper's entry-scope
/// captures (with the CALLEE's marshalling kinds from `ctx.helper_captures`)
/// to the marshalled args. Only the same-tier direct-call path uses this:
/// the helper's Rust body receives captures as trailing args, and its own
/// file always emits both the body and this call site, so the argument list
/// is closed here. Helpers reached by name through the generated dispatcher
/// carry no capture tail — which is why the tier pass demotes capturing
/// helpers whose file is not in the Rust tier (see the Batch 10 guard).
pub(super) fn append_capture_args(
    arg_dyn: &mut Vec<String>,
    unique_name: &str,
    ctx: &RouteCtx,
    scope: &Scope,
) {
    if let Some(caps) = ctx.helper_captures.get(unique_name) {
        for (n, k) in caps {
            // A captured `[template_builder]` instance is stateless and every
            // method it exposes is inlined at the CALL SITE — the callee never
            // reads the value, it only receives it so the JS signature stays
            // intact. Pass null instead of naming a local that has no Rust
            // binding.
            if ctx.template_vars.borrow().contains_key(n.as_str()) {
                arg_dyn.push("serde_json::Value::Null".to_string());
                continue;
            }
            arg_dyn.push(free_var_to_value(n, *k, ctx, scope));
        }
    }
}

/// Convert an enclosing local into the `serde_json::Value` a hoisted nested fn
/// expects for one captured free variable. `kind` is the shape the hoisted fn
/// binds it as; the local's own VarKind decides how to reach that shape.
pub(super) fn free_var_to_value(
    name: &str,
    kind: crate::rust_translator::env::FreeKind,
    ctx: &RouteCtx,
    scope: &Scope,
) -> String {
    use crate::rust_translator::env::FreeKind;
    let id = ctx.rust_name(name);
    let local = scope.lookup(name);
    // `?`-chained locals hold `Option<T>`; member leaves may hold Option too.
    let opt_scalar = matches!(
        local,
        Some(VarKind::OptStr)
            | Some(VarKind::OptNum)
            | Some(VarKind::OptStrArr)
            | Some(VarKind::JsonLeaf { .. })
    );
    // JSON-native locals: already a `serde_json::Value` (or Option of one).
    let is_json = matches!(
        local,
        Some(VarKind::JsonValue)
            | Some(VarKind::CardJson)
            | Some(VarKind::CardJsonOwned)
            | Some(VarKind::Extra)
            | Some(VarKind::JsonVec)
            | Some(VarKind::Opaque)
    );
    // A projection STRUCT (`order: types::RouteNN`): never a Value directly,
    // always serialized through serde_json. Every `VarKind` that names a
    // projection path is either the root struct itself or a value reached
    // through one, so the same serialization applies. `JsonTextLocal` already
    // holds JSON text — it is re-parsed, so the callee sees the value
    // (a bare string would reach it as the raw JSON source).
    let is_struct = matches!(
        local,
        Some(VarKind::Projection { .. })
            | Some(VarKind::ProjectionAlias { .. })
            | Some(VarKind::OptStructList { .. })
            | Some(VarKind::StructElemOwned { .. })
            | Some(VarKind::ClosureElemRef { .. })
            | Some(VarKind::JsonTextLocal)
    );
    // A plain `&str`-typed local (the route `code` param, or a helper's Str).
    let is_borrowed_str = local.is_none() && !is_json;

    let json_of =
        |id: &str| format!("serde_json::to_value(&{id}).unwrap_or(serde_json::Value::Null)");

    if let Some(VarKind::Operator { bound, .. }) = local {
        // N26: an Operator capture — `const operator = getOperatorFromExtra(extra)`
        // expands into one local per configured binding; a monolithic
        // `operator` local never exists, so a plain `to_value(&id)` below
        // would reference an undeclared name (退费审核流程 saveRefundAuditRecord).
        // Rebuild the JSON object from the bound locals; a part that was
        // skipped (its member is never read in the file) serializes as Null.
        let part = |suf: &str| {
            if bound.iter().any(|b| b.as_str() == suf) {
                rust_ident(&format!("{id}_{suf}"))
            } else {
                "serde_json::Value::Null".to_string()
            }
        };
        return format!(
            "serde_json::json!({{ \"account\": {a}, \"name\": {n}, \"from\": {f} }})",
            a = part("account"),
            n = part("name"),
            f = part("from"),
        );
    }

    match kind {
        FreeKind::Json => {
            // B5d pass 8: a Copy scalar local (`let MAX_STOCK: i64`) serializes
            // by value directly — `to_value(&id)` is needless_borrow on the
            // generated output (logistics_reserve MAX_STOCK / MAX_TRY_NUM).
            // Non-Copy locals keep the borrow shape (a move could break later
            // uses of the binding).
            if matches!(
                local,
                Some(VarKind::Num) | Some(VarKind::Float) | Some(VarKind::Bool)
            ) {
                format!("serde_json::Value::from({id})")
            }
            // A `Vec<serde_json::Value>` local is NOT a Value — wrap it
            // (`examineRules` captured by user_control's hoisted helper).
            else if matches!(local, Some(VarKind::JsonVec)) {
                format!("serde_json::Value::Array({id}.clone())")
            } else if is_struct || opt_scalar || matches!(local, Some(VarKind::JsonLeaf { .. })) {
                json_of(&id)
            } else if is_json {
                format!("{id}.clone()")
            } else if matches!(local, Some(VarKind::Str)) || is_borrowed_str {
                // `code` is `&str` in the generated handler signature but
                // `String` inside helpers — `.to_string()` covers both.
                format!("serde_json::Value::String({id}.to_string())")
            } else {
                json_of(&id)
            }
        }
        FreeKind::Num => match local {
            Some(VarKind::Num) => format!("serde_json::Value::from({id})"),
            Some(VarKind::Float) => format!("serde_json::Value::from({id})"),
            Some(VarKind::Bool) => {
                format!("serde_json::Value::from(if {id} {{ 1 }} else {{ 0 }})")
            }
            Some(VarKind::Str) => {
                format!("serde_json::Value::from({id}.trim().parse::<i64>().unwrap_or(0))")
            }
            Some(VarKind::JsonValue)
            | Some(VarKind::CardJson)
            | Some(VarKind::CardJsonOwned)
            | Some(VarKind::Extra) => format!(
                "serde_json::Value::from({id}.as_i64().or_else(|| {id}.as_str().and_then(|s| s.trim().parse().ok())).unwrap_or(0))"
            ),
            // `Option<i64>` / `Option<String>` numeric reads — `.unwrap_or(0)`
            // keeps the shape a plain integer (JS `undefined` → 0 here, the
            // same coercion this shape already applied to `Option<f64>`).
            Some(VarKind::OptNum) => format!("serde_json::Value::from({id}.unwrap_or(0))"),
            Some(VarKind::OptStr) => format!(
                "serde_json::Value::from({id}.as_deref().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0))"
            ),
            _ => format!(
                "serde_json::Value::from(serde_json::to_value(&{id}).ok().and_then(|v| v.as_i64()).unwrap_or(0))"
            ),
        },
        FreeKind::Str => {
            if is_struct {
                // A projection struct read as a string inside the nested fn
                // (`${order}`) — JS renders "[object Object]"; keep the JSON
                // text so at least the value round-trips observably.
                format!(
                    "serde_json::Value::String(serde_json::to_string(&{id}).unwrap_or_default())"
                )
            } else if matches!(local, Some(VarKind::OptNum)) {
                // N21: an OPTIONAL NUMBER capture stringified
                // (`statusId` into updateChargeComplete, routes/整单作废)
                // — JS String(undefined number slot) renders "0" for the
                // absent case via the same fallback the OptNum shape uses.
                format!("serde_json::Value::String({id}.unwrap_or(0).to_string())")
            } else if opt_scalar || matches!(local, Some(VarKind::JsonLeaf { .. })) {
                format!("serde_json::Value::String({id}.clone().unwrap_or_default())")
            } else if is_json {
                format!(
                    "serde_json::Value::String({id}.as_str().map(|s| s.to_string()).unwrap_or_default())"
                )
            } else if matches!(local, Some(VarKind::OptStrArr)) {
                // JS stringifies an array as its `join(",")`.
                format!(
                    "serde_json::Value::String({id}.as_ref().map(|v| v.join(\",\")).unwrap_or_default())"
                )
            } else if matches!(local, Some(VarKind::Num) | Some(VarKind::Float)) {
                format!("serde_json::Value::String({id}.to_string())")
            } else if matches!(local, Some(VarKind::Bool)) {
                format!(
                    "serde_json::Value::String(if {id} {{ \"true\" }} else {{ \"false\" }}.to_string())"
                )
            } else {
                // `&str` local (route `code`) or an untyped name: the Value
                // must own its string, so clone into a String.
                format!("serde_json::Value::String({id}.to_string())")
            }
        }
    }
}

/// Table-driven call lowerings (`[host.call_mappings]`): a plain JS call
/// mapped by project config onto a sync Host method or a generated helper.
/// Returns `None` when the name has no mapping — the caller falls through to
/// the hand-written ladder and the helper dispatch.
///
/// `host` kind: argument kinds come from the Host fn's `native_functions`
/// entry, marshalled exactly like an awaited call (minus the `.await` — sync
/// Host fns are infallible). `Unit` ret emits a statement block.
/// `helper` kind: every argument is coerced to `&str`.
pub(super) fn translate_call_mapping(
    name: &str,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<JsValue>, TranslateError> {
    let Some(m) = crate::host_table::call_mapping(name) else {
        return Ok(None);
    };
    // X11: external contract — the table row (host method or declared
    // helper) IS the Rust name / asyncness / signature.
    crate::rule_hits::hit("X11");
    let ret = parse_js_type(&m.ret).ok_or_else(|| {
        TranslateError::unsupported(
            "call_mapping_ret",
            format!("{name}: unknown ret type `{}`", m.ret),
        )
    })?;
    use crate::host_table::CallKind;
    match m.kind {
        CallKind::Host => {
            let Some(f) = crate::host_table::host_fn(&m.target) else {
                return Err(TranslateError::unsupported(
                    "call_mapping_host_fn",
                    format!(
                        "{name}: host method `{}` is not in [host.native_functions]",
                        m.target
                    ),
                ));
            };
            // Per-mapping arg kinds override the host fn's own entry
            // (e.g. a JSON-literal argument where the trait takes `&str`).
            let arg_kinds: Vec<crate::host_table::Arg> = if m.args.is_empty() {
                f.args.to_vec()
            } else {
                m.args
                    .iter()
                    .map(|a| crate::host_table::parse_arg(a))
                    .collect()
            };
            let spec = HostCall {
                method: f.rust,
                args: arg_kinds.iter().map(|a| arg_marshal(*a)).collect(),
                // Sync call-mapping paths carry no sig-derived Option params
                // (the KB fn has no sig); the awaited path owns that plumbing.
                param_opt: Vec::new(),
                ret: ret.clone(),
                from: f.src,
            };
            let args = marshal_host_args(&spec, call, ctx, scope)?;
            // `host_layer_call` honours the fn's `layer`: a `jsrt` builtin
            // reached through a call mapping (`getTimeWithFormat` →
            // `format_date_ms`) must not turn back into a trait method.
            let code = if ret == JsType::Unit {
                format!("{{ {}; }}", layer_call(f.rust, &args))
            } else {
                layer_call(f.rust, &args)
            };
            Ok(Some(JsValue::new(code, ret)))
        }
        CallKind::Jsrt => {
            // `target` is a `layer = "jsrt"` rust_name; the call lowers to the
            // bridge path, never to a trait method. The mapping's own `ret`
            // wins over the entry's (see `CallKind::Jsrt`): the JS wrapper
            // may build a string on top of a numeric primitive.
            let Some(f) = crate::host_table::host_fn(&m.target) else {
                return Err(TranslateError::unsupported(
                    "call_mapping_host_fn",
                    format!(
                        "{name}: jsrt `{}` is not in [host.native_functions]",
                        m.target
                    ),
                ));
            };
            if f.layer != crate::host_table::Layer::Jsrt {
                return Err(TranslateError::unsupported(
                    "call_mapping_jsrt_layer",
                    format!(
                        "{name}: `{}` is not layer = \"jsrt\" (call mapping kind = jsrt)",
                        m.target
                    ),
                ));
            }
            let spec = HostCall {
                method: f.rust,
                args: if m.args.is_empty() {
                    f.args.iter().map(|a| arg_marshal(*a)).collect()
                } else {
                    m.args
                        .iter()
                        .map(|a| arg_marshal(crate::host_table::parse_arg(a)))
                        .collect()
                },
                param_opt: Vec::new(),
                ret: ret.clone(),
                from: f.src,
            };
            let args = marshal_host_args(&spec, call, ctx, scope)?;
            let code = if ret == JsType::Unit {
                format!("{{ {}; }}", layer_call(f.rust, &args))
            } else {
                layer_call(f.rust, &args)
            };
            Ok(Some(JsValue::new(code, ret)))
        }
        CallKind::Lib => {
            // Corpus-owned fn: a `layer = "lib"` native row. Convention: the
            // fn takes `host: &dyn Host` first, then the declared arguments.
            // B7: the final prefix (`js::<mod>::` vs `fallback::`) is fixed
            // up at write time by `switch_lib_emit` — emit the neutral
            // `lib_emit::` marker here.
            // P0-4a: the target's sig param Option-ness comes from the
            // installed host table — an `Option<&serde_json::Value>` lib
            // param (filterParams `obj`) marshals its `&Value` reference
            // inside `Some(..)` (see marshal_host_args' wrap).
            let param_opt = crate::host_table::host_fn(&m.target)
                .map(|f| f.param_opt.to_vec())
                .unwrap_or_default();
            let spec = HostCall {
                method: m.target.as_str(),
                args: m
                    .args
                    .iter()
                    .map(|a| arg_marshal(crate::host_table::parse_arg(a)))
                    .collect(),
                param_opt,
                ret: ret.clone(),
                from: "corpus_lib",
            };
            let args = marshal_host_args(&spec, call, ctx, scope)?;
            let call_code = if args.is_empty() {
                format!("lib_emit::{}(host)", m.target)
            } else {
                format!(
                    "lib_emit::{}(host, {})",
                    m.target,
                    args.iter()
                        .map(|a| unwrap_outer_parens(a))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let code = if ret == JsType::Unit {
                format!("{{ {call_code}; }}")
            } else {
                call_code
            };
            Ok(Some(JsValue::new(code, ret)))
        }
        CallKind::Helper => {
            let mut parts = Vec::with_capacity(call.arguments.len());
            for (i, a) in call.arguments.iter().enumerate() {
                let Some(expr) = a.as_expression() else {
                    return Err(TranslateError::unsupported(
                        "call_mapping_arg_form",
                        format!("{} arg {}", m.target, i),
                    ));
                };
                let v = translate_expr(expr, ctx, scope)?;
                let s = v.coerce_str().ok_or_else(|| {
                    TranslateError::unsupported(
                        "call_mapping_arg_type",
                        format!("{} arg {}: {}", m.target, i, v.ty.name()),
                    )
                })?;
                // &str parameter slot: a postfix chain borrows BARE; a
                // binary / cast / block keeps exactly one layer.
                parts.push(format!(
                    "&{}",
                    crate::rust_translator::expr::method_recv(&s)
                ));
            }
            Ok(Some(JsValue::new(
                format!("{}({})", m.target, parts.join(", ")),
                ret,
            )))
        }
        CallKind::JsonStringify => {
            // `JSON.stringify(x)` — one argument, serialized to a JSON string.
            // Reference-typed values borrow directly; a `coerce_str` result may
            // already be an owned `String`, so only wrap when it is not.
            let arg = expect_one_arg(call, ctx, scope)?;
            let s = match arg.ty {
                JsType::Json
                | JsType::Str
                | JsType::OptStr
                | JsType::Num
                | JsType::OptNum
                | JsType::Bool
                | JsType::Any
                | JsType::OptList => format!("&{}", arg.code),
                _ => {
                    let s = arg.coerce_str().unwrap_or_else(|| arg.code.clone());
                    if s.starts_with('&') {
                        s
                    } else {
                        format!("&({})", s)
                    }
                }
            };
            Ok(Some(JsValue::new(
                format!("serde_json::to_string({s}).unwrap_or_default()"),
                ret,
            )))
        }
        CallKind::ObjToScript => {
            // `${objectToScript(obj)}` — GraphQL input literal (bare keys).
            // `object_to_script(&Value)` accepts the Value-shaped local the
            // interpolation carries; a non-object renders an empty literal,
            // same as the handwritten version's `as_object` miss. A
            // BORROWED root (`&Value` — CardJson loop var, `&Value` lib
            // param) passes BARE — `&({..})` re-borrowed the reference
            // (clippy needless_borrow).
            let arg = expect_one_arg(call, ctx, scope)?;
            let recv = if arg.ty == JsType::Json {
                arg.code.clone()
            } else {
                arg.to_json_value()
            };
            let recv = if arg.borrowed_str && arg.ty == JsType::Json {
                recv
            } else {
                format!("&({recv})")
            };
            Ok(Some(JsValue::new(
                format!("js2rust_bridge::host_bridge::object_to_script({recv})",),
                ret,
            )))
        }
        CallKind::ObjArrayToScript => {
            // `${objectArrayToScript(objs)}` — same literal over an array;
            // the argument may be a `Vec<Value>` local, so render to a Value
            // first when it is not already one. A BORROWED root passes BARE
            // (see ObjToScript).
            let arg = expect_one_arg(call, ctx, scope)?;
            let recv = if arg.ty == JsType::Json {
                arg.code.clone()
            } else {
                arg.to_json_value()
            };
            let recv = if arg.borrowed_str && arg.ty == JsType::Json {
                recv
            } else {
                format!("&({recv})")
            };
            Ok(Some(JsValue::new(
                format!("js2rust_bridge::host_bridge::object_array_to_script({recv})",),
                ret,
            )))
        }
        CallKind::JsonIsEmptyObject => {
            // A JsonLeaf local's Option<String> extraction is None when the
            // JSON value is an OBJECT — the object identity lives in the
            // recorded keep chain, so test the kept Value instead.
            let arg = expect_one_arg(call, ctx, scope)?;
            if arg.ty == JsType::OptStr {
                if let Some(raw) = call.arguments.first().and_then(|a| a.as_expression()) {
                    if let Some(keep) = json_leaf_keep_of_arg(raw, scope) {
                        // keep: Option<&Value> (bare local) or Option<Value>
                        // (extended chain) — both map through the same closure.
                        // Missing/absent -> empty (JS isEmptyObject(null) is
                        // true).
                        return Ok(Some(JsValue::new(
                            format!(
                                "({keep}).map(|v| v.is_null() || \
                                 v.as_object().is_some_and(|m| m.is_empty()))\
                                 .unwrap_or(true)"
                            ),
                            ret,
                        )));
                    }
                }
            }
            Ok(Some(JsValue::new(
                format!(
                    "({code}.is_null() || \
                     {code}.as_object().is_some_and(|m| m.is_empty()))",
                    code = arg.code
                ),
                ret,
            )))
        }
        CallKind::CaseInsensitiveIncludes => {
            // `(arr || []).some(a => a.toUpperCase() === target.toUpperCase())`
            // — two arguments: the string array and the target string.
            let arr = arg_expr(&call.arguments, 0, ctx, scope)?;
            let target = arg_expr(&call.arguments, 1, ctx, scope)?;
            let target_s = target.coerce_str().ok_or_else(|| {
                TranslateError::unsupported(
                    "call_mapping_arg_type",
                    format!("{} arg 1: {}", m.target, target.ty.name()),
                )
            })?;
            Ok(Some(JsValue::new(
                format!(
                    "({}).iter().any(|a| a.eq_ignore_ascii_case({}))",
                    // A static string-array literal is a borrowed `&[&str]` —
                    // strip the leading `&` (method call auto-refs to the
                    // slice); `(&[..]).iter()` re-borrowed a reference
                    // (clippy needless_borrow).
                    crate::rust_translator::expr::strip_slice_amp(&arr.code),
                    target_s
                ),
                ret,
            )))
        }
        CallKind::HostCbRef => Ok(Some(emit_host_cb_ref(m, call, ctx, scope)?)),
        CallKind::PairSplit => Ok(Some(emit_pair_split(m, call, ctx, scope, ret)?)),
    }
}

/// Emit a `pair_split` call: a Host method returning a two-part object. The
/// var-decl handler splits the result into the configured locals; in
/// expression position (rare) the object itself is the value.
///
/// The first argument is JSON **text** (a literal, the mapping's
/// `literal_const`, or a local bound from one); the remaining arguments are
/// JSON values, so an opaque (`Any`) value is serialized first.
pub(super) fn emit_pair_split(
    m: &crate::host_table::CallMapping,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    ret: JsType,
) -> Result<JsValue, TranslateError> {
    let Some(f) = crate::host_table::host_fn(&m.target) else {
        return Err(TranslateError::unsupported(
            "call_mapping_host_fn",
            format!(
                "{}: host method `{}` is not in [host.native_functions]",
                m.js, m.target
            ),
        ));
    };
    let mut args = Vec::with_capacity(call.arguments.len());
    for (i, a) in call.arguments.iter().enumerate() {
        let Some(expr) = a.as_expression() else {
            return Err(TranslateError::unsupported(
                "pair_split_arg_form",
                format!("{} arg {}", m.js, i),
            ));
        };
        if i == 0 {
            args.push(pair_split_literal(m, expr, ctx, scope)?);
        } else {
            let v = translate_expr(expr, ctx, scope)?;
            args.push(match v.ty {
                JsType::Any => format!(
                    "&serde_json::to_string(&{}).unwrap_or_else(|_| \"{{}}\".to_string())",
                    v.code
                ),
                _ => v.coerce_str().unwrap_or_else(|| format!("&{}", v.code)),
            });
        }
    }
    Ok(JsValue::new(layer_call(f.rust, &args), ret))
}

/// The first argument of a `pair_split` call: JSON text as a `&str`
/// expression. A literal serializes at translation time; the mapping's
/// `literal_const` resolves either to the local already bound from it or to
/// the module-level constant collected into the route context.
pub(super) fn pair_split_literal(
    m: &crate::host_table::CallMapping,
    expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<String, TranslateError> {
    if let Expression::Identifier(id) = expr {
        if !m.literal_const.is_empty() && id.name.as_str() == m.literal_const {
            if let Some(VarKind::JsonTextLocal) = scope.lookup(id.name.as_str()) {
                return Ok(ctx.rust_name(id.name.as_str()));
            }
            if let Some(json) = &ctx.literal_const_text {
                // A JSON-text literal is `&str` — BARE (a leading `&`
                // re-borrows a reference: clippy needless_borrow).
                return Ok(rust_string_lit(json));
            }
            return Err(TranslateError::unsupported(
                "pair_split_literal",
                format!(
                    "{}: no module-level `{}` literal found",
                    m.js, m.literal_const
                ),
            ));
        }
        return json_literal_runtime(expr, ctx, scope);
    }
    match static_json_literal(expr, ctx) {
        // A JSON-text literal is `&str` — BARE (see above).
        Ok(s) => Ok(rust_string_lit(&s)),
        Err(_) => json_literal_runtime(expr, ctx, scope),
    }
}

/// Emit a `host_cb_ref` call: an async Host method whose first argument is a
/// callback fn reference. The callback cannot cross tiers as a value, so the
/// JS source's by-reference pass becomes the fn's `unique_name` string and the
/// Host invokes that named fn (the `run_fn_dyn` contract). Remaining arguments
/// marshal to JSON values exactly like an awaited call.
///
/// Shared by both call positions: the plain ladder (via `translate_call_mapping`)
/// and the await path, where `await cbHost(f, ...)` reaches the same emitter.
pub(super) fn emit_host_cb_ref(
    m: &crate::host_table::CallMapping,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let ret = parse_js_type(&m.ret).ok_or_else(|| {
        TranslateError::unsupported(
            "call_mapping_ret",
            format!("{}: unknown ret type `{}`", m.js, m.ret),
        )
    })?;
    let Some(f) = crate::host_table::host_fn(&m.target) else {
        return Err(TranslateError::unsupported(
            "call_mapping_host_fn",
            format!(
                "{}: host method `{}` is not in [host.native_functions]",
                m.js, m.target
            ),
        ));
    };
    let cb = match call.arguments.first().and_then(|a| a.as_expression()) {
        Some(Expression::Identifier(id))
            if scope.lookup(id.name.as_str()).is_none()
                && ctx.fn_lookup.contains_key(id.name.as_str()) =>
        {
            ctx.fn_lookup
                .get(id.name.as_str())
                .map(|i| i.unique_name.clone())
                .unwrap_or_else(|| id.name.to_string())
        }
        _ => {
            return Err(TranslateError::unsupported(
                "host_cb_ref_callback",
                format!("{}: callback is not a known fn reference", m.js),
            ));
        }
    };
    let mut arg_dyn = Vec::with_capacity(call.arguments.len().saturating_sub(1));
    for arg in call.arguments.iter().skip(1) {
        let Some(expr) = arg.as_expression() else {
            return Err(TranslateError::unsupported(
                "host_cb_ref_spread_arg",
                format!("{}: spread argument", m.js),
            ));
        };
        let v = translate_expr(expr, ctx, scope)?;
        arg_dyn.push(v.to_value_expr());
    }
    Ok(JsValue::new(
        fallible_call(
            ctx,
            format!("host.{}(\"{}\", vec![{}])", f.rust, cb, arg_dyn.join(", ")),
            CalleeErr::PlatformJson,
        ),
        ret,
    ))
}

/// Which error channel the CALLEE answers on. The caller's channel (the
/// enclosing fn) is `ctx.js_error_channel`; a mismatch needs a conversion at
/// the call site — `From<String>` / `From<JsError>` both exist in the bridge.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum CalleeErr {
    /// Host / layer call: `Result<_, String>`, and the raw error is a
    /// business string that the JS catch must see as a `{"message": ...}`
    /// JSON object (a `typeof e === "string"` guard upstream).
    PlatformJson,
    /// P5a helper / hoisted nested fn: the callee rides the SAME channel as
    /// the caller (both keyed off the emission switch), raw error passes.
    CallerChannel,
    /// A String-channel callee reached from anywhere (the by-name
    /// `run_fn_dyn` dispatcher): raw business string, converted into the
    /// caller's channel when they differ.
    RawString,
}

/// Emit a fallible async host/helper call.
///
/// Outside any try block this is the plain `{call}.await?` (a channel
/// conversion is appended first when the callee answers on another channel).
/// Inside a try block, `?` would return from the whole fn — but JS semantics
/// require the enclosing catch to intercept, so the Result is matched and the
/// error breaks to the try label instead (see `stmt::translate_try`).
pub(crate) fn fallible_call(ctx: &RouteCtx, call: String, callee: CalleeErr) -> String {
    // N12: FUTURE position (`X.push(subMain(..))` feeding `Promise.all`) —
    // the call emits the bare FUTURE; the Result surfaces at the join.
    if ctx.future_position.get() {
        return call;
    }
    // M3: a String-channel callee inside a JsError-channel fn — the plain
    // `?` converts on its own; only the try arm needs an explicit `into`
    // (there the value lands in the shell's Err slot by hand).
    let convert = callee == CalleeErr::RawString && ctx.js_error_channel.get();
    match ctx.try_labels.borrow().last().cloned() {
        None => format!("{}.await?", call),
        Some(label) => {
            let err_val = match callee {
                CalleeErr::PlatformJson => {
                    let payload = "o([(\"message\", __e.into())]).to_string()";
                    // On the JsError channel the try shell carries JsError,
                    // so the platform-error JSON text wraps into `Message`.
                    if ctx.js_error_channel.get() {
                        format!("Err(js2rust_bridge::JsError::from({payload}))")
                    } else {
                        format!("Err({payload})")
                    }
                }
                CalleeErr::CallerChannel => "Err(__e)".to_string(),
                CalleeErr::RawString => {
                    if convert {
                        "Err(js2rust_bridge::JsError::from(__e))".to_string()
                    } else {
                        "Err(__e)".to_string()
                    }
                }
            };
            format!(
                "match {}.await {{ Ok(__v) => __v, Err(__e) => break '{} {} }}",
                call, label, err_val
            )
        }
    }
}

// ============================================================================
// Calls: route constructors, host calls, string methods
// ============================================================================

pub(super) fn translate_call(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    full_expr: &Expression,
) -> Result<JsValue, TranslateError> {
    // N25: computed member call on an epoch-ms date — `date[method]()`
    // (sync.js convertTimeFormat: the method name comes from the
    // formatTokens table at runtime). Only a Num receiver has the JS-Date
    // shape, so every other computed callee keeps its existing path.
    if let Expression::ComputedMemberExpression(m) = &call.callee {
        if call.arguments.is_empty() {
            let recv = translate_expr(&m.object, ctx, scope)?;
            if matches!(recv.ty, JsType::Num) {
                let key = translate_expr(&m.expression, ctx, scope)?;
                // str_ref_arg: &str-shaped method keys pass BARE (the old
                // `&({..})` re-borrowed a reference: clippy needless_borrow);
                // an owned String keeps the borrow.
                return Ok(JsValue::new(
                    layer_call("date_component_get", &[recv.code, key.str_ref_arg()]),
                    JsType::Num,
                ));
            }
        }
    }
    // Method call? (e.g. `s.endsWith(...)`, `arr.includes(...)`)
    if let Expression::StaticMemberExpression(m) = &call.callee {
        return mc_member_call(m, call, ctx, scope);
    }

    // Plain identifier calls.
    if let Expression::Identifier(id) = &call.callee {
        return mc_identifier_call(id, call, ctx, scope, full_expr);
    }

    Err(unsupported("call_callee_form", ctx, full_expr))
}

fn mc_member_call(
    m: &StaticMemberExpression<'_>,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let method = m.property.name.to_string();

    // P1.8 — `[template_builder]` instance methods (`template.list(...)`).
    // The receiver is a module-level `const t = new TemplateFunc()`, a
    // stateless builder with no Rust value of its own; only these calls
    // mean anything, so they are intercepted off the RECEIVER NAME before
    // any receiver translation (which would otherwise produce an opaque
    // `host.global_get` read).
    if let Expression::Identifier(obj_id) = &m.object {
        if let Some(ctor) = ctx.template_vars.borrow().get(obj_id.name.as_str()) {
            let ctor = ctor.clone();
            return translate_template_method(&ctor, &method, call, ctx, scope);
        }
    }

    // `[template_builder]` `clear_method` — the callback receiver.
    // `template.clearIf(clearFunc => ...)` hands its callback a COUNTING
    // object: `clearFunc.if(cond, () => "...")` keeps the fragment and
    // bumps the count, and the builder renders nothing when the count
    // stayed 0. The object has no Rust value of its own, so its method is
    // intercepted before the receiver is translated.
    if let Expression::Identifier(obj_id) = &m.object {
        if matches!(
            scope.lookup(obj_id.name.as_str()),
            Some(VarKind::TemplateClear)
        ) {
            return translate_template_clear_if(&method, call, ctx, scope);
        }
    }

    // N11a — known GLOBAL MODULE member calls (`util.orderFail(...)`):
    // the receiver is a runtime-injected module object (like `Math`/`JSON`
    // below), not a JS local. Table-driven through `[host.call_mappings]`
    // keyed as `"<global>.<method>"`, so the module/method names stay
    // corpus data; the lookup requires the receiver NOT to be a live local
    // (a local named `util` shadows the module and keeps its own path).
    if let Expression::Identifier(obj_id) = &m.object {
        if scope.lookup(obj_id.name.as_str()).is_none() {
            let qualified = format!("{}.{}", obj_id.name, method);
            if let Some(v) = translate_call_mapping(&qualified, call, ctx, scope)? {
                return Ok(v);
            }
        }
    }

    // Math.xxx() — intercept before translating the `Math` identifier
    // (which is not in scope and would error).
    if let Expression::Identifier(obj_id) = &m.object {
        if obj_id.name.as_str() == "Math" {
            // X12: ES Math methods (the built-in semantics table).
            crate::rule_hits::hit("X12");
            return translate_math_call(&method, call, ctx, scope);
        }
    }

    // Number.parseInt / Number.parseFloat / Number.isInteger — statics on
    // the `Number` global. Like `JSON`/`Date` below, the receiver is a
    // namespace: it must be intercepted before `translate_expr` sees the
    // bare identifier and rejects it.
    if let Expression::Identifier(obj_id) = &m.object {
        if obj_id.name.as_str() == "Number" {
            crate::rule_hits::hit("X12");
            return translate_number_static(&method, call, ctx, scope);
        }
    }

    // Date.now() — static call on the Date constructor. Only `now` is
    // supported (corpus: 15 sites); instance methods (getFullYear etc.)
    // are routed by the receiver path below, and a LOCAL variable named
    // `Date` never reaches this arm (scope lookup wins earlier).
    if let Expression::Identifier(obj_id) = &m.object {
        if obj_id.name.as_str() == "Date" {
            crate::rule_hits::hit("X12");
            if method == "now" && call.arguments.is_empty() {
                return Ok(JsValue::new("host.now_ms()", JsType::Num));
            }
            return Err(TranslateError::unknown_call(
                "Date",
                format!("Date.{}", method),
            ));
        }
    }

    // JSON.parse(x) / JSON.stringify(x) — intercept before translating
    // the `JSON` identifier (which is not in scope and would error).
    if let Expression::Identifier(obj_id) = &m.object {
        if obj_id.name.as_str() == "JSON" {
            // X12: ES JSON namespace (parse/stringify).
            crate::rule_hits::hit("X12");
            let arg = expect_one_arg(call, ctx, scope)?;
            match method.as_str() {
                "stringify" => {
                    // serde_json::to_string(&arg).unwrap_or_default()
                    // Returns a String (JsType::Str). The arg can be any
                    // serializable type; always pass by reference.
                    //
                    // Dynamic-JSON chain leaf (e.g. `payPayResp.result`
                    // where the leaf is an OBJECT): the as_str()
                    // extraction yields None -> would serialize "null".
                    // The recorded keep chain holds the runtime Value —
                    // serialize that instead (matches JS
                    // JSON.stringify(obj) on the whole object).
                    if let Some(truthy_expr) = &arg.json_leaf_truthy {
                        let keep = truthy_expr
                            .strip_suffix(".unwrap_or(serde_json::Value::Null)")
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| truthy_expr.clone());
                        return Ok(JsValue::new(
                            format!("serde_json::to_string(&{}).unwrap_or_default()", keep),
                            JsType::Str,
                        ));
                    }
                    // P3-3c: a generic transport payload — serialize the
                    // parameter reference directly (P: Serialize), never a
                    // Value-domain round-trip. `arg.code` is the borrowed
                    // `&P` binding, which to_string takes as-is.
                    if arg.ty == JsType::GenSer {
                        return Ok(JsValue::new(
                            format!("serde_json::to_string({}).unwrap_or_default()", arg.code),
                            JsType::Str,
                        ));
                    }
                    // P3-3c-2 (W2): a boundary/transport-typed local
                    // (`Option<S_..>` — Option<R> from a transport site, or
                    // an S-row await result) serializes through serde
                    // directly: `Option<S>` renders as null-or-object, the
                    // same wire shape JS JSON.stringify sees. This is the
                    // debug-log consumption arm; field reads walk the
                    // BoundaryStruct chain machinery instead.
                    if arg.ty == JsType::OptStruct {
                        return Ok(JsValue::new(
                            format!("serde_json::to_string(&({})).unwrap_or_default()", arg.code),
                            JsType::Str,
                        ));
                    }
                    // P3-3c-2 (ident payloads): a payload-struct local (the
                    // whole-literal claim's struct value) serializes the
                    // same way — serde direct, never a Value round-trip.
                    if arg.ty == JsType::Struct {
                        return Ok(JsValue::new(
                            format!("serde_json::to_string(&({})).unwrap_or_default()", arg.code),
                            JsType::Str,
                        ));
                    }
                    let s = match arg.ty {
    JsType::Str
    | JsType::OptStr
    | JsType::Num
    | JsType::Float
    | JsType::OptNum
    | JsType::Bool
    | JsType::Any
    // A raw JSON value must be serialized as the VALUE
    // (`5`, `[1,2]`, `{"a":1}`), not as its string
    // leaf: `coerce_str` on a number/array/object was
    // `as_str().unwrap_or("")`, i.e. `""` -> `"\"\""`.
    | JsType::Json
    | JsType::OptJson => {
    format!("&({})", arg.code)
    }
    _ => {
    // coerce_str may return an OWNED String expr
    // (VecStr `.join(",")`, JsonVec serialization)
    // — serde_json::to_string needs a reference.
    let s = arg
    .coerce_str()
    .unwrap_or_else(|| format!("({})", arg.code));
    if s.starts_with('&') {
    s
    } else {
    format!("&({})", s)
    }
    }
    };
                    // S1 anchor (emitted): ES 25.5.4 JSON.stringify
                    // ( value [ , replacer [ , space ] ] ); legacy
                    // numbering 25.5.2 (pre-ES2025). Divergence: no
                    // replacer/space; serialization via serde_json.
                    return Ok(JsValue::new(
                        format!("serde_json::to_string({}).unwrap_or_default()", s),
                        JsType::Str,
                    ));
                }
                "parse" => {
                    // serde_json::from_str(&arg).unwrap_or(serde_json::Value::Null)
                    // Returns serde_json::Value (JsType::Json). Typed as
                    // Json — not Any — so a `let x = JSON.parse(s)` binds
                    // the local as VarKind::JsonValue and later member
                    // access (`x.result`), `.length`, and indexing walk
                    // the dynamic-JSON path instead of falling through to
                    // the opaque arm (`member_on_non_projection_local`).
                    //
                    // S1 anchor (emitted): ES 25.5.2 JSON.parse
                    // ( text [ , reviver ] ); legacy numbering 25.5.1
                    // (pre-ES2025). Divergence: reviver unsupported;
                    // unparsable input -> Null (JS: SyntaxError).
                    let s = arg.coerce_str().ok_or_else(|| {
                        TranslateError::unknown_call(
                            "JSON.parse",
                            format!("arg type: {}", arg.ty.name()),
                        )
                    })?;
                    // coerced_str_arg: &str-shaped coercions and literals
                    // pass BARE — `from_str(&{coercion})` re-borrowed a
                    // reference (clippy needless_borrow on the generated
                    // output); an owned String expression keeps the borrow.
                    let s = arg.coerced_str_arg(s);
                    // N48 C3 (真语义): INSIDE a try block the parse is
                    // fallible in JS (unparsable input throws into the
                    // catch). Emit the checked form — the Err breaks to
                    // the try label carrying a `{"message": ..}` JSON
                    // (the fallible_call convention), so the catch is
                    // genuinely reachable and `e.message` reads like a JS
                    // SyntaxError. Outside any try the old swallow-to-Null
                    // form stays (no catch to intercept; the JS-undefined
                    // approximation holds).
                    return Ok(match ctx.try_labels.borrow().last().cloned() {
                        Some(label) => {
                            // M3: the message-JSON payload rides the shell's
                            // channel (JsError wraps into `Message`).
                            let payload = "o([(\"message\", __e.to_string().into())]).to_string()"
                                .to_string();
                            let payload = if ctx.js_error_channel.get() {
                                format!("js2rust_bridge::JsError::from({payload})")
                            } else {
                                payload
                            };
                            JsValue::new(
                                format!(
                                    "match serde_json::from_str::<serde_json::Value>({s}) {{ Ok(__v) => __v, Err(__e) => break '{label} Err({payload}) }}"
                                ),
                                JsType::Json,
                            )
                        }
                        None => JsValue::new(
                            format!("serde_json::from_str({s}).unwrap_or(serde_json::Value::Null)"),
                            JsType::Json,
                        ),
                    });
                }
                _ => {}
            }
        }
    }

    // S1 anchor (emitted): ES 20.1.2.24 Object.values ( obj ) — the value
    // column of a JSON object (serde_json map order = insertion order).
    // S1 anchor (emitted): ES 20.1.2.5 Object.entries ( obj ) — the [key,
    // value] pairs as 2-element JSON arrays.
    // Object.values(x) / Object.entries(x) — the value vector of a
    // serde_json::Value object. `Object.values(o)` yields a Vec<Value>
    // (elements consumed by `.join(",")` / `.filter(...)`); entries
    // yields the [key, value] pairs as 2-element arrays. Both are
    // Vec<Value> so downstream array methods dispatch uniformly.
    if let Expression::Identifier(obj_id) = &m.object {
        if obj_id.name.as_str() == "Object" && matches!(method.as_str(), "values" | "entries") {
            let arg = expect_one_arg(call, ctx, scope)?;
            let s = json_object_source(&arg);
            if method.as_str() == "values" {
                return Ok(JsValue::new(
                    format!(
                        "{}.as_object().map_or(Vec::new(), |m| m.values().cloned().collect::<Vec<serde_json::Value>>())",
                        s
                    ),
                    JsType::JsonVec,
                ));
            }
            return Ok(JsValue::new(
                format!(
                    "{}.as_object().map_or(Vec::new(), |m| m.iter().map(|(k, v)| serde_json::Value::Array(vec![serde_json::Value::from(k.as_str()), v.clone()])).collect::<Vec<serde_json::Value>>())",
                    s
                ),
                JsType::JsonVec,
            ));
        }
        // Object.assign(target, src) — shallow merge INTO target (JS
        // mutates and returns the target). Lowered to an in-place
        // insert loop over the source's fields; the expression value is
        // the target local itself.
        if obj_id.name.as_str() == "Object" && method.as_str() == "assign" {
            return mc_object_assign(call, ctx, scope);
        }
    }

    // Object.keys(x) — key-count of a serde_json::Value object. The
    // corpus uses `Object.keys(x).length > 0`; JS array-of-keys truthiness
    // and length both reduce to the object's field count.
    if let Expression::Identifier(obj_id) = &m.object {
        if obj_id.name.as_str() == "Object" && method.as_str() == "keys" {
            return mc_object_keys(call, ctx, scope);
        }
    }

    // N26: `GLOBAL[k].add(v)` — a JS Set accumulator on a module-global
    // slot (control_address_include initProvinceMap). A `new Set()`
    // stored into a JSON slot lowers to an empty array, so `.add` is a
    // dedup push done as a global read-modify-write (the Set's element
    // dedup is preserved: the push only happens when the value is
    // absent from the slot's array).
    if m.property.name.as_str() == "add" {
        if let Expression::ComputedMemberExpression(inner) = &m.object {
            if let Expression::Identifier(root_id) = &inner.object {
                if !scope.contains(root_id.name.as_str()) {
                    if let Some(g) = ctx.const_lookup.get(root_id.name.as_str()) {
                        if g.kind == "global" {
                            let key_v = translate_expr(&inner.expression, ctx, scope)?;
                            let key_code = match key_v.ty {
                                JsType::Str => key_v.code.clone(),
                                JsType::OptStr => key_v.unwrap_str_or_empty(),
                                JsType::Json => {
                                    format!("{}.as_str().unwrap_or(\"\")", key_v.code)
                                }
                                other => {
                                    return Err(TranslateError::unsupported(
                                        "global_set_add_key",
                                        format!("key type: {}", other.name()),
                                    ));
                                }
                            };
                            let elem = call
                                .arguments
                                .first()
                                .and_then(|a| a.as_expression())
                                .ok_or_else(|| {
                                    TranslateError::unsupported(
                                        "global_set_add_arg",
                                        "add requires 1 arg",
                                    )
                                })?;
                            let ev = translate_expr(elem, ctx, scope)?;
                            let elem_code = match ev.ty {
                                JsType::Str => {
                                    format!("serde_json::Value::String({}.to_string())", ev.code)
                                }
                                JsType::OptStr => format!(
                                    "{}.map(|s| serde_json::Value::String(s.to_string())).unwrap_or(serde_json::Value::Null)",
                                    ev.opt_str_ref()
                                ),
                                JsType::Json => format!("({}).clone()", ev.code),
                                other => {
                                    return Err(TranslateError::unsupported(
                                        "global_set_add_elem",
                                        format!("elem type: {}", other.name()),
                                    ));
                                }
                            };
                            return Ok(JsValue::new(
                                format!(
                                    concat!(
                                        "{{ let mut __g = host.global_get(\"{gk}\"); let __v = {elem}; let __dup = __g.get({k}).and_then(|__a| __a.as_array()).is_some_and(|__arr| __arr.contains(&__v)); ",
                                        "if !__dup {{ match __g.get_mut({k}) {{ Some(serde_json::Value::Array(__arr)) => __arr.push(__v), _ => {{ __g[&({k})] = serde_json::json!([__v]); }} }} }} ",
                                        "host.global_set(\"{gk}\", &serde_json::to_string(&__g).unwrap_or(\"null\".to_string())); }}"
                                    ),
                                    gk = g.code,
                                    elem = elem_code,
                                    k = key_code,
                                ),
                                JsType::Unit,
                            ));
                        }
                    }
                }
            }
        }
    }

    // Array.from(x) — materialize an iterable into an array. The corpus
    // uses it on a Set (`Array.from(allSet).join(",")`); a Set is
    // already a Vec<String>, so the clone IS the array. Also covers
    // Vec<String> / Option<Vec<String>> sources.
    if let Expression::Identifier(arr_id) = &m.object {
        if arr_id.name.as_str() == "Array" && method.as_str() == "from" {
            return mc_array_from(call, ctx, scope);
        }
    }

    // Array.isArray(x) — runtime array test. The corpus uses it as a
    // guard before iterating a dynamic JSON value; JS truthiness of a
    // JSON array is "is a non-null array", and a non-array is false.
    if let Expression::Identifier(arr_id) = &m.object {
        if arr_id.name.as_str() == "Array" && method.as_str() == "isArray" {
            return mc_array_is_array(call, ctx, scope);
        }
    }

    // Dynamic-JSON receivers for find/some/filter/findIndex: the
    // receiver expression must be inspected BEFORE translation —
    // `queryResult.q` translates to an OptStr scalar-leaf extraction
    // and `(resp?.q || [])` to a truthiness Bool, both losing the
    // array semantics. Rebuild the receiver as an
    // `Option<&Vec<serde_json::Value>>` instead (see
    // translate_json_arr_search).
    if matches!(
        method.as_str(),
        "find" | "some" | "every" | "filter" | "findIndex"
    ) {
        if let Some(recv_src) = json_array_source(&m.object, ctx, scope)? {
            return translate_json_arr_search(recv_src, &method, call, ctx, scope);
        }
    }
    // map / flatMap on a dynamic-JSON array chain: `(resp?.q || []).map(...)`
    // — same receiver-shape interception as the search methods. The mapped
    // result is a Vec<Value> (or Vec<String> when the mapping projects a
    // string leaf), empty when the receiver is absent.
    if matches!(method.as_str(), "map" | "flatMap") {
        // `<jsonArray>.slice(a, b).map(...)` — the slice itself types as a
        // string at value level, so re-derive the array view from the AST.
        let recv_src_opt = match json_array_source(&m.object, ctx, scope)? {
            Some(s) => Some(s),
            None => match &m.object {
                Expression::CallExpression(inner) => json_arr_slice_source(inner, ctx, scope)?,
                _ => None,
            },
        };
        if let Some(recv_src) = recv_src_opt {
            if let Some(arrow) = call_arrow_arg(call) {
                return translate_json_arr_map(recv_src, &method, arrow, ctx, scope);
            }
        }
    }

    // `<jsonArray>.sort((a, b) => …)` — the receiver is a dynamic JSON
    // array (`query_gql2_resp.q?.sort((a, b) =>
    // b.myself.create_at.localeCompare(a.myself.create_at))`,
    // routes/44.js), so the element type is only known at runtime.
    // Sorted by a projected string key, descending or ascending.
    if method == "sort" {
        if let Some(recv_src) = json_array_source(&m.object, ctx, scope)? {
            if let Some(arrow) = call_arrow_arg(call) {
                return translate_json_arr_sort(recv_src, arrow, ctx, scope);
            }
        }
    }

    // N12: `<futureList>.push(<async fn call>)` — the list feeds
    // `await Promise.all`, so each element is a BOXED FUTURE (bare call,
    // no `.await?`). Intercepted before receiver translation: the
    // receiver is the list local, not a value.
    if method == "push" {
        if let Expression::Identifier(root) = &m.object {
            if ctx.future_list_hints.borrow().contains(root.name.as_str()) {
                return crate::rust_translator::stmt::translate_future_list_push(
                    root.name.as_str(),
                    call,
                    ctx,
                    scope,
                );
            }
        }
    }

    // `<jsonChain>.push(x)` — a nested JSON array append. Intercepted on
    // the AST (before the receiver is translated) because the receiver is
    // a place, not a value: the append needs `get_mut` at the recorded
    // path. Every other receiver falls through to the ordinary push.
    if method == "push" {
        if let Some(v) = translate_json_chain_push(&m.object, call, ctx, scope)? {
            return Ok(v);
        }
    }

    // N21: `new Array(n).fill(ch).join("")` — the JS idiom for `ch`
    // repeated `n` times (routes/182 name masking). Intercepted on the
    // AST before receiver translation: the holey array has no Rust
    // spelling, but the join result is exactly `ch.repeat(n)`.
    if method == "join" {
        if let Some(v) = translate_array_fill_join(&m.object, call, ctx, scope)? {
            return Ok(v);
        }
    }

    // Date method calls on epoch-ms receivers: `d.getTime()`,
    // `d.getFullYear()`, ... — intercepted after the receiver is
    // translated so numeric locals/expressions flow through, before
    // generic method dispatch (which would reject them).
    {
        let recv = translate_expr(&m.object, ctx, scope)?;
        if let Some(v) = translate_date_method_call(&recv, &m.object, &method, call, ctx, scope)? {
            return Ok(v);
        }
        translate_method_call(&recv, &method, &call.arguments, ctx, scope)
    }
}

fn mc_object_assign(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    if call.arguments.len() < 2 {
        return Err(TranslateError::unsupported(
            "object_assign_args",
            "Object.assign needs a target and at least one source",
        ));
    }
    let target = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .map(|e| translate_expr(e, ctx, scope))
        .transpose()?
        .ok_or_else(|| TranslateError::unsupported("object_assign_target", "needs a target"))?;
    // N11b: a member-chain target over an OWNED JSON local
    // (`params.order_data`, routes/派生子订单) — the plain chain
    // read collapses to a string leaf, but `Object.assign`
    // MUTATES the slot in place. Lower through the `gm` mut
    // chain instead: the merges write through the `&mut Value`,
    // so later reads of `params.order_data` see them.
    let mut_root = if target.ty == JsType::Json {
        None
    } else {
        call.arguments[0]
            .as_expression()
            .and_then(|e| member_chain_root_links_dyn(e, ctx, scope))
    };
    let target_is_mut = match &mut_root {
        None => false,
        Some((root, links)) => {
            !links.is_empty()
                && matches!(
                    scope.lookup(root),
                    Some(VarKind::JsonValue) | Some(VarKind::Extra)
                )
        }
    };
    let (target_code, mut_root_local) = if target_is_mut {
        let (root, links) = mut_root.as_ref().expect("checked above");
        (
            build_json_value_chain_mut(&ctx.rust_name(root), links),
            ctx.rust_name(root),
        )
    } else if target.ty == JsType::Json {
        (target.code.clone(), String::new())
    } else {
        return Err(TranslateError::unsupported(
            "object_assign_target_type",
            format!(
                "Object.assign target: {} at L{}",
                target.ty.name(),
                line_of(ctx.source, call.span.start)
            ),
        ));
    };
    // N23c: when the target rides a `&mut` chain, the SOURCE
    // expressions are hoisted BEFORE the borrow — a same-root
    // read (`params.order_data = { ..params.return_data }`,
    // create_order) cannot borrow `params` immutably inside the
    // `gm(&mut params, ..)` block (E0502).
    let mut src_hoist = String::new();
    let mut merge = String::new();
    for (si, src_arg) in call.arguments.iter().skip(1).enumerate() {
        let Some(src_expr) = src_arg.as_expression() else {
            return Err(TranslateError::unsupported(
                "object_assign_source",
                "spread argument",
            ));
        };
        let src = translate_expr(src_expr, ctx, scope)?;
        let src_code = json_object_source(&src);
        let slot = if target_is_mut {
            "__asg_t".to_string()
        } else {
            target_code.clone()
        };
        let src_ref = if target_is_mut {
            src_hoist.push_str(&format!("let __src_{si} = {src_code}; "));
            format!("__src_{si}")
        } else {
            src_code
        };
        merge.push_str(&format!(
    "if let Some(__src) = {src_ref}.as_object() {{ for (__k, __v) in __src {{ {slot}[__k.clone()] = __v.clone(); }} }} "
    ));
    }
    if target_is_mut {
        // The mut chain resolves ONCE; the merges write through
        // the `&mut Value` (`__asg_t`). JS returns the mutated
        // target — the root local is still owned here, so yield
        // its clone after the borrow ends.
        return Ok(JsValue::new(
            format!(
                "{{ {src_hoist} if let Some(__asg_t) = {} {{ {} }} {}.clone() }}",
                target_code, merge, mut_root_local
            ),
            JsType::Json,
        ));
    }
    Ok(JsValue::new(
        // The block's tail is a CLONE: JS `Object.assign` returns
        // the (mutated) target, but the corpus also keeps using
        // the local afterwards — yielding the owned value would
        // move it (E0382). A clone is semantically identical for
        // the value position and the common case is that the
        // return value is discarded anyway.
        format!("{{ {} {}.clone() }}", merge, target_code),
        JsType::Json,
    ))
}

fn mc_object_keys(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let arg_expr = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported("object_keys_form", "Object.keys requires 1 arg")
        })?;
    let arg = expect_one_arg(call, ctx, scope)?;
    // N11b: `Object.keys(<string ARRAY>)` — JS returns the
    // INDICES ["0","1",..] (logistics_reserve
    // `tempFunc.list(iccids ? Object.keys(iccids) : null, i =>
    // ... iccids[i] ...)`). The JSON-walk lowering below would
    // join() the array into one string first — nonsense.
    if matches!(
        arg.ty,
        JsType::VecStr | JsType::StrSet | JsType::NumArr | JsType::JsonVec
    ) {
        return Ok(JsValue::new(
            format!(
                "(0..({}).len()).map(|__ki| __ki.to_string()).collect::<Vec<String>>()",
                arg.code
            ),
            JsType::VecStr,
        ));
    }
    // N18a: `Object.keys(<projection struct>)` (routes/59:
    // `Object.keys(order).filter(t => t.startsWith("master"))`)
    // — the JS object is the projection's FIELD MAP, so the keys
    // are exactly the top-level graphql selections. Emit them as
    // a static list: no Value view of the struct exists.
    if let Expression::Identifier(id) = arg_expr {
        if let Some(VarKind::Projection { .. }) = scope.lookup(id.name.as_str()) {
            if let Some(tree) = &ctx.projection_tree {
                let keys: Vec<String> = tree
                    .iter()
                    .map(|node| {
                        format!(
                            "{}.to_string()",
                            rust_string_lit(node.graphql_name.as_str())
                        )
                    })
                    .collect();
                if !keys.is_empty() {
                    return Ok(JsValue::new(
                        format!("vec![{}]", keys.join(", ")),
                        JsType::VecStr,
                    ));
                }
            }
        }
    }
    // Prefer the raw JSON Value behind the argument: a JSON-leaf
    // local (`result = resp.result`) is typed OptStr (string
    // extraction) but holds an OBJECT at runtime — `as_object()`
    // must run on the kept Value, not on the Option<String>.
    let s = match json_value_source(arg_expr, ctx, scope)? {
        Some(v) => {
            // `json_value_source` yields either an `Option<&Value>`
            // (a `.as_ref()` suffix) or a `Value`. `as_object()`
            // needs a `&Value` — normalize both shapes to that.
            if v.ends_with(".as_ref()") {
                // `Option<&Value>` → `&Value`.
                format!("{}.unwrap_or(&serde_json::Value::Null)", v)
            } else {
                v
            }
        }
        None => match arg.ty {
            JsType::Json | JsType::Any => arg.code.to_string(),
            _ => arg.coerce_str().unwrap_or_else(|| arg.code.to_string()),
        },
    };
    // L3: return the KEY VECTOR — `.length` works on the Vec
    // (same count), and `Object.keys(x)?.[0]` walks the VecStr
    // value chain (177.js checkCount).
    Ok(JsValue::new(
        format!(
            "{}.as_object().map_or(Vec::new(), |m| m.keys().map(|k| k.to_string()).collect::<Vec<String>>())",
            s
        ),
        JsType::VecStr,
    ))
}

fn mc_array_from(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // N23f: `Array.from(map.values())` over a JsonMap — the
    // values are dynamic JSON entries (routes/92 dedupes
    // projection structs in a Map), so the materialized array is
    // a Vec<Value>, not the string list the plain `.values()`
    // arm produces (its consumers there feed `new Set(..)`).
    // Intercepted BEFORE the argument translation, which would
    // commit `.values()` to its VecStr lowering.
    let values_target = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .and_then(|e| match e {
            Expression::CallExpression(inner) => match &inner.callee {
                Expression::StaticMemberExpression(im) => Some(im),
                _ => None,
            },
            _ => None,
        });
    if let Some(im) = values_target {
        if im.property.name.as_str() == "values" {
            if let Expression::Identifier(mobj) = &im.object {
                if matches!(scope.lookup(mobj.name.as_str()), Some(VarKind::JsonMap)) {
                    return Ok(JsValue::new(
                        format!(
                            "({}).iter().map(|(_, v)| v.clone()).collect::<Vec<_>>()",
                            ctx.rust_name(&mobj.name)
                        ),
                        JsType::JsonVec,
                    ));
                }
            }
        }
    }
    let arg = expect_one_arg(call, ctx, scope)?;
    // N26: `Array.from(GLOBAL[k])` — a module-global slot read
    // collapses to a string leaf by default, but the slot here
    // holds the Set-as-array. Re-derive the slot read from the
    // AST and pull the ARRAY out of the global Value.
    if arg.ty == JsType::Str {
        if let Expression::ComputedMemberExpression(inner) = call
            .arguments
            .first()
            .and_then(|a| a.as_expression())
            .unwrap_or(call.arguments[0].to_expression())
        {
            if let Expression::Identifier(root_id) = &inner.object {
                if !scope.contains(root_id.name.as_str()) {
                    if let Some(g) = ctx.const_lookup.get(root_id.name.as_str()) {
                        if g.kind == "global" {
                            let key_v = translate_expr(&inner.expression, ctx, scope)?;
                            // The `.get(..)` slot takes the key by value: a
                            // String local passes BORROWED (dyn_key_arg keeps
                            // `&(x)` for places — moving it broke a later
                            // read of the same local, E0382 province), a
                            // temporary or literal passes BARE.
                            let key_code = match key_v.ty {
                                JsType::Str => dyn_key_arg(&key_v.code),
                                JsType::OptStr => key_v.unwrap_str_or_empty(),
                                JsType::Json => {
                                    format!("{}.as_str().unwrap_or(\"\")", key_v.code)
                                }
                                other => {
                                    return Err(TranslateError::unsupported(
                                        "array_from_global_key",
                                        format!("key type: {}", other.name()),
                                    ));
                                }
                            };
                            return Ok(JsValue::new(
                                format!(
                                    "host.global_get(\"{}\").get({}).and_then(|__a| __a.as_array()).cloned().unwrap_or_default()",
                                    g.code, key_code
                                ),
                                JsType::JsonVec,
                            ));
                        }
                    }
                }
            }
        }
    }
    // Array.from(map) — [[k, v], ...] entry pairs (routes/49
    // L60, a debug-only display). Values are serde Values, so
    // the pair is a 2-element JSON array; the result is a
    // Vec<Value>, NOT a string list.
    if matches!(arg.ty, JsType::StrMap | JsType::JsonMap) {
        return Ok(JsValue::new(
            format!(
                "{}.iter().map(|(k, v)| serde_json::json!([k, v])).collect::<Vec<_>>()",
                arg.code
            ),
            JsType::JsonVec,
        ));
    }
    let out = match arg.ty {
        JsType::StrSet | JsType::VecStr => arg.code.clone(),
        JsType::StrArr | JsType::StrArrRef => format!(
            "{}.iter().map(|s| s.to_string()).collect::<Vec<String>>()",
            arg.code
        ),
        JsType::OptStrArr => format!("{}.unwrap_or_default()", arg.code),
        JsType::JsonVec => format!("({}).clone()", arg.code),
        JsType::Json | JsType::Any => {
            format!("{}.as_array().cloned().unwrap_or_default()", arg.code)
        }
        _ => {
            return Err(TranslateError::unsupported(
                "array_from_type",
                format!("Array.from arg: {}", arg.ty.name()),
            ));
        }
    };
    Ok(JsValue::new(out, JsType::VecStr))
}

fn mc_array_is_array(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let arg_expr = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported(
                "array_isArray_form",
                "Array.isArray requires an expression",
            )
        })?;
    // A dynamic-JSON value (`ctx["短信参数"]`, a projection leaf)
    // is typed OptStr by the member walk, losing its array
    // shape. Intercept the RAW expression: a JSON chain rooted
    // at a JSON local is a runtime Value — test it as one.
    // `json_value_source` may hand back an `Option<&Value>`
    // (JsonLeaf / JsonFindOpt local without the `.cloned()`
    // fold) — normalize to `&Value` so `.is_array()` resolves.
    if let Some(raw) = json_value_source(arg_expr, ctx, scope)? {
        let raw = if raw.ends_with(".as_ref()") {
            format!("{}.unwrap_or(&serde_json::Value::Null)", raw)
        } else {
            raw
        };
        return Ok(JsValue::new(format!("({}).is_array()", raw), JsType::Bool));
    }
    let arg = translate_expr(arg_expr, ctx, scope)?;
    let out = match arg.ty {
        // Typed string/number vecs are ALWAYS arrays.
        JsType::VecStr
        | JsType::StrSet
        | JsType::StrArr
        | JsType::StrArrRef
        | JsType::NumArr
        | JsType::JsonVec => "true".to_string(),
        // Option<Vec<T>>: array iff Some (JS null/undefined is
        // not an array).
        JsType::OptStrArr | JsType::OptList => {
            format!("{}.is_some()", arg.code)
        }
        // Dynamic JSON value: array iff it is a JSON array. An
        // OptJson is first narrowed through as_ref().
        JsType::Json => format!("{}.is_array()", arg.code),
        JsType::OptJson => {
            format!("{}.as_ref().is_some_and(|v| v.is_array())", arg.code)
        }
        _ => {
            return Err(TranslateError::unsupported(
                "array_isArray_type",
                format!("Array.isArray arg: {}", arg.ty.name()),
            ));
        }
    };
    Ok(JsValue::new(out, JsType::Bool))
}

fn mc_identifier_call(
    id: &IdentifierReference<'_>,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    full_expr: &Expression,
) -> Result<JsValue, TranslateError> {
    let name = id.name.as_str();

    // N13/H5: `eval(..)` — explicit non-goal (see translate_await_expr).
    if name == "eval" {
        return Err(TranslateError::unsupported(
            "eval_intentional",
            format!(
                "L{}: eval(..) — documented non-goal",
                line_of(ctx.source, call.span.start)
            ),
        ));
    }

    // Route constructors (SyncPub).
    if let Some(v) = translate_route_constructor(name, &call.arguments, ctx, scope)? {
        return Ok(v);
    }

    // Table-driven call mappings (`[host.call_mappings]`): sync Host
    // methods and generated helpers declared by the project config, so
    // corpus names live in the toml rather than as hardcoded arms in the
    // ladder below. P1.13: skipped when this file declares a function of
    // the same name — the local declaration shadows the mapping.
    if !ctx.local_fn_names.contains(name) {
        if let Some(v) = translate_call_mapping(name, call, ctx, scope)? {
            return Ok(v);
        }
    }

    // Host calls. X12 guards the global built-in namespace (parse /
    // URI-encode): one shared counter, the arms below stay as they were.
    match name {
        "parseInt" | "parseFloat" | "decodeURIComponent" | "encodeURIComponent" => {
            crate::rule_hits::hit("X12");
        }
        _ => {}
    }
    match name {
        "parseInt" => {
            // JS parseInt(s[, radix]) -> parse leading integer from
            // string. The arg is typically a string or OptStr; coerce to
            // &str and use .parse::<i64>().unwrap_or(0). An explicit
            // decimal radix is accepted as a no-op (see lower_parse_int).
            return lower_parse_int(call, ctx, scope);
        }
        "parseFloat" => {
            // JS parseFloat(s) -> parse leading float from string.
            return lower_parse_float(call, ctx, scope);
        }
        "decodeURIComponent" => {
            // JS global `decodeURIComponent(s)`. The generated wrapper
            // returns Result (the bridge plugin fn is fallible, like the
            // JS URIError), so the call site carries `?` — the failure
            // leaves the handler as `Err`, exactly where the JS throw
            // would have left it.
            let arg = expect_one_arg(call, ctx, scope)?;
            let s = arg.coerce_str().ok_or_else(|| {
                TranslateError::unknown_call(
                    "decodeURIComponent",
                    format!("arg type: {}", arg.ty.name()),
                )
            })?;
            let s = if s.starts_with('&') {
                s
            } else {
                format!("&({})", s)
            };
            return Ok(JsValue::new(
                format!("decode_uri_component({})?", s),
                JsType::Str,
            ));
        }
        "Number" => {
            // S1 anchor (emitted): ES 21.1.1.1 Number ( value ) — ToNumber:
            // str_to_js_number carries the JS TrimString set; hex/binary prefix
            // literals are registered as unsupported (corpus is decimal text).
            // JS Number(x) — ToNumber, NOT parseInt: the fraction survives
            // (`Number("1.5")` is 1.5) and an unparsable text is NaN rather
            // than 0. Batch4 #2: the old `parse::<i64>().unwrap_or(0)` made
            // `textToNumber(text)` (create_zdOrder / routes/77) collapse a
            // decimal speed value ("1000.5") to 0. Result is Float so
            // `isNaN(..)` lowers to `.is_nan()` and arithmetic stays in f64.
            let arg = expect_one_arg(call, ctx, scope)?;
            if matches!(arg.ty, JsType::Num | JsType::Float) {
                return Ok(JsValue::new(super::as_f64(&arg.code), JsType::Float));
            }
            if arg.ty == JsType::Json {
                return Ok(JsValue::new(
                    format!("json_to_js_float(&({}))", arg.code),
                    JsType::Float,
                ));
            }
            let s = arg.coerce_str().ok_or_else(|| {
                TranslateError::unknown_call("Number", format!("arg type: {}", arg.ty.name()))
            })?;
            // Borrow-aware: an OptStr coercion is already `&str` (a leading
            // `&` would be clippy needless_borrow); an owned String local
            // still needs the borrow.
            let s = arg.coerced_str_arg(s);
            return Ok(JsValue::new(
                format!("str_to_js_number({})", s),
                JsType::Float,
            ));
        }
        "String" => {
            // S1 anchor (emitted): ES 22.1.1.1 String ( value ) — display
            // coercion; registered: a Json object/array renders "" here
            // (JS renders [object Object] / the array join).
            // JS String(x) — coerce to string. Corpus shapes:
            // - a CardJson element in a flatMap (`String(d)` where d is
            //   &serde_json::Value): extract the scalar string; nulls /
            //   non-strings render as "" (JS would render "null"/JSON
            //   text; the corpus values are plain date strings).
            // - Str / OptStr / Num / OptNum: display coercion.
            let arg = expect_one_arg(call, ctx, scope)?;
            return match arg.ty {
                JsType::Json => Ok(JsValue::new(
                    format!(
                        "{}.as_str().map(|s| s.to_string()).unwrap_or_default()",
                        arg.code
                    ),
                    JsType::Str,
                )),
                _ => {
                    let s = arg.to_display_string().ok_or_else(|| {
                        TranslateError::unknown_call(
                            "String",
                            format!("arg type: {}", arg.ty.name()),
                        )
                    })?;
                    Ok(JsValue::new(s, JsType::Str))
                }
            };
        }
        "isNaN" => {
            // S1 anchor (emitted): ES 19.2.3 isNaN ( number ) — the GLOBAL
            // function (Number coercion then NaN test). Registered divergence:
            // the Num arm folds NaN to `== 0` (the i64 date model uses 0 as the
            // invalid-date sentinel) — a legit numeric 0 would read as NaN.
            // JS isNaN(x) on a Date -> NaN check. Our Date model is i64
            // epoch-ms where an unparsable/invalid date is 0 (host
            // parse_date_ms returns 0 on failure, translate_date_new
            // comments) — so NaN maps to `== 0`. Corpus shape:
            // `isNaN(minDate.getTime())` with a Num arg.
            let arg = expect_one_arg(call, ctx, scope)?;
            return match arg.ty {
                JsType::Num => Ok(JsValue::new(format!("({} == 0)", arg.code), JsType::Bool)),
                // OptNum (e.g. a nullable numeric local): None counts
                // as NaN too (JS Number(null) is 0, but a None here is
                // an absent value -> treat as invalid date).
                JsType::OptNum => Ok(JsValue::new(
                    format!("{}.is_none_or(|v| v == 0)", arg.code),
                    JsType::Bool,
                )),
                // N18b: a FLOAT operand — JS NaN is the only value that
                // fails every comparison, so `.is_nan()` is exact here
                // (`isNaN(parseFloat(..))` in create_workbench531).
                JsType::Float => Ok(JsValue::new(
                    format!("(({code}).is_nan())", code = arg.code),
                    JsType::Bool,
                )),
                // A string operand: ES 19.2.3 is ToNumber then the NaN test —
                // the SAME helper as `Number(s)` (TrimString set, full parse,
                // NaN on failure). The old `trim().parse::<f64>()` diverged
                // on both trim edges (BOM stripped / U+0085 not) and on ""
                // (ToNumber reads the empty string as 0, so isNaN("") is
                // false in JS). Unreachable in the corpus (gen diff clean).
                JsType::Str => {
                    let s = arg.coerce_str().ok_or_else(|| {
                        TranslateError::unknown_call(
                            "isNaN",
                            format!("arg type: {}", arg.ty.name()),
                        )
                    })?;
                    let s = arg.coerced_str_arg(s);
                    Ok(JsValue::new(
                        format!("str_to_js_number({}).is_nan()", s),
                        JsType::Bool,
                    ))
                }
                // OptStr: JS `Number(undefined)` is NaN (absent -> true) and
                // a present value is ToNumber(s) — is_none_or mirrors the
                // OptNum arm's None-counts-as-NaN convention.
                JsType::OptStr => Ok(JsValue::new(
                    format!("{}.is_none_or(|v| str_to_js_number(&v).is_nan())", arg.code),
                    JsType::Bool,
                )),
                _ => Err(TranslateError::unknown_call(
                    "isNaN",
                    format!("arg type: {}", arg.ty.name()),
                )),
            };
        }
        _ => {}
    }

    // --- P1b (non-await path): helper dispatch ---
    // Mirrors the await path: a call to a known fn (local helper or
    // resolved import) marshals args to Dynamic (zero-text) and
    // dispatches via `host.run_fn_dyn` (or a P5a direct same-tier
    // call). The generated Rust is async everywhere, so emitting
    // `.await` here is legal even when the JS source omitted it (JS
    // auto-awaits in return position; the corpus always awaits
    // assigned results too).
    // N19: a thunk COMBINATOR call folds into an `if` / `map` block.
    // The combinator's function value never escapes, so the call site
    // evaluates the thunk inline — the same laziness as JS (the thunk
    // runs only when the condition holds).
    if let Some(kind) = ctx.thunk_combinators.borrow().get(name).copied() {
        return translate_thunk_combinator_call(kind, call, ctx, scope);
    }
    // Hoisted nested fn declared inside the current fn.
    if let Some(binding) = ctx.lookup_nested(name) {
        let emitted = emit_nested_call(call, &binding, ctx, scope, full_expr)?;
        let fall = fallible_call(ctx, emitted, CalleeErr::CallerChannel);
        // Batch3 write-through: the hoisted fn's returns carry its mutated
        // Json params — unwrap and assign them back.
        // N48-2c: mutated CAPTURES ride the same returns, one slot each
        // AFTER the param write-backs, assigned back into this fn's
        // same-named bindings.
        if binding.writeback_params.is_empty() && binding.writeback_captures.is_empty() {
            return Ok(JsValue::new(fall, JsType::Json));
        }
        return writeback_call_block_with_captures(
            fall,
            call,
            &binding.writeback_params,
            &binding.writeback_captures,
            ctx,
            scope,
        );
    }
    if let Some(info) = ctx.fn_lookup.get(name) {
        // B2: a same-file helper with a `layer = "lib"` native row lives
        // in corpus_lib — call through the facade. `run_fn_dyn` cannot
        // dispatch a sync lib fn (it awaits) and cannot pass the typed
        // contract the sig declares; the facade keeps one fact per fn.
        if let Some(v) = lib_facade_call(name, call, ctx, scope)? {
            return Ok(v);
        }
        let (arg_dyn, fn_ref) = marshal_fn_args(call, ctx, scope, full_expr)?;
        if let Some(fn_name) = fn_ref {
            return Err(TranslateError::unsupported(
                "fn_reference_arg",
                format!("fn `{}` passed as arg to `{}`", fn_name, name),
            ));
        }
        let is_rust_direct = info.rust_fn.is_some();
        let mut arg_dyn = arg_dyn;
        // N38: omitted trailing args take the callee's JS DEFAULT values.
        pad_helper_defaults(name, &mut arg_dyn, ctx);
        if is_rust_direct {
            append_capture_args(&mut arg_dyn, &info.unique_name, ctx, scope);
        }
        return lib_dyn_dispatch_tail(info, call, ctx, scope, &arg_dyn);
        // direct same-tier call and by-name dispatch tail now live in
        // lib_dyn_dispatch_tail (extracted dedup; see above).
    }

    Err(TranslateError::unknown_call(
        name,
        format!(
            "L{}: {}",
            line_of(ctx.source, call.span.start),
            call.span.source_text(ctx.source)
        ),
    ))
}
