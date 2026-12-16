//! The string/JSON/array method-call dispatcher: every `recv.method(..)` site that
//! is not a host call or a builtin constructor routes through here. Pure move
//! from expr.rs; the family helpers it calls stay via `use super::*`.
use super::*;

pub(super) fn translate_method_call(
    recv: &JsValue,
    method: &str,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // R1 (`Value` consumption path): a method called on a receiver the
    // translator could only type as a JSON value. JS still runs `s.trim()`
    // on it — the value IS a string at runtime. Coerce once here instead of
    // teaching every string method a separate `Value` arm.
    let coerced;
    let recv = match json_receiver_coercion(recv, method) {
        Some(v) => {
            coerced = v;
            &coerced
        }
        None => recv,
    };
    // N22b: promise continuation `host_call(..).then(resp => { .. })` — the
    // ONLY corpus form (routes/43 `golang("business_order_notify", req)
    // .then(resp => { debug(..) })`, fire-and-forget). The receiver
    // translation already awaited the host call (async host calls emit
    // `.await?` in value position), so the continuation lowers to
    // sequential statements: `{ let <resp> = <recv>; <cb stmts> }`. The
    // callback's own result is discarded (the corpus callback is Unit — a
    // debug log; JS would feed it down the chain, which nothing consumes).
    if method == "then" {
        if let Some(Expression::ArrowFunctionExpression(arrow)) =
            args.first().and_then(|a| a.as_expression())
        {
            let js_param = arrow
                .params
                .items
                .first()
                .and_then(|p| p.pattern.get_identifier_name())
                .map(|n| n.to_string())
                .ok_or_else(|| {
                    TranslateError::unsupported(
                        "then_cb_param",
                        "callback param is not an identifier",
                    )
                })?;
            let mut cb_scope = scope.clone();
            cb_scope.push();
            cb_scope.declare(&js_param, VarKind::JsonValue);
            let mut parts: Vec<String> = vec![format!(
                // Decl-RHS slot: the awaited receiver drops its needless
                // outer parens (clippy unused_parens around assigned value).
                "let {}: serde_json::Value = {};",
                ctx.rust_name(&js_param),
                crate::rust_translator::expr::unwrap_outer_parens(&recv.code)
            )];
            if let Some(body) = arrow.get_function_body() {
                for s in &body.statements {
                    let code =
                        crate::rust_translator::stmt::translate_stmt(s, ctx, &mut cb_scope, &None)?;
                    parts.push(code.trim().to_string());
                }
            } else if let Some(e) = arrow.get_expression() {
                let v = translate_expr(e, ctx, &cb_scope)?;
                parts.push(format!(
                    "let _ = {};",
                    crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                ));
            }
            return Ok(JsValue::new(
                format!("{{ {} }}", parts.join(" ")),
                JsType::Unit,
            ));
        }
    }
    // --- Regex-literal methods -------------------------------------------
    // A JS regex literal translates to a plain string (its pattern source);
    // the host layer exposes the operations as string-pattern functions.
    // Two argument positions occur in the corpus:
    //   receiver position:  /re/.test(s)
    //   argument position:  s.match(/re/) / s.replace(/re/, r) / s.split(/re/)
    // plus the local-holding form `let re = /x/; re.test(s)` (the local is
    // an ordinary string, so `.test` on any string receiver is routed).

    // Arg-position: the receiver is the SUBJECT string.
    if let Some(re) = regex::regex_pattern_arg(args, 0, ctx, scope) {
        match method {
            // `s.match(/re/)` — receiver is the subject.
            "match" => {
                // str_ref_arg: &str-shaped receivers pass BARE, an owned
                // String keeps the load-bearing `&` (the old unconditional
                // `&{subject}` re-borrowed references — clippy needless_borrow).
                let subject = recv.str_ref_arg();
                // N24: the `g`-flag form returns EVERY whole match (JS
                // `s.match(/re/g)` → array of matches, no groups, null when
                // nothing matched), not the first-captures array.
                let is_global = match args[0].as_expression() {
                    Some(Expression::RegExpLiteral(lit)) => {
                        lit.regex.flags.contains(RegExpFlags::G)
                    }
                    Some(Expression::Identifier(id)) => {
                        ctx.regex_global_locals.borrow().contains(id.name.as_str())
                    }
                    _ => false,
                };
                let prim = if is_global {
                    "regex_match_all"
                } else {
                    "regex_match"
                };
                return Ok(JsValue::new(
                    layer_call(prim, &[subject, regex::pattern_arg(&re)]),
                    JsType::OptJson,
                ));
            }
            // `s.replace(/re/, r)` — receiver is the subject.
            "replace" => {
                if args.len() != 2 {
                    return Err(TranslateError::unsupported(
                        "regex_replace_args",
                        "replace(regex, repl) needs 2 arguments",
                    ));
                }
                // N20 机制C: fn-form replacement (`raw.replace(re, (m, p1,
                // p2) => ..)`) — lower to an INLINE `regex::Regex::replace_all`
                // with a translated closure. The corpus crate depends on
                // the `regex` crate directly, so no Host-trait plumbing is
                // needed; the invalid-pattern degradation matches jsrt
                // (`replace` returns the subject unchanged).
                if let Some(cb) = args[1]
                    .as_expression()
                    .and_then(regex::translate_replace_cb)
                {
                    return regex::translate_regex_replace_fn(recv, &re, &cb, ctx, scope);
                }
                let subject = recv.str_ref_arg();
                let repl = args[1]
                    .as_expression()
                    .map(|e| translate_expr(e, ctx, scope))
                    .transpose()?
                    .ok_or_else(|| {
                        TranslateError::unsupported("regex_replace_arg", "needs a replacement")
                    })?;
                // A fn-form replacement is not supported at this layer (the
                // Rust tier has no callback plumbing for it) — this JsType
                // guard rejects it here so the fn fails cleanly.
                // str_ref_arg: same &str-shape discrimination as the subject.
                let repl = repl.str_ref_arg();
                return Ok(JsValue::new(
                    layer_call("regex_replace", &[subject, regex::pattern_arg(&re), repl]),
                    JsType::Str,
                ));
            }
            // `s.split(/re/)` — receiver is the subject.
            "split" => {
                let subject = recv.str_ref_arg();
                return Ok(JsValue::new(
                    layer_call("regex_split", &[subject, regex::pattern_arg(&re)]),
                    JsType::VecStr,
                ));
            }
            _ => {}
        }
    }

    // Receiver-position `.test(s)`: the regex is the callee's object. Covers
    // both `/re/.test(s)` (literal receiver) and `re.test(s)` where `re` is
    // a local that was assigned a regex literal or a pattern string — the
    // corpus only ever calls `.test` with a regex on the left-hand side, and
    // String.prototype has no `test`, so this is unambiguous.
    if method == "test" {
        if let Some(subject) = args.first().and_then(|a| a.as_expression()) {
            let subject = translate_expr(subject, ctx, scope)?;
            // str_ref_arg: &str-shaped subjects pass BARE; an owned String
            // keeps the load-bearing `&`.
            let subject = subject.str_ref_arg();
            return Ok(JsValue::new(
                layer_call("regex_test", &[subject, regex::pattern_arg(&recv.code)]),
                JsType::Bool,
            ));
        }
    }

    // --- Array search methods with arrow predicates ----------------------
    // find: / first element matching predicate, or undefined   -> Option<elem>
    // some: any element matches                    -> bool
    // every: all elements match (empty array -> true) -> bool
    // filter: all matching elements                -> list of same shape
    // findIndex: index of first match, or -1       -> Num (i64)
    match method {
        "find" | "some" | "every" | "filter" | "findIndex" => {
            return translate_array_search(recv, method, args, ctx, scope);
        }
        // map / flatMap: element-wise transform. The result keeps the
        // receiver's element shape — a Vec<Value> (JsonVec), Vec<String>
        // (VecStr) or a Vec of the mapped leaf type.
        "map" | "flatMap" => return translate_array_map(recv, method, args, ctx, scope),
        // reduce: two shapes. The concat fold
        // (`xs.reduce((acc, item) => acc.concat(item.list || []), [])`)
        // lowers to flatMap; any other reducer goes through the numeric
        // fold (logistics_reserve `product.reduce((a, b) => i + j, 0)`).
        "reduce" => {
            let concat_shape =
                args.first()
                    .and_then(|a| a.as_expression())
                    .is_some_and(|e| match e {
                        Expression::ArrowFunctionExpression(arrow) => {
                            arrow.get_expression().is_some_and(|b| match b {
                                Expression::CallExpression(c) => matches!(
                                    &c.callee,
                                    Expression::StaticMemberExpression(m)
                                        if m.property.name.as_str() == "concat"
                                ),
                                _ => false,
                            })
                        }
                        _ => false,
                    });
            if concat_shape {
                return translate_array_reduce_concat(recv, args, ctx, scope);
            }
            // N22: a JSON fold — the init argument is a dynamic JSON value
            // (remind_task getNestedValue:
            // `path.split('.').reduce((o, k) => o?.[k] .., obj)`). The
            // numeric fold below requires a Num init and rejects otherwise.
            // N38 (routes/164 findLatestByKeyword): `reduce(.., null)` over
            // a dynamic-JSON array — the accumulator is a Value seeded with
            // JSON null. Lowered to a loop (the reducer may await hoisted
            // helpers).
            if let Some(init_e) = args.get(1).and_then(|a| a.as_expression()) {
                if matches!(init_e, Expression::NullLiteral(_)) {
                    return translate_array_reduce_json_null(recv, args, ctx, scope);
                }
            }
            if let Some(init_e) = args.get(1).and_then(|a| a.as_expression()) {
                let init_v = translate_expr(init_e, ctx, scope)?;
                if matches!(init_v.ty, JsType::Json | JsType::OptJson) {
                    return translate_array_reduce_json(recv, args, ctx, scope, init_v);
                }
                return translate_array_reduce_fold_with(recv, args, ctx, scope, Some(init_v));
            }
            return translate_array_reduce_fold(recv, args, ctx, scope);
        }
        // sort: in-place in JS and returns the same array; model as a
        // block expression (clone + sort_by + yield) keeping VecStr.
        "sort" => return translate_vec_sort(recv, method, args, ctx, scope),
        // concat: `a.concat(b)` — a new array of both. `routes/22.js`
        // accumulates `reqCodes = reqCodes.concat(reqCode.split(','))`, i.e.
        // a Vec<String> joined with another Vec<String>. Element types must
        // agree; anything else (a scalar arg, a Value array) is rejected
        // rather than guessed at.
        "concat" => return translate_vec_concat(recv, args, ctx, scope),
        // `xs.flat()` — Array.prototype.flat, depth 1 (the omitted-argument
        // default): each array element splices its contents in one level,
        // non-array elements pass through verbatim. The corpus receiver is
        // always the Value-domain list — `(resp.rows || []).flat()`, ai.js
        // getAIOfferList (task-164) — so a typed Vec<String> receiver has
        // no nested elements to splice at all and is not an arm.
        // `flat(n)` (a spelled depth) is NOT lowered: rejected here, the
        // jsrt helper is depth-1 only.
        "flat" if args.is_empty() => {
            let src = match &recv.ty {
                JsType::Json => method_recv(&recv.code).to_string(),
                // A JSON-chain leaf read / optional list: absent becomes
                // Null, whose lenient flat IS the empty array — exactly the
                // `|| []` default the JS source always wraps the receiver
                // in (see jsrt::misc::flat).
                JsType::OptJson | JsType::OptStr | JsType::Any => {
                    recv.json_leaf_truthy.clone().unwrap_or_else(|| {
                        format!(
                            "{}.as_ref().map_or(serde_json::Value::Null, |v| v.clone())",
                            recv.code
                        )
                    })
                }
                other => {
                    return Err(TranslateError::unsupported(
                        "method_flat",
                        format!("recv type: {}", other.name()),
                    ));
                }
            };
            return Ok(JsValue::new(
                format!("js2rust_bridge::jsrt::misc::flat(&{src})"),
                JsType::Json,
            ));
        }
        _ => {}
    }

    // toString(radix) — number in the given base. Corpus radices: 16 (hex
    // building in toHexOwned / routes/46 uuid hex) and 36 (generateUUID in
    // routes/91 — `Date.now().toString(36) + '-' +
    // Math.random().toString(36).substring(2, 15)`).
    if method == "toString" && !args.is_empty() {
        return mc_to_string_radix(recv, args);
    }

    // N21/G9: `toLocaleString()` is `toString()` with a locale argument
    // the corpus never passes (`beginTime.toLocaleString()`, routes/168.js).
    if args.is_empty() && method == "toLocaleString" {
        return mc_to_locale_string(recv);
    }

    // Zero-arg methods: toString on Option/number/bool locals.
    if args.is_empty() && method == "toString" {
        return mc_to_string_zero_arg(recv);
    }

    // indexOf — JS String.prototype.indexOf(needle) -> i64 (-1 when absent).
    // Numbers coerce via StringBuilder/Display: JS ToString, but for the
    // corpus the needle is always a string.
    if method == "indexOf" {
        return mc_index_of(recv, args, ctx, scope);
    }
    // Other zero-arg methods: fall through to the eager arg0 fetch,
    // which reports missing_argument with the right index.

    // Non-arrow methods: translate arg0 eagerly — BUT only when args is
    // non-empty AND the method is not "push" (push handles SpreadElement
    // arguments itself and never uses arg0). Zero-arg methods that are
    // handled in the match below (trim, getTime via date interception,
    // etc.) must not trigger a missing_argument error here. When args is
    // empty, create a placeholder arg0 that the downstream match will
    // never use (all zero-arg branches ignore arg0).
    let arg0 = if args.is_empty() || method == "push" {
        JsValue::new("/* no args */".to_string(), JsType::Any)
    } else {
        arg_expr(args, 0, ctx, scope)?
    };

    // `starts_with` / `ends_with` take a Pattern: a `String` needle does not
    // implement it, only `&str` does (`&String` derefs). Coerce like
    // `includes` below — the corpus passes for-of Str elements, literals and
    // OptStr params alike.

    match method {
        // N18a: a closure element over `Vec<String>` (`filter(item =>
        // item.startsWith("master"))`, routes/59;
        // create_order::preVerifyLyhzqAttachmentStrategy) is a `&String`
        // borrow — read it through `AsRef::<str>`.
        "endsWith" | "startsWith" if recv.ty == JsType::VecStrElem => {
            let rust_m = if method == "endsWith" {
                "ends_with"
            } else {
                "starts_with"
            };
            Ok(JsValue::new(
                format!(
                    "AsRef::<str>::as_ref({}).{}({})",
                    recv.code,
                    rust_m,
                    str_needle(&arg0)
                ),
                JsType::Bool,
            ))
        }
        "endsWith" => mc_ends_with(recv, &arg0),
        "startsWith" => mc_starts_with(recv, &arg0),
        "lastIndexOf" => mc_last_index_of(recv, &arg0),
        "includes" => mc_includes(recv, &arg0),
        "length" => mc_length(recv),
        // S1 anchor (emitted): ES 24.1.3.9 Map.prototype.has — key presence
        // over the entry vec (StrMap/JsonMap; Set.has is the same membership).
        // S1 anchor (emitted): ES 24.2.4.8 Set.prototype.has — membership on
        // the deduped Vec<String> (String equality, insertion order kept).
        "has" => mc_has(recv, args, ctx, scope, &arg0),
        // N17f: `obj.hasOwnProperty(k)` on a dynamic-JSON object — key
        // presence test (util.js isIDCard: `ZoneNum.hasOwnProperty(zoneCode)`).
        // JS coerces the key to a string (a number becomes "254"), so a Num
        // argument renders via to_string(); a string argument passes through.
        "hasOwnProperty" => match recv.ty {
            JsType::Json | JsType::Any => {
                let key = match arg0.ty {
                    JsType::Num | JsType::Float => format!("({}).to_string()", arg0.code),
                    _ => str_needle(&arg0),
                };
                // S1 anchor (emitted): ES 20.1.3.2 hasOwnProperty — key
                // presence on a JSON object (`get(k).is_some()`); ES coerces
                // the key to a property-key string (Num/Float via to_string).
                Ok(JsValue::new(
                    format!("({}).get({}).is_some()", recv.code, key),
                    JsType::Bool,
                ))
            }
            _ => Err(TranslateError::unsupported(
                "method_hasOwnProperty",
                format!("recv type: {}", recv.ty.name()),
            )),
        },
        // `map.keys()` — the key column of the entry vec, in insertion order
        // (`new Set(map.keys())` dedups it). `Object.keys(x)` is a separate
        // static-function path and is unaffected.
        "keys" if recv.ty == JsType::StrMap => Ok(JsValue::new(
            format!(
                "{}.iter().map(|(k, _)| k.clone()).collect::<Vec<String>>()",
                recv.code
            ),
            JsType::VecStr,
        )),
        // `map.values()` — the value column of the entry vec, in insertion
        // order. Feeds `new Set(map.values())` (a deduped string set), so the
        // result is a plain owned string list.
        "values" if recv.ty == JsType::StrMap => Ok(JsValue::new(
            format!(
                "{}.iter().map(|(_, v)| v.clone()).collect::<Vec<String>>()",
                recv.code
            ),
            JsType::VecStr,
        )),
        // S1 anchor (emitted): ES 24.1.3.11 Map.prototype.set — upsert on
        // the entry vec, insertion order kept.
        "set" if recv.ty == JsType::JsonMap => mc_set_json_map(recv, args, ctx, scope),
        "set" => {
            // JS `map.set(k, v)` — upsert. The expression value is the map
            // itself in JS; every corpus call site is statement-position.
            if recv.ty != JsType::StrMap {
                return Err(TranslateError::unsupported(
                    "method_set",
                    format!("recv type: {}", recv.ty.name()),
                ));
            }
            let vals = call_args_to_owned_strings(args, ctx, scope)?;
            if vals.len() != 2 {
                return Err(TranslateError::unsupported(
                    "method_set_arity",
                    format!("{} args", vals.len()),
                ));
            }
            Ok(JsValue::new(
                format!(
                    "{{ let __k = {k}; let __v = {v}; if let Some(__e) = {m}.iter_mut().find(|(k, _)| *k == __k) {{ __e.1 = __v; }} else {{ {m}.push((__k, __v)); }} }}",
                    k = vals[0],
                    v = vals[1],
                    m = recv.code
                ),
                JsType::Unit,
            ))
        }
        // S1 anchor (emitted): ES 24.1.3.6 Map.prototype.get — Option<String>
        // (missing key = undefined); the JsonMap variant yields OptJson.
        "get" if recv.ty == JsType::JsonMap => {
            // N20: `map.get(k)` on a JSON-value map — Option<Value>
            // (missing key = undefined = None). Comparisons against null
            // ride the existing (OptJson, Any) strict-eq arm.
            let vals = call_args_to_owned_strings(args, ctx, scope)?;
            let k = vals.first().cloned().unwrap_or_else(|| "\"\"".to_string());
            Ok(JsValue::new(
                format!(
                    "({}.iter().find(|(k, _)| *k == {}).map(|(_, v)| v.clone()))",
                    recv.code, k
                ),
                JsType::OptJson,
            ))
        }
        // N22: `map.values()` / `map.keys()` — the corpus feeds them into
        // `new Set(..)` (control_query_nums `new Set(map.values())`).
        // Values are dynamic JSON leaves: a non-string value contributes ""
        // (the JS stringification of an object would differ, but the corpus
        // values are always string leaves — lanId). Keys are owned strings.
        // S1 anchor (emitted): ES 24.1.3.13 Map.prototype.values — the value
        // column, insertion order (feeds new Set(..) dedup).
        "values" if recv.ty == JsType::JsonMap => Ok(JsValue::new(
            format!(
                "({}).iter().map(|(_, v)| v.as_str().unwrap_or(\"\").to_string()).collect::<Vec<String>>()",
                recv.code
            ),
            JsType::VecStr,
        )),
        // S1 anchor (emitted): ES 24.1.3.10 Map.prototype.keys — the key
        // column, insertion order.
        "keys" if recv.ty == JsType::JsonMap => Ok(JsValue::new(
            format!(
                "({}).iter().map(|(k, _)| k.clone()).collect::<Vec<String>>()",
                recv.code
            ),
            JsType::VecStr,
        )),
        "get" if recv.ty == JsType::StrMap => {
            // JS `map.get(k)` — Option<String> (a missing key is undefined).
            let vals = call_args_to_owned_strings(args, ctx, scope)?;
            let k = vals.first().cloned().unwrap_or_else(|| "\"\"".to_string());
            Ok(JsValue::new(
                format!(
                    "{}.iter().find(|(k, _)| *k == {k}).map(|(_, v)| v.clone())",
                    recv.code
                ),
                JsType::OptStr,
            ))
        }
        // S1 anchor (emitted): ES 24.1.3.3 Map.prototype.delete — retain
        // non-matching entries (StrMap).
        // S1 anchor (emitted): ES 24.2.4.4 Set.prototype.delete — same retain.
        "delete" if recv.ty == JsType::StrMap => {
            let vals = call_args_to_owned_strings(args, ctx, scope)?;
            let k = vals.first().cloned().unwrap_or_else(|| "\"\"".to_string());
            Ok(JsValue::new(
                format!("{{ {}.retain(|(k, _)| *k != {k}); }}", recv.code),
                JsType::Unit,
            ))
        }
        // S1 anchor (emitted): ES 24.2.4.1 Set.prototype.add — push when
        // absent (String identity; the corpus stores strings only).
        "add" => mc_add(recv, args, ctx, scope, &arg0),
        "splice" => mc_splice(recv, args, &arg0),
        // `arr.at(i)` — JS `Array.prototype.at`. Reads by index with JS's
        // negative-from-the-end rule; out of bounds is `undefined`, i.e. the
        // `Option` of the element type. The corpus indexes with a literal
        // (`[...].filter(r => r).at(0)`), so a computed index is rejected
        // rather than silently mis-ordered.
        "at" => mc_at(recv, args),
        // `arr.unshift(a, b)` — prepend in argument order, returns the new
        // length. Emitted as one insert per item at a rising index, which is
        // the JS order without reversing the list twice.
        "unshift" => mc_unshift(recv, args, ctx, scope),
        // `arr.shift()` — remove and return the first element (undefined on an
        // empty array, i.e. `None`). The receiver is bound to a temp first so
        // an expression receiver (`s.split(":").shift()`) is legal.
        // S1 anchor (emitted): ES 23.1.3.27 shift — remove(0), empty -> None.
        "shift" => match recv.ty {
            JsType::VecStr | JsType::StrSet => Ok(JsValue::new(
                format!(
                    "{{ let mut __v = {}; if __v.is_empty() {{ None }} else {{ Some(__v.remove(0)) }} }}",
                    recv.code
                ),
                JsType::OptStr,
            )),
            JsType::JsonVec => Ok(JsValue::new(
                format!(
                    "{{ let mut __v = {}; if __v.is_empty() {{ None }} else {{ Some(__v.remove(0)) }} }}",
                    recv.code
                ),
                JsType::OptJson,
            )),
            JsType::Json | JsType::Any => Ok(JsValue::new(
                format!(
                    "{{ let mut __v = {}.as_array().cloned().unwrap_or_default(); if __v.is_empty() {{ None }} else {{ Some(__v.remove(0)) }} }}",
                    recv.code
                ),
                JsType::OptJson,
            )),
            _ => Err(TranslateError::unsupported(
                "method_shift",
                format!("recv type: {}", recv.ty.name()),
            )),
        },
        "push" => mc_push(recv, args, ctx, scope),
        "join" => mc_join(recv, args, &arg0),
        "split" => mc_split(recv, args, ctx, scope),
        "substring" => mc_substring(recv, args, ctx, scope),
        "padStart" => mc_pad_start(recv, args, ctx, scope),
        "slice" => mc_slice(recv, args, ctx, scope),
        "charCodeAt" => mc_char_code_at(recv, args, ctx, scope),
        "trim" => {
            // JS `s.trim()` -> String (whitespace-trimmed copy).
            // Str / VecStrElem (&String closure param) / OptStr.
            // Delegates to jsrt::misc::js_trim: JS TrimString set (U+FEFF
            // IS trimmed, U+0085 is NOT) differs from `str::trim` in both
            // directions; matrix rows pin BOM and U+0085.
            // NOTE: owned-String contract is load-bearing — a map-element
            // marshal (`act_day_list.map(d => d.trim())` -> Vec<String>,
            // routes/107) NEEDS the owned copy; a &str-slot sink re-derives
            // the borrowed form through its own marshal.
            // S1 anchor (emitted): ES 22.1.3.32 trim — jsrt::misc::js_trim.
            match recv.ty {
                JsType::Str => Ok(JsValue::new(
                    format!(
                        "js2rust_bridge::jsrt::misc::js_trim({})",
                        crate::rust_translator::jsvalue::js_str_ref(&recv.code)
                    ),
                    JsType::Str,
                )),
                // A `&String` closure element (Vec<String> map/filter
                // binding) reads through AsRef (same form as the includes
                // needle path) — a bare `&(x)` there is needless_borrow.
                JsType::VecStrElem => Ok(JsValue::new(
                    format!(
                        "js2rust_bridge::jsrt::misc::js_trim(AsRef::<str>::as_ref({}))",
                        recv.code
                    ),
                    JsType::Str,
                )),
                JsType::OptStr => Ok(JsValue::new(
                    format!(
                        "{}.map(js2rust_bridge::jsrt::misc::js_trim).unwrap_or_default()",
                        recv.opt_str_ref()
                    ),
                    JsType::Str,
                )),
                _ => Err(TranslateError::unsupported(
                    "trim_on_non_string",
                    format!("recv type: {}", recv.ty.name()),
                )),
            }
        }
        "repeat" => {
            // `"-".repeat(n)` — Rust's `str::repeat` takes a usize. A
            // negative count is a JS RangeError and never occurs here.
            let n = translate_expr(
                args.first()
                    .and_then(|a| a.as_expression())
                    .ok_or_else(|| TranslateError::unsupported("method_repeat", "no count"))?,
                ctx,
                scope,
            )?;
            // S1 anchor (emitted): ES 22.1.3.18 repeat — `str::repeat` on the
            // count as usize. Registered divergence: a negative count becomes a
            // huge allocation here vs a JS RangeError (corpus count is a
            // literal or a non-negative difference).
            Ok(JsValue::new(
                format!(
                    "{}.repeat({})",
                    recv.unwrap_str_or_empty(),
                    as_usize_wrapped(&n.code)
                ),
                JsType::Str,
            ))
        }
        "charAt" => {
            // `s.charAt(i)` — a one-character string, "" when out of range.
            // The corpus only reads a single ASCII digit (`getGenderFromID`),
            // where char index == UTF-16 code unit index.
            let i = translate_expr(
                args.first()
                    .and_then(|a| a.as_expression())
                    .ok_or_else(|| TranslateError::unsupported("method_charAt", "no index"))?,
                ctx,
                scope,
            )?;
            // S1 anchor (emitted): ES 22.1.3.2 charAt — chars().nth (BMP-exact);
            // out of range "", astral char returns the whole scalar vs JS's
            // lone surrogate half (registered; corpus reads an ASCII digit).
            Ok(JsValue::new(
                format!(
                    "{}.chars().nth({}).map(|c| c.to_string()).unwrap_or_default()",
                    recv.unwrap_str_or_empty(),
                    as_usize_wrapped(&i.code)
                ),
                JsType::Str,
            ))
        }
        "toFixed" => mc_to_fixed(recv, args),
        "toLowerCase" | "toUpperCase" => mc_to_lower_upper_case(recv, method),
        // `a.localeCompare(b)` — ordinal string comparison returning
        // negative / 0 / positive. The corpus only consumes the SIGN (a
        // comparator, or `!== 0`), so -1/0/1 is equivalent to the ICU result.
        // Both operands go through `unwrap_str_or_empty`: an absent optional
        // string compares as "" (JS would coerce `undefined` to the string
        // "undefined", but every corpus site passes a value that exists).
        "localeCompare" => {
            let arg = args
                .first()
                .and_then(|a| a.as_expression())
                .ok_or_else(|| {
                    TranslateError::unsupported("method_localeCompare_arg", "missing operand")
                })?;
            let other = translate_expr(arg, ctx, scope)?;
            let lhs = recv.unwrap_str_or_empty();
            let rhs = other.unwrap_str_or_empty();
            // S1 anchor (emitted): ES 22.1.3.12 localeCompare — ordinal
            // (byte-order) comparison returning the SIGN; JS collation is
            // locale-dependent (ICU) and can differ in ORDER but every corpus
            // site consumes only the sign or `!== 0` (registered).
            Ok(JsValue::new(
                format!(
                    "match ({lhs}.to_string()).cmp(&({rhs}.to_string())) {{ \
                     std::cmp::Ordering::Less => -1i64, \
                     std::cmp::Ordering::Equal => 0i64, \
                     std::cmp::Ordering::Greater => 1i64 }}",
                    lhs = lhs,
                    rhs = rhs,
                ),
                JsType::Num,
            ))
        }
        // String.prototype.replaceAll / replace with a plain-string pattern.
        //
        // JS semantics differ between the two: `replaceAll` substitutes every
        // occurrence, `replace` only the first (unless the pattern is a global
        // regex — regex patterns are routed by `regex_pattern_arg` above).
        // Rust mirrors that with `str::replace` (all) / `str::replacen` (n).
        //
        // Argument coercions matter: a non-string pattern is stringified with
        // Rust's `Display` (not `Debug`), so quotes must be stripped from the
        // literal splices — `"s"` -> `s`. A `let`-bound pattern from a regex
        // literal (`let re = /x/; s.replace(re, ...)`) is already a plain
        // `String`/`&str` and splices through unchanged.
        "replace" | "replaceAll" => mc_replace_all(recv, method, args, ctx, scope),
        _ => Err(TranslateError::unsupported(
            format!("method_{}", method),
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_to_string_radix(recv: &JsValue, args: &[Argument<'_>]) -> Result<JsValue, TranslateError> {
    if let Some(Expression::NumericLiteral(lit)) = args.first().and_then(|a| a.as_expression()) {
        if lit.value == 16.0 {
            return match recv.ty {
                JsType::Num => Ok(JsValue::new(
                    // Lowercase hex, no prefix — JS toString(16). The
                    // format-arg slot takes any expression; a self-
                    // parenthesized recv drops its needless layer.
                    format!(
                        "format!(\"{{:x}}\", {})",
                        crate::rust_translator::expr::unwrap_outer_parens(&recv.code)
                    ),
                    JsType::Str,
                )),
                _ => Err(TranslateError::unsupported(
                    "method_toString_radix",
                    format!("recv type: {}", recv.ty.name()),
                )),
            };
        }
        if lit.value == 36.0 {
            return match recv.ty {
                JsType::Num if recv.code.contains("random_f64") => Ok(JsValue::new(
                    // `Math.random().toString(36)` — the Num type-lie
                    // wraps an f64 call; the i64 to_base36 would E0308.
                    format!(
                        "js2rust_bridge::host_bridge::js_to_base36_f64({})",
                        recv.code
                    ),
                    JsType::Str,
                )),
                JsType::Num => Ok(JsValue::new(
                    format!(
                        "js2rust_bridge::host_bridge::to_base36({})",
                        crate::rust_translator::expr::method_recv(&recv.code)
                    ),
                    JsType::Str,
                )),
                JsType::Float => Ok(JsValue::new(
                    format!(
                        "js2rust_bridge::host_bridge::js_to_base36_f64({})",
                        recv.code
                    ),
                    JsType::Str,
                )),
                _ => Err(TranslateError::unsupported(
                    "method_toString_radix",
                    format!("recv type: {}", recv.ty.name()),
                )),
            };
        }
    }
    Err(TranslateError::unsupported(
        "method_toString_radix",
        "only the literal radix 16 is supported",
    ))
}

fn mc_to_locale_string(recv: &JsValue) -> Result<JsValue, TranslateError> {
    match recv.ty {
        JsType::Num => Ok(JsValue::new(
            format!("({}).to_string()", recv.code),
            JsType::Str,
        )),
        JsType::Float => Ok(JsValue::new(
            format!("({}).to_string()", recv.code),
            JsType::Str,
        )),
        JsType::OptNum => Ok(JsValue::new(
            format!("{}.map_or(0, |n| n.to_string())", recv.code),
            JsType::Str,
        )),
        JsType::Str => Ok(JsValue::new(
            format!("({}).to_string()", recv.code),
            JsType::Str,
        )),
        JsType::OptStr => Ok(JsValue::new(
            format!("{}.unwrap_or_default().to_string()", recv.opt_str_ref()),
            JsType::Str,
        )),
        _ => Err(TranslateError::unsupported(
            "method_toLocaleString",
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_to_string_zero_arg(recv: &JsValue) -> Result<JsValue, TranslateError> {
    match recv.ty {
        // JS Number.prototype.toString() on null/undefined would
        // throw; the corpus only calls it on loaded values —
        // None renders as "0" via unwrap_or(0,..) (same as template
        // interpolation semantics).
        JsType::OptNum => Ok(JsValue::new(
            format!("({}).unwrap_or(0).to_string()", recv.code),
            JsType::Str,
        )),
        JsType::Num => Ok(JsValue::new(
            // Parenthesize: recv.code may end with a cast
            // (`... as i64`) and `cast.to_string()` is invalid —
            // the method call needs the cast wrapped in parens.
            format!("({}).to_string()", recv.code),
            JsType::Str,
        )),
        // Float.toString() — JS Number.prototype.toString on a
        // decimal (e.g. `totalAmount.toString()` fed to the
        // payment amount): keep the fraction, `0.0` renders
        // "0" (Rust f64 to_string matches JS for typical
        // amounts; the corpus never feeds trailing-zero
        // formatting edge cases).
        JsType::Float => Ok(JsValue::new(
            format!("({}).to_string()", recv.code),
            JsType::Str,
        )),
        JsType::OptStr => Ok(JsValue::new(
            format!("{}.unwrap_or(\"\").to_string()", recv.opt_str_ref()),
            JsType::Str,
        )),
        JsType::Str => {
            // An OWNED-String receiver passes through as-is: a `format!(..)`
            // build or an if-expression whose arms already end in
            // `.to_string()` (the `||` lowerings) — the `.toString()`
            // pass-through would copy for nothing (clippy
            // unnecessary_to_owned at the make_input builder tail).
            let owned = recv.code.starts_with("format!(")
                || recv.code.starts_with("(if ")
                || recv.code.starts_with("if ");
            // A receiver ending in `.trim()` is ALREADY the trimmed &str —
            // the `.toString()` pass-through's copy is a no-op at a &str
            // slot (86634's `new Date(date.trim().toString())` lowers to
            // `parse(&date.trim())` through the str_ref_arg marshal).
            if owned || recv.code.ends_with(".trim()") {
                Ok(JsValue::new(recv.code.clone(), JsType::Str))
            } else {
                Ok(JsValue::new(
                    format!("{}.to_string()", recv.code),
                    JsType::Str,
                ))
            }
        }
        // Dynamic-JSON receiver (`(await md5(x)).toString()` — the helper
        // returns a JSON string): extract the string leaf; non-string
        // JSON approximates "" like JS ToString on null/undefined.
        JsType::Json | JsType::Any => Ok(JsValue::new(
            format!(
                "{}.as_str().map(|s| s.to_string()).unwrap_or_default()",
                recv.code
            ),
            JsType::Str,
        )),
        _ => Err(TranslateError::unsupported(
            "method_toString",
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_index_of(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let arg = match args.first().and_then(|a| a.as_expression()) {
        Some(e) => translate_expr(e, ctx, scope)?,
        None => {
            return Err(TranslateError::unsupported(
                "method_indexOf",
                "missing needle argument",
            ));
        }
    };
    // N26: ARRAY indexOf on a JSON-vec receiver (`existCodes.indexOf(code)`,
    // control_school_location_check) — element identity by `Value`
    // equality, first match wins, -1 when absent (JS Array#indexOf).
    // The needle marshals through `json!` so Str / OptStr / Num / Json
    // all land as the comparable `Value` (an OptStr None serializes to
    // null, the JS `indexOf(undefined)` analog).
    // JsonVec ONLY: a plain Json receiver is an unknown-shape slot that
    // may hold a STRING at runtime (`currentOrderIPs`, routes/189 —
    // `Array.isArray(x) ? x : str.split(',')`); the historical
    // string-search fallback below keeps that shape compiling.
    if recv.ty == JsType::JsonVec {
        if matches!(
            arg.ty,
            JsType::Str | JsType::OptStr | JsType::Num | JsType::Float | JsType::Json
        ) {
            let needle = match arg.ty {
                JsType::Str if arg.code.starts_with('"') => {
                    format!("serde_json::json!({})", arg.code)
                }
                _ => format!("serde_json::json!(({}).clone())", arg.code),
            };
            return Ok(JsValue::new(
                format!(
                    "{{ let __needle = {needle}; ({recv}).iter().position(|__e| __e == &__needle).map(|__i| __i as i64).unwrap_or(-1) }}",
                    recv = recv.code,
                ),
                JsType::Num,
            ));
        }
        return Err(TranslateError::unsupported(
            "method_indexOf",
            format!("json-vec needle type: {}", arg.ty.name()),
        ));
    }
    let needle = match arg.ty {
        // N21/G1: a string needle that is an OWNED local (a for-of
        // element, `deleteIPs.iter().map(|s| s.to_string())`,
        // routes/189.js) must be borrowed for `str::find`.
        JsType::Str => {
            let c = arg.code.as_str();
            if c.starts_with('"') {
                c.to_string()
            } else {
                format!("&{}", c)
            }
        }
        JsType::VecStrElem => format!("AsRef::<str>::as_ref({})", arg.code),
        JsType::OptStr => arg.unwrap_str_or_empty(),
        _ => {
            return Err(TranslateError::unsupported(
                "method_indexOf",
                format!("needle type: {}", arg.ty.name()),
            ));
        }
    };
    let hay = match recv.ty {
        // Closure element over Vec<String> — read through AsRef like the
        // needle path below (the bare `&(x)` borrow is needless_borrow).
        JsType::VecStrElem => format!("AsRef::<str>::as_ref({})", recv.code),
        JsType::Str => {
            let c = recv.code.as_str();
            if c.starts_with('"') {
                c.to_string()
            } else if crate::rust_translator::jsvalue::is_rust_identifier(c.trim()) {
                // A plain identifier receiver: the `.find(..)` call
                // auto-borrows it, and the `&` prefix is clippy
                // `needless_borrow` on the generated output (`&errMsg`).
                c.to_string()
            } else {
                // Non-identifier expressions keep the parenthesized
                // borrow: prefix `&` binds looser than method calls, so
                // `&s.find(..)` would borrow the WHOLE chain (`&(i64)`)
                // instead of `(&s).find(..)`.
                format!("(&{})", c)
            }
        }
        JsType::OptStr => recv.unwrap_str_or_empty(),
        JsType::Json | JsType::Any => {
            format!("{}.as_str().unwrap_or(\"\")", recv.code)
        }
        _ => {
            return Err(TranslateError::unsupported(
                "method_indexOf",
                format!("recv type: {}", recv.ty.name()),
            ));
        }
    };
    // A literal needle with a literal subject can be constant-folded by
    // the compiler; both forms are valid `str::find` arguments.
    // S1 anchor (emitted): ES 22.1.3.9 indexOf — delegated to
    // jsrt::misc::index_of_units: the result is a CHAR-unit index (JS UTF-16
    // units; BMP-exact for the whole corpus). `str::find`'s byte offset fed
    // back into the char-based substring/slice model sliced the WRONG tail
    // on CJK text (`processedExample.indexOf("】") + 1`, processedExample).
    // Argument passing goes through js_str_ref: views pass bare (`&(view)`
    // is clippy needless_borrow), owned bindings/temporaries borrow.
    Ok(JsValue::new(
        format!(
            "js2rust_bridge::jsrt::misc::index_of_units({hay}, {needle})",
            hay = crate::rust_translator::jsvalue::js_str_ref(&hay),
            needle = crate::rust_translator::jsvalue::js_str_ref(&needle)
        ),
        JsType::Num,
    ))
}

fn str_needle(v: &JsValue) -> String {
    match v.ty {
        JsType::OptStr => v.unwrap_str_or_empty(),
        JsType::Str => {
            // A literal needle is already `&str` — `&("lit")` re-borrows a
            // reference (clippy needless_borrow on the generated output).
            // A String local/expression keeps the borrow: `Pattern` is
            // implemented for `&String`, not `String`.
            let t = v.code.trim();
            if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
                v.code.clone()
            } else {
                format!("&({})", v.code)
            }
        }
        JsType::Json => format!("{}.as_str().unwrap_or(\"\")", v.code),
        JsType::OptJson => format!(
            "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\")",
            v.code
        ),
        _ => v.code.clone(),
    }
}

fn mc_ends_with(recv: &JsValue, arg0: &JsValue) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 22.1.3.7 endsWith — `str::ends_with` on the
    // unwrapped text; the optional `position` argument is not translated
    // (corpus never passes one — registered).
    match recv.ty {
        JsType::OptStr => Ok(JsValue::new(
            format!(
                "{}.is_some_and(|s| s.ends_with({}))",
                recv.opt_str_ref(),
                str_needle(arg0)
            ),
            JsType::Bool,
        )),
        JsType::Str => Ok(JsValue::new(
            format!("{}.ends_with({})", recv.code, str_needle(arg0)),
            JsType::Bool,
        )),
        // Dynamic-JSON receiver (`deliveryAddress?.endsWith(x)` where the
        // route param was typed as a JSON object, control_counterfraud):
        // narrow to the string leaf first; a non-string Value never
        // matches a substring test, so `map_or(false, ..)` is the JS
        // `undefined.endsWith` -> falsy shape.
        JsType::Json => Ok(JsValue::new(
            format!(
                "{}.as_str().is_some_and(|s| s.ends_with({}))",
                recv.code,
                str_needle(arg0)
            ),
            JsType::Bool,
        )),
        JsType::OptJson => Ok(JsValue::new(
            format!(
                "{}.as_ref().and_then(|v| v.as_str()).is_some_and(|s| s.ends_with({}))",
                recv.code,
                str_needle(arg0)
            ),
            JsType::Bool,
        )),
        _ => Err(TranslateError::unsupported(
            "endsWith_on_non_string",
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_starts_with(recv: &JsValue, arg0: &JsValue) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 22.1.3.24 startsWith — `str::starts_with`;
    // optional `position` is not translated (corpus never passes one).
    match recv.ty {
        JsType::OptStr => Ok(JsValue::new(
            format!(
                "{}.is_some_and(|s| s.starts_with({}))",
                recv.opt_str_ref(),
                str_needle(arg0)
            ),
            JsType::Bool,
        )),
        JsType::Str => Ok(JsValue::new(
            format!("{}.starts_with({})", recv.code, str_needle(arg0)),
            JsType::Bool,
        )),
        // Dynamic-JSON receiver — see `endsWith` above.
        JsType::Json => Ok(JsValue::new(
            format!(
                "{}.as_str().is_some_and(|s| s.starts_with({}))",
                recv.code,
                str_needle(arg0)
            ),
            JsType::Bool,
        )),
        JsType::OptJson => Ok(JsValue::new(
            format!(
                "{}.as_ref().and_then(|v| v.as_str()).is_some_and(|s| s.starts_with({}))",
                recv.code,
                str_needle(arg0)
            ),
            JsType::Bool,
        )),
        _ => Err(TranslateError::unsupported(
            "startsWith_on_non_string",
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_last_index_of(recv: &JsValue, arg0: &JsValue) -> Result<JsValue, TranslateError> {
    // JS `s.lastIndexOf(sub)` — index of the last occurrence, -1 when
    // absent. The corpus use is `path.lastIndexOf('.')` compared
    // against `path.length - 1` (does the file name end with a dot?) and
    // `file_path.substring(file_path.lastIndexOf("."))` — file names in a
    // Chinese system are CJK, so the index must be in CHAR units, not the
    // byte offsets `rfind` returns (the old form was byte-based and its
    // `fee.length - 1` comparison broke for non-ASCII input). Delegates to
    // jsrt::misc::last_index_of_units, exactly like `indexOf`.
    let subject = match recv.ty {
        JsType::Str => recv.code.clone(),
        // Closure element over Vec<String> — AsRef (see indexOf's hay).
        JsType::VecStrElem => format!("AsRef::<str>::as_ref({})", recv.code),
        JsType::OptStr => recv.unwrap_str_or_empty(),
        JsType::Json => format!("{}.as_str().unwrap_or(\"\")", recv.code),
        JsType::OptJson => format!(
            "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\")",
            recv.code
        ),
        _ => {
            return Err(TranslateError::unsupported(
                "method_lastIndexOf",
                format!("recv type: {}", recv.ty.name()),
            ));
        }
    };
    // S1 anchor (emitted): ES 22.1.3.11 lastIndexOf — char-unit index via
    // jsrt::misc::last_index_of_units (BMP-exact; astral divergence noted
    // in the helper). Argument passing mirrors indexOf (js_str_ref).
    Ok(JsValue::new(
        format!(
            "js2rust_bridge::jsrt::misc::last_index_of_units({subject}, {needle})",
            subject = crate::rust_translator::jsvalue::js_str_ref(&subject),
            needle = crate::rust_translator::jsvalue::js_str_ref(&str_needle(arg0))
        ),
        JsType::Num,
    ))
}

/// True when a Str-typed value's rendered code is `&str`-SHAPED — a
/// string literal or a borrow-marked binding (`borrowed_str`, e.g. an
/// `&str` fn param). The membership emitters use this to pick the
/// `contains(&x)` form: `contains` is EXACT-type (the argument must
/// equal the element type), while `==` has the String/&str cross impls
/// and tolerates any mix.
fn str_rhs_is_ref_shaped(v: &JsValue) -> bool {
    v.borrowed_str || v.code.trim_start().starts_with('"')
}

fn mc_includes(recv: &JsValue, arg0: &JsValue) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 22.1.3.8 includes — `str::contains` for the
    // substring test and slice membership for arrays; the optional
    // `position` argument is not translated (corpus never passes one).
    // Strings: `s.includes(sub)` — substring test.
    // Arrays (M2 batch3): `arr.includes(x)` — membership test.
    // Needle coercion: String doesn't impl Pattern (`&arg` does,
    // for String / &str / literal alike); an OptStr needle
    // coerces to "" (JS nullish never matches a non-empty
    // substring test anyway).
    let needle = match arg0.ty {
        JsType::OptStr => arg0.unwrap_str_or_empty(),
        JsType::Str => {
            // A literal needle is already `&str`; anything else is a
            // String expression the `Pattern` argument needs by reference.
            let t = arg0.code.trim();
            if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
                arg0.code.clone()
            } else {
                format!("&{}", arg0.code)
            }
        }
        // Dynamic-JSON string leaf (a for-of JsonValue element used
        // as the needle — control_address_risk `addr.contains(kw)`).
        JsType::Json => format!("{}.as_str().unwrap_or(\"\")", arg0.code),
        JsType::OptJson => format!(
            "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\")",
            arg0.code
        ),
        // N23g: a VecStrElem needle (`filter(|r| iccids.includes(r))`
        // — routes/38质检预占) is `&&String` in the closure;
        // `Pattern` is not implemented for `&&String`, so coerce to
        // &str explicitly (same form dynamic_key_code uses).
        JsType::VecStrElem => format!("AsRef::<str>::as_ref({})", arg0.code),
        _ => arg0.code.clone(),
    };
    match (&recv.ty, &arg0.ty) {
        // A `&String` closure parameter (a `Vec<String>` element)
        // used as the SUBJECT — `message.includes(key)` inside an
        // `.some(...)`-style body. `str::contains` takes the needle
        // by pattern, so the raw `&String` works both ways.
        (JsType::VecStrElem, _) => Ok(JsValue::new(
            format!("{}.contains({})", recv.code, needle),
            JsType::Bool,
        )),
        (JsType::Str, _) => Ok(JsValue::new(
            format!("{}.contains({})", recv.code, needle),
            JsType::Bool,
        )),
        (JsType::OptStr, _) => Ok(JsValue::new(
            format!(
                "{}.is_some_and(|s| s.contains({}))",
                recv.opt_str_ref(),
                needle
            ),
            JsType::Bool,
        )),
        // ["a","b"].includes(s) — static membership.
        // recv.code is `&[...]` (a slice literal). Splice into the
        // template as `(&[...]).iter()...` — bare `&[...].iter()`
        // would parse as `&([...].iter()...)` in Rust and yield
        // `&bool` (the `&` binds the whole postfix chain).
        //
        // clippy manual_contains: elements are `&str` literals, so a
        // &str-SHAPED argument takes the `contains(&x)` form — `&x`
        // lands exactly on the slice's `&&str` slot. An owned-String
        // x cannot (contains is exact-type) and keeps `*s == x`
        // (the String/&str cross PartialEq).
        (JsType::StrArr, JsType::Str) => {
            if str_rhs_is_ref_shaped(arg0) {
                Ok(JsValue::new(
                    format!("({}.contains(&{}))", strip_slice_amp(&recv.code), arg0.code),
                    JsType::Bool,
                ))
            } else {
                Ok(JsValue::new(
                    format!(
                        "(({}).iter().any(|s| *s == {}))",
                        strip_slice_amp(&recv.code),
                        arg0.code
                    ),
                    JsType::Bool,
                ))
            }
        }
        (JsType::StrArr, JsType::OptStr) => Ok(JsValue::new(
            format!(
                "(({}).iter().any(|s| {} == Some(*s)))",
                strip_slice_amp(&recv.code),
                arg0.opt_str_ref()
            ),
            JsType::Bool,
        )),
        // (role_detail || []).includes("x") — StrArrRef receiver.
        (JsType::StrArrRef, JsType::Str) => Ok(JsValue::new(
            format!(
                "({}.iter().any(|s| s.as_str() == {}))",
                vec_lit_as_slice(&recv.code),
                arg0.code
            ),
            JsType::Bool,
        )),
        (JsType::StrArrRef, JsType::OptStr) => Ok(JsValue::new(
            format!(
                // `&**s` covers both element shapes: `&&str` (slice
                // literal receiver) and `&String` (Vec receiver) —
                // `s.as_str()` would hit unstable `str_as_str` on
                // the &str shape.
                "({}.iter().any(|s| {} == Some(&**s)))",
                vec_lit_as_slice(&recv.code),
                arg0.opt_str_ref()
            ),
            JsType::Bool,
        )),
        // Vec<String> receiver: v.includes(x). Note the receiver can
        // also be a `&[&str]` slice literal (bound via the VecStr
        // VarKind) — `&**s` covers both `&String` and `&&str` elems
        // without hitting unstable `str_as_str`.
        //
        // clippy manual_contains: `contains(&x)` is emitted only when
        // the element type and the argument's Rust type AGREE —
        // String elements (a Vec local, a `["a".to_string(), ..]`
        // literal) with an OWNED-String x, or &str elements (a bare
        // `["a", "b"]` literal) with a &str-shaped x. Any other mix
        // keeps the cross-type `*s == x` equality (contains would not
        // compile).
        (JsType::VecStr, JsType::Str) => {
            let recv_s = vec_lit_as_slice(&recv.code);
            let lit_body = recv_s.trim_start();
            let is_string_arr_lit = lit_body.starts_with('[') && recv_s.contains(".to_string()");
            let is_bare_str_lit = lit_body.starts_with('[') && !recv_s.contains(".to_string()");
            let arg_owned = !str_rhs_is_ref_shaped(arg0);
            let exact_type = (is_string_arr_lit && arg_owned)
                || (is_bare_str_lit && !arg_owned)
                || (lit_body.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                    && lit_body
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && arg_owned);
            if exact_type {
                Ok(JsValue::new(
                    format!("({}.contains(&{}))", recv_s, arg0.code),
                    JsType::Bool,
                ))
            } else {
                Ok(JsValue::new(
                    format!("({}.iter().any(|s| *s == {}))", recv_s, arg0.code),
                    JsType::Bool,
                ))
            }
        }
        (JsType::VecStr, JsType::OptStr) => Ok(JsValue::new(
            format!(
                "({}.iter().any(|s| {} == Some(&**s)))",
                vec_lit_as_slice(&recv.code),
                arg0.opt_str_ref()
            ),
            JsType::Bool,
        )),
        // Option<Vec<String>> direct receiver (no || [] guard):
        (JsType::OptStrArr, JsType::Str) => Ok(JsValue::new(
            format!(
                "{}.as_ref().is_some_and(|v| v.iter().any(|s| s.as_str() == {}))",
                recv.code, arg0.code
            ),
            JsType::Bool,
        )),
        (JsType::OptStrArr, JsType::OptStr) => Ok(JsValue::new(
            format!(
                "{}.as_ref().is_some_and(|v| v.iter().any(|s| {} == Some(s.as_str())))",
                recv.code,
                arg0.opt_str_ref()
            ),
            JsType::Bool,
        )),
        // [0, 27, 42].includes(status_id) — numeric membership.
        (JsType::NumArr, JsType::Num) => Ok(JsValue::new(
            format!(
                "(({}).contains(&({})))",
                strip_slice_amp(&recv.code),
                arg0.code
            ),
            JsType::Bool,
        )),
        (JsType::NumArr, JsType::OptNum) => Ok(JsValue::new(
            format!(
                "(({}).iter().any(|n| {}.is_some_and(|v| *n == v)))",
                strip_slice_amp(&recv.code),
                arg0.code
            ),
            JsType::Bool,
        )),
        // L5b: dynamic JSON string leaf as receiver — substring test
        // on the leaf (`routes/130.js cardSuffix`,
        // control_accept `verify`).
        (JsType::Json, _) => Ok(JsValue::new(
            format!(
                "({}.as_str().is_some_and(|s| s.contains({})))",
                recv.code, needle
            ),
            JsType::Bool,
        )),
        (JsType::OptJson, _) => Ok(JsValue::new(
            format!(
                "({}.as_ref().and_then(|v| v.as_str()).is_some_and(|s| s.contains({})))",
                recv.code, needle
            ),
            JsType::Bool,
        )),
        // L5b: [32, 61, 93].includes(strLeaf) — numeric array with a
        // string-typed argument (create_patch orderChangeTask): parse
        // the string, unparseable → false.
        (JsType::NumArr, JsType::OptStr) => Ok(JsValue::new(
            format!(
                "(({}).iter().any(|n| {}.and_then(|s| s.parse::<i64>().ok()).is_some_and(|v| *n == v)))",
                strip_slice_amp(&recv.code),
                arg0.opt_str_ref()
            ),
            JsType::Bool,
        )),
        // L5b: static string array vs closure param (重新获取电子协议).
        // N23c: `**s == **arg` — the predicate param may sit in a
        // `.filter()` (arg: &&String) or `.map()` (arg: &String);
        // both deref to the same comparable place (clippy op_ref: the
        // explicit borrows on == operands are needless — == auto-refs).
        (JsType::StrArr, JsType::VecStrElem) => Ok(JsValue::new(
            format!(
                "(({}).iter().any(|s| **s == **{}))",
                strip_slice_amp(&recv.code),
                arg0.code
            ),
            JsType::Bool,
        )),
        // Vec<Value> receiver: `vec.includes(strLeaf)` — a JSON array
        // of (mostly) strings tested against a string needle
        // (control_product_to_sale `saleNames.includes(offerName)`).
        // JS strict-equals on the element: match the string form.
        (JsType::JsonVec, JsType::Str) => Ok(JsValue::new(
            format!(
                "({}.iter().any(|v| v.as_str() == Some(&({}))))",
                recv.code, arg0.code
            ),
            JsType::Bool,
        )),
        (JsType::JsonVec, JsType::OptStr) => Ok(JsValue::new(
            format!(
                "({}.iter().any(|v| {}.is_some_and(|n| v.as_str() == Some(n))))",
                recv.code,
                arg0.opt_str_ref()
            ),
            JsType::Bool,
        )),
        // Vec<String> receiver vs a closure param — the filter/map
        // predicate argument (routes/77 `fttrPordCodeList.includes(code)`
        // inside `packageCodes.filter(code => ...)`). `.iter()` yields
        // `&String`; the param may be `&String` (map) or `&&String`
        // (filter, create_order allFeeList) — both deref to the same
        // comparable place (clippy op_ref: the borros were needless).
        (JsType::VecStr, JsType::VecStrElem) => Ok(JsValue::new(
            format!(
                "({}.iter().any(|s| **s == **{}))",
                vec_lit_as_slice(&recv.code),
                arg0.code
            ),
            JsType::Bool,
        )),
        // Vec<String> vs a nullable string leaf that carries no
        // string-extraction shape — `PRODUCTS.includes(warehouse_
        // product_name)` where the projection leaf stayed a Value
        // (routes/177). Compare on the string form; absent -> false.
        (JsType::VecStr, JsType::OptJson) => Ok(JsValue::new(
            format!(
                "({}.iter().any(|s| {}.as_ref().and_then(|v| v.as_str()) == Some(s.as_str())))",
                vec_lit_as_slice(&recv.code),
                arg0.code
            ),
            JsType::Bool,
        )),
        // Static string array vs a JSON element: the needle came back
        // as a serde_json::Value (`arr.includes(v)` where `v` is a
        // JSON leaf — routes/178). Compare the string form; a
        // non-string JSON never matches a string element.
        (JsType::StrArr, JsType::Json) => Ok(JsValue::new(
            format!(
                "(({}).iter().any(|s| ({}.as_str()) == Some(*s)))",
                strip_slice_amp(&recv.code),
                arg0.code
            ),
            JsType::Bool,
        )),
        (JsType::VecStr, JsType::Json) => Ok(JsValue::new(
            format!(
                "(({}).iter().any(|s| ({}.as_str()) == Some(s.as_str())))",
                vec_lit_as_slice(&recv.code),
                arg0.code
            ),
            JsType::Bool,
        )),
        // N22b: Vec<Value>.includes(<closure string element>) — JS
        // strict-compares each JSON element against the string; a
        // non-string Value never matches (routes/42
        // `constSaleList.every(item => saleItems.includes(item))`).
        (JsType::JsonVec, JsType::VecStrElem) => Ok(JsValue::new(
            format!(
                "(({}).iter().any(|v| v.as_str() == Some({}.as_str())))",
                recv.code, arg0.code
            ),
            JsType::Bool,
        )),
        // Both sides JSON values: JS strict equality is a deep Value
        // comparison (`every(item => jsonVec.includes(item))` where
        // the every-param stayed a Value). The needle is clone-
        // normalized to an OWNED Value — Json-typed operands are
        // sometimes borrows (`&Value` CardJson params, iter elements)
        // and sometimes owned chain results; `.clone()` yields Value
        // for both (same convention as push_element_value).
        (JsType::JsonVec, JsType::Json) => Ok(JsValue::new(
            format!(
                "(({}).iter().any(|v| *v == ({}).clone()))",
                recv.code, arg0.code
            ),
            JsType::Bool,
        )),
        _ => Err(TranslateError::unsupported(
            "includes_on_non_string",
            format!("recv {} vs arg {}", recv.ty.name(), arg0.ty.name()),
        )),
    }
}

fn mc_length(recv: &JsValue) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 23.1.4.1 Array length — element count. String
    // instance length (ES 22.1.4.1) is emitted by the member-chain path
    // (chain.rs js_len_of_*: chars().count(), BMP-exact).
    // JS `arr.length` parses as a member chain, not a call — but
    // `arr.length` chains land in finish_chain; here we only handle
    // cases where length is *called* or reached via method dispatch.
    match recv.ty {
        JsType::StrArr => Ok(JsValue::new(
            format!("(({}).len() as i64)", recv.code),
            JsType::Num,
        )),
        JsType::StrArrRef => Ok(JsValue::new(
            format!("({}.len() as i64)", recv.code),
            JsType::Num,
        )),
        JsType::NumArr => Ok(JsValue::new(
            format!("(({}).len() as i64)", recv.code),
            JsType::Num,
        )),
        JsType::VecStr => Ok(JsValue::new(
            format!("({}.len() as i64)", recv.code),
            JsType::Num,
        )),
        JsType::OptStrArr => Ok(JsValue::new(
            format!("({}.as_ref().map_or(0, |v| v.len() as i64))", recv.code),
            JsType::Num,
        )),
        _ => Err(TranslateError::unsupported(
            "length_on_non_array",
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_has(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
    arg0: &JsValue,
) -> Result<JsValue, TranslateError> {
    // JS `set.has(x)` — membership on the deduped Vec<String>.
    // `x` is a string here (the corpus only ever stores strings);
    // an OptStr needle matches nothing when None.
    // `map.has(k)` — key test on the entry vec.
    if recv.ty == JsType::StrMap {
        let vals = call_args_to_owned_strings(args, ctx, scope)?;
        let k = vals.first().cloned().unwrap_or_else(|| "\"\"".to_string());
        return Ok(JsValue::new(
            format!("{}.iter().any(|(k, _)| *k == {k})", recv.code),
            JsType::Bool,
        ));
    }
    // N23f: `map.has(k)` on a JSON-value map — same key test over the
    // `Vec<(String, Value)>` entries (routes/92 uniqueFilesMap).
    if recv.ty == JsType::JsonMap {
        let vals = call_args_to_owned_strings(args, ctx, scope)?;
        let k = vals.first().cloned().unwrap_or_else(|| "\"\"".to_string());
        return Ok(JsValue::new(
            format!("{}.iter().any(|(k, _)| *k == {k})", recv.code),
            JsType::Bool,
        ));
    }
    // A module-level `const s = new Set([...])` inlines as a
    // Vec<String> (str_arr), so `.has` must accept it too.
    if !matches!(recv.ty, JsType::StrSet | JsType::VecStr) {
        return Err(TranslateError::unsupported(
            "method_has",
            format!("recv type: {}", recv.ty.name()),
        ));
    }
    // Coerce the needle to a &str-ish value. `Vec<String>::contains`
    // needs `&String`; the iter().any form compares `s.as_str()`.
    Ok(JsValue::new(
        match arg0.ty {
            JsType::Str => format!(
                "{}.contains(&({}))",
                vec_lit_as_slice(&recv.code),
                arg0.code
            ),
            JsType::OptStr => format!(
                "{}.is_some_and(|v| {}.iter().any(|s| s.as_str() == v))",
                arg0.opt_str_ref(),
                vec_lit_as_slice(&recv.code)
            ),
            // Dynamic-JSON string leaf (`ctx["短信模板编码"]`).
            JsType::Json => format!(
                "{}.as_str().is_some_and(|v| {}.iter().any(|s| s.as_str() == v))",
                arg0.code,
                vec_lit_as_slice(&recv.code)
            ),
            JsType::OptJson => format!(
                "{}.as_ref().and_then(|x| x.as_str()).is_some_and(|v| {}.iter().any(|s| s.as_str() == v))",
                arg0.code,
                vec_lit_as_slice(&recv.code)
            ),
            _ => format!(
                "{}.iter().any(|s| s.as_str() == {})",
                vec_lit_as_slice(&recv.code),
                arg0.code
            ),
        },
        JsType::Bool,
    ))
}

fn mc_set_json_map(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // N20: `map.set(k, jsonValue)` — upsert into a
    // `Vec<(String, serde_json::Value)>` (routes/49 lastOrderMap).
    // The key marshals as an owned string; the value as a Value
    // (scalars via to_value, JSON locals cloned).
    // N23f: only the KEY goes through the owned-string marshalling —
    // the value is translated below with its own type ladder. Passing
    // both args through `call_args_to_owned_strings` failed a struct
    // value (routes/92: `uniqueFilesMap.set(file.file_name, file)`)
    // before the value arm could see it.
    if args.is_empty() {
        return Err(TranslateError::unsupported("method_set_arity", "0 args"));
    }
    let k_vals = call_args_to_owned_strings(&args[..1], ctx, scope)?;
    let k = k_vals
        .first()
        .cloned()
        .unwrap_or_else(|| "\"\"".to_string());
    let arg1 = args[1]
        .as_expression()
        .ok_or_else(|| TranslateError::unsupported("method_set_arg", "set needs expressions"))?;
    let v = translate_expr(arg1, ctx, scope)?;
    let v_code = match v.ty {
        JsType::OptJson => {
            // A kept JSON leaf is Option<Value> — absent = JS null.
            format!("{}.unwrap_or(serde_json::Value::Null)", v.code)
        }
        JsType::Json | JsType::Any | JsType::JsonVec => {
            if crate::rust_translator::jsvalue::is_rust_identifier(&v.code) {
                format!("({}).clone()", v.code)
            } else {
                v.code.clone()
            }
        }
        _ => format!(
            "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
            crate::rust_translator::expr::unwrap_arg_parens(&v.value_arg())
        ),
    };
    Ok(JsValue::new(
        format!(
            "{{ let __k = ({k}).to_string(); let __v = {v}; if let Some(__e) = {m}.iter_mut().find(|(k, _)| *k == __k) {{ __e.1 = __v; }} else {{ {m}.push((__k, __v)); }} }}",
            k = k,
            v = v_code,
            m = recv.code
        ),
        JsType::Unit,
    ))
}

fn mc_add(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
    arg0: &JsValue,
) -> Result<JsValue, TranslateError> {
    // JS `set.add(x)` — a NO-OP when x is already present. Modeled on
    // the deduped Vec<String>: push only when absent. The expression
    // value is the set itself in JS, but every corpus call site is
    // statement-position, so Unit closes the type without loss.
    if recv.ty != JsType::StrSet {
        return Err(TranslateError::unsupported(
            "method_add",
            format!("recv type: {}", recv.ty.name()),
        ));
    }
    let a0 = arg0.clone();
    // JS `set.add(undefined)` is a no-op (undefined never equals a
    // stored string). An OptStr argument therefore guards on is_some
    // rather than pushing "".
    if a0.ty == JsType::OptStr {
        return Ok(JsValue::new(
            format!(
                "{{ if let Some(__e) = {} {{ if !{}.contains(&__e) {{ {}.push(__e); }} }} }}",
                a0.code, recv.code, recv.code
            ),
            JsType::Unit,
        ));
    }
    // A JSON-produced element (`jsonArr.forEach(item =>
    // set.add(item))`, remind_task.js::readRemindConfig): the set
    // stores strings, so a JSON string passes through unchanged and
    // any other scalar keeps its JSON text — JS `String(v)` for a
    // number/bool. `[...set]` then rebuilds the same array in JS.
    if a0.ty == JsType::Json {
        return Ok(JsValue::new(
            format!(
                "{{ let __e = ({c}).as_str().map(|s| s.to_string()).unwrap_or_else(|| ({c}).to_string()); if !{r}.contains(&__e) {{ {r}.push(__e); }} }}",
                c = a0.code,
                r = recv.code
            ),
            JsType::Unit,
        ));
    }
    let item = call_args_to_owned_strings(args, ctx, scope)?;
    let item = item.first().cloned().unwrap_or_else(|| "\"\"".to_string());
    Ok(JsValue::new(
        format!(
            "{{ let __e = {item}; if !{}.contains(&__e) {{ {}.push(__e); }} }}",
            recv.code, recv.code
        ),
        JsType::Unit,
    ))
}

fn mc_splice(
    recv: &JsValue,
    args: &[Argument<'_>],
    arg0: &JsValue,
) -> Result<JsValue, TranslateError> {
    // JS `arr.splice(i, 1)` in STATEMENT position: the call's value
    // is the removed-slice array, and every corpus call site discards
    // it (`man_set_status` verifyScene / verifyArchivingScene,
    // routes/91, routes/189), so `Unit` closes the type without loss.
    // The delete count must be the literal 1 — the corpus never drops
    // more and never omits it.
    // S1 anchor (emitted): ES 23.1.3.31 splice — registered: delete count
    // must be the literal 1, a negative index is NOT modeled (casts to a
    // huge usize and turns into a no-op), and the removed-slice value is
    // discarded (Unit) — every corpus site is `splice(i, 1)` on a forward
    // loop counter in statement position.
    let count_is_one = matches!(
    args.get(1).and_then(|a| a.as_expression()),
    Some(Expression::NumericLiteral(l)) if l.value == 1.0
    );
    if !count_is_one {
        return Err(TranslateError::unsupported(
            "method_splice_count",
            format!("{} args, delete count {count_is_one}", args.len()),
        ));
    }
    let idx = arg0.code.clone();
    // Negative indexes are NOT modeled (the corpus only splices a
    // forward loop counter): a `-1` casts to a huge usize and the
    // bounds check turns the call into a no-op instead of JS's
    // splice-from-the-end.
    let guard = |len_expr: &str| {
        format!("let __i = ({idx}) as usize; if __i < {len_expr} {{ __removed = Some(__i); }}")
    };
    let code = match recv.ty {
        // Dynamic-JSON array (a helper param whose only use is this
        // mutation plus `.length`). A non-array receiver is a JS
        // TypeError; here it is a no-op, matching the falsy-guard
        // patterns every call site already wraps this in.
        JsType::Json | JsType::Any => format!(
            "{{ if let Some(__a) = {}.as_array_mut() {{ let mut __removed: Option<usize> = None; {} if let Some(__i) = __removed {{ __a.remove(__i); }} }} }}",
            recv.code,
            guard("__a.len()")
        ),
        JsType::JsonVec | JsType::VecStr | JsType::StrSet => format!(
            "{{ let mut __removed: Option<usize> = None; {} if let Some(__i) = __removed {{ {}.remove(__i); }} }}",
            guard(&format!("{}.len()", recv.code)),
            recv.code
        ),
        _ => {
            return Err(TranslateError::unsupported(
                "method_splice",
                format!("recv type: {}", recv.ty.name()),
            ));
        }
    };
    Ok(JsValue::new(code, JsType::Unit))
}

fn mc_at(recv: &JsValue, args: &[Argument<'_>]) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 23.1.3.1 Array.prototype.at — literal index
    // only (negative counts from the end); out of bounds is `None`
    // (undefined). A STRING receiver is not translated (corpus at() sites
    // are all arrays).
    let lit = match args.first().and_then(|a| a.as_expression()) {
        Some(Expression::NumericLiteral(l)) if l.value.fract() == 0.0 => l.value as i64,
        _ => {
            return Err(TranslateError::unsupported(
                "method_at_index",
                "only an integer literal index is supported",
            ));
        }
    };
    let index = if lit >= 0 {
        format!("{lit}")
    } else {
        format!("{}.len().saturating_sub({})", recv.code, -lit)
    };
    match recv.ty {
        JsType::VecStr | JsType::StrSet => Ok(JsValue::new(
            format!("{}.{}.cloned()", recv.code, vec_index_access_str(&index)),
            JsType::OptStr,
        )),
        JsType::JsonVec => Ok(JsValue::new(
            format!("{}.{}.cloned()", recv.code, vec_index_access_str(&index)),
            JsType::OptJson,
        )),
        // N21: a dynamic-JSON slot holding a runtime array
        // (`ruleNames.at(0)?.rule_pk`, routes/112).
        JsType::Json | JsType::Any => Ok(JsValue::new(
            format!(
                "{}.as_array().and_then(|a| a.{}).cloned()",
                recv.code,
                vec_index_access_str(&index)
            ),
            JsType::OptJson,
        )),
        _ => Err(TranslateError::unsupported(
            "method_at",
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_unshift(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 23.1.3.37 unshift — prepend in argument
    // order, return the new length (element insert at a rising index).
    if args.is_empty() {
        let len = match recv.ty {
            JsType::VecStr | JsType::JsonVec | JsType::StrSet => {
                format!("{}.len() as i64", recv.code)
            }
            JsType::Json | JsType::Any => {
                format!("{}.as_array().map_or(0i64, |a| a.len() as i64)", recv.code)
            }
            _ => {
                return Err(TranslateError::unsupported(
                    "method_unshift",
                    format!("recv type: {}", recv.ty.name()),
                ));
            }
        };
        return Ok(JsValue::new(format!("{{ {len} }}"), JsType::Num));
    }
    let items: Vec<String> = match recv.ty {
        JsType::VecStr | JsType::StrSet => call_args_to_owned_strings(args, ctx, scope)?,
        JsType::JsonVec => {
            let mut out = Vec::with_capacity(args.len());
            for a in args.iter() {
                let e = a.as_expression().ok_or_else(|| {
                    TranslateError::unsupported(
                        "method_unshift",
                        format!("{} argument", expr_variant_name_spread(a)),
                    )
                })?;
                let v = translate_expr(e, ctx, scope)?;
                out.push(push_element_value(e, &v)?);
            }
            out
        }
        JsType::Json | JsType::Any => {
            let mut out = Vec::with_capacity(args.len());
            for a in args.iter() {
                let e = a.as_expression().ok_or_else(|| {
                    TranslateError::unsupported(
                        "method_unshift",
                        format!("{} argument", expr_variant_name_spread(a)),
                    )
                })?;
                let v = translate_expr(e, ctx, scope)?;
                out.push(push_element_value(e, &v)?);
            }
            return Ok(JsValue::new(
                format!(
                    concat!(
                        "{{ if let Some(__a) = {}.as_array_mut() {{ let __items = vec![{}]; for (__i, __v) in __items.into_iter().enumerate() {{ __a.insert(__i, __v); }} }} ",
                        "{}.as_array().map_or(0i64, |a| a.len() as i64) }}"
                    ),
                    recv.code,
                    out.join(", "),
                    recv.code
                ),
                JsType::Num,
            ));
        }
        _ => {
            return Err(TranslateError::unsupported(
                "method_unshift",
                format!("recv type: {}", recv.ty.name()),
            ));
        }
    };
    Ok(JsValue::new(
        format!(
            "{{ let __items = vec![{}]; for (__i, __v) in __items.into_iter().enumerate() {{ {}.insert(__i, __v); }} {}.len() as i64 }}",
            items.join(", "),
            recv.code,
            recv.code
        ),
        JsType::Num,
    ))
}

fn mc_push(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 23.1.3.23 push — statement-position pushes/
    // extends. Registered: the expression VALUE (new length) is not
    // produced (Unit); every corpus site discards it.
    // Statement-position `arr.push(x)` handled in expr-stmt path;
    // expression-position push returns the new length (rare) — here
    // we support the stmt form via a Unit value carrying the push.
    match recv.ty {
        // `Vec<String>` receiver with spread support (N17a):
        // `input.push(...modification.input)` / `input.push(...[s1, s2])`
        // (js/ai.js saveAIAcceptResult). Each non-spread arg is an owned
        // String push; each spread source extends the vec:
        // - VecStr/StrSet   -> clone elements
        // - OptStrArr       -> flatten + clone
        // - JsonVec/Json/Any -> as_array + per-element string render
        //   (JS pushes String(elem): strings verbatim, non-strings via
        //   the JSON text render used by the string-leaf widening rule).
        JsType::VecStr => {
            let mut pushes: Vec<String> = Vec::new();
            let mut extends: Vec<String> = Vec::new();
            for a in args.iter() {
                if let Argument::SpreadElement(sp) = a {
                    let v = translate_expr(&sp.argument, ctx, scope)?;
                    let ext = match v.ty {
                        // Bare `extend(..)` is an expression statement —
                        // the `;` must be inside the emitted line (the
                        // stmt path embeds multi-line Unit code as-is).
                        JsType::VecStr | JsType::StrSet => {
                            format!("{}.extend({});", recv.code, v.code)
                        }
                        JsType::OptStrArr => format!(
                            "if let Some(__a) = {}.as_ref() {{ {}.extend(__a.iter().cloned()); }}",
                            v.code, recv.code
                        ),
                        JsType::JsonVec | JsType::Json | JsType::Any => {
                            format!(
                                "if let Some(__a) = {src}.as_array() {{ {recv}.extend(__a.iter().map(|e| e.as_str().map(|s| s.to_string()).unwrap_or_else(|| e.to_string()))); }}",
                                src = v.code,
                                recv = recv.code
                            )
                        }
                        _ => {
                            return Err(TranslateError::unsupported(
                                "push_spread_source",
                                format!("spread source type: {}", v.ty.name()),
                            ));
                        }
                    };
                    extends.push(ext);
                } else {
                    let owned = call_args_to_owned_strings(std::slice::from_ref(a), ctx, scope)?
                        .into_iter()
                        .next()
                        .unwrap_or_default();
                    pushes.push(owned);
                }
            }
            Ok(push_extend_out(&recv.code, &pushes, &extends))
        }
        // Vec<serde_json::Value> local (e.g. 160/附件上传
        // `uploadFile.push({file_name: item.file_name, ...})` /
        // `uploadFile.push(...(file_list || []))`). Each argument is
        // translated to a serde_json::Value expression:
        // - object literal     -> json!({...})
        // - spread array       -> extend (multiple elements)
        // - CardJson / JsonValue element -> .clone()
        // - scalar             -> serde_json::to_value
        JsType::JsonVec => {
            let mut pushes: Vec<String> = Vec::new();
            let mut extends: Vec<String> = Vec::new();
            for a in args.iter() {
                if let Argument::SpreadElement(sp) = a {
                    // A member chain rooted at a JSON local keeps its
                    // array shape only through `json_array_source` —
                    // plain translation types `resp["serialNumberInfo"]`
                    // as an optional string leaf and loses it.
                    if let Some(arr) = json_array_source(&sp.argument, ctx, scope)? {
                        extends.push(format!(
                            "if let Some(__a) = {arr} {{ {}.extend(__a.iter().cloned()); }}",
                            recv.code
                        ));
                        continue;
                    }
                    let v = translate_expr(&sp.argument, ctx, scope)?;
                    // `(x || [])` on a JsonVec local — logical pairing
                    // yields the same JsonVec; serialize as Value::Array.
                    let ext = match v.ty {
                        JsType::JsonVec => format!("{}.extend({})", recv.code, v.code),
                        JsType::Json | JsType::Any => format!(
                            "if let Some(arr) = {}.as_array() {{ {}.extend(arr.iter().cloned()) }}",
                            v.code, recv.code
                        ),
                        // String list (`keys.push(...temp)`) — each
                        // element becomes a JSON string.
                        JsType::VecStr | JsType::StrSet => format!(
                            "{}.extend({}.iter().map(|e| serde_json::Value::String(e.clone())))",
                            recv.code, v.code
                        ),
                        _ => {
                            return Err(TranslateError::unsupported(
                                "push_spread_source",
                                format!("spread source type: {}", v.ty.name()),
                            ));
                        }
                    };
                    extends.push(ext);
                } else {
                    let arg_expr = a.as_expression().ok_or_else(|| {
                        TranslateError::unsupported("push_arg_form", "non-expression push argument")
                    })?;
                    let v = translate_expr(arg_expr, ctx, scope)?;
                    let val = push_element_value(arg_expr, &v)?;
                    pushes.push(val);
                }
            }
            Ok(push_extend_out(&recv.code, &pushes, &extends))
        }
        // Owned struct-list local (an array of projection structs,
        // fresh from `serde_json::from_str::<Vec<RouteNN>>`):
        // `checkDefenseLabel` builds `[DEFAULT_ADDR_LABEL]` where the
        // element is an object literal typed as a projection struct.
        // Clone-compare against an instance-shaped literal keeps the
        // std derive (PartialEq on a field subset is not reliable).
        JsType::StructArr => {
            let items = call_args_to_owned_strings(args, ctx, scope)?;
            Ok(JsValue::new(
                format!("__sarr_push_strings({}, [{}])", recv.code, items.join(", ")),
                JsType::Unit,
            ))
        }
        // Dynamic `serde_json::Value` that holds an array at runtime —
        // a field destructured out of a JSON-returning helper
        // (`const {input, modifyContent} = updateOrderInfo(...)`,
        // routes/32订单修改.js, where `input` is a string list built
        // by `.push(...)` and read via `.join("\n")`). The static type
        // cannot know it is an array, so mutate in place at runtime:
        // `Value::Null` (absent) and non-arrays become an array, the
        // way JS auto-creates one on first push. `push(x)` alone is
        // not enough — JS pushes ONE element, so a spread needs
        // `extend`.
        JsType::Json | JsType::Any => {
            let mut out_code = format!(
                "if !{}.is_array() {{ {} = serde_json::Value::Array(Vec::new()); }}\n",
                recv.code, recv.code
            );
            for a in args.iter() {
                if let Argument::SpreadElement(sp) = a {
                    let v = translate_expr(&sp.argument, ctx, scope)?;
                    // The source element type must match the Value
                    // destination. A Value-shaped source keeps the
                    // `.as_array()` guard; a STRING list source has
                    // no `as_array()` — bind the list directly and
                    // map each element into `Value::String` (ai.js
                    // lib fn whose `input` slot was widened to a
                    // Value by the json-slot hints while the spread
                    // source is a `Vec<String>` — E0271).
                    let extend_stmt = match v.ty {
                        JsType::VecStr | JsType::StrArr | JsType::StrArrRef => format!(
                            "if let Some(__dst) = {}.as_array_mut() {{ __dst.extend({}.iter().map(|s| serde_json::Value::String(s.clone()))); }}\n",
                            recv.code, v.code
                        ),
                        JsType::OptStrArr => format!(
                            "if let Some(__src) = {}.as_ref() {{ if let Some(__dst) = {}.as_array_mut() {{ __dst.extend(__src.iter().map(|s| serde_json::Value::String(s.clone()))); }} }}\n",
                            v.code, recv.code
                        ),
                        _ => format!(
                            "if let Some(__arr) = {}.as_array() {{ if let Some(__dst) = {}.as_array_mut() {{ __dst.extend(__arr.iter().cloned()); }} }}\n",
                            v.code, recv.code
                        ),
                    };
                    out_code.push_str(&extend_stmt);
                } else {
                    let v = translate_expr(
                        a.as_expression().ok_or_else(|| {
                            TranslateError::unsupported(
                                "push_arg_form",
                                "non-expression push argument",
                            )
                        })?,
                        ctx,
                        scope,
                    )?;
                    let val = match v.ty {
                        // A bare-identifier element (a closure param
                        // bound by reference, or a Value local read after the
                        // push) must be cloned into the list — JS push keeps the
                        // source alive (func/control_black_id `num`,
                        // routes/78 `phone_access`).
                        JsType::Json | JsType::Any => {
                            if crate::rust_translator::jsvalue::is_rust_identifier(&v.code) {
                                format!("{}.clone()", v.code)
                            } else {
                                v.code.clone()
                            }
                        }
                        _ => format!(
                            "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
                            crate::rust_translator::expr::unwrap_arg_parens(&v.value_arg())
                        ),
                    };
                    out_code.push_str(&format!(
                        "if let Some(__dst) = {}.as_array_mut() {{ __dst.push({}); }}\n",
                        recv.code, val
                    ));
                }
            }
            Ok(JsValue::new(out_code, JsType::Unit))
        }
        // N21/G1: a push onto an OPTIONAL list (`productNameList`,
        // routes/189.js). JS pushes onto the array it holds; an
        // absent list would throw, and the corpus always
        // initialises it, so the push happens when it is present.
        JsType::OptStrArr | JsType::OptList => {
            let mut out_code = String::new();
            for a in args.iter() {
                let arg_expr = a.as_expression().ok_or_else(|| {
                    TranslateError::unsupported("push_arg_form", "non-expression push argument")
                })?;
                let v = translate_expr(arg_expr, ctx, scope)?;
                // The element shape follows the LIST: a string list
                // takes strings, a struct list takes JSON values.
                let recv_ty = recv.ty.clone();
                // v.ty is cloned, not moved: `value_arg` borrows `v`
                // (a partial move of v.ty would make &self unavailable).
                let val = match (recv_ty, v.ty.clone()) {
                    (JsType::OptStrArr, JsType::Str) => v.code.clone(),
                    (JsType::OptStrArr, JsType::OptStr) => {
                        format!("{}.unwrap_or_default().to_string()", v.opt_str_ref())
                    }
                    (JsType::OptStrArr, JsType::Json) => {
                        format!("{}.to_string()", v.code)
                    }
                    (JsType::OptStrArr, _) => format!("{}.to_string()", v.code),
                    (_, JsType::Json | JsType::Any) => v.code.clone(),
                    (_, JsType::Str) => {
                        format!("serde_json::Value::String({}.to_string())", v.code)
                    }
                    _ => format!(
                        "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
                        crate::rust_translator::expr::unwrap_arg_parens(&v.value_arg())
                    ),
                };
                out_code.push_str(&format!(
                    "if let Some(__dst) = {}.as_mut() {{ __dst.push({}); }}\n",
                    recv.code, val
                ));
            }
            Ok(JsValue::new(out_code, JsType::Unit))
        }
        _ => Err(TranslateError::unsupported(
            "push_on_non_vec",
            format!("recv type: {} [{}]", recv.ty.name(), recv.code),
        )),
    }
}

fn mc_join(
    recv: &JsValue,
    args: &[Argument<'_>],
    arg0: &JsValue,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 23.1.3.18 join — missing separator defaults
    // to ","; VecStr elements are strings by construction. Registered:
    // JsonVec/Json element stringification uses the JSON text for
    // non-string leaves (JS ToString: objects -> "[object Object]").
    // JS `arr.join(separator)` -> String; a MISSING separator
    // defaults to "," (routes/119 `save_param_temp[key].join()`).
    // Supports Vec<String> and Option<Vec<String>> receivers.
    let sep = if args.is_empty() {
        "\",\"".to_string()
    } else {
        match arg0.ty {
            JsType::Str => arg0.code.clone(),
            _ => {
                return Err(TranslateError::unsupported(
                    "join_sep_type",
                    format!("separator: {}", arg0.ty.name()),
                ));
            }
        }
    };
    match recv.ty {
        JsType::VecStr | JsType::StrSet => Ok(JsValue::new(
            format!("{}.join({})", vec_lit_as_slice(&recv.code), sep),
            JsType::Str,
        )),
        JsType::StrArr | JsType::StrArrRef => Ok(JsValue::new(
            format!("{}.join({})", vec_lit_as_slice(&recv.code), sep),
            JsType::Str,
        )),
        JsType::OptStrArr => Ok(JsValue::new(
            format!(
                "{}.as_ref().map_or(String::new(), |v| v.join({}))",
                recv.code, sep
            ),
            JsType::Str,
        )),
        // Vec<serde_json::Value> of code strings (find/filter/map
        // result): `codes.join('","')` builds a GraphQL code list.
        // Stringify each element with JS semantics — a string leaf
        // verbatim, anything else via its JSON text.
        JsType::JsonVec => Ok(JsValue::new(
            format!(
                "{}.iter().map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string())).collect::<Vec<String>>().join({})",
                recv.code, sep
            ),
            JsType::Str,
        )),
        // A dynamic-JSON value holding a runtime array (`order
        // .attr_list` leaf): narrow to an array, then stringify.
        JsType::Json | JsType::Any => Ok(JsValue::new(
            format!(
                "{}.as_array().map_or(Vec::new(), |a| a.iter().map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string())).collect::<Vec<String>>()).join({})",
                recv.code, sep
            ),
            JsType::Str,
        )),
        // JSON-leaf chain typed OptStr (string extraction, `order.
        // sale_phone` list) or an OPTIONAL JSON value (N21/G1,
        // `mediaIds.join(",")`, routes/189.js) — the runtime value
        // may be an array of strings; join the kept Value's array
        // (an absent value joins to "").
        JsType::OptStr | JsType::OptJson => {
            let src = match recv.json_leaf_truthy.as_ref() {
                Some(keep) => keep.clone(),
                None => format!(
                    "{}.as_ref().map_or(serde_json::Value::Null, |v| v.clone())",
                    recv.code
                ),
            };
            Ok(JsValue::new(
                format!(
                    "({}).as_array().map_or(Vec::new(), |a| a.iter().map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string())).collect::<Vec<String>>()).join({})",
                    src, sep
                ),
                JsType::Str,
            ))
        }
        _ => Err(TranslateError::unsupported(
            "join_on_non_array",
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_split(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // JS `str.split(sep)` -> Vec<String>.
    // Works on String and OptStr (null-coerced to "" first).
    let sep_arg = args
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported(
                "split_no_separator",
                "split() requires a separator argument",
            )
        })?;
    let sep = translate_expr(sep_arg, ctx, scope)?;
    let sep_lit = match sep.ty {
        JsType::Str => sep.code.clone(),
        _ => {
            return Err(TranslateError::unsupported(
                "split_sep_type",
                format!("separator: {}", sep.ty.name()),
            ));
        }
    };
    match recv.ty {
        JsType::Str => Ok(JsValue::new(
            format!(
                "{}.split({}).map(|s| s.to_string()).collect::<Vec<String>>()",
                recv.code, sep_lit
            ),
            JsType::VecStr,
        )),
        JsType::OptStr => Ok(JsValue::new(
            format!(
                "{}.unwrap_or(\"\").split({}).map(|s| s.to_string()).collect::<Vec<String>>()",
                recv.opt_str_ref(),
                sep_lit
            ),
            JsType::VecStr,
        )),
        // L5b: dynamic JSON string leaf (getNestedValue, splitIdCar
        // etc. — the leaf carries the string at runtime).
        JsType::Json => Ok(JsValue::new(
            format!(
                "{}.as_str().unwrap_or(\"\").split({}).map(|s| s.to_string()).collect::<Vec<String>>()",
                recv.code, sep_lit
            ),
            JsType::VecStr,
        )),
        JsType::OptJson => Ok(JsValue::new(
            format!(
                "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\").split({}).map(|s| s.to_string()).collect::<Vec<String>>()",
                recv.code, sep_lit
            ),
            JsType::VecStr,
        )),
        _ => Err(TranslateError::unsupported(
            "split_on_non_string",
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_substring(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 22.1.3.25 substring — char-based bounds,
    // negative→0 clamp, start>end swap, missing end→to-end (i64::MAX
    // sentinel). BMP-exact; astral chars count 1 vs 2 UTF-16 units
    // (registered — corpus never splits surrogates).
    // L5b: JS String.prototype.substring(start, end?) — char-based
    // (UTF-16 code units in JS; the corpus never splits surrogates,
    // so chars() is the faithful mapping). start>end swaps, negative
    // clamps to 0, missing end → end of string. Result: String.
    let start_v = translate_expr(
        args.first()
            .and_then(|a| a.as_expression())
            .ok_or_else(|| {
                TranslateError::unsupported("substring_no_start", "substring(start) required")
            })?,
        ctx,
        scope,
    )?;
    let end_v = match args.get(1).and_then(|a| a.as_expression()) {
        Some(e) => Some(translate_expr(e, ctx, scope)?),
        None => None,
    };
    // Coerce both bounds to i64 (JS ToInteger). `unwrap_or(0)` is the
    // identity-`map_or` form clippy map_or_identity wants.
    let start_i = match start_v.ty {
        JsType::Num | JsType::Float => start_v.code.clone(),
        JsType::OptNum => format!("{}.unwrap_or(0)", start_v.code),
        _ => {
            return Err(TranslateError::unsupported(
                "substring_bound_type",
                format!("start: {}", start_v.ty.name()),
            ));
        }
    };
    let end_i = match end_v {
        Some(v) => match v.ty {
            JsType::Num | JsType::Float => v.code.clone(),
            JsType::OptNum => format!("{}.unwrap_or(0)", v.code),
            _ => {
                return Err(TranslateError::unsupported(
                    "substring_bound_type",
                    format!("end: {}", v.ty.name()),
                ));
            }
        },
        // usize::MAX = to end of string.
        None => "usize::MAX as i64".to_string(),
    };
    // Receiver coercion to &str.
    let recv_s = match recv.ty {
        JsType::Str | JsType::VecStrElem => recv.code.clone(),
        JsType::OptStr => recv.unwrap_str_or_empty(),
        JsType::Json => format!("{}.as_str().unwrap_or(\"\")", recv.code),
        JsType::OptJson => format!(
            "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\")",
            recv.code
        ),
        _ => {
            return Err(TranslateError::unsupported(
                "method_substring",
                format!("recv type: {}", recv.ty.name()),
            ));
        }
    };
    // B5d pass 3: a non-negative literal bound is provably >= 0, so
    // `({bound}).max(0)` is the identity — emit the bare bound and drop
    // the clamp (removes `never_smaller_than_zero` on the output). Any
    // other bound keeps the clamp to preserve the JS negative-to-zero
    // coercion; expression and `_i64`-suffixed bounds stay untouched.
    let a_clamped = if is_nonneg_literal(&start_i) {
        start_i
    } else {
        format!("({start_i}).max(0)")
    };
    let b_clamped = if is_nonneg_literal(&end_i) {
        end_i
    } else {
        format!("({end_i}).max(0)")
    };
    Ok(JsValue::new(
        format!(
            // The receiver is materialized as an OWNED String: several
            // receivers are temporaries (`x.get("k")...map(|s|
            // s.to_string())`), and `let __sub_s = &(<temp>)` would
            // drop the temporary at the end of the statement while
            // `__sub_s` is still borrowed later (E0716).
            "{{ let __sub_s = ({recv}).to_string(); \
    let __sub_a = {a}; \
    let __sub_b = {b}; \
    let (__sub_a, __sub_b) = if __sub_a > __sub_b {{ (__sub_b, __sub_a) }} else {{ (__sub_a, __sub_b) }}; \
    __sub_s.chars().skip(__sub_a as usize).take((__sub_b - __sub_a) as usize).collect::<String>() }}",
            recv = recv_s,
            a = a_clamped,
            b = b_clamped
        ),
        JsType::Str,
    ))
}

fn mc_pad_start(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 22.1.3.17 padStart — `format!("{:fill>w$}")`
    // pads on the char count (== UTF-16 units for all BMP text; an astral
    // char counts 1 here vs 2 in JS — registered). Fill string is limited to
    // a single literal char (translator rejects others; corpus is 100%
    // `padStart(w, "0")` date components) — ES repeats/truncates arbitrary
    // fill strings, registered.
    // L5b: JS padStart(width, fill) — the corpus is 100% zero-fill
    // with numeric widths (`padStart(2, '0')` date components).
    let width_v = translate_expr(
        args.first()
            .and_then(|a| a.as_expression())
            .ok_or_else(|| {
                TranslateError::unsupported("padStart_no_width", "padStart(width) required")
            })?,
        ctx,
        scope,
    )?;
    let fill_lit = match args.get(1).and_then(|a| a.as_expression()) {
        Some(Expression::StringLiteral(s)) => {
            let mut chars = s.value.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c != '0' && c != '>' && c != '<' && c != '^' => {
                    Some(c.to_string())
                }
                (Some('0'), None) => Some("0".to_string()),
                _ => None,
            }
        }
        _ => None,
    };
    let fill = fill_lit.ok_or_else(|| {
        TranslateError::unsupported("padStart_fill", "only single-char literal fill supported")
    })?;
    let width = match width_v.ty {
        JsType::Num => width_v.code.clone(),
        _ => {
            return Err(TranslateError::unsupported(
                "method_padStart",
                format!("width: {}", width_v.ty.name()),
            ));
        }
    };
    // `{:fill>width$}` right-aligns (padStart semantics).
    let body = format!(
        "format!(\"{{:{}>width$}}\", __pad_s, width = {})",
        fill, width
    );
    let recv_s = match recv.ty {
        JsType::Str | JsType::VecStrElem => Ok(recv.code.clone()),
        JsType::OptStr => Ok(recv.unwrap_str_or_empty()),
        JsType::Json => Ok(format!("{}.as_str().unwrap_or(\"\")", recv.code)),
        JsType::OptJson => Ok(format!(
            "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\")",
            recv.code
        )),
        _ => Err(TranslateError::unsupported(
            "method_padStart",
            format!("recv type: {}", recv.ty.name()),
        )),
    }?;
    Ok(JsValue::new(
        format!("{{ let __pad_s = {}; {} }}", recv_s, body),
        JsType::Str,
    ))
}

fn mc_slice(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 22.1.3.22 slice — negative bounds count from
    // the end, bounds clamp to [0, len], and start>end yields EMPTY (ES
    // does NOT swap; the pre-audit emission swapped and returned the inner
    // span — fixed 2026-11-27, matrix cell slice-inverted). BMP-exact;
    // astral chars count 1 vs 2 units (registered).
    // JS `s.slice(start, end?)`. Unlike `substring`, negative bounds
    // count from the END and are NOT swapped when start > end.
    //
    // Two receiver shapes occur in the corpus:
    //   - a string (Str / VecStrElem / OptStr / Json leaf) —
    //     `blackCertPk.slice(0, 6)`;
    //   - an array (VecStr / JsonVec) — `duplicateOrders.slice(0, 5)`
    //     feeding `.map(..)`.
    let start_v = translate_expr(
        args.first()
            .and_then(|a| a.as_expression())
            .ok_or_else(|| {
                TranslateError::unsupported("slice_no_start", "slice(start) required")
            })?,
        ctx,
        scope,
    )?;
    let end_v = match args.get(1).and_then(|a| a.as_expression()) {
        Some(e) => Some(translate_expr(e, ctx, scope)?),
        None => None,
    };
    let bound = |v: &JsValue, what: &str| -> Result<String, TranslateError> {
        match v.ty {
            // Whole-expression slots below (`if {a} < 0`, `{a} + len`,
            // `else {{ {a} }}`): a self-parenthesized binary drops its layer.
            JsType::Num | JsType::Float => {
                Ok(crate::rust_translator::expr::unwrap_outer_parens(&v.code).to_string())
            }
            JsType::OptNum => Ok(format!(
                "{}.unwrap_or(0)",
                crate::rust_translator::expr::method_recv(&v.code)
            )),
            _ => Err(TranslateError::unsupported(
                format!("method_slice_{what}"),
                format!("bound type: {}", v.ty.name()),
            )),
        }
    };
    let start_i = bound(&start_v, "start")?;
    // No end bound: a large sentinel means "to the end" for both the
    // string and the array paths below.
    let end_i = match end_v {
        Some(v) => bound(&v, "end")?,
        None => "i64::MAX".to_string(),
    };
    // JS slice bounds are signed: negative counts from the end. Fold
    // each bound against the receiver length inline so both shapes
    // share the same normalization block.
    //
    // An integer LITERAL bound (or the i64::MAX end sentinel) folds
    // statically — a constant comparison `0 < 0` / `i64::MAX < 0` would
    // otherwise be clippy eq_op / absurd_extreme_comparisons. A
    // non-literal bound keeps the variable signed-bound `if` form.
    let fold = |c: &str| -> String {
        // Peel ONE layer of outer parens: the bound may arrive as a
        // parenthesized scalar `(0)`, which parses as a tuple-ish token.
        let mut cand = c.trim();
        if cand.starts_with('(') && cand.ends_with(')') && cand.len() >= 2 {
            cand = cand[1..cand.len() - 1].trim();
        }
        let v = if cand == "i64::MAX" {
            Some(i64::MAX)
        } else {
            cand.parse::<i64>().ok()
        };
        match v {
            Some(x) if x < 0 => format!("{cand} + __sl_len"),
            Some(_) => cand.to_string(),
            None => format!("if {c} < 0 {{ {c} + __sl_len }} else {{ {c} }}"),
        }
    };
    let norm = |len_expr: &str, a: &str, b: &str| {
        format!(
            "{{ let __sl_len = {len} as i64; \
    let __sl_a = {fa}; \
    let __sl_b = {fb}; \
    let __sl_a = __sl_a.clamp(0, __sl_len) as usize; \
    let __sl_b = __sl_b.clamp(0, __sl_len) as usize; \
    let __sl_n = __sl_b.saturating_sub(__sl_a);",
            len = len_expr,
            fa = fold(a),
            fb = fold(b)
        )
    };
    match recv.ty {
        // --- string receivers: char-based slice -------------------
        JsType::Str | JsType::VecStrElem | JsType::OptStr | JsType::Json | JsType::OptJson => {
            let recv_s = match recv.ty {
                JsType::Str | JsType::VecStrElem => recv.code.clone(),
                JsType::OptStr => recv.unwrap_str_or_empty(),
                JsType::Json => format!("{}.as_str().unwrap_or(\"\")", recv.code),
                _ => format!(
                    "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\")",
                    recv.code
                ),
            };
            Ok(JsValue::new(
                format!(
                    "{{ let __sl_owned: String = {recv}.to_string(); \
    let __sl_s = __sl_owned.as_str(); \
    let __sl_len = __sl_s.chars().count() as i64; \
    let __sl_a = {fa}; \
    let __sl_b = {fb}; \
    let __sl_a = __sl_a.clamp(0, __sl_len) as usize; \
    let __sl_b = __sl_b.clamp(0, __sl_len) as usize; \
    __sl_s.chars().skip(__sl_a).take(__sl_b.saturating_sub(__sl_a)).collect::<String>() }}",
                    recv = recv_s,
                    fa = fold(&start_i),
                    fb = fold(&end_i)
                ),
                JsType::Str,
            ))
        }
        // --- Vec<String> receiver ---------------------------------
        // `norm` OPENS a block (`{ let __sl_len = ...;`) and leaves it
        // to the branch to close — so the branch body must not add a
        // second `{` of its own. (The three array branches below had
        // one, which made the whole expression one brace short:
        // `routes/32删除副卡.js` was the first corpus site to reach
        // them — `phoneTypeList.slice(1).includes(x)` — and it
        // produced output rustfmt refused to parse.)
        JsType::VecStr => Ok(JsValue::new(
            format!(
                "{norm} {code}.iter().skip(__sl_a).take(__sl_n).cloned().collect::<Vec<String>>() }}",
                norm = norm(&format!("{}.len()", recv.code), &start_i, &end_i),
                code = crate::rust_translator::expr::vec_lit_as_slice(&recv.code)
            ),
            JsType::VecStr,
        )),
        // --- Vec<Value> receiver ----------------------------------
        JsType::JsonVec => Ok(JsValue::new(
            format!(
                "{norm} {code}.iter().skip(__sl_a).take(__sl_n).cloned().collect::<Vec<serde_json::Value>>() }}",
                norm = norm(&format!("{}.len()", recv.code), &start_i, &end_i),
                code = recv.code
            ),
            JsType::JsonVec,
        )),
        // Static string slice literal: materialize first. This one
        // keeps an outer block for `__sl_v`, so it closes BOTH braces.
        // strip_slice_amp: the literal is a borrowed `&[&str]` — a method
        // call on the array auto-refs to the slice; `(&[..]).iter()`
        // re-borrowed a reference (clippy needless_borrow).
        JsType::StrArr => Ok(JsValue::new(
            format!(
                "{{ let __sl_v: Vec<String> = ({code}).iter().map(|s| s.to_string()).collect(); {norm} __sl_v.into_iter().skip(__sl_a).take(__sl_n).collect::<Vec<String>>() }} }}",
                code = crate::rust_translator::expr::strip_slice_amp(&recv.code),
                norm = norm("__sl_v.len()", &start_i, &end_i)
            ),
            JsType::VecStr,
        )),
        _ => Err(TranslateError::unsupported(
            "method_slice",
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_char_code_at(
    recv: &JsValue,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 22.1.3.3 charCodeAt — the i-th code unit as a
    // number. Registered divergences: out-of-range yields 0 here vs NaN in
    // JS (every corpus site guards `i < s.length`, so unreachable), and an
    // astral char yields its scalar value vs the lone surrogate half.
    // JS `s.charCodeAt(i)` — the i-th UTF-16 code unit as a number
    // (NaN when out of range). The corpus's only receivers are
    // `unescape(encodeURIComponent(s))` outputs — one char per
    // UTF-8 byte, all scalar values <= U+00FF — where the char
    // index equals the code-unit index, so `chars().nth(i)` mapped
    // to its scalar value is exact. Out-of-range: JS yields NaN,
    // which cannot live in i64; every corpus site guards
    // `i < s.length` in the loop, so 0 keeps the type closed
    // without an Option widening.
    let idx = match args.first().and_then(|a| a.as_expression()) {
        Some(e) => translate_expr(e, ctx, scope)?,
        None => {
            return Err(TranslateError::unsupported(
                "method_charCodeAt",
                "charCodeAt(index) requires an index argument",
            ));
        }
    };
    if idx.ty != JsType::Num {
        return Err(TranslateError::unsupported(
            "method_charCodeAt",
            format!("index type: {}", idx.ty.name()),
        ));
    }
    let recv_s = match recv.ty {
        JsType::Str | JsType::VecStrElem => recv.code.clone(),
        JsType::OptStr => recv.unwrap_str_or_empty(),
        JsType::Json => format!("{}.as_str().unwrap_or(\"\")", recv.code),
        JsType::OptJson => format!(
            "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\")",
            recv.code
        ),
        _ => {
            return Err(TranslateError::unsupported(
                "method_charCodeAt",
                format!("recv type: {}", recv.ty.name()),
            ));
        }
    };
    Ok(JsValue::new(
        format!(
            "({recv_s}).chars().nth({}).map(|c| c as u32 as i64).unwrap_or(0)",
            as_usize(&idx.code)
        ),
        JsType::Num,
    ))
}

fn mc_to_fixed(recv: &JsValue, args: &[Argument<'_>]) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 21.1.3.3 toFixed — `format!("{:.*}")` on the
    // binary f64. Registered divergence: Rust rounds ties to even, ES picks
    // the larger n (exact binary halves such as 0.125.toFixed(2) differ);
    // corpus percentages never sit on an exact binary half.
    // JS `x.toFixed(n)` -> String with n decimals. JS rounds
    // half-away-from-zero on the decimal value; Rust `format!`
    // rounds the binary f64 (half-to-even) — corpus percentages
    // never sit on exact binary halves, so the difference is
    // unobservable. Precision must be a numeric literal.
    let prec = match args.first().and_then(|a| a.as_expression()) {
        Some(Expression::NumericLiteral(l)) => l.value as usize,
        _ => {
            return Err(TranslateError::unsupported(
                "method_toFixed",
                "non-literal precision",
            ));
        }
    };
    let val = match recv.ty {
        JsType::Num => format!("format!(\"{{:.prec$}}\", {})", as_f64(&recv.code)),
        JsType::Float => format!("format!(\"{{:.prec$}}\", {})", recv.code),
        JsType::OptNum => {
            format!(
                "format!(\"{{:.prec$}}\", {}.unwrap_or(0) as f64)",
                recv.code
            )
        }
        _ => {
            return Err(TranslateError::unsupported(
                "method_toFixed",
                format!("recv type: {}", recv.ty.name()),
            ));
        }
    };
    // `prec$` is format!'s named-width syntax — splice the literal
    // precision in. The replacement target carries the leading dot
    // (`.prec$`): dropping it turned `{:.2}` into `{:2}`, i.e. a
    // WIDTH of 2 instead of a PRECISION of 2 — `format!("{:2}", v)`
    // even fails to compile for an f64 (`Display` has no width-only
    // float spec), which is how the bug surfaced.
    let val = val.replace(".prec$", &format!(".{prec}"));
    Ok(JsValue::new(val, JsType::Str))
}

fn mc_to_lower_upper_case(recv: &JsValue, method: &str) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 22.1.3.28 toLowerCase / ES 22.1.3.30
    // toUpperCase — Rust's full Unicode case mapping equals JS's
    // locale-independent mapping for every corpus input (ASCII + CJK
    // passthrough; matrix rows pin 'İ' and 'ß' full-mapping cases).
    // JS `s.toLowerCase()` / `s.toUpperCase()` -> String.
    // Rust: `str::to_lowercase` / `to_uppercase` (Unicode-aware,
    // matching JS for the ASCII/cased corpus inputs).
    let rust_method = if method == "toLowerCase" {
        "to_lowercase"
    } else {
        "to_uppercase"
    };
    match recv.ty {
        JsType::Str | JsType::VecStrElem => Ok(JsValue::new(
            // `str::to_uppercase` already returns an owned String — a
            // trailing `.to_string()` is a redundant copy (clippy
            // unnecessary_to_owned on the generated chain, util.rs cert_no).
            format!("{}.{}()", recv.code, rust_method),
            JsType::Str,
        )),
        JsType::OptStr => Ok(JsValue::new(
            format!(
                "{}.map(|s| s.{}()).unwrap_or_default()",
                recv.opt_str_ref(),
                rust_method
            ),
            JsType::Str,
        )),
        // Dynamic-JSON string leaf (`(await md5(x)).toLowerCase()` —
        // the md5 helper returns a JSON string): as_str + convert,
        // non-string JSON approximates "" like JS ToString.
        JsType::Json | JsType::Any => Ok(JsValue::new(
            format!(
                "{}.as_str().map(|s| s.{}()).unwrap_or_default()",
                recv.code, rust_method
            ),
            JsType::Str,
        )),
        _ => Err(TranslateError::unsupported(
            format!("method_{}", method),
            format!("recv type: {}", recv.ty.name()),
        )),
    }
}

fn mc_replace_all(
    recv: &JsValue,
    method: &str,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // S1 anchor (emitted): ES 22.1.3.20 replaceAll / 22.1.3.19 replace with a
    // plain-string pattern — `str::replace` (all) / `str::replacen` (first).
    // Registered divergence: ES expands `$&`/`$1`-style replacement PATTERNS
    // even for a string pattern; the corpus replacements are literals with
    // no `$`, so the expansion never fires.
    if args.len() != 2 {
        return Err(TranslateError::unsupported(
            format!("method_{}", method),
            "needs exactly 2 arguments",
        ));
    }
    let pat = translate_expr(
        args[0]
            .as_expression()
            .ok_or_else(|| TranslateError::unsupported("method_replace_arg", "pattern form"))?,
        ctx,
        scope,
    )?;
    let repl = translate_expr(
        args[1]
            .as_expression()
            .ok_or_else(|| TranslateError::unsupported("method_replace_arg", "replacement form"))?,
        ctx,
        scope,
    )?;
    // A function-valued replacement is not supported at this layer
    // (closure plumbing is unavailable) — rejected so the fn fails
    // cleanly instead of mis-compiling.
    let str_pat = replace_operand_to_str(&pat).ok_or_else(|| {
        TranslateError::unsupported(
            format!("method_{}", method),
            format!("pattern type: {}", pat.ty.name()),
        )
    })?;
    let str_repl = replace_operand_to_str(&repl).ok_or_else(|| {
        TranslateError::unsupported(
            format!("method_{}", method),
            format!("replacement type: {}", repl.ty.name()),
        )
    })?;
    let subject = recv.unwrap_str_or_empty();
    // `.replace(x, y)` on a String receiver, `.replacen(x, y, 1)` for
    // the JS single-substitution `replace`.
    if method == "replaceAll" {
        Ok(JsValue::new(
            format!("{}.replace({}, {})", subject, str_pat, str_repl),
            JsType::Str,
        ))
    } else {
        Ok(JsValue::new(
            format!("{}.replacen({}, {}, 1)", subject, str_pat, str_repl),
            JsType::Str,
        ))
    }
}
