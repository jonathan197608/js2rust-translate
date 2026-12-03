//! Builtin library calls with `new`: Math.*, Date, Set, Map, Error, plus the
//! route constructors. Pure move from expr.rs.
use super::*;

/// `Math.round(x)` / `Math.floor(x)` / `Math.random()` / `Math.max(...)` etc.
///
/// Math methods are synchronous, pure functions on f64. The translator
/// types JS numbers as i64 (integer-only corpus), but Math operations
/// may produce floats (e.g. `Math.random() * HOUR_MS`). We emit f64
/// expressions so the caller can multiply/add with i64 constants (Rust
/// promotes i64 to f64 in mixed arithmetic via `as f64` casts).
///
/// S1 anchor (emitted): ES 21.3.2 Math.* — slug-stable family
/// (#sec-math.floor etc.). Per-method:
///   round 21.3.2.29 | floor 21.3.2.16 | ceil 21.3.2.10 | abs 21.3.2.1
///   sqrt  21.3.2.33 | sin  21.3.2.31 | cos 21.3.2.12 | asin 21.3.2.4
///   pow   21.3.2.27 | random delegates to jsrt::misc::random_f64 (21.3.2.28)
/// divergence (probed for S2): f64::round is half-away-from-zero while ES
///   Math.round is half-towards-+Inf (round(-2.5): JS -2, Rust -3) — the
///   corpus arg domain is i64-valued so the boundary stays un-hit;
///   NaN/None args fold to 0 (JS: NaN) per the corpus null-to-0 policy.
pub(super) fn translate_math_call(
    method: &str,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    match method {
        "round" => {
            let arg = expect_one_arg(call, ctx, scope)?;
            let val = match arg.ty {
                JsType::Num => format!("{}.round() as i64", as_f64_paren(&arg.code)),
                JsType::Float => format!("({}).round() as i64", arg.code),
                JsType::OptNum => format!("{}.map_or(0, |n| (n as f64).round() as i64)", arg.code),
                JsType::OptStr => format!(
                    "{}.and_then(|s| s.parse::<f64>().ok()).map_or(0, |v| v.round() as i64)",
                    arg.opt_str_ref()
                ),
                _ => {
                    return Err(TranslateError::unknown_call(
                        "Math.round",
                        format!("arg type: {}", arg.ty.name()),
                    ));
                }
            };
            Ok(JsValue::new(val, JsType::Num))
        }
        "floor" => {
            let arg = expect_one_arg(call, ctx, scope)?;
            let val = match arg.ty {
                JsType::Num => format!("{}.floor() as i64", as_f64_paren(&arg.code)),
                JsType::Float => format!("({}).floor() as i64", arg.code),
                JsType::OptNum => format!("{}.map_or(0, |n| (n as f64).floor() as i64)", arg.code),
                JsType::OptStr => format!(
                    "{}.and_then(|s| s.parse::<f64>().ok()).map_or(0, |v| v.floor() as i64)",
                    arg.opt_str_ref()
                ),
                _ => {
                    return Err(TranslateError::unknown_call(
                        "Math.floor",
                        format!("arg type: {}", arg.ty.name()),
                    ));
                }
            };
            Ok(JsValue::new(val, JsType::Num))
        }
        "ceil" => {
            let arg = expect_one_arg(call, ctx, scope)?;
            let val = match arg.ty {
                JsType::Num => format!("{}.ceil() as i64", as_f64_paren(&arg.code)),
                JsType::Float => format!("({}).ceil() as i64", arg.code),
                _ => {
                    return Err(TranslateError::unknown_call(
                        "Math.ceil",
                        format!("arg type: {}", arg.ty.name()),
                    ));
                }
            };
            Ok(JsValue::new(val, JsType::Num))
        }
        "abs" => {
            let arg = expect_one_arg(call, ctx, scope)?;
            let (val, ty) = match arg.ty {
                JsType::Num => (format!("({} as i64).abs()", arg.code), JsType::Num),
                // `Math.abs(total - parseFloat(payAmount)) > 0.01` — the
                // difference of two floats stays a float.
                JsType::Float => (format!("{}.abs()", arg.code), JsType::Float),
                _ => {
                    return Err(TranslateError::unknown_call(
                        "Math.abs",
                        format!("arg type: {}", arg.ty.name()),
                    ));
                }
            };
            Ok(JsValue::new(val, ty))
        }
        "random" => {
            // Math.random() -> f64 in [0, 1). Callers multiply by integer
            // constants (e.g. HOUR_MS). NOTE: deliberately typed Num — the
            // numeric-op arms promote `random_f64` by code inspection, and
            // route ctor params require Num; a Float type-lie is load-
            // bearing here.
            Ok(JsValue::new(
                crate::host_table::jsrt_call("random_f64", &[])
                    .unwrap_or_else(|| "host.random_f64()".to_string()),
                JsType::Num,
            ))
        }
        // Float-valued math functions (corpus: haversine distance in
        // control_address_gps). JS Math methods are Rust f64 methods with
        // the same names — sqrt/sin/cos/asin/pow(f).
        // S1 anchor (emitted): ES 21.3.2.31 sin — f64::sin.
        // S1 anchor (emitted): ES 21.3.2.12 cos — f64::cos.
        // S1 anchor (emitted): ES 21.3.2.4 asin — f64::asin.
        // S1 anchor (emitted): ES 21.3.2.33 sqrt — f64::sqrt.
        "sqrt" | "sin" | "cos" | "asin" => {
            let arg = expect_one_arg(call, ctx, scope)?;
            let val =
                match arg.ty {
                    JsType::Num => format!("{}.{}()", as_f64_paren(&arg.code), method),
                    JsType::Float => format!("{}.{}()", arg.code, method),
                    // FAIL-CLOSED (G1). The old arm emitted `x.unwrap_or(0) as
                    // f64.sin()`, which is not valid Rust (`as` binds tighter than
                    // the method call), so it could only ever have produced a
                    // compile error. The two honest repairs are both wrong for
                    // this corpus: `(x.unwrap_or(0) as f64).sin()` maps JS
                    // `Math.sin(undefined) === NaN` to 0.0, and unwrapping to 0
                    // silently hides a genuinely absent value. No corpus site
                    // passes an optional numeric, so the arm rejects instead of
                    // emitting either lie.
                    JsType::OptNum => return Err(TranslateError::unknown_call(
                        format!("Math.{}", method),
                        "arg type: OptNum (optional numeric has no valid f64 form; fail-closed)"
                            .to_string(),
                    )),
                    _ => {
                        return Err(TranslateError::unknown_call(
                            format!("Math.{}", method),
                            format!("arg type: {}", arg.ty.name()),
                        ));
                    }
                };
            Ok(JsValue::new(val, JsType::Float))
        }
        "pow" => {
            // JS Math.pow(b, e) -> b.powf(e); result stays f64.
            let b = arg_expr(&call.arguments, 0, ctx, scope)?;
            let e = arg_expr(&call.arguments, 1, ctx, scope)?;
            let b_code = match b.ty {
                // Bare cast: `as` binds tighter than any operator, and a
                // binary/cast/if value carries its own load-bearing layer
                // already. The powf RECEIVER template adds exactly one layer.
                // A bare numeric literal casts via the typed-literal form
                // instead (unnecessary_cast on the output).
                JsType::Num => as_f64(&b.code),
                JsType::Float => b.code.clone(),
                _ => {
                    return Err(TranslateError::unknown_call(
                        "Math.pow",
                        format!("base type: {}", b.ty.name()),
                    ));
                }
            };
            let e_code = match e.ty {
                JsType::Num => as_f64(&e.code),
                JsType::Float => e.code.clone(),
                _ => {
                    return Err(TranslateError::unknown_call(
                        "Math.pow",
                        format!("exponent type: {}", e.ty.name()),
                    ));
                }
            };
            Ok(JsValue::new(
                // Receiver keeps the layer (a bare `10 as f64.powf(..)` would
                // bind the method into the cast); the powf ARGUMENT slot
                // takes any expression, so a self-parenthesized exponent
                // drops its layer.
                format!(
                    "({}).powf({})",
                    b_code,
                    crate::rust_translator::expr::unwrap_outer_parens(&e_code)
                ),
                JsType::Float,
            ))
        }
        "max" | "min" => {
            // S1 anchor (emitted): ES 21.3.2.25 max — i64 fold via
            // std::cmp::max.
            // S1 anchor (emitted): ES 21.3.2.26 min — i64 fold via
            // std::cmp::min. Registered: args coerce to i64 (JS NaN
            // propagation and -Infinity identity for no args are not
            // modeled — corpus passes numeric text).
            // JS Math.max(a, b, c, ...) / Math.min(...) accept an arbitrary
            // number of arguments — fold each numeric arg into a nested
            // `std::cmp::max/min` (an earlier two-arg-only implementation
            // silently dropped arguments 3+, losing e.g. `Math.max(speed,
            // ori, exp)` in routes/77). Args coerce numerically (JS
            // ToNumber): an OptStr holding a numeric string (38质检预占
            // `num = Math.max(num, 0) + ""` after a redisGet) parses; unknown
            // types stay rejected. JS Math.max() is -Infinity, absent from
            // the corpus, so at least one arg is required.
            let fname = if method == "max" { "max" } else { "min" };
            let mut folded: Option<String> = None;
            for idx in 0..call.arguments.len() {
                let arg = arg_expr(&call.arguments, idx, ctx, scope)?;
                let code = coerce_to_i64(&arg).ok_or_else(|| {
                    TranslateError::unsupported(
                        "math_minmax_arg_type",
                        format!("Math.{} arg {}: {}", fname, idx, arg.ty.name()),
                    )
                })?;
                folded = Some(match folded {
                    None => code,
                    Some(acc) => format!("std::cmp::{}({}, {})", fname, acc, code),
                });
            }
            let code = folded.ok_or_else(|| {
                TranslateError::unsupported(
                    "math_minmax_noarg",
                    format!("Math.{}() with no arguments", fname),
                )
            })?;
            Ok(JsValue::new(code, JsType::Num))
        }
        _ => Err(TranslateError::unknown_call(
            "Math",
            format!("Math.{}", method),
        )),
    }
}

/// `new Date(...)` — Date is modelled as i64 epoch milliseconds (JS Date
/// internally is a number; date arithmetic/comparison in the corpus is
/// numeric). Constructor forms observed in the routes:
///
/// - `new Date()` -> now (epoch ms)
/// - `new Date(str)` -> parse an ISO/DB timestamp string (may be OptStr —
///   JS would give NaN on invalid input; host parse maps invalid to 0)
/// - `new Date(y, m, d)` -> calendar constructor (month 0-based like JS)
/// - `new Date(num)` -> epoch-ms passthrough
///
/// Returns JsType::Num so Date arithmetic (`dateA - dateB`, `now >= d`)
/// goes through the existing numeric machinery.
///
/// S1 anchor (emitted): ES 21.4.2.1 Date ( ...values ) — string form feeds
/// jsrt::date::parse (anchored 21.4.3.2 there); `new Date()` -> host.now_ms().
/// divergence: value domain is epoch-ms i64 (no Date object); unparsable
/// strings -> 0 (JS: NaN), per the corpus null-to-0 policy.
pub(super) fn translate_date_new(
    new_expr: &NewExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    full_expr: &Expression,
) -> Result<JsValue, TranslateError> {
    // Only `new Date(...)` is supported; any other constructor is rejected.
    if let Expression::Identifier(id) = &new_expr.callee {
        if id.name.as_str() == "Date" {
            let args = &new_expr.arguments;
            if args.is_empty() {
                return Ok(JsValue::new("host.now_ms()", JsType::Num));
            }
            let first = arg_expr(&new_expr.arguments, 0, ctx, scope)?;
            if args.len() == 1 {
                return match first.ty {
                    // str_ref_arg: a literal / borrowed ref passes BARE —
                    // the old `&{code}` re-borrowed a reference (clippy
                    // needless_borrow); an owned String keeps the borrow.
                    JsType::Str => Ok(JsValue::new(
                        layer_call("parse_date_ms", &[first.str_ref_arg()]),
                        JsType::Num,
                    )),
                    // OptStr member chain (order.status?.set_at): JS `new
                    // Date(undefined)` is NaN; unwrap_or("") -> host returns
                    // 0 for unparsable input — close enough (0 vs NaN never
                    // compared downstream in the corpus; both mean "epoch").
                    // unwrap_str_or_empty is borrow-aware (no identity
                    // `.as_deref()` on an `Option<&str>`).
                    JsType::OptStr => Ok(JsValue::new(
                        layer_call("parse_date_ms", &[first.unwrap_str_or_empty()]),
                        JsType::Num,
                    )),
                    JsType::Num | JsType::OptNum => Ok(JsValue::new(first.code, JsType::Num)),
                    // `new Date(parseFloat/parseInt(..))` — the date model
                    // is i64 epoch ms; JS converts the argument with
                    // ToNumber anyway and every corpus value is an integral
                    // f64 (YYYY/MM/DD fragments), so `as i64` is exact.
                    JsType::Float => Ok(JsValue::new(
                        format!("(({}) as i64)", first.code),
                        JsType::Num,
                    )),
                    // Optional-chained projection field that walks the JSON
                    // path (`order.status?.set_at`, 159.js): the value is an
                    // Option<Value> holding a date string. Extract and parse;
                    // a missing / non-string value parses to 0, same policy
                    // as the OptStr arm above.
                    JsType::OptJson => Ok(JsValue::new(
                        layer_call("parse_date_ms", &[first.unwrap_str_or_empty()]),
                        JsType::Num,
                    )),
                    JsType::Json => Ok(JsValue::new(
                        layer_call("parse_date_ms", &[first.unwrap_str_or_empty()]),
                        JsType::Num,
                    )),
                    // String element inside a sort comparator (`new Date(a)`
                    // with a: &String): str_ref_arg renders `(&**a)` — the
                    // canonical borrowed `&str`, BARE at the &str parameter.
                    JsType::VecStrElem => Ok(JsValue::new(
                        layer_call("parse_date_ms", &[first.str_ref_arg()]),
                        JsType::Num,
                    )),
                    _ => Err(TranslateError::unsupported(
                        "date_new_arg_type",
                        format!("new Date({})", first.ty.name()),
                    )),
                };
            }
            // Calendar constructor: new Date(year, month, day[, hour[, min[, sec]]]).
            // JS months are 0-based; the generated host helper takes the raw
            // 0-based month to stay faithful.
            let mut vals: Vec<String> = Vec::with_capacity(args.len());
            for i in 0..args.len().min(6) {
                let v = arg_expr(&new_expr.arguments, i, ctx, scope)?;
                match v.ty {
                    JsType::Num => {
                        vals.push(
                            crate::rust_translator::expr::unwrap_outer_parens(&v.code).to_string(),
                        );
                    }
                    // `new Date(parseInt(y), parseInt(m)-1, parseInt(d))`
                    // (util.js isIDCard birthdate): JS ToIntegerOrInfinity
                    // on the argument; corpus values are integral f64s.
                    JsType::Float => {
                        vals.push(format!(
                            "(({}) as i64)",
                            crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                        ));
                    }
                    _ => {
                        return Err(TranslateError::unsupported(
                            "date_new_arg_type",
                            format!("new Date(...) arg #{}: {}", i, v.ty.name()),
                        ));
                    }
                }
            }
            // Pad to (year, month, day, hour, minute, second) with defaults.
            while vals.len() < 6 {
                vals.push("0".to_string());
            }
            return Ok(JsValue::new(layer_call("date_ymd_ms", &vals), JsType::Num));
        }
    }
    Err(TranslateError::unsupported(
        "expr_new",
        snippet(ctx, full_expr),
    ))
}

/// JS `new Error(msg)` — only ever thrown in the corpus
/// (`throw new Error("穗易付接口异常")`). The Rust error channel is
/// `Result<_, String>`, so the object collapses to its message string.
///
/// S1 anchor (emitted): ES 19.5.6.1 Error ( message ) — the object shape is
/// dropped (message-only), slug #sec-error-message.
pub(super) fn translate_error_new(
    new_expr: &oxc::ast::ast::NewExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
    full_expr: &Expression<'_>,
) -> Result<JsValue, TranslateError> {
    let Some(arg) = new_expr.arguments.first() else {
        return Ok(JsValue::new("\"\"", JsType::Str));
    };
    let arg = arg.as_expression().ok_or_else(|| {
        TranslateError::unsupported("expr_new_error", "spread argument to new Error")
    })?;
    let v = translate_expr(arg, ctx, scope)?;
    let code = match v.ty {
        JsType::Str => v.code,
        JsType::OptStr => format!("{}.unwrap_or_default()", v.code),
        // A dynamic message (`new Error(resp.message)`) keeps its JSON text,
        // exactly like the `throw` payload rule.
        JsType::Json => format!("{}.to_string()", v.code),
        _ => {
            return Err(TranslateError::unsupported(
                "expr_new_error",
                snippet(ctx, full_expr),
            ));
        }
    };
    Ok(JsValue::new(code, JsType::Str))
}

/// N23c — `new <ErrorClass>(args)` where ErrorClass is a module-level
/// `class X extends Error` (translate_program's scan registered the
/// constructor parameter list). The instance collapses to a TAGGED JSON
/// object that rides the `Err(String)` channel:
///
/// `throw new OrderHistoryError(code, sceneId, statusId, 90)` emits
/// `Err(json!({"__err_type":"OrderHistoryError", "code":..., ...}).to_string())`,
/// and the catch site reads the fields back off the parsed JSON
/// (`e.code` follows the Json member path) while `instanceof` checks the
/// tag. `this.name = 'X'`-style literal fields are not carried (the catch
/// site never reads them).
pub(super) fn translate_error_class_new(
    new_expr: &oxc::ast::ast::NewExpression<'_>,
    class_name: &str,
    fields: &[String],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    if new_expr.arguments.len() != fields.len() {
        return Err(TranslateError::unsupported(
            "error_class_arity",
            format!(
                "`new {}(..)` passes {} args, the constructor declares {} fields",
                class_name,
                new_expr.arguments.len(),
                fields.len()
            ),
        ));
    }
    let mut pairs: Vec<String> = vec![format!("\"__err_type\": \"{}\"", class_name)];
    for (p, a) in fields.iter().zip(new_expr.arguments.iter()) {
        let ae = a.as_expression().ok_or_else(|| {
            TranslateError::unsupported("error_class_arg", "spread argument to new")
        })?;
        let v = translate_expr(ae, ctx, scope)?;
        pairs.push(format!("\"{}\": {}", p, v.code));
    }
    Ok(JsValue::new(
        format!("serde_json::json!({{ {} }})", pairs.join(", ")),
        JsType::Json,
    ))
}

/// JS `new Set()` / `new Set(src)` — a deduped string list.
///
/// Emitted as a `Vec<String>` built through a dedup fold so the value reads
/// back correctly wherever the corpus uses one: `.add(x)` (push-if-absent),
/// `.has(x)` (contains), `.size` (len), and `[...s]` (spread the vec). The
/// corpus only ever stores strings.
///
/// `new Set()` yields an empty vec. `new Set(src)` takes a `Vec<String>` /
/// `&[String]` source (the only form in the corpus: `new Set(addrCodeLimit)`,
/// `new Set(cachedOrders)`).
///
/// S1 anchor (emitted): ES 24.2.1.1 Set ( iterable ) — slug #sec-set-iterable
/// (verified by slug convention). Divergence: Vec<String> backing with
/// construction-time dedup; set algebra lowered to Vec methods elsewhere.
pub(super) fn translate_set_new(
    new_expr: &NewExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    if new_expr.arguments.is_empty() {
        return Ok(JsValue::new("Vec::<String>::new()", JsType::StrSet));
    }
    let src = new_expr
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported("set_new_arg", "new Set(arg) requires an expression")
        })?;
    // A dynamic-JSON array source (`new Set(result1?.orders?.[0]?.x)`) must
    // be intercepted BEFORE translation — the JSON member walk types the
    // leaf `OptStr` (a string extraction) and loses the array shape. The
    // helper yields an `Option<&Vec<Value>>`; dedup its string elements.
    if let Some(arr) = json_array_source(src, ctx, scope)? {
        return Ok(JsValue::new(
            format!(
                "{{ let mut __s: Vec<String> = Vec::new(); if let Some(a) = {arr} {{ for e in a {{ let t = e.as_str().unwrap_or(\"\").to_string(); if !__s.contains(&t) {{ __s.push(t); }} }} }} __s }}"
            ),
            JsType::StrSet,
        ));
    }
    let v = translate_expr(src, ctx, scope)?;
    let iter = match v.ty {
        // Already a deduped string list — `new Set(otherSet)`: clone it.
        JsType::StrSet => format!("{}.iter().cloned()", v.code),
        JsType::VecStr => format!("{}.iter().cloned()", v.code),
        // `&[String]` slice literal (`new Set(["a", "b"])`) or an
        // `as_deref().unwrap_or(&[])` view: clone each element.
        JsType::StrArr | JsType::StrArrRef => {
            format!("{}.iter().map(|s| s.to_string())", v.code)
        }
        // `new Set(nulableList)` — the JSDoc `string[]` param / a `[String!]`
        // projection leaf (`addr_code_limit`). None behaves like JS
        // undefined: the set is empty.
        JsType::OptStrArr => format!(
            "{}.as_ref().map(|v| v.iter().map(|s| s.to_string()).collect::<Vec<String>>()).unwrap_or_default()",
            v.code
        ),
        // `new Set(jsonVecLocal)` — a bare `Vec<Value>` local: iterate
        // directly (`Vec::as_array` would resolve to the ambiguous
        // const-generic slice form).
        JsType::JsonVec => format!(
            "({}).iter().map(|e| e.as_str().unwrap_or(\"\").to_string()).collect::<Vec<String>>()",
            v.code
        ),
        // `new Set(jsonArray)` — a dynamic JSON value holding an array
        // (Promise.all/filter result over a response chain). Non-string
        // elements coerce to "" (JS would keep them; the corpus only feeds
        // strings).
        JsType::Json | JsType::Any => format!(
            "{}.as_array().cloned().unwrap_or_default().into_iter().map(|e| e.as_str().unwrap_or(\"\").to_string()).collect::<Vec<String>>()",
            v.code
        ),
        _ => {
            return Err(TranslateError::unsupported(
                "set_new_arg_type",
                format!("new Set(arg) arg type: {}", v.ty.name()),
            ));
        }
    };
    Ok(JsValue::new(
        format!(
            "{{ let mut __s: Vec<String> = Vec::new(); for e in {iter} {{ if !__s.contains(&e) {{ __s.push(e); }} }} __s }}"
        ),
        JsType::StrSet,
    ))
}

/// JS `new Map()` — an insertion-ordered string→string map.
///
/// Lowered to `Vec<(String, String)>`: `.set(k, v)` upserts (replace an
/// existing key, else push), `.get(k)` is a linear lookup yielding
/// `Option<String>` (a missing key is JS undefined), `.has(k)` is a key
/// test, `.size` is `len()`. The corpus only ever builds string maps
/// (routes/130 `getCertType`).
///
/// `new Map(src)` (from entries / another map) is not in the corpus — only
/// the zero-arg constructor.
///
/// S1 anchor (emitted): ES 24.1.1.1 Map ( iterable ) — slug #sec-map-iterable
/// (verified by slug convention). Corpus uses zero-arg only.
pub(super) fn translate_map_new(
    new_expr: &NewExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    if new_expr.arguments.is_empty() {
        return Ok(JsValue::new(
            "Vec::<(String, String)>::new()",
            JsType::StrMap,
        ));
    }
    let src = new_expr
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| {
            TranslateError::unsupported("map_new_arg", "new Map(arg) requires an expression")
        })?;
    // N22: `new Map([["k", "v"], ..])` — a LITERAL pairs array. The
    // array-of-arrays literal lowers as JSON before the value match
    // (map_new_arg_type: json), so intercept on the AST and build the
    // StrMap directly (ai_gen getBankValue).
    if let Expression::ArrayExpression(arr) = src {
        let mut entries: Vec<String> = Vec::new();
        let mut literal = true;
        for el in &arr.elements {
            let Some(Expression::ArrayExpression(pair)) = el.as_expression() else {
                literal = false;
                break;
            };
            if pair.elements.len() != 2 {
                literal = false;
                break;
            }
            match (
                pair.elements[0].as_expression(),
                pair.elements[1].as_expression(),
            ) {
                (Some(Expression::StringLiteral(k)), Some(Expression::StringLiteral(v))) => entries
                    .push(format!(
                        "({:?}.to_string(), {:?}.to_string())",
                        k.value, v.value
                    )),
                _ => {
                    literal = false;
                    break;
                }
            }
        }
        if literal && !entries.is_empty() {
            return Ok(JsValue::new(
                format!("vec![{}]", entries.join(", ")),
                JsType::StrMap,
            ));
        }
    }
    let v = translate_expr(src, ctx, scope)?;
    match v.ty {
        // `new Map(otherMap)` — clone the entry vec.
        JsType::StrMap => Ok(JsValue::new(format!("{}.clone()", v.code), JsType::StrMap)),
        // N38 (routes/118 `new Map(protocolContent.map((item, i) =>
        // [item.code, i]))`): a RUNTIME pairs array. Each element must be a
        // 2-item array; the key keeps its string form, the value keeps the
        // raw string or the JSON spelling of a number (`0` -> "0").
        JsType::JsonVec => Ok(JsValue::new(
            format!(
                "{}.iter().filter_map(|p| p.as_array().and_then(|a| {{ let k = a.first()?; let key = k.as_str().map(|s| s.to_string()).unwrap_or_else(|| k.to_string()); let val = a.get(1).map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string())).unwrap_or_default(); Some((key, val)) }})).collect::<Vec<(String, String)>>()",
                v.code
            ),
            JsType::StrMap,
        )),
        _ => Err(TranslateError::unsupported(
            "map_new_arg_type",
            format!("new Map(arg) arg type: {}", v.ty.name()),
        )),
    }
}

/// Date method call on an epoch-ms receiver: `d.getTime()`,
/// `d.getFullYear()`, `d.getMonth()`, `d.getDate()`, `d.getHours()`,
/// `d.setHours(h, m, s, ms)`.
///
/// getTime is the identity on the i64 — but keep it explicit so Num-typed
/// non-date values (e.g. `getCurrentTime()`) don't silently flow through.
pub(super) fn translate_date_method_call(
    recv: &JsValue,
    recv_expr: &Expression,
    method: &str,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<JsValue>, TranslateError> {
    // Receiver must be an epoch-ms numeric expression.
    let ms = match recv.ty {
        JsType::Num => recv.code.clone(),
        // N35 (routes/92 `isSep27`): the arrow param `d` receives
        // `create_at ? new Date(create_at) : null` — the conditional widens
        // to Json, so the receiver arrives as a Value carrying epoch ms.
        // Getters read it back through `as_i64` (null/missing -> 0, the
        // translator's standing NaN->0 approximation; the corpus guards
        // with `d &&` before the call). Setters are NOT extended: their
        // reassignment writes an i64 back into a Value-typed slot.
        JsType::Json if !method.starts_with("set") => {
            coerce_to_i64(recv).unwrap_or_else(|| format!("{}.as_i64().unwrap_or(0)", recv.code))
        }
        _ => return Ok(None), // not a date-shaped receiver; caller proceeds
    };
    // N25: JS setters MUTATE the receiver; the jsrt call is pure. Only a
    // receiver that IS a JS identifier reassigns the local (the lowering
    // emits a block `{ x = call; x }` — Rust assignment expressions
    // evaluate to `()`, so a plain `x = call` cannot feed arithmetic). A
    // compound receiver (`new Date(statusDate).setHours(..)`) mutates an
    // unobservable temporary — the bare call keeps the historical discard
    // behavior (note `new Date(ms)` folds to the ms expression itself, so
    // recv.code alone cannot tell a temp from a local).
    let reassignable = matches!(recv_expr, Expression::Identifier(_));
    let reassign = move |call: String| -> String {
        if reassignable {
            let t = recv.code.trim();
            format!("{{ {} = {}; {} }}", t, call, t)
        } else {
            call
        }
    };
    match method {
        "getTime" => Ok(Some(JsValue::new(ms, JsType::Num))),
        "getDay" => Ok(Some(JsValue::new(
            // JS getDay: day of WEEK (0=Sunday), unlike getDate (day of
            // month). routes/531触客成功 `new Date().getDay()`.
            layer_call("date_day_of_week", std::slice::from_ref(&ms)),
            JsType::Num,
        ))),
        "getFullYear" => Ok(Some(JsValue::new(
            layer_call("date_year", std::slice::from_ref(&ms)),
            JsType::Num,
        ))),
        "getMonth" => Ok(Some(JsValue::new(
            layer_call("date_month", std::slice::from_ref(&ms)),
            JsType::Num,
        ))),
        "getDate" => Ok(Some(JsValue::new(
            layer_call("date_day", std::slice::from_ref(&ms)),
            JsType::Num,
        ))),
        "getHours" => Ok(Some(JsValue::new(
            layer_call("date_hour", std::slice::from_ref(&ms)),
            JsType::Num,
        ))),
        "getMinutes" => Ok(Some(JsValue::new(
            layer_call("date_minute", std::slice::from_ref(&ms)),
            JsType::Num,
        ))),
        "getSeconds" => Ok(Some(JsValue::new(
            layer_call("date_second", std::slice::from_ref(&ms)),
            JsType::Num,
        ))),
        "getMilliseconds" => Ok(Some(JsValue::new(
            layer_call("date_milli", std::slice::from_ref(&ms)),
            JsType::Num,
        ))),
        "setHours" => {
            // JS setHours mutates the date and returns the new ms value.
            // Corpus usage: `new Date(setAt.setHours(0,0,0,0) + 7*DAY_MS)` —
            // the return value feeds arithmetic; mutation is never observed.
            // Translate to a fresh shifted timestamp (truncation of the
            // calendar day + offset hours).
            // JS omits trailing args freely: `setHours(9)` means
            // `setHours(9, 0, 0, 0)` (159.js:63, 199/200.js `setHours(0)`).
            // A missing or non-coercible arg falls back to 0 — same policy
            // as the optional `day` of setMonth below. N25: a JSON-sourced
            // arg (`date.setHours(dateObject['HH'])`, sync.js
            // convertTimeFormat) coerces through `coerce_to_i64` instead of
            // silently becoming 0.
            let hms = |idx: usize| -> String {
                match arg_expr(&call.arguments, idx, ctx, scope) {
                    Ok(v) => {
                        let c = coerce_to_i64(&v).unwrap_or_else(|| match v.ty {
                            JsType::Float => format!("({}) as i64", v.code),
                            _ => "0".to_string(),
                        });
                        // clippy unused_parens: a binary self-paren arg
                        // passes BARE in the call slot.
                        crate::rust_translator::expr::unwrap_outer_parens(&c).to_string()
                    }
                    Err(_) => "0".to_string(),
                }
            };
            Ok(Some(JsValue::new(
                reassign(layer_call(
                    "date_set_hours",
                    &[ms.clone(), hms(0), hms(1), hms(2), hms(3)],
                )),
                JsType::Num,
            )))
        }
        "setDate" => {
            // JS d.setDate(n) returns the new ms. Only 1 arg in the corpus.
            // N25: a JSON-sourced arg coerces (see setHours).
            let d = arg_expr(&call.arguments, 0, ctx, scope)?;
            let day = {
                let c = coerce_to_i64(&d).unwrap_or_else(|| match d.ty {
                    JsType::Float => format!("({}) as i64", d.code),
                    _ => "0".to_string(),
                });
                crate::rust_translator::expr::unwrap_outer_parens(&c).to_string()
            };
            Ok(Some(JsValue::new(
                reassign(layer_call("date_set_day", &[ms.clone(), day])),
                JsType::Num,
            )))
        }
        "setMonth" => {
            // JS d.setMonth(n) returns the new ms. May have a 2nd arg (day).
            // N25: JSON-sourced args coerce (see setHours).
            let mo = arg_expr(&call.arguments, 0, ctx, scope)?;
            let month = {
                let c = coerce_to_i64(&mo).unwrap_or_else(|| match mo.ty {
                    JsType::Float => format!("({}) as i64", mo.code),
                    _ => "0".to_string(),
                });
                crate::rust_translator::expr::unwrap_outer_parens(&c).to_string()
            };
            let day = match arg_expr(&call.arguments, 1, ctx, scope) {
                Ok(v) => {
                    let c = coerce_to_i64(&v).unwrap_or_else(|| match v.ty {
                        JsType::Float => format!("({}) as i64", v.code),
                        _ => "0".to_string(),
                    });
                    crate::rust_translator::expr::unwrap_outer_parens(&c).to_string()
                }
                Err(_) => "0".to_string(),
            };
            Ok(Some(JsValue::new(
                reassign(layer_call("date_set_month", &[ms.clone(), month, day])),
                JsType::Num,
            )))
        }
        "setFullYear" => {
            // L7: JS d.setFullYear(y[, m[, d]]) returns the new ms. Corpus
            // shape: `requiredDate.setFullYear(birthDate.getFullYear() +
            // ageRequired)` (age_16/age_60) — 1-arg form; the month/day are
            // kept from the receiver. N25: a JSON-sourced arg
            // (`date.setFullYear(dateObject['yyyy'])`, sync.js
            // convertTimeFormat) coerces through `coerce_to_i64` instead of
            // falling through to the string-method ladder (which rejects
            // `setFullYear` outright).
            let yv = arg_expr(&call.arguments, 0, ctx, scope)?;
            let year = {
                let c = match coerce_to_i64(&yv) {
                    Some(c) => c,
                    None => match yv.ty {
                        JsType::Float => format!("({}) as i64", yv.code),
                        _ => return Ok(None),
                    },
                };
                crate::rust_translator::expr::unwrap_outer_parens(&c).to_string()
            };
            Ok(Some(JsValue::new(
                reassign(layer_call("date_set_year", &[ms.clone(), year])),
                JsType::Num,
            )))
        }
        // N25: the remaining time-of-day setters. JS keeps every part the
        // setter does not name; `date_component_set` implements exactly
        // that (sync.js convertTimeFormat builds a Date field by field).
        // S1 anchor (emitted): ES 21.4.4.24 setMinutes — component_set keeps
        // hour/second/ms; out-of-range values roll like JS.
        // S1 anchor (emitted): ES 21.4.4.26 setSeconds — same roll semantics.
        "setMinutes" | "setSeconds" => {
            let v = arg_expr(&call.arguments, 0, ctx, scope)?;
            let n = {
                let c = coerce_to_i64(&v).unwrap_or_else(|| match v.ty {
                    JsType::Float => format!("({}) as i64", v.code),
                    _ => "0".to_string(),
                });
                crate::rust_translator::expr::unwrap_outer_parens(&c).to_string()
            };
            Ok(Some(JsValue::new(
                reassign(layer_call(
                    "date_component_set",
                    &[ms.clone(), format!("{method:?}"), n],
                )),
                JsType::Num,
            )))
        }
        "toISOString" => {
            // L7: JS d.toISOString() -> "YYYY-MM-DDTHH:MM:SS.sssZ". The
            // corpus slices the date part (`toISOString().substring(0, 10)`),
            // so the host's ISO rendering suffices.
            Ok(Some(JsValue::new(
                layer_call("date_to_iso", std::slice::from_ref(&ms)),
                JsType::Str,
            )))
        }
        _ => Ok(None),
    }
}

/// Route constructor family -> generated `Route` builder methods.
///
/// Which JS names exist, which generated ctor each lowers to and the shape its
/// arguments marshal in are all project data
/// (`[[route_constructors.constructors]]`); the domain constants (route
/// values, the ms→unit divisor, the default delay, the field types) come from
/// `[route_struct]`. The crates keep only the shapes — see
/// [`crate::route_ctors::CtorShape`].
pub(super) fn translate_route_constructor(
    name: &str,
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<JsValue>, TranslateError> {
    use crate::route_ctors::CtorShape;

    let Some(entry) = crate::route_ctors::ctor(name) else {
        return Ok(None);
    };
    let dom = crate::route_ctors::domain();
    let route = dom.name.as_str();
    let built = match entry.shape {
        // `(route, remark = null, keep_flags = false)`
        CtorShape::Route => {
            let route_val = arg_expr(args, 0, ctx, scope)?;
            let remark = match arg_expr(args, 1, ctx, scope) {
                Ok(v) => match v.ty {
                    // Str literal / template -> Some(owned String). Str may be
                    // either a `&'static str` literal or a `format!`/`to_string`
                    // expression — wrap so it always produces Option<String>.
                    JsType::Str => format!("Some({}.to_string())", v.code),
                    // Optional-chained member chain (e.g. `order.flags?.handle_log`)
                    // is already Option<String> — pass it through directly.
                    // A BORROWED chain (chain_str_borrowed) is Option<&str>
                    // tied to the root local — map to the owned Option<String>
                    // the ctor param declares (70.js
                    // `newRoute(1, order.status?.status_remark)`).
                    JsType::OptStr if v.borrowed_str => {
                        format!("{}.map(|s| s.to_string())", v.code)
                    }
                    JsType::OptStr => v.code,
                    _ => "None".to_string(),
                },
                Err(_) => "None".to_string(),
            };
            let keep = match arg_expr(args, 2, ctx, scope) {
                Ok(v) => match v.ty {
                    JsType::Bool => v.code,
                    _ => "false".to_string(),
                },
                Err(_) => "false".to_string(),
            };
            // JS route numbers are small ints. The struct's `route` field is
            // narrow (`i8` by convention, see `[route_struct] route_field_type`);
            // the translator types JS numbers as i64 — narrow at the boundary.
            let route_code = match route_val.ty {
                JsType::Num => {
                    if let Some(lit) = i64_literal_text(&route_val.code) {
                        // `0i8` — a typed literal beats `0 as i8` (clippy
                        // unnecessary_cast) and needs no cast at all.
                        format!("{}{}", lit, dom.route_field_type)
                    } else {
                        // Local variable / expression: wrap a cast. BARE in
                        // the argument slot (clippy unused_parens on the
                        // generated output); `as` binds tighter than the
                        // comma, the parens were never load-bearing.
                        format!("{} as {}", route_val.code, dom.route_field_type)
                    }
                }
                // N21/G3: an OPTIONAL string route value (`newRoute(outbound)`
                // where `outbound` comes from the request payload,
                // routes/退费审核流程.js). The route field is numeric in the
                // Rust contract, so the text is parsed; an unparsable value
                // is 0 (JS would coerce it the same way at the boundary).
                JsType::OptStr => {
                    format!(
                        "({}).and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0) as {}",
                        route_val.opt_str_ref(),
                        dom.route_field_type
                    )
                }
                // N22b: a helper param passed through to newRoute infers the
                // default Str scalar kind even though every caller passes a
                // numeric literal / loop index (routes/43
                // `setReturnRemark(order, 1, ..)` -> `newRoute(route, ..)`).
                // Parse exactly like the OptStr arm — the corpus values are
                // numeric text.
                JsType::Str => {
                    format!(
                        "({}).trim().parse::<i64>().ok().unwrap_or(0) as {}",
                        route_val.code, dom.route_field_type
                    )
                }
                _ => {
                    return Err(TranslateError::unsupported(
                        "route_ctor_arg_type",
                        format!("{name} route arg: {}", route_val.ty.name()),
                    ));
                }
            };
            format!(
                "{route}::{}({}, {}, {})",
                entry.ctor, route_code, remark, keep
            )
        }
        // `(msg)` / `(msg, delay?)` / `(msg, delay)`
        CtorShape::Msg | CtorShape::MsgDelayOpt | CtorShape::MsgDelay => {
            let msg = arg_expr(args, 0, ctx, scope)?;
            let msg_ref = msg.coerce_str().unwrap_or_else(|| msg.code.clone());
            // coerced_str_arg: literals / borrowed refs / &str-shaped
            // coercions pass BARE (the old unconditional `&` re-borrowed a
            // reference — clippy needless_borrow on the generated output);
            // owned-String coercions keep the load-bearing borrow.
            let msg_arg = msg.coerced_str_arg(msg_ref);
            let delay = match entry.shape {
                CtorShape::Msg => None,
                CtorShape::MsgDelayOpt => Some(
                    arg_expr(args, 1, ctx, scope)
                        .ok()
                        .and_then(|v| coerce_to_i64(&v))
                        .unwrap_or_else(|| dom.default_delay_ms.to_string()),
                ),
                _ => Some(
                    coerce_to_i64(&arg_expr(args, 1, ctx, scope)?).ok_or_else(|| {
                        TranslateError::unsupported(
                            "route_ctor_arg_type",
                            format!("{name} delay arg"),
                        )
                    })?,
                ),
            };
            match delay {
                Some(d) => format!(
                    "{route}::{}({}, {})",
                    entry.ctor,
                    msg_arg,
                    crate::rust_translator::expr::unwrap_outer_parens(&d)
                ),
                None => format!("{route}::{}({})", entry.ctor, msg_arg),
            }
        }
        // `(delay)` — the ctor itself applies the negative fallback. The
        // argument must be a plain i64; a JSON-sourced leaf (`res.delay`
        // from a host JSON result) arrives as an OptStr carrying its kept
        // Value, so run it through the numeric coercion.
        CtorShape::Delay => {
            let delay = arg_expr(args, 0, ctx, scope)?;
            let code = coerce_to_i64(&delay).ok_or_else(|| {
                TranslateError::unsupported(
                    "route_ctor_arg_type",
                    format!("{name} delay arg: {}", delay.ty.name()),
                )
            })?;
            format!(
                "{route}::{}({})",
                entry.ctor,
                crate::rust_translator::expr::unwrap_outer_parens(&code)
            )
        }
        // `(delay)` — a struct literal instead of a ctor call: no negative
        // fallback (JS `Math.round(delay / divisor)`). Every field comes from
        // `[[route_struct.fields]]`: the delay field takes the argument, the
        // route field takes the suspend value, the rest stay `None`.
        CtorShape::DelayInline => {
            let delay = arg_expr(args, 0, ctx, scope)?;
            let delay_code = coerce_to_i64(&delay).ok_or_else(|| {
                TranslateError::unsupported(
                    "route_ctor_arg_type",
                    format!("{name} delay arg: {}", delay.ty.name()),
                )
            })?;
            let fields = crate::route_ctors::fields();
            if fields.is_empty() {
                return Err(TranslateError::unsupported(
                    "route_ctor_fields",
                    format!("{name}: no [[route_struct.fields]] are configured"),
                ));
            }
            let mut parts = Vec::with_capacity(fields.len());
            for f in fields {
                let init = match f.semantics.as_str() {
                    "route" => dom.suspend_route.to_string(),
                    "delay" => {
                        // A pure-literal delay (`newDelayShort(-90 * SECOND_MS)`
                        // -> `((-90) * 1000)`) has NO type constraint until the
                        // trailing `as i32` — the unsuffixed literals
                        // self-type to i32 and the cast becomes a no-op
                        // (clippy unnecessary_cast, routes/4). Pin the
                        // literals to i64 first (`(expr) as i64`): the
                        // division runs in the i64 domain the JS numbers
                        // actually live in, the `as i32` narrowing is real,
                        // and a mid-computation i32 overflow
                        // (`86400000 * 1000`) is impossible.
                        let pure_literal = delay_code
                            .chars()
                            .all(|c| c.is_ascii_digit() || "+-*/%() ".contains(c));
                        let inner = if pure_literal {
                            format!("(({}) as i64)", delay_code)
                        } else {
                            format!("({})", delay_code)
                        };
                        format!(
                            "Some(({} / {}) as {})",
                            inner, dom.ms_to_unit_divisor, dom.delay_field_type
                        )
                    }
                    _ => "None".to_string(),
                };
                parts.push(format!("{}: {}", f.name, init));
            }
            format!("{route} {{ {} }}", parts.join(", "))
        }
    };
    Ok(Some(JsValue::new(built, JsType::Struct)))
}
