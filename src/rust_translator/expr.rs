//! Expression translation: JS AST expressions -> Rust source (JsValue IR).
//!
//! M1 covered expression forms:
//! - literals: string, numeric, boolean, template (static, no interpolation)
//! - identifiers: `code`, `fields`, `DAY_MS`... constants, scope locals
//! - optional-chained member chains rooted at a projection variable
//!   (`order.myself?.existing_access_number`)
//! - route constructors: newRoute/newDelay/newMsg/newSuccess/newMsgAndDelay
//!   /newSuccessAndDelay/newDelayShort
//! - host calls: diff(x), and awaited AsyncPub calls handled at stmt level
//! - binary ops: `===`/`!==`/`>`/`<`/`>=`/`<=`/`&&`/`||`, `+ - * /` on numbers
//! - unary: `!x`
//! - `await` (delegated to stmt.rs for statement position; expression-position
//!   await inside a return/let is handled there too)
//! - method calls on strings: endsWith / includes (M1 acceptance set)
//!
//! M2 additions (first batch — unlocks the `await pushLog/save` + template
//! interpolation cluster, the largest failure group in the scan):
//! - template literals WITH interpolation -> format!(...) / string concat
//!   (interpolations may contain ternaries, toStr(...), string + string)
//! - ternary `a ? b : c` (JS truthy condition; both arms must agree on type)
//! - expression-position `await save/pushLog(...)` -> bool value
//!   (they translate to `host.save(...).await.map_or(false, |v| v) == true`;
//!   the error case uses `?` inside an Option-chain so a failed call reads
//!   as `false`, matching the JS `try { return res } catch -> undefined -> falsy`
//!   behaviour of the rquickjs bridge)
//! - `toStr(raw)` -> serde JSON quoted string (sync.js L440)
//! - `+` on Str/OptStr operands -> String concat (JS coercion)
//!
//! Everything else -> TranslateError::Unsupported with a feature tag.

use oxc::ast::ast::RegExpFlags;
use oxc::ast::ast::*;
use oxc::span::GetSpan;

use super::env::{BlockRetCapture, RouteCtx, Scope, VarKind};
use super::error::TranslateError;
use super::jsvalue::{JsType, JsValue, is_rust_identifier, rust_string_lit};
use crate::inline_libraries;

use super::line_of;

mod regex;

mod array_ops;
mod binary;
mod call;
mod chain;
mod conditional;
mod ctor;
mod fill_join;
mod identifier;
mod literal;
mod logical;
mod marshal;
mod method_call;
mod pred;
mod projection;
mod template;
mod template_method;
mod unary;

pub(crate) use self::array_ops::*;
pub(crate) use self::binary::*;
pub(crate) use self::call::*;
pub(crate) use self::chain::*;
use self::conditional::*;
use self::ctor::*;
use self::fill_join::*;
pub(crate) use self::identifier::*;
pub(crate) use self::literal::*;
use self::logical::*;
pub(crate) use self::marshal::*;
use self::method_call::*;
use self::pred::*;
use self::projection::*;
use self::template::*;
use self::template_method::*;
use self::unary::*;

/// Snippet of the expression source text for diagnostics.
/// Rust strict keywords — JS identifiers colliding with these need a raw
/// identifier (`r#type`) when emitted, which the translator only supports
/// for bare references (see `rust_ident`); declarations/assignments with
/// such names make the helper untranslatable for now (`rust_keyword_ident`).
pub(crate) const RUST_STRICT_KEYWORDS: &[&str] = &[
    "as", "async", "await", "box", "break", "const", "continue", "crate", "dyn", "else", "enum",
    "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
    "mut", "pub", "ref", "return", "static", "struct", "super", "trait", "true", "try", "type",
    "unsafe", "use", "where", "while", "yield",
];

/// Escape a JS identifier that collides with a Rust strict keyword into a
/// raw identifier (`type` -> `r#type`). The JS name stays the scope key;
/// only the emitted Rust text is escaped.
///
/// Also renames a JS binding that would SHADOW a JSON chain primitive: the
/// generated file does `use js2rust_bridge::host_bridge::{g, go, gm, u, un,
/// ut, j, w, o};`, so a local called `g` would turn `g(&v, ..)` into a call
/// on a `Value`. `r#g` does not help — raw and non-raw spellings name the
/// SAME symbol — so the name is really changed (`g` -> `g_`, and `g_` ->
/// `g__` on collision). Scope keys stay the JS name, so every reference
/// remaps consistently through this one function.
///
/// Finally, camelCase / PascalCase JS identifiers are NORMALIZED to
/// snake_case (non_snake_case on the generated output was ~2000 warnings,
/// previously suppressed by the crate-root allow): `bizHallPk` ->
/// `biz_hall_pk`. The conversion is skipped when the name has no lowercase
/// letter (UPPER_SNAKE constants like `DAY_MS` map to bridge consts) or no
/// uppercase letter (already snake_case) — and the result is idempotent
/// (a snake_case name converts to itself), so re-spelling a converted name
/// is safe. Scope keys stay the JS name; every declaration and reference
/// goes through this one function, so the mapping is consistent throughout.
pub(crate) fn rust_ident(name: &str) -> String {
    if rust_ident_is_keyword(name) {
        return format!("r#{name}");
    }
    if RESERVED_VALUES.contains(&name) {
        return format!("{name}_");
    }
    let has_lower = name.chars().any(|c| c.is_lowercase());
    let has_upper = name.chars().any(|c| c.is_uppercase());
    let spelled = if has_lower && has_upper {
        crate::symbol_table::snake(name)
    } else {
        name.to_string()
    };
    // `non_snake_case` kill: a JS name carrying DOUBLE underscores
    // (`labelPackageProd__offerId`, the corpus's API-field convention) or an
    // already-snake name with them (`update__date`) emits two consecutive
    // underscores — rustc rejects the spelling. Fold runs on EVERY path
    // (snake() preserves the run), and is idempotent.
    if spelled.contains("__") {
        return spelled.replace("__", "_");
    }
    spelled
}

/// The closure-param spelling for an array-op callback binder: `rust_ident`
/// of the rust name, unless the (already lowered) callback body no longer
/// references it. Constant folding can erase every read of the callback
/// param (`code !== null` on a non-nullable String element folds to
/// `!false`) while the binder still spells the JS name — an unused closure
/// param is a rustc `unused_variables` warning. Binding `_name` is safe:
/// the folded body is the entire emitted callback, so nothing else in it
/// can reference the param, and no caller reads closure params by name.
/// Raw-keyword spellings (`r#type`) keep the plain name — the underscore
/// prefix cannot be glued onto an `r#` spelling. The word scan is the same
/// conservative direction as `body_uses_word`: a string literal containing
/// the word reads as "used", never the reverse.
pub(crate) fn bound_cb_param(rust_param: &str, callback_body: &str) -> String {
    let spelled = rust_ident(rust_param);
    if spelled.starts_with("r#") || crate::rust_translator::body_uses_word(callback_body, &spelled)
    {
        spelled
    } else {
        format!("_{spelled}")
    }
}

/// Value-namespace names the JSON chain primitives occupy in generated code.
///
/// Must stay in sync with the `use` line emitted by
/// `pipeline::explicit_handler_imports`. `S` (the path-segment enum) is
/// deliberately absent: a type name and a local live in different namespaces,
/// so `let S = 1` does not shadow `enum S`, and `S` appears only in the `use`.
pub(crate) const RESERVED_VALUES: &[&str] = &[
    "g", "go", "gm", "u", "un", "ut", "j", "w", "o", "sv", "K", "X",
];

pub(crate) fn rust_ident_is_keyword(name: &str) -> bool {
    RUST_STRICT_KEYWORDS.contains(&name)
}

/// JS builtin objects/functions that appear as free identifier references
/// (member-expression objects like `JSON.parse`, `Math.round`) — not
/// entry-scope captures. The free-ident helper scan whitelists these.
pub(crate) fn is_js_builtin_object(name: &str) -> bool {
    matches!(
        name,
        "JSON"
            | "Math"
            | "Object"
            | "Array"
            | "Date"
            | "Number"
            | "String"
            | "Boolean"
            | "RegExp"
            | "Promise"
            | "Set"
            | "Map"
            | "Error"
            | "parseInt"
            | "parseFloat"
            | "isNaN"
            | "NaN"
            | "Infinity"
            | "encodeURIComponent"
            | "decodeURIComponent"
            | "console"
            | "arguments"
            | "undefined"
    )
}

/// Emit a call to whichever layer owns `rust_name`.
///
/// The target comes from the fn's `[[host.native_functions]]` entry, so this
/// file names no path: it only says *which* builtin and *what* arguments.
/// Three shapes, decided by `layer`:
///
/// - `jsrt`  → `js2rust_bridge::jsrt::date::year(ms, 28800)` (time zone is a
///   config field, spliced in last);
/// - `lib`   → `corpus_lib::save(host, code, input)` (host first; the module is
///   mounted into `gen.rs` by `#[path]`, so the bare name resolves);
/// - `primitive` (default) → `host.save(code, input)`, the trait method.
///
/// Keeping the fallback means the emitter works before a project opts a
/// function into a deeper layer.
/// B2: a plain JS call to a same-file helper whose `[[host.native_functions]]`
/// row says `layer = "lib"` lowers to `corpus_lib::<rust>(host, ..)` — the
/// facade, not `run_fn_dyn`. Arguments marshal per the row's `args` kinds.
/// `None` when `name` is not a lib fn (caller falls through).
///
/// ============================================================================
/// P3-3c-2: transport-row call sites (per-site `<P, R>` monomorphization)
/// ============================================================================
///
/// A transport row's sig is generic (`<P: serde::Serialize, R: serde::
/// DeserializeOwned>` with an `Option<R>` ret): the body physically cannot
/// know either shape, so EVERY call site supplies both (A2). The arm:
///
/// - marshals the non-payload params like any Str/OptStr lib row;
/// - monomorphizes P from the payload expression itself (`null` → `()`,
///   an object literal → a per-site struct synthesized from the literal's
///   own translated properties — registered for the types.rs appendix;
///   identifier payloads are the typed-payload-var class, a later batch);
/// - resolves R through the body-hint scan: the site's bound var → the
///   artifact's `(owner, var)` evidence (guarded by its `await:<row>`
///   source tag); a DISCARDED statement site takes the shared empty
///   struct (R = {}, the pre-registered class); anything the scan did not
///   record (ternary/closure inits, missing evidence, multi-source vars)
///   fails closed with the site spelled.
fn lib_transport_call(
    name: &str,
    f: &crate::host_table::NativeFn,
    call: &CallExpression,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<JsValue>, TranslateError> {
    use crate::host_table::Arg;
    let line = line_of(ctx.source, call.span.start);
    // A bare future (Promise.all argument) has no resolved value in hand —
    // fail closed (the same rule as the S-row boundary path).
    if f.r#async && ctx.future_position.get() {
        return Err(TranslateError::unsupported(
            "lib_transport_future_position",
            format!("L{line}: `{name}` transport call in future position"),
        ));
    }
    // The payload slot: the one `GenSer` position (config-validated).
    let payload_idx = f
        .args
        .iter()
        .position(|a| matches!(a, Arg::GenSer))
        .ok_or_else(|| {
            TranslateError::unsupported(
                "lib_transport_payload_slot",
                format!("L{line}: `{name}` is a transport row without a GenSer arg (config error)"),
            )
        })?;
    let row_js = f.js.unwrap_or_default().to_string();

    // Non-payload params: every transport row in the corpus is
    // `(name: &str, <payload>)` — marshal Str/OptStr exactly like the
    // ordinary facade path; other Arg kinds fail closed until one exists.
    let mut parts: Vec<String> = Vec::with_capacity(call.arguments.len());
    let mut payload: Option<TransportPayload> = None;
    for (i, a) in call.arguments.iter().enumerate() {
        if i == payload_idx {
            let Some(expr) = a.as_expression() else {
                return Err(TranslateError::unsupported(
                    "lib_transport_arg_form",
                    format!("L{line}: `{name}` payload is not a plain expression"),
                ));
            };
            payload = Some(transport_payload_arg(&row_js, expr, call, ctx, scope)?);
            continue;
        }
        let Some(expr) = a.as_expression() else {
            return Err(TranslateError::unsupported(
                "lib_transport_arg_form",
                format!("L{line}: `{name}` argument {i} is not a plain expression"),
            ));
        };
        match f.args.get(i) {
            Some(Arg::Str) | Some(Arg::OptStr) => {
                let v = translate_expr(expr, ctx, scope)?;
                let s = v.coerce_str().ok_or_else(|| {
                    TranslateError::unsupported(
                        "lib_transport_arg_type",
                        format!(
                            "L{line}: `{name}` arg {i} is {}, a string is marshalled",
                            v.ty.name()
                        ),
                    )
                })?;
                parts.push(v.coerced_str_arg(s));
            }
            other => {
                return Err(TranslateError::unsupported(
                    "lib_transport_arg_form",
                    format!(
                        "L{line}: `{name}` arg {i} marshals as {other:?} — only Str/OptStr \
                         non-payload params are defined on transport rows"
                    ),
                ));
            }
        }
    }
    // An OMITTED payload slot (or an explicit `null`) is the unit payload —
    // serde serializes `()` as JSON null, exactly JS's
    // `JSON.stringify(null)` shape in the golang body.
    let payload = match payload {
        Some(p) => p,
        None => TransportPayload {
            p_ty: "()".to_string(),
            arg: "&()".to_string(),
        },
    };

    // R: the scan recorded this site's binding (or its discarded shape).
    let r_ty = match ctx.transport_site_state(call.span.start) {
        crate::rust_translator::env::TransportSiteState::Var(var) => {
            let r = ctx.transport_r_of(&var).ok_or_else(|| {
                TranslateError::unsupported(
                    "lib_transport_r_evidence",
                    format!(
                        "L{line}: `{name}` site var `{}` has no (owner, var) R evidence \
                         (multi-source or unrecorded reads)",
                        var
                    ),
                )
            })?;
            // The types.rs appendix only emits COMPLETE structs — an
            // incomplete R fails HERE, at its site, not at the types.rs
            // append stage. The shared empty-R structs (P3-3c-2) are the
            // exception: the transport appendix renders them, the
            // artifact's field tables never carry them.
            if crate::boundary_sig::boundary_field_table(&r).is_none()
                && !crate::boundary_sig::is_transport_empty(&r)
            {
                return Err(TranslateError::unsupported(
                    "lib_transport_r_incomplete",
                    format!("L{line}: `{name}` R struct `{r}` is incomplete in the artifact"),
                ));
            }
            r
        }
        crate::rust_translator::env::TransportSiteState::Discarded => {
            crate::boundary_sig::ensure_transport_empty(&row_js)
        }
        crate::rust_translator::env::TransportSiteState::Unknown => {
            return Err(TranslateError::unsupported(
                "lib_transport_site_unscanned",
                format!(
                    "L{line}: `{name}` site was not recorded by the body scan \
                     (ternary/closure initializer shape)"
                ),
            ));
        }
    };

    let mut all_args = parts;
    all_args.push(payload.arg);
    let mut call_code = crate::host_table::lib_call(f.rust, &all_args).ok_or_else(|| {
        TranslateError::unsupported(
            "lib_transport_call",
            format!("L{line}: `{name}` is not a lib-layer entry"),
        )
    })?;
    // The turbofish rides the path (the `lib_emit::` prefix rewriter keeps
    // everything after the fn name, so the marker survives the switch):
    // `lib_emit::golang::<P, R>(host, name, &payload)`.
    if let Some(pos) = call_code.find('(') {
        call_code.insert_str(pos, &format!("::<{}, {}>", payload.p_ty, r_ty));
    } else {
        return Err(TranslateError::unsupported(
            "lib_transport_call",
            format!("L{line}: `{name}` lib_call shape missing argument list"),
        ));
    }
    // The call rides the try-aware fallible lowering (CalleeErr::Platform
    // — a transport error is a platform business string the catch reads as
    // `{"message": ..}`, the same channel the Value-domain predecessor
    // used): plain `.await?` outside a try, the catch-bound `match` inside.
    let call_code = fallible_call(ctx, call_code, CalleeErr::PlatformJson);
    Ok(Some(JsValue::new(call_code, JsType::OptStruct)))
}

/// P3-3c-2: the transport interceptor for the AWAITED dispatch lane
/// ([`crate::rust_translator::expr::marshal::translate_await_expr`]'s
/// `awaited_host_call` arm). The facade's own arm runs under the
/// `fn_lookup` lane (`lib_facade_call`); both lanes dispatch the same JS
/// calls, so a flipped row must answer typed in both. `Ok(None)` = the
/// name is not a flipped transport row (the ordinary Value-domain
/// marshalling continues).
pub(crate) fn try_transport_awaited(
    name: &str,
    call: &CallExpression,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<JsValue>, TranslateError> {
    use crate::host_table::{Layer, native_fn_by_js};
    let Some(f) = native_fn_by_js(name) else {
        return Ok(None);
    };
    if f.layer != Layer::Lib || !f.ret_transport {
        return Ok(None);
    }
    lib_transport_call(name, f, call, ctx, scope)
}

/// One transport payload's monomorphization (see [`lib_transport_call`]).
struct TransportPayload {
    p_ty: String,
    arg: String,
}

/// The payload slot of a transport row: `null` → the unit, an object
/// LITERAL → a per-site struct synthesized from the literal's own
/// translated properties, an IDENTIFIER → the whole-literal local the
/// decl path claimed as its artifact struct (P3-3c-2). Anything else
/// (spreads, member chains) fails closed.
fn transport_payload_arg(
    row_js: &str,
    expr: &Expression<'_>,
    call: &CallExpression,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<TransportPayload, TranslateError> {
    let line = line_of(ctx.source, call.span.start);
    if matches!(expr, Expression::NullLiteral(_)) {
        return Ok(TransportPayload {
            p_ty: "()".to_string(),
            arg: "&()".to_string(),
        });
    }
    // P3-3c-2 (ident payloads): a plain-identifier payload is the
    // CLAIM class — the body's own whole-literal local. The decl path
    // already bound it to its artifact struct (or failed there with a
    // classified error, which stops translation before this arm ever
    // runs); here the binding must answer, and its def joins the
    // transport-def appendix (+ reference closure) once per process.
    if let Expression::Identifier(ident) = expr {
        let js = ident.name.as_str();
        let Some(_row) = ctx.transport_payload_row_of(js) else {
            return Err(TranslateError::unsupported(
                "lib_transport_payload_form",
                format!(
                    "L{line}: `{row_js}` payload `{js}` was not claimed by the body scan \
                     (the site shape reaches the payload through a conditional/closure)"
                ),
            ));
        };
        let Some(crate::rust_translator::env::VarKind::PayloadStruct { name: ps }) =
            scope.lookup(js)
        else {
            return Err(TranslateError::unsupported(
                "lib_transport_payload_form",
                format!(
                    "L{line}: `{row_js}` payload `{js}` is bound as {:?} — its decl \
                     did not claim the payload struct (whole-literal construction only)",
                    scope.lookup(js)
                ),
            ));
        };
        let ps = ps.clone();
        // Invariant: when the artifact HAS an (owner, var) local, the decl
        // bound exactly its struct — a divergence is an internal
        // inconsistency (both resolve through the same installed table),
        // fail loudly.
        let owner = ctx.owner_fn.borrow().clone();
        match crate::boundary_sig::boundary_local_origin(&owner, js) {
            Some(origin) => {
                // A plain claim binds exactly the artifact's struct; a
                // per-binding VIEW (multi-literal: the union struct is two
                // branches' different endpoints) binds the view name and
                // records the association — accepted here, evidence checked
                // against the merged (superset) struct.
                let view_of = ctx.payload_site_view_of(ps.as_str());
                if origin.struct_name != ps
                    && view_of.as_deref() != Some(origin.struct_name.as_str())
                {
                    return Err(TranslateError::unsupported(
                        "lib_transport_payload_evidence",
                        format!(
                            "L{line}: `{row_js}` payload `{js}` evidence names {} but the \
                             binding names {ps}",
                            origin.struct_name
                        ),
                    ));
                }
                if crate::boundary_sig::boundary_field_table(&origin.struct_name).is_none() {
                    return Err(TranslateError::unsupported(
                        "lib_transport_payload_evidence",
                        format!(
                            "L{line}: `{row_js}` payload struct {} is incomplete in the artifact",
                            origin.struct_name
                        ),
                    ));
                }
                // A plain claim's def closes over the artifact table; a
                // registered view already carries its own field map.
                if origin.struct_name == ps {
                    register_payload_def_closure(&ps);
                }
            }
            // P3-3c-2 (nested payloads): an owner the artifact never
            // registered (a nested fn body — the symbol table/inference only
            // carries top-level fns) has no (owner, var) evidence to match.
            // The decl claimed the payload from the SAME translation unit's
            // whole literal and registered the def tree as it built it; the
            // binding IS the evidence here. A missing registration is the
            // internal inconsistency (the decl always registers before the
            // call site sees the binding).
            None => {
                if !crate::boundary_sig::transport_payload_registered(&ps) {
                    return Err(TranslateError::unsupported(
                        "lib_transport_payload_evidence",
                        format!(
                            "L{line}: `{row_js}` payload `{js}` binding names {ps} but no \
                             scope-literal def was registered for it"
                        ),
                    ));
                }
            }
        }
        return Ok(TransportPayload {
            p_ty: ps,
            arg: format!("&{}", ctx.rust_name(js)),
        });
    }
    let Expression::ObjectExpression(obj) = expr else {
        return Err(TranslateError::unsupported(
            "lib_transport_payload_form",
            format!(
                "L{line}: `{row_js}` payload is not a literal/null/identifier — \
                 spreads and member chains are not claimable payload shapes"
            ),
        ));
    };
    // File slug (unique per file, slug-stable) + the row js name + the
    // call span: unique for the site, deterministic across runs.
    let p_name = format!(
        "S_{}_{}_p{}",
        crate::symbol_table::module_slug(&ctx.rel_path),
        row_js,
        call.span.start
    );
    let pl = PayloadLit {
        ctx,
        scope,
        row_js,
        line: line as u32,
    };
    let (_fields, literal) = payload_literal_struct(obj, &p_name, &pl)?;
    Ok(TransportPayload {
        p_ty: p_name,
        arg: format!("&{literal}"),
    })
}

/// The shared context of one payload-literal synthesis: the row + the
/// diagnostic line, threaded through the recursion ('src is the ctx's
/// source-data lifetime, 'b the borrow of ctx/scope itself — RouteCtx is
/// invariant over 'src, so the two stay separate).
struct PayloadLit<'src, 'b> {
    ctx: &'b RouteCtx<'src>,
    scope: &'b Scope,
    row_js: &'b str,
    line: u32,
}

/// P3-3c-2 (literal payloads, recursive): synthesize one P struct from an
/// object literal and return its literal expression. Nested object literals
/// and object-array elements recurse into their OWN structs (registered
/// under the parent's name + the field ident, span-unique by construction);
/// every leaf rides the scalar ownership table. The whole tree registers
/// into the transport-def appendix as it is built.
fn payload_literal_struct(
    obj: &oxc::ast::ast::ObjectExpression<'_>,
    name: &str,
    pl: &PayloadLit<'_, '_>,
) -> Result<(std::collections::BTreeMap<String, String>, String), TranslateError> {
    use oxc::ast::ast::{ObjectPropertyKind, PropertyKey};
    let PayloadLit { row_js, line, .. } = *pl;
    let mut fields = std::collections::BTreeMap::new();
    let mut inits = Vec::new();
    for prop in obj.properties.iter() {
        let p = match prop {
            ObjectPropertyKind::ObjectProperty(p) => p,
            ObjectPropertyKind::SpreadProperty(_) => {
                return Err(TranslateError::unsupported(
                    "lib_transport_payload_form",
                    format!("L{line}: `{row_js}` payload literal carries a spread"),
                ));
            }
        };
        let key = match &p.key {
            PropertyKey::StaticIdentifier(id) => id.name.to_string(),
            PropertyKey::StringLiteral(s) => s.value.to_string(),
            PropertyKey::NumericLiteral(n) => n.value.to_string(),
            _ => {
                return Err(TranslateError::unsupported(
                    "lib_transport_payload_form",
                    format!("L{line}: `{row_js}` payload key is not static"),
                ));
            }
        };
        // Identical policy to every boundary struct definition (CJK verbatim,
        // keyword `r#`, sanitize + rename) — and the initializer uses the
        // SAME ident, so wire key and Rust field stay in lockstep.
        let (ident, _attrs) = crate::boundary_emit::field_ident(&key);
        let (ty, code) = payload_literal_field(&p.value, name, &key, &ident, pl)?;
        fields.insert(key, ty);
        inits.push(format!("{ident}: {code}"));
    }
    crate::boundary_sig::register_transport_payload(name, fields.clone());
    let literal = format!("{name} {{ {} }}", inits.join(", "));
    Ok((fields, literal))
}

/// P3-3c-2 (nested payloads): the scope-literal claim's construction entry —
/// a whole object literal declared in the CURRENT translation unit whose
/// owner the artifact never registered (a nested fn body: the symbol table
/// and the inference both stop at top-level fns). Field typing and the def/// tree come from the shared literal recursion (translate_expr leaves), so
/// exactly the same fail-closed leaf rules apply as at the inline sites.
pub(crate) fn payload_literal_from_local(
    obj: &oxc::ast::ast::ObjectExpression<'_>,
    struct_name: &str,
    ctx: &RouteCtx,
    scope: &Scope,
    row_js: &str,
    line: u32,
) -> Result<String, TranslateError> {
    let pl = PayloadLit {
        ctx,
        scope,
        row_js,
        line,
    };
    let (_fields, literal) = payload_literal_struct(obj, struct_name, &pl)?;
    Ok(literal)
}

/// P3-3c-2 (multi-literal payloads): the per-BINDING view of a merged
/// `(owner, var)` artifact struct. When the whole-literal claim fails
/// coverage because the artifact struct is the UNION of several
/// block-scoped bindings (`let params = {..}` in two branches, feeding
/// two DIFFERENT endpoints — equal var names never describe one wire),
/// THIS binding's literal still owns its own keys at the merged table's
/// tys: fields the literal spells lift exactly like the whole-literal
/// claim (artifact ty + the json-leaf backstop), fields it does not
/// spell are absent (the other binding owns them), and a key beyond the
/// merged union types by the inline-literal rule. The def registers
/// under the span-unique site name; the emitter's ident arm accepts the
/// binding through the recorded view association.
/// spelling (the artifact's `Obj(S_..)` is its own notation —
/// `owned_rust_ty` is the shared converter).
#[allow(clippy::too_many_arguments)]
pub(crate) fn payload_literal_site_view(
    obj: &oxc::ast::ast::ObjectExpression<'_>,
    merged_name: &str,
    site_name: &str,
    completions: &std::collections::BTreeSet<String>,
    ctx: &RouteCtx,
    scope: &Scope,
    row_js: &str,
    line: u32,
) -> Result<String, TranslateError> {
    use oxc::ast::ast::{ObjectPropertyKind, PropertyKey};
    let Some(merged) = crate::boundary_sig::boundary_field_table(merged_name) else {
        return Err(TranslateError::unsupported(
            "payload_evidence_incomplete",
            format!("struct {merged_name} is not a complete boundary struct"),
        ));
    };
    let pl = PayloadLit {
        ctx,
        scope,
        row_js,
        line,
    };
    let mut fields: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    let mut inits: Vec<String> = Vec::new();
    for prop in obj.properties.iter() {
        let p = match prop {
            ObjectPropertyKind::ObjectProperty(p) => p,
            ObjectPropertyKind::SpreadProperty(_) => {
                return Err(TranslateError::unsupported(
                    "payload_decl_form",
                    format!("`{site_name}` view literal carries a spread"),
                ));
            }
        };
        let key = match &p.key {
            PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
            PropertyKey::StringLiteral(s) => Some(s.value.to_string()),
            PropertyKey::NumericLiteral(n) => Some(n.value.to_string()),
            _ => None,
        };
        let Some(key) = key else {
            return Err(TranslateError::unsupported(
                "payload_decl_form",
                format!("`{site_name}` view literal key is not static"),
            ));
        };
        if p.shorthand {
            return Err(TranslateError::unsupported(
                "payload_decl_form",
                format!("`{site_name}` view literal field `{key}` is shorthand"),
            ));
        }
        let (ident, _attrs) = crate::boundary_emit::field_ident(&key);
        let (ty, code) = match merged.get(&key) {
            // The merged table's ty is THIS binding's evidence too — the
            // union's field slot was fed by this very literal's member.
            // Registered in RUST spelling (the artifact's `Obj(S_..)` is
            // its own notation — `owned_rust_ty` is the shared converter).
            Some(field_ty) => {
                let v = translate_expr(&p.value, ctx, scope)?;
                let lifted = payload_lift(&p.value, &v, field_ty, site_name, &key, ctx, scope)?;
                let rust_ty = match crate::boundary_emit::owned_rust_ty(field_ty, site_name) {
                    Ok(t) => t,
                    Err(e) => {
                        return Err(TranslateError::unsupported(
                            "payload_view_ty",
                            format!(
                                "`{site_name}`.{key} field ty `{field_ty}` has no Rust \
                                 spelling ({})",
                                e.reason
                            ),
                        ));
                    }
                };
                (rust_ty, lifted)
            }
            // A key beyond the union: the inline-literal rule (typed by the
            // value's own translation, same as every inline payload site).
            None => payload_literal_field(&p.value, site_name, &key, &ident, &pl)?,
        };
        fields.insert(key, ty);
        inits.push(format!("{ident}: {code}"));
    }
    // P3-3c-2 (completing writes): the static keys this body writes onto
    // the payload AFTER the declaration (`sendsms.message = ..`). A write
    // may be conditional — the value may never land — so a completing
    // field is Option-wrapped over the merged ty's core (None until the
    // write runs); its referenced structs join the closure so types.rs
    // carries their defs.
    let mut closure_refs: Vec<String> = Vec::new();
    for key in completions {
        if fields.contains_key(key) {
            continue; // the literal initialized it; a later write just lifts
        }
        let Some(art_ty) = merged.get(key) else {
            return Err(TranslateError::unsupported(
                "payload_completing_write_unknown",
                format!(
                    "`{site_name}`.{key} is written after the declaration but the merged \
                     struct carries no such field (a dynamic-only key)"
                ),
            ));
        };
        let core_art = art_ty
            .strip_prefix("Option<")
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or(art_ty.as_str());
        let rust_core = match crate::boundary_emit::owned_rust_ty(core_art, site_name) {
            Ok(t) => t,
            Err(e) => {
                return Err(TranslateError::unsupported(
                    "payload_view_ty",
                    format!(
                        "`{site_name}`.{key} core ty `{core_art}` has no Rust spelling ({})",
                        e.reason
                    ),
                ));
            }
        };
        let (ident, _attrs) = crate::boundary_emit::field_ident(key);
        crate::boundary_sig::shape_refs(
            &crate::boundary_sig::Shape::parse(core_art),
            &mut closure_refs,
            "",
        );
        fields.insert(key.clone(), format!("Option<{rust_core}>"));
        inits.push(format!("{ident}: None"));
    }
    for r in closure_refs {
        register_payload_def_closure(&r);
    }
    crate::boundary_sig::register_transport_payload(site_name, fields);
    Ok(format!("{site_name} {{ {} }}", inits.join(", ")))
}

/// One literal payload field: the leaf type + initializer code. Nested
/// object literals and arrays synthesize their own shapes — a json-typed
/// NON-literal leaf (a dynamic read the inference did not type) stays a
/// classified failure, never a Value bridge.
fn payload_literal_field(
    expr: &Expression<'_>,
    parent_name: &str,
    key: &str,
    field_ident: &str,
    pl: &PayloadLit<'_, '_>,
) -> Result<(String, String), TranslateError> {
    let PayloadLit {
        ctx,
        scope,
        row_js,
        line,
    } = *pl;
    // Nested object literal -> its own struct, named after the parent + the
    // field (`r#` cannot compose into a struct name — strip the prefix;
    // CJK idents compose verbatim).
    if let Expression::ObjectExpression(nested) = expr {
        let nname = format!("{}_{}", parent_name, field_ident.trim_start_matches("r#"));
        let (_, lit) = payload_literal_struct(nested, &nname, pl)?;
        return Ok((nname, lit));
    }
    // Array literal: string-shaped elements -> Vec<String>; object-literal
    // elements -> Vec<struct> (every element must key-match — one element
    // with extra/missing keys is a shape the struct cannot carry); empty ->
    // Vec<String> (`[]` serializes identically).
    if let Expression::ArrayExpression(arr) = expr {
        if arr.elements.is_empty() {
            return Ok(("Vec<String>".to_string(), "vec![]".to_string()));
        }
        if arr.elements.iter().all(|e| {
            e.as_expression()
                .is_some_and(|e| matches!(e, Expression::ObjectExpression(_)))
        }) {
            let ename = format!(
                "{}_{}_elem",
                parent_name,
                field_ident.trim_start_matches("r#")
            );
            // Key-set uniformity: every element must spell the SAME static
            // keys (a heterogeneous array is a shape one struct cannot
            // carry — fail closed instead of silently dropping keys).
            let key_set = |o: &oxc::ast::ast::ObjectExpression<'_>| -> Option<Vec<String>> {
                let mut ks = Vec::new();
                for p in o.properties.iter() {
                    let p = match p {
                        ObjectPropertyKind::ObjectProperty(p) => p,
                        ObjectPropertyKind::SpreadProperty(_) => return None,
                    };
                    ks.push(match &p.key {
                        PropertyKey::StaticIdentifier(id) => id.name.to_string(),
                        PropertyKey::StringLiteral(s) => s.value.to_string(),
                        PropertyKey::NumericLiteral(n) => n.value.to_string(),
                        _ => return None,
                    });
                }
                ks.sort();
                Some(ks)
            };
            let mut elems = Vec::new();
            let mut reference_keys: Option<Vec<String>> = None;
            for el in arr.elements.iter() {
                let Some(Expression::ObjectExpression(o)) = el.as_expression() else {
                    unreachable!("element census checked object literals");
                };
                let ks = key_set(o).ok_or_else(|| {
                    TranslateError::unsupported(
                        "lib_transport_payload_field",
                        format!(
                            "L{line}: `{row_js}` payload field `{key}` array element \
                             carries a spread or computed key"
                        ),
                    )
                })?;
                match &reference_keys {
                    None => reference_keys = Some(ks),
                    Some(want) if *want == ks => {}
                    Some(_) => {
                        return Err(TranslateError::unsupported(
                            "lib_transport_payload_field",
                            format!(
                                "L{line}: `{row_js}` payload field `{key}` array elements \
                                 disagree on their key sets — one struct cannot carry the array"
                            ),
                        ));
                    }
                }
                let (_, lit) = payload_literal_struct(o, &ename, pl)?;
                // The shared element struct registered first-wins: a second
                // element with the same keys produces the same def.
                elems.push(lit);
            }
            return Ok((
                format!("Vec<{ename}>"),
                format!("vec![{}]", elems.join(", ")),
            ));
        }
        // String-shaped elements (Str / OptStr): Vec<String>. The per-
        // element translate below is the single source — a census that
        // swallowed errors would let a failing element slide into the
        // mixed-shape error instead of its real cause.
        let mut elems = Vec::new();
        for el in arr.elements.iter() {
            let Some(el) = el.as_expression() else {
                return Err(TranslateError::unsupported(
                    "lib_transport_payload_field",
                    format!("L{line}: `{row_js}` payload field `{key}` array carries a spread"),
                ));
            };
            let v = translate_expr(el, ctx, scope)?;
            let code = match v.ty {
                JsType::Str => format!("({}).to_string()", v.code),
                JsType::OptStr => format!("({}).unwrap_or_default()", v.code),
                other => {
                    return Err(TranslateError::unsupported(
                        "lib_transport_payload_field",
                        format!(
                            "L{line}: `{row_js}` payload field `{key}` array element is {} \
                             — string-shaped and uniform-object arrays are the supported \
                             elements",
                            other.name()
                        ),
                    ));
                }
            };
            elems.push(code);
        }
        return Ok((
            "Vec<String>".to_string(),
            format!("vec![{}]", elems.join(", ")),
        ));
    }
    // Scalar leaf: the same ownership table as always.
    let v = translate_expr(expr, ctx, scope)?;
    match &v.ty {
        JsType::OptStr => Ok((
            "Option<String>".to_string(),
            format!("({}).clone()", v.code),
        )),
        JsType::Str => Ok(("String".to_string(), format!("({}).to_string()", v.code))),
        JsType::Num => Ok(("i64".to_string(), unwrap_arg_parens(&v.code).to_string())),
        JsType::OptNum => Ok(("Option<i64>".to_string(), format!("({}).clone()", v.code))),
        JsType::Bool => Ok(("bool".to_string(), unwrap_arg_parens(&v.code).to_string())),
        JsType::Float => Ok(("f64".to_string(), unwrap_arg_parens(&v.code).to_string())),
        other => {
            // P3-3c-2 (ident-leaf authority): an identifier whose artifact
            // local carries a scalar-family ty answers with THAT ty — the
            // inference's judgement of this very expression, the same
            // 12/N whole-literal rule extended to the inline table (no
            // merged field record exists to consult here). The guards ride
            // `lift_json_leaf` verbatim: a POSITIVE incompatible kind (an
            // array against text) is a divergence and stays closed.
            if let Expression::Identifier(id) = expr {
                let owner = ctx.owner_fn.borrow().clone();
                if let Some(local_ty) =
                    crate::boundary_sig::boundary_local_ty(&owner, id.name.as_str())
                {
                    let shape = crate::boundary_sig::Shape::parse(&local_ty);
                    let core_scalar = matches!(
                        &shape,
                        crate::boundary_sig::Shape::Scalar(_)
                            | crate::boundary_sig::Shape::Opt(_)
                            | crate::boundary_sig::Shape::Arr(_)
                    );
                    if core_scalar {
                        let code =
                            lift_json_leaf(expr, &v, &shape, &local_ty, parent_name, key, ctx)?;
                        return Ok((local_ty, code));
                    }
                }
            }
            Err(TranslateError::unsupported(
                "lib_transport_payload_field",
                format!(
                    "L{line}: `{row_js}` payload field `{key}` is a non-literal {other} — the \
                     inference has no shape for it (a dynamic read or container local)",
                    other = other.name()
                ),
            ))
        }
    }
}

/// P3-3c-2 (ident payloads): the construction evidence of a payload local —
/// the artifact's `(owner, var)` local must be a NON-Option `Obj(S_..)`
/// tagged `literal:object` whose struct is COMPLETE. Every other shape is a
/// classified rejection (the flip's iteration classes: conditional
/// construction, helper builders, incomplete fields), never a Value bridge.
pub(crate) fn payload_claim_struct(name: &str, ctx: &RouteCtx) -> Result<String, TranslateError> {
    let owner = ctx.owner_fn.borrow().clone();
    let Some(origin) = crate::boundary_sig::boundary_local_origin(&owner, name) else {
        return Err(TranslateError::unsupported(
            "payload_evidence",
            format!(
                "`{name}` has no (owner, var) artifact local — not an Obj-typed \
                 construction under `{owner}`"
            ),
        ));
    };
    if origin.source != "literal:object" {
        return Err(TranslateError::unsupported(
            "payload_evidence",
            format!(
                "`{name}` is `{}`-constructed{} — only whole object \
                 literals are claimable",
                origin.source,
                // (the parenthesized words keep this off the emitter-ledger
                // arm scanner: bare-ident string literals at line starts
                // read as dispatch arms there)
                if origin.optional {
                    " (an Option-typed, conditionally-built local)"
                } else {
                    " (a non-literal builder)"
                }
            ),
        ));
    }
    if crate::boundary_sig::boundary_field_table(&origin.struct_name).is_none() {
        return Err(TranslateError::unsupported(
            "payload_evidence_incomplete",
            format!(
                "`{name}` struct {} is incomplete in the artifact (un-typed fields)",
                origin.struct_name
            ),
        ));
    }
    Ok(origin.struct_name)
}

/// P3-3c-2 (ident payloads): the DECL side of the claim — translate the
/// payload local's own object literal AS the artifact struct's literal.
/// Whole-literal construction only: the literal's keys must cover the
/// struct's field set exactly (missing = a completing write the claim
/// cannot type; extra = a key the struct does not carry), every value
/// lifts into its field's Rust type (scalar via the shared lift primitive,
/// nested object literals recurse, `Vec<String>` from string-literal
/// arrays). Any divergence is a classified error, never a Value fallback.
pub(crate) fn payload_struct_literal(
    obj: &oxc::ast::ast::ObjectExpression<'_>,
    struct_name: &str,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<String, TranslateError> {
    use oxc::ast::ast::{ObjectPropertyKind, PropertyKey};
    let Some(fields) = crate::boundary_sig::boundary_field_table(struct_name) else {
        return Err(TranslateError::unsupported(
            "payload_evidence_incomplete",
            format!("struct {struct_name} is not a complete boundary struct"),
        ));
    };
    // The literal's properties: plain, statically-keyed, no shorthand.
    let mut props: Vec<(&oxc::ast::ast::ObjectProperty<'_>, String)> = Vec::new();
    for p in obj.properties.iter() {
        let p = match p {
            ObjectPropertyKind::ObjectProperty(p) => p,
            ObjectPropertyKind::SpreadProperty(_) => {
                return Err(TranslateError::unsupported(
                    "payload_decl_form",
                    format!("`{struct_name}` literal carries a spread"),
                ));
            }
        };
        let key = match &p.key {
            PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
            PropertyKey::StringLiteral(s) => Some(s.value.to_string()),
            PropertyKey::NumericLiteral(n) => Some(n.value.to_string()),
            _ => None,
        };
        let Some(key) = key else {
            return Err(TranslateError::unsupported(
                "payload_decl_form",
                format!("`{struct_name}` literal key is not static"),
            ));
        };
        if p.shorthand {
            return Err(TranslateError::unsupported(
                "payload_decl_form",
                format!("`{struct_name}` literal field `{key}` is shorthand"),
            ));
        }
        props.push((p, key));
    }
    // Coverage, both directions.
    let mut missing: Vec<&String> = Vec::new();
    for key in fields.keys() {
        if !props.iter().any(|(_, k)| k == key) {
            missing.push(key);
        }
    }
    let mut extra: Vec<&String> = Vec::new();
    for (_, k) in &props {
        if !fields.contains_key(k) {
            extra.push(k);
        }
    }
    if !missing.is_empty() || !extra.is_empty() {
        return Err(TranslateError::unsupported(
            "payload_decl_coverage",
            format!(
                "`{struct_name}` whole-literal claim failed — missing: {}, extra: {} \
                 (a completing write or a key beyond the struct is the iteration class)",
                missing
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                extra
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    // Per field: lift the property value into the field's Rust type.
    let mut parts: Vec<String> = Vec::with_capacity(fields.len());
    for (key, field_ty) in &fields {
        let (ident, _) = crate::boundary_emit::field_ident(key);
        let (p, _) = props
            .iter()
            .find(|(_, k)| k == key)
            .expect("coverage checked above");
        let v = translate_expr(&p.value, ctx, scope)?;
        let lifted = payload_lift(&p.value, &v, field_ty, struct_name, key, ctx, scope)?;
        parts.push(format!("{ident}: {lifted}"));
    }
    Ok(format!(
        "{struct_name} {{\n        {}\n    }}",
        parts.join(",\n        ")
    ))
}

/// One payload field's value: nested object literals recurse into their
/// inner struct (`Obj(S_n)` / `Option<Obj(S_n)>>`); string arrays build a
/// `Vec<String>`; scalars ride the shared lift primitive.
pub(crate) fn payload_lift(
    expr: &Expression<'_>,
    v: &JsValue,
    field_ty: &str,
    for_struct: &str,
    key: &str,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<String, TranslateError> {
    use crate::boundary_sig::{ScalarKind, Shape};
    let shape = Shape::parse(field_ty);
    let lifted = match (&shape, expr) {
        (Shape::Struct(inner), Expression::ObjectExpression(nested)) => {
            Some(payload_struct_literal(nested, inner, ctx, scope)?)
        }
        (Shape::Opt(inner), Expression::ObjectExpression(nested))
            if matches!(**inner, Shape::Struct(_)) =>
        {
            let Shape::Struct(inner) = &**inner else {
                unreachable!("guard above")
            };
            Some(format!(
                "Some({})",
                payload_struct_literal(nested, inner, ctx, scope)?
            ))
        }
        (Shape::Arr(inner), Expression::ArrayExpression(arr))
            if matches!(**inner, Shape::Scalar(ScalarKind::Str)) =>
        {
            let mut elems = Vec::with_capacity(arr.elements.len());
            for el in arr.elements.iter() {
                let Some(el) = el.as_expression() else {
                    return Err(TranslateError::unsupported(
                        "payload_field_lift",
                        format!("`{for_struct}`.{key} array carries a spread"),
                    ));
                };
                let ev = translate_expr(el, ctx, scope)?;
                match ev.ty {
                    JsType::Str => elems.push(format!("{}.to_string()", ev.code)),
                    JsType::OptStr => elems.push(format!("{}.unwrap_or_default()", ev.code)),
                    other => {
                        return Err(TranslateError::unsupported(
                            "payload_field_lift",
                            format!(
                                "`{for_struct}`.{key} element is {} — Vec<String> from \
                                 string-shaped elements only",
                                other.name()
                            ),
                        ));
                    }
                }
            }
            Some(format!("vec![{}]", elems.join(", ")))
        }
        // Option-wrapped string array: `Vec<String>` inside Option.
        (Shape::Opt(inner), Expression::ArrayExpression(arr))
            if matches!(**inner, Shape::Arr(ref le)
                if matches!(**le, Shape::Scalar(ScalarKind::Str))) =>
        {
            Some(format!(
                "Some({})",
                el_arr_lift(arr, for_struct, key, ctx, scope)?
            ))
        }
        _ => None,
    };
    if let Some(code) = lifted {
        return Ok(code);
    }
    // Scalar fields: the same ownership table as the per-site P literal
    // path (`transport_payload_arg`) — a `Str` JsValue may be a BARE
    // `&str` literal (`"09"`), so a String field always `.to_string()`s.
    let ok = match (&shape, &v.ty) {
        (Shape::Scalar(ScalarKind::Str), JsType::Str) => Some(format!("({}).to_string()", v.code)),
        (Shape::Scalar(ScalarKind::Str), JsType::OptStr) => {
            Some(format!("({}).unwrap_or_default()", v.code))
        }
        (Shape::Opt(inner), JsType::Str) if matches!(**inner, Shape::Scalar(ScalarKind::Str)) => {
            Some(format!("Some(({}).to_string())", v.code))
        }
        (Shape::Opt(inner), JsType::OptStr)
            if matches!(**inner, Shape::Scalar(ScalarKind::Str)) =>
        {
            Some(format!("({}).clone()", v.code))
        }
        (Shape::Scalar(ScalarKind::I64), JsType::Num) => Some(v.code.clone()),
        (Shape::Scalar(ScalarKind::I64), JsType::OptNum) => {
            Some(format!("({}).unwrap_or(0)", v.code))
        }
        (Shape::Opt(inner), JsType::Num) if matches!(**inner, Shape::Scalar(ScalarKind::I64)) => {
            Some(format!("Some({})", v.code))
        }
        (Shape::Opt(inner), JsType::OptNum)
            if matches!(**inner, Shape::Scalar(ScalarKind::I64)) =>
        {
            Some(format!("({}).clone()", v.code))
        }
        (Shape::Scalar(ScalarKind::F64), JsType::Float) => Some(v.code.clone()),
        (Shape::Scalar(ScalarKind::Bool), JsType::Bool) => Some(v.code.clone()),
        _ => None,
    };
    if let Some(code) = ok {
        return Ok(code);
    }
    lift_json_leaf(expr, v, &shape, field_ty, for_struct, key, ctx)
}

/// P3-3c-2 (json-leaf backstop): the whole-literal CLAIM already proved
/// the artifact struct complete, and every field's ty IS the inference's
/// judgement of this very expression — `bind_literal_fields` flows the
/// literal value into the field, one-way. When the translate side still
/// carries the value as a json local or computed expr (a helper-ret id,
/// a const-map dynamic read) the scalar table refuses not because the
/// corpus lacks the shape but because the translate side never
/// re-derived it: extract the typed leaf from the emitted Value under
/// the artifact's authority.
///
/// Two classes stay closed. An identifier whose artifact local records
/// a POSITIVE incompatible kind is a divergence (the field's ty did not
/// come from this value — ascribing the field's scalar to it would be a
/// guess). And a `Vec<Value>` against a scalar field (routes/69: an
/// array payload against the weak-string default's `Option<String>`) is
/// an array/text mismatch — `as_str()` would null every element, a
/// silent wire corruption.
fn lift_json_leaf(
    expr: &Expression<'_>,
    v: &JsValue,
    shape: &crate::boundary_sig::Shape,
    field_ty: &str,
    for_struct: &str,
    key: &str,
    ctx: &RouteCtx,
) -> Result<String, TranslateError> {
    use crate::boundary_sig::{ScalarKind, Shape};
    let closed = |detail: String| Err(TranslateError::unsupported("payload_field_lift", detail));

    // Identifier cross-check: prove the artifact's own record of this
    // local agrees with the field (either side may carry the Option).
    if let Expression::Identifier(id) = expr {
        let owner = ctx.owner_fn.borrow().clone();
        if let Some(local_ty) = crate::boundary_sig::boundary_local_ty(&owner, id.name.as_str()) {
            let local = Shape::parse(&local_ty);
            if !core_kinds_agree(shape, &local) {
                return closed(format!(
                    "`{for_struct}`.{key} value `{}` is `{local_ty}` in the artifact but \
                     the field says `{field_ty}` — a divergence stays closed",
                    id.name.as_str()
                ));
            }
        }
    }

    let c = format!("({})", unwrap_outer_parens(&v.code));
    let out = match (shape, &v.ty) {
        (Shape::Scalar(ScalarKind::Str), JsType::Json) => {
            format!("{c}.as_str().unwrap_or_default().to_string()")
        }
        (Shape::Opt(inner), JsType::Json) if matches!(**inner, Shape::Scalar(ScalarKind::Str)) => {
            format!("{c}.as_str().map(str::to_string)")
        }
        (Shape::Scalar(ScalarKind::I64), JsType::Json) => format!("{c}.as_i64().unwrap_or(0)"),
        (Shape::Opt(inner), JsType::Json) if matches!(**inner, Shape::Scalar(ScalarKind::I64)) => {
            format!("{c}.as_i64()")
        }
        (Shape::Scalar(ScalarKind::F64), JsType::Json) => format!("{c}.as_f64().unwrap_or(0.0)"),
        (Shape::Opt(inner), JsType::Json) if matches!(**inner, Shape::Scalar(ScalarKind::F64)) => {
            format!("{c}.as_f64()")
        }
        (Shape::Scalar(ScalarKind::Bool), JsType::Json) => {
            format!("{c}.as_bool().unwrap_or(false)")
        }
        (Shape::Opt(inner), JsType::Json) if matches!(**inner, Shape::Scalar(ScalarKind::Bool)) => {
            format!("{c}.as_bool()")
        }
        // A Vec<Value> local feeding a string-array field: element-wise
        // extraction (a stray non-string drops — the displayable-text
        // convention).
        (Shape::Arr(inner), JsType::JsonVec)
            if matches!(**inner, Shape::Scalar(ScalarKind::Str)) =>
        {
            format!(
                "{c}.iter().filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<String>>()"
            )
        }
        (Shape::Opt(inner), JsType::JsonVec)
            if matches!(
                **inner,
                Shape::Arr(ref le) if matches!(**le, Shape::Scalar(ScalarKind::Str))
            ) =>
        {
            format!(
                "Some({c}.iter().filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<String>>())"
            )
        }
        _ => {
            return closed(format!(
                "`{for_struct}`.{key} value is {} — not liftable into {field_ty}",
                v.ty.name()
            ));
        }
    };
    Ok(out)
}

/// Two shapes agree for the json-leaf backstop when their Option-stripped
/// cores are the same scalar family (either side may carry the Option) or
/// both arrays. Everything else — an array against a scalar, a struct
/// against text — is a divergence.
fn core_kinds_agree(a: &crate::boundary_sig::Shape, b: &crate::boundary_sig::Shape) -> bool {
    use crate::boundary_sig::Shape;
    let mut a = a;
    while let Shape::Opt(inner) = a {
        a = inner;
    }
    let mut b = b;
    while let Shape::Opt(inner) = b {
        b = inner;
    }
    match (a, b) {
        (Shape::Scalar(x), Shape::Scalar(y)) => x == y,
        (Shape::Arr(_), Shape::Arr(_)) => true,
        _ => false,
    }
}

/// `vec![<string elements>]` for an array literal (shared by the bare and
/// Option-wrapped Vec<String> payload arms).
fn el_arr_lift(
    arr: &oxc::ast::ast::ArrayExpression<'_>,
    for_struct: &str,
    key: &str,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<String, TranslateError> {
    let mut elems = Vec::with_capacity(arr.elements.len());
    for el in arr.elements.iter() {
        let Some(el) = el.as_expression() else {
            return Err(TranslateError::unsupported(
                "payload_field_lift",
                format!("`{for_struct}`.{key} array carries a spread"),
            ));
        };
        let ev = translate_expr(el, ctx, scope)?;
        match ev.ty {
            JsType::Str => elems.push(format!("{}.to_string()", ev.code)),
            JsType::OptStr => elems.push(format!("{}.unwrap_or_default()", ev.code)),
            other => {
                return Err(TranslateError::unsupported(
                    "payload_field_lift",
                    format!(
                        "`{for_struct}`.{key} element is {} — Vec<String> from string-shaped \
                         elements only",
                        other.name()
                    ),
                ));
            }
        }
    }
    Ok(format!("vec![{}]", elems.join(", ")))
}

/// P3-3c-2 (ident payloads): register the claim's struct definition (and
/// everything it references, transitively) into the transport-def appendix
/// — the per-site P structs rendered into types.rs at the end of codegen.
/// The tables are the artifact's own (installed process-wide), mapped to
/// Rust field types by the shared definition emitter. First registration
/// wins; a struct also defined by the projection layer (an inference-reused
/// facet) is skipped at render time by the types.rs `already` set.
pub(crate) fn register_payload_def_closure(struct_name: &str) {
    fn go(name: &str, visited: &mut Vec<String>) {
        if visited.iter().any(|v| v == name) {
            return;
        }
        visited.push(name.to_string());
        let Some(fields) = crate::boundary_sig::boundary_field_table(name) else {
            return;
        };
        let mut rust_fields = std::collections::BTreeMap::new();
        let mut refs = Vec::new();
        for (k, ty) in &fields {
            if let Ok(t) = crate::boundary_emit::owned_rust_ty(ty, name) {
                rust_fields.insert(k.clone(), t);
            }
            crate::boundary_sig::shape_refs(&crate::boundary_sig::Shape::parse(ty), &mut refs, "");
        }
        crate::boundary_sig::register_transport_payload(name, rust_fields);
        // A complete table's references are complete too (the recursive
        // demotion guarantees it); walk them in table order.
        let mut ordered: Vec<String> = refs;
        ordered.sort();
        ordered.dedup();
        for r in ordered {
            go(&r, visited);
        }
    }
    let mut visited = Vec::new();
    go(struct_name, &mut visited);
}

fn lib_facade_call(
    name: &str,
    call: &CallExpression,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Option<JsValue>, TranslateError> {
    use crate::host_table::{Arg, Layer, Ret, native_fn_by_js};
    let Some(f) = native_fn_by_js(name) else {
        return Ok(None);
    };
    if f.layer != Layer::Lib {
        return Ok(None);
    }
    // P3-3c-2: a transport row (`<P: Serialize, R: DeserializeOwned>`)
    // monomorphizes at EVERY call site — its own arm, before the ordinary
    // marshalling (a `GenSer` payload position has no Value form).
    if f.ret_transport {
        return lib_transport_call(name, f, call, ctx, scope);
    }
    let mut parts = Vec::with_capacity(call.arguments.len());
    for (i, a) in call.arguments.iter().enumerate() {
        let Some(expr) = a.as_expression() else {
            return Err(TranslateError::unsupported(
                "lib_facade_arg_form",
                format!(
                    "L{}: `{name}` argument is not a plain expression",
                    line_of(ctx.source, call.span.start)
                ),
            ));
        };
        let v = translate_expr(expr, ctx, scope)?;
        // JsonLit is a TEXT boundary: the callee's sig takes `&str` holding
        // serialized JSON (`java`/`golang`/`cancel` — same lowering as the
        // host-call path's ArgMarshal::JsonLit). Only `JsonProj` crosses as
        // a `&serde_json::Value` reference.
        let code = match f.args.get(i) {
            Some(Arg::Str) | Some(Arg::OptStr) => {
                let s = v.coerce_str().ok_or_else(|| {
                    TranslateError::unsupported(
                        "lib_facade_arg_type",
                        format!(
                            "L{}: `{name}` arg {i} is {}, a string is marshalled",
                            line_of(ctx.source, call.span.start),
                            v.ty.name()
                        ),
                    )
                })?;
                // coerced_str_arg: literals / borrowed refs (&str lib
                // params, `code`) / &str-shaped coercions pass BARE —
                // the old unconditional `&({s})` re-borrowed references
                // (clippy needless_borrow on the generated output).
                // Owned-String coercions (Num/Bool display, join) keep
                // the load-bearing `&String` -> `&str` borrow.
                v.coerced_str_arg(s)
            }
            Some(Arg::JsonLit) => {
                if v.ty == JsType::Json {
                    // `&{}.to_string()` — a postfix chain serializes bare;
                    // a binary / cast / block keeps exactly one layer.
                    format!("&{}.to_string()", method_recv(&v.code))
                } else {
                    format!(
                        "&serde_json::to_string(&{}).unwrap_or_else(|_| \"null\".to_string())",
                        v.to_json_value()
                    )
                }
            }
            // Numeric params cross by VALUE (`seconds: i64`). The marshal
            // tag says how the JS side expresses it (a plain number or the
            // optional-absent sentinel), not that it should be JSON-wrapped.
            // 4b: an `Option<i64>` sig param (R46-derived lib sig) takes the
            // value WRAPPED — the unwrap_or(0) default applies inside.
            Some(Arg::Num) | Some(Arg::OptNum) => {
                let want_opt = matches!(f.args.get(i), Some(Arg::OptNum))
                    && f.param_opt.get(i).copied().unwrap_or(false);
                let inner = match v.ty {
                    // Call-argument slot: a self-parenthesized binary
                    // (`(day(now, 0) + 1)`) drops its needless layer.
                    JsType::Num => unwrap_arg_parens(&v.code).to_string(),
                    JsType::OptNum => {
                        if want_opt {
                            v.code.trim().to_string()
                        } else {
                            format!("{}.unwrap_or(0)", method_recv(&v.code))
                        }
                    }
                    other => {
                        return Err(TranslateError::unsupported(
                            "lib_facade_arg_type",
                            format!(
                                "L{}: `{name}` arg {i} is {}, a number is marshalled",
                                line_of(ctx.source, call.span.start),
                                other.name()
                            ),
                        ));
                    }
                };
                if want_opt {
                    format!("Some({inner})")
                } else {
                    inner
                }
            }
            // N25: f64 params — i64 locals cast, floats pass through. The
            // cast binds tighter than any operator, so the cast value
            // needs its own layer only when it is an if/match/block.
            Some(Arg::Float) => match v.ty {
                JsType::Num => {
                    let t = v.code.trim();
                    if is_num_literal(t) {
                        format!("{t}_f64")
                    } else if t.starts_with("if ") || t.starts_with("match ") || t.starts_with('{')
                    {
                        format!("({}) as f64", t)
                    } else {
                        format!("{} as f64", t)
                    }
                }
                JsType::Float => unwrap_arg_parens(&v.code).to_string(),
                JsType::OptNum => format!("{}.unwrap_or(0) as f64", method_recv(&v.code)),
                other => {
                    return Err(TranslateError::unsupported(
                        "lib_facade_arg_type",
                        format!(
                            "L{}: `{name}` arg {i} is {}, an f64 is marshalled",
                            line_of(ctx.source, call.span.start),
                            other.name()
                        ),
                    ));
                }
            },
            Some(Arg::Bool) | Some(Arg::OptBool) => match v.ty {
                JsType::Bool => unwrap_arg_parens(&v.code).to_string(),
                other => {
                    return Err(TranslateError::unsupported(
                        "lib_facade_arg_type",
                        format!(
                            "L{}: `{name}` arg {i} is {}, a bool is marshalled",
                            line_of(ctx.source, call.span.start),
                            other.name()
                        ),
                    ));
                }
            },
            // JsonProj-shaped params pass by reference; a non-Value leaf
            // renders first (the sig takes `&serde_json::Value`).
            Some(Arg::JsonOwned) => {
                // N20e: the callee's sig takes the Value BY VALUE
                // (`mut obj: serde_json::Value` — it mutates its own copy
                // and returns it; routes/30 only consumes the return).
                // Clone at the boundary — JS object-aliasing is not
                // observable for the corpus call sites that use this tag.
                if v.ty == JsType::Json {
                    format!("{}.clone()", method_recv(&v.code))
                } else {
                    unwrap_arg_parens(&v.to_json_value()).to_string()
                }
            }
            // S3d pilot: a flipped struct param. The js argument renders to
            // its owned Value form first (the same materialization the
            // JsonOwned arm uses; the route `extra` Value local borrows
            // directly), then deserializes with the all-Option default —
            // a wrong-shape argument reads as an all-None struct, exactly
            // what JS member reads on a non-object yield (undefined ->
            // each guard's fallback).
            Some(Arg::StructRef) => {
                let Some(s) = f
                    .param_structs
                    .iter()
                    .find(|(idx, _)| *idx == i)
                    .map(|(_, s)| *s)
                    .filter(|s| !s.is_empty())
                else {
                    return Err(TranslateError::unsupported(
                        "lib_facade_param_struct",
                        format!(
                            "L{}: `{name}` arg {i} is a StructRef slot with no struct name — \
                             an internal inconsistency (the row's param_structs list is \
                             index-aligned to its args)",
                            line_of(ctx.source, call.span.start),
                        ),
                    ));
                };
                let owned = match expr {
                    // The route `extra` binding is a plain Value local typed
                    // Any by the identifier path (P2-d's opaque law);
                    // to_json_value would silently Null it — clone the
                    // local's own value.
                    Expression::Identifier(id)
                        if matches!(scope.lookup(id.name.as_str()), Some(VarKind::Extra)) =>
                    {
                        format!("{}.clone()", ctx.rust_name(id.name.as_str()))
                    }
                    _ => v.to_json_value(),
                };
                format!(
                    "&serde_json::from_value::<{s}>({}).unwrap_or_default()",
                    unwrap_arg_parens(&owned)
                )
            }
            _ => {
                // JsonProj/JsonRef-shaped params cross by reference. P0-4a:
                // an `Option<&serde_json::Value>` sig param (filterParams
                // `obj`, the R46-style Option shell on a Json arg) takes the
                // reference WRAPPED in Some(..) — same contract as the
                // OptNum wrap above.
                let base = if v.ty == JsType::Json {
                    format!("&{}", method_recv(&v.code))
                } else if let Expression::Identifier(id) = expr {
                    // P0-4b: a bare PROJECTION reference (`order` passed
                    // whole into sampleAIOfferList, routes/4) is typed Any
                    // by the identifier path (the bare-projection-is-opaque
                    // M1 law) — `to_json_value` would collapse it to Null
                    // and silently drop the struct. Serialize at the
                    // boundary instead, the same conversion the helper
                    // dispatch args (`to_value(&order)`) use.
                    if matches!(
                        scope.lookup(id.name.as_str()),
                        Some(VarKind::Projection { .. })
                    ) {
                        // `&{order}`: the struct local stays live after the
                        // call (later member reads) — to_value takes it by
                        // reference, the same shape the helper dispatch
                        // args use.
                        format!(
                            "&serde_json::to_value(&{}).unwrap_or(serde_json::Value::Null)",
                            ctx.rust_name(id.name.as_str())
                        )
                    } else if matches!(scope.lookup(id.name.as_str()), Some(VarKind::Extra)) {
                        // P2-d: the route `extra` binding is a plain
                        // `serde_json::Value` local (`from_str(_extra)`);
                        // the bare identifier is typed Any (the same opaque
                        // law as above), so `to_json_value` would pass Null
                        // and silently drop the payload. Borrow the local
                        // directly — the by-reference Value form the sig
                        // asks for.
                        format!("&{}", ctx.rust_name(id.name.as_str()))
                    } else {
                        format!("&{}", method_recv(&v.to_json_value()))
                    }
                } else {
                    format!("&{}", method_recv(&v.to_json_value()))
                };
                if f.param_opt.get(i).copied().unwrap_or(false) {
                    format!("Some({base})")
                } else {
                    base
                }
            }
        };
        parts.push(code);
    }
    // P0-3: a JS call site that OMITS trailing lib-fn params
    // (`await getAIOfferList(code, order)` — ai_offer_list.js drops
    // `productAicode`; routes/118 `getAIOfferList(code)` drops `order`
    // too, and ai.js's body then falls back through `order || await
    // load(..)`). The carriers are the falsy zero values of the slot's
    // OWN type: "" for a Str slot (the body's `x || fallback` guards
    // treat "" and undefined identically) and `Value::Null` for the
    // by-reference Value slots (undefined's Value carrying — the same
    // convention the OptJson binding materialization established in
    // P0-4a). The TEXT-bus slots (JsonLit/Json — `&str` holding
    // serialized JSON) have no honest static spelling of "absent" —
    // fail-closed rather than guessed.
    while parts.len() < f.args.len() {
        match f.args[parts.len()] {
            Arg::Str | Arg::OptStr => parts.push("\"\"".to_string()),
            Arg::JsonRef | Arg::JsonProj => parts.push("&serde_json::Value::Null".to_string()),
            Arg::JsonOwned => parts.push("serde_json::Value::Null".to_string()),
            other => {
                return Err(TranslateError::unsupported(
                    "lib_facade_omitted_arg",
                    format!(
                        "L{}: `{name}` omits trailing param {} (an {:?} slot); only Str (\"\") and by-ref Value (Null) slots carry the JS omitted-argument falsy default",
                        line_of(ctx.source, call.span.start),
                        parts.len(),
                        other,
                    ),
                ));
            }
        }
    }
    let call_code = crate::host_table::lib_call(f.rust, &parts).ok_or_else(|| {
        TranslateError::unsupported(
            "lib_facade_call",
            format!(
                "L{}: `{name}` is not a lib-layer entry",
                line_of(ctx.source, call.span.start)
            ),
        )
    })?;
    let call_code = if f.r#async && !ctx.future_position.get() {
        format!("{call_code}.await?")
    } else {
        call_code
    };
    // P3-3b: a boundary-struct ret row answers `Option<S_..>` — the value
    // crosses TYPED; the binding (decl/assign) declares the boundary slot
    // and every field consumer reads through the BoundaryStruct chain arm.
    // A future-position call (a bare future feeding Promise.all) has no
    // resolved value in hand — fail closed until a corpus site needs it.
    if !f.ret_boundary_struct.is_empty() {
        if f.r#async && !ctx.future_position.get() {
            return Ok(Some(JsValue::new(call_code, JsType::OptStruct)));
        }
        return Err(TranslateError::unsupported(
            "lib_facade_boundary_future",
            format!(
                "L{}: `{name}` boundary-struct return in future position",
                line_of(ctx.source, call.span.start)
            ),
        ));
    }
    let ty = match f.ret {
        Ret::Bool => JsType::Bool,
        Ret::Num => JsType::Num,
        Ret::Str => JsType::Str,
        Ret::OptStr => JsType::OptStr,
        Ret::Json => JsType::Json,
        Ret::VecStr => JsType::VecStr,
        // P0-4b: `Option<Vec<String>>` — the binding lowers to the
        // OptStrArr local kind, so `x?.length` / `(x || []).includes(s)`
        // consumers read it null-safely (routes/4 aiOfferList?.length).
        Ret::OptVecStr => JsType::OptStrArr,
        // S1b: an optional number (`Option<i64>`, JSDoc `number|null`) —
        // the binding declares a VarKind::OptNum local and `.map_or` /
        // `unwrap_or` consumers read it null-safely, same as OptStr.
        Ret::OptNum => JsType::OptNum,
        // A `Result<(), String>` lib fn (config ret_from_sig maps the `()`
        // payload to Unit — updateRealPullTime / updateOrderPushAi).
        // Falling to Json made the await-statement sink emit
        // `let _ = <call>.await?;` — a ()-valued binding, clippy
        // let_unit_value — instead of the bare call statement. Unit-typed,
        // the statement position emits `<call>.await?;` directly; value
        // position can no longer compile a () into a Json sink, which is
        // exactly the fail-closed shape (no corpus site reads these).
        Ret::Unit => JsType::Unit,
        _ => JsType::Json,
    };
    Ok(Some(JsValue::new(call_code, ty)))
}

pub(crate) fn layer_call(rust_name: &str, args: &[String]) -> String {
    // Call-argument slots: both the jsrt and lib emitters substitute the
    // parts verbatim into `name(args, ...)`, so a self-parenthesized
    // binary / block argument drops its needless layer here (one
    // central strip; the host fallback below no longer needs its own).
    let args: Vec<String> = args
        .iter()
        .map(|a| unwrap_arg_parens(a).to_string())
        .collect();
    if let Some(call) = crate::host_table::jsrt_call(rust_name, &args) {
        return call;
    }
    if let Some(call) = crate::host_table::lib_call(rust_name, &args) {
        return call;
    }
    format!(
        "host.{}({})",
        rust_name,
        args.iter()
            .map(|a| unwrap_outer_parens(a))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn snippet<'a>(ctx: &RouteCtx<'a>, expr: &Expression<'_>) -> String {
    let text = expr.span().source_text(ctx.source);
    let line = line_of(ctx.source, expr.span().start);
    format!("L{}: {}", line, text)
}

fn unsupported(feature: &str, ctx: &RouteCtx, expr: &Expression) -> TranslateError {
    TranslateError::unsupported(feature, snippet(ctx, expr))
}

/// Strip ONE balanced pair of outer parentheses, if the string starts with
/// '(' and ends with the MATCHING ')'. Unlike trim/strip, this never eats
/// parens that belong to inner calls like `... .cloned()`.
pub(crate) fn strip_outer_parens(s: &str) -> &str {
    let t = s.trim();
    if !(t.starts_with('(') && t.ends_with(')')) {
        return t;
    }
    let bytes = t.as_bytes();
    let mut depth: i32 = 0;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    // The first '(' is closed at position i. A true outer
                    // pair closes only at the very last byte.
                    return if i == bytes.len() - 1 {
                        &t[1..bytes.len() - 1]
                    } else {
                        t
                    };
                }
            }
            _ => {}
        }
    }
    t
}

/// Repeatedly strip fully-wrapping balanced outer parentheses - emission
/// chains stack several defensive layers, and consumers at whole-expression
/// positions (if/while conditions, call arguments, return values, bare
/// initializers) can safely drop all of them. Keeps the final layer when
/// what it wraps starts with '{': a block expression stays parseable in
/// those positions only while parenthesized.
pub(crate) fn unwrap_outer_parens(s: &str) -> &str {
    let mut cur = s.trim();
    loop {
        let next = strip_outer_parens(cur);
        if next.len() == cur.len() || next.starts_with('{') {
            return cur;
        }
        cur = next;
    }
}

/// Strip fully-wrapping balanced outer parens for an ARGUMENT-slot or
/// whole-initializer position, where a BARE block stays parseable
/// (`f(host, { let v = x; v })`, `let y = { .. }.method()` — verified
/// against rustc). Unlike [`unwrap_outer_parens`], a leading block does
/// NOT keep its layer: `f(({ block }))` and `f(({ block }.m() - 1))`
/// both lower to the bare form.
pub(crate) fn unwrap_arg_parens(s: &str) -> &str {
    let mut cur = s.trim();
    loop {
        let next = strip_outer_parens(cur);
        if next.len() == cur.len() {
            return cur;
        }
        cur = next;
    }
}

/// Unwrap balanced outer parens for an if/while CONDITION slot (the
/// clippy `unnecessary parentheses around \`if\` condition` family).
/// Same balanced strip as [`unwrap_outer_parens`], but keeps the layer
/// when the inner text is an if-expression: a bare `if` expression is
/// not a valid condition operand in the rustc grammar, so the parens
/// are load-bearing (clippy never flags them there).
pub(crate) fn unwrap_cond_parens(s: &str) -> &str {
    let stripped = unwrap_outer_parens(s);
    let t = stripped.trim_start();
    if t.starts_with("if ") || t.starts_with("if(") {
        s
    } else {
        stripped
    }
}

/// Statement-position emission of a Unit value: strip the redundant ROOT
/// block braces when the whole emission is a single `{ ... }` group.
///
/// The method-call emitters (mc_add / mc_splice / mc_set, the JSON-chain
/// push) wrap multi-statement bodies in an outer block so the code stays a
/// legal EXPRESSION (callback bodies, `||` operands, sequence elements).
/// In STATEMENT position the same braces are a clippy
/// `unnecessary_operation` site, so this drops them: the inner statements
/// sit directly in the enclosing scope, and the `__`-prefixed temporaries
/// shadow legally (the corpus has no `__` identifiers — reserved prefix).
///
/// Root-block detection is lexical, not textual: the code must tokenize
/// (proc-macro2) to EXACTLY one brace group, which handles raw strings,
/// `{{` format escapes and lifetimes that defeat a naive brace counter.
/// The inner text is sliced from the original string — comments and
/// spacing survive verbatim; only the outer two bytes are removed.
/// Returns None when the code is not a root block (the caller keeps the
/// braces: the block is load-bearing wherever the value is an operand).
pub(crate) fn strip_root_unit_block(code: &str) -> Option<&str> {
    let ts: proc_macro2::TokenStream = code.parse().ok()?;
    let mut it = ts.into_iter();
    match (it.next(), it.next()) {
        (Some(proc_macro2::TokenTree::Group(g)), None)
            if g.delimiter() == proc_macro2::Delimiter::Brace => {}
        _ => return None,
    }
    let t = code.trim();
    // The lone brace group spans the entire trimmed text, so slicing off
    // the first/last byte keeps the inner content exactly as emitted.
    let inner = t[1..t.len() - 1].trim();
    if inner.is_empty() {
        // An empty block would reduce to a bare `;` statement — keep the
        // (never-taken) braces rather than trade one lint for another.
        None
    } else {
        Some(inner)
    }
}

/// B6b: join two if-condition codes with `&&` (the collapsed
/// `if (A) { if (B) { .. } }` form). An operand containing a TOP-LEVEL
/// `||` keeps a parenthesizing layer — `(a || b) && c` — because the
/// `&&` binds tighter and would otherwise re-associate the condition
/// (a load-bearing layer clippy never flags). Anything else joins bare
/// (no unused-parens layer).
pub(crate) fn and_join_conditions(a: &str, b: &str) -> String {
    let wa = wrap_if_top_level_or(a);
    let wb = wrap_if_top_level_or(b);
    format!("{wa} && {wb}")
}

fn wrap_if_top_level_or(s: &str) -> String {
    let t = s.trim();
    if has_top_level_or(t) {
        format!("({t})")
    } else {
        t.to_string()
    }
}

/// Depth-0 `||` scan (outside parens and string literals), for the
/// condition join above.
fn has_top_level_or(s: &str) -> bool {
    let b = s.as_bytes();
    let mut depth: i32 = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b'"' => {
                // Skip a normal string literal (an `||` inside quotes is
                // text, not a disjunction).
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'r' if i + 2 < b.len() && b[i + 1] == b'#' && b[i + 2] == b'"' => {
                // Skip a raw string `r#".."#`.
                i += 3;
                while i + 1 < b.len() && !(b[i] == b'"' && b[i + 1] == b'#') {
                    i += 1;
                }
                i += 1;
            }
            b'|' if depth == 0 && i + 1 < b.len() && b[i + 1] == b'|' => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

/// Is `s` a bare POSTFIX CHAIN (identifier / string literal / field /
/// method / index segments, balanced brackets) that can take a trailing
/// `.method()` or a prefix unary `!` WITHOUT a parenthesizing layer?
/// Anything else — a depth-0 operator, a cast, an if/match/block, an
/// integer literal (`1.to_string()` does not lex), unbalanced brackets —
/// needs the layer. String-literal contents are skipped (a key like
/// `"a + b"` is not an operator).
pub(crate) fn is_bare_postfix_receiver(s: &str) -> bool {
    let t = s.trim();
    let b = t.as_bytes();
    if b.is_empty() {
        return false;
    }
    // Numeric literal heads need the layer (`1.to_string()` lexes as a
    // float); ident / string / borrow heads parse bare.
    let head = b[0];
    if !(head.is_ascii_alphabetic() || head == b'_' || head == b'"' || head == b'&') {
        return false;
    }
    // A leading borrow is fine (`&v.len()` borrows the method result).
    let start = if head == b'&' { 1 } else { 0 };
    let mut depth = 0i32;
    let mut in_str = false;
    let mut i = start;
    while i < b.len() {
        let c = b[i];
        if in_str {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'(' | b'[' => depth += 1,
            b')' | b']' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            // Blocks / closures never take a bare postfix slot.
            b'{' | b'}' => return false,
            // A top-level operator needs the layer; the same bytes inside
            // brackets (generic / call / index positions) are fine.
            b'+' | b'-' | b'*' | b'/' | b'%' | b'=' | b'!' | b'|' | b'<' | b'>' if depth == 0 => {
                return false;
            }
            _ => {}
        }
        i += 1;
    }
    // Top-level keywords (a cast, an if/match expression) also need the
    // layer: `x as f64.len()` / `if a { 1 }.len()` do not parse as intended.
    !in_str && depth == 0 && !t.contains(" as ") && !t.contains(" else ")
}

/// Render `code` as a METHOD-RECEIVER expression: clippy `unused_parens`
/// flags a needless parenthesizing layer around a postfix chain, but a
/// layer is load-bearing around an operator / cast / if / block / integer
/// literal. Strip every balanced outer layer, then keep exactly one
/// layer when the remainder is not a bare postfix chain; an already
/// single-layered form (`(x) as f64`, `({ ... })`) passes verbatim.
pub(crate) fn method_recv(code: &str) -> String {
    let s = unwrap_outer_parens(code);
    if is_bare_postfix_receiver(s) {
        s.to_string()
    } else if s.starts_with('(') && s.ends_with(')') && strip_outer_parens(s).starts_with('{') {
        // unwrap_outer_parens kept the load-bearing layer around a block
        // (`({ ... })`): it is already exactly one layer — pass verbatim.
        s.to_string()
    } else {
        format!("({})", s)
    }
}

/// Render JS `!code`: the operand's balanced outer layers are needless
/// around a postfix chain (`!v.is_null()`, unary binds looser than a
/// method call), but load-bearing around a comparison / binary. Same
/// strip-one-decision as [`method_recv`], prefixed with `!`.
pub(crate) fn neg_bare(code: &str) -> String {
    let s = unwrap_outer_parens(code);
    if is_bare_postfix_receiver(s) {
        format!("!{}", s)
    } else {
        format!("!({})", s)
    }
}

/// B5c: true when the fragment is a bare Rust numeric literal —
/// `10`, `-1`, `3.14`, `1e5` (a leading digit; at most one `.`; at
/// most one exponent with an optional sign). A cast on such a
/// fragment is `unnecessary_cast` on the output; the typed-literal
/// form (`30_f64`) carries the type directly. Anything else (hex,
/// `_`, method calls, ident chains) is rejected.
pub(crate) fn is_num_literal(s: &str) -> bool {
    let t = s.trim();
    let body = t.strip_prefix('-').unwrap_or(t);
    let cs: Vec<char> = body.chars().collect();
    if cs.is_empty() || !cs[0].is_ascii_digit() {
        return false;
    }
    let mut saw_dot = false;
    let mut saw_exp = false;
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c.is_ascii_digit() {
            // digits
        } else if c == '.' && !saw_dot && !saw_exp {
            saw_dot = true;
        } else if (c == 'e' || c == 'E') && !saw_exp {
            saw_exp = true;
            if i + 1 < cs.len() && (cs[i + 1] == '+' || cs[i + 1] == '-') {
                i += 1;
            }
            if i + 1 >= cs.len() || !cs[i + 1].is_ascii_digit() {
                return false;
            }
        } else {
            return false;
        }
        i += 1;
    }
    true
}

/// B5d pass 3: true when the fragment is a bare Rust numeric literal
/// that is provably non-negative (a leading digit, no leading minus).
/// Such a literal never drops below 0, so `({lit}).max(0)` is the
/// identity — dropping the clamp is behaviour-equivalent and removes
/// `never_smaller_than_zero` on the output.
pub(crate) fn is_nonneg_literal(s: &str) -> bool {
    let t = s.trim();
    is_num_literal(t) && !t.starts_with('-')
}

/// B5c: `{int}_i64` — the [`JsValue::num`] big-literal suffix (beyond
/// i32 the unsuffixed literal trips `overflowing_literals`). A cast on
/// such a fragment swaps the suffix instead of stacking one.
fn strip_i64_suffix(s: &str) -> Option<&str> {
    let t = s.trim();
    t.strip_suffix("_i64").filter(|base| is_num_literal(base))
}

/// B5c: the bare `{} as f64` cast slot — a bare numeric literal (plain
/// or `_i64`-suffixed) goes to the typed-literal form instead
/// (`30_f64`, clippy unnecessary_cast on the output); every other
/// fragment keeps today's exact emission text (behaviour freeze).
pub(crate) fn as_f64(frag: &str) -> String {
    if let Some(base) = strip_i64_suffix(frag) {
        return format!("{base}_f64");
    }
    if is_num_literal(frag) {
        format!("{}_f64", frag.trim())
    } else {
        format!("{} as f64", frag)
    }
}

/// B5c: the `({} as f64)` cast-then-paren slot (strict-eq / parse
/// compare families) — literal goes to the typed form, everything
/// else keeps its exact paren layer.
pub(crate) fn as_f64_paren(frag: &str) -> String {
    if let Some(base) = strip_i64_suffix(frag) {
        return format!("{base}_f64");
    }
    if is_num_literal(frag) {
        format!("{}_f64", frag.trim())
    } else {
        format!("({} as f64)", frag)
    }
}

/// B5c: the `({}) as f64` paren-then-cast slot (lib_facade /
/// marshal / lib_fn float arms) — literal goes to the typed form,
/// everything else keeps its exact shape.
pub(crate) fn as_f64_wrapped(frag: &str) -> String {
    if let Some(base) = strip_i64_suffix(frag) {
        return format!("{base}_f64");
    }
    if is_num_literal(frag) {
        format!("{}_f64", frag.trim())
    } else {
        format!("({}) as f64", frag)
    }
}

/// B5c: the bare `{} as usize` cast slot — a NON-NEGATIVE bare
/// integer literal goes to the typed-literal form (`16_usize`); a
/// negative value keeps the cast (the wrap-around semantics of a
/// negative `as usize` must stay explicit). Never applied to
/// [`crate::rust_translator::expr::chain::dynamic_key_code`] output,
/// whose consumers detect the literal `as usize` marker.
pub(crate) fn as_usize(frag: &str) -> String {
    let t = frag.trim();
    if let Some(base) = strip_i64_suffix(t) {
        if !base.starts_with('-') {
            return format!("{base}_usize");
        }
    }
    if is_num_literal(t) && !t.starts_with('-') {
        format!("{t}_usize")
    } else {
        format!("{} as usize", frag)
    }
}

/// B5c: the `({}) as usize` paren-then-cast slot (repeat / nth
/// emissions) — same literal rule as [`as_usize`], everything else
/// keeps its exact shape.
pub(crate) fn as_usize_wrapped(frag: &str) -> String {
    let t = frag.trim();
    if let Some(base) = strip_i64_suffix(t) {
        if !base.starts_with('-') {
            return format!("{base}_usize");
        }
    }
    if is_num_literal(t) && !t.starts_with('-') {
        format!("{t}_usize")
    } else {
        format!("({}) as usize", frag)
    }
}

/// B5c: the `({}) as i64` paren-then-cast slot (the reduce fold
/// initializer) — a plain literal goes to the typed form, an
/// `_i64`-suffixed literal already carries the type, everything
/// else keeps its exact shape.
pub(crate) fn as_i64_wrapped(frag: &str) -> String {
    let t = frag.trim();
    if strip_i64_suffix(t).is_some() {
        return t.to_string();
    }
    if is_num_literal(t) {
        format!("{t}_i64")
    } else {
        format!("({}) as i64", frag)
    }
}

/// B5d: an index-0 access on a Vec-typed receiver reads the FIRST
/// element — clippy get_first on the output (`v.get(0)` -> `v.first()`).
/// Every other index keeps today's exact `.get(N)` text, and a
/// serde_json::Value receiver (which has no `first`) never reaches
/// this helper. `first()` and `get(0)` both yield `Option<&T>`, so the
/// surrounding adapters are untouched.
pub(crate) fn vec_index_access(i: i64) -> String {
    if i == 0 {
        "first()".to_string()
    } else {
        format!("get({i})")
    }
}

/// B5d: [`vec_index_access`] for sites that hold a pre-rendered index
/// string (the `.at()` literal, the leading-index payload) — the
/// exact text `"0"` is the only convertible shape.
pub(crate) fn vec_index_access_str(index: &str) -> String {
    if index == "0" {
        "first()".to_string()
    } else {
        format!("get({index})")
    }
}

/// B5d pass 2: the return-value `Ok` wrapper. A fragment that IS a
/// bare fallible async call (`host.call(...).await?`, `helper(...)`.
/// `.await?`) has its `?` unwrap to exactly the enclosing fn's result
/// type — clippy verified that match by firing needless_question_mark
/// on the emitted `Ok(x?.await?)`. The pre-`?` expression IS the return
/// value, so drop both the `Ok` and the `?`. A COMPOSITE ending in
/// `.await?` (`saveStep && save(...).await?`, `a + b.await?`) is NOT
/// touched — the `?` applies to the last call but the `Ok` wraps the
/// WHOLE expression, so only the bare-call form is convertible (the
/// census 113 are all bare calls). Every other fragment keeps today's
/// exact `Ok(..)` wrap. (A mismatch would be a compile error the
/// census errors==250 gate catches.)
pub(crate) fn ok_or_passthrough(frag: &str, js_err: bool) -> String {
    let t = frag.trim();
    if is_bare_await_call(t) {
        let passthrough = t[..t.len() - 1].to_string();
        if js_err {
            // M3 tail: the stripped `?` WAS the channel converter; reinstall
            // it as a map_err so a String-channel callee (host/layer call)
            // lands in the fn's JsError tail. A callee already on JsError
            // converts by identity (`From<T> for T`).
            format!("{passthrough}.map_err(js2rust_bridge::JsError::from)")
        } else {
            passthrough
        }
    } else {
        format!("Ok({frag})")
    }
}

/// True when the fragment is exactly `<call>.await?` — no top-level
/// binary/unary compound operator in the receiver (a top-level `&&`,
/// `||`, comparison or arithmetic would make the `?` apply to only the
/// last call while `Ok` wraps the whole expression).
fn is_bare_await_call(t: &str) -> bool {
    if !t.ends_with(".await?") {
        return false;
    }
    let body = &t[..t.len() - 7];
    let mut depth: i32 = 0;
    let bytes: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            '(' | '[' | '{' => {
                depth += 1;
                i += 1;
            }
            ')' | ']' | '}' => {
                depth -= 1;
                i += 1;
            }
            '"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == '\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    let c = bytes[i];
                    i += 1;
                    if c == '"' {
                        break;
                    }
                }
            }
            c if depth == 0 && matches!(c, '&' | '|' | '=' | '!' | '+' | '-' | '*' | '/' | '%') => {
                return false;
            }
            _ => {
                i += 1;
            }
        }
    }
    depth == 0
}

/// B5c: a `to_display_string` fragment inserted as a format! ARGUMENT
/// keeps its trailing `.to_string()` only outside format! args — `{}`
/// borrows any Display value and every producer here (i64 / f64 /
/// bool / map_or->i64 / String / Value) renders identically (clippy
/// `to_string_in_format_args`). Strip ONLY in this slot; the
/// String-typed consumers (let bindings, return payloads) keep the
/// owned conversion.
pub(crate) fn display_arg(frag: &str) -> String {
    const SUFFIX: &str = ".to_string()";
    if frag.ends_with(SUFFIX) && frag.len() > SUFFIX.len() {
        frag[..frag.len() - SUFFIX.len()].to_string()
    } else {
        frag.to_string()
    }
}

// ------------------------------------------------------------------------
// B5c pass 2: nested format! flattening (clippy format_in_format_args).
//
// A string-concat operand (or template interpolation) that is itself a
// `format!(...)` emission splices its template into the outer template
// and flattens its args. Everything below parses fragments WE emitted,
// so the accepted shapes are machine-known; ANY surprise (a `{:.prec$}`
// placeholder, a suffix after the call, an unbalanced fragment) returns
// None and the caller keeps today's nested emission — a missed merge at
// worst, never a mis-compilation.
// ------------------------------------------------------------------------

/// Split a machine-emitted `format!(TEMPLATE, args...)` fragment into
/// its template BODY (brace escapes `{{`/`}}` intact) and the argument
/// fragments. `None` on any unexpected shape.
pub(crate) fn split_format_call(frag: &str) -> Option<(String, Vec<String>)> {
    let t = frag.trim();
    let rest = t.strip_prefix("format!(")?;
    let (body, after_lit) = parse_format_lit_body(rest)?;
    let after = after_lit.trim_start();
    if after == ")" {
        return Some((body, Vec::new()));
    }
    let after = after.strip_prefix(',')?.trim_start();
    let cs: Vec<char> = after.chars().collect();
    let mut args: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut depth: i32 = 0;
    let mut i = 0;
    let mut closed = false;
    while i < cs.len() {
        let c = cs[i];
        match c {
            ')' if depth == 0 => {
                closed = true;
                i += 1;
                break;
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(c);
                i += 1;
            }
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(c);
                i += 1;
            }
            ',' if depth == 0 => {
                args.push(cur.trim().to_string());
                cur.clear();
                i += 1;
            }
            '"' => copy_quoted(&cs, &mut i, &mut cur)?,
            'r' if i + 2 < cs.len() && cs[i + 1] == '#' && cs[i + 2] == '"' => {
                copy_raw_str(&cs, &mut i, &mut cur)?
            }
            '\'' => copy_char_lit(&cs, &mut i, &mut cur),
            _ => {
                cur.push(c);
                i += 1;
            }
        }
    }
    if !closed || depth != 0 || i != cs.len() {
        return None;
    }
    if !cur.trim().is_empty() {
        args.push(cur.trim().to_string());
    }
    Some((body, args))
}

/// Splice the split template/args of a nested format! into an outer
/// template under construction. A bare `{}` placeholder takes its arg
/// (merged recursively when the arg is itself a format! emission); a
/// spec form we emit (`{:.2}` from toFixed) is copied VERBATIM with
/// its arg — the spec must keep applying to the whole arg exactly as
/// the nested emission did. `{{`/`}}` escapes pass through. `None` on
/// any other brace shape or an arg/placeholder count mismatch.
pub(crate) fn merge_format_splice(tpl: &str, args: &[String]) -> Option<(String, Vec<String>)> {
    let cs: Vec<char> = tpl.chars().collect();
    let mut out_tpl = String::new();
    let mut out_args: Vec<String> = Vec::new();
    let mut i = 0;
    let mut arg_i = 0;
    while i < cs.len() {
        if cs[i] == '{' {
            if i + 1 < cs.len() && cs[i + 1] == '{' {
                out_tpl.push_str("{{");
                i += 2;
            } else {
                // `{}` or `{SPEC}` — scan to the closing brace. No spec
                // form we emit contains a nested `{`.
                let mut j = i + 1;
                while j < cs.len() && cs[j] != '}' {
                    if cs[j] == '{' {
                        return None;
                    }
                    j += 1;
                }
                if j >= cs.len() {
                    return None;
                }
                let arg = args.get(arg_i)?;
                arg_i += 1;
                let spec_form = j > i + 1;
                if !spec_form {
                    if let Some((t2, a2)) = split_format_call(arg) {
                        let (t3, a3) = merge_format_splice(&t2, &a2)?;
                        out_tpl.push_str(&t3);
                        out_args.extend(a3);
                        i = j + 1;
                        continue;
                    }
                }
                for c in &cs[i..=j] {
                    out_tpl.push(*c);
                }
                out_args.push(arg.clone());
                i = j + 1;
            }
        } else if cs[i] == '}' {
            if i + 1 < cs.len() && cs[i + 1] == '}' {
                out_tpl.push_str("}}");
                i += 2;
            } else {
                return None;
            }
        } else {
            out_tpl.push(cs[i]);
            i += 1;
        }
    }
    if arg_i != args.len() {
        return None;
    }
    Some((out_tpl, out_args))
}

/// Build the concat format! for the given ordered display fragments,
/// merging any fragment that is itself a format! emission. Non-nested
/// parts emit the exact 2-arg text of the previous emission (byte
/// identity); a nested part the scanner rejects makes the whole call
/// return None — the caller falls back to the nested emission.
pub(crate) fn concat_format(parts: &[&str]) -> Option<String> {
    let mut tpl = String::new();
    let mut args: Vec<String> = Vec::new();
    for p in parts {
        let t = p.trim();
        match split_format_call(t) {
            Some((t2, a2)) => {
                let (t3, a3) = merge_format_splice(&t2, &a2)?;
                tpl.push_str(&t3);
                args.extend(a3);
            }
            None => {
                tpl.push_str("{}");
                args.push((*p).to_string());
            }
        }
    }
    if args.is_empty() {
        return None;
    }
    let joined = args.join(", ");
    if !tpl.contains('"') && !tpl.contains('\\') {
        Some(format!("format!(\"{}\", {})", tpl, joined))
    } else if tpl.contains("\"#") {
        Some(format!("format!(r##\"{}\"##, {})", tpl, joined))
    } else {
        Some(format!("format!(r#\"{}\"#, {})", tpl, joined))
    }
}

/// Parse the TEMPLATE literal of a format! fragment: `"..."` (escape
/// aware) or `r#"..."#`. Returns the body with escapes intact plus the
/// remainder after the literal.
fn parse_format_lit_body(rest: &str) -> Option<(String, &str)> {
    if let Some(q) = rest.strip_prefix("r#\"") {
        let end = q.find("\"#")?;
        Some((q[..end].to_string(), &q[end + 2..]))
    } else if let Some(q) = rest.strip_prefix('"') {
        let cs: Vec<char> = q.chars().collect();
        let mut i = 0;
        while i < cs.len() {
            if cs[i] == '\\' {
                i += 2;
                continue;
            }
            if cs[i] == '"' {
                break;
            }
            i += 1;
        }
        if i >= cs.len() {
            return None;
        }
        let body: String = cs[..i].iter().collect();
        let consumed: usize = cs[..i + 1].iter().map(|c| c.len_utf8()).sum();
        Some((body, &q[consumed..]))
    } else {
        None
    }
}

/// Copy a `"..."` string literal (honoring `\"`-style escapes) verbatim
/// into `cur`, advancing `i` past the closing quote.
fn copy_quoted(cs: &[char], i: &mut usize, cur: &mut String) -> Option<()> {
    cur.push('"');
    *i += 1;
    while *i < cs.len() {
        if cs[*i] == '\\' && *i + 1 < cs.len() {
            cur.push('\\');
            cur.push(cs[*i + 1]);
            *i += 2;
            continue;
        }
        let c = cs[*i];
        cur.push(c);
        *i += 1;
        if c == '"' {
            return Some(());
        }
    }
    None
}

/// Copy an `r#"..."#` raw string literal verbatim into `cur` (our
/// emitters only ever use the single-hash form).
fn copy_raw_str(cs: &[char], i: &mut usize, cur: &mut String) -> Option<()> {
    cur.push('r');
    cur.push('#');
    cur.push('"');
    *i += 3;
    while *i < cs.len() {
        if cs[*i] == '"' && *i + 1 < cs.len() && cs[*i + 1] == '#' {
            cur.push('"');
            cur.push('#');
            *i += 2;
            return Some(());
        }
        cur.push(cs[*i]);
        *i += 1;
    }
    None
}

/// Copy a `'x'` / `'\n'` char literal verbatim; a quote that does not
/// close within the char-literal shapes (a lifetime tick — not emitted
/// by these fragments) is copied as a plain character.
fn copy_char_lit(cs: &[char], i: &mut usize, cur: &mut String) {
    if *i + 2 < cs.len() && cs[*i + 2] == '\'' && cs[*i + 1] != '\\' {
        cur.push(cs[*i]);
        cur.push(cs[*i + 1]);
        cur.push(cs[*i + 2]);
        *i += 3;
        return;
    }
    if *i + 3 < cs.len() && cs[*i + 1] == '\\' && cs[*i + 3] == '\'' {
        cur.push(cs[*i]);
        cur.push(cs[*i + 1]);
        cur.push(cs[*i + 2]);
        cur.push(cs[*i + 3]);
        *i += 4;
        return;
    }
    cur.push('\'');
    *i += 1;
}

/// Strip the leading `&` of an inline slice literal (`&["a", "b"]`) for
/// receiver / whole-expression positions: the borrow is auto-applied
/// there, and `(&[..]).iter()` trips clippy `needless_borrow` on the
/// generated output. Any other expression passes through unchanged
/// (chain-path slices like `&[K(..), X(0)]` keep their borrow — typed
/// positions need it).
pub(crate) fn strip_slice_amp(code: &str) -> String {
    let t = code.trim();
    if t.starts_with("&[") && t.ends_with(']') {
        t[1..].to_string()
    } else {
        code.to_string()
    }
}

/// B5d pass 5: a bare `vec![...]` literal used as an iteration /
/// contains receiver emits as the equivalent `[...]` array (a slice
/// iterates, finds, filters and contains identically — dropping the
/// `vec!` removes clippy::useless_vec on the output). Non-literal
/// receivers pass through unchanged (a runtime Vec must stay a Vec).
pub(crate) fn vec_lit_as_slice(code: &str) -> String {
    let t = code.trim();
    if t.starts_with("vec![") && t.ends_with(']') {
        t[4..].to_string()
    } else {
        code.to_string()
    }
}

/// Numeric JS binary operators supported in M1.
fn numeric_binop(op: BinaryOperator) -> Option<&'static str> {
    match op {
        BinaryOperator::Addition => Some("+"),
        BinaryOperator::Subtraction => Some("-"),
        BinaryOperator::Multiplication => Some("*"),
        BinaryOperator::Division => Some("/"),
        BinaryOperator::Remainder => Some("%"),
        _ => None,
    }
}

/// Translate an expression (statement-level entry; also used recursively).
pub fn translate_expr<'a>(
    expr: &Expression<'a>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    match expr {
        Expression::StringLiteral(lit) => {
            crate::rule_hits::hit("X1");
            Ok(JsValue::str_lit(&lit.value))
        }
        Expression::NumericLiteral(lit) => {
            crate::rule_hits::hit("X1");
            // JS numeric literal: an integer literal binds i64 (Num); a
            // float literal (contains `.` or exponent) binds f64 (Float)
            // so fractions survive arithmetic and toString. The raw source
            // text is preserved verbatim (e.g. `0.0`, `1e3`).
            let text = lit.span.source_text(ctx.source);
            let is_float = text.contains('.') || text.contains('e') || text.contains('E');
            if is_float {
                Ok(JsValue::new(text.to_string(), JsType::Float))
            } else {
                let n = lit.value as i64;
                Ok(JsValue::num(n))
            }
        }
        Expression::BooleanLiteral(lit) => {
            crate::rule_hits::hit("X1");
            Ok(JsValue::new(lit.value.to_string(), JsType::Bool))
        }
        // JS `null` / `undefined`: the `None` Any-value. strict_eq maps the
        // option-compare arms to `is_none()`; a JS `x === null` where `x` is a
        // non-nullable scalar is always false (see the `_ vs Any` fallback).
        Expression::NullLiteral(_) => Ok(JsValue::new("None", JsType::Any)),
        // JS regex literal — Rust has no regex literal, and the host layer
        // exposes the regex operations as string-pattern functions
        // (`regex_test(s, pattern)` / `regex_match` / `regex_replace` /
        // `regex_split`). Emit the pattern as a plain string literal so the
        // call-site interception (below) can route it; a bare literal used
        // anywhere else is just its source text.
        Expression::RegExpLiteral(lit) => Ok(JsValue::str_lit(lit.regex.pattern.text.as_str())),
        Expression::TemplateLiteral(tl) => {
            crate::rule_hits::hit("X15");
            translate_template(tl, ctx, scope)
        }
        Expression::Identifier(id) => {
            crate::rule_hits::hit("X2");
            translate_identifier(id, ctx, scope, expr)
        }
        Expression::StaticMemberExpression(m) => {
            // N24: regex exec state-machine members (routes/118). `re.lastIndex`
            // is the cursor local (`<re>_li`, emitted at the literal decl);
            // `m.index` on an exec-result binding is the trailing state slot
            // (`arr[len-2]`) of the exec array. Intercept BEFORE the chain
            // walker, which would read them as ordinary JSON members.
            crate::rule_hits::hit("X3");
            if let Expression::Identifier(obj) = &m.object {
                let name = obj.name.as_str();
                let prop = m.property.name.as_str();
                if prop == "lastIndex" && ctx.regex_exec_receivers.borrow().contains(name) {
                    return Ok(JsValue::new(
                        format!("{}_li", ctx.rust_name(name)),
                        JsType::Num,
                    ));
                }
                if prop == "index" && ctx.regex_exec_targets.borrow().contains(name) {
                    let rn = ctx.rust_name(name);
                    return Ok(JsValue::new(
                        format!(
                            "un(g(&({rn}), &[X(({rn}).as_array().map_or(0, |a| a.len()).saturating_sub(2))])).unwrap_or(0)",
                            rn = rn
                        ),
                        JsType::Num,
                    ));
                }
            }
            crate::rule_hits::hit("X3");
            translate_member_chain(expr, &m.object, ctx, scope)
        }
        Expression::ComputedMemberExpression(m) => {
            // All computed forms — obj["key"], obj[0], obj[keyExpr] — route
            // through the chain walker: static keys become Field/Index
            // links, runtime keys become KeyDyn links, and the root kind
            // (projection / Value local / Vec local) decides the lowering.
            // The old translate_computed_static rejected nested computed
            // roots (`param["a"]?.["b"]`) — the walker composes them.
            translate_member_chain(expr, &m.object, ctx, scope)
        }
        Expression::ChainExpression(chain) => {
            crate::rule_hits::hit("X3");
            translate_chain_expression(chain, ctx, scope, expr)
        }
        Expression::BinaryExpression(bin) => translate_binary(bin, ctx, scope),
        Expression::LogicalExpression(log) => {
            crate::rule_hits::hit("X7");
            translate_logical(log, ctx, scope)
        }
        Expression::UnaryExpression(un) => {
            crate::rule_hits::hit("X8");
            translate_unary(un, ctx, scope)
        }
        Expression::CallExpression(call) => {
            crate::rule_hits::hit("X10");
            translate_call(call, ctx, scope, expr)
        }
        Expression::ConditionalExpression(cond) => {
            crate::rule_hits::hit("X16");
            translate_conditional(cond, ctx, scope)
        }
        Expression::AwaitExpression(aw) => {
            // M2: expression-position await of save/pushLog — a boolean.
            // Other awaited calls in expression position remain unsupported
            // (load/graphql produce JSON, not usable inline).
            translate_await_expr(aw, ctx, scope, expr)
        }
        Expression::ParenthesizedExpression(p) => translate_expr(&p.expression, ctx, scope),
        // JS update expression in VALUE position (`arr.splice(i--, 1)`,
        // `padWithZeros(number++)`). Rust has no post-increment, so this
        // lowers to a block that yields the OLD value while mutating the
        // local — exact JS postfix semantics. Only simple identifier
        // targets occur in the corpus (member targets stay rejected).
        Expression::UpdateExpression(u) => {
            crate::rule_hits::hit("X8");
            translate_update_expr(u, ctx, scope)
        }
        Expression::ArrayExpression(arr) => {
            crate::rule_hits::hit("X1");
            translate_array_expr(arr, ctx, scope, expr)
        }
        Expression::ObjectExpression(obj) => {
            crate::rule_hits::hit("X1");
            translate_object_expr(obj, ctx, scope, expr)
        }
        Expression::NewExpression(new_expr) => {
            crate::rule_hits::hit("X13");
            // JS `new Set()` / `new Set(src)` -> a deduped Vec<String> local.
            // Everything else (`new Date(...)`) goes through the date path.
            if let Expression::Identifier(id) = &new_expr.callee {
                if id.name.as_str() == "Set" {
                    return translate_set_new(new_expr, ctx, scope);
                }
                if id.name.as_str() == "Map" {
                    return translate_map_new(new_expr, ctx, scope);
                }
                // JS `new Error(msg)`: the corpus only ever THROWS it and the
                // Rust error channel is `Result<_, String>`, so the object
                // collapses to its message (`throw new Error(x)` ->
                // `return Err(x.to_string())`).
                if id.name.as_str() == "Error" {
                    return translate_error_new(new_expr, ctx, scope, expr);
                }
                // N18b: `new RegExp(pattern)` collapses to the PATTERN
                // STRING — the method arm for `.test(subject)` already reads
                // a pattern receiver (a regex literal or a `let`-bound
                // pattern), and the flags argument never appears in the
                // corpus (`control_sms_template.js` builds the pattern by
                // joining keys with `.*`).
                if id.name.as_str() == "RegExp" {
                    let arg = new_expr
                        .arguments
                        .first()
                        .and_then(|a| a.as_expression())
                        .ok_or_else(|| {
                            TranslateError::unsupported("expr_new", "RegExp without a pattern")
                        })?;
                    let v = translate_expr(arg, ctx, scope)?;
                    let pattern = v.coerce_str().unwrap_or_default();
                    // N48 C1 (真语义): INSIDE a try block the construction
                    // is fallible in JS (an invalid pattern throws into the
                    // catch — `try { const re = new RegExp(p); return
                    // re.test(x) } catch (e) { debug(e.message) }`).
                    // Emit the checked form: compile-verify the pattern
                    // with `regex::Regex::new`, break to the try label
                    // with a `{"message": ..}` payload on failure (the
                    // fallible_call convention), and hand the pattern
                    // string on success — the `.test` receiver is
                    // unchanged. Outside any try the unchecked collapse
                    // stays (no catch to intercept; a compile-verified
                    // literal is infallible there in practice).
                    if let Some(label) = ctx.try_labels.borrow().last().cloned() {
                        // M3: the message-JSON payload rides the shell's
                        // channel (JsError wraps into `Message`).
                        let payload =
                            "o([(\"message\", __e.to_string().into())]).to_string()".to_string();
                        let payload = if ctx.js_error_channel.get() {
                            format!("js2rust_bridge::JsError::from({payload})")
                        } else {
                            payload
                        };
                        return Ok(JsValue::new(
                            format!(
                                "{{ let __re_p = {pattern}; match regex::Regex::new(&__re_p) {{ Ok(_) => __re_p, Err(__e) => break '{label} Err({payload}) }} }}"
                            ),
                            JsType::Str,
                        ));
                    }
                    return Ok(JsValue::new(pattern, JsType::Str));
                }
                // N23c: `new <ErrorClass>(args)` — a module-level
                // `class X extends Error` collapses to a TAGGED JSON object
                // ({"__err_type": "X", <param>: <arg>..}) that rides the
                // Err(String) channel; the catch site reads fields off the
                // JSON and `instanceof X` checks the tag. The constructor
                // field list comes from translate_program's scan.
                if let Some(fields) = ctx.error_classes.get(id.name.as_str()) {
                    return translate_error_class_new(new_expr, &id.name, fields, ctx, scope);
                }
            }
            translate_date_new(new_expr, ctx, scope, expr)
        }
        // P10 (uncovered): an expression form no X rule names fails closed.
        _ => {
            crate::rule_hits::hit("P10");
            Err(unsupported(
                &format!("expr_{}", expr_variant_name(expr)),
                ctx,
                expr,
            ))
        }
    }
}
/// Method calls on translated receivers.
///
/// Arg-0 translation is LAZY (per method branch): methods taking an arrow
/// predicate (find/some/filter) must not run the generic arg_expr first —
/// the arrow would fail as `expr_arrow_function` before dispatch. Every
/// non-arrow branch translates arg0 itself on demand.
/// An update expression in value position (`i++`, `n--`, `--i`, `++n`).
///
/// Rust has no increment operator, so the whole thing becomes a block that
/// yields the JS-ordered value: postfix yields the OLD value, prefix the
/// NEW one. The local must be a numeric binding (Num / Float) and mutable;
/// a `Float` local gets `+= 1.0`. Any other target/shape is rejected so the
/// fn fails the Rust tier rather than mis-compiling.
fn translate_update_expr(
    u: &UpdateExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let name = match &u.argument {
        SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => id.name.to_string(),
        _ => {
            return Err(TranslateError::unsupported(
                "update_target",
                "non-identifier update target",
            ));
        }
    };
    let (ty, one) = match scope.lookup(&name) {
        Some(VarKind::Num) => (JsType::Num, "1"),
        Some(VarKind::Float) => (JsType::Float, "1.0"),
        _ => {
            return Err(TranslateError::unsupported(
                "update_target_kind",
                format!("update of `{}` is not a numeric local", name),
            ));
        }
    };
    let ident = ctx.rust_name(&name);
    let op = match u.operator {
        UpdateOperator::Increment => "+=",
        UpdateOperator::Decrement => "-=",
    };
    // A mutable binding is required; the decl emitter gives `let mut` for
    // reassigned numerics, so a plain `x += 1` compiles. Prefix and postfix
    // differ only in which value the block yields.
    let _ = ctx;
    let code = if u.prefix {
        format!("({{ {} {} {}; {} }})", ident, op, one, ident)
    } else {
        format!("({{ let __v = {}; {} {} {}; __v }})", ident, ident, op, one)
    };
    Ok(JsValue::new(code, ty))
}

/// A code fragment that can be `.as_object()`-ed — a `serde_json::Value`
/// (owned or borrowed). Typed locals are coerced/bridged: an Option<Value>
/// falls back to Value::Null, a non-Value keeps its code (the `.as_object()`
/// call then simply yields None, matching JS on a non-object).
///
/// A JSON-leaf chain (`x["附件"]` bound as `Option<String>`) keeps the
/// ORIGINAL Value chain in `json_leaf_truthy` — that is the owned Value to
/// walk, since the extracted string has no members at all.
pub(crate) fn json_object_source(arg: &JsValue) -> String {
    match arg.ty {
        JsType::Json | JsType::Any => clone_if_bare_ident(&arg.code),
        JsType::OptJson => format!("{}.cloned().unwrap_or(serde_json::Value::Null)", arg.code),
        _ => match &arg.json_leaf_truthy {
            Some(keep) => keep.clone(),
            None => clone_if_bare_ident(&arg.code),
        },
    }
}

/// A bare identifier is an owned local (`Object.entries(mapping)`): binding
/// it into the loop's `__entries` local must not MOVE it — the loop may sit
/// inside another loop (previous iteration move, E0382) or the variable may
/// be read again after. Temporaries (chains, calls, literals) stay as-is.
pub(crate) fn clone_if_bare_ident(code: &str) -> String {
    let ident = code.strip_prefix('&').unwrap_or(code);
    let is_bare = !ident.is_empty()
        && ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && ident
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if is_bare {
        format!("{ident}.clone()")
    } else {
        code.to_string()
    }
}

/// Render a JS value used as a `replace` pattern / replacement as `&str`.
///
fn replace_operand_to_str(v: &JsValue) -> Option<String> {
    match v.ty {
        JsType::Str => {
            let c = v.code.as_str();
            if let Some(inner) = c.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                // Re-quote as a plain `&str` literal so `Display` yields the
                // raw text (escapes are already Rust-escaped in `inner`).
                Some(format!("\"{inner}\""))
            } else {
                // Non-literal splice (local / OptStr unwrap): a &-reference
                // makes the AsRef call work for BOTH an owned `String` local
                // (routes/118 `content.replace("%s", customerName)`) and an
                // already-borrowed operand (auto-deref resolves either).
                Some(format!("AsRef::<str>::as_ref(&({}))", c))
            }
        }
        // N18b: an optional-string or JSON replacement operand
        // (`qwTemplate.replace("%s", item)` over a JSON list element,
        // remind_task::getQwMessage). JS stringifies the operand; an absent
        // /null value renders as "null" — the same JSON text render the
        // string-leaf widening uses elsewhere.
        JsType::OptStr => Some(format!("AsRef::<str>::as_ref({})", v.unwrap_str_or_empty())),
        JsType::Json => Some(format!("({c}).as_str().unwrap_or(\"\")", c = v.code)),
        _ => None,
    }
}

/// Argument-shape name for diagnostics (spread elements are not
/// expressions, so `expr_variant_name` cannot see them).
fn expr_variant_name_spread(a: &Argument<'_>) -> &'static str {
    match a {
        Argument::SpreadElement(_) => "spread",
        _ => "non-expression",
    }
}

/// Emit the statement-valued result of a `push`/`extend` collection on `recv`:
/// each `pushes` entry becomes an owned `recv.push(x);`, each `extends` entry
/// is appended verbatim (a bare `extend` needs a trailing `;`, a multi-line
/// if-guarded form carries its own braces). Shared by the `Vec<String>` and
/// `JsonVec` receivers in `translate_method_call`.
fn push_extend_out(recv: &str, pushes: &[String], extends: &[String]) -> JsValue {
    let mut out_code = String::new();
    for p in pushes {
        out_code.push_str(&format!("{}.push({});\n", recv, p));
    }
    for e in extends {
        // The multi-line if-guarded forms carry their own
        // braces; a bare extend is a statement and needs the
        // semicolon. Append `;` only when missing (routes/118
        // `salesList.extend(...)` broke `cargo fmt`).
        if e.ends_with('}') || e.ends_with(';') {
            out_code.push_str(&format!("{}\n", e));
        } else {
            out_code.push_str(&format!("{};\n", e));
        }
    }
    JsValue::new(out_code, JsType::Unit)
}

/// One element expression for a `Vec<serde_json::Value>` (`push` / `unshift`
/// on a JsonVec local). Object/array literals already yield an owned Value;
/// any other JSON-typed operand is BORROWED (`&Value` from a CardJson param,
/// a chain leaf, a `find()` result) and must be cloned; structs and scalars
/// serialize through `to_value`.
fn push_element_value(arg_expr: &Expression<'_>, v: &JsValue) -> Result<String, TranslateError> {
    Ok(match v.ty {
        JsType::Json
            if matches!(
                arg_expr,
                Expression::ObjectExpression(_) | Expression::ArrayExpression(_)
            ) =>
        {
            v.code.clone()
        }
        JsType::Json => format!("({}).clone()", v.code),
        // N20e: an OPTIONAL JSON source (`phoneList[i]` — a Vec<Value> index
        // read is Option<Value>) pushed into a Value slot. `to_value` covers
        // both `Option<Value>` and `Option<&Value>` shapes; None serializes
        // as Null (JSON "absent" — the element the JS for-loop never sees
        // past the bounds anyway).
        JsType::Any | JsType::OptJson => {
            format!(
                "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
                unwrap_arg_parens(&v.value_arg())
            )
        }
        JsType::OptStruct => format!(
            "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
            unwrap_arg_parens(&v.value_arg())
        ),
        // A JS `/` result is a double (batch4 #1: routes/11 pushes
        // `pay_amount / 100` — 1.5 yuan). Integral floats keep the integer
        // JSON shape (batch4 #2 one-Number identity).
        JsType::Float => format!("js_number_value({})", unwrap_arg_parens(&v.value_arg())),
        JsType::Str
        | JsType::OptStr
        | JsType::Num
        | JsType::OptNum
        | JsType::Bool
        | JsType::VecStr
        | JsType::OptStrArr
        | JsType::StrArr
        | JsType::StrArrRef
        | JsType::NumArr
        // N20: a borrowed projection-STRUCT element pushed into a Value slot
        // (`uploadFile.push(item)` over a forEach of file_list_values,
        // routes/附件替换) — structs are Serialize.
        | JsType::Struct => format!(
            "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
            unwrap_arg_parens(&v.value_arg())
        ),
        _ => {
            return Err(TranslateError::unsupported(
                "push_value_type",
                format!("push element type: {}", v.ty.name()),
            ))
        }
    })
}

/// Convert call arguments to owned-String push items (for Vec<String>.push).
fn call_args_to_owned_strings(
    args: &[Argument<'_>],
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<Vec<String>, TranslateError> {
    let mut out = Vec::with_capacity(args.len());
    for a in args.iter() {
        let e = a.as_expression().ok_or_else(|| {
            TranslateError::unsupported(
                "push_arg_form",
                format!("{} argument", expr_variant_name_spread(a)),
            )
        })?;
        let v = translate_expr(e, ctx, scope)?;
        let arg_loc = || {
            super::stmt::stmt_snippet(ctx.source, e.span().start, e.span().source_text(ctx.source))
        };
        let owned = match v.ty {
            // A Str expression is usually an owned String (identifier,
            // format!(...), .to_string()). A bare string LITERAL, however,
            // is `&str` — Vec<String>::push needs String, so wrap literals
            // with .to_string().
            JsType::Str => {
                if is_str_literal_code(&v.code) {
                    format!("{}.to_string()", v.code)
                } else {
                    v.code
                }
            }
            JsType::OptStr => format!("{}.unwrap_or_default()", v.code),
            // A dynamic-JSON leaf (Map.set key `orderPushAiValues[i]
            // .ai_serial_num`, routes/49 L52): JS `String(key)` renders the
            // string leaf's text; non-strings per to_display_string.
            JsType::OptJson | JsType::Json => v.to_display_string().ok_or_else(|| {
                TranslateError::unsupported(
                    "push_arg_type",
                    format!("arg: {} @ {}", v.ty.name(), arg_loc()),
                )
            })?,
            // N21/G1: an OPTIONAL projection struct pushed onto a string
            // list (`pushAiAuditNotice` collects a facet, routes/92). The
            // struct is rendered by its JSON form; an absent one is "".
            JsType::OptStruct | JsType::Struct => {
                let text = v.to_display_string().ok_or_else(|| {
                    TranslateError::unsupported(
                        "push_arg_type",
                        format!("arg: {} @ {}", v.ty.name(), arg_loc()),
                    )
                })?;
                match v.ty {
                    JsType::OptStruct => {
                        format!("{}.as_ref().map(|x| {}).unwrap_or_default()", v.code, text)
                    }
                    _ => text,
                }
            }
            _ => {
                return Err(TranslateError::unsupported(
                    "push_arg_type",
                    format!("arg: {} @ {}", v.ty.name(), arg_loc()),
                ));
            }
        };
        out.push(owned);
    }
    Ok(out)
}

/// True when `code` is a Rust string literal (`"..."` / `r#"..."#`), i.e.
/// an r-value of type `&str` rather than an owned-String expression.
pub(crate) fn is_str_literal_code(code: &str) -> bool {
    (code.len() >= 2 && code.starts_with('"') && code.ends_with('"'))
        || (code.len() >= 4 && code.starts_with("r#\"") && code.ends_with("\"#"))
}

// ============================================================================
// Argument helpers
// ============================================================================

fn arg_expr<'a>(
    args: &[Argument<'a>],
    idx: usize,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let arg = args
        .get(idx)
        .ok_or_else(|| TranslateError::unsupported("missing_argument", format!("arg {}", idx)))?;
    match arg {
        Argument::SpreadElement(_) => Err(TranslateError::unsupported(
            "spread_argument",
            "in call args",
        )),
        _ => {
            let e = arg
                .as_expression()
                .ok_or_else(|| TranslateError::unsupported("argument_form", "not an expression"))?;
            translate_expr(e, ctx, scope)
        }
    }
}

fn expect_one_arg<'a>(
    call: &CallExpression<'a>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    if call.arguments.len() != 1 {
        return Err(TranslateError::unsupported(
            "call_arg_count",
            format!("{} args", call.arguments.len()),
        ));
    }
    arg_expr(&call.arguments, 0, ctx, scope)
}

/// JS `parseInt(s)` / `parseInt(s, 10)` / `Number.parseInt(s, 10)`.
///
/// B1 emit-batch fix (2026-11-26): the inline `.parse::<i64>().unwrap_or(0)`
/// diverged from ES 19.2.4 in both directions — it required the WHOLE
/// string to be numeric (JS parses the longest PREFIX, so `"12abc"` is 12)
/// and folded failure to `0` (JS gives NaN, so `isNaN(parseInt("0"))` is
/// false in JS but fired here). Mirrors the N32 `parseFloat` treatment:
/// delegate to the runtime helper [`jsrt::misc::parse_int`] which returns an
/// f64 (NaN sentinel) and is value-audited in the S2 matrix.
///
/// Only a decimal radix (typically written by the corpus) or an omitted
/// radix is accepted; `radix: 0` in the emission means "no radix", letting
/// the helper auto-detect `0x` exactly like the JS call. Any other radix
/// needs a different parser, so it stays rejected; so does a non-literal
/// radix, whose value is not known at translation time.
fn lower_parse_int(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let arg = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("parseInt_arg", "missing argument"))?;
    // 0 = "no radix argument" (auto-detect 0x like the JS call); 10 = the
    // corpus's habitual explicit decimal radix.
    let mut radix_code = "0";
    if let Some(radix) = call.arguments.get(1).and_then(|a| a.as_expression()) {
        match radix {
            Expression::NumericLiteral(lit) if lit.value == 10.0 => {
                radix_code = "10";
            }
            _ => {
                return Err(TranslateError::unsupported(
                    "parseInt_radix",
                    snippet(ctx, radix),
                ));
            }
        }
    }
    let arg = translate_expr(arg, ctx, scope)?;
    let s = arg.coerce_str().ok_or_else(|| {
        TranslateError::unknown_call("parseInt", format!("arg type: {}", arg.ty.name()))
    })?;
    // S1 anchor (emitted): ES 19.2.4 parseInt — delegated to
    // js2rust-bridge/src/jsrt/misc.rs parse_int (S2 matrix jsrt.misc.parse_int).
    // The helper is generic over AsRef<str>. A LOAD-BEARING BORROW `&(ident)`
    // is emitted only for an owned String binding (JsType::Str bare ident)
    // — passing it bare would MOVE it and break later uses in the same
    // statement (E0382, gzctpay). Every other shape is a `&str` view or an
    // anonymous temporary and passes bare; `&(..)` on those is clippy
    // useless_borrow (c98: 125 heads before this refinement).
    let s = parse_str_arg(&arg, s);
    Ok(JsValue::new(
        format!("js2rust_bridge::jsrt::misc::parse_int({s}, {radix_code})"),
        JsType::Float,
    ))
}

/// JS `parseFloat(s)` / `Number.parseFloat(s)` — parse a leading decimal,
/// keeping fractions (JS `parseInt` would truncate). Returns Float so
/// accumulation (`total += parseFloat(x)`) stays fractional.
/// N32 (2026-11-13): unparsable text is NaN, not 0.0 — JS semantics, and
/// `isNaN(parseFloat(..))` (create_workbench531 L198/L201) then reports the
/// failure exactly like JS; a 0.0 slipped past `.is_nan()` and the guard
/// with a wrong-number warning fired. Arithmetic keeps JS NaN contagion
/// (`x + NaN` is NaN, every comparison false) — strictly closer to the
/// Node observable than the old 0.0 default.
/// B1 (2026-11-26): the whole-string `str::parse` also lost the PREFIX
/// (`parseFloat("1.5元")` is 1.5, not NaN) and leading whitespace — both are
/// exactly what [`jsrt::misc::parse_float`] implements; the emission now
/// goes through it (S2 matrix jsrt.misc.parse_float).
fn lower_parse_float(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let arg = expect_one_arg(call, ctx, scope)?;
    let s = arg.coerce_str().ok_or_else(|| {
        TranslateError::unknown_call("parseFloat", format!("arg type: {}", arg.ty.name()))
    })?;
    // S1 anchor (emitted): ES 19.2.5 parseFloat — delegated to
    // js2rust-bridge/src/jsrt/misc.rs parse_float. Load-bearing borrow only
    // for owned String bindings, exactly like parse_int (see
    // [`lower_parse_int`]'s comment).
    let s = parse_str_arg(&arg, s);
    Ok(JsValue::new(
        format!("js2rust_bridge::jsrt::misc::parse_float({s})"),
        JsType::Float,
    ))
}

/// String-argument passing convention for the generic `AsRef<str>` jsrt
/// helpers: an OWNED String binding (a bare local identifier with
/// `JsType::Str`) needs a load-bearing borrow `&(ident)` — passing it bare
/// moves the binding and any later use in the same statement is E0382
/// (gzctpay: `parse_float(x) == n` then `x` in the result struct). Every
/// other coerced shape (`.as_deref().unwrap_or("")` views, `.as_str()`
/// leaves, `.to_string()` temporaries, block-bodied String rvalues) passes
/// bare: wrapping those in `&(..)` is clippy `useless_borrow` (c98 caught
/// 125 such heads; this refined emission removes them all).
fn parse_str_arg(arg: &JsValue, s: String) -> String {
    if matches!(arg.ty, JsType::Str) && is_rust_identifier(&s) {
        format!("&({s})")
    } else {
        s
    }
}

/// Statics on the global `Number` object — `Number.parseInt`,
/// `Number.parseFloat`, `Number.isInteger`. Intercepted on the AST before the
/// receiver is translated: `Number` is a namespace, not a value, so the
/// identifier path would reject it (`unknown_call: identifier: Number`).
/// Anything else on `Number` stays unknown rather than silently degrading.
fn translate_number_static(
    method: &str,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    match method {
        "parseInt" => lower_parse_int(call, ctx, scope),
        "parseFloat" => lower_parse_float(call, ctx, scope),
        // S1 anchor (emitted): ES 21.1.2.2 Number.isFinite — true only for a
        // finite Number. i64 is finite by construction; f64 is_finite()
        // excludes NaN and ±Infinity; OptNum map_or false (undefined is not a
        // number, and the spec returns false for non-Number arguments).
        "isFinite" => {
            let arg = expect_one_arg(call, ctx, scope)?;
            match arg.ty {
                JsType::Num => Ok(JsValue::new("true", JsType::Bool)),
                JsType::Float => Ok(JsValue::new(
                    format!("({}).is_finite()", arg.code),
                    JsType::Bool,
                )),
                JsType::OptNum => Ok(JsValue::new(
                    format!("{}.map_or(false, |n| n.is_finite())", arg.code),
                    JsType::Bool,
                )),
                _ => Err(TranslateError::unknown_call(
                    "Number.isFinite",
                    format!("arg type: {}", arg.ty.name()),
                )),
            }
        }
        // S1 anchor (emitted): ES 21.1.2.3 Number.isInteger — i64 is an
        // integer by construction; f64 keeps JS's fract()==0 test (NaN
        // compares false).
        // `Number.isInteger(x)`: a numeric local is already an i64 (always an
        // integer), an OptNum is one iff present, and an f64 keeps JS's test
        // (`fract() == 0.0` — NaN compares false, like JS).
        "isInteger" => {
            let arg = expect_one_arg(call, ctx, scope)?;
            match arg.ty {
                JsType::Num => Ok(JsValue::new("true", JsType::Bool)),
                JsType::OptNum => Ok(JsValue::new(
                    format!("{}.is_some()", arg.code),
                    JsType::Bool,
                )),
                JsType::Float => Ok(JsValue::new(
                    format!("({}).fract() == 0.0", arg.code),
                    JsType::Bool,
                )),
                _ => Err(TranslateError::unknown_call(
                    "Number.isInteger",
                    format!("arg type: {}", arg.ty.name()),
                )),
            }
        }
        // S1 anchor (emitted): ES 21.1.2.5 Number.isSafeInteger — integer +
        // |x| <= 2^53-1; the f64 arm excludes NaN/inf via is_finite.
        // `Number.isSafeInteger(x)` (2026-11-11 语料更新，73问卷填写/保存
        // 打卡记录/创建走访计划)：整数 且 |x| <= 2^53-1。Num 型 i64 恒为
        // 整数，只需界检查；Float 型按 JS 的三段判定（NaN 经 is_finite 排除）。
        "isSafeInteger" => {
            let arg = expect_one_arg(call, ctx, scope)?;
            const SAFE_MAX: &str = "9007199254740991.0";
            match arg.ty {
                JsType::Num => Ok(JsValue::new(
                    format!(
                        "(({} as f64).abs() <= {SAFE_MAX})",
                        crate::rust_translator::expr::unwrap_outer_parens(&arg.code)
                    ),
                    JsType::Bool,
                )),
                JsType::Float => Ok(JsValue::new(
                    format!(
                        "({}.is_finite() && {}.fract() == 0.0 && {}.abs() <= {SAFE_MAX})",
                        arg.code, arg.code, arg.code
                    ),
                    JsType::Bool,
                )),
                _ => Err(TranslateError::unknown_call(
                    "Number.isSafeInteger",
                    format!("arg type: {}", arg.ty.name()),
                )),
            }
        }
        // S1 anchor (emitted): ES 21.1.2.4 Number.isNaN — i64 false, f64
        // is_nan(), OptNum map_or false (undefined is not NaN).
        // `Number.isNaN(x)`（2026-11-13 语料更新，routes/164
        // findLatestByKeyword 的 `Number.isNaN(t) ? 0 : t`）：JS NaN 比较恒
        // false，专用判定比 `t != t` 更可读。Num 型 i64 恒非 NaN → false；
        // Float 型走 `is_nan()`；OptNum 用 map_or（absent 为 false，
        // JS undefined.isNaN() 也是 false）。
        "isNaN" => {
            let arg = expect_one_arg(call, ctx, scope)?;
            match arg.ty {
                JsType::Num => Ok(JsValue::new("false", JsType::Bool)),
                JsType::Float => Ok(JsValue::new(
                    format!("({}).is_nan()", arg.code),
                    JsType::Bool,
                )),
                JsType::OptNum => Ok(JsValue::new(
                    format!("{}.map_or(false, |n| n.is_nan())", arg.code),
                    JsType::Bool,
                )),
                _ => Err(TranslateError::unknown_call(
                    "Number.isNaN",
                    format!("arg type: {}", arg.ty.name()),
                )),
            }
        }
        _ => Err(TranslateError::unknown_call(
            "Number",
            format!("Number.{}", method),
        )),
    }
}

// ============================================================================
// Array search methods with arrow predicates (find / some / filter)
// ============================================================================

/// Whether this value is a BORROWED slice view (`Option<&[T]>`) rather than an
/// owned `Option<Vec<T>>`.
///
/// The same JS shape (`(nullableArr || [])`) reaches two different Rust types
/// depending on which arm produced it, and the two take different adapters:
///
/// | producer                                   | Rust type           |
/// |--------------------------------------------|---------------------|
/// | the `|| []` fallback on an `OptStrArr`      | `Option<&[String]>` |
/// | `render_chain`'s `OptList` link             | `Option<&[T]>`      |
/// | an `OptStructList` local (bare identifier)  | `Option<Vec<T>>`    |
///
/// Emitting `.as_ref()` / `.as_deref()` on the slice forms is wrong in
/// opposite directions: `Option<&[T]>::as_deref()` does not exist (E0599) and
/// `.as_ref()` yields `Option<&&[T]>` whose parameter even the compiler cannot
/// infer (E0282) — both were real `routes/22.js` build errors.
pub(crate) fn is_slice_view(v: &JsValue) -> bool {
    v.ty == JsType::StrArrRef || v.slice_view
}

/// Turn a slice view into an owned `Option<Vec<T>>` so the ordinary
/// `OptStructList` / `OptStrArr` handling applies unchanged.
pub(crate) fn own_slice_view(code: &str) -> String {
    format!("{code}.map(|v| v.to_vec())")
}

#[cfg(test)]
mod p16_tests;
