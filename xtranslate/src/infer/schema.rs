//! Batch 3 (E2): minimal GraphQL SDL reader + query-root reader for the
//! schema response injection.
//!
//! The corpus builds queries as template literals (`await graphql(\`query {
//! q: orders(...) { ... }\`)`). The QUERY TEXT is the contract: its root
//! fields are typed by `schema.graphql`, so the JS body never needs a JSDoc
//! for them. Only statically-known roots are read — an interpolated selection
//! set (`${fields}`) is dynamic and stops the descent.

use std::collections::{BTreeMap, BTreeSet};

use crate::infer::typing::Ty;

#[derive(Debug, Clone, PartialEq, Eq)]
enum TypeRef {
    Named(String),
    List(Box<TypeRef>),
    NonNull(Box<TypeRef>),
}

/// Response types of the schema's root fields. Object/interface/input types
/// map to `AnyObj` (never to a fabricated struct name — a schema name is not
/// a projection struct); the four scalar families map to their JS types.
#[derive(Debug, Default)]
pub struct Schema {
    types: BTreeMap<String, BTreeMap<String, TypeRef>>,
    enums: BTreeSet<String>,
    query_root: String,
    mutation_root: String,
}

impl Schema {
    pub fn is_ready(&self) -> bool {
        !self.query_root.is_empty() && !self.mutation_root.is_empty()
    }

    /// JS-side type of a response root field (`query { q: orders }` → the type
    /// of `QueryRoot.orders`). Top-level nullability becomes `Opt`.
    pub fn root_field_ty(&self, root_kind: &str, field: &str) -> Option<Ty> {
        let root = match root_kind {
            "query" => &self.query_root,
            "mutation" => &self.mutation_root,
            _ => return None,
        };
        let tr = self.types.get(root)?.get(field)?;
        let nullable = !matches!(tr, TypeRef::NonNull(_));
        let t = self.map_ty(tr);
        Some(if nullable { Ty::Opt(Box::new(t)) } else { t })
    }

    fn map_ty(&self, tr: &TypeRef) -> Ty {
        match tr {
            TypeRef::NonNull(inner) => self.map_ty(inner),
            TypeRef::List(inner) => Ty::Array(Box::new(self.map_ty(inner))),
            TypeRef::Named(n) => {
                if let Some(t) = scalar_ty(n) {
                    t
                } else if self.enums.contains(n.as_str()) {
                    Ty::Str
                } else {
                    Ty::AnyObj
                }
            }
        }
    }
}

fn scalar_ty(name: &str) -> Option<Ty> {
    Some(match name {
        "String" | "ID" | "DateTime" | "Iccid" | "OrderCode" | "PhoneNumber" | "LogisticsCode" => {
            Ty::Str
        }
        "Int" => Ty::I64,
        "Float" => Ty::F64,
        "Boolean" => Ty::Bool,
        "Map" | "JSONObject" | "JSON" => Ty::AnyObj,
        _ => return None,
    })
}

/// Line-oriented SDL reader. The schema is generated and formatted one field
/// per line, so block tracking is enough — no tokenizer needed.
pub fn parse(sdl: &str) -> Schema {
    let mut s = Schema::default();
    let mut cur_type: Option<String> = None;
    let mut in_desc = false;
    let mut in_schema = false;
    let mut in_skip_block = false;
    for line in sdl.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        // Description blocks: `"""` opens/closes, a single-line `"""…"""`
        // stays inline.
        if let Some(rest) = l.strip_prefix("\"\"\"") {
            if rest.contains("\"\"\"") {
                continue;
            }
            in_desc = !in_desc;
            continue;
        }
        if in_desc || l.starts_with('"') {
            continue;
        }
        if in_skip_block {
            if l == "}" {
                in_skip_block = false;
            }
            continue;
        }
        if l == "schema {" {
            in_schema = true;
            continue;
        }
        if in_schema {
            if l == "}" {
                in_schema = false;
                continue;
            }
            if let Some(rest) = l.strip_prefix("query:") {
                s.query_root = rest.trim().to_string();
            } else if let Some(rest) = l.strip_prefix("mutation:") {
                s.mutation_root = rest.trim().to_string();
            }
            continue;
        }
        if l.starts_with("type ") || l.starts_with("interface ") {
            cur_type = l.split_whitespace().nth(1).map(str::to_string);
            // A one-line `type X { … }` body cannot be read line-wise; the
            // generated schema always opens the brace on the next line, so a
            // trailing body means we skip the whole line.
            if l.ends_with('{') {
                continue;
            }
            if l.contains('}') {
                cur_type = None;
            }
            continue;
        }
        if l.starts_with("input ") {
            in_skip_block = true;
            cur_type = None;
            continue;
        }
        if l.starts_with("enum ") {
            if let Some(n) = l.split_whitespace().nth(1) {
                s.enums.insert(n.to_string());
            }
            in_skip_block = true;
            cur_type = None;
            continue;
        }
        if l.starts_with("directive ")
            || l.starts_with("scalar ")
            || l.starts_with("union ")
            || l.starts_with("extend ")
        {
            continue;
        }
        if l == "}" {
            cur_type = None;
            continue;
        }
        if let Some(tname) = &cur_type {
            if let Some((fname, tr)) = parse_field_line(l) {
                s.types.entry(tname.clone()).or_default().insert(fname, tr);
            }
        }
    }
    s
}

/// `name(args): Type! @directive` → (name, TypeRef).
fn parse_field_line(l: &str) -> Option<(String, TypeRef)> {
    let name_end = l
        .find(|c: char| c == '(' || c == ':' || c.is_whitespace())
        .unwrap_or(l.len());
    let name = &l[..name_end];
    if name.is_empty() || !name.chars().next()?.is_ascii_alphabetic() {
        return None;
    }
    // Find the top-level `:` (argument lists carry their own colons).
    let mut depth = 0i32;
    let mut colon = None;
    for (idx, c) in l.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ':' if depth == 0 => {
                colon = Some(idx);
                break;
            }
            _ => {}
        }
    }
    let ty_txt = &l[colon? + 1..];
    // A trailing directive (`@join(sep: ",")`) is not part of the type.
    let ty_txt = ty_txt.split(" @").next().unwrap_or(ty_txt);
    Some((name.to_string(), parse_type_ref(ty_txt)?))
}

fn parse_type_ref(s: &str) -> Option<TypeRef> {
    let s = s.trim();
    if let Some(inner) = s.strip_suffix('!') {
        return Some(TypeRef::NonNull(Box::new(parse_type_ref(inner)?)));
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        return Some(TypeRef::List(Box::new(parse_type_ref(inner)?)));
    }
    let name: String = s
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        None
    } else {
        Some(TypeRef::Named(name))
    }
}

/// Root kind + root selections `(response_key, schema_field)` of a query
/// document. `q: orders(...)` responds under `q` while the schema field is
/// `orders`. Stops at an interpolated selection node.
pub fn query_root_fields(text: &str) -> Option<(&'static str, Vec<(String, String)>)> {
    let (kind, at) = if let Some(p) = text.find("query") {
        ("query", p)
    } else {
        ("mutation", text.find("mutation")?)
    };
    // Only the first keyword counts; a `mutation` before it would win.
    if kind == "mutation" && text[..at].contains("query") {
        return None;
    }
    let bytes = text.as_bytes();
    let mut i = at + kind.len();
    // Optional operation name, then an optional variable list, then `{`.
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '{' {
            break;
        }
        if c == '(' {
            let mut depth = 0i32;
            while i < bytes.len() {
                match bytes[i] as char {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            continue;
        }
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    let mut out = Vec::new();
    scan_selection(text, i + 1, &mut out);
    Some((kind, out))
}

/// First-level selection of a `{ … }` body starting after `start`.
fn scan_selection(text: &str, start: usize, out: &mut Vec<(String, String)>) {
    let bytes = text.as_bytes();
    let mut i = start;
    let mut depth = 1i32;
    while i < bytes.len() {
        let c = bytes[i] as char;
        // `${fields}` — the selection set is dynamic; nothing deeper is known.
        if c == '$' && bytes.get(i + 1) == Some(&b'{') {
            return;
        }
        match c {
            '{' => {
                depth += 1;
                i += 1;
            }
            '}' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return;
                }
            }
            '(' => {
                // Skip an argument list (it may carry `:`, `{`, strings).
                let mut pd = 0i32;
                while i < bytes.len() {
                    match bytes[i] as char {
                        '(' => pd += 1,
                        ')' => pd -= 1,
                        '"' => {
                            // Skip a quoted argument string.
                            i += 1;
                            while i < bytes.len() && bytes[i] != b'"' {
                                if bytes[i] == b'\\' {
                                    i += 1;
                                }
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                    if pd == 0 {
                        break;
                    }
                }
            }
            _ if c.is_ascii_alphabetic() || c == '_' => {
                let s = i;
                while i < bytes.len()
                    && ((bytes[i] as char).is_ascii_alphanumeric() || bytes[i] as char == '_')
                {
                    i += 1;
                }
                let word = &text[s..i];
                if depth == 1 {
                    let mut j = i;
                    while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b':' {
                        // `alias: field` — the response KEY is the alias, the
                        // schema lookup name is the field.
                        j += 1;
                        while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                            j += 1;
                        }
                        let s2 = j;
                        while j < bytes.len()
                            && ((bytes[j] as char).is_ascii_alphanumeric()
                                || bytes[j] as char == '_')
                        {
                            j += 1;
                        }
                        if j > s2 {
                            out.push((word.to_string(), text[s2..j].to_string()));
                            i = j;
                        }
                    } else if word != "on" {
                        out.push((word.to_string(), word.to_string()));
                    }
                }
            }
            _ => {
                i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SDL: &str = "\
schema {
    query: QueryRoot
    mutation: MutationRoot
}

scalar DateTime

type QueryRoot {
    orders(codes: [OrderCode!]!): [Order!]!
    entity_eq(class: String!, field: String!, values: [String!]!): Map!
}

type MutationRoot {
    setnx(key: String!, timeout: Int!, value: String!): String
    func_script(name: String!, req: String!): Map!
}

type Order {
    order_code: OrderCode!
}

enum Scene {
    A
    B
}
";

    #[test]
    fn schema_reads_root_field_types() {
        let s = parse(SDL);
        assert!(s.is_ready());
        // Non-null list of object → Array(AnyObj).
        assert_eq!(
            s.root_field_ty("query", "orders"),
            Some(Ty::Array(Box::new(Ty::AnyObj)))
        );
        // Non-null scalar.
        assert_eq!(s.root_field_ty("query", "entity_eq"), Some(Ty::AnyObj));
        // Nullable scalar → Option.
        assert_eq!(
            s.root_field_ty("mutation", "setnx"),
            Some(Ty::Opt(Box::new(Ty::Str)))
        );
        // Unknown field / root.
        assert_eq!(s.root_field_ty("mutation", "nope"), None);
        assert_eq!(s.root_field_ty("subscription", "setnx"), None);
    }

    #[test]
    fn query_roots_read_aliases_and_stop_at_interpolation() {
        // Alias wins as the response key; args are skipped.
        let (kind, fields) =
            query_root_fields("query MyQ {\n  q: orders(codes: [\"x\"]) { order_code }\n}")
                .unwrap();
        assert_eq!(kind, "query");
        assert_eq!(fields, vec![("q".to_string(), "orders".to_string())]);

        let (kind, fields) = query_root_fields(
            "mutation { setnx(key: \"k\", timeout: 1, value: \"v\") func_script(name: \"n\", req: \"r\") }",
        )
        .unwrap();
        assert_eq!(kind, "mutation");
        assert_eq!(
            fields,
            vec![
                ("setnx".to_string(), "setnx".to_string()),
                ("func_script".to_string(), "func_script".to_string())
            ]
        );

        // An interpolated selection set is dynamic: selections before it
        // survive, nothing after it is claimed.
        let (_, fields) = query_root_fields("query { q: orders(...) { ${fields} } }").unwrap();
        assert_eq!(fields, vec![("q".to_string(), "orders".to_string())]);

        // Interpolation at the top level stops immediately.
        let (_, fields) = query_root_fields("query { ${dynamic} }").unwrap();
        assert!(fields.is_empty());
    }
}
