//! B1: translate one top-level function of a `[corpus] lib_files` source into
//! a `gen/js/<module>.rs` item.
//!
//! Differs from the P5a helper path ([`super::translate_helper_fn`]) in the
//! one way that matters for `corpus_lib.rs`: **the Rust signature is fixed by
//! the config**, not derived from use-shapes. A lib fn keeps the contract its
//! callers already compile against
//!
//! ```text
//! pub async fn redis_set(host: &dyn Host, key: &str, value: &str, seconds: i64)
//!     -> Result<bool, String>
//! ```
//!
//! so the `sig` string in `[[host.native_functions]]` IS the emitted signature
//! (spliced verbatim), params bind from their declared Rust types instead of
//! being popped off `args`, and every `return` converts to the declared type.
//!
//! Two lib-only conventions follow from carrying text at the boundary:
//!
//! 1. A `&str` param the JS body treats as a JSON value (`JSON.stringify(p)`,
//!    `p.length`, `p[k]`, `for (.. of p)`) is decoded once at the top:
//!    `let p: serde_json::Value = serde_json::from_str(p)...`. At the Rust
//!    boundary such a param already IS the serialized array, so
//!    `JSON.stringify(p)` is `p.to_string()` and `p.length` is the array
//!    length — exactly what the handwritten bodies do.
//! 2. A JSON member leaf renders non-string scalars (`v.to_string()`) instead
//!    of collapsing to `None`. `res.incr` (a GraphQL number) then reads as
//!    `"5"`, which [`LibRetKind::Num`] parses back. Routes are untouched
//!    (`in_lib` guards the leaf).

use oxc::allocator::Allocator;
use oxc::ast::ast::{Declaration, Function};
use oxc::parser::Parser;
use oxc::span::SourceType;

use super::env::{LibRetKind, RouteCtx, Scope, VarKind};
use super::expr::rust_ident;
use super::{TranslateError, TranslateOutcome};

/// One declared parameter of a lib fn, after `host`.
#[derive(Debug, Clone)]
pub struct LibParam {
    /// JS-side parameter name (the sig text's name, the key the JS body and
    /// the toml tables use). The EMITTED spelling is `rust_ident(&name)` —
    /// see `LibSig::decl_text`.
    pub name: String,
    /// Rust type as written in `sig` (e.g. `&str`, `Option<String>`, `i64`).
    pub ty: String,
    pub kind: LibParamTy,
    /// The sig spelled the param `mut <name>` (an out-style writable param).
    pub is_mut: bool,
}

/// What a declared Rust param type means to the translator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibParamTy {
    Str,
    OptStr,
    Num,
    Float,
    Bool,
    Json,
    VecStr,
    /// An optional numeric parameter (`Option<i64>`): a `= null` JS default
    /// (R46). Presence tests map to is_some/is_none; arithmetic unwraps or
    /// defaults per the JS null-branch.
    OptNum,
    /// An optional JSON parameter (`Option<&serde_json::Value>`): a lib fn
    /// whose JS body only falls back to a default (`obj ?? {}` —
    /// sync.js filterParams, task-164). The binding materializes as an
    /// owned `Value` (Some -> the value, None -> Null = undefined's Value
    /// carrying), so the body's nullish defaults read the Value-domain
    /// coalesce arm — no new VarKind.
    OptJson,
    /// P3-3c: a generic transport payload (`data: &P` where `P: Serialize`
    /// is declared in the sig's generic prefix). The body may only
    /// `JSON.stringify` it — serialized directly, never Value-demoted.
    GenSer,
    /// S3d pilot: a flipped facts-derived struct param (`extra: &S_..`).
    /// The SIGNATURE is Value-free; the body keeps its Value-domain
    /// lowering — the binding rehydrates a Value local from the struct
    /// (`to_value`, a lossless round-trip for the evidenced field set,
    /// which by D-12's naming covers every body read of the param root).
    StructRef,
}

impl LibParamTy {
    fn of(ty: &str) -> Option<LibParamTy> {
        let t = ty.trim();
        Some(match t {
            "&str" | "String" | "&String" => LibParamTy::Str,
            "Option<&str>" | "Option<String>" | "&Option<String>" => LibParamTy::OptStr,
            "i64" | "u64" | "i32" | "u32" | "usize" => LibParamTy::Num,
            // R46/4b: an optional numeric parameter arrives as `Option<i64>`
            // when the JS body has a `= null` default (redisSet.seconds).
            "Option<i64>" | "Option<u64>" | "Option<i32>" => LibParamTy::OptNum,
            "f64" | "f32" => LibParamTy::Float,
            "bool" => LibParamTy::Bool,
            "serde_json::Value" | "&serde_json::Value" => LibParamTy::Json,
            "Option<&serde_json::Value>" | "Option<serde_json::Value>" => LibParamTy::OptJson,
            "&[String]" | "Vec<String>" | "&Vec<String>" => LibParamTy::VecStr,
            t if t.trim_start_matches('&').starts_with("S_") => LibParamTy::StructRef,
            _ => return None,
        })
    }

    fn var_kind(self) -> VarKind {
        match self {
            LibParamTy::Str => VarKind::Str,
            LibParamTy::OptStr => VarKind::OptStr,
            LibParamTy::Num => VarKind::Num,
            LibParamTy::OptNum => VarKind::OptNum,
            LibParamTy::Float => VarKind::Float,
            LibParamTy::Bool => VarKind::Bool,
            LibParamTy::Json => VarKind::JsonValue,
            LibParamTy::VecStr => VarKind::VecStr,
            // The Option shell never reaches a scope binding — the binding
            // loop materializes OptJson as an owned Value first (None ->
            // Null). This arm is the fallback for that invariant.
            LibParamTy::OptJson => VarKind::JsonValue,
            // P3-3c: the generic payload binds as a borrowed generic slot;
            // the only supported consumer is JSON.stringify.
            LibParamTy::GenSer => VarKind::GenericSer,
            // S3d: the binding loop materializes the struct param as an
            // owned Value first (to_value rehydration); this arm is the
            // fallback for that invariant.
            LibParamTy::StructRef => VarKind::JsonValue,
        }
    }
}

/// A parsed `sig` from `[[host.native_functions]]`.
#[derive(Debug, Clone)]
pub struct LibSig {
    pub rust_name: String,
    /// Everything from `(` to the end of the return type, spliced verbatim so
    /// the emitted signature is byte-identical to the declared one.
    pub decl_text: String,
    /// Params AFTER `host`, in declaration order (positionally matched to the
    /// JS params).
    pub params: Vec<LibParam>,
    pub ret_kind: LibRetKind,
    /// P3-3a: when `ret_kind` is `Struct { .. }`, the struct's field table
    /// (key → artifact ty). Attached by the lib-layer driver from the
    /// typing artifact's `StructEnv`; the ret-object-literal arm reads it
    /// to emit the struct literal DIRECTLY (B-plan: construct-once-typed).
    /// `None` on a Struct kind is a driver wiring error (surfaced as a
    /// translate failure with an explicit message).
    pub ret_struct_fields: Option<std::collections::BTreeMap<String, String>>,
    /// P3-3c: the sig's generic type-parameter names from the `<..>` prefix
    /// (`<P: serde::Serialize, R: serde::DeserializeOwned>` -> [P, R]);
    /// empty for every non-generic row. The prefix itself is spliced into
    /// `decl_text` verbatim, so the emitted signature keeps the declared
    /// bounds. These names classify `&P` params (GenSer) and `Option<R>`
    /// returns (Transport) — a generic name colliding with a concrete type
    /// vocabulary is a config error.
    pub generics: Vec<String>,
    /// The declared Rust return type text (e.g. `Option<String>`).
    pub ret_ty: String,
    /// `true` when the declared return is `Result<T, String>` — `return`
    /// statements wrap in `Ok(..)`. `false` for a plain type (`Value`,
    /// `Vec<String>`, `Map`): the body returns the value bare.
    pub result_wrapped: bool,
    /// `false` for a sync JS body: the emitted item is `pub fn`, so the
    /// corpus_lib callers compile unchanged (a sync `pub fn` cannot become
    /// async without moving every call site).
    pub is_async: bool,
}

/// Parse `(host: &dyn Host, key: &str) -> Result<Option<String>, String>`.
///
/// Deliberately a small hand parser: the `sig` grammar is a Rust parameter
/// list with balanced `<>` — no tuples, no `fn` pointers, no lifetimes in the
/// corpus.
pub fn parse_sig(rust_name: &str, sig: &str) -> Result<LibSig, String> {
    let s = sig.trim();
    // P3-3c: the optional generic prefix — `<P: serde::Serialize, R:
    // serde::DeserializeOwned>`. The text is kept VERBATIM (bounds included)
    // for the emitted signature; the names feed the param/ret classification.
    let (generics_decl, generics, s) = parse_generics_prefix(s)?;
    let open = s.find('(').ok_or_else(|| format!("sig missing `(`: {s}"))?;
    let mut depth = 0usize;
    let mut close = None;
    for (i, ch) in s.char_indices().skip(open) {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close.ok_or_else(|| format!("sig has unbalanced parens: {s}"))?;

    let params_text = &s[open + 1..close];
    let rest = s[close + 1..].trim();
    let arrow = rest
        .strip_prefix("->")
        .ok_or_else(|| format!("sig missing `->`: {s}"))?
        .trim();
    // `Result<T, String>` — T may itself contain commas? No (no tuples).
    // A bare type (`-> serde_json::Value`, `-> Vec<String>`) is also legal:
    // some corpus_lib fns never fail (B2 `make_multi_step_order_modification`).
    let (ret_ty, result_wrapped) = if let Some(inner) = arrow
        .strip_prefix("Result<")
        .and_then(|r| r.strip_suffix('>'))
    {
        let (ret_ty, err_ty) = split_top_level(inner, ',');
        let ret_ty = ret_ty.trim().to_string();
        if err_ty.trim() != "String" {
            return Err(format!("sig error type must be String: {s}"));
        }
        (ret_ty, true)
    } else {
        (arrow.to_string(), false)
    };
    let ret_kind = if let Some(inner) = ret_ty
        .strip_prefix("Option<")
        .and_then(|r| r.strip_suffix('>'))
        .filter(|g| generics.iter().any(|n| n == g.trim()))
    {
        // P3-3c: `Option<R>` with R declared in the generic prefix — the
        // transport pass-through; the caller-site turbofish supplies R.
        LibRetKind::Transport {
            generic: inner.trim().to_string(),
        }
    } else if let Some(g) = generics.iter().find(|g| g.as_str() == ret_ty.trim()) {
        // A BARE `<generic>` ret would be a non-opt form — no zero value
        // for implicit returns (same fail-closed rule as bare `S_..`).
        return Err(format!(
            "unsupported lib return type `{}` — spell `Option<{}>`",
            ret_ty, g
        ));
    } else {
        match ret_ty.as_str() {
            "bool" => LibRetKind::Bool,
            "i64" | "u64" | "i32" | "u32" | "usize" => LibRetKind::Num,
            "f64" | "f32" => LibRetKind::Float,
            "String" => LibRetKind::Str,
            "Option<String>" => LibRetKind::OptStr,
            "serde_json::Value" => LibRetKind::Json,
            "Vec<String>" => LibRetKind::VecStr,
            "Option<i64>" => LibRetKind::OptNum,
            "Option<Vec<String>>" => LibRetKind::OptVecStr,
            "serde_json::Map<String, serde_json::Value>" => LibRetKind::Map,
            "()" => LibRetKind::Unit,
            "Route" => LibRetKind::Route,
            // P3-3a: a boundary-struct return. The sig spells the struct name
            // (`S_..` / `Facet..`, either bare or `Option<..>`-wrapped); the
            // field table is attached by the lib translation entry (from the
            // typing facts' struct env) — parse only classifies here. `Route`
            // stays matched above; every other capitalized single path segment
            // is a boundary struct (the toml sig grammar has no other resident
            // capitalized type).
            other => {
                let (name, opt) = match other
                    .strip_prefix("Option<")
                    .and_then(|s| s.strip_suffix('>'))
                {
                    Some(inner) => (inner.trim(), true),
                    None => (other, false),
                };
                let legal = !name.is_empty()
                    && name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && !name.contains("::");
                if !legal || !opt && other.contains('<') {
                    return Err(format!("unsupported lib return type `{other}`"));
                }
                // Fail-closed: only the opt form is legal. A bare `S_..` ret has
                // no zero value for JS implicit-`undefined` fall-off (the
                // declared struct has no default), so nothing faithful can
                // lower `return;` / a missing tail — spell `Option<S_..>`.
                if !opt {
                    return Err(format!(
                        "unsupported lib return type `{other}` — spell `Option<{name}>` \
                     (the bare form has no zero value for implicit returns)"
                    ));
                }
                // The Option-ness lives in the spelled type text (`ret_ty` is
                // spliced verbatim into the emitted signature); the VALUE part
                // of the kind carries only the struct name. Every emitted ret
                // arm is therefore Option-shaped (`Some(..)` / `None`).
                LibRetKind::Struct {
                    name: name.to_string(),
                }
            }
        }
    };

    let mut params = Vec::new();
    for (i, raw) in split_all_top_level(params_text, ',')
        .into_iter()
        .enumerate()
    {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let (name, ty) = raw
            .split_once(':')
            .ok_or_else(|| format!("sig param `{raw}` is not `name: type`"))?;
        let trimmed = name.trim();
        let is_mut = trimmed.starts_with("mut ");
        let name = trimmed.trim_start_matches("mut ").to_string();
        let ty = ty.trim().to_string();
        if i == 0 {
            // `host: &dyn Host` — every lib fn takes it; not a JS param.
            continue;
        }
        let kind = match LibParamTy::of(&ty) {
            Some(k) => k,
            None => {
                // P3-3c: `&P` / `P` with P declared in the generic prefix —
                // the transport payload slot.
                let bare = ty
                    .trim()
                    .trim_start_matches('&')
                    .trim_start_matches("mut ")
                    .trim();
                if generics.iter().any(|g| g == bare) {
                    LibParamTy::GenSer
                } else {
                    return Err(format!("unsupported lib param type `{ty}` in `{raw}`"));
                }
            }
        };
        params.push(LibParam {
            name,
            ty,
            kind,
            is_mut,
        });
    }

    // Rebuild the declaration text with the RUST spellings of the param
    // names (`fieldMapping` -> `field_mapping`, `SQL` -> `sql`): the sig text
    // is config data and follows JS naming, but the emitted fn must satisfy
    // rustc's non_snake_case. The conversion is the SAME function the body
    // spelling table uses (`binding_spelling`), so the declared binding and
    // every body reference agree. `name` stays the JS name for the toml-table
    // lookups (absent_sentinels / call_mappings) and the JS-param check.
    let mut decl_text = String::from("(host: &dyn Host");
    for p in &params {
        decl_text.push_str(", ");
        if p.is_mut {
            decl_text.push_str("mut ");
        }
        decl_text.push_str(&super::stmt::binding_spelling(&p.name));
        decl_text.push_str(": ");
        decl_text.push_str(&p.ty);
    }
    decl_text.push(')');
    decl_text.push_str(rest);
    // P3-3c: the generic prefix leads the emitted signature verbatim.
    let decl_text = format!("{generics_decl}{decl_text}");

    Ok(LibSig {
        rust_name: rust_name.to_string(),
        decl_text,
        params,
        ret_kind,
        // The driver (lib_layer) attaches the field table for Struct kinds
        // after parsing — parse_sig only classifies.
        ret_struct_fields: None,
        ret_ty,
        result_wrapped,
        is_async: true,
        generics,
    })
}

/// P3-3c: split the optional `<..>` generic prefix off a sig. Returns the
/// verbatim prefix text (empty when absent), the declared names, and the
/// remainder.
fn parse_generics_prefix(s: &str) -> Result<(String, Vec<String>, &str), String> {
    if !s.starts_with('<') {
        return Ok((String::new(), Vec::new(), s));
    }
    let mut depth = 0usize;
    let mut close = None;
    for (i, ch) in s.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close.ok_or_else(|| format!("sig has unbalanced generics: {s}"))?;
    let decl = s[..=close].to_string();
    let names: Vec<String> = split_all_top_level(&s[1..close], ',')
        .into_iter()
        .map(|g| g.split(':').next().unwrap_or("").trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    Ok((decl, names, s[close + 1..].trim_start()))
}

/// Split on the first `sep` that is not inside `<>` / `()` / `[]`.
fn split_top_level(s: &str, sep: char) -> (String, String) {
    let mut depth = 0i32;
    for (i, ch) in s.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            _ if ch == sep && depth == 0 => {
                return (s[..i].to_string(), s[i + sep.len_utf8()..].to_string());
            }
            _ => {}
        }
    }
    (s.to_string(), String::new())
}

fn split_all_top_level(s: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            _ if ch == sep && depth == 0 => {
                out.push(s[start..i].to_string());
                start = i + sep.len_utf8();
            }
            _ => {}
        }
    }
    out.push(s[start..].to_string());
    out
}

/// Convert the value of a JS `return` into the declared lib return type.
///
/// `v.code` is used at most once per arm — it can be a fallible host call.
pub(crate) fn lib_return_expr(
    v: &super::jsvalue::JsValue,
    kind: LibRetKind,
    ctx: &RouteCtx,
) -> Result<String, TranslateError> {
    use super::jsvalue::JsType;
    let code = &v.code;
    let fail = |want: &str| {
        TranslateError::unsupported(
            "lib_return_type",
            format!("JS value is {}, declared return is {}", v.ty.name(), want),
        )
    };
    Ok(match kind {
        LibRetKind::Bool => match v.ty {
            JsType::Bool => code.clone(),
            JsType::Json => format!("{}.as_bool().unwrap_or(false)", code),
            _ => return Err(fail("bool")),
        },
        LibRetKind::Num => match v.ty {
            JsType::Num => code.clone(),
            JsType::Float => format!("({}) as i64", code),
            JsType::Str => format!("({}).trim().parse::<i64>().unwrap_or(0)", code),
            JsType::OptStr => format!(
                "({}).and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0)",
                code
            ),
            // N17e: `return null` on a Num-declared lib fn
            // (sync.js getDistance). JS null is falsy and every corpus call
            // site only reads truthiness or interpolates `distance || ''`,
            // so null collapses to 0 — identical observable behavior.
            JsType::Any => "0".to_string(),
            JsType::Json => format!("{}.as_i64().unwrap_or(0)", code),
            _ => return Err(fail("i64")),
        },
        LibRetKind::Float => match v.ty {
            JsType::Float => code.clone(),
            JsType::Num => crate::rust_translator::expr::as_f64_wrapped(code),
            JsType::Str => format!("({}).trim().parse::<f64>().unwrap_or(0.0)", code),
            JsType::Json => format!("{}.as_f64().unwrap_or(0.0)", code),
            _ => return Err(fail("f64")),
        },
        LibRetKind::Str => match v.ty {
            // A string literal is a `&str` — the declared return is `String`.
            JsType::Str if code.starts_with('"') => format!("{code}.to_string()"),
            // A BORROWED `&str` (a lib param kept as `&str`, sync.js
            // desensitization `return raw`): the declared return is an
            // owned String, so the borrow materializes. An owned String
            // passes through unchanged (a `.to_string()` there would be
            // clippy useless_to_string).
            JsType::Str if v.borrowed_str => format!("{code}.to_string()"),
            JsType::Str => code.clone(),
            // A JS fn whose returns mix strings with a number
            // (util.js getAgeFromIDCard: `return ''` sentinel | `return
            // age`) keeps its JS semantics under a String signature —
            // every corpus consumer interpolates (`${..}`) or stringifies
            // the result, so `age.to_string()` is the same value the JS
            // producer would have handed over. The old i64 signature
            // collapsed `''` to 0 and killed the caller's `age === ''`
            // guard (create_order preAddCustomAge) entirely.
            JsType::Num => format!("{code}.to_string()"),
            JsType::OptStr => format!("{}.unwrap_or_default()", code),
            JsType::Json => format!("{}.as_str().map(str::to_string).unwrap_or_default()", code),
            _ => return Err(fail("String")),
        },
        LibRetKind::OptStr => match v.ty {
            JsType::OptStr => code.clone(),
            // JS `x || null` on a string: empty collapses to absent.
            JsType::Str => format!("Some({0}).filter(|s: &String| !s.is_empty())", code),
            JsType::Json => format!("{}.as_str().map(str::to_string)", code),
            _ => return Err(fail("Option<String>")),
        },
        // S2: an optional number (`Option<i64>`): `return null` (the format
        // guard, lowered as a Null Value / Any) is absent — None; the
        // number path wraps in Some.
        LibRetKind::OptNum => match v.ty {
            JsType::Num => format!("Some({code})"),
            JsType::OptNum => code.clone(),
            JsType::Any => "None".to_string(),
            JsType::Json => format!("{}.as_i64()", code),
            _ => return Err(fail("Option<i64>")),
        },
        LibRetKind::Json => match v.ty {
            JsType::Json => code.clone(),
            _ => v.to_json_value(),
        },
        LibRetKind::Map => match v.ty {
            // A JS object literal translated to `Value` becomes the declared
            // map by extracting the object layer (B2 `flattenFieldMapping`).
            JsType::Json => format!("{}.as_object().cloned().unwrap_or_default()", code),
            _ => return Err(fail("serde_json::Map<String, serde_json::Value>")),
        },
        // `()` returns discard the value: a bare `return` / falling off the
        // end with a discarded tail expression (`saveErrorBill`).
        LibRetKind::Unit => "()".to_string(),
        // Route decisions: the route-constructor lowering already rendered
        // the configured struct's constructor call — pass it through.
        LibRetKind::Route => match v.ty {
            JsType::Struct | JsType::Any => code.clone(),
            _ => return Err(fail("Route")),
        },
        // P3-3a: a boundary-struct return (B-plan: construct-once-typed).
        // The ret-position object literal was ALREADY emitted as the struct
        // literal by the object-literal arm (`translate_object_expr`'s
        // ret-struct branch) — pass it through. The fallback arms below
        // cover values that lowered into the Value domain before their
        // return position was known (a conditional `x ? {..} : null`, a
        // passthrough param): bind once, read every field OUT typed (the
        // shared extraction primitive), assemble the struct literal. A
        // Value::Null (the JS `return null` exits) reads as None — the
        // opt-form null branch; malformed PRESENT objects are a hard error.
        LibRetKind::Struct { name } => match v.ty {
            // The ret-position object literal was already emitted as the
            // struct literal by the object-literal arm — the ret kind is
            // Option-shaped (parse only admits the opt form), so wrap in
            // Some(..).
            JsType::Struct => format!("Some({code})"),
            JsType::Json | JsType::Any => {
                // The JS null/undefined exits lowered as a Null Value —
                // the opt form's None branch (JS null on `?.` consumers
                // reads falsy, Rust None likewise; a PRESENT-but-empty
                // object takes the Some path below).
                let as_json = if v.ty == JsType::Json {
                    code.trim().to_string()
                } else {
                    v.to_json_value()
                };
                if as_json.trim() == "serde_json::Value::Null" {
                    "None".to_string()
                } else {
                    let fields = ret_struct_field_table(ctx).ok_or_else(|| fail(&name))?;
                    format!(
                        "{{ let __boundary_ret = {};\nSome({}) }}",
                        code,
                        struct_literal_from_value("__boundary_ret", &name, &fields)?
                    )
                }
            }
            _ => return Err(fail(&name)),
        },
        // P3-3c: a transport pass-through — the body hands a polled
        // response value to the caller-site monomorphization as `Option<R>`.
        // The tail value is a Value-domain response (`resp.golang` /
        // `resp`); null/undefined reads None (the JS exit paths), a present
        // value deserializes into the site's read-set projection R. A
        // projection mismatch is a hard error — the response shape
        // contradicts the compiled read set.
        LibRetKind::Transport { generic } => {
            let as_json = match v.ty {
                JsType::Json => code.clone(),
                JsType::OptJson => {
                    // `resp.field` lowered as an optional-chained leaf —
                    // materialize the Option<Value> and null the absent case.
                    format!("{}.unwrap_or(serde_json::Value::Null)", code)
                }
                // A JS `return null` / `return;` exit — the opt-form None
                // branch (the transport's null pass-through).
                JsType::Any => v.to_json_value(),
                _ => return Err(fail("Option<R>")),
            };
            format!(
                "{{ let __transport_ret = {as_json};\n\
                 if __transport_ret.is_null() {{ None }} else {{ \
                 Some(serde_json::from_value::<{generic}>(__transport_ret).map_err(|e| \
                 format!(\"boundary transport `{generic}` does not match its read-set projection: {{e}}\"))?) }} }}"
            )
        }
        LibRetKind::VecStr => match v.ty {
            JsType::VecStr => code.clone(),
            // An EMPTY array literal (`return []`, ai.js getAIOfferList
            // task-164) lowers as the `&[]` slice reference — `.to_vec()`
            // there is an empty element-type that cannot infer. The empty
            // list IS `Vec::new()`.
            JsType::StrArr if code.trim() == "&[]" => "Vec::new()".to_string(),
            JsType::StrArr => format!("{}.to_vec()", code),
            // A JSON-rendered leaf (`res.lrange` -> `"[1,2]"`) parses back
            // into the list; a real array Value goes through `from_value`.
            // The block keeps `<expr>` evaluated exactly once.
            _ => format!(
                "{{ let __lib_v = {}; match __lib_v {{ \
                   serde_json::Value::String(s) => serde_json::from_str::<Vec<String>>(&s).unwrap_or_default(), \
                   other => serde_json::from_value::<Vec<String>>(other).unwrap_or_default(), \
                 }} }}",
                if v.ty == JsType::Json {
                    code.clone()
                } else {
                    v.to_json_value()
                }
            ),
        },
        // P0-4b: the optional string-list return. A NULL literal (the
        // JS `return null` not-sampled paths) lowers as the Null Value in
        // whichever carrier it took — test the Json rendering, not the
        // original code text (an Any-carried null renders through
        // to_json_value()).
        LibRetKind::OptVecStr => {
            let as_json = if v.ty == JsType::Json {
                code.trim().to_string()
            } else {
                v.to_json_value()
            };
            if as_json.trim() == "serde_json::Value::Null" {
                "None".to_string()
            } else {
                match v.ty {
                    // A typed Vec<String> (the `return await getAIOfferList(..)`
                    // tail — the awaited lib call types VecStr).
                    JsType::VecStr => format!("Some({})", code),
                    // An empty array literal in an optional-list slot:
                    // `return []` is Some(empty) in JS (an array is not
                    // null).
                    JsType::StrArr if code.trim() == "&[]" => "Some(Vec::new())".to_string(),
                    JsType::StrArr => format!("Some({}.to_vec())", code),
                    // A dynamic Value (by-name dispatch): decode as the
                    // list (non-list shapes collapse to Some(empty) — the
                    // same lenient decode the VecStr arm established).
                    _ => format!(
                        "{{ let __lib_v = {jv}; Some(serde_json::from_value::<Vec<String>>(__lib_v).unwrap_or_default()) }}",
                        jv = as_json
                    ),
                }
            }
        }
    })
}

/// Is `name` used as a JSON value inside `body`? `JSON.stringify(p)` is the
/// signal that cannot be seen from the param's own text (no `.`/`[` follows).
/// JS params are mutable locals — collect the declared parameter names the
/// body REASSIGNS (`isp = "1"`). Only simple identifier targets count; member
/// writes (`data["x"] = ..`) are not parameter reassignments.
fn reassigned_param_names(
    fn_decl: &oxc::ast::ast::Function<'_>,
) -> std::collections::HashSet<String> {
    use oxc::ast::ast::AssignmentTarget;
    use oxc::ast_visit::{Visit, walk};

    let mut names: Vec<String> = Vec::new();
    for item in &fn_decl.params.items {
        if let oxc::ast::ast::BindingPattern::BindingIdentifier(id) = &item.pattern {
            names.push(id.name.to_string());
        }
    }
    if names.is_empty() {
        return std::collections::HashSet::new();
    }

    struct AssignScan<'a> {
        names: &'a [String],
        hits: std::collections::HashSet<String>,
    }
    impl<'a, 'b> Visit<'b> for AssignScan<'a> {
        fn visit_assignment_expression(&mut self, it: &oxc::ast::ast::AssignmentExpression<'b>) {
            if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
                if self.names.iter().any(|n| n == id.name.as_str()) {
                    self.hits.insert(id.name.to_string());
                }
            }
            walk::walk_assignment_expression(self, it);
        }
    }
    let mut scan = AssignScan {
        names: &names,
        hits: std::collections::HashSet::new(),
    };
    if let Some(body) = &fn_decl.body {
        for s in &body.statements {
            scan.visit_statement(s);
        }
    }
    scan.hits
}

fn used_as_json(name: &str, body: &str) -> bool {
    if matches!(
        super::infer_lib_param_kind(name, body),
        super::ParamKind::Json
    ) {
        return true;
    }
    // `JSON.stringify(` + optional ws + name + optional ws + `)`
    let mut from = 0usize;
    while let Some(pos) = body[from..].find("JSON.stringify") {
        let mut i = from + pos + "JSON.stringify".len();
        let bytes = body.as_bytes();
        while i < bytes.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'(' {
            i += 1;
            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            if body[i..].starts_with(name) {
                let mut j = i + name.len();
                while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b')' {
                    return true;
                }
            }
        }
        from += pos + 1;
    }
    false
}

fn find_fn<'a>(program: &'a oxc::ast::ast::Program<'a>, js_name: &str) -> Option<&'a Function<'a>> {
    use oxc::ast::ast::Statement;
    for stmt in program.body.iter() {
        let fd: Option<&Function<'_>> = match stmt {
            Statement::FunctionDeclaration(fd) => Some(fd),
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::FunctionDeclaration(fd) => Some(fd),
                _ => None,
            },
            _ => None,
        };
        if let Some(fd) = fd {
            if fd
                .id
                .as_ref()
                .map(|i| i.name.as_str() == js_name)
                .unwrap_or(false)
            {
                return Some(fd);
            }
        }
    }
    None
}

/// Every NON-NULLABLE param the body tests against `null` / `undefined`.
///
/// JS expresses "was this optional argument passed?" as `x != null` (the
/// parameter carries a `= null` default). A declared Rust param that cannot
/// hold null — `i64`, `&str`, `bool`, `Vec<String>` — answers that question by
/// accident (`x !== null` lowers to `!(false)`, a tautology) and silently
/// kills the other branch. `redis.js`'s `if (seconds !== null)` is exactly
/// this: with `seconds: i64` the emitted `if !(false)` always takes the SETEX
/// arm and the plain-SET arm becomes dead code.
///
/// There is no faithful lowering without knowing what the corpus passes for
/// "absent" — that is a boundary convention, not a translation rule. So the
/// caller must declare it per parameter (`absent_sentinels`); a hit WITHOUT a
/// declared sentinel fails the function rather than guessing.
fn null_tested_nonnullable_params(fn_decl: &Function<'_>, params: &[LibParam]) -> Vec<String> {
    use oxc::ast::ast::{BinaryOperator, Expression};
    use oxc::ast_visit::{Visit, walk};

    struct Scan<'p> {
        params: &'p [LibParam],
        hits: Vec<String>,
    }

    impl<'a> Visit<'a> for Scan<'_> {
        fn visit_binary_expression(&mut self, it: &oxc::ast::ast::BinaryExpression<'a>) {
            let cmp = matches!(
                it.operator,
                BinaryOperator::Equality
                    | BinaryOperator::Inequality
                    | BinaryOperator::StrictEquality
                    | BinaryOperator::StrictInequality
            );
            if cmp {
                let (id, other) = match (&it.left, &it.right) {
                    (Expression::Identifier(id), other) => (Some(id), other),
                    (other, Expression::Identifier(id)) => (Some(id), other),
                    _ => (None, &it.left),
                };
                if is_nullish(other) {
                    if let Some(id) = id {
                        let name = id.name.as_str();
                        let non_nullable = self.params.iter().any(|p| {
                            p.name == name
                                && matches!(
                                    p.kind,
                                    LibParamTy::Str
                                        | LibParamTy::Num
                                        | LibParamTy::Float
                                        | LibParamTy::Bool
                                        | LibParamTy::VecStr
                                )
                        });
                        if non_nullable && !self.hits.iter().any(|h| h == name) {
                            self.hits.push(name.to_string());
                        }
                    }
                }
            }
            walk::walk_binary_expression(self, it);
        }
    }

    let mut scan = Scan {
        params,
        hits: Vec::new(),
    };
    scan.visit_function(fn_decl, oxc::syntax::scope::ScopeFlags::empty());
    scan.hits
}

/// `null`, or the bare `undefined` identifier (the other spelling of "absent").
pub(crate) fn is_nullish(e: &oxc::ast::ast::Expression<'_>) -> bool {
    use oxc::ast::ast::Expression;
    match e {
        Expression::NullLiteral(_) => true,
        Expression::Identifier(id) => id.name.as_str() == "undefined",
        _ => false,
    }
}

/// Render the declared sentinel as a Rust literal of the param's own type.
///
/// The value is NOT spliced verbatim: a `toml` string is emitted as a Rust
/// string literal (escaped), an integer as a bare integer, and so on. That
/// keeps the common cases (`seconds = 0`, `status = ""`) obvious in the
/// config. A sentinel type that cannot be compared against the declared param
/// type is a config error, reported with both sides named.
fn sentinel_literal(param: &LibParam, v: &toml::Value) -> Result<String, String> {
    let mismatch = |what: &str| {
        format!(
            "absent_sentinels.{} is {what}, but its declared type is `{}`",
            param.name, param.ty
        )
    };
    Ok(match (param.kind, v) {
        (LibParamTy::Num, toml::Value::Integer(n)) => n.to_string(),
        (LibParamTy::Float, toml::Value::Float(f)) => format!("{f:?}"),
        (LibParamTy::Float, toml::Value::Integer(n)) => format!("{n}.0"),
        (LibParamTy::Str, toml::Value::String(s)) => format!("{s:?}"),
        (LibParamTy::Bool, toml::Value::Boolean(b)) => b.to_string(),
        (LibParamTy::VecStr, toml::Value::Array(a)) => format!(
            "vec![{}]",
            a.iter()
                .map(|it| match it {
                    toml::Value::String(s) => Ok(format!("{s:?}.to_string()")),
                    _ => Err(mismatch("an array with a non-string element")),
                })
                .collect::<Result<Vec<_>, _>>()?
                .join(", ")
        ),
        (LibParamTy::OptStr, _) => {
            return Err(mismatch(
                "declared for an optional param (Option<T> already answers null; drop the sentinel)",
            ));
        }
        (LibParamTy::Json, _) => {
            return Err(mismatch(
                "declared for a serde_json::Value param (null is representable; drop the sentinel)",
            ));
        }
        _ => return Err(mismatch("of the wrong TOML type")),
    })
}

/// Translate one lib-layer function.
///
/// `absent_sentinels` is the row's `[[host.native_functions]] absent_sentinels`
/// map (param name -> the value the Rust caller passes to mean "not given").
/// It is consumed only where the JS tests an optional param against `null`
/// while the preserved signature declares a non-nullable type.
/// N23c: does the fn body MUTATE `param` in place? Catches every shape the
/// mutation emitters produce on a `serde_json::Value` binding:
/// assignment through a member chain rooted at the param (`obj[i] = ..`,
/// `obj.k = ..`, `obj = ..`), `delete obj[..]`, and receiver-mutating
/// method calls (`obj.splice(i, 1)` / `.push` / `.pop` / ...).
fn lib_body_mutates_param(body: &oxc::ast::ast::FunctionBody<'_>, param: &str) -> bool {
    use oxc::ast::ast::{CallExpression, Expression, SimpleAssignmentTarget, UnaryOperator};
    use oxc::ast_visit::{Visit, walk};

    fn member_root(e: &Expression) -> Option<String> {
        match e {
            Expression::Identifier(id) => Some(id.name.to_string()),
            Expression::StaticMemberExpression(m) => member_root(&m.object),
            Expression::ComputedMemberExpression(c) => member_root(&c.object),
            Expression::ParenthesizedExpression(p) => member_root(&p.expression),
            _ => None,
        }
    }

    struct Scan<'b> {
        param: &'b str,
        hit: bool,
    }
    impl<'a> Visit<'a> for Scan<'_> {
        fn visit_simple_assignment_target(&mut self, it: &SimpleAssignmentTarget<'a>) {
            match it {
                SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => {
                    if id.name == self.param {
                        self.hit = true;
                    }
                }
                SimpleAssignmentTarget::StaticMemberExpression(m) => {
                    if member_root(&m.object).as_deref() == Some(self.param) {
                        self.hit = true;
                    }
                }
                SimpleAssignmentTarget::ComputedMemberExpression(c)
                    if member_root(&c.object).as_deref() == Some(self.param) =>
                {
                    self.hit = true;
                }
                _ => {}
            }
            walk::walk_simple_assignment_target(self, it);
        }

        fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
            // `obj.splice(i, 1)` / `obj.push(..)` — the emitted Rust takes a
            // `&mut` receiver (see the mod.rs ParamShapeScan list).
            if let Expression::StaticMemberExpression(m) = &it.callee {
                if matches!(
                    m.property.name.as_str(),
                    "push" | "pop" | "shift" | "unshift" | "splice" | "reverse" | "sort" | "fill"
                ) && member_root(&m.object).as_deref() == Some(self.param)
                {
                    self.hit = true;
                }
            }
            walk::walk_call_expression(self, it);
        }

        fn visit_unary_expression(&mut self, it: &oxc::ast::ast::UnaryExpression<'a>) {
            if it.operator == UnaryOperator::Delete
                && member_root(&it.argument).as_deref() == Some(self.param)
            {
                self.hit = true;
            }
            walk::walk_unary_expression(self, it);
        }
    }
    let mut scan = Scan { param, hit: false };
    scan.visit_function_body(body);
    scan.hit
}

pub fn translate_lib_fn(
    rel_path: &str,
    js_source: &str,
    schema: Option<&crate::schema_parser::Schema>,
    symbol_table: Option<&crate::symbol_table::SymbolTable>,
    js_name: &str,
    sig: &LibSig,
    absent_sentinels: &std::collections::BTreeMap<String, toml::Value>,
) -> TranslateOutcome {
    // N28: namespace-import member calls (`SyncPub.newMsg(..)`) normalize to
    // plain calls before parsing (see normalize_namespace_member_calls).
    let normalized_source;
    let js_source = match super::normalize_namespace_member_calls(js_source) {
        std::borrow::Cow::Borrowed(s) => s,
        std::borrow::Cow::Owned(o) => {
            normalized_source = o;
            normalized_source.as_str()
        }
    };
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel_path).unwrap_or_default();
    let ret = Parser::new(&allocator, js_source, source_type).parse();
    if !ret.diagnostics.is_empty() {
        let first = ret
            .diagnostics
            .first()
            .map(|d| d.to_string())
            .unwrap_or_default();
        return TranslateOutcome::Failed(TranslateError::ParseFailed(first));
    }
    let program = ret.program;
    let Some(fn_decl) = find_fn(&program, js_name) else {
        return TranslateOutcome::Failed(TranslateError::NoRouteFunction(format!(
            "lib fn `{js_name}` not found in {rel_path}"
        )));
    };
    let Some(fn_body) = fn_decl.body.as_deref() else {
        return TranslateOutcome::Failed(TranslateError::unsupported("lib_body_missing", js_name));
    };

    let js_params: Vec<String> = fn_decl
        .params
        .items
        .iter()
        .map(|p| match &p.pattern {
            oxc::ast::ast::BindingPattern::BindingIdentifier(id) => id.name.to_string(),
            // `retry = 3` — a defaulted param binds the same name. The
            // declared sig covers the arity; the default only fires for
            // call sites that omit the arg (every corpus call site passes
            // it — faceidPull L16). Marshalling an omitted arg is the
            // caller's concern (lib_facade_call keys off the row's args).
            oxc::ast::ast::BindingPattern::AssignmentPattern(ap) => match &ap.left {
                oxc::ast::ast::BindingPattern::BindingIdentifier(id) => id.name.to_string(),
                _ => String::new(),
            },
            _ => String::new(),
        })
        .collect();
    if js_params.iter().any(|p| p.is_empty()) {
        return TranslateOutcome::Failed(TranslateError::unsupported(
            "lib_param_pattern",
            format!("`{js_name}` destructures a parameter"),
        ));
    }
    if js_params.len() > sig.params.len() {
        return TranslateOutcome::Failed(TranslateError::unsupported(
            "lib_param_arity",
            format!(
                "`{js_name}` declares {} params, sig has {}",
                js_params.len(),
                sig.params.len()
            ),
        ));
    }

    let mut ctx = RouteCtx::new(rel_path, js_source, None);
    if let Some(s) = schema {
        ctx = ctx.with_schema(s);
    }
    ctx.in_helper.set(true);
    ctx.in_lib.set(true);
    ctx.lib_is_async.set(sig.is_async);
    *ctx.lib_ret.borrow_mut() = Some(sig.ret_kind.clone());
    *ctx.lib_ret_struct_fields.borrow_mut() = sig.ret_struct_fields.clone();
    ctx.lib_ret_wrapped.set(sig.result_wrapped);
    super::stmt::populate_lookups(&mut ctx, rel_path, symbol_table);

    // Signature/nullability conflict (see the scan's doc comment): the JS
    // parameter is optional, the declared Rust type is not. A declared
    // sentinel turns the test into a real comparison; without one the
    // function has no faithful lowering, so it stays handwritten.
    for param_name in null_tested_nonnullable_params(fn_decl, &sig.params) {
        let param = sig.params.iter().find(|p| p.name == param_name);
        let Some(v) = absent_sentinels.get(&param_name) else {
            return TranslateOutcome::Failed(TranslateError::unsupported(
                "lib_absent_sentinel",
                format!(
                    "`{js_name}` tests `{param_name}` against null, but its declared type `{}` cannot hold null — declare `absent_sentinels.{{ {param_name} = <the value that means absent> }}`",
                    param.map(|p| p.ty.as_str()).unwrap_or("?")
                ),
            ));
        };
        let lit = match param.map(|p| sentinel_literal(p, v)) {
            Some(Ok(lit)) => lit,
            Some(Err(e)) => {
                return TranslateOutcome::Failed(TranslateError::unsupported(
                    "lib_absent_sentinel",
                    format!("`{js_name}`: {e}"),
                ));
            }
            None => unreachable!("name came from sig.params"),
        };
        ctx.lib_sentinels.borrow_mut().insert(param_name, lit);
    }

    // Same body pre-scans as the helper/entry paths: without them a local
    // empty array binds `Vec<String>` and the later `.push(..)` fails to
    // compile.
    {
        ctx.json_vec_hints
            .borrow_mut()
            .extend(super::stmt::scan_json_vec_hints(&fn_body.statements));
        ctx.null_arr_hints
            .borrow_mut()
            .extend(super::stmt::scan_null_arr_hints(&fn_body.statements));
        // B5d pass 8: the borrow/use analysis for lib bodies too (the
        // helper/entry paths go through install_body_hints).
        ctx.for_of_consume
            .borrow_mut()
            .extend(super::stmt::scan_for_of_consume(&fn_body.statements));
        for (name, spans) in super::stmt::scan_ident_ref_spans(&fn_body.statements) {
            ctx.ident_ref_spans
                .borrow_mut()
                .entry(name)
                .or_default()
                .extend(spans);
        }
        ctx.num_var_hints
            .borrow_mut()
            .extend(super::stmt::scan_num_var_hints(&fn_body.statements));
        ctx.json_var_hints
            .borrow_mut()
            .extend(super::stmt::scan_json_var_hints(&fn_body.statements));
        ctx.str_var_hints
            .borrow_mut()
            .extend(super::stmt::scan_str_var_hints(&fn_body.statements));
        ctx.json_index_hints
            .borrow_mut()
            .extend(super::stmt::scan_json_index_hints(&fn_body.statements));
        ctx.member_write_hints
            .borrow_mut()
            .extend(super::stmt::scan_member_write_hints(&fn_body.statements));
        ctx.json_arr_hints
            .borrow_mut()
            .extend(super::stmt::scan_json_arr_hints(&fn_body.statements));
        // N21/N20: array-slot hints (array-exclusive method receivers and
        // array-literal assignments) — getDeliveryResult's
        // `let deliveredList = []` + `deliveredList.filter(..)` needs the
        // declaration bound as a `serde_json::Value` slot or the filter
        // element misbinds as a string (member_on_str_elem_param).
        ctx.json_slot_hints
            .borrow_mut()
            .extend(super::stmt::scan_json_slot_hints(&fn_body.statements));
        ctx.json_map_hints
            .borrow_mut()
            .extend(super::stmt::scan_json_map_hints(&fn_body.statements));
        // N25: Date-setter receivers are reassigned by the lowering — the
        // declaration must emit `let mut` (convertTimeFormat's `const date`).
        ctx.date_set_roots
            .borrow_mut()
            .extend(super::stmt::scan_date_set_roots(&fn_body.statements));
        // Unused-mut kill: the reassignment-target scan (params included, so
        // a param the body reassigns marks itself). The lib param preludes
        // keep their own dedicated mut scans; the body decls gate through
        // `ctx.js_mut_needed`, whose first term is this set.
        ctx.mut_targets
            .borrow_mut()
            .extend(super::stmt::scan_mut_targets(
                Some(&fn_decl.params),
                &fn_body.statements,
            ));
        // Same span-layer contract as `install_body_hints`: the lib fn pushes
        // its own layer (its ctx is fn-private, the layer is never popped —
        // translation of this fn is the last thing that reads it).
        ctx.push_mut_span_layer();
        {
            let (writes, decls) =
                super::stmt::scan_mut_binding_layout(Some(&fn_decl.params), &fn_body.statements);
            let mut layers = ctx.mut_target_spans.borrow_mut();
            let layer = layers.last_mut().expect("pushed above");
            for (name, spans) in writes {
                layer.writes.entry(name).or_default().extend(spans);
            }
            for (name, spans) in decls {
                layer.decls.entry(name).or_default().extend(spans);
            }
            for (name, span) in
                super::stmt::scan_iter_write_through_roots_spans(&fn_body.statements)
            {
                layer.writes.entry(name).or_default().push(span);
            }
            // N25: Date-setter calls are real writes — span-install them so
            // the decl gate answers through the standard window rules.
            for (name, span) in super::stmt::scan_date_set_roots_spans(&fn_body.statements) {
                layer.writes.entry(name).or_default().push(span);
            }
            // Pair-split per-part writes (push/unshift on `x.<field>`).
            for (name, field, span) in super::stmt::scan_member_vec_part_writes(&fn_body.statements)
            {
                layer
                    .part_writes
                    .entry(name)
                    .or_default()
                    .push((field, span));
            }
        }
        ctx.template_vars
            .borrow_mut()
            .extend(super::stmt::scan_template_vars(&program));
        // Unique rust spellings for lib bodies too — the entry/helper/nested
        // paths install through `install_body_hints`; the lib body collects
        // its hints by hand (the block above), so the spelling table joins
        // here: UPPER_SNAKE JS bindings (`const EARTH_RADIUS_WGS84 = ...`,
        // sig params like `SQL`) must normalize like every other binding or
        // the crate-root non_snake_case warnings come back.
        {
            let mut sp = ctx.rust_spelling.borrow_mut();
            for (js, rust) in
                super::stmt::scan_rust_spelling(Some(&fn_decl.params), &fn_body.statements)
            {
                sp.entry(js).or_insert(rust);
            }
        }
    }
    ctx.local_fn_names
        .extend(super::stmt::scan_local_fn_names(&program));
    ctx = ctx.with_literal_const_text(super::stmt::find_literal_const_text(&program));

    // Unresolved free identifiers would be captures — a lib module has no
    // entry scope to capture from, so this is a hard failure (module-level
    // consts resolve through `const_lookup` / runtime globals).
    let (unresolved, _bound) = super::unresolved_free_idents(fn_decl, &ctx);
    // N28: whitelisted free-global reads are runtime environment facts —
    // `translate_identifier` lowers them to `host.global_get(..)`, so they
    // are not translation blockers here.
    let unresolved: Vec<&str> = unresolved
        .iter()
        .filter(|n| !crate::host_table::is_free_global_read(n))
        .map(|n| n.as_str())
        .collect();
    if let Some(free) = unresolved.first() {
        return TranslateOutcome::Failed(TranslateError::unsupported(
            "lib_free_ident",
            format!("`{js_name}` references `{free}` (no entry scope to capture it from)"),
        ));
    }

    let body_text = &js_source[fn_body.span.start as usize..fn_body.span.end as usize];
    let reassigned = reassigned_param_names(fn_decl);
    let mut prelude = String::new();
    let mut scope = Scope::new();

    for (i, js_name_param) in js_params.iter().enumerate() {
        let param = &sig.params[i];
        // A Rust keyword param (`type`) is spelled `r#type` in the sig text;
        // the JS-side name is the bare identifier. Compare unqualified.
        let sig_name = param.name.strip_prefix("r#").unwrap_or(&param.name);
        if sig_name != *js_name_param {
            return TranslateOutcome::Failed(TranslateError::unsupported(
                "lib_param_name",
                format!(
                    "`{js_name}` param {} is `{}`, sig declares `{}`",
                    i, js_name_param, param.name
                ),
            ));
        }
        let ident = rust_ident(js_name_param);
        // Text-boundary JSON params: decode once, then treat as a Value.
        // `mut` only when the body reassigns or writes through the decoded
        // object (`data["import"] = ...` -> `get_mut`) — the reassignment
        // scan + member-write hints (`js_mut_needed`), not unconditionally.
        //
        // N16: a parse failure falls back to the STRING value instead of
        // Null — the boundary carries "any JS value in serialized form",
        // and a plain (non-JSON) string IS a JS string value, not
        // `undefined`. `toStr("abc")` must read `typeof raw === "string"`
        // and stringify to `"\"abc\""`, which the Null fallback broke
        // (it collapsed every non-JSON text to the absent value). Params
        // that genuinely receive serialized arrays/objects always parse,
        // so the fallback never fires for them.
        // P3-3c: a generic transport payload (`data: &P`) binds as a
        // borrowed generic slot — no prelude decode. The only supported
        // body use is `JSON.stringify(data)` (serialized directly).
        if param.kind == LibParamTy::GenSer {
            scope.declare_ref(js_name_param, VarKind::GenericSer);
            continue;
        }
        // S3d pilot: a flipped struct param rehydrates a Value local — the
        // signature is Value-free while the body keeps its Value-domain
        // lowering byte-identical. `to_value` is lossless for the evidenced
        // field set (D-12's naming derives the struct from the param's own
        // body reads, so every read the body makes is a struct field); a
        // JSON with EXTRA members marshalled at the call site silently
        // drops them, but the body never reads beyond its evidence.
        if param.kind == LibParamTy::StructRef {
            let kw = if ctx.js_mut_needed(js_name_param) {
                "let mut"
            } else {
                "let"
            };
            prelude.push_str(&format!(
                "    {kw} {ident}: serde_json::Value = \
                 serde_json::to_value({ident}).unwrap_or_default();\n"
            ));
            scope.declare(js_name_param, VarKind::JsonValue);
            continue;
        }
        if param.kind == LibParamTy::OptJson {
            // Some(&v) -> v (owned), None (the caller omitted the arg) ->
            // Null — undefined's Value carrying. A downstream `obj ?? {}`
            // then reads the JsonValue coalesce arm (is_null fallback),
            // exactly the JS spelling's semantics.
            let take = if param.ty.contains('&') {
                // `Option<&serde_json::Value>`: match binds v: &Value —
                // clone to the owned shadow. (`Option<serde_json::Value>`
                // moves the value as-is.)
                "v.clone()"
            } else {
                "v"
            };
            prelude.push_str(&format!(
                "    let {ident}: serde_json::Value = match {ident} {{ Some(v) => {take}, None => serde_json::Value::Null }};\n"
            ));
            scope.declare(js_name_param, VarKind::JsonValue);
            continue;
        }
        if param.kind == LibParamTy::Str && used_as_json(js_name_param, body_text) {
            let kw = if ctx.js_mut_needed(js_name_param) {
                "let mut"
            } else {
                "let"
            };
            prelude.push_str(&format!(
                "    {kw} {ident}: serde_json::Value = \
                 serde_json::from_str({ident}).unwrap_or_else(|_| serde_json::Value::String({ident}.to_string()));\n"
            ));
            scope.declare(js_name_param, VarKind::JsonValue);
            continue;
        }
        // JS params are mutable locals: a `Str` param the body REASSIGNS
        // (`sendSMS`: `isp = "1"`) needs an owned shadow — the `&str` binding
        // cannot be reassigned, and the assignment emitter lowers string
        // writes to `String`. Materializing `let mut p: String = p.to_string()`
        // keeps every later use (comparisons, interpolation) identical.
        if param.kind == LibParamTy::Str && reassigned.contains(js_name_param) {
            prelude.push_str(&format!(
                "    let mut {ident}: String = {ident}.to_string();\n"
            ));
            scope.declare(js_name_param, VarKind::Str);
            continue;
        }
        // A `String` param is owned so the body can treat it like a JS string
        // without borrow gymnastics; `&str` stays borrowed (the caller's
        // contract).
        if param.kind == LibParamTy::Json && param.ty.as_str().starts_with('&') {
            // N23c: the body MUTATES the param in place (`obj.splice(i, 1)`,
            // `obj[i] = ..`, `delete obj[k]` — removeEmpty) — the plain
            // `&Value` binding cannot host `as_array_mut()`/index writes.
            // Materialize an owned shadow (the emitted return-value contract
            // is unaffected; the corpus call sites use the RETURN value, and
            // the in-place side effect on the caller's object is unobserved
            // outside it).
            if lib_body_mutates_param(fn_body, js_name_param) {
                prelude.push_str(&format!(
                    "    let mut {ident}: serde_json::Value = {ident}.clone();\n"
                ));
                scope.declare(js_name_param, VarKind::JsonValue);
                continue;
            }
            ctx.lib_borrowed_json
                .borrow_mut()
                .push(js_name_param.clone());
        }
        // A `&`-prefixed declared type (`&str`, `&serde_json::Value`) is a
        // REFERENCE param: record it in the scope ref-set so bare uses
        // pass BARE at &str/&Value sinks instead of re-borrowing (clippy
        // needless_borrow on the generated output). The shadow paths above
        // (from_str decode, to_string shadow, owned clone) declare plain
        // owned bindings and stay non-ref.
        if param.ty.as_str().starts_with('&') {
            scope.declare_ref(js_name_param, param.kind.var_kind());
        } else {
            scope.declare(js_name_param, param.kind.var_kind());
        }
    }

    let hoisted = {
        let plans = super::nested_fn::plan_nested(fn_decl);
        if plans.is_empty() {
            String::new()
        } else {
            match super::nested_fn::emit_hoisted(&mut ctx, &sig.rust_name, &plans, js_source, None)
            {
                Ok(code) => code,
                Err(e) => return TranslateOutcome::Failed(e),
            }
        }
    };

    let fields_literal: Option<String> = None;
    // P7: bare-declaration definite-assignment over the lib fn body —
    // proven names emit without the synthesized default (same rationale as
    // the entry path in program.rs).
    // P7: bare-declaration definite-assignment over the lib fn body —
    // proven names emit without the synthesized default (same rationale as
    // the entry path in program.rs). Cleared first so an entry/sibling
    // verdict never leaks into this body.
    {
        let mut ok = ctx.definite_init_ok.borrow_mut();
        ok.clear();
        ok.extend(crate::rust_translator::stmt::bare_definite_inits(fn_body));
        let mut dead = ctx.dead_init_decls.borrow_mut();
        dead.clear();
        dead.extend(crate::rust_translator::stmt::dead_init_decls(fn_body));
        let mut fold = ctx.fold_init_decls.borrow_mut();
        fold.clear();
        fold.extend(crate::rust_translator::stmt::foldable_init_decls(fn_body));
    }
    // B5b: the last top-level `return` becomes the fn's tail expression
    // and the implicit-return fallback below is skipped (clippy
    // needless_return / unreachable expression on the output).
    let mut body_code = match super::translate_fn_body_with_tail_ret(
        &fn_body.statements,
        &ctx,
        &mut scope,
        &fields_literal,
    ) {
        Ok(code) => code,
        Err(e) => return TranslateOutcome::Failed(e),
    };
    // P6: translator residual-bind underscore pass over the lib fn body (the
    // JS-uses gate uses the lib fn's own AST; JS-mirror dead vars keep their
    // plain names as the upstream signal).
    super::underscore_residual_binds(&mut body_code, fn_decl, &ctx);

    let tail = {
        // N48 tail-c: three states — (a) never falls through AND the last
        // meaningful statement is NOT a diverging try/catch: no tail at all
        // (rustc already sees the divergence); (b) trailing all-diverging
        // try/catch: keep a tail for rustc typing (the else-less catch if
        // cannot itself diverge at tail position, E0317) but swap the
        // default VALUE for `unreachable!()` (never reached, no lint);
        // (c) falls through: the default value.
        let never = crate::rust_translator::stmt::body_never_falls_through(&fn_body.statements);
        let tail_try_diverges = fn_body
            .statements
            .iter()
            .rev()
            .find(|s| {
                !matches!(
                    s,
                    oxc::ast::ast::Statement::EmptyStatement(_)
                        | oxc::ast::ast::Statement::FunctionDeclaration(_)
                )
            })
            .is_some_and(crate::rust_translator::stmt::try_tail_diverges);
        if never && !tail_try_diverges {
            String::new()
        } else if tail_try_diverges {
            "    unreachable!()\n".to_string()
        } else if sig.result_wrapped {
            format!(
                "\x20   Ok({}) // JS implicit return (undefined)\n",
                sig.ret_kind.clone().default_value()
            )
        } else {
            format!(
                "\x20   {} // JS implicit return (undefined)\n",
                sig.ret_kind.clone().default_value()
            )
        }
    };
    let async_kw = if sig.is_async { "async " } else { "" };
    // Plumbing `host` the body never touches binds underscored (rustc
    // unused_variables). Lib fns are dispatched by position; the signature's
    // first param is the only `host`. Same conservative word scan as the
    // entry fns (a string-literal "host" reads as used — safe).
    let decl = if super::body_uses_word(&format!("{prelude}{hoisted}{body_code}"), "host") {
        sig.decl_text.clone()
    } else {
        sig.decl_text
            .replacen("(host: &dyn Host", "(_host: &dyn Host", 1)
    };
    let code = format!(
        "/// Auto-translated from `{src}` ({js_name}) — DO NOT EDIT.\n\
         pub {async_kw}fn {rust_name}{decl} {{\n\
         {prelude}\
         {hoisted}\
         {body}\
         {tail}\
         }}\n",
        src = rel_path.replace('\\', "/"),
        js_name = js_name,
        rust_name = sig.rust_name,
        decl = decl,
        prelude = prelude,
        hoisted = hoisted,
        body = body_code,
        tail = tail,
        async_kw = async_kw,
    );
    TranslateOutcome::Translated(code)
}

// ---- P3-3a: the boundary-struct return machinery -------------------------

/// The declared boundary-return struct's field table from the ctx (set at
/// translation start when the ret kind is `Struct`). `None` is a usage
/// error (the Struct arm consults this) — surfaced as a translate failure.
pub(crate) fn ret_struct_field_table(
    ctx: &RouteCtx,
) -> Option<std::collections::BTreeMap<String, String>> {
    ctx.lib_ret_struct_fields.borrow().clone()
}

/// One `Value`-domain field read emitted for the DECLARED field type — the
/// P3-3a shared typed-extraction primitive. `expr` is an `Option<&Value>`-valued
/// expression (`g(&v, &[K("f")])`-shaped or a plain `.get("f")`); the emitted
/// code produces exactly `field_ty`.
///
/// This is the same per-field shape the S-row body used internally
/// (`j(g(&resp, &[K(..)]))`), applied at the boundary AND at call-site
/// consumption (P3-3b) — one primitive, three consumers.
pub(crate) fn field_typed_expr(expr: &str, field_ty: &str) -> Result<String, TranslateError> {
    use crate::boundary_sig::{ScalarKind, Shape};
    // The extractor is Option-shaped: `expr` is an `Option<&Value>`-valued
    // expression, every leaf extraction below returns `Option<leaf>`. The
    // REQUIRED/OPTIONAL spelling decides how that Option renders:
    //
    // * `Option<T>` keeps the extractor as-is (a JSON null / missing /
    //   shape-mismatched leaf all read as None — every `as_*` visitor
    //   returns None on null);
    // * a scalar `T` materializes the absent-value default appended here —
    //   S2B: the same defaults the Value domain's own reads always used
    //   (`u(..).unwrap_or("")`, `..as_i64().unwrap_or(0)`); getAddressByGPS's
    //   all-Option field set never exercised the required arm, the
    //   pay-family flips did;
    // * a REQUIRED struct/array/map has no default and fails closed (the
    //   JSDoc ret-field pass mints nested shapes as `Option<Obj(..)>`
    //   for exactly this reason).
    fn extract(shape: &Shape, expr: &str) -> Result<String, TranslateError> {
        Ok(match shape {
            Shape::Scalar(ScalarKind::Str) => {
                format!("{expr}.and_then(|v| v.as_str().map(str::to_string))")
            }
            Shape::Scalar(ScalarKind::I64) => format!("{expr}.and_then(|v| v.as_i64())"),
            Shape::Scalar(ScalarKind::F64) => format!("{expr}.and_then(|v| v.as_f64())"),
            Shape::Scalar(ScalarKind::Bool) => format!("{expr}.and_then(|v| v.as_bool())"),
            Shape::Scalar(ScalarKind::Unit) => "()".to_string(),
            Shape::Opt(inner) => extract(inner, expr)?,
            // Nested structs/arrays/maps at Value depth: deserialize the
            // leaf into the declared shape (the leaf IS a JSON subtree).
            Shape::Struct(s) => {
                format!("{expr}.and_then(|v| serde_json::from_value::<{s}>(v.clone()).ok())")
            }
            Shape::Arr(inner) => {
                let elem = arr_elem_rust_ty(inner)?;
                format!(
                    "{expr}.and_then(|v| serde_json::from_value::<Vec<{elem}>>(v.clone()).ok())"
                )
            }
            Shape::MapV(inner) => {
                let elem = arr_elem_rust_ty(inner)?;
                format!(
                    "{expr}.and_then(|v| serde_json::from_value::<serde_json::Map<String, {elem}>>(v.clone()).ok())"
                )
            }
            // Dynamic/unstructured leaves never reach here: the field table
            // comes from a COMPLETE StructEnv struct (boundary_sig judged it).
            Shape::Dynamic | Shape::Unstructured => {
                return Err(TranslateError::unsupported(
                    "lib_return_type",
                    format!("field shape `{shape:?}` is not a boundary type"),
                ));
            }
        })
    }
    /// Every struct name a shape names (directly or nested in
    /// Opt/Arr/MapV): the extract emitters turbofish them
    /// (`from_value::<S_.._data>`), so the import scan must see them (S2B).
    fn register_named_structs(shape: &Shape) {
        match shape {
            Shape::Struct(s) => {
                crate::boundary_sig::register_nested_field_struct(s);
            }
            Shape::Opt(inner) | Shape::Arr(inner) | Shape::MapV(inner) => {
                register_named_structs(inner);
            }
            Shape::Scalar(_) | Shape::Dynamic | Shape::Unstructured => {}
        }
    }
    let parsed = Shape::parse(field_ty);
    register_named_structs(&parsed);
    match &parsed {
        Shape::Opt(_) => extract(&parsed, expr),
        Shape::Scalar(ScalarKind::Unit) => Ok("()".to_string()),
        Shape::Scalar(_) => Ok(format!("{}.unwrap_or_default()", extract(&parsed, expr)?)),
        other => Err(TranslateError::unsupported(
            "lib_return_type",
            format!(
                "field shape `{other:?}` is required (not Option-wrapped) — an extraction \
                 default does not exist; spell `Option<…>`"
            ),
        )),
    }
}

/// The owned Rust element type of an array/map-value leaf (definition-side
/// spelling, mirrors boundary_emit::owned_rust_ty).
fn arr_elem_rust_ty(shape: &crate::boundary_sig::Shape) -> Result<String, TranslateError> {
    use crate::boundary_sig::{ScalarKind, Shape};
    Ok(match shape {
        Shape::Scalar(ScalarKind::Str) => "String".to_string(),
        Shape::Scalar(ScalarKind::I64) => "i64".to_string(),
        Shape::Scalar(ScalarKind::F64) => "f64".to_string(),
        Shape::Scalar(ScalarKind::Bool) => "bool".to_string(),
        Shape::Scalar(ScalarKind::Unit) => "()".to_string(),
        Shape::Opt(inner) => format!("Option<{}>", arr_elem_rust_ty(inner)?),
        Shape::Struct(s) => s.clone(),
        _ => {
            return Err(TranslateError::unsupported(
                "lib_return_type",
                format!("array/map element shape `{shape:?}` is not a boundary type"),
            ));
        }
    })
}

/// Assemble a struct literal whose fields read OUT of a bound `Value`
/// expression (the `__boundary_ret` fallback path of the Struct arm —
/// values that lowered into the Value domain before their return position
/// was known).
fn struct_literal_from_value(
    binding: &str,
    struct_name: &str,
    fields: &std::collections::BTreeMap<String, String>,
) -> Result<String, TranslateError> {
    let mut parts = Vec::with_capacity(fields.len());
    for (key, ty) in fields {
        let (ident, _) = crate::boundary_emit::field_ident(key);
        let read = field_typed_expr(&format!("{binding}.get(\"{key}\")"), ty)?;
        parts.push(format!("                {ident}: {read}"));
    }
    Ok(format!(
        "{struct_name} {{\n{}\n            }}",
        parts.join(",\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// JS `seconds = null` on a param whose preserved Rust type is `i64`.
    const JS: &str = r#"
function pick(key, value, seconds = null) {
    if (seconds !== null) {
        return true;
    } else {
        return false;
    }
}
"#;

    fn sig() -> LibSig {
        parse_sig(
            "pick",
            "(host: &dyn Host, key: &str, value: &str, seconds: i64) -> Result<bool, String>",
        )
        .expect("sig parses")
    }

    fn run(sentinels: &BTreeMap<String, toml::Value>) -> TranslateOutcome {
        translate_lib_fn("js/x.js", JS, None, None, "pick", &sig(), sentinels)
    }

    fn sentinel(v: toml::Value) -> BTreeMap<String, toml::Value> {
        let mut m = BTreeMap::new();
        m.insert("seconds".to_string(), v);
        m
    }

    /// The declared sentinel is what makes `seconds !== null` lowerable: the
    /// test becomes a real comparison instead of the tautological `!(false)`
    /// that silently killed the else branch.
    #[test]
    fn absent_sentinel_lowers_null_test_to_comparison() {
        match run(&sentinel(toml::Value::Integer(0))) {
            TranslateOutcome::Translated(code) => {
                // The if-condition wrapper parens are stripped at emission,
                // so the comparison itself is asserted (not its paren form).
                assert!(code.contains("seconds != 0"), "got: {code}");
                assert!(!code.contains("!(false)"), "tautology survived: {code}");
            }
            TranslateOutcome::Failed(e) => panic!("expected translation, got {e}"),
        }
    }

    /// No declared sentinel means no faithful lowering — fail the function
    /// instead of guessing (that is what keeps it on its handwritten body).
    #[test]
    fn absent_sentinel_is_required() {
        match run(&BTreeMap::new()) {
            TranslateOutcome::Failed(e) => {
                assert_eq!(e.feature_name(), "lib_absent_sentinel");
                assert!(e.to_string().contains("seconds"), "{e}");
            }
            TranslateOutcome::Translated(code) => {
                panic!("expected failure without a sentinel, got {code}")
            }
        }
    }

    /// A sentinel of the wrong TOML type is a config error, and the message
    /// names both sides so the corpus can fix it without reading the code.
    #[test]
    fn absent_sentinel_type_must_match_param() {
        match run(&sentinel(toml::Value::String("0".into()))) {
            TranslateOutcome::Failed(e) => {
                assert_eq!(e.feature_name(), "lib_absent_sentinel");
                let msg = e.to_string();
                assert!(msg.contains("absent_sentinels.seconds"), "{msg}");
                assert!(msg.contains("i64"), "{msg}");
            }
            TranslateOutcome::Translated(code) => panic!("expected failure, got {code}"),
        }
    }
}
