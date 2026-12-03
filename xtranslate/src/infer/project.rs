//! Projection layer (D1 §3.4): schema-expanded structs → type evidence.
//!
//! The codegen already expands every corpus file's GraphQL selection set
//! against `schema.graphql` and emits the result as Rust structs in
//! `src/gen/types.rs`. That file is ground truth for "which field has which
//! type", so the inference does not need to re-parse selection sets — it reads
//! the projection table and uses it to type the payload roots that the corpus
//! accesses (`resp.myself.a_branch_director` and friends).
//!
//! Only field names come from the codegen; the mapping to our lattice is ours.

use std::collections::BTreeMap;

use crate::infer::typing::Ty;

/// struct name → [(field, Rust type as written)]
pub type Projections = BTreeMap<String, Vec<(String, String)>>;

/// Parse `pub struct X { pub f: Ty, ... }` blocks out of the generated file.
///
/// rustfmt wraps long generic types onto the next line
/// (`pub f:\n    Option<Sub>,`), so a field whose line ends right after the
/// colon keeps ACCUMULATING until its type line ends with a comma. A field
/// dropped here silently vanished from every struct shape — the projection
/// looked like it lacked a field the schema really selects (measured:
/// `Facetfa202336c667.product_strategy_entity`).
pub fn parse_types_rs(src: &str) -> Projections {
    let mut out: Projections = BTreeMap::new();
    let mut current: Option<String> = None;
    // (struct, field) whose type continues on the following lines.
    let mut pending: Option<(String, String)> = None;
    let mut acc = String::new();
    for raw in src.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("pub struct ") {
            let name = rest
                .split(|c: char| c == '{' || c.is_whitespace())
                .next()
                .unwrap_or("")
                .trim();
            if !name.is_empty() {
                current = Some(name.to_string());
                out.entry(name.to_string()).or_default();
            }
            pending = None;
            continue;
        }
        if line == "}" {
            current = None;
            pending = None;
            continue;
        }
        if let Some((sname, field)) = pending.take() {
            if line.starts_with('#') || line.starts_with("pub ") {
                // Malformed continuation — drop the field, don't invent it.
                acc.clear();
                // fall through: this line is a real field/attr of its own.
            } else if line.starts_with("//") {
                // A comment can separate the comma line from the type —
                // the type ended above without our seeing it; whatever was
                // accumulated IS the type.
                if !acc.is_empty() {
                    out.entry(sname)
                        .or_default()
                        .push((field, acc.trim().trim_end_matches(',').trim().to_string()));
                }
                acc.clear();
                continue;
            } else {
                acc.push_str(line);
                if line.ends_with(',') {
                    let ty = acc.trim().trim_end_matches(',').trim();
                    if !ty.is_empty() {
                        out.entry(sname).or_default().push((field, ty.to_string()));
                    }
                    acc.clear();
                    continue;
                }
                pending = Some((sname, field));
                continue;
            }
        }
        if let Some(ref sname) = current {
            if line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            if let Some(rest) = line.strip_prefix("pub ") {
                if let Some((field, ty)) = rest.split_once(':') {
                    let field = field.trim();
                    let ty = ty.trim().trim_end_matches(',').trim();
                    if field.is_empty() || ty.is_empty() {
                        // Empty TYPE: the type continues on the next line.
                        if !field.is_empty() && ty.is_empty() {
                            pending = Some((sname.clone(), field.to_string()));
                            acc.clear();
                        }
                        continue;
                    }
                    out.entry(sname.clone())
                        .or_default()
                        .push((field.to_string(), ty.to_string()));
                }
            }
        }
    }
    // drop structs without fields (derive-only or nested markers)
    out.retain(|_, fields| !fields.is_empty());
    out
}

/// Map a Rust type as written in `gen/types.rs` onto the inference lattice.
pub fn rust_ty_to_ty(s: &str, known: &Projections) -> Ty {
    let t = s.trim();
    if let Some(inner) = strip_generic(t, "Option") {
        let inner_ty = rust_ty_to_ty(inner, known);
        return match inner_ty {
            Ty::Unknown => Ty::Unknown,
            other => Ty::Opt(Box::new(other)),
        };
    }
    if let Some(inner) = strip_generic(t, "Vec") {
        return Ty::Array(Box::new(rust_ty_to_ty(inner, known)));
    }
    if let Some(inner) = strip_generic(t, "HashMap") {
        // HashMap<String, T> → T keyed dynamically; the value type still counts.
        let val = inner.split(',').nth(1).unwrap_or(inner);
        return rust_ty_to_ty(val, known);
    }
    match t {
        "String" | "&str" => Ty::Str,
        "i64" | "i32" | "u32" | "u64" | "usize" => Ty::I64,
        "f64" | "f32" => Ty::F64,
        "bool" => Ty::Bool,
        "()" => Ty::Void,
        _ => {
            let name = t.split('<').next().unwrap_or(t).trim();
            if known.contains_key(name)
                || name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            {
                Ty::Obj(name.to_string())
            } else {
                Ty::Unknown
            }
        }
    }
}

fn strip_generic<'a>(t: &'a str, name: &str) -> Option<&'a str> {
    let rest = t.strip_prefix(name)?.trim_start();
    let rest = rest.strip_prefix('<')?;
    let inner = rest.strip_suffix('>')?;
    Some(inner.trim())
}

/// The struct a type descends into: `Obj`, `Option<Obj>`, `Vec<Obj>`.
fn descend(ty: &Ty) -> Option<&str> {
    match ty {
        Ty::Obj(n) => Some(n),
        Ty::Opt(t) => descend(t),
        Ty::Array(t) => descend(t),
        _ => None,
    }
}

/// Resolve a field path (`myself.a_branch_director`) against a projection root.
/// Optional/wrapped structs still descend (`Option<FacetX>` → FacetX fields).
pub fn resolve_path(proj: &Projections, root: &str, segs: &[String]) -> Option<Ty> {
    let mut cur = root.to_string();
    for (i, seg) in segs.iter().enumerate() {
        let fields = proj.get(&cur)?;
        let ty_str = fields.iter().find(|(f, _)| f == seg).map(|(_, t)| t)?;
        let ty = rust_ty_to_ty(ty_str, proj);
        let is_last = i + 1 == segs.len();
        match descend(&ty) {
            Some(next) if !is_last => cur = next.to_string(),
            _ => return is_last.then_some(ty),
        }
    }
    None
}

/// The ELEMENT type a container type holds, applied `markers` times: each
/// `[]` in a slot path (`x[].a[].f`) drops one array layer after Option
/// wrappers. A non-container type is returned as-is (scalar element paths
/// resolve through `descend` already). Array nullability stays with the
/// container slot — the element is not nullable because the array might be.
pub fn elem_ty(ty: Ty, markers: usize) -> Ty {
    let mut out = ty;
    for _ in 0..markers {
        while let Ty::Opt(inner) = out {
            out = *inner;
        }
        if let Ty::Array(inner) = out {
            out = *inner;
        }
    }
    out
}

/// Global fallback: field name → every type seen for it across ALL projection
/// structs. A name with exactly one type is safe to use anywhere; ambiguous
/// names are skipped rather than guessed.
pub fn global_fields(proj: &Projections) -> BTreeMap<String, Vec<Ty>> {
    let mut out: BTreeMap<String, Vec<Ty>> = BTreeMap::new();
    for fields in proj.values() {
        for (f, ty_str) in fields {
            let ty = rust_ty_to_ty(ty_str, proj);
            let slot = out.entry(f.clone()).or_default();
            if !slot.contains(&ty) {
                slot.push(ty);
            }
        }
    }
    out
}

/// Payload roots the corpus uses for GraphQL/golang results. Documentation
/// only: injection attempts every own-value path and relies on the projection
/// table to reject non-schema names.
#[allow(dead_code)]
pub const PAYLOAD_ROOTS: &[&str] = &[
    "resp",
    "res",
    "data",
    "result",
    "ret",
    "respData",
    "order",
    "orderData",
    "list",
    "rows",
    "item",
    "items",
    "record",
    "obj",
    "info",
    "detail",
    "body",
    "payload",
    "response",
    "params",
    "extra",
    "input",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_resolve() {
        let src = r#"
pub struct FuncAiGen {
    pub myself: Option<FacetX>,
    pub flags: String,
}
pub struct FacetX {
    pub a_branch_director: String,
    pub a_menu_controll: Vec<String>,
}
"#;
        let p = parse_types_rs(src);
        assert_eq!(p.len(), 2);
        println!("keys={:?}", p.keys().collect::<Vec<_>>());
        println!("FuncAiGen={:?}", p.get("FuncAiGen"));
        println!("FacetX={:?}", p.get("FacetX"));
        let t = resolve_path(
            &p,
            "FuncAiGen",
            &["myself".to_string(), "a_branch_director".to_string()],
        );
        assert_eq!(t, Some(Ty::Str));
        let t2 = resolve_path(&p, "FuncAiGen", &["flags".to_string()]);
        assert_eq!(t2, Some(Ty::Str));
        let t3 = resolve_path(&p, "FacetX", &["a_menu_controll".to_string()]);
        assert_eq!(t3, Some(Ty::Array(Box::new(Ty::Str))));
        assert_eq!(resolve_path(&p, "FuncAiGen", &["nope".to_string()]), None);
    }

    #[test]
    fn missing_root_is_none() {
        let p = parse_types_rs("");
        assert!(resolve_path(&p, "X", &["a".to_string()]).is_none());
    }

    /// rustfmt wraps long generic types onto their own line: the field line
    /// ends right after the colon. The parser must ACCUMULATE until the
    /// type line's comma — a dropped field made the projection look like it
    /// lacked a field the schema really selects.
    #[test]
    fn wrapped_type_lines_keep_their_field() {
        let src = r#"
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct Facetfa202336c667 {
    pub code: Option<String>,
    pub product_strategy_entity:
        Option<FacetProductStrategyPkLinkAltProductPackagePkEntitiesc6a53e>,
    // (sub-struct: FacetProductStrategyPkLinkAltProductPackagePkEntitiesc6a53e)
    pub next: Option<String>,
}
"#;
        let p = parse_types_rs(src);
        let fields = &p["Facetfa202336c667"];
        assert_eq!(fields.len(), 3, "{fields:?}");
        assert_eq!(fields[1].0, "product_strategy_entity");
        assert_eq!(
            fields[1].1,
            "Option<FacetProductStrategyPkLinkAltProductPackagePkEntitiesc6a53e>"
        );
        // The sub-struct named by the wrapped type resolves through descend.
        let t = resolve_path(&p, "Facetfa202336c667", &["product_strategy_entity".into()]);
        assert!(
            matches!(t, Some(Ty::Opt(inner)) if matches!(*inner, Ty::Obj(ref n) if n == "FacetProductStrategyPkLinkAltProductPackagePkEntitiesc6a53e"))
        );
    }

    #[test]
    fn elem_ty_strips_container_wrappers() {
        use Ty::*;
        // `Option<Vec<Obj>>` with one marker -> the object itself.
        let t = Opt(Box::new(Array(Box::new(Obj("Facet".into())))));
        assert_eq!(elem_ty(t, 1), Obj("Facet".into()));
        // Nested arrays, two markers.
        let t = Opt(Box::new(Array(Box::new(Array(Box::new(Str))))));
        assert_eq!(elem_ty(t, 2), Str);
        // Zero markers: nothing stripped (a plain field path keeps its type).
        assert_eq!(elem_ty(Opt(Box::new(Str)), 0), Opt(Box::new(Str)));
        // A scalar keep its own Optionality?? No - zero markers never unwraps;
        // a scalar element path already resolved through descend.
        assert_eq!(elem_ty(Str, 3), Str);
    }
}
