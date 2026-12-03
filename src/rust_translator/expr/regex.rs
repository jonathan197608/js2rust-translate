//! Regex-literal pattern extraction and `String::replace`/`replace_all`
//! lowering (N20 机制C, N23b, N24). Extracted from expr.rs so the method-call
//! path and the loopReplace path share one file.
use super::{line_of, translate_callback_block, translate_expr};
use crate::rust_translator::env::{RouteCtx, Scope, VarKind};
use crate::rust_translator::error::TranslateError;
use crate::rust_translator::jsvalue::{JsType, JsValue};
use oxc::ast::ast::{
    Argument, ArrowFunctionExpression, Expression, FormalParameters, Function, FunctionBody,
};

/// Render a regex PATTERN argument for the string-pattern host fns
/// (`regex::test(s, pattern)`, ...). A pattern LITERAL is `&str` and
/// passes BARE — a leading `&` re-borrows a reference (clippy
/// `needless_borrow` on the generated output). A pattern held in a
/// local (`let re = /x/; re.test(s)`) is an owned String: the `&String`
/// -> `&str` deref coercion is load-bearing, keep the historical
/// no-parens borrow.
pub(super) fn pattern_arg(code: &str) -> String {
    let t = code.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        code.to_string()
    } else {
        format!("&{}", code)
    }
}

/// The pattern string of a regex literal in argument position `idx`.
/// A JS `RegExpLiteral` argument (`s.match(/re/)`) yields `"re"` ready to
/// drop into the host's string-pattern form; anything else returns None.
/// Parenthesized literals are unwrapped (`s.split((/re/))`).
pub(super) fn regex_pattern_arg(
    args: &[Argument<'_>],
    idx: usize,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Option<String> {
    let mut expr = args.get(idx)?.as_expression()?;
    while let Expression::ParenthesizedExpression(p) = expr {
        expr = &p.expression;
    }
    match expr {
        Expression::RegExpLiteral(lit) => {
            Some(JsValue::str_lit(lit.regex.pattern.text.as_str()).code)
        }
        // A regex-literal CONST (`const pattern = /\(起始时间：(.*?)\)/;
        // stValue.match(pattern)` — routes/49 L82): the declarator
        // translated the literal to its pattern-source STRING, so the
        // identifier's Str value IS the pattern and the host-layer
        // string-pattern fns take patterns as strings anyway. A plain
        // string arg is not a corpus shape for match/replace/split
        // (JS `s.match("x")` is a literal substring search, identical to
        // the regex when x has no metacharacters), so routing a Str-typed
        // identifier here is safe.
        Expression::Identifier(_) => {
            let v = translate_expr(expr, ctx, scope).ok()?;
            (v.ty == JsType::Str).then_some(v.code)
        }
        _ => None,
    }
}

/// N20 机制C — `s.replace(/re/, (match, g1, ..) => body)` with an arrow
/// callback (textDesensitization, routes/174). Emits an INLINE
/// `regex::Regex::replace_all` whose closure receives the whole match plus
/// each capture group as OWNED `String`s (`__m.get(i)`), and whose body is
/// the shape-specialized arrow block (`translate_arrow_block`): leading
/// statements verbatim, inner `return`s marshal through `in_predicate`
/// (Str -> `.to_string()`), the trailing tail coerces to `String`. An
/// invalid pattern degrades to the unchanged subject, exactly like the
/// string-form `regex_replace` primitive. No Host-trait plumbing: the
/// generated crate depends on `regex` directly.
/// N23b — a replace-callback in either syntactic form: an arrow
/// (`(m, g1) => ..`, routes/174) or a legacy `function (m, g1) { .. }`
/// expression (routes/46 generateUUID L481). Both expose the same formal
/// parameters and block body, so the lowering sees one shape.
pub(super) enum ReplaceCb<'a> {
    Arrow(&'a ArrowFunctionExpression<'a>),
    FnExpr(&'a Function<'a>),
}

impl<'a> ReplaceCb<'a> {
    fn params(&self) -> &'a FormalParameters<'a> {
        match self {
            ReplaceCb::Arrow(a) => &a.params,
            ReplaceCb::FnExpr(f) => &f.params,
        }
    }
    fn body(&self) -> Option<&'a FunctionBody<'a>> {
        match self {
            ReplaceCb::Arrow(a) => a.get_function_body(),
            ReplaceCb::FnExpr(f) => f.body.as_deref(),
        }
    }
    /// The concise arrow body (`() => expr`) — only arrows have one; a
    /// `function` expression always has a block.
    fn expression(&self) -> Option<&'a Expression<'a>> {
        match self {
            ReplaceCb::Arrow(a) => a.get_expression(),
            ReplaceCb::FnExpr(_) => None,
        }
    }
    fn span(&self) -> oxc::span::Span {
        match self {
            ReplaceCb::Arrow(a) => a.span,
            ReplaceCb::FnExpr(f) => f.span,
        }
    }
}

/// Normalize a callback argument to `ReplaceCb`: a sync arrow or a
/// non-async, non-generator `function` expression. Anything else (async
/// callbacks, other node kinds) is None so the caller keeps its
/// pre-existing failure.
pub(super) fn translate_replace_cb<'a>(e: &'a Expression<'a>) -> Option<ReplaceCb<'a>> {
    match e {
        Expression::ArrowFunctionExpression(a) if !a.r#async => Some(ReplaceCb::Arrow(a)),
        Expression::FunctionExpression(f) if !f.r#async && !f.generator => {
            Some(ReplaceCb::FnExpr(f))
        }
        _ => None,
    }
}

/// N20 机制C (shared): the replace-callback's capture bindings plus its
/// translated block. `__m` is the `&regex::Captures` in scope at the emit
/// site; the binds read `__m.get(i)` as owned Strings. Shared by the
/// single-pass [`translate_regex_replace_fn`] and the N24 fixed-point
/// [`translate_regex_replace_fixpoint`].
fn replace_cb_parts(
    cb: &ReplaceCb<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<(String, String), TranslateError> {
    let mut cb_scope = scope.clone();
    cb_scope.push();
    // N48g: a callback parameter the body NEVER references binds nothing —
    // the JS replacement callback's first parameter (the full match) is
    // positional convention; routes/118's six `(match, p1, ..)` callbacks
    // only read the groups, and the emitted `let r#match = __m.get(0)..`
    // carried an unused-variable warning per site (P6's residual-bind pass
    // deliberately does not descend into closure bodies). Same contract as
    // the `__` placeholder below: the POSITION is still consumed, so later
    // groups keep their capture indexes; a read of an actually-unbound name
    // fails loudly at translate time instead of silently mis-binding.
    let cb_refs = cb
        .body()
        .map(|b| crate::rust_translator::stmt::scan_ident_ref_spans(&b.statements))
        .unwrap_or_default();
    let mut binds = String::new();
    for (i, item) in cb.params().items.iter().enumerate() {
        let Some(name) = item.pattern.get_identifier_name() else {
            return Err(TranslateError::unsupported(
                "regex_replace_cb_param",
                "non-identifier callback parameter",
            ));
        };
        // A placeholder parameter (`__` — an unused capture slot, sync.js
        // L486 `(match, p1, __, p3)`) binds nothing: the body never reads
        // it, and emitting it as a named local trips clippy
        // just_underscores_and_digits (`__2`). The parameter POSITION is
        // still consumed (i counts it), so later groups keep their
        // capture indexes. A body that DOES read a placeholder fails the
        // compile loudly instead of silently reading the wrong group.
        if name.chars().all(|c| c == '_') {
            continue;
        }
        if !cb_refs.contains_key(name.as_str()) {
            continue;
        }
        cb_scope.declare(&name, VarKind::Str);
        let rn = ctx.rust_name(&name);
        binds.push_str(&format!(
            "let {rn}: String = __m.get({i}).map(|__g| __g.as_str().to_string()).unwrap_or_default(); "
        ));
    }
    let (block, _) = translate_callback_block(
        cb.body(),
        cb.expression(),
        "regex_replace",
        ctx,
        &mut cb_scope,
    )?;
    if block.ty != JsType::Str {
        return Err(TranslateError::unsupported(
            "regex_replace_cb_ret",
            format!(
                "callback returned {} at L{} (a replacement must be a string)",
                block.ty.name(),
                line_of(ctx.source, cb.span().start)
            ),
        ));
    }
    Ok((binds, block.code))
}

pub(super) fn translate_regex_replace_fn(
    recv: &JsValue,
    re: &str,
    cb: &ReplaceCb<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let subject = recv.unwrap_str_or_empty();
    let (binds, block) = replace_cb_parts(cb, ctx, scope)?;
    // The pattern literal is `&str` (BARE). The subject slot takes the
    // &str-shape-aware form: &str-shaped receivers pass BARE, an owned
    // String keeps the load-bearing `&` (`replace_all(s, ..)` takes
    // `&str`); the Err fallback keeps the raw coercion text (`.to_string()`
    // materialises for both shapes).
    let re_arg = pattern_arg(re);
    let subject_arg = recv.str_ref_arg();
    Ok(JsValue::new(
        format!(
            "match regex::Regex::new({re_arg}) {{ Ok(__re) => __re.replace_all({subject_arg}, \
             |__m: &regex::Captures| -> String {{ {binds} ({block}).to_string() }}).to_string(), \
             Err(_) => ({subject}).to_string() }}",
            re_arg = re_arg,
            subject_arg = subject_arg,
            subject = subject,
            binds = binds,
            block = block,
        ),
        JsType::Str,
    ))
}

/// N24 — `loopReplace(text, regx, fn)` (routes/118): repeat
/// `replace_all(re, fn)` until the result stops changing. The subject is
/// materialised as an owned String and the loop rewrites it; an invalid
/// pattern degrades to the unchanged subject, matching the single-pass
/// primitive. Used as a block expression.
pub(super) fn translate_regex_replace_fixpoint(
    subject: &str,
    re: &str,
    cb: &ReplaceCb<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let (binds, block) = replace_cb_parts(cb, ctx, scope)?;
    // The pattern literal is `&str` (BARE); the subject is materialised
    // as an owned String here (see the template).
    let re_arg = pattern_arg(re);
    Ok(JsValue::new(
        format!(
            "{{ \
             let __fx_s = ({subject}).to_string(); \
             match regex::Regex::new({re_arg}) {{ \
             Ok(__fx_re) => {{ \
             let mut __fx_t = __fx_s; \
             loop {{ \
             let __fx_r = __fx_re.replace_all(&__fx_t, |__m: &regex::Captures| -> String {{ {binds} ({block}).to_string() }}).to_string(); \
             if __fx_r == __fx_t {{ break; }} \
             __fx_t = __fx_r; \
             }} \
             __fx_t \
             }} \
             Err(_) => __fx_s \
             }} }}",
            subject = subject,
            re_arg = re_arg,
            binds = binds,
            block = block,
        ),
        JsType::Str,
    ))
}
