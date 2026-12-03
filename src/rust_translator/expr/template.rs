//! Template-literal (backtick) lowering to format!/concat, including the
//! brace-escaping helper. Pure move from expr.rs.
use super::*;

// ============================================================================
// Template literals (M2: full interpolation support)
// ============================================================================

/// Translate a template literal, including `${...}` interpolations.
///
/// Quasis carry the static text BETWEEN interpolations; each quasi except the
/// last is a "tail" of its preceding interpolation. oxc layout:
///   quasis.len() == expressions.len() + 1 (every expression is followed by a
///   quasi, possibly empty).
///
/// Translation strategy (matches how the hand-written baseline builds save
/// payloads in handlers.rs — `format!(...)` with escaped `{`/`}`):
/// - 0 expressions: plain string literal (unchanged M1 path)
/// - else: `format!` with the quasis as the literal format string (`{{`/`}}`
///   escaped) and interpolations as `{}` arguments, each coerced with JS
///   display semantics (`to_display_string`)
/// - GraphQL/save payload templates keep their multi-line raw text — the same
///   text the JS engine would send (raw, not cooked)
///
/// A single non-empty quasi with no expressions is emitted as a plain literal
/// (shorter output, no format! machinery).
pub(super) fn translate_template(
    tl: &TemplateLiteral,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    if tl.expressions.is_empty() {
        let s: String = tl.quasis.iter().map(|q| q.value.raw.as_str()).collect();
        return Ok(JsValue::str_lit(&s));
    }

    // B6: `${expr}` — a single interpolation with BOTH flanking quasis
    // empty is JS `String(expr)`, not a concat. The `format!(r#"{}"#, X)`
    // wrapper is clippy useless_format on the output; the display form
    // (X itself / X.as_str().unwrap_or("") / n.to_string(), per type) is
    // the identical value (the consuming owned-String sites already
    // normalize a Str-shaped code with `.to_string()` — same as any
    // plain string local). Keep the format! path for everything that
    // displays wrongly or is refused by to_display_string.
    if tl.expressions.len() == 1 && tl.quasis.iter().all(|q| q.value.raw.is_empty()) {
        let expr = &tl.expressions[0];
        let v = crate::rust_translator::defer::resolve_expr_owned(expr, ctx, scope)?;
        if let Some(disp) = v.to_display_string() {
            // The display text yields `&str` or an owned String
            // depending on the inner type — carry the same
            // borrowed/owned fact the inner value held, so `&str`
            // parameter sinks (str_ref_arg / coerced_str_arg) neither
            // re-borrow a reference (needless_reference) nor drop a
            // load-bearing borrow.
            let borrowed = match v.ty {
                // Str: the display IS the code — keep the value's own
                // borrowed fact.
                JsType::Str => v.borrowed_str,
                // &str-shaped coercions.
                JsType::OptStr
                | JsType::Json
                | JsType::OptJson
                | JsType::VecStrElem
                | JsType::OptStruct => true,
                // .to_string() / join / to_string().unwrap_or_default()
                // all yield an owned String.
                _ => false,
            };
            let mut out = JsValue::new(unwrap_outer_parens(&disp).to_string(), JsType::Str);
            if borrowed {
                out = out.with_borrowed_str();
            }
            return Ok(out);
        }
        // fall through: unsupported display type keeps the format! shape
        // (the plain error below then reports it).
    }

    // Mixed: build a format! string.
    // quasis[i] precedes expressions[i]; the final quasi (possibly empty)
    // trails the last expression.
    //
    // Raw-string wrapping: the format string body is raw (`r#"..."#`) so
    // the GraphQL/save payload braces inside quasis only need `{`->`{{`
    // doubling (no backslash escaping). NOTE: no extra quotes — a template
    // literal `` `${a}x` `` is the STRING CONTENT itself, not a quoted
    // literal. (An earlier version emitted `r#""..."#` with spurious
    // quotes, corrupting every interpolated template's leading edge.)
    let mut fmt_lit = String::from("r#\""); // raw string: no backslash escapes needed
    let mut args: Vec<String> = Vec::new();

    for (i, expr) in tl.expressions.iter().enumerate() {
        let quasi = tl.quasis.get(i).map(|q| q.value.raw.as_str()).unwrap_or("");
        fmt_lit.push_str(&escape_format_braces(quasi));

        // P1 boundary hook #10 (template slot): an interpolation is a value
        // position of its own — `${data?.file_map[file_name]}` gets the
        // L1 → L2 treatment like a `let` initializer.
        let v = crate::rust_translator::defer::resolve_expr_owned(expr, ctx, scope)?;
        let disp = v.to_display_string().ok_or_else(|| {
            TranslateError::unsupported(
                "template_interpolation_type",
                format!(
                    "interpolation of type {} at L{}",
                    v.ty.name(),
                    line_of(ctx.source, expr.span().start)
                ),
            )
        })?;
        // B5c: strip the to_display_string `.to_string()` (a format! arg
        // borrows any Display value), then the B1 outer-paren strip.
        let d = display_arg(&disp);
        // B5c pass 2: an interpolation that is itself a format! emission
        // (a nested string concat) splices its template into the outer
        // raw body and flattens its args (format_in_format_args). The
        // spliced args keep their verbatim shape — the nested emission
        // never paren-stripped them. A shape the scanner rejects keeps
        // the {} placeholder.
        if let Some((t2, a2)) = split_format_call(&d).and_then(|(t, a)| merge_format_splice(&t, &a))
        {
            fmt_lit.push_str(&t2);
            for a in a2 {
                args.push(a);
            }
        } else {
            fmt_lit.push_str("{}");
            args.push(unwrap_outer_parens(&d).to_string());
        }
    }
    // Trailing quasi after the last expression.
    if let Some(last) = tl.quasis.get(tl.expressions.len()) {
        fmt_lit.push_str(&escape_format_braces(last.value.raw.as_str()));
    }
    fmt_lit.push_str("\"#");

    Ok(JsValue::new(
        format!("format!({}, {})", fmt_lit, args.join(", ")),
        JsType::Str,
    ))
}

/// `{{` and `}}` must be escaped inside format! strings (the GraphQL/save
/// payload templates are full of them).
pub(super) fn escape_format_braces(s: &str) -> String {
    // Raw string body: only `{` and `}` need doubling.
    s.replace('{', "{{").replace('}', "}}")
}
