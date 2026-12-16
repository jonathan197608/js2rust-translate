//! Awaited host-call marshalling (ArgMarshal/HostCall/awaited_host_call/
//! marshal_host_args), the JSON literal runtime helpers, expression await,
//! eval host call and the thunk-combinator dispatch. Pure move from
//! expr.rs; the pre-existing pub(crate) items serve stmt.rs via re-export.
use super::*;

// ============================================================================
// Expression-position await (M2-5: host-call table — awaited library fns)
// ============================================================================

/// How one argument of an awaited host call is marshalled to Rust.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ArgMarshal {
    /// `&str` — string/template expression, JS-style nullish -> "".
    Str,
    /// `i64` — numeric expression.
    Num,
    /// `f64` — float expression (N25: updateReceiptMethod delivSpendTime).
    Float,
    /// `bool` — boolean expression.
    Bool,
    /// JSON-serialized object/array literal -> `&str` (static, build-time).
    ///
    /// The JS corpus only passes literal-only objects here (cancel extra,
    /// golang/java data) — values that are compile-time constants. If the
    /// literal contains non-static members it falls back to an error.
    JsonLit,
    /// Optional `&str` — JS functions with default `""` params; callers may
    /// omit trailing args. Marshalled as `&str` when present, `""` when absent.
    OptStr,
    /// Optional `i64` — default `0` when the caller omits it.
    OptNum,
    /// Optional `bool` — default `true` when the caller omits it.
    OptBool,
    /// Projection/JSON value serialized to a JSON string -> `&str`.
    ///
    /// For host calls whose JS impl reads arbitrary fields off the arg
    /// (resendDelivery's `order`, updateMonthlyFeeItems's `fee_items`,
    /// updateSignComplete's `signDetailElement`): all projection structs
    /// derive Serialize, so `serde_json::to_string(&expr)` is a faithful
    /// cross-boundary representation. JS `null`/absent args -> "null".
    JsonProj,
    /// A serde_json::Value passed AS a JSON string (`&str`), serialized
    /// from a dynamic-JSON local (e.g. AINotify's `AIQueryResp`). Same
    /// wire format as JsonProj but for plain Value locals.
    Json,
    /// N23c: a lib-layer `&serde_json::Value` parameter passed BY
    /// REFERENCE (`js::util::remove_empty(host, &value)`) — no string
    /// serialization round-trip. Lib-facade call sites only.
    JsonRef,
    /// The route's `extra` param, passed through as the raw JSON string.
    ///
    /// Handler receives `_extra: &str`; JS semantics treat extra as an
    /// object whose fields are read inside the library fn (resendDelivery
    /// reads extra.remark / operator fields). Marshal = the `_extra` str.
    Extra,
}

/// An awaited host-call entry: JS library fn -> Rust Host method.
#[derive(Debug, Clone)]
pub(crate) struct HostCall {
    /// Rust method on the `Host` trait (e.g. `save_handle_log`).
    pub method: &'static str,
    /// Per-argument marshalling (arg i must match; missing args -> error).
    pub args: Vec<ArgMarshal>,
    /// 4b: target param i (after `host`) is `Option<..>` (an R46 lib sig);
    /// the Opt* marshalling wraps `Some(..)` there.
    pub param_opt: Vec<bool>,
    /// The JsType of the returned value.
    pub ret: JsType,
    /// JS source module the fn comes from (doc comment only).
    pub from: &'static str,
}

/// The awaited-call table, resolved from the installed host knowledge base
/// (`[host.awaited_calls]` in the project's js2rust.toml): JS library fn →
/// host method spec.
///
/// Returns `None` for sync functions, for functions without a JS name, and
/// for every name the knowledge base does not list — which is the intended
/// answer for the untranslatable-by-design cases (`eval`, local fn
/// declarations, complex multi-step wrappers, callback-based helpers).
pub(crate) fn awaited_host_call(js_name: &str) -> Option<HostCall> {
    let spec = crate::host_table::awaited_host_call(js_name)?;
    Some(HostCall {
        method: spec.method.as_str(),
        args: spec.args.iter().map(|a| arg_marshal(*a)).collect(),
        param_opt: spec.param_opt.clone(),
        ret: parse_js_type(&spec.ret)?,
        from: spec.from.as_str(),
    })
}

/// Host-table `Arg` → the translator's marshalling tag.
pub(super) fn arg_marshal(a: crate::host_table::Arg) -> ArgMarshal {
    use crate::host_table::Arg;
    match a {
        Arg::Str => ArgMarshal::Str,
        Arg::Num => ArgMarshal::Num,
        Arg::Float => ArgMarshal::Float,
        Arg::Bool => ArgMarshal::Bool,
        Arg::JsonLit => ArgMarshal::JsonLit,
        Arg::OptStr => ArgMarshal::OptStr,
        Arg::OptNum => ArgMarshal::OptNum,
        Arg::OptBool => ArgMarshal::OptBool,
        Arg::JsonProj => ArgMarshal::JsonProj,
        Arg::Json => ArgMarshal::Json,
        Arg::JsonRef => ArgMarshal::JsonRef,
        // N20e: by-value Value params exist only on lib-layer sigs (the
        // facade marshals the clone itself). An awaited host call never
        // carries this tag; fall back to the reference marshal.
        Arg::JsonOwned => ArgMarshal::Json,
        Arg::Extra => ArgMarshal::Extra,
        // `DynArgs` describes the by-name dispatcher's variadic form; an
        // awaited host call never uses it.
        Arg::DynArgs => ArgMarshal::Extra,
        // P3-3c-2: a transport payload slot is consumed exclusively by the
        // lib-facade transport arm (per-site monomorphization); the awaited
        // dispatch table never carries it. The fallback keeps any stray
        // consumer compiling Value-free in spirit — none exists.
        Arg::GenSer => ArgMarshal::Json,
        // S3d pilot: a flipped struct param crosses at the SYNC lib facade
        // (deserialize + rehydrate). `resolve` rejects an async
        // `param_structs` row, so the awaited marshalling never sees this
        // tag; the fallback maps it onto the Value bus just in case.
        Arg::StructRef => ArgMarshal::Json,
    }
}

/// `JsType` variant name (as written in `[host.awaited_calls] ret`) → the
/// translator's type tag. Unknown names reject the call site.
pub(super) fn parse_js_type(name: &str) -> Option<JsType> {
    Some(match name {
        "Str" => JsType::Str,
        "Num" => JsType::Num,
        "Float" => JsType::Float,
        "Bool" => JsType::Bool,
        "OptStr" => JsType::OptStr,
        "OptNum" => JsType::OptNum,
        "Struct" => JsType::Struct,
        "Unit" => JsType::Unit,
        "Json" => JsType::Json,
        "Any" => JsType::Any,
        "StrArr" => JsType::StrArr,
        "OptStrArr" => JsType::OptStrArr,
        "VecStr" => JsType::VecStr,
        "StrArrRef" => JsType::StrArrRef,
        "NumArr" => JsType::NumArr,
        "OptList" => JsType::OptList,
        "OptStruct" => JsType::OptStruct,
        "OptJson" => JsType::OptJson,
        "JsonVec" => JsType::JsonVec,
        "StrSet" => JsType::StrSet,
        "StrMap" => JsType::StrMap,
        "JsonMap" => JsType::JsonMap,
        "StructArr" => JsType::StructArr,
        _ => return None,
    })
}

/// Translate the arguments of an awaited host call per the marshal spec.
/// All string args are passed as `&expr` (borrowed); numeric/bool by value;
/// JSON literals as `&"serialized"` string literals.
pub(crate) fn marshal_host_args(
    spec: &HostCall,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Vec<String>, TranslateError> {
    if call.arguments.len() > spec.args.len() {
        return Err(TranslateError::unsupported(
            "host_call_arg_count",
            format!(
                "{} (from {}) expects {} args, got {}",
                spec.method,
                spec.from,
                spec.args.len(),
                call.arguments.len()
            ),
        ));
    }
    let mut out = Vec::with_capacity(spec.args.len());
    for (i, marshal) in spec.args.iter().enumerate() {
        // Trailing optional args omitted by the caller: fill defaults.
        if i >= call.arguments.len() {
            match marshal {
                ArgMarshal::OptStr => {
                    out.push(if spec.param_opt.get(i).copied().unwrap_or(false) {
                        "None".to_string()
                    } else {
                        "\"\"".to_string()
                    });
                    continue;
                }
                ArgMarshal::OptNum => {
                    out.push(if spec.param_opt.get(i).copied().unwrap_or(false) {
                        "None".to_string()
                    } else {
                        "0".to_string()
                    });
                    continue;
                }
                ArgMarshal::OptBool => {
                    out.push("true".to_string());
                    continue;
                }
                _ => {
                    return Err(TranslateError::unsupported(
                        "host_call_arg_count",
                        format!("{} arg {} is required but missing", spec.method, i),
                    ));
                }
            }
        }
        let arg = call
            .arguments
            .get(i)
            .and_then(|a| a.as_expression())
            .ok_or_else(|| {
                TranslateError::unsupported("host_call_arg_form", format!("arg {}", i))
            })?;
        // JsonLit args bypass translate_expr entirely: object/array
        // literals are not general-purpose expressions there — a dynamic
        // member would fail as `expr_object` before this path could handle
        // it (that was exactly the 78/93/96 L15/L16/L24 signature).
        // Serialize directly: compile-time when literal-only, at runtime
        // otherwise (JS semantics: `JSON.stringify([undefined])` ->
        // `[null]`, so an OptStr element marshals as null when missing).
        let code = match marshal {
            ArgMarshal::JsonLit => match static_json_literal(arg, ctx) {
                // A JSON-text literal is `&str` — pass it bare (a leading `&`
                // would re-borrow a reference).
                Ok(json) => rust_string_lit(&json),
                Err(_) => json_literal_runtime(arg, ctx, scope)?,
            },
            ArgMarshal::Str | ArgMarshal::OptStr => {
                // 4b/R46: an Option-typed target param (derived `Option<&str>`
                // sig, `param_opt`) takes `Some`/`None`. An Option-typed CALLER
                // value (`Option<String>` local / owned chain) keeps its
                // None-ness via `.as_deref()` — JS null/undefined stays
                // absent instead of collapsing to `Some("")` (4d:
                // updateLogisticsStatus.waybill_code).
                let opt_param = matches!(marshal, ArgMarshal::OptStr)
                    && spec.param_opt.get(i).copied().unwrap_or(false);
                // JS `null` argument: the library fn treats it as the
                // default (`pay_method = null` -> `||` chain inside).
                // Rust `&str` signature marshals null as "".
                if matches!(arg, Expression::NullLiteral(_)) {
                    out.push(if opt_param {
                        "None".to_string()
                    } else {
                        "\"\"".to_string()
                    });
                    continue;
                }
                let v = translate_expr(arg, ctx, scope)?;
                // N18a: a NUMBER (or bool) argument at a `&str` parameter
                // position — JS coerces it (`orderTouch(code, 12, ..)`,
                // routes/183 renders "12"). Render the same text the JS
                // String() conversion would produce.
                match v.ty {
                    JsType::Num => {
                        let text = format!(
                            "&{}.to_string()",
                            crate::rust_translator::expr::method_recv(&v.code)
                        );
                        out.push(if opt_param {
                            format!("Some({text})")
                        } else {
                            text
                        });
                        continue;
                    }
                    JsType::Float => {
                        let text = format!(
                            "&{}.to_string()",
                            crate::rust_translator::expr::method_recv(&v.code)
                        );
                        out.push(if opt_param {
                            format!("Some({text})")
                        } else {
                            text
                        });
                        continue;
                    }
                    JsType::Bool => {
                        let text = format!(
                            "&{}.to_string()",
                            crate::rust_translator::expr::method_recv(&v.code)
                        );
                        out.push(if opt_param {
                            format!("Some({text})")
                        } else {
                            text
                        });
                        continue;
                    }
                    _ => {}
                }
                // OptStruct-typed unknown-leaf chains (the schema leaf
                // resolve missed it — e.g. status_set_at) carry
                // Option<String> at runtime; the host's `&str` signature
                // takes the deref'd inner (110.js `diff(status_set_at)`).
                // The coercion yields `&str` — pass BARE.
                if opt_param {
                    if v.ty == JsType::OptStr || v.ty == JsType::OptStruct {
                        // Already Option-shaped: keep the None branch.
                        format!(
                            "{}.as_deref()",
                            crate::rust_translator::expr::method_recv(&v.code)
                        )
                    } else {
                        format!("Some({})", v.str_ref_arg())
                    }
                } else if v.ty == JsType::OptStruct {
                    format!("{}.as_deref().unwrap_or(\"\")", v.code)
                } else {
                    // Literal / &str-shaped coercions pass bare; an owned
                    // String expression keeps the borrow.
                    v.str_ref_arg()
                }
            }
            ArgMarshal::Num | ArgMarshal::OptNum => {
                let v = translate_expr(arg, ctx, scope)?;
                match v.ty {
                    // Call-argument slot: a self-parenthesized binary drops
                    // its needless layer (clippy unused_parens).
                    JsType::Num => {
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code).to_string()
                    }
                    // Projection-chain numeric leaf (e.g. `order.myself.
                    // scene_id`) is Option<i64>; the host wants a plain
                    // i64 — default to 0 when absent (JS `undefined` would
                    // marshal as undefined/0 in practice).
                    JsType::OptNum => format!(
                        "{}.unwrap_or(0)",
                        crate::rust_translator::expr::method_recv(&v.code)
                    ),
                    // Dynamic-JSON chain leaf holding a JSON number (e.g.
                    // 83.js `order83FirstOrder?.status?.status_id` fed to
                    // orderTouch): read the KEPT Value, default 0. The
                    // json_leaf_truthy expr is `(keep).unwrap_or(Value::Null)`
                    // — as_i64() on Null is None -> 0.
                    JsType::OptStr if v.json_leaf_truthy.is_some() => {
                        let keep = v.json_leaf_truthy.as_ref().unwrap();
                        format!("{}.as_i64().unwrap_or(0)", keep)
                    }
                    // A JsonLeaf local passed by identifier (the keep
                    // provenance lives on the VarKind, not the JsValue):
                    // re-read the kept Value chain for the number. The
                    // keep is Option<&Value> (bare local) or Option<Value>
                    // (extended chain ending in .cloned()) — both go
                    // through and_then(|v| v.as_i64()).
                    JsType::OptStr
                        if matches!(
                            arg,
                            Expression::Identifier(_) | Expression::ChainExpression(_)
                        ) && json_leaf_keep_of_arg(arg, scope).is_some() =>
                    {
                        let keep = json_leaf_keep_of_arg(arg, scope).unwrap();
                        format!(
                            "{}.and_then(|v| v.as_i64()).unwrap_or(0)",
                            crate::rust_translator::expr::method_recv(&keep)
                        )
                    }
                    // A helper call answers an opaque Value (the P5a /
                    // `run_fn_dyn` contract), so `const secs = <helper>()`
                    // is typed Json even when the helper only ever returns
                    // a number (`getTimeDifferToTomorrow()` = seconds until
                    // midnight, fed to `redisSet(k, "1", secs)`). Read the
                    // number out of the Value: as_i64 first (JSON integers
                    // round-trip exactly), f64 next — every JS number is an
                    // f64, `Math.floor` included — and 0 for null/missing,
                    // the same approximation the JSON-leaf arms use.
                    JsType::Json => format!(
                        "{{ let __json_num = {}; __json_num.as_i64()\
                         .or_else(|| __json_num.as_f64().map(|f| f as i64))\
                         .unwrap_or(0) }}",
                        v.code.trim()
                    ),
                    // N22b (re-lands N21/G1): a DATE STRING at a numeric
                    // parameter (`getTimeWithFormat(at, "yyyy-MM-dd
                    // HH:mm:ss")`, routes/27 + routes/42) parses through the
                    // bridge's date parser — the same lowering the
                    // `new Date(str)` arms emit. JS `new Date(str)` on an
                    // unparsable string is NaN; parse_date_ms answers 0,
                    // the approximation those arms already established.
                    // (N21 reverted this because routes/27's product hit two
                    // then-missing mechanisms — projection chain reads and
                    // object-array for-of — both since implemented.)
                    JsType::OptStr => layer_call(
                        "parse_date_ms",
                        // unwrap_str_or_empty: borrow-aware (no identity
                        // `.as_deref()` on an `Option<&str>`).
                        &[v.unwrap_str_or_empty()],
                    ),
                    JsType::Str => layer_call("parse_date_ms", &[v.str_ref_arg()]),
                    _ => {
                        return Err(TranslateError::unsupported(
                            "host_call_arg_num",
                            format!("{} arg {}: {}", spec.method, i, v.ty.name()),
                        ));
                    }
                }
            }
            ArgMarshal::Bool | ArgMarshal::OptBool => {
                let v = translate_expr(arg, ctx, scope)?;
                match v.ty {
                    JsType::Bool => v.code,
                    _ => {
                        return Err(TranslateError::unsupported(
                            "host_call_arg_bool",
                            format!("{} arg {}: {}", spec.method, i, v.ty.name()),
                        ));
                    }
                }
            }
            // N25: f64 parameters (`delivSpendTime.toFixed(2)` — the JS
            // number IS an f64; i64 locals cast).
            ArgMarshal::Float => {
                let v = translate_expr(arg, ctx, scope)?;
                match v.ty {
                    // Bare cast (`as` binds tighter than any operator); an
                    // if/match/block value keeps its load-bearing layer. A
                    // bare numeric literal goes to the typed-literal form
                    // (unnecessary_cast on the output).
                    JsType::Num => {
                        let t = v.code.trim();
                        if is_num_literal(t) {
                            format!("{t}_f64")
                        } else if t.starts_with("if ")
                            || t.starts_with("match ")
                            || t.starts_with('{')
                        {
                            format!("({}) as f64", t)
                        } else {
                            format!("{} as f64", t)
                        }
                    }
                    JsType::Float => {
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code).to_string()
                    }
                    JsType::OptNum => format!(
                        "{}.unwrap_or(0) as f64",
                        crate::rust_translator::expr::method_recv(&v.code)
                    ),
                    JsType::Json | JsType::Any => {
                        format!(
                            "{}.as_f64().unwrap_or(f64::NAN)",
                            crate::rust_translator::expr::method_recv(&v.code)
                        )
                    }
                    _ => {
                        return Err(TranslateError::unsupported(
                            "host_call_arg_float",
                            format!("{} arg {}: {}", spec.method, i, v.ty.name()),
                        ));
                    }
                }
            }
            ArgMarshal::JsonProj => {
                // Member chain rooted at a JsonValue local (e.g.
                // `signResp.signDataInfo.signDetail[0]`): keep the Value
                // (no as_str leaf extraction) — the host serializes it.
                if let Some(chain) = member_chain_root_links(arg) {
                    if matches!(scope.lookup(&chain.0), Some(VarKind::JsonValue)) {
                        let keep = build_json_value_chain_keep(&chain.0, &chain.1);
                        out.push(format!(
                            "&serde_json::to_string(&{}).unwrap_or_else(|_| \"null\".to_string())",
                            keep
                        ));
                        continue;
                    }
                }
                let v = translate_expr(arg, ctx, scope)?;
                // Projection structs derive Serialize; Json values
                // serialize natively. Option<T> -> null, matching JS
                // `JSON.stringify(undefined)`-adjacent semantics.
                match v.ty {
                    JsType::OptStruct | JsType::OptList | JsType::Json | JsType::Any => {
                        format!(
                            "&serde_json::to_string(&{}).unwrap_or_else(|_| \"null\".to_string())",
                            crate::rust_translator::expr::method_recv(&v.code)
                        )
                    }
                    JsType::Str | JsType::OptStr => {
                        // A string serializes as a JSON quoted string.
                        format!(
                            "&serde_json::to_string(&{}).unwrap_or_else(|_| \"null\".to_string())",
                            crate::rust_translator::expr::method_recv(&v.code)
                        )
                    }
                    // P1.13: an ARRAY argument. The corpus passes the list
                    // positionally (`queryPhoneSerialNumber([serial])`,
                    // `.filter(...)` result, a `string[]` param) where the
                    // host signature wants the serialized JSON array —
                    // `Vec<String>` / `&[&str]` / `Vec<Value>` all serialize
                    // to exactly the JSON text the JS caller produced.
                    JsType::StrArr
                    | JsType::StrArrRef
                    | JsType::VecStr
                    | JsType::JsonVec
                    | JsType::OptStrArr
                    | JsType::NumArr
                    | JsType::OptJson => format!(
                        "&serde_json::to_string(&{}).unwrap_or_else(|_| \"null\".to_string())",
                        crate::rust_translator::expr::method_recv(&v.code)
                    ),
                    _ => {
                        return Err(TranslateError::unsupported(
                            "host_call_arg_json",
                            format!("{} arg {}: {}", spec.method, i, v.ty.name()),
                        ));
                    }
                }
            }
            ArgMarshal::Json => {
                // A serde_json::Value arg serialized to a JSON string —
                // dynamic-JSON locals (AIQueryResp) and JSON chain leaves.
                if let Some(chain) = member_chain_root_links(arg) {
                    if matches!(
                        scope.lookup(&chain.0),
                        Some(VarKind::JsonValue) | Some(VarKind::Extra)
                    ) {
                        // An `&Value` lib-fn param (the scope ref-set) is a
                        // REFERENCE root — the borrowed keep builder passes
                        // it BARE (`&{root}` re-borrows: clippy
                        // needless_borrow); an owned local keeps the real
                        // borrow.
                        let keep = if matches!(scope.lookup(&chain.0), Some(VarKind::JsonValue))
                            && scope.is_ref(&chain.0)
                        {
                            build_json_value_chain_keep_borrowed(&chain.0, &chain.1)
                        } else {
                            build_json_value_chain_keep(&chain.0, &chain.1)
                        };
                        out.push(format!(
                            "&serde_json::to_string(&{}).unwrap_or_else(|_| \"null\".to_string())",
                            keep
                        ));
                        continue;
                    }
                }
                let v = translate_expr(arg, ctx, scope)?;
                match v.ty {
                    // P1.13: array shapes serialize to the JSON text the JS
                    // caller passed (see the JsonProj arm above).
                    JsType::Json
                    | JsType::Any
                    | JsType::OptJson
                    | JsType::StrArr
                    | JsType::StrArrRef
                    | JsType::VecStr
                    | JsType::JsonVec
                    | JsType::OptStrArr
                    | JsType::NumArr => {
                        format!(
                            "&serde_json::to_string(&({})).unwrap_or_else(|_| \"null\".to_string())",
                            v.code
                        )
                    }
                    _ => {
                        return Err(TranslateError::unsupported(
                            "host_call_arg_json",
                            format!("{} arg {}: {}", spec.method, i, v.ty.name()),
                        ));
                    }
                }
            }
            ArgMarshal::JsonRef => {
                // N23c: a lib-layer `&serde_json::Value` parameter — pass
                // the JSON value by reference, no serialization round-trip.
                let v = translate_expr(arg, ctx, scope)?;
                match v.ty {
                    JsType::Json | JsType::Any | JsType::OptJson | JsType::JsonVec => {
                        // A `&Value` lib-fn param (borrowed_str via the
                        // scope ref-set) is already a reference — a
                        // leading `&` re-borrows it (clippy needless_borrow).
                        if v.borrowed_str
                            && crate::rust_translator::jsvalue::is_rust_identifier(&v.code)
                        {
                            v.code.clone()
                        } else {
                            format!("&{}", crate::rust_translator::expr::method_recv(&v.code))
                        }
                    }
                    // A projection struct / typed local: convert once.
                    _ => format!(
                        "&serde_json::to_value({}).unwrap_or_default()",
                        crate::rust_translator::expr::unwrap_outer_parens(&v.value_arg())
                    ),
                }
            }
            ArgMarshal::Extra => {
                // The handler's `_extra: &str` raw JSON param, passed
                // through. JS identity (`extra` in `route(code, extra)`).
                // `_extra` is a `&str` binding — BARE (a leading `&`
                // re-borrows the reference: clippy needless_borrow).
                "_extra".to_string()
            }
        };
        // 4b: an Option-typed target param (R46 lib sig) takes the value
        // wrapped — the i64/str-shaped marshalling stays the value inside.
        // P0-4a: an Option<&serde_json::Value> target (OptJson lib param)
        // wraps the SAME way — JsonRef marshals the `&Value` reference and
        // the Option shell is outermost: `Some(&expr)` bind-checks against
        // `Option<&serde_json::Value>`.
        let code = if matches!(marshal, ArgMarshal::OptNum | ArgMarshal::JsonRef)
            && spec.param_opt.get(i).copied().unwrap_or(false)
        {
            format!("Some({code})")
        } else {
            code
        };
        out.push(code);
    }
    Ok(out)
}

/// Resolve the recorded kept-Value chain of a JsonLeaf local used as a
/// call argument — for `fostatus` (a JSON-chain numeric leaf bound to an
/// Option<String> local), the number lives in the Value, not the string.
/// Returns the `Option<&Value>`/`Option<Value>` chain expr rooted at the
/// ORIGINAL source (not the local). `expr` may be the bare identifier or a
/// member chain on it (links then extend the chain).
pub(super) fn json_leaf_keep_of_arg(expr: &Expression<'_>, scope: &Scope) -> Option<String> {
    let mut expr = expr;
    while let Expression::ParenthesizedExpression(p) = expr {
        expr = &p.expression;
    }
    // Bare identifier of a JsonLeaf local.
    if let Expression::Identifier(id) = expr {
        if let Some(VarKind::JsonLeaf { keep }) = scope.lookup(id.name.as_str()) {
            return Some(keep.clone());
        }
        return None;
    }
    // Member chain rooted at a JsonLeaf local: root keep + extended links.
    if let Some((root, links)) = member_chain_root_links(expr) {
        if let Some(VarKind::JsonLeaf { keep }) = scope.lookup(&root) {
            if links.is_empty() {
                return Some(keep.clone());
            }
            // The kept root is an OWNED `Option<Value>` (`j(g(..))`) —
            // borrow it once, then walk the extension links in a single
            // `go` call and keep the leaf.
            let out = format!("j(go({}, {}))", json_keep_borrow(keep), chain_path(&links));
            return Some(out);
        }
    }
    None
}

/// acceptFailHandler(code, order, failRemark) arg marshalling:
/// - code: &str
/// - order: the route's projection struct -> `&serde_json::Value` (the
///   `corpus_lib` fn reads fields off it; serializing would only force a
///   re-parse in the callee)
/// - failRemark: JS string (may be null/undefined from a JSON chain leaf)
///   -> &str via unwrap_str_or_empty
pub(super) fn marshal_accept_fail_args(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Vec<String>, TranslateError> {
    let mut out = Vec::with_capacity(3);
    // code
    let code_arg = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("accept_fail_args", "code arg missing"))?;
    let v = translate_expr(code_arg, ctx, scope)?;
    out.push(v.str_ref_arg());
    // order (projection struct -> serde_json::Value)
    let order_arg = call
        .arguments
        .get(1)
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("accept_fail_args", "order arg missing"))?;
    let ov = translate_expr(order_arg, ctx, scope)?;
    // value_arg: temps pass BARE; the owned `order` struct binding keeps
    // its load-bearing borrow (a bare move would break later uses).
    out.push(format!(
        "&serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
        crate::rust_translator::expr::unwrap_outer_parens(&ov.value_arg())
    ));
    // failRemark
    let remark_arg = call
        .arguments
        .get(2)
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("accept_fail_args", "failRemark arg missing"))?;
    let rv = translate_expr(remark_arg, ctx, scope)?;
    out.push(rv.str_ref_arg());
    Ok(out)
}

/// Serialize a literal-only JS expression (object/array of literals) to a
/// JSON string. Dynamic members -> None (caller reports unsupported).
pub(crate) fn static_json_literal(
    expr: &Expression<'_>,
    ctx: &RouteCtx,
) -> Result<String, TranslateError> {
    match expr {
        Expression::ObjectExpression(obj) => {
            let mut items: Vec<String> = Vec::with_capacity(obj.properties.len());
            for prop in obj.properties.iter() {
                let p = match prop {
                    ObjectPropertyKind::ObjectProperty(p) => p,
                    ObjectPropertyKind::SpreadProperty(_) => {
                        return Err(TranslateError::unsupported(
                            "json_lit_spread",
                            "spread in object literal",
                        ));
                    }
                };
                let key = match &p.key {
                    PropertyKey::StaticIdentifier(id) => id.name.to_string(),
                    PropertyKey::StringLiteral(s) => s.value.to_string(),
                    _ => {
                        return Err(TranslateError::unsupported(
                            "json_lit_key",
                            "computed object key",
                        ));
                    }
                };
                let val = static_json_literal(&p.value, ctx)?;
                items.push(format!("{}:{}", rust_string_lit(&key), val));
            }
            Ok(format!("{{{}}}", items.join(",")))
        }
        Expression::ArrayExpression(arr) => {
            let mut items: Vec<String> = Vec::with_capacity(arr.elements.len());
            for el in arr.elements.iter() {
                match el {
                    ArrayExpressionElement::SpreadElement(_) => {
                        return Err(TranslateError::unsupported(
                            "json_lit_spread",
                            "spread in array literal",
                        ));
                    }
                    ArrayExpressionElement::Elision(_) => items.push("null".to_string()),
                    el => {
                        let e = el.as_expression().ok_or_else(|| {
                            TranslateError::unsupported(
                                "json_lit_array_element",
                                "non-expression array element",
                            )
                        })?;
                        items.push(static_json_literal(e, ctx)?)
                    }
                }
            }
            Ok(format!("[{}]", items.join(",")))
        }
        Expression::StringLiteral(lit) => Ok(rust_string_lit(&lit.value)),
        Expression::NumericLiteral(lit) => Ok(lit.value.to_string()),
        Expression::BooleanLiteral(lit) => Ok(lit.value.to_string()),
        Expression::NullLiteral(_) => Ok("null".to_string()),
        Expression::TemplateLiteral(tl) if tl.expressions.is_empty() => {
            let s: String = tl.quasis.iter().map(|q| q.value.raw.as_str()).collect();
            Ok(rust_string_lit(&s))
        }
        _ => Err(TranslateError::unsupported(
            "json_lit_dynamic",
            snippet(ctx, expr),
        )),
    }
}

/// Runtime-serialization fallback for a JsonLit arg whose literal contains
/// dynamic elements (M2-5).
///
/// Emits `&serde_json::to_string(&<value expr>)` — a `&str` argument
/// expression whose temporary lives to the end of the statement, so it
/// survives the `.await` on the same line.
///
/// JS semantics (`JSON.stringify` on redis.js L187's `values` param):
/// `undefined`/`null` elements serialize as `null`. Dynamic leaves are
/// marshalled via `serde_json::to_value(&expr)` — a pure borrow, no
/// moves/clones, and `Option<T>` serializes `None` as JSON null.
pub(super) fn json_literal_runtime(
    expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<String, TranslateError> {
    let value = json_value_runtime(expr, ctx, scope)?;
    // NOTE: to_string takes `&T` — the leading `&` IS the parameter;
    // the value expr must stay behind it.
    Ok(format!(
        "&serde_json::to_string(&{}).unwrap_or_else(|_| \"null\".to_string())",
        value
    ))
}

/// One `serde_json::Value` expression mirroring the JS literal's shape.
///
/// - Static leaves are `Value::from(..)` / `Value::Null`.
/// - Dynamic leaves go through `serde_json::to_value(&(expr))` — paren-
///   wrapped and borrow-serialized. Supported dynamic types: Str/OptStr/
///   Num/OptNum/Bool plus the string-array kinds.
///
/// The return value is always usable **as a `Value`**, not just inside a
/// macro: objects become `o([..])` and arrays `Value::Array(vec![..])`, both
/// of which rustfmt can wrap (macro token trees it cannot).
pub(super) fn json_value_runtime(
    expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<String, TranslateError> {
    match expr {
        Expression::ArrayExpression(arr) => {
            let mut items: Vec<String> = Vec::with_capacity(arr.elements.len());
            for el in arr.elements.iter() {
                match el {
                    ArrayExpressionElement::SpreadElement(_) => {
                        return Err(TranslateError::unsupported(
                            "json_lit_runtime_spread",
                            "spread in array literal",
                        ));
                    }
                    ArrayExpressionElement::Elision(_) => {
                        // Sparse slot: JSON.stringify(undefined slot) -> null.
                        items.push("serde_json::Value::Null".to_string())
                    }
                    el => {
                        let e = el.as_expression().ok_or_else(|| {
                            TranslateError::unsupported(
                                "json_lit_runtime_element",
                                "non-expression array element",
                            )
                        })?;
                        items.push(json_value_runtime(e, ctx, scope)?)
                    }
                }
            }
            Ok(format!(
                "serde_json::Value::Array(vec![{}])",
                items.join(", ")
            ))
        }
        Expression::ObjectExpression(obj) => {
            // N21: a literal containing a runtime SPREAD (`{...order.master,
            // ...{"phoneType": "master"}}`, routes/30 — the array feeds
            // JSON.stringify) lowers through the same runtime Map builder
            // translate_object_expr already uses; its block form is a plain
            // Value expression, so the stringify path accepts it as-is.
            if obj
                .properties
                .iter()
                .any(|p| matches!(p, ObjectPropertyKind::SpreadProperty(_)))
            {
                return Ok(translate_object_expr(obj, ctx, scope, expr)?.code);
            }
            let mut items: Vec<String> = Vec::with_capacity(obj.properties.len());
            for prop in obj.properties.iter() {
                let p = match prop {
                    ObjectPropertyKind::ObjectProperty(p) => p,
                    ObjectPropertyKind::SpreadProperty(_) => {
                        return Err(TranslateError::unsupported(
                            "json_lit_runtime_spread",
                            "spread in object literal",
                        ));
                    }
                };
                let key = match &p.key {
                    PropertyKey::StaticIdentifier(id) => id.name.to_string(),
                    PropertyKey::StringLiteral(s) => s.value.to_string(),
                    _ => {
                        return Err(TranslateError::unsupported(
                            "json_lit_runtime_key",
                            "computed object key",
                        ));
                    }
                };
                let val = json_value_runtime(&p.value, ctx, scope)?;
                items.push(format!("({}, {})", rust_string_lit(&key), val));
            }
            Ok(format!("o([{}])", items.join(", ")))
        }
        // Static leaves: a `Value` each, so the result works anywhere.
        Expression::StringLiteral(lit) => Ok(format!("{}.into()", rust_string_lit(&lit.value))),
        Expression::NumericLiteral(lit) => Ok(format!("{}.into()", lit.value)),
        Expression::BooleanLiteral(lit) => Ok(format!("{}.into()", lit.value)),
        Expression::NullLiteral(_) => Ok("serde_json::Value::Null".to_string()),
        Expression::TemplateLiteral(tl) if tl.expressions.is_empty() => {
            let s: String = tl.quasis.iter().map(|q| q.value.raw.as_str()).collect();
            Ok(format!("{}.into()", rust_string_lit(&s)))
        }
        // Dynamic leaf: borrow-serialize. Option<T> -> null when missing —
        // exactly `JSON.stringify([undefined])` -> `[null]`.
        _ => {
            let v = translate_expr(expr, ctx, scope)?;
            match v.ty {
                JsType::Str
                | JsType::OptStr
                | JsType::Num
                | JsType::OptNum
                | JsType::Float
                | JsType::Bool
                | JsType::StrArr
                | JsType::OptStrArr
                | JsType::VecStr
                | JsType::StrArrRef
                | JsType::NumArr
                | JsType::JsonVec
                | JsType::OptJson
                // `Option<&Struct>` serializes to the struct or `null` —
                // projection structs derive Serialize (routes/130 photo
                // literal holds `realnameToken`-shaped optionals).
                | JsType::OptStruct => Ok(format!(
                    "sv(&{})",
                    crate::rust_translator::expr::method_recv(&v.code)
                )),
                // By-reference, like the `json!` macro it replaced — see
                // `object_literal_value`.
                JsType::Json => Ok(format!(
                    "sv(&{})",
                    crate::rust_translator::expr::method_recv(&v.code)
                )),
                JsType::Any | JsType::Struct | JsType::Unit | JsType::OptList => {
                    Ok(format!(
                        "sv(&{})",
                        crate::rust_translator::expr::method_recv(&v.code)
                    ))
                }
                _ => Err(TranslateError::unsupported(
                    "json_lit_runtime_type",
                    format!("element: {}", v.ty.name()),
                )),
            }
        }
    }
}

/// `await <hostCall>(...)` in expression position (if-condition, ternary
/// condition, let-decl, logical operands, return).
///
/// M2-5: backed by the `awaited_host_call` table — each JS library fn has
/// a verified return type (bool/json/num/optstr) recorded from its JS
/// source. A transport error propagates with `?` (matching the JS `throw`
/// path the rquickjs bridge converts to a handler error).
pub(super) fn translate_eval_host_call(
    call: &oxc::ast::ast::CallExpression,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    use crate::rust_translator::env::VarKind;
    const EVAL_HOST: &str = "eval_script";
    if ctx.in_lib.get() {
        return Err(TranslateError::unsupported(
            "eval_intentional",
            "eval(..) inside a lib fn (sync lib bodies cannot await the host primitive)",
        ));
    }
    if call.arguments.len() != 1 {
        return Err(TranslateError::unsupported(
            "eval_arity",
            format!(
                "L{}: eval(..) with {} arguments (expected exactly 1)",
                line_of(ctx.source, call.span.start),
                call.arguments.len()
            ),
        ));
    }
    let Some(arg) = call.arguments[0].as_expression() else {
        return Err(TranslateError::unsupported(
            "eval_arity",
            format!(
                "L{}: eval(..) spread argument",
                line_of(ctx.source, call.span.start)
            ),
        ));
    };
    let script = translate_expr(arg, ctx, scope)?;
    if !matches!(script.ty, JsType::Str | JsType::OptStr) {
        return Err(TranslateError::unsupported(
            "eval_script_type",
            format!(
                "L{}: eval argument is {} (`{}`)",
                line_of(ctx.source, call.span.start),
                script.ty.name(),
                script.code
            ),
        ));
    }

    // Snapshot the JS lexical environment: every visible binding becomes a
    // key in the sandbox object the host injects as globals. Params marshal
    // but are never restored (borrowed bindings in the generated Rust; the
    // corpus's dynamic scripts only read them). A non-param binding without
    // a Value round-trip fails the translation (fail-closed) instead of
    // silently dropping the script's mutations.
    let n = ctx.loop_counter.get();
    ctx.loop_counter.set(n + 1);
    let env_name = format!("__eval_env_{n}");
    let mut env_entries = Vec::new();
    let mut restores = Vec::new();
    for (name, kind) in scope.visible() {
        let is_param = ctx.param_names.borrow().contains(name.as_str());
        let id = ctx.rust_name(&name);
        let get = format!("{}.get({name:?})", env_name);
        let (marshal, restore) = match &kind {
            VarKind::Str => (
                // `json!` accepts both `String` locals and borrowed `&str`
                // params (the route `code` binding is `&str` in the header).
                format!("serde_json::json!({id})"),
                Some(format!(
                    "{id} = {get}.and_then(|v| v.as_str()).unwrap_or(\"\").to_string();"
                )),
            ),
            VarKind::Num => (
                format!("serde_json::json!({id})"),
                Some(format!(
                    "{id} = {get}.and_then(|v| v.as_i64()).unwrap_or(0);"
                )),
            ),
            VarKind::Float => (
                format!("serde_json::json!({id})"),
                Some(format!(
                    "{id} = {get}.and_then(|v| v.as_f64()).unwrap_or(0.0);"
                )),
            ),
            VarKind::Bool => (
                format!("serde_json::Value::Bool({id})"),
                Some(format!(
                    "{id} = {get}.and_then(|v| v.as_bool()).unwrap_or(false);"
                )),
            ),
            VarKind::OptStr => (
                format!(
                    "{id}.as_ref().map(|s| serde_json::Value::String(s.clone())).unwrap_or(serde_json::Value::Null)"
                ),
                Some(format!(
                    "{id} = {get}.and_then(|v| v.as_str()).map(|s| s.to_string());"
                )),
            ),
            VarKind::OptNum => (
                format!("{id}.map(serde_json::Value::from).unwrap_or(serde_json::Value::Null)"),
                Some(format!("{id} = {get}.and_then(|v| v.as_i64());")),
            ),
            VarKind::JsonValue
            | VarKind::Extra
            | VarKind::CardJson
            | VarKind::CardJsonOwned
            | VarKind::JsonLeaf { .. } => (
                format!("{id}.clone()"),
                Some(format!(
                    "{id} = {get}.cloned().unwrap_or(serde_json::Value::Null);"
                )),
            ),
            VarKind::JsonVec => (
                format!("serde_json::Value::Array({id}.clone())"),
                Some(format!(
                    "{id} = {get}.and_then(|v| v.as_array().cloned()).unwrap_or_default();"
                )),
            ),
            VarKind::JsonTextLocal => (
                format!("serde_json::from_str(&{id}).unwrap_or(serde_json::Value::Null)"),
                Some(format!(
                    "{id} = serde_json::to_string({get}.unwrap_or(&serde_json::Value::Null)).unwrap_or_default();"
                )),
            ),
            VarKind::VecStr => (
                format!(
                    "serde_json::Value::Array({id}.iter().map(|s| serde_json::Value::String(s.clone())).collect())"
                ),
                Some(format!(
                    "{id} = {get}.and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();"
                )),
            ),
            other => {
                if is_param {
                    // Uncovered param shapes do not occur today (entry
                    // params are Str/Extra, helper params Str/Num/Json);
                    // snapshotting them is pointless anyway since the
                    // marshal arms above already cover those kinds.
                    let _ = other;
                    continue;
                }
                return Err(TranslateError::unsupported(
                    "eval_env_binding",
                    format!(
                        "L{}: eval(..) — visible binding `{}` has no Value round-trip ({:?})",
                        line_of(ctx.source, call.span.start),
                        name,
                        other
                    ),
                ));
            }
        };
        env_entries.push(format!("{name:?}: {marshal}"));
        if !is_param {
            if let Some(r) = restore {
                restores.push(r);
            }
        }
    }

    let call = format!(
        "host.{EVAL_HOST}(&{}, {env_name})",
        crate::rust_translator::expr::method_recv(&script.code)
    );
    let awaited = match ctx.try_labels.borrow().last().cloned() {
        None => format!("{}.await?", call),
        Some(label) => {
            format!("match {call}.await {{ Ok(__v) => __v, Err(__e) => break '{label} Err(__e) }}")
        }
    };
    let code = format!(
        "{{ let {env_name} = serde_json::json!({{ {} }}); let {env_name} = {awaited}; {} serde_json::Value::Null }}",
        env_entries.join(", "),
        restores.join(" ")
    );
    Ok(JsValue::new(code, JsType::Json))
}

/// N38: pad OMITTED trailing args with the callee's JS DEFAULT parameter
/// values (JSON null when the position has no literal default). Without this
/// a helper like `findLatestByKeyword(list, keywords, timeKey = "at")` called
/// with two args binds its params from the tail and shifts every slot.
pub(super) fn pad_helper_defaults(name: &str, arg_dyn: &mut Vec<String>, ctx: &RouteCtx) {
    let defaults = ctx.helper_defaults.borrow();
    let Some(slots) = defaults.get(name) else {
        return;
    };
    if arg_dyn.len() >= slots.len() {
        return;
    }
    for slot in slots.iter().skip(arg_dyn.len()) {
        arg_dyn.push(
            slot.clone()
                .unwrap_or_else(|| "serde_json::Value::Null".to_string()),
        );
    }
}

/// N1 shared dyn-dispatch tail for the await and non-await helper-call
/// ladders: a sync lib fn body cannot host the by-name dispatch's `.await`
/// (fail closed); a translated rust_fn emits the direct same-tier call;
/// otherwise host.run_fn_dyn dispatches by name. All three yield a
/// Json-typed value.
pub(super) fn lib_dyn_dispatch_tail(
    info: &crate::rust_translator::env::FnLookupInfo,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    arg_dyn: &[String],
) -> Result<JsValue, TranslateError> {
    if ctx.in_lib.get() && !ctx.lib_is_async.get() && info.rust_fn.is_none() {
        return Err(TranslateError::unsupported(
            "lib_sync_dyn_dispatch",
            format!(
                "by-name dispatch of untranslated lib callee `{}`; a sync lib fn body cannot await it (L{})",
                info.unique_name,
                line_of(ctx.source, call.span.start)
            ),
        ));
    }
    if let Some(rust_fn) = &info.rust_fn {
        let fall = fallible_call(
            ctx,
            format!("{}(host, vec![{}])", rust_fn, arg_dyn.join(", ")),
            CalleeErr::CallerChannel,
        );
        // Batch3 write-through: a helper whose body member-writes its Json
        // params returns `[ret, wb0, wb1, ..]` — unwrap the array and assign
        // the slots back into the caller's bindings (JS reference semantics).
        // Only translated (direct-call) helpers take this path; a by-name
        // `run_fn_dyn` callee was never translated and keeps the plain Value
        // contract, so the table and the return shape always agree.
        if let Some(wbs) = ctx.helper_writebacks.get(&info.unique_name) {
            if !wbs.is_empty() {
                return writeback_call_block(fall, call, wbs, ctx, scope);
            }
        }
        return Ok(JsValue::new(fall, JsType::Json));
    }
    Ok(JsValue::new(
        fallible_call(
            ctx,
            format!(
                "host.run_fn_dyn(\"{}\", vec![{}])",
                info.unique_name,
                arg_dyn.join(", ")
            ),
            CalleeErr::RawString,
        ),
        JsType::Json,
    ))
}

pub(super) fn translate_await_expr(
    aw: &AwaitExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    full_expr: &Expression,
) -> Result<JsValue, TranslateError> {
    // X14: every await point is an async boundary (Promise.all joins,
    // awaited host calls, awaited helpers).
    crate::rule_hits::hit("X14");
    if let Expression::CallExpression(call) = &aw.argument {
        // N12: `await Promise.all(<future list>)` — join every boxed future
        // pushed/collected into the list; first error wins (JS semantics).
        if let Expression::StaticMemberExpression(mem) = &call.callee {
            if let Expression::Identifier(p) = &mem.object {
                if p.name.as_str() == "Promise" && mem.property.name.as_str() == "all" {
                    return crate::rust_translator::stmt::translate_promise_all(call, ctx, scope);
                }
            }
        }
        if let Expression::Identifier(id) = &call.callee {
            // N28: `await eval(script)` lowers to the `eval_script` host
            // primitive (the runtime runs the script in a fresh context with
            // the visible bindings injected as globals and returns their
            // final values). Non-awaited eval stays an explicit drop.
            if id.name.as_str() == "eval" {
                return translate_eval_host_call(call, ctx, scope);
            }
            // P1.13: a function DECLARED in this file shadows the host table
            // (JS scoping: the local binding wins). Checked before the table
            // so `routes/172.js`'s own 4-arg `sendSMS` is not rewritten into
            // the 5-arg `send_sms` host entry, and `routes/167.js`'s 2-arg
            // `getTimeoutAndDelay` not into `get_timeout_and_delay`. The call
            // then falls through to nested/helper dispatch below.
            let shadowed = ctx.local_fn_names.contains(id.name.as_str());
            // Host call table (save/pushLog/graphql/golang/...).
            if !shadowed {
                // P3-3c-2: a flipped transport row intercepts BOTH dispatch
                // lanes — the facade (fn_lookup -> lib_facade_call) and this
                // awaited lane — as the same typed call, before any
                // Value-domain marshalling runs.
                if let Some(v) = crate::rust_translator::expr::try_transport_awaited(
                    id.name.as_str(),
                    call,
                    ctx,
                    scope,
                )? {
                    return Ok(v);
                }
                if let Some(spec) = awaited_host_call(id.name.as_str()) {
                    let args = marshal_host_args(&spec, call, ctx, scope)?;
                    // The callee's layer comes from the config: a `lib` entry
                    // becomes `corpus_lib::save(host, ..)`, a primitive stays
                    // `host.save(..)`. `spec.method` is already the rust_name.
                    let code =
                        fallible_call(ctx, layer_call(spec.method, &args), CalleeErr::PlatformJson);
                    // P3-3b: a boundary-struct ret row answers `Option<S_..>` —
                    // the value crosses TYPED (the binding's decl/assign path
                    // declares the boundary slot). Future position has no
                    // resolved value in hand — fail closed.
                    let boundary = crate::host_table::native_fn_by_js(id.name.as_str())
                        .is_some_and(|f| !f.ret_boundary_struct.is_empty());
                    let ty = if boundary {
                        if ctx.future_position.get() {
                            return Err(TranslateError::unsupported(
                                "boundary_ret_future_position",
                                format!(
                                    "L{}: `{}` boundary-struct return in future position",
                                    line_of(ctx.source, call.span.start),
                                    id.name.as_str()
                                ),
                            ));
                        }
                        JsType::OptStruct
                    } else {
                        spec.ret.clone()
                    };
                    return Ok(JsValue::new(code, ty));
                }
                // N22e: an AWAITED call to a name mapped by
                // `[host.call_mappings]` with kind = "host" lowers to the
                // mapped (sync) host fn — `await getUUID()` (routes/47) maps
                // to the `uuid` Rust global. Without this the await path
                // fell through to the symbol-table helper dispatch
                // (`run_fn_dyn("js_util_get_uuid")`), which dangles when the
                // lib fn itself has no Rust body. Consulted AFTER the
                // hardcoded awaited table so those keep priority; only
                // kind = Host is honoured (lib/jsrt/helper mappings have
                // their own await-shaped lowering contracts).
                if let Some(m) = crate::host_table::call_mapping(id.name.as_str()) {
                    if matches!(m.kind, crate::host_table::CallKind::Host) {
                        if let Some(v) = translate_call_mapping(id.name.as_str(), call, ctx, scope)?
                        {
                            return Ok(v);
                        }
                    }
                }
            }
            // acceptFailHandler(code, order, failRemark) — corpus AI module:
            // matches the failure strategy for an order and returns the route
            // struct. The callee returns a `Route` directly (not a JSON value),
            // so the args need custom marshalling and the call stays outside
            // the table; the layer still comes from the config.
            // Usage is always `return (await acceptFailHandler(...))` — the
            // Struct JsType flows through the normal return path.
            if id.name.as_str() == "acceptFailHandler" {
                let args = marshal_accept_fail_args(call, ctx, scope)?;
                return Ok(JsValue::new(
                    fallible_call(
                        ctx,
                        layer_call("accept_fail_handler", &args),
                        CalleeErr::PlatformJson,
                    ),
                    JsType::Struct,
                ));
            }
            // crmRefund(code, accnbr, name, remark, bankname, bankacc, flow)
            // — corpus pay module: complex refund logic returning the route
            // struct. Like acceptFailHandler, the Host method returns it
            // directly. All args are Str/OptStr (projection fields);
            // flow is `order.flags?.flow` — also OptStr (schema: String).
            if id.name.as_str() == "crmRefund" {
                let mut args = Vec::with_capacity(7);
                for (i, name) in [
                    "code", "accnbr", "name", "remark", "bankname", "bankacc", "flow",
                ]
                .iter()
                .enumerate()
                {
                    let arg = call
                        .arguments
                        .get(i)
                        .and_then(|a| a.as_expression())
                        .ok_or_else(|| {
                            TranslateError::unsupported(
                                "crm_refund_args",
                                format!("arg {} ({}) missing", i, name),
                            )
                        })?;
                    let v = translate_expr(arg, ctx, scope)?;
                    match v.ty {
                        JsType::Str | JsType::OptStr => {
                            args.push(v.str_ref_arg());
                        }
                        _ => {
                            return Err(TranslateError::unsupported(
                                "crm_refund_arg_type",
                                format!("arg {} ({}): {}", i, name, v.ty.name()),
                            ));
                        }
                    }
                }
                return Ok(JsValue::new(
                    fallible_call(
                        ctx,
                        layer_call("crm_refund", &args),
                        CalleeErr::PlatformJson,
                    ),
                    JsType::Struct,
                ));
            }
            // Local variable call: `await isSaved()` where isSaved was
            // inlined from `const isSaved = async () => await save(...)`.
            // The variable already holds the result — return it directly.
            if call.arguments.is_empty() {
                if let Some(kind) = scope.lookup(id.name.as_str()) {
                    let ty = match kind {
                        VarKind::Bool => JsType::Bool,
                        VarKind::Num => JsType::Num,
                        VarKind::Str => JsType::Str,
                        VarKind::OptStr => JsType::OptStr,
                        VarKind::JsonValue => JsType::Json,
                        VarKind::Opaque => JsType::Json,
                        _ => {
                            return Err(TranslateError::unsupported(
                                "await_local_call_type",
                                format!("await {}() : {:?}", id.name, kind),
                            ));
                        }
                    };
                    return Ok(JsValue::new(ctx.rust_name(id.name.as_str()), ty));
                }
            }
            // --- P1b: helper dispatch via host.run_fn_dyn ---
            // After all host-call-table / special-case / local-variable checks
            // miss, check if the callee is a known function (local helper or
            // resolved import) in the symbol table. If so, marshal args to
            // JSON values (zero-text) and dispatch via `host.run_fn_dyn` (or a
            // P5a same-tier direct call).
            // Hoisted nested fn (`function subMain() {...}` inside this fn):
            // a same-file Rust fn whose signature carries the captured free
            // variables as trailing args.
            if let Some(binding) = ctx.lookup_nested(id.name.as_str()) {
                let emitted = emit_nested_call(call, &binding, ctx, scope, full_expr)?;
                let fall = fallible_call(ctx, emitted, CalleeErr::CallerChannel);
                // Batch3 write-through: the hoisted fn's returns carry its
                // mutated Json params — unwrap and assign them back.
                // N48-2c: mutated CAPTURES ride the same returns (see the
                // non-await twin in expr::call::translate_call).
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
            if let Some(info) = ctx.fn_lookup.get(id.name.as_str()) {
                // A `host_cb_ref` mapping reached in await position — the JS
                // source passes a fn by reference and the await is a no-op on
                // the Host call. Same emitter as the plain call ladder.
                if let Some(m) = crate::host_table::call_mapping(id.name.as_str()) {
                    if m.kind == crate::host_table::CallKind::HostCbRef {
                        return emit_host_cb_ref(m, call, ctx, scope);
                    }
                }
                // L4: awaiting a NON-async local helper is legal JS (`await
                // subMain()` — the await is a no-op on the plain value). The
                // unified Rust helper signature is async regardless, so the
                // dispatch below is identical for both shapes.
                {
                    // B2: a lib-layer helper (a `layer = "lib"` native row)
                    // calls through the corpus_lib facade — run_fn_dyn cannot
                    // dispatch it (no entry body, no dispatch name).
                    // P1.13 extension: a fn DECLARED in this file also shadows
                    // the lib facade (create_sms.js declares its own 2-arg
                    // `insertStep`; the order_data.js lib row is 4-arg) —
                    // same JS scoping rule as the host-table check above.
                    // INSIDE a lib fn body the shadowing exception does NOT
                    // apply: the lib body's file declares the row's own name
                    // (async.js declares `save`), and its self-recursive
                    // calls must stay on the facade (run_fn_dyn has no arm
                    // for lib rows).
                    if !shadowed || ctx.in_lib.get() {
                        if let Some(v) = lib_facade_call(id.name.as_str(), call, ctx, scope)? {
                            return Ok(v);
                        }
                    }
                    let (arg_dyn, fn_ref) = marshal_fn_args(call, ctx, scope, full_expr)?;
                    if let Some(fn_name) = fn_ref {
                        return Err(TranslateError::unsupported(
                            "fn_reference_arg",
                            format!("fn `{}` passed as arg to `{}`", fn_name, id.name.as_str()),
                        ));
                    }
                    let mut arg_dyn = arg_dyn;
                    pad_helper_defaults(id.name.as_str(), &mut arg_dyn, ctx);
                    // P5a: same-tier direct call. The helper was
                    // Rust-translated with the unified signature
                    // `fn helper_<unique>(host, Vec<serde_json::Value>)`, so call it
                    // directly — no by-name `host.run_fn_dyn` lookup, no
                    // engine/compile step.
                    // Batch 10: the direct-call path appends the callee's
                    // entry-scope captures as trailing args; the by-name path
                    // deliberately does not — a callee that needs captures
                    // only ever takes the direct path (see the tier-pass
                    // capture guard).
                    let is_rust_direct = info.rust_fn.is_some();
                    if is_rust_direct {
                        append_capture_args(&mut arg_dyn, &info.unique_name, ctx, scope);
                    }
                    return lib_dyn_dispatch_tail(info, call, ctx, scope, &arg_dyn);
                    // (direct same-tier call / by-name dispatch now live in lib_dyn_dispatch_tail)
                    // direct same-tier call and by-name dispatch tail now live in
                    // lib_dyn_dispatch_tail (extracted dedup; see above).
                }
            }
        }
    }
    Err(TranslateError::unsupported(
        "await_expression_position",
        snippet(ctx, full_expr),
    ))
}

/// The save input as a `String`-typed expression (template or literal).
/// save inputs are the big GraphQL-ish payload templates — always strings.
/// (pub: stmt.rs reuses it for `let x = await save(...)` and expression
/// statements.)
pub(crate) fn save_input_value(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let second = call
        .arguments
        .get(1)
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("save_arg_form", "input arg"))?;
    let v = translate_expr(second, ctx, scope)?;
    match v.ty {
        JsType::Str => Ok(v),
        _ => Err(TranslateError::unsupported(
            "save_input_dynamic",
            format!("input type: {}", v.ty.name()),
        )),
    }
}

/// Marshal helper-call arguments into `serde_json::Value` expressions
/// (shared by the await and non-await helper-dispatch paths).
///
/// - A bare identifier bound to a projection struct (the `order` from
///   load()) is a strongly-typed Rust value; serialize the struct itself —
///   a helper invoked by name receives the raw JSON object.
/// - A bare identifier NOT in scope but known as a fn is a function
///   REFERENCE argument (`verifyFuncTemplate(verify, req)`); it cannot
///   cross tiers as a value — reported as `fn_reference_arg` so the stats
///   separate it from unknown fns.
///
/// Returns the JSON-value arg expressions and, if encountered, the offending
/// fn-reference name.
pub(super) fn marshal_fn_args<'a>(
    call: &CallExpression<'a>,
    ctx: &RouteCtx,
    scope: &Scope,
    full_expr: &Expression<'_>,
) -> Result<(Vec<String>, Option<&'a str>), TranslateError> {
    let mut fn_ref_arg: Option<&'a str> = None;
    let mut arg_dyn = Vec::with_capacity(call.arguments.len());
    for arg in &call.arguments {
        let Some(expr) = arg.as_expression() else {
            return Err(TranslateError::unsupported(
                "run_fn_spread_arg",
                snippet(ctx, full_expr),
            ));
        };
        if let Expression::Identifier(arg_id) = expr {
            if let Some(VarKind::Projection { .. }) = scope.lookup(arg_id.name.as_str()) {
                // B5d pass 8: serialize by MOVE when the borrow/use
                // analysis proves the identifier is dead after this whole
                // call (clippy needless_borrow's move-safe case); the `&`
                // stays otherwise — the root struct is typically read
                // again by later chains in the same body.
                let val = if crate::rust_translator::stmt::ident_dead_after(
                    &ctx.ident_ref_spans.borrow(),
                    arg_id.name.as_str(),
                    call.span.end,
                ) {
                    arg_id.name.as_str().to_string()
                } else {
                    format!("&{}", arg_id.name)
                };
                arg_dyn.push(format!(
                    "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
                    val
                ));
                continue;
            }
            if scope.lookup(arg_id.name.as_str()).is_none()
                && ctx.fn_lookup.contains_key(arg_id.name.as_str())
            {
                fn_ref_arg = Some(arg_id.name.as_str());
                break;
            }
        }
        let v = translate_expr(expr, ctx, scope)?;
        arg_dyn.push(v.to_value_expr());
    }
    Ok((arg_dyn, fn_ref_arg))
}

/// Emit a direct call to a hoisted nested fn. The JS arguments marshal to
/// JSON values; omitted trailing JS params are padded with null (JS
/// `undefined`); then the captured free variables are appended in the binding
/// order, each read from a local of the same name when available, otherwise
/// from the prelude constants / host equivalent.
/// N19: fold a thunk-combinator call into an `if` / `map` block.
///
/// `tempFuncIf(cond, () => frag)` → `if cond { (frag) } else { String::new() }`
/// `tempFuncList(arr, (item) => frag)` → the fragments joined with ""
///
/// Both are lazily evaluated exactly like the JS originals (the thunk runs
/// only when the branch is taken / for every element). The callback must be
/// a single-expression arrow without `await` — anything else keeps the
/// normal path (fail-closed, never a wrong translation).
pub(super) fn translate_thunk_combinator_call(
    kind: crate::rust_translator::env::ThunkKind,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    use crate::rust_translator::env::ThunkKind;
    let args: Vec<&Expression<'_>> = call
        .arguments
        .iter()
        .filter_map(|a| a.as_expression())
        .collect();
    // N24 FixReplace has its own (3-arg, block-callback) shape below.
    let mut arrow: Option<&ArrowFunctionExpression<'_>> = None;
    if kind != ThunkKind::FixReplace {
        if args.len() != 2 {
            return Err(TranslateError::unsupported(
                "thunk_combinator_call",
                format!("{} args", args.len()),
            ));
        }
        // The callback must be a plain (non-async) arrow with an EXPRESSION body.
        let Expression::ArrowFunctionExpression(a) = args[1] else {
            return Err(TranslateError::unsupported(
                "thunk_combinator_call",
                "callback is not an arrow function",
            ));
        };
        if a.r#async {
            return Err(TranslateError::unsupported(
                "thunk_combinator_call",
                "async callback",
            ));
        }
        if a.body.as_expression().is_none() {
            return Err(TranslateError::unsupported(
                "thunk_combinator_call",
                "callback body is a block",
            ));
        }
        arrow = Some(a);
    }
    match kind {
        ThunkKind::If => {
            let arrow = arrow.expect("checked above for the If/List kinds");
            let body_expr = arrow
                .body
                .as_expression()
                .expect("checked above for the If/List kinds");
            // The condition is the FIRST argument; the thunk body is the
            // callback's expression.
            let cond = translate_expr(args[0], ctx, scope)?;
            let frag = translate_arrow_expression_body(body_expr, ctx, scope)?;
            Ok(JsValue::new(
                format!(
                    "(if {} {{ {} }} else {{ String::new() }})",
                    crate::rust_translator::expr::unwrap_cond_parens(&cond.truthy()),
                    crate::rust_translator::expr::unwrap_outer_parens(&frag)
                ),
                JsType::Str,
            ))
        }
        ThunkKind::List => {
            let arrow = arrow.expect("checked above for the If/List kinds");
            let body_expr = arrow
                .body
                .as_expression()
                .expect("checked above for the If/List kinds");
            // The array is the FIRST argument; the callback takes ONE
            // parameter (the element).
            let param_names: Vec<String> = arrow
                .params
                .items
                .iter()
                .filter_map(|p| p.pattern.get_identifier_name())
                .map(|n| n.to_string())
                .collect();
            if param_names.len() != 1 {
                return Err(TranslateError::unsupported(
                    "thunk_combinator_call",
                    format!("callback takes {} params", param_names.len()),
                ));
            }
            let arr = translate_expr(args[0], ctx, scope)?;
            let param = ctx.rust_name(&param_names[0]);
            // The LIST combinator always walks a JSON ARRAY: the corpus'
            // `tempFuncList(params["号码类型"], (item) => ...)` receives a
            // JSON list whose STATIC type is a string leaf (the leaf is
            // read as text), so the element is bound as a JSON value and the
            // array is read through the JSON path.
            let mut elem_scope = scope.clone();
            elem_scope.push();
            elem_scope.declare(&param_names[0], VarKind::CardJsonOwned);
            let frag = translate_arrow_expression_body(body_expr, ctx, &elem_scope)?;
            let frag = format!("({}).to_string()", frag);
            // The array VALUE: a JSON array, read through the JSON path. A
            // string leaf holds the JSON text of the list, so it is parsed.
            let arr_value = match arr.ty {
                crate::rust_translator::jsvalue::JsType::Json
                | crate::rust_translator::jsvalue::JsType::OptJson => {
                    format!("({}).as_array().cloned().unwrap_or_default()", arr.code)
                }
                crate::rust_translator::jsvalue::JsType::OptStr => format!(
                    "serde_json::from_str::<serde_json::Value>({}).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default()",
                    arr.unwrap_str_or_empty()
                ),
                crate::rust_translator::jsvalue::JsType::Str => format!(
                    "serde_json::from_str::<serde_json::Value>(&({c})).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default()",
                    c = arr.code
                ),
                crate::rust_translator::jsvalue::JsType::JsonVec => {
                    format!(
                        "({}).iter().cloned().collect::<Vec<serde_json::Value>>()",
                        arr.code
                    )
                }
                _ => {
                    return Err(TranslateError::unsupported(
                        "thunk_combinator_call",
                        format!("array operand: {}", arr.ty.name()),
                    ));
                }
            };
            Ok(JsValue::new(
                format!(
                    "({arr}).into_iter().map(|{p}| {frag}).collect::<Vec<String>>().join(\"\")",
                    arr = arr_value,
                    p = param,
                    frag = frag
                ),
                JsType::Str,
            ))
        }
        crate::rust_translator::env::ThunkKind::FixReplace => {
            // N24: `loopReplace(text, regx, fn)` — args (subject, regex,
            // callback). The regex lowers through the ordinary string
            // translation (a regex literal IS its pattern source); the
            // callback reuses the replace-callback shapes (arrow block or
            // `function` expression, routes/118 passes arrows).
            if args.len() != 3 {
                return Err(TranslateError::unsupported(
                    "thunk_combinator_call",
                    format!("fix-replace takes 3 args, got {}", args.len()),
                ));
            }
            let subject = translate_expr(args[0], ctx, scope)?;
            let subject = match subject.ty {
                JsType::Str | JsType::VecStrElem => subject.code,
                JsType::OptStr => subject.unwrap_str_or_empty(),
                JsType::Json => {
                    format!("{}.as_str().unwrap_or(\"\")", subject.code)
                }
                _ => {
                    return Err(TranslateError::unsupported(
                        "thunk_combinator_call",
                        format!("fix-replace subject: {}", subject.ty.name()),
                    ));
                }
            };
            let re = translate_expr(args[1], ctx, scope)?;
            if re.ty != JsType::Str {
                return Err(TranslateError::unsupported(
                    "thunk_combinator_call",
                    format!("fix-replace pattern: {}", re.ty.name()),
                ));
            }
            let Some(cb) = regex::translate_replace_cb(args[2]) else {
                return Err(TranslateError::unsupported(
                    "thunk_combinator_call",
                    "fix-replace callback is not a sync function/arrow",
                ));
            };
            regex::translate_regex_replace_fixpoint(&subject, &re.code, &cb, ctx, scope)
        }
    }
}
