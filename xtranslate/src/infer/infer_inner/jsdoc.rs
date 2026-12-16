//! JSDoc reading: type text -> `Ty` (incl. callback signatures and the
//! sentinel-union split) and the per-slot declaration application. Pure move
//! out of `infer.rs` (Q1a-2b); behaviour frozen.

use super::*;

pub(super) fn parse_callback_sig(t: &str) -> Option<Ty> {
    let after = t.strip_prefix("function")?;
    // Skip a TS generic clause: `function<T>(x) {}`.
    let after = if let Some(rest) = after.strip_prefix('<') {
        let mut depth = 1i32;
        let mut end = None;
        for (i, c) in rest.char_indices() {
            match c {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        rest.get(end?..)?
    } else {
        after
    };
    let inner = after.strip_prefix('(')?.strip_suffix(')')?;
    let inner = inner.trim();
    if inner.is_empty() {
        return Some(Ty::Callback(Vec::new()));
    }
    // Top-level comma split, respecting (), <>, {}, [].
    let mut frags = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in inner.chars() {
        match c {
            '(' | '<' | '{' | '[' => {
                depth += 1;
                cur.push(c);
            }
            ')' | '>' | '}' | ']' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                frags.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    frags.push(cur);

    let mut params = Vec::new();
    for frag in &frags {
        let frag = frag.trim();
        // `name:Type` — a declared name (and no `=>` arm): take the type half.
        // An arrow parameter (`(id:string)=>void`) is a nested callback; JSDoc
        // barely uses it, so it degrades to "some callback" rather than
        // pretending the arm is readable.
        let ty_text = if frag.contains("=>") {
            return Some(Ty::Callback(Vec::new()));
        } else if let Some((_, ty)) = frag.rsplit_once(':') {
            ty.trim()
        } else {
            ""
        };
        params.push(if ty_text.is_empty() {
            Ty::Unknown
        } else {
            jsdoc_ty(ty_text)
        });
    }
    Some(Ty::Callback(params))
}

/// `{String}` → String, `{Promise<Array<string>>}` → Array<String>, …
pub(crate) fn jsdoc_ty(raw: &str) -> Ty {
    let t = raw.trim().trim_matches('\'').trim_matches('"');
    let t = t.strip_prefix('!').unwrap_or(t);
    let t = t.strip_prefix('?').unwrap_or(t);
    if t.is_empty() || t == "*" || t.eq_ignore_ascii_case("any") {
        return Ty::Unknown;
    }
    // Unwrap `Promise<X>` FIRST so unions inside it are judged on the inner
    // text (`Promise<number|boolean>` must not split into "Promise<number"
    // and "boolean>").
    let t = t
        .strip_prefix("Promise<")
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(t)
        .trim();
    if t.is_empty() {
        return Ty::Unknown;
    }
    // Union arms. ONE real arm plus plain nullability (`string|null`,
    // `T|undefined`) is Option<T> under D3: legal, not a variant.
    //
    // D4 revised (2026-11-28): an EXPLICIT union in the JSDoc is a legal type.
    // The corpus owner states the value really is one of these arms, so the
    // declaration is kept as `Ty::Union` and the class takes it instead of
    // reporting a conflict. A union that only evidence would produce is still
    // a defect — nothing here invents arms.
    if t.contains('|') {
        let (arms, nullable, boolean_sentinel) = jsdoc_arms(t);
        if arms.len() == 1 && !boolean_sentinel {
            let inner = jsdoc_ty(&arms[0]);
            return if nullable && !matches!(inner, Ty::Opt(_)) {
                Ty::Opt(Box::new(inner))
            } else {
                inner
            };
        }
        let mut out: Vec<Ty> = Vec::new();
        for a in &arms {
            // A literal object arm says "an object"; the projection layer
            // names the struct, so it becomes AnyObj rather than an arm we
            // cannot match against real evidence.
            let ty = if a.trim_start().starts_with('{') {
                Ty::AnyObj
            } else {
                jsdoc_ty(a)
            };
            if matches!(ty, Ty::Unknown) {
                continue;
            }
            if !out.iter().any(|x| x == &ty) {
                out.push(ty);
            }
        }
        if boolean_sentinel && !out.iter().any(|x| matches!(x, Ty::Bool)) {
            out.push(Ty::Bool);
        }
        return match (out.len(), nullable) {
            (0, _) => Ty::Unknown,
            (1, false) => out.pop().unwrap(),
            (1, true) => Ty::Opt(Box::new(out.pop().unwrap())),
            (_, false) => Ty::Union(out),
            (_, true) => Ty::Opt(Box::new(Ty::Union(out))),
        };
    }
    let lower = t.to_ascii_lowercase();
    match lower.as_str() {
        "string" => return Ty::Str,
        "number" | "int" | "integer" | "float" => return Ty::I64,
        "boolean" | "bool" => return Ty::Bool,
        "undefined" => return Ty::Undefined,
        "null" => return Ty::Null,
        // `Promise<void>` unwraps to `void`; without this arm it fell through
        // to the named-type rule and read as AnyObj, which made four
        // faithfully-documented fire-and-forget functions look like
        // mismatches.
        "void" => return Ty::Void,
        "object" => {
            // "some object": too vague to name a struct, but the projection
            // layer (D1) owns the shape, so it is still usable as a union arm.
            return Ty::AnyObj;
        }
        // A callback the doc declares as a function type — a bridge-layer
        // citizen (`function(numberCard:NumberCard,phoneType:String)`). The
        // declared parameter types ride along; a bare one means "some
        // callback". Two callbacks only unify on equal signatures.
        "function" | "function()" => return Ty::Callback(Vec::new()),
        "function(...)" => return Ty::Callback(Vec::new()),
        _ => {}
    }
    if lower.starts_with("function") && lower.contains('(') {
        if let Some(cb) = parse_callback_sig(t) {
            return cb;
        }
    }
    if let Some(inner) = t.strip_prefix("Array<").and_then(|s| s.strip_suffix('>')) {
        return Ty::Array(Box::new(jsdoc_ty(inner)));
    }
    if let Some(inner) = t.strip_suffix("[]") {
        return Ty::Array(Box::new(jsdoc_ty(inner)));
    }
    // Collection generics (`Set<string>`, `Map<K,V>`, `Object<string,Array<X>>`,
    // `WeakMap<..>`): the container is an object as far as the projection layer
    // is concerned. Leaving these unreadable made four parameters stay ⊥ even
    // though the corpus had declared them.
    for prefix in ["Set<", "Map<", "WeakMap<", "WeakSet<", "Object<"] {
        if t.starts_with(prefix) && t.ends_with('>') {
            return Ty::AnyObj;
        }
    }
    // async fns return the inner type
    if let Some(inner) = t.strip_prefix("Promise<").and_then(|s| s.strip_suffix('>')) {
        return jsdoc_ty(inner);
    }
    // A named business type (`Entity`, `GZCTPayResp`, `Iccid`, `Order`): the
    // shape is unknown here, but the name says object — the projection layer
    // owns the struct. Keeping it as AnyObj is what lets such an arm take part
    // in a declared union instead of being silently dropped.
    if t.chars().next().is_some_and(|c| c.is_alphabetic())
        && t.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '$'))
    {
        return Ty::AnyObj;
    }
    Ty::Unknown
}

/// Split `t` on `sep` occurrences at bracket depth 0 (respecting `()`,
/// `<>`, `{}` and `[]`). Shared by the inline-object readers below.
fn split_on(t: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in t.chars() {
        match c {
            '(' | '<' | '{' | '[' => {
                depth += 1;
                cur.push(c);
            }
            ')' | '>' | '}' | ']' => {
                depth -= 1;
                cur.push(c);
            }
            _ if c == sep && depth == 0 => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// D-11 (S2B): the fields a JSDoc inline object declares —
/// `{ a: string, b: Array<string>, c: {d: number} }` →
/// `[("a", "string"), ("b", "Array<string>"), ("c", "{d: number}")]`.
/// A nested object stays RAW text (the caller mints the nested struct);
/// an entry without a `name: type` pair is skipped — a partially readable
/// shape applies only its readable fields, because an un-declared field
/// is no more wrong than an absent one. `None` when `t` is not a
/// brace-wrapped object at all.
pub(crate) fn jsdoc_inline_fields(t: &str) -> Option<Vec<(String, String)>> {
    let t = t.trim();
    let inner = t.strip_prefix('{')?.strip_suffix('}')?;
    let mut out = Vec::new();
    for frag in split_on(inner, ',') {
        let frag = frag.trim();
        if frag.is_empty() {
            continue;
        }
        let Some((n, ty)) = frag.split_once(':') else {
            continue;
        };
        let name = n.trim().trim_matches('\'').trim_matches('"');
        let ty = ty.trim();
        if name.is_empty() || ty.is_empty() {
            continue;
        }
        out.push((name.to_string(), ty.to_string()));
    }
    if out.is_empty() { None } else { Some(out) }
}

/// D-11 (S2B): the ret-shape declaration in an `@returns` text — unwraps
/// `Promise<…>` and picks the object arm of a nullable union
/// (`{…}|null` → the `{…}` arm). `None` when the declared ret is not an
/// inline object (a bare `string`, a named type, an `*`).
pub(crate) fn jsdoc_ret_object_fields(raw: &str) -> Option<Vec<(String, String)>> {
    let t = raw.trim().trim_matches('\'').trim_matches('"');
    let t = t.strip_prefix('!').unwrap_or(t).trim();
    let t = t
        .strip_prefix("Promise<")
        .and_then(|s| s.strip_suffix('>'))
        .map(str::trim)
        .unwrap_or(t);
    let arm = if t.contains('|') {
        split_on(t, '|')
            .into_iter()
            .map(|a| a.trim().to_string())
            .find(|a| a.starts_with('{') && a.ends_with('}'))?
    } else {
        t.to_string()
    };
    jsdoc_inline_fields(&arm)
}

/// Split a union into (real arms, nullability, boolean sentinel).
/// `null`/`undefined` mark absence unambiguously. A `boolean`/`false` arm is
/// AMBIGUOUS: in the golang/redis gateways it is the value-or-false sentinel
/// (Option under D3), but `pay(): boolean | {msg…}` uses it as a real second
/// business type — the text alone cannot tell them apart, so it is reported
/// separately as "sentinel-suspect" instead of silently swallowed.
pub(super) fn jsdoc_arms(t: &str) -> (Vec<String>, bool, bool) {
    let mut arms: Vec<String> = Vec::new();
    let mut nullable = false;
    let mut boolean_sentinel = false;
    for a in t.split('|') {
        let a = a.trim();
        if a.is_empty() {
            continue;
        }
        let lower = a.to_ascii_lowercase();
        match lower.as_str() {
            "*" | "any" => {}
            "null" | "undefined" => nullable = true,
            "boolean" | "bool" | "false" => boolean_sentinel = true,
            _ => {
                if !arms.iter().any(|x| x.eq_ignore_ascii_case(a)) {
                    arms.push(a.to_string());
                }
            }
        }
    }
    // Same-type spellings inflate the arm count: `Object` already covers a
    // literal `{…}` arm, and `Array<X>` covers `*[]` / `any[]`. Without this,
    // `Object|boolean|{errMsg: string}` looks like a two-arm variant instead of
    // a value-or-false sentinel.
    let has_object = arms.iter().any(|a| a.eq_ignore_ascii_case("object"));
    let has_array = arms.iter().any(|a| {
        let l = a.trim().to_ascii_lowercase();
        l.starts_with("array<") || l.starts_with("array.") || l.starts_with("array[")
    });
    arms.retain(|a| {
        let t = a.trim();
        if has_object && t.starts_with('{') {
            return false;
        }
        if has_array {
            let l = t.to_ascii_lowercase();
            if l == "*[]" || l == "any[]" {
                return false;
            }
        }
        true
    });
    (arms, nullable, boolean_sentinel)
}

/// How a union declaration classifies:
/// * `Nullable` — one real arm + null/undefined only: legal Option (D3).
/// * `SentinelSuspect` — one real arm + a boolean arm: maybe the value-or-
///   false idiom, maybe a real two-state return; upstream must confirm.
/// * `Variant` — two or more real arms: a defect, the corpus must be fixed.
pub(super) enum UnionKind {
    NotUnion,
    Nullable,
    SentinelSuspect,
    Variant,
}

pub(super) fn union_kind(raw: &str) -> UnionKind {
    let t = raw.trim().trim_matches('\'').trim_matches('"');
    let t = t.strip_prefix('!').unwrap_or(t);
    let t = t.strip_prefix('?').unwrap_or(t);
    let t = t
        .strip_prefix("Promise<")
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(t);
    if !t.contains('|') {
        return UnionKind::NotUnion;
    }
    let (arms, nullable, boolean_sentinel) = jsdoc_arms(t);
    match (arms.len(), nullable, boolean_sentinel) {
        (0, _, _) => UnionKind::NotUnion,
        (1, _, false) => UnionKind::Nullable,
        (1, _, true) => UnionKind::SentinelSuspect,
        _ => UnionKind::Variant,
    }
}

/// A JSDoc declaration naming MORE THAN ONE real type — a corpus defect.
pub(super) fn is_union_decl(raw: &str) -> bool {
    matches!(union_kind(raw), UnionKind::Variant)
}

/// A JSDoc `T|boolean` union — maybe a sentinel, maybe a real two-state
/// return; reported separately for upstream confirmation, never silently
/// typed as either.
pub(super) fn is_sentinel_decl(raw: &str) -> bool {
    matches!(union_kind(raw), UnionKind::SentinelSuspect)
}

/// Record a JSDoc type declaration on a slot: `declared_raw` for the ticket,
/// the union/sentinel audit lists, and `declared` — a CONTRACT, never evidence
/// (see the parameter branch for why it must not enter the evidence set).
pub(super) fn apply_jsdoc_decl(
    b: &mut Builder<'_>,
    slot: usize,
    name: &str,
    ty_raw: &str,
    fn_unique: &str,
) {
    // `{*}` / `{any}` says nothing at all. Recording it as a declaration would
    // make the slot look like "declared but unreadable" (a review item) when
    // it is really "no declaration".
    let raw_trim = ty_raw
        .trim()
        .trim_matches('\'')
        .trim_matches('"')
        .trim_start_matches('!')
        .trim();
    if raw_trim.is_empty() || raw_trim == "*" || raw_trim.eq_ignore_ascii_case("any") {
        return;
    }
    b.slots[slot].declared_raw = Some(ty_raw.to_string());
    if is_union_decl(ty_raw) {
        b.union_decls
            .push((fn_unique.to_string(), name.to_string(), ty_raw.to_string()));
    }
    if is_sentinel_decl(ty_raw) {
        b.sentinel_decls
            .push((fn_unique.to_string(), name.to_string(), ty_raw.to_string()));
    }
    let ty = jsdoc_ty(ty_raw);
    if !matches!(ty, Ty::Unknown) {
        b.slots[slot].declared = Some(ty);
        b.stats.jsdoc_slots += 1;
    }
}
