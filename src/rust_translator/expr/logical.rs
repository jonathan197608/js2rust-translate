//! `&&`/`||` lowering with JS truthiness folding. Pure move from expr.rs;
//! the fold helpers are shared with the binary paths.
use super::*;

// ============================================================================
// Logical && / || (M1: boolean contexts only — no value-producing fallback)
// ============================================================================

/// Constant-simplify `l || r` when either side folds to a bool literal.
/// Keeps generated code free of clippy-triggering dead operands such as
/// `(!x.is_empty() || false)`.
pub(super) fn fold_bool_or(l: &str, r: &str) -> String {
    if l == "true" || r == "true" {
        return "true".to_string();
    }
    if l == "false" {
        return r.to_string();
    }
    if r == "false" {
        return l.to_string();
    }
    format!("({} || {})", l, r)
}

/// Constant-simplify `l && r` when either side folds to a bool literal.
pub(super) fn fold_bool_and(l: &str, r: &str) -> String {
    if l == "false" || r == "false" {
        return "false".to_string();
    }
    if l == "true" {
        return r.to_string();
    }
    if r == "true" {
        return l.to_string();
    }
    format!("({} && {})", l, r)
}

/// `a && b` / `a || b` / `a ?? b`.
///
/// M1 supports these only when both operands are boolean-ish (Bool / OptStr /
/// OptNum comparisons). JS value-producing semantics (e.g. `x || "default"`)
/// are rejected — they need a separate IR form (M2).
pub(super) fn translate_logical(
    log: &LogicalExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let lhs = translate_expr(&log.left, ctx, scope)?;
    let rhs = translate_expr(&log.right, ctx, scope)?;

    let lhs_truthy = lhs.truthy();
    let rhs_truthy = rhs.truthy();

    use LogicalOperator as LO;
    match log.operator {
        // Value-producing `&&` (N17c): JS `a && b` = `a truthy ? b : a`.
        // When the rhs is not a boolean expression (redisTTL:
        // `return res.ttl > -2 && res.ttl` — the value is the TTL number or
        // `false`), the result type is the rhs type and the falsy side is
        // the rhs-typed rendering of JS `false`. Both operands appear
        // exactly once in the emitted expression, so re-reading a JSON leaf
        // keeps single-evaluation semantics.
        LO::And if !matches!(rhs.ty, JsType::Bool) => {
            let false_val = match rhs.ty {
                JsType::Num => "0",
                JsType::Float => "0.0",
                JsType::Json | JsType::Any => "serde_json::Value::Bool(false)",
                // A string-leaf read (graphql number rendered as text):
                // JS false maps to None, which the declared-Num return
                // parses as 0 — same truthiness as JS `false`. An owned
                // Str rhs maps to "" (same truthiness as false; the
                // if/else arms must both be String).
                JsType::OptStr => "None",
                JsType::Str => "String::new()",
                _ => {
                    return Ok(JsValue::new(
                        fold_bool_and(&lhs_truthy, &rhs_truthy),
                        JsType::Bool,
                    ));
                }
            };
            // JS reads the rhs without consuming it — any non-Copy operand
            // (owned Option<String> / String / serde_json::Value local) must
            // be cloned, or a later use of the local is E0382
            // (`x && deliveryProvince`, `x && order_data2`).
            let result_borrowed = rhs.ty == JsType::OptStr && rhs.borrowed_str;
            let rhs_owned = match rhs.ty {
                JsType::OptStr | JsType::Str | JsType::Json | JsType::Any => {
                    if result_borrowed {
                        // A borrow-wise `Option<&str>` rhs is Copy —
                        // re-reading it never moves the local (`.clone()`
                        // there is clippy clone_on_copy on the generated
                        // output). Keep the borrow and PROPAGATE it: the
                        // value-producing `&&` result stays `Option<&str>`,
                        // so a downstream `.as_deref()` would be the
                        // identity (clippy needless_option_as_deref).
                        rhs.code.clone()
                    } else {
                        format!("{}.clone()", rhs.code)
                    }
                }
                _ => rhs.code.clone(),
            };
            let out = JsValue::new(
                format!(
                    "(if {} {{ {} }} else {{ {} }})",
                    crate::rust_translator::expr::unwrap_cond_parens(&lhs_truthy),
                    crate::rust_translator::expr::unwrap_outer_parens(&rhs_owned),
                    false_val
                ),
                rhs.ty.clone(),
            );
            // Propagate the rhs's dynamic-JSON keep form for TRUTHINESS: an
            // `(A && B)` used as a condition must test the RUNTIME Value of
            // B — `fee_query_resp && fee_query_resp.data` where `data` is an
            // ARRAY is truthy in JS, but the OptStr value form above extracts
            // a string and an array leaf collapses to None (falsy). Compose
            // `A ? keep_B : Null` so `truthy()` emits
            // `json_to_js_bool(&(if A { keep_B } else { Null }))` — exactly
            // JS `A && B` truthiness (routes/11 needFee / fee_charge guards).
            // Both operands are pure reads, so re-evaluating them in the
            // condition keeps single-evaluation semantics.
            let out = match &rhs.json_leaf_truthy {
                Some(keep) => out.with_json_leaf_truthy(format!(
                    "(if {} {{ {} }} else {{ serde_json::Value::Null }})",
                    crate::rust_translator::expr::unwrap_cond_parens(&lhs_truthy),
                    keep
                )),
                None => out,
            };
            Ok(if result_borrowed {
                out.with_borrowed_str()
            } else {
                out
            })
        }
        LO::And => Ok(JsValue::new(
            fold_bool_and(&lhs_truthy, &rhs_truthy),
            JsType::Bool,
        )),
        LO::Or => logical_or(log, ctx, lhs, rhs, lhs_truthy, rhs_truthy),
        LO::Coalesce => logical_coalesce(lhs, rhs),
    }
}

fn logical_or(
    log: &LogicalExpression<'_>,
    ctx: &RouteCtx,
    lhs: JsValue,
    rhs: JsValue,
    lhs_truthy: String,
    rhs_truthy: String,
) -> Result<JsValue, TranslateError> {
    // Value-producing `||` (JS semantics): if lhs is truthy, return
    // lhs; otherwise return rhs.  This is NOT a boolean operation.
    //
    // Supported type pairs:
    //   OptStr || Str   -> Str   (unwrap_or)
    //   OptStr || OptStr -> OptStr
    //   OptNum || Num   -> Num   (unwrap_or)
    //   Str || Str     -> Str   (always lhs — but rare)
    //
    // Fallback: both Bool -> boolean || (short-circuit)
    match (&lhs.ty, &rhs.ty) {
        // N26: `(jsonChain || [..])` in VALUE position — the lhs is a
        // JSON chain read whose leaf collapsed to a string, but the
        // rhs is an ARRAY literal (JS default `[]`,
        // control_address_include `cities = result?.entity_has_86400
        // || []`). The pair is an ARRAY slot: read the lhs through
        // its KEPT Value chain (not the string leaf — a `u()` read
        // would turn the array into a JSON text string and the
        // downstream for-of would iterate zero elements).
        (JsType::OptStr | JsType::Str, JsType::Json | JsType::StrArr | JsType::VecStr)
            if matches!(log.right, Expression::ArrayExpression(_))
                && lhs.json_leaf_truthy.is_some() =>
        {
            let keep = lhs.json_leaf_truthy.clone().expect("checked above");
            let rhs_val = match rhs.ty {
                // The cast expression is already a slice reference — the template's
                // old outer `&` re-borrowed it (clippy
                // needless_borrows_for_generic_args).
                JsType::StrArr => format!(
                    "serde_json::to_value({} as &[&str]).unwrap_or(serde_json::Value::Null)",
                    rhs.code
                ),
                JsType::VecStr => format!(
                    "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
                    rhs.value_arg()
                ),
                _ => rhs.code.clone(),
            };
            Ok(JsValue::new(
                format!("(if json_to_js_bool(&({keep})) {{ {keep} }} else {{ {rhs_val} }})"),
                JsType::Json,
            ))
        }
        (JsType::OptStr, JsType::Str) => {
            // rhs may be a `format!`/owned String or a `&'static str`
            // literal (e.g. `remark || ""`). `.to_string()` is valid on
            // both, unlike `.clone()` which fails on &str.
            //
            // Non-destructive: JS `x || y` reads x without consuming it
            // (the corpus reuses x afterwards, e.g. 161.js passes
            // `remark` into newRoute after `remark || ""`). Borrow via
            // as_ref and keep JS truthy semantics: None or "" -> rhs.
            // JS only treats "" as falsy in the string case; Option<String>
            // None is the JS null/undefined case.
            //
            // S1b: an AWAITED fallback (`phoneObj?.realname_order_code || await
            // newID()`, routes/30) cannot ride the map_or_else closures —
            // `.await` is only legal at the surrounding async-fn level
            // (E0728). Hoist the call to a block-level `let` (eager
            // evaluation — exactly the `(OptStr, OptStr)` `.or` precedent,
            // which has always awaited unconditionally) and move clones of
            // the bound value into both closure arms.
            if rhs.code.contains(".await") {
                let fb = "js_logical_await_fb";
                Ok(JsValue::new(
                    format!(
                        "{{ let {fb} = {rhs_code}; {lhs}.as_ref().map_or_else(|| {fb}.clone(), |s| if s.is_empty() {{ {fb}.to_string() }} else {{ s.to_string() }}) }}",
                        lhs = lhs.code,
                        rhs_code = rhs.code,
                        fb = fb,
                    ),
                    JsType::Str,
                ))
            } else {
                Ok(JsValue::new(
                    format!(
                        "{}.as_ref().map_or_else(|| {{ {}.to_string() }}, |s| if s.is_empty() {{ {}.to_string() }} else {{ s.to_string() }})",
                        lhs.code, rhs.code, rhs.code
                    ),
                    JsType::Str,
                ))
            }
        }
        (JsType::OptStr, JsType::OptStr) => {
            // `.clone()` on the LHS too: `Option::or` consumes `self`,
            // and the lhs is usually a captured local inside a
            // forEach closure — moving it out of the capture is
            // E0507 (routes/… `oncePayMethod || item["缴费方式"]`).
            //
            // Both arms must be the SAME Option type: a borrow-wise
            // chain read (`Option<&str>`) next to an owned
            // `Option<String>` operand would not unify, so the
            // borrowed side is materialised first. Two borrowed
            // operands keep the borrow (`Option<&str>.or(..)`).
            let both_borrowed = lhs.borrowed_str && rhs.borrowed_str;
            let (lhs_code, rhs_code) = if lhs.borrowed_str == rhs.borrowed_str {
                (lhs.code, rhs.code)
            } else if lhs.borrowed_str {
                (lhs.into_opt_str().code, rhs.code)
            } else {
                (lhs.code, rhs.into_opt_str().code)
            };
            // `Option<&str>` is Copy: two borrow-wise operands need
            // no clone at all (`.clone()` there would also trip
            // clippy::clone_on_copy in the generated code).
            let out = JsValue::new(
                if both_borrowed {
                    format!("{}.or({})", lhs_code, rhs_code)
                } else {
                    format!("{}.clone().or({}.clone())", lhs_code, rhs_code)
                },
                JsType::OptStr,
            );
            // Two borrow-wise reads keep their borrow, so a chained
            // `a || b || c` stays `Option<&str>` end to end.
            Ok(if both_borrowed {
                out.with_borrowed_str()
            } else {
                out
            })
        }
        // `x || null`: JS keeps x when non-empty, else null. The rhs
        // is a null literal (JsType::Any from NullLiteral) — the
        // value-producing shape is just `x` filtered to non-empty
        // (None serializes as null downstream). The bool-fallback
        // would emit `bool || None` (type mismatch).
        (JsType::OptStr, JsType::Any) => {
            let rhs_is_null = matches!(&log.right, Expression::NullLiteral(_));
            if rhs_is_null {
                Ok(JsValue::new(
                    format!("{}.filter(|s| !s.is_empty())", lhs.code),
                    JsType::OptStr,
                ))
            } else {
                Err(TranslateError::unsupported(
                    "logical_or_optstr_any",
                    format!("{} || {}", lhs.ty.name(), rhs.ty.name()),
                ))
            }
        }
        (JsType::OptNum, JsType::Num) => Ok(JsValue::new(
            format!("{}.unwrap_or({})", lhs.code, rhs.code),
            JsType::Num,
        )),
        (JsType::Str, JsType::Str) => {
            // Both non-null strings: JS returns lhs if truthy.
            // `.to_string()` (not `.clone()`) on both arms: the rhs
            // is often a `&str` literal (`operator || ""`) where
            // `"".clone()` yields `&str` while the lhs (`String`)
            // yields `String` — a type mismatch. `.to_string()` is
            // valid on both `String` and `&str` and always produces
            // `String`, so both arms agree.
            Ok(JsValue::new(
                format!(
                    "if !{}.is_empty() {{ {}.to_string() }} else {{ {}.to_string() }}",
                    lhs.code, lhs.code, rhs.code
                ),
                JsType::Str,
            ))
        }
        // `OptStr || Num` (附件替换.js `file.at || getCurrentTime()`):
        // JS returns the string when non-empty, else coerces the number
        // to a string. Result type is Str (template interpolation).
        (JsType::OptStr, JsType::Num) => Ok(JsValue::new(
            format!(
                "{}.map_or_else(|| {{ ({}).to_string() }}, |s| if s.is_empty() {{ ({}).to_string() }} else {{ s.to_string() }})",
                lhs.opt_str_ref(),
                rhs.code,
                rhs.code
            ),
            JsType::Str,
        )),
        // `strLocal || optStrChain` (ai.js getAIOfferList task-164:
        // `code = code || order.myself?.code || ""`). Without this arm
        // the pair fell into the L3 VALUE fallback, whose Json-typed
        // product the Str-assignment sink then SERIALIZED
        // (`serde_json::to_string(Value::String)`) — code came out with
        // JSON quotes around it and every GraphQL/SQL splice of it was
        // corrupted. String-domain or: lhs when non-empty, else the
        // chain's extraction; a non-string leaf on the chain reads as
        // "" (the same falsy-coercion the (Str, OptJson) assignment
        // arm established) — the corpus chains here are string leaves
        // (order codes).
        (JsType::Str, JsType::OptStr) => Ok(JsValue::new(
            // `map_or_else` unifies BOTH Option carriers: an owned
            // Option<String> binds `s: &String` and a borrowed chain
            // Option<&str> binds `s: &str` — `s.to_string()` covers both,
            // where `.clone().unwrap_or_default()` on a borrowed chain is a
            // Copy no-op that yields a bare &str (type mismatch in the if
            // arms, routes/189 approverId || order.myself?.a_supervisor).
            format!(
                "if !{}.is_empty() {{ {}.to_string() }} else {{ {}.map_or_else(String::new, |s| s.to_string()) }}",
                lhs.code, lhs.code, rhs.code
            ),
            JsType::Str,
        )),
        // Boolean-context || (both operands are bool-ish)
        // Array null-fallback: `(arr || [])` — JS reads "use arr if
        // non-null else empty array". If lhs is a nullable array and
        // rhs is an empty array literal, produce a guaranteed-slice
        // view so `.includes()`/`.length` work without unwrap panics.
        (JsType::OptStrArr, JsType::StrArr) => Ok(JsValue::new(
            format!("{}.as_deref().unwrap_or(&[])", lhs.code),
            JsType::StrArrRef,
        )),
        (JsType::OptStrArr, JsType::OptStrArr) => Ok(JsValue::new(
            format!("{}.as_deref().unwrap_or(&[])", lhs.code),
            JsType::StrArrRef,
        )),
        // Struct-list null-fallback: `order.attr_info?.attr_list || []`
        // and `(order.monthly?.attr_list || [])`. The list stays a
        // projection list value (OptList) — filter/find/some on it
        // handle the None case internally; `[]` never materializes.
        // Keep the lhs expression and its elem_chain intact — but ONLY
        // when the lhs actually carried one: a scalar list
        // (`bk_staff_code_list || []`, 26.js) has no elem_chain, and
        // attaching an empty one would make for-of reject it as a
        // struct list.
        // Struct-list null-fallback: `order.attr_info?.attr_list || []`
        // and `(order.monthly?.attr_list || [])`. The list stays a
        // projection list value (OptList) — filter/find/some on it
        // handle the None case internally; `[]` never materializes.
        // Keep the lhs expression and its elem_chain intact — but ONLY
        // when the lhs actually carried one: a scalar list
        // (`bk_staff_code_list || []`, 26.js) has no elem_chain, and
        // attaching an empty one would make for-of reject it as a
        // struct list.
        (JsType::OptList, JsType::StrArr) | (JsType::OptList, JsType::OptList) => {
            // A `[T!]!` field is a bare `Vec<T>` — no Option view to
            // take, so the lhs stays the owned Vec and consumers must
            // NOT prepend `.as_ref()` / slice-view adapters.
            let mut v = JsValue::new(lhs.code.clone(), JsType::OptList);
            if let Some((r, p)) = &lhs.elem_chain {
                v = v.with_elem_chain(r.clone(), p.clone());
            }
            if lhs.non_null_list {
                return Ok(v.with_non_null_list());
            }
            // The fallback returns a SLICE view (`Option<&[T]>`):
            // marking it lets every consumer tell this apart from the
            // owned `Option<Vec<T>>` an OptStructList local holds.
            Ok(v.with_slice_view())
        }
        // JsonVec null-fallback: `(uploadFile || [])` on a
        // Vec<serde_json::Value> local (附件上传.js). JS returns the
        // lhs when defined (the empty-array `[]` rhs never
        // materializes for an initialized local); keep the JsonVec
        // type so `.map(...)`/`.join(...)` chain on it.
        (JsType::JsonVec, JsType::StrArr) if rhs.code == "&[]" => {
            Ok(JsValue::new(lhs.code.clone(), JsType::JsonVec))
        }
        // JsonValue null-fallback: `(file_list || [])` where
        // file_list is a JsonValue param (附件替换.js JSDoc
        // `Array<{...}>`). JS returns the lhs when truthy; in Rust
        // the Value might be Null (absent) or an array — produce a
        // guaranteed array Value so `.forEach`/`.map`/`.push(...x)`
        // work. When lhs is already an array keep it; otherwise use
        // the empty array.
        (JsType::Json, JsType::StrArr) if rhs.code == "&[]" => {
            Ok(JsValue::new(lhs.code.clone(), JsType::Json))
        }
        // `vec || []` on a Vec<String> (e.g. route43
        // `result.results?.map(r => r.strategy_name) || []`): the lhs
        // already materializes a Vec via `map_or(Vec::new(), ...)`,
        // so `|| []` is a no-op — keep the Vec so JSON.stringify /
        // .join / .map chain on it (not a bool).
        (JsType::VecStr, JsType::StrArr) | (JsType::VecStr, JsType::OptStrArr) => {
            Ok(JsValue::new(lhs.code.clone(), JsType::VecStr))
        }
        // `vec || []` where the lhs materializes a Vec<Option<String>>
        // (`order.accept_complete_values?.map(item => item.operate_type)
        // || []`, routes/17.js; same shape in routes/22.js). The empty
        // array never materializes — keep the Vec so `.length` chains.
        (JsType::VecOptStr, JsType::StrArr) if rhs.code == "&[]" => {
            Ok(JsValue::new(lhs.code.clone(), JsType::VecOptStr))
        }
        (JsType::StrArrRef, _) => Ok(JsValue::new(
            fold_bool_or(&lhs_truthy, &rhs_truthy),
            JsType::Bool,
        )),
        // Object null-fallback: `data?.myself || {}` (or
        // `resp.audit_detail || {}`). The lhs came from
        // build_json_value_chain, i.e. it has the fixed shape
        // `X.get(...).and_then(|v| v.as_str()).map(|s| s.to_string())`
        // — but the runtime value is a JSON object, and the `||`
        // keeps the VALUE, not a string rendering of it. Convert
        // the chain back to Value semantics: strip the trailing
        // string-extraction adapters so we get `Option<&Value>`,
        // then `cloned().unwrap_or(<rhs>)`. JS truthiness: only
        // null/undefined/missing fall back; empty object {} is
        // truthy in JS, but `myself || {}` only reaches the rhs
        // when the key is absent — matching Option::None here.
        (JsType::OptStr, JsType::Json) => {
            // lhs.code ends with: .and_then(|v| v.as_str()).map(|s| s.to_string())
            const STR_TAIL: &str = ".and_then(|v| v.as_str()).map(|s| s.to_string())";
            let value_chain = if let Some(prefix) = lhs.code.strip_suffix(STR_TAIL) {
                // prefix is now `X.get("k")` (Option<&Value>) or
                // nested `.get().and_then(|v| v.get())` — a
                // Option<&Value> chain either way.
                format!("{}.cloned().unwrap_or({})", prefix, rhs.code)
            } else {
                // Fallback: lhs is not a JSON chain (a plain
                // Option<String>) — serialize it back to a Value.
                format!(
                    "serde_json::to_value({}).ok().filter(|v| !v.is_null() && v != &serde_json::Value::String(\"\".into())).unwrap_or({}.clone())",
                    lhs.value_arg(),
                    rhs.code
                )
            };
            Ok(JsValue::new(value_chain, JsType::Json))
        }
        // N48b'': `find-await-block || null` (create_workbench531 queryHouse).
        // The awaited search lowering yields an OptJson BLOCK; the generic L3
        // arm below emitted `if ({ block }.is_some()) { to_value(block) } else
        // { Null }` — unnecessary parentheses around the if condition AND a
        // DOUBLE evaluation of the awaited block. JS `X || null` on an
        // Option-typed value IS Option::unwrap_or (X truthy = Some): one
        // evaluation, no conditional, no parens.
        (JsType::OptJson, JsType::Any)
            if matches!(&log.right, Expression::NullLiteral(_))
                && lhs.code.starts_with('{')
                && lhs.code.ends_with('}') =>
        {
            Ok(JsValue::new(
                format!("{}.unwrap_or(serde_json::Value::Null)", lhs.code),
                JsType::Json,
            ))
        }
        // L3 loose typing: value-producing `||` with mismatched
        // shapes (`count || 0` where count is a JSON/string leaf —
        // the bool fold would DISCARD the value). Only when neither
        // side is boolean-ish/unit/route: widen both arms to
        // serde_json::Value, keeping the JS selection semantics
        // (lhs when truthy, rhs otherwise).
        // Lib layer: `<json leaf> || false`. JS returns the field
        // itself when truthy, false otherwise — keeping the Value
        // lets the DECLARED lib return type decide: `ret = Bool`
        // lowers through `lib_return_expr` to
        // `as_bool().unwrap_or(false)` (a present `false` must not
        // read as true, which `!is_null()` would do), while
        // `ret = Json` keeps an array payload (`res.iccids || false`).
        // Also fires for the OptStr string-leaf chain shape: its
        // `json_leaf_truthy` carries the kept-Value chain, which is
        // what the declared return type must see (async.js
        // `save`: `res?.upsert_order_events || false`).
        (JsType::Json, JsType::Bool) if ctx.in_lib.get() && rhs.code == "false" => {
            Ok(JsValue::new(lhs.code.clone(), JsType::Json))
        }
        (JsType::OptStr, JsType::Bool)
            if ctx.in_lib.get() && rhs.code == "false" && lhs.json_leaf_truthy.is_some() =>
        {
            Ok(JsValue::new(
                lhs.json_leaf_truthy.clone().unwrap(),
                JsType::Json,
            ))
        }
        _ if !matches!(
            lhs.ty,
            JsType::Bool | JsType::Unit | JsType::Struct | JsType::StrArrRef
        ) && !matches!(
            rhs.ty,
            JsType::Bool | JsType::Unit | JsType::Struct | JsType::StrArrRef
        ) =>
        {
            Ok(JsValue::new(
                format!(
                    "if {} {{ {} }} else {{ {} }}",
                    crate::rust_translator::expr::unwrap_cond_parens(&lhs.truthy()),
                    crate::rust_translator::expr::unwrap_outer_parens(&lhs.to_json_value()),
                    crate::rust_translator::expr::unwrap_outer_parens(&rhs.to_json_value())
                ),
                JsType::Json,
            ))
        }
        _ => {
            // Disjoint-range fold: `x < a || x > b` / `x >= a || x < b` — two
            // comparison arms on the SAME variable fold to one
            // `!((min)..=(max)).contains(&x)` (clippy manual_range_contains on
            // the generated output, util.rs date guards). Exact on the integer
            // domain (the corpus comparisons all run on i64 locals; JS NaN
            // cannot occur).
            if let Some(folded) = fold_disjoint_range(&lhs_truthy, &rhs_truthy) {
                Ok(JsValue::new(folded, JsType::Bool))
            } else {
                Ok(JsValue::new(
                    fold_bool_or(&lhs_truthy, &rhs_truthy),
                    JsType::Bool,
                ))
            }
        }
    }
}

#[derive(PartialEq, Clone, Copy)]
enum CmpSide {
    Lt,
    Le,
    Gt,
    Ge,
}

struct CmpArm {
    var: String,
    side: CmpSide,
    num: i64,
}

/// Parse one comparison arm of the shape `(var op NUM)` (the truthy text of
/// a numeric comparison) into its variable, direction, and literal bound.
fn parse_cmp_arm(text: &str) -> Option<CmpArm> {
    let t = text.trim();
    let t = t.strip_prefix('(').unwrap_or(t);
    let t = t.strip_suffix(')').unwrap_or(t);
    let t = t.trim();
    // Try the two-char operators first (`<=` contains `<`).
    let (var, side, num_text) = if let Some(idx) = t.rfind("<=") {
        (&t[..idx], CmpSide::Le, &t[idx + 2..])
    } else if let Some(idx) = t.rfind(">=") {
        (&t[..idx], CmpSide::Ge, &t[idx + 2..])
    } else {
        // Last resort: a single-char `<`/`>` (the var/num sides can never
        // contain them, so at most one is present). `?` returns None when
        // NEITHER is found — same as the old `else { return None }` tail.
        let (idx, side) = if let Some(i) = t.rfind('<') {
            (i, CmpSide::Lt)
        } else {
            (t.rfind('>')?, CmpSide::Gt)
        };
        (&t[..idx], side, &t[idx + 1..])
    };
    let var = var.trim();
    let num = num_text.trim().parse::<i64>().ok()?;
    if !var
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        || !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some(CmpArm {
        var: var.to_string(),
        side,
        num,
    })
}

fn fold_disjoint_range(lhs_truthy: &str, rhs_truthy: &str) -> Option<String> {
    let l = parse_cmp_arm(lhs_truthy)?;
    let r = parse_cmp_arm(rhs_truthy)?;
    if l.var != r.var {
        return None;
    }
    use CmpSide::*;
    // Order the arms: the low side (Lt/Le) first, the high side (Gt/Ge)
    // second — the pair must cover two DISJOINT outer ranges.
    let (lo, hi) = match (l.side, r.side) {
        (Lt | Le, Gt | Ge) => (l, r),
        (Gt | Ge, Lt | Le) => (r, l),
        _ => return None,
    };
    // Complement bounds: `x < a` leaves [a, ..]; `x <= a` leaves [a+1, ..];
    // `x > b` leaves [.., b]; `x >= b` leaves [.., b-1].
    let lo_incl = if lo.side == Lt { lo.num } else { lo.num + 1 };
    let hi_incl = if hi.side == Gt { hi.num } else { hi.num - 1 };
    if lo_incl > hi_incl {
        return None; // overlapping/adjacent — not the disjoint complement
    }
    // Negative literals need the parens (`(-1)..=12`); non-negative
    // integers emit bare (`1..=12` — clippy
    // needless_parens_on_range_literals on the generated output).
    let lo_txt = if lo_incl < 0 {
        format!("({})", lo_incl)
    } else {
        lo_incl.to_string()
    };
    let hi_txt = if hi_incl < 0 {
        format!("({})", hi_incl)
    } else {
        hi_incl.to_string()
    };
    Some(format!(
        "(!({}..={}).contains(&({})))",
        lo_txt, hi_txt, lo.var
    ))
}

fn logical_coalesce(lhs: JsValue, rhs: JsValue) -> Result<JsValue, TranslateError> {
    // `a ?? b`: only for Option-typed lhs where rhs fills the None case.
    match (&lhs.ty, &rhs.ty) {
        (JsType::OptStr, JsType::Str) if lhs.borrowed_str => Ok(JsValue::new(
            // Borrowed chain (Option<&str> tied to the root local):
            // `.clone()` cannot produce an owned String — map first.
            format!(
                "{}.map(|s| s.to_string()).unwrap_or({}.to_string())",
                lhs.code, rhs.code
            ),
            JsType::Str,
        )),
        (JsType::OptStr, JsType::Str) => Ok(JsValue::new(
            // `.clone()`: the Option is often reused later (moved
            // value error otherwise). `.to_string()` (not
            // `.clone()`): `"".clone()` yields `&str` while the
            // Option inner is `String` — same trap the (Str, Str)
            // || arm documents below.
            format!("{}.clone().unwrap_or({}.to_string())", lhs.code, rhs.code),
            JsType::Str,
        )),
        (JsType::OptNum, JsType::Num) => Ok(JsValue::new(
            format!("{}.clone().unwrap_or({})", lhs.code, rhs.code),
            JsType::Num,
        )),
        // X7 extension (batch 6, routes/73 `ZDOrder?.["statusAt"] ??
        // order.import.status_at`): BOTH sides nullable — the JS value stays
        // nullable (`a ?? b` answers None only when b is nullish too), so the
        // result is still OptStr; None falls through to the rhs Option.
        (JsType::OptStr, JsType::OptStr) if !lhs.borrowed_str && !rhs.borrowed_str => Ok(
            JsValue::new(format!("{}.or({})", lhs.code, rhs.code), JsType::OptStr),
        ),
        // A borrowed lhs/rhs (chain reads tied to a root local) cannot move;
        // materialize owned first, the fallback arm of `or` still consumes the
        // other Option as-is.
        (JsType::OptStr, JsType::OptStr) => Ok(JsValue::new(
            format!(
                "{}.map(|s| s.to_string()).or({}.map(|s| s.to_string()))",
                lhs.code, rhs.code
            ),
            JsType::OptStr,
        )),
        // N38 (routes/118 `orderMap.get(a.protocol_pk) ?? protocolContent
        // .length`): a Map<string,string> lookup coalesced against a NUMERIC
        // default, then used arithmetically (`-`) by the sort comparator. JS
        // keeps the string-or-number union; its only observed use coerces to
        // a number, so resolve to Num through the string parse (the missing
        // key already arrives as None, never as a non-numeric string here).
        (JsType::OptStr, JsType::Num) => Ok(JsValue::new(
            format!(
                "{}.and_then(|s| s.parse::<i64>().ok()).unwrap_or({})",
                lhs.code, rhs.code
            ),
            JsType::Num,
        )),
        // Batch7（2026-11-11 语料更新，routes/32订单修改）：`accept_complete_values
        // ?.length ?? 0` — Batch2 的 length 分型对缺失链已给出 Num（js_len_*
        // 把 absent 读成 0，绝不产生 null），Num 左操作数在 Rust 表示里永远
        // 不是 null/undefined，右侧兜底是死分支，直接取左侧。
        (JsType::Num, JsType::Num) => Ok(JsValue::new(lhs.code.clone(), JsType::Num)),
        // `x?.split(",").includes(y) ?? false` — the lhs already
        // answers a bool (an absent chain lowers to `false` through
        // the Option adapter), so the nullish fallback is a no-op:
        // a Rust bool is never null.
        (JsType::Bool, JsType::Bool) => Ok(JsValue::new(format!("({})", lhs.code), JsType::Bool)),
        // JSON-chain `?? []` (83.js `queryResult.q1 ?? []`): the
        // lhs is a JSON array leaf — keep the Value chain and
        // resolve to Vec<Value>, empty when absent. The
        // json_leaf_truthy expr is `(keep).unwrap_or(Value::Null)`;
        // strip that suffix to get the raw Option<&Value>/Option<
        // Value> keep, then `.as_array()` it. (An empty array
        // literal translates to `&[]`.)
        (JsType::OptStr, JsType::StrArr)
            if lhs.json_leaf_truthy.is_some() && (rhs.code == "[]" || rhs.code == "&[]") =>
        {
            let keep = lhs.json_leaf_truthy.as_ref().unwrap();
            // keep = `(PREFIX).unwrap_or(serde_json::Value::Null)` —
            // strip that suffix ONLY; then strip the optional single
            // pair of outer parentheses with balanced-paren check
            // (trim_end_matches(')') is greedy and would eat the
            // closing paren of an inner `... .cloned()` call).
            let stripped = keep
                .strip_suffix(".unwrap_or(serde_json::Value::Null)")
                .unwrap_or(keep);
            let raw = strip_outer_parens(stripped);
            Ok(JsValue::new(
                format!(
                    "{}.and_then(|v| v.as_array().cloned()).unwrap_or_default()",
                    raw
                ),
                JsType::JsonVec,
            ))
        }
        // N22b: JSON leaf `?? "fallback"` (create_sms makeSmsContent:
        // `params[idx++] ?? ""` inside a replace callback). The
        // dynamic array read is TYPED Json but can be undefined at
        // runtime (out of bounds) — and JS `??` only falls through
        // on null/undefined, so a present-but-non-string value goes
        // to the String(x) path. The corpus elements are string
        // leaves: extract as_str, null/missing/non-string falls to
        // the literal.
        (JsType::Json | JsType::OptJson | JsType::Any, JsType::Str) => Ok(JsValue::new(
            format!(
                "({}).as_str().map(|s| s.to_string()).unwrap_or({}.to_string())",
                lhs.code, rhs.code
            ),
            JsType::Str,
        )),
        // P0-4a: Value ?? Value (sync.js filterParams `obj ?? {}` — an
        // optional Json lib param materialized as an owned Value). The
        // carrying convention is Null = null/undefined, so `is_null()` is
        // exactly the JS nullish test (0/false/"" stay present — `??` never
        // fires for them). The lhs clone keeps the local usable after the
        // expression (same reuse rationale as the OptStr arms).
        (JsType::Json, JsType::Json) => Ok(JsValue::new(
            format!(
                "if {}.is_null() {{ {} }} else {{ {}.clone() }}",
                lhs.code, rhs.code, lhs.code
            ),
            JsType::Json,
        )),
        _ => Err(TranslateError::unsupported(
            "logical_coalesce_types",
            format!("{} ?? {}", lhs.ty.name(), rhs.ty.name()),
        )),
    }
}
