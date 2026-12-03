//! Ternary (conditional) lowering plus the small string/i64-literal shape
//! helpers shared with the ctor route paths. Pure move from expr.rs.
use super::*;

// ============================================================================
// Conditional (ternary) — M2
// ============================================================================

/// `cond ? a : b`.
///
/// The condition uses JS truthiness. Both arms must produce the SAME static
/// type (Str/Num/Bool/OptStr/OptNum) so the result type is unambiguous;
/// mixed-type arms are rejected (`ternary_mixed_types`). Route-typed arms are
/// the common `x ? newRoute(1) : newRoute(-1)` pattern and always allowed.
pub(super) fn translate_conditional(
    cond: &ConditionalExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    // P1.6 boundary hook #5 (ternary test) — same rationale as the `if` test.
    let c = crate::rust_translator::defer::resolve_expr_owned(&cond.test, ctx, scope)?;
    let t = translate_expr(consequent_expr(&cond.consequent), ctx, scope)?;
    let f = translate_expr(alternate_expr(&cond.alternate), ctx, scope)?;
    // clippy unused_parens: the condition and the arm tails are
    // whole-expression slots -- a self-parenthesized sub-expression
    // (strict_eq / binary / fold output) passes BARE there. The cond
    // helper keeps the load-bearing layer around an if-expression.
    let cond_raw = c.truthy();
    let cond_code = crate::rust_translator::expr::unwrap_cond_parens(&cond_raw);
    use crate::rust_translator::expr::unwrap_outer_parens;

    // Route arms: keep as a Route expression (if-else return pattern).
    if t.ty == JsType::Struct && f.ty == JsType::Struct {
        return Ok(JsValue::new(
            format!(
                "if {} {{ {} }} else {{ {} }}",
                cond_code,
                unwrap_outer_parens(&t.code),
                unwrap_outer_parens(&f.code)
            ),
            JsType::Struct,
        ));
    }

    match (&t.ty, &f.ty) {
        (JsType::Str, JsType::Str) => {
            // Both arms must be an owned String: a literal arm is a
            // `&'static str` while a template arm is a `format!` — unify with
            // `.to_string()` on literal-looking arms so `let x: String =
            // if ... { "a" } else { format!(...) };` compiles.
            let t_code = as_owned_string_expr(&t);
            let f_code = as_owned_string_expr(&f);
            Ok(JsValue::new(
                format!(
                    "if {} {{ {} }} else {{ {} }}",
                    cond_code,
                    unwrap_outer_parens(&t_code),
                    unwrap_outer_parens(&f_code)
                ),
                JsType::Str,
            ))
        }
        (JsType::OptStr, JsType::OptStr) => {
            // Both arms must be the same Option type: a borrow-wise chain
            // read (`Option<&str>`) beside an owned arm does not unify, so
            // the borrowed arm is materialised (only when the arms differ —
            // two borrowed arms stay borrows).
            // N27: an OWNED bare-identifier arm (`staff_code ? staff_code :
            // ...`, create_workbench531 L43) moves out of the local — the
            // ternary is an expression and JS re-reads the local after it.
            // Clone bare locals so the slot keeps its value.
            let both_borrowed = t.borrowed_str && f.borrowed_str;
            let (t_code, f_code) = if t.borrowed_str == f.borrowed_str {
                (
                    if t.borrowed_str {
                        t.code
                    } else {
                        clone_if_bare_ident(&t.code)
                    },
                    if f.borrowed_str {
                        f.code
                    } else {
                        clone_if_bare_ident(&f.code)
                    },
                )
            } else {
                (t.into_opt_str().code, f.into_opt_str().code)
            };
            // Two borrow-wise arms keep the borrow: the if-expression
            // yields `Option<&str>`, so downstream consumers must not add
            // an identity `.as_deref()` (clippy needless_option_as_deref
            // on the generated output).
            let out = JsValue::new(
                format!(
                    "if {} {{ {} }} else {{ {} }}",
                    cond_code,
                    unwrap_outer_parens(&t_code),
                    unwrap_outer_parens(&f_code)
                ),
                JsType::OptStr,
            );
            Ok(if both_borrowed {
                out.with_borrowed_str()
            } else {
                out
            })
        }
        (JsType::Num, JsType::Num) => Ok(JsValue::new(
            format!(
                "if {} {{ {} }} else {{ {} }}",
                cond_code,
                unwrap_outer_parens(&t.code),
                unwrap_outer_parens(&f.code)
            ),
            JsType::Num,
        )),
        (JsType::Bool, JsType::Bool) => Ok(JsValue::new(
            format!(
                "if {} {{ {} }} else {{ {} }}",
                cond_code,
                unwrap_outer_parens(&t.code),
                unwrap_outer_parens(&f.code)
            ),
            JsType::Bool,
        )),
        // Batch4 #2: JS has ONE number type, so a ternary mixing an integer
        // arm with a float arm (`index = !x ? 0 : Number(s) + 1`) is still a
        // number — promote both arms to f64 instead of widening the pair to a
        // JSON Value. The widening used to type the local `serde_json::Value`
        // and every later template interpolation then rendered `as_str()` =
        // "" (routes/23 `index` in the GraphQL query).
        (JsType::Num, JsType::Float)
        | (JsType::Float, JsType::Num)
        | (JsType::Float, JsType::Float) => {
            let t_code = if t.ty == JsType::Float {
                t.code
            } else {
                as_f64(&t.code)
            };
            let f_code = if f.ty == JsType::Float {
                f.code
            } else {
                as_f64(&f.code)
            };
            Ok(JsValue::new(
                format!(
                    "if {} {{ {} }} else {{ {} }}",
                    cond_code,
                    unwrap_outer_parens(&t_code),
                    unwrap_outer_parens(&f_code)
                ),
                JsType::Float,
            ))
        }
        // Str ? Str : OptStr-style mismatch: widen to OptStr via Some(...).
        // A borrow-wise Option arm is materialised so neither arm leaks a
        // `Option<&str>` into a slot declared `Option<String>`.
        (JsType::Str, JsType::OptStr) | (JsType::OptStr, JsType::Str) => {
            // N20e: capture borrow-ness BEFORE into_opt_str — a materialised
            // arm is a fresh `.map(|s| s.to_string())` per evaluation (no
            // move), while an already-owned `Option<String>` local moves and
            // must clone (the ternary may be evaluated at several
            // interpolation sites).
            let f_was_borrowed = f.borrowed_str;
            let t_was_borrowed = t.borrowed_str;
            let t = t.into_opt_str();
            let f = f.into_opt_str();
            let t_code = match t.ty {
                JsType::Str => format!("Some({})", as_owned_string_expr(&t)),
                // N27: an owned bare-ident arm moves the local (same
                // rationale as the (OptStr, OptStr) arm above); a borrowed
                // arm was materialised by into_opt_str (no move).
                _ if !t_was_borrowed
                    && crate::rust_translator::jsvalue::is_rust_identifier(&t.code) =>
                {
                    format!("{}.clone()", t.code)
                }
                _ => t.code,
            };
            let f_code = match f.ty {
                JsType::Str => format!("Some({})", as_owned_string_expr(&f)),
                _ if f_was_borrowed => f.code,
                _ => format!("{}.clone()", f.code),
            };
            Ok(JsValue::new(
                format!(
                    "if {} {{ {} }} else {{ {} }}",
                    cond_code,
                    unwrap_outer_parens(&t_code),
                    unwrap_outer_parens(&f_code)
                ),
                JsType::OptStr,
            ))
        }
        // `x ? x.field : undefined` / `: null` — the nullish alternate widens
        // the result to the consequent's Option type (67.js `fkbObj ?
        // fkbObj.attr_value : undefined` -> Option<String>, None when the
        // element is absent). Only for scalar-ish consequent types; Any
        // (null/undefined literal) means None on the alternate arm.
        (JsType::OptStr, JsType::Any) => {
            // Borrow-wise read: own it so both arms are one type.
            let t_code = t.into_opt_str().code;
            Ok(JsValue::new(
                format!(
                    "if {} {{ {} }} else {{ None }}",
                    cond_code,
                    unwrap_outer_parens(&t_code)
                ),
                JsType::OptStr,
            ))
        }
        (ty, JsType::Any) if matches!(ty, JsType::OptNum | JsType::OptStruct) => {
            let f_code = "None".to_string();
            let t_code = match ty {
                JsType::OptStruct => {
                    // consequent is the tested local itself (e.g. `fkbObj`) —
                    // the value, not a field access; clone the Option.
                    format!("{}.clone()", t.code)
                }
                _ => t.code.clone(),
            };
            Ok(JsValue::new(
                format!(
                    "if {} {{ {} }} else {{ {} }}",
                    cond_code,
                    unwrap_outer_parens(&t_code),
                    unwrap_outer_parens(&f_code)
                ),
                ty.clone(),
            ))
        }
        // N11b: `x ? Object.keys(x) : null` over a string LIST — JS yields
        // the list or null; the loose-typing arm below would widen to a
        // Value and demote every template.list callback param to a JSON
        // element (logistics_reserve `iccids[i]` then loses the array
        // index). Widen to `Option<Vec<String>>` instead.
        (JsType::VecStr | JsType::StrSet, JsType::Any) => Ok(JsValue::new(
            format!(
                "if {} {{ Some({}) }} else {{ None }}",
                cond_code,
                unwrap_outer_parens(&t.code)
            ),
            JsType::OptStrArr,
        )),
        // L3 loose typing: JS ternaries freely mix shapes
        // (`flag ? order.myself?.agent_subject : storeMap[key]`,
        // `x ? resp.a : ""`). Widen both arms to serde_json::Value —
        // downstream reads (JSON walker, host string marshaling) keep
        // working on the Value representation.
        _ if !matches!(t.ty, JsType::Struct | JsType::Unit)
            && !matches!(f.ty, JsType::Struct | JsType::Unit) =>
        {
            Ok(JsValue::new(
                format!(
                    "if {} {{ {} }} else {{ {} }}",
                    cond_code,
                    unwrap_outer_parens(&t.to_json_value()),
                    unwrap_outer_parens(&f.to_json_value())
                ),
                JsType::Json,
            ))
        }
        // Unreachable in practice (the guarded widening above covers every
        // remaining pair) — required for match exhaustiveness.
        _ => Err(TranslateError::unsupported(
            "ternary_mixed_types",
            format!("{} ? {} : {}", c.ty.name(), t.ty.name(), f.ty.name()),
        )),
    }
}

/// Wrap a Str-typed arm value into an owned-`String` expression.
/// Literal arms (`"否"`) are `&'static str`; template/format arms are
/// already `String`. `.to_string()` is valid on both (cheap for String,
/// allocates for &str) and makes ternary arms type-uniform.
pub(super) fn as_owned_string_expr(v: &JsValue) -> String {
    let code = v.code.trim();
    let is_lit = code.starts_with('"') && code.ends_with('"')
        || code.starts_with("r#\"") && code.ends_with("\"#");
    if is_lit {
        format!("{}.to_string()", v.code)
    } else {
        // N20e: own the arm via `.to_string()` — never a bare arm. A
        // ternary value may be evaluated at more than one
        // template-interpolation site (`${ruleId ? a : b}` repeated across
        // three facet paths, realname.js generatePhoneRealPic); an
        // un-owned arm moves the local on the first evaluation (E0382).
        // `.to_string()` works for BOTH arm shapes without a lint:
        // a `String` local (a `.clone()` would be fine) and a `&str`
        // lib-param binding (a `.clone()` would trip clippy
        // noop_method_call, order_data.rs queryZDOrder).
        format!("{}.to_string()", v.code)
    }
}

/// True when the generated code is a plain integer literal (`3`, `-3`,
/// possibly parenthesized) rather than a variable / computed expression.
/// The canonical text of a plain integer literal (`3`, `-3`, possibly
/// parenthesized), if `code` is one. Casting such a literal is unnecessary —
/// the typed-literal form `3i8` reads better and satisfies
/// `clippy::unnecessary_cast` in the generated output.
pub(super) fn i64_literal_text(code: &str) -> Option<&str> {
    let c = code.trim();
    let c = c
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(c);
    if c.parse::<i64>().is_ok() {
        Some(c)
    } else {
        None
    }
}

pub(super) fn consequent_expr<'a>(e: &'a Expression<'a>) -> &'a Expression<'a> {
    match e {
        Expression::ParenthesizedExpression(p) => &p.expression,
        _ => e,
    }
}

pub(super) fn alternate_expr<'a>(e: &'a Expression<'a>) -> &'a Expression<'a> {
    match e {
        Expression::ParenthesizedExpression(p) => &p.expression,
        _ => e,
    }
}
