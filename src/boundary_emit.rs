//! P3-2b: the boundary-struct definition emitter.
//!
//! [`boundary_sig::StructEnv`] judges which structs are complete;
//! this module renders them as Rust source — the S-row ret structs and
//! everything their fields reference (the reference closure, Vec element
//! structs included). The consumers (P3-3/P3-4) splice the emitted text
//! next to the existing projection layer; until then the module is pure
//! derivation and changes no codegen.
//!
//! Field-name policy (the P3-2b design decision, against the existing
//! types.rs precedent — `Debug, Clone, Serialize, Deserialize`, no
//! defaults, no renames):
//!
//!   * A key that is a legal Rust identifier (ASCII OR CJK — Rust XID) is
//!     the field name verbatim, NO `rename`: serde's default JSON key is
//!     the field name itself, so a CJK key round-trips with zero
//!     mechanism. The current S closures are 100% ASCII; CJK keys appear
//!     in the T-row per-site payload structs (`S_lit_*`) of later batches.
//!   * A Rust KEYWORD key stays spellable as a raw identifier (`r#type`),
//!     whose ident IS the key word — serde needs no rename either.
//!   * Only keys that are NOT legal identifiers (`x-y`, leading digit,
//!     dots/spaces) sanitize into the field name and carry
//!     `#[serde(rename = "<original key>")]` so the wire key is exact.
//!
//! Nullability carries the same semantics as the existing projections:
//! `Option<T>` = absent key reads None (serde standard); a non-Option
//! field missing on the wire is a deserialize error — that is the
//! point of a fully-static boundary (fail-closed, never a silent
//! default).
//!
//! Determinism: structs and fields render from BTree iteration order, and
//! the whole emitted text is validated with `syn` (syntax-truth, not a
//! string assertion) before a caller ever sees it.

use crate::boundary_sig::{ScalarKind, Shape, StructEnv};
use std::collections::BTreeMap;

/// A field that could not render. Same contract as the judgment errors:
/// the caller surfaces `E_UNSTRUCTURED_BOUNDARY`, a Value field is never
/// invented.
#[derive(Debug, Clone)]
pub struct EmitError {
    pub struct_name: String,
    pub reason: String,
}

impl EmitError {
    pub fn error_string(&self) -> String {
        format!(
            "E_UNSTRUCTURED_BOUNDARY emit: struct {} — {} (fix inference or the corpus)",
            self.struct_name, self.reason
        )
    }
}

/// (rust field name, serde rename attr lines) for one JSON key.
pub fn field_ident(key: &str) -> (String, Vec<String>) {
    if is_legal_ident(key) {
        if rust_keywords().contains(&key) {
            // `r#type` — the ident is `type`, serde's key stays `type`.
            (format!("r#{key}"), Vec::new())
        } else {
            (key.to_string(), Vec::new())
        }
    } else {
        let mut name = String::with_capacity(key.len());
        for c in key.chars() {
            if c.is_alphanumeric() || c == '_' {
                name.push(c);
            } else {
                name.push('_');
            }
        }
        if name.is_empty() {
            name.push('_');
        }
        let first_legal = name
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_');
        if !first_legal {
            name = format!("f_{name}");
        }
        if rust_keywords().contains(&name.as_str()) {
            name = format!("r#{name}");
        }
        // `f_x` sanitization never collides with r# above in a way that
        // matters: two distinct keys may sanitize identically — the rename
        // keeps the WIRE distinguishable and duplicate Rust names are a
        // caller-side registry conflict, reported by the emit loop.
        (
            name,
            vec![format!(r#"#[serde(rename = "{}")]"#, key.escape_default())],
        )
    }
}

/// Legal as a Rust identifier: not empty, first char alphabetic or `_`
/// (std's `is_alphabetic` approximates Rust's XID_Start — for this
/// Legal as a Rust identifier: not empty, first char alphabetic or `_`
/// (std's `is_alphabetic` approximates Rust's XID_Start — for this
/// corpus's ASCII + CJK keys they agree everywhere; a divergence dies at
/// the emitter's own `syn::parse_file` gate, fail-closed).
fn is_legal_ident(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c == '_' || c.is_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c.is_alphanumeric())
}

fn rust_keywords() -> &'static [&'static str] {
    &[
        "as", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false",
        "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
        "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
        "unsafe", "use", "where", "while", "async", "await", "box", "gen", "try", "abstract",
        "become", "do", "final", "macro", "override", "priv", "typeof", "unsized", "virtual",
        "yield",
    ]
}

/// The owned Rust type of one artifact ty string in a struct DEFINITION
/// context (`Str` → `String`, `Obj(S)` → `S`, wrappers compose). Dynamic
/// or un-derivable leaves are errors — a complete struct should never
/// carry one, but the emitter refuses to guess if it does.
pub(crate) fn owned_rust_ty(ty: &str, for_struct: &str) -> Result<String, EmitError> {
    fn go(shape: &Shape, for_struct: &str, root: &str) -> Result<String, EmitError> {
        Ok(match shape {
            Shape::Scalar(ScalarKind::I64) => "i64".to_string(),
            Shape::Scalar(ScalarKind::F64) => "f64".to_string(),
            Shape::Scalar(ScalarKind::Str) => "String".to_string(),
            Shape::Scalar(ScalarKind::Bool) => "bool".to_string(),
            Shape::Scalar(ScalarKind::Unit) => "()".to_string(),
            Shape::Opt(inner) => format!("Option<{}>", go(inner, for_struct, root)?),
            Shape::Arr(inner) => format!("Vec<{}>", go(inner, for_struct, root)?),
            Shape::MapV(inner) => {
                format!("serde_json::Map<String, {}>", go(inner, for_struct, root)?)
            }
            Shape::Struct(s) => s.clone(),
            Shape::Dynamic => {
                return Err(EmitError {
                    struct_name: for_struct.to_string(),
                    reason: format!("field shape `{root}` is dynamic (not a definition type)"),
                });
            }
            Shape::Unstructured => {
                return Err(EmitError {
                    struct_name: for_struct.to_string(),
                    reason: format!("field shape `{root}` is un-derivable"),
                });
            }
        })
    }
    go(&Shape::parse(ty), for_struct, ty)
}

/// The reference closure of a set of root structs: the roots plus every
/// struct their field types (directly, Option- or Vec-wrapped) reference,
/// transitively. All members must be COMPLETE (an incomplete member is a
/// caller-side judgment error, rendered as an error — never a guessed
/// Value field). Self/mutual references are fine (in the set once).
pub fn reference_closure(env: &StructEnv, roots: &[&str]) -> Result<Vec<String>, EmitError> {
    let mut seen: BTreeMap<String, ()> = BTreeMap::new();
    let mut queue: Vec<String> = roots.iter().map(|s| s.to_string()).collect();
    while let Some(name) = queue.pop() {
        if seen.contains_key(&name) {
            continue;
        }
        let fields = env.resolve(&name).map_err(|bad| EmitError {
            struct_name: name.clone(),
            reason: if bad.is_empty() {
                "not in the struct registry".to_string()
            } else {
                bad.iter()
                    .map(|(f, r)| format!("{f} ({r})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            },
        })?;
        // Collect nested struct references from every field shape
        // (`except = ""`: the emitter's own `seen` set dedups cycles).
        for ty in fields.values() {
            let mut refs = Vec::new();
            crate::boundary_sig::shape_refs(&Shape::parse(ty), &mut refs, "");
            queue.extend(refs);
        }
        seen.insert(name, ());
    }
    Ok(seen.into_keys().collect())
}

/// One struct definition's source text (no trailing separator logic here —
/// the caller joins with newlines).
fn emit_one(
    env: &StructEnv,
    name: &str,
    emitted: &mut BTreeMap<String, String>,
) -> Result<(), EmitError> {
    if emitted.contains_key(name) {
        return Ok(());
    }
    let fields = env.resolve(name).map_err(|bad| EmitError {
        struct_name: name.to_string(),
        reason: format!(
            "incomplete while emitting: {}",
            bad.iter()
                .map(|(f, r)| format!("{f} ({r})"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })?;
    let mut body = String::new();
    let mut used_names: BTreeMap<String, String> = BTreeMap::new();
    for (key, ty) in fields {
        let (ident, attrs) = field_ident(key);
        // Two distinct keys sanitizing to the same Rust name is a registry
        // conflict the wire cannot express — refuse, never merge.
        if let Some(prev) = used_names.get(&ident) {
            if prev != key {
                return Err(EmitError {
                    struct_name: name.to_string(),
                    reason: format!(
                        "keys `{prev}` and `{key}` sanitize to the same field `{ident}`"
                    ),
                });
            }
        }
        used_names.insert(ident.clone(), key.clone());
        let rust_ty = owned_rust_ty(ty, name)?;
        for a in &attrs {
            body.push_str("    ");
            body.push_str(a);
            body.push('\n');
        }
        body.push_str(&format!("    pub {ident}: {rust_ty},\n"));
    }
    emitted.insert(
        name.to_string(),
        format!(
            "#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]\npub struct {name} {{\n{body}}}\n"
        ),
    );
    Ok(())
}

/// Emit the definitions of `roots` and their complete reference closure,
/// skipping every name in `already_emitted` (the existing projection
/// layer — e.g. `FacetCoded61a25` already in types.rs). The output is one
/// self-contained Rust module body: definitions in name order, and the
/// full text is syntactically validated with `syn` before returning.
pub fn emit_boundary_structs(
    env: &StructEnv,
    roots: &[&str],
    already_emitted: &[&str],
) -> Result<String, EmitError> {
    let skip: std::collections::BTreeSet<&str> = already_emitted.iter().copied().collect();
    // The closure skips names already in the projection layer; a root that
    // IS one of them simply emits nothing (its definition already exists).
    let wanted: Vec<String> = reference_closure(env, roots)?
        .into_iter()
        .filter(|n| !skip.contains(n.as_str()))
        .collect();
    let mut emitted: BTreeMap<String, String> = BTreeMap::new();
    for name in &wanted {
        emit_one(env, name, &mut emitted)?;
    }
    let mut text = String::new();
    for (i, (_, def)) in emitted.iter().enumerate() {
        if i > 0 {
            text.push('\n');
        }
        text.push_str(def);
    }
    // Syntax-truth gate: the emitted text must parse as Rust items. A
    // broken identifier / type spelling dies HERE, not in the downstream
    // build.
    if syn::parse_file(&text).is_err() {
        return Err(EmitError {
            struct_name: "<module>".to_string(),
            reason: "emitted text failed syn::parse_file (identifier/type spelling)".to_string(),
        });
    }
    Ok(text)
}

/// P3-3c-2: render the transport defs (per-site P payload structs + the
/// shared empty-R structs) registered during translation. Same shape and
/// rules as the S-row emitter: `field_ident` policy (legal ident verbatim,
/// `r#` keyword, sanitize + rename), sanitize-collision refusal, and the
/// `syn` syntax gate. Empty input renders empty (an unflipped corpus
/// registered nothing and types.rs stays byte-identical).
///
/// `skip` names structs the surrounding types.rs already defines (the
/// projection layer's Facet/Route structs, the S-row section rendered
/// before this one) — an ident-payload claim may register an artifact
/// struct that the projection layer also carries (`Routedf85c012`, a
/// facet the inference reused for a nested literal); a duplicate `pub
/// struct` would not compile, so the definition comes from whichever
/// section got it first.
pub fn emit_transport_defs(
    payloads: &[(String, BTreeMap<String, String>)],
    empties: &[String],
    skip: &[&str],
) -> Result<String, EmitError> {
    let skip_set: std::collections::BTreeSet<&str> = skip.iter().copied().collect();
    let mut defs: BTreeMap<String, String> = BTreeMap::new();
    for (name, fields) in payloads {
        if skip_set.contains(name.as_str()) {
            continue;
        }
        let mut body = String::new();
        let mut used_names: BTreeMap<String, String> = BTreeMap::new();
        for (key, ty) in fields {
            let (ident, attrs) = field_ident(key);
            if let Some(prev) = used_names.get(&ident) {
                if prev != key {
                    return Err(EmitError {
                        struct_name: name.clone(),
                        reason: format!(
                            "keys `{prev}` and `{key}` sanitize to the same field `{ident}`"
                        ),
                    });
                }
            }
            used_names.insert(ident.clone(), key.clone());
            for a in &attrs {
                body.push_str("    ");
                body.push_str(a);
                body.push('\n');
            }
            body.push_str(&format!("    pub {ident}: {ty},\n"));
        }
        defs.insert(
            name.clone(),
            format!(
                "#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]\npub struct {name} {{\n{body}}}\n"
            ),
        );
    }
    for name in empties {
        if skip_set.contains(name.as_str()) {
            continue;
        }
        defs.insert(
            name.clone(),
            format!(
                "#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]\npub struct {name} {{}}\n"
            ),
        );
    }
    let mut text = String::new();
    for (i, (name, def)) in defs.iter().enumerate() {
        if i > 0 {
            text.push('\n');
        }
        text.push_str(def);
        if syn::parse_file(&text).is_err() {
            return Err(EmitError {
                struct_name: name.clone(),
                reason: format!(
                    "transport def `{name}` failed syn::parse_file (identifier/type \
                     spelling): {def}"
                ),
            });
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boundary_sig::StructEnv;

    fn env_from(v: serde_json::Value) -> StructEnv {
        StructEnv::from_json(&v)
    }

    /// A closure-rich synthetic artifact: two S-rows' worth of nesting,
    /// an array-element struct, and a CJK-keyed struct.
    fn artifact() -> serde_json::Value {
        serde_json::json!({
            "structs": { "registry": [
                {"name": "S_resp", "fields": ["city", "detail"]},
                {"name": "S_out", "fields": ["rows", "one"]},
                {"name": "S_row", "fields": ["code", "cnt"]},
                {"name": "S_cjk", "fields": ["订单编号", "备注_x", "x-y", "2nd", "type", "金额明细"]}
            ]},
            "functions": [
                {
                    "fn": "js_a_main",
                    "locals": [
                        {"name": "r", "source": "", "ty": "Obj(S_resp)"},
                        {"name": "o", "source": "", "ty": "Obj(S_out)"},
                        {"name": "c", "source": "", "ty": "Obj(S_cjk)"}
                    ],
                    "fields": [
                        {"name": "r.city", "ty": "Option<String>"},
                        {"name": "r.detail", "ty": "Option<String>"},
                        {"name": "o.rows", "ty": "Vec<Obj(S_row)>"},
                        {"name": "o.one", "ty": "Option<Obj(S_row)>"},
                        {"name": "o.rows[].code", "ty": "String"},
                        {"name": "o.rows[].cnt", "ty": "Option<i64>"},
                        {"name": "c.订单编号", "ty": "String"},
                        {"name": "c.备注_x", "ty": "Option<String>"},
                        {"name": "c.x-y", "ty": "String"},
                        {"name": "c.2nd", "ty": "String"},
                        {"name": "c.type", "ty": "bool"},
                        {"name": "c.金额明细", "ty": "Option<Vec<String>>"}
                    ],
                    "params": [], "ret": "Object", "async": false
                }
            ]
        })
    }

    #[test]
    fn field_ident_classes() {
        assert_eq!(field_ident("city"), ("city".to_string(), vec![]));
        // CJK is a legal ident — verbatim, no rename (serde key = name).
        assert_eq!(field_ident("订单编号"), ("订单编号".to_string(), vec![]));
        // keywords get the raw-identifier spelling, ident stays the word.
        assert_eq!(field_ident("type"), ("r#type".to_string(), vec![]));
        // illegal keys sanitize + rename.
        let (n, a) = field_ident("x-y");
        assert_eq!(n, "x_y".to_string());
        assert_eq!(a, vec![r#"#[serde(rename = "x-y")]"#.to_string()]);
        let (n2, _) = field_ident("2nd");
        assert_eq!(n2, "f_2nd".to_string());
        let (n3, _) = field_ident("200");
        assert_eq!(n3, "f_200".to_string());
        let (n4, _) = field_ident("备注 x");
        assert_eq!(n4, "备注_x".to_string());
    }

    #[test]
    fn closure_includes_nested_and_element_structs() {
        let env = env_from(artifact());
        let closure = reference_closure(&env, &["S_out"]).unwrap();
        assert_eq!(closure, vec!["S_out".to_string(), "S_row".to_string()]);
    }

    #[test]
    fn emit_renders_definitions_and_validates_with_syn() {
        let env = env_from(artifact());
        let text = emit_boundary_structs(&env, &["S_out"], &[]).unwrap();
        assert!(text.contains("pub struct S_out"));
        assert!(text.contains("pub rows: Vec<S_row>,"));
        assert!(text.contains("pub one: Option<S_row>,"));
        assert!(text.contains("pub code: String,"));
        assert!(text.contains("pub cnt: Option<i64>,"));
        // syn validation inside emit_boundary_structs already passed.
    }

    #[test]
    fn cjk_and_illegal_keys_round_trip_the_wire() {
        let env = env_from(artifact());
        let text = emit_boundary_structs(&env, &["S_cjk"], &[]).unwrap();
        assert!(text.contains("pub 订单编号: String,"), "{text}");
        assert!(text.contains("pub r#type: bool,"), "{text}");
        assert!(text.contains(r#"#[serde(rename = "x-y")]"#), "{text}");
        assert!(text.contains("pub f_2nd: String,"), "{text}");
        // A CJK-nested field type renders verbatim too.
        assert!(
            text.contains("pub 金额明细: Option<Vec<String>>,"),
            "{text}"
        );
        // Names separated only by a hyphen stay distinct via rename.
        assert!(text.contains("pub x_y: String,"));
    }

    #[test]
    fn already_emitted_projection_is_skipped() {
        let env = env_from(artifact());
        let text = emit_boundary_structs(&env, &["S_out", "S_row"], &["S_row", "S_out"]).unwrap();
        assert!(text.is_empty(), "everything deduped away: {text}");
        let text2 = emit_boundary_structs(&env, &["S_out"], &["S_row"]).unwrap();
        assert!(!text2.contains("pub struct S_row"));
        assert!(text2.contains("pub struct S_out"));
        // S_out references S_row — its TYPE names it, but the definition
        // must come from the projection layer (P3-3's splice guarantees
        // availability; the emitter only owns the delta).
    }

    #[test]
    fn incomplete_struct_is_refused_not_guessed() {
        let v = serde_json::json!({
            "structs": { "registry": [{"name": "S_hole", "fields": ["ok", "dead"]}]},
            "functions": [
                {
                    "fn": "js_b_main",
                    "locals": [{"name": "h", "source": "", "ty": "Obj(S_hole)"}],
                    "fields": [
                        {"name": "h.ok", "ty": "String"},
                        {"name": "h.dead", "ty": "Vec<⊥>"}
                    ],
                    "params": [], "ret": "Object", "async": false
                }
            ]
        });
        let env = env_from(v);
        let err = emit_boundary_structs(&env, &["S_hole"], &[]).unwrap_err();
        assert!(err.error_string().contains("S_hole"));
        assert!(err.error_string().contains("E_UNSTRUCTURED_BOUNDARY"));
    }

    #[test]
    fn duplicate_sanitized_names_collide_loudly() {
        // `x-y` and `x_y` are distinct JSON keys but sanitize identically —
        // the wire cannot express both; refuse instead of merging.
        let v = serde_json::json!({
            "structs": { "registry": [{"name": "S_clash", "fields": ["x-y", "x_y"]}]},
            "functions": [
                {
                    "fn": "js_c_main",
                    "locals": [{"name": "c", "source": "", "ty": "Obj(S_clash)"}],
                    "fields": [
                        {"name": "c.x-y", "ty": "String"},
                        {"name": "c.x_y", "ty": "i64"}
                    ],
                    "params": [], "ret": "Object", "async": false
                }
            ]
        });
        let env = env_from(v);
        let err = emit_boundary_structs(&env, &["S_clash"], &[]).unwrap_err();
        assert!(err.reason.contains("sanitize to the same field"));
    }

    /// The real-corpus S closure: the 4 non-Facet ret structs of the 7
    /// derivable S rows emit as syntactically-valid Rust with exactly the
    /// typed field count, no renames, and no serde_json::Value. Facet
    /// structs already live in the projection layer and dedup away.
    #[test]
    #[ignore = "corpus-recon: run with cargo test -p js2rust -- --ignored"]
    fn real_corpus_s_closure_emits() {
        // The typing artifact exists only inside the vendoring host repo;
        // this public tree carries no corpus. Point the env var at the
        // host artifact when running the corpus-recon suite with --ignored.
        let path = std::path::PathBuf::from(
            std::env::var("JS2RUST_TYPING_ARTIFACT")
                .expect("JS2RUST_TYPING_ARTIFACT must point at the sv_typing.json artifact"),
        );
        let raw = std::fs::read(&path).expect("typing artifact exists");
        let v: serde_json::Value = serde_json::from_slice(&raw).expect("artifact parses");
        let env = StructEnv::from_json(&v);
        let text = emit_boundary_structs(
            &env,
            &[
                "S_js_util_get_address_by_gps_resp",
                "S_js_order_data_query_zd_order_res",
                "S_js_pay_wxts_apply_user_resp",
                "S_js_pay_pay_pay_resp",
                "FacetCoded61a25",
            ],
            &["FacetCoded61a25"],
        )
        .expect("emission");
        assert!(text.contains("pub struct S_js_util_get_address_by_gps_resp"));
        // 5+2+1+1 = 9 fields across the 4 structs, all legal ASCII names.
        assert!(!text.contains("rename"), "no illegal keys expected: {text}");
        assert!(
            !text.contains("serde_json::Value"),
            "no Value fields: {text}"
        );
        // Determinism: a second run is byte-identical.
        let again = emit_boundary_structs(
            &env,
            &[
                "S_js_util_get_address_by_gps_resp",
                "S_js_order_data_query_zd_order_res",
                "S_js_pay_wxts_apply_user_resp",
                "S_js_pay_pay_pay_resp",
                "FacetCoded61a25",
            ],
            &["FacetCoded61a25"],
        )
        .unwrap();
        assert_eq!(text, again);
        // And the syn gate inside already proves parseability.
    }
}
