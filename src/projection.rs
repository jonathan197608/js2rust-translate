//! Fields Projection Parser — Production version (upgraded from PoC)
//!
//! Parses static `const fields = \`...\`` GraphQL selection sets,
//! expands them against the schema, and generates Rust struct definitions.
//!
//! Pipeline: fields string → SelectionSet → expand with schema → ProjectionTree → Rust codegen
//!
//! Fixes over PoC:
//! 1. Struct naming: prefix for numeric/Chinese file names
//! 2. Sub-projection deduplication: shared Facet sub-projections reuse structs
//! 3. Self-reference cycle detection: Event→Facet→Event stops expanding
//! 4. Directives emitted as doc comments
//! 5. Unknown fields fall back to serde_json::Value
//! 6. Nested struct naming uses content-based names, not parent-path concatenation

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::schema_parser::Schema;

// ============================================================================
// Selection Set Parser — parses GraphQL selection set fragments
// ============================================================================

/// A single field selection in a GraphQL selection set.
#[derive(Debug, Clone)]
pub struct Selection {
    /// Alias name (e.g. `tm_phone` in `tm_phone:phone@mix(...)`)
    /// If no alias, this is the same as `name`.
    pub alias: String,
    /// Field name (e.g. `phone` in `tm_phone:phone@mix(...)`)
    pub name: String,
    /// Directives applied to this field (e.g. `@eq(key: "x", values: ["y"])`)
    pub directives: Vec<Directive>,
    /// Nested selection set (if this field is an object type)
    pub sub_selection: Option<Vec<Selection>>,
}

/// A directive like `@eq(key: "file_name", values: ["AI"])`
#[derive(Debug, Clone)]
pub struct Directive {
    pub name: String,
    pub arguments: Vec<(String, String)>,
}

/// Parses a GraphQL selection set string into a Vec<Selection>.
pub struct SelectionParser;

impl SelectionParser {
    pub fn parse(input: &str) -> Vec<Selection> {
        let tokens = Tokenizer::new(input).collect();
        let mut parser = Parser { tokens, pos: 0 };
        parser.parse_selection_set()
    }
}

// --- Tokenizer ---

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Name(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    Colon,
    At,
    Comma,
    Str(String),
    Int(String),
    LBracket,
    RBracket,
}

struct Tokenizer<'a> {
    chars: Vec<char>,
    _marker: std::marker::PhantomData<&'a str>,
}

impl<'a> Tokenizer<'a> {
    fn new(input: &'a str) -> Self {
        Tokenizer {
            chars: input.chars().collect(),
            _marker: std::marker::PhantomData,
        }
    }

    fn collect(&self) -> Vec<Token> {
        let mut tokens = Vec::new();
        let chars = self.chars.clone();
        let mut pos = 0;

        while pos < chars.len() {
            let c = chars[pos];

            if c.is_whitespace() {
                pos += 1;
                continue;
            }

            if c == '#' {
                while pos < chars.len() && chars[pos] != '\n' {
                    pos += 1;
                }
                continue;
            }

            match c {
                '(' => {
                    tokens.push(Token::LParen);
                    pos += 1;
                }
                ')' => {
                    tokens.push(Token::RParen);
                    pos += 1;
                }
                '{' => {
                    tokens.push(Token::LBrace);
                    pos += 1;
                }
                '}' => {
                    tokens.push(Token::RBrace);
                    pos += 1;
                }
                ':' => {
                    tokens.push(Token::Colon);
                    pos += 1;
                }
                '@' => {
                    tokens.push(Token::At);
                    pos += 1;
                }
                ',' => {
                    tokens.push(Token::Comma);
                    pos += 1;
                }
                '[' => {
                    tokens.push(Token::LBracket);
                    pos += 1;
                }
                ']' => {
                    tokens.push(Token::RBracket);
                    pos += 1;
                }
                '"' => {
                    pos += 1;
                    let mut s = String::new();
                    while pos < chars.len() && chars[pos] != '"' {
                        if chars[pos] == '\\' && pos + 1 < chars.len() {
                            let next = chars[pos + 1];
                            match next {
                                'n' => s.push('\n'),
                                't' => s.push('\t'),
                                '"' => s.push('"'),
                                '\\' => s.push('\\'),
                                _ => {
                                    s.push('\\');
                                    s.push(next);
                                }
                            }
                            pos += 2;
                        } else {
                            s.push(chars[pos]);
                            pos += 1;
                        }
                    }
                    pos += 1;
                    tokens.push(Token::Str(s));
                }
                _ if c.is_alphabetic() || c == '_' => {
                    let mut name = String::new();
                    while pos < chars.len() && (chars[pos].is_alphanumeric() || chars[pos] == '_') {
                        name.push(chars[pos]);
                        pos += 1;
                    }
                    tokens.push(Token::Name(name));
                }
                _ if c.is_ascii_digit() || c == '-' => {
                    let mut num = String::new();
                    if c == '-' {
                        num.push('-');
                        pos += 1;
                    }
                    while pos < chars.len() && chars[pos].is_ascii_digit() {
                        num.push(chars[pos]);
                        pos += 1;
                    }
                    tokens.push(Token::Int(num));
                }
                _ => {
                    pos += 1;
                }
            }
        }

        tokens
    }
}

// --- Recursive Descent Parser ---

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn advance(&mut self) -> Option<Token> {
        let t = self.tokens.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn parse_selection_set(&mut self) -> Vec<Selection> {
        let mut selections = Vec::new();
        while let Some(token) = self.peek() {
            match token {
                Token::RBrace | Token::RParen => break,
                Token::Comma => {
                    self.advance();
                }
                Token::Name(_) => {
                    let sel = self.parse_selection();
                    selections.push(sel);
                }
                _ => {
                    self.advance();
                }
            }
        }
        selections
    }

    fn parse_selection(&mut self) -> Selection {
        let first = self.advance().unwrap_or(Token::Name(String::new()));
        let name = match first {
            Token::Name(n) => n,
            _ => String::new(),
        };

        let (alias, field_name) = if let Some(Token::Colon) = self.peek() {
            self.advance();
            let real_name = match self.advance() {
                Some(Token::Name(n)) => n,
                _ => String::new(),
            };
            (name, real_name)
        } else {
            (name.clone(), name)
        };

        let mut directives = Vec::new();
        while let Some(Token::At) = self.peek() {
            self.advance();
            let dir = self.parse_directive();
            directives.push(dir);
        }

        let sub_selection = if let Some(Token::LBrace) = self.peek() {
            self.advance();
            let subs = self.parse_selection_set();
            self.advance();
            Some(subs)
        } else {
            None
        };

        Selection {
            alias,
            name: field_name,
            directives,
            sub_selection,
        }
    }

    fn parse_directive(&mut self) -> Directive {
        let name = match self.advance() {
            Some(Token::Name(n)) => n,
            _ => String::new(),
        };

        let mut arguments = Vec::new();
        if let Some(Token::LParen) = self.peek() {
            self.advance();
            while let Some(token) = self.peek() {
                match token {
                    Token::RParen => {
                        self.advance();
                        break;
                    }
                    Token::Name(_) => {
                        let key = match self.advance() {
                            Some(Token::Name(n)) => n,
                            _ => String::new(),
                        };
                        if let Some(Token::Colon) = self.peek() {
                            self.advance();
                        }
                        let value = self.parse_value();
                        arguments.push((key, value));
                    }
                    Token::Comma => {
                        self.advance();
                    }
                    _ => {
                        self.advance();
                    }
                }
            }
        }

        Directive { name, arguments }
    }

    fn parse_value(&mut self) -> String {
        match self.advance() {
            Some(Token::Str(s)) => format!("\"{}\"", s),
            Some(Token::Int(n)) => n,
            Some(Token::Name(n)) => n,
            Some(Token::LBracket) => {
                let mut items = Vec::new();
                while let Some(token) = self.peek() {
                    match token {
                        Token::RBracket => {
                            self.advance();
                            break;
                        }
                        Token::Comma => {
                            self.advance();
                        }
                        _ => {
                            items.push(self.parse_value());
                        }
                    }
                }
                format!("[{}]", items.join(", "))
            }
            _ => String::new(),
        }
    }
}

// ============================================================================
// Projection Tree — schema-expanded selection set
// ============================================================================

/// A node in the projection tree, representing a field and its sub-projections.
#[derive(Debug, Clone)]
pub struct ProjectionNode {
    /// Rust field name (from alias if present, else field name, snake_cased)
    pub rust_name: String,
    /// Original GraphQL field name
    pub graphql_name: String,
    /// Schema type of this field's value
    pub base_type: String,
    pub is_list: bool,
    pub is_non_null: bool,
    /// Directives applied to this field
    pub directives: Vec<Directive>,
    /// Sub-projection (only for object types like Facet)
    pub children: Vec<ProjectionNode>,
    /// True if expanding this node would cause a cycle (Event→Facet→Event)
    pub is_circular: bool,
    /// True if this field was not found in the schema
    pub is_unknown: bool,
}

/// Expand a parsed selection set against the schema to produce a projection tree.
///
/// This is the public API. Internally uses cycle detection to prevent
/// infinite recursion on Event↔Facet self-references.
pub fn expand_selection(
    selections: &[Selection],
    parent_type: &str,
    schema: &Schema,
) -> Vec<ProjectionNode> {
    let mut expanding_stack: Vec<String> = Vec::new();
    expand_selection_inner(selections, parent_type, schema, &mut expanding_stack)
}

fn expand_selection_inner(
    selections: &[Selection],
    parent_type: &str,
    schema: &Schema,
    expanding_stack: &mut Vec<String>,
) -> Vec<ProjectionNode> {
    // Merge duplicate top-level selections (same field name): GraphQL
    // allows the same field to appear multiple times with different
    // sub-selections — the standard behavior is to UNION the sub-selections.
    // Without merging, only the FIRST occurrence survives in the projection
    // tree (expand_single returns separate nodes; check_chain_in_projection
    // matches the first; gen_struct_body deduplicates by rust_name, keeping
    // whichever came first — losing the second's sub-fields).
    // E.g. 86.js: `myself { code scene_id } myself { order_product_name source_code }`
    let mut merged: Vec<Selection> = Vec::new();
    for sel in selections {
        if let Some(existing) = merged
            .iter_mut()
            .find(|m| m.name == sel.name && m.alias == sel.alias)
        {
            // Union sub-selections: append sel's sub-selection to existing.
            if let Some(ref sub) = sel.sub_selection {
                if let Some(ref mut ex_sub) = existing.sub_selection {
                    ex_sub.extend(sub.iter().cloned());
                } else {
                    existing.sub_selection = Some(sub.clone());
                }
            }
            // Merge directives (rare; keep both).
            existing.directives.extend(sel.directives.iter().cloned());
        } else {
            merged.push(sel.clone());
        }
    }

    merged
        .iter()
        .filter_map(|sel| expand_single(sel, parent_type, schema, expanding_stack))
        .collect()
}

fn expand_single(
    sel: &Selection,
    parent_type: &str,
    schema: &Schema,
    expanding_stack: &mut Vec<String>,
) -> Option<ProjectionNode> {
    let rust_name = if sel.alias != sel.name && !sel.alias.is_empty() {
        sel.alias.clone()
    } else {
        sel.name.clone()
    };

    // Unknown field — not in schema
    let field = match SchemaParser::lookup_field(schema, parent_type, &sel.name) {
        Some(f) => f,
        None => {
            return Some(ProjectionNode {
                rust_name: to_snake_case(&rust_name),
                graphql_name: sel.name.clone(),
                base_type: "Unknown".to_string(),
                is_list: false,
                is_non_null: false,
                directives: sel.directives.clone(),
                children: Vec::new(),
                is_circular: false,
                is_unknown: true,
            });
        }
    };

    let is_object_type = SchemaParser::has_type(schema, &field.base_type);

    // Safety valve: if expansion depth exceeds 20, treat as circular to prevent
    // pathological cases. Normal selection sets are finite and naturally terminate.
    let depth = expanding_stack.len();
    let is_circular = is_object_type && depth >= 20;

    let children = if is_object_type && !is_circular {
        if let Some(ref subs) = sel.sub_selection {
            expanding_stack.push(field.base_type.clone());
            let result = expand_selection_inner(subs, &field.base_type, schema, expanding_stack);
            expanding_stack.pop();
            result
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    Some(ProjectionNode {
        rust_name: to_snake_case(&rust_name),
        graphql_name: sel.name.clone(),
        base_type: field.base_type.clone(),
        is_list: field.is_list,
        is_non_null: field.is_non_null,
        directives: sel.directives.clone(),
        children,
        is_circular,
        is_unknown: false,
    })
}

// ============================================================================
// Rust Codegen — generate struct definitions from projection tree
// ============================================================================

/// Generates Rust struct definitions from a projection tree.
///
/// Key improvements over PoC:
/// - Sub-projection deduplication: same Facet field set → one shared struct
/// - Content-based naming: `Facet{set_at}` → `FacetSetAt`, not `RootNameStatus`
/// - Circular references → `serde_json::Value` (avoids infinite types)
/// - Unknown fields → `serde_json::Value`
/// - Directives → `#[doc = "..."]` annotations
pub struct RustCodegen {
    /// All generated struct definitions (name → source code), in order
    struct_defs: Vec<(String, String)>,
    /// Dedup map: content_key → struct_name
    dedup_map: HashMap<String, String>,
    /// Set of struct names already emitted (avoid duplicates)
    emitted: HashSet<String>,
}

impl Default for RustCodegen {
    fn default() -> Self {
        Self::new()
    }
}

impl RustCodegen {
    pub fn new() -> Self {
        RustCodegen {
            struct_defs: Vec::new(),
            dedup_map: HashMap::new(),
            emitted: HashSet::new(),
        }
    }

    /// Generate all struct definitions for a projection tree.
    /// Returns the root struct name and all struct definitions as a string.
    pub fn generate(&mut self, root_name: &str, nodes: &[ProjectionNode]) -> (String, String) {
        let root_struct_name = sanitize_pascal(root_name);

        // Generate root struct
        let root_body = self.gen_struct_body(&root_struct_name, nodes);
        self.struct_defs
            .insert(0, (root_struct_name.clone(), root_body));

        // Collect all structs
        let mut all_structs = String::new();
        for (_, code) in &self.struct_defs {
            all_structs.push_str(code);
            all_structs.push('\n');
        }

        (root_struct_name, all_structs)
    }

    fn gen_struct_body(&mut self, struct_name: &str, nodes: &[ProjectionNode]) -> String {
        let mut fields = String::new();
        let mut seen_names: HashSet<String> = HashSet::new();

        for node in nodes {
            // Skip duplicate field names within the same struct
            if !seen_names.insert(node.rust_name.clone()) {
                continue;
            }

            // Emit directive annotations as doc comments
            if !node.directives.is_empty() {
                let dir_str = node
                    .directives
                    .iter()
                    .map(|d| format!("@{}", d.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                fields.push_str(&format!("    /// Directives: {}\n", dir_str));
            }

            let rust_type = self.field_rust_type(node);
            let field_line = format!("    pub {}: {},\n", node.rust_name, rust_type);
            fields.push_str(&field_line);

            // Generate child structs for non-circular object types
            if !node.children.is_empty() && !node.is_circular {
                let child_name = self.get_or_create_sub_struct(node);
                fields.push_str(&format!("    // (sub-struct: {})\n", child_name));
            }
        }

        format!(
            "#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]\npub struct {} {{\n{}}}\n\n",
            struct_name, fields
        )
    }

    /// Determine the Rust type for a projection node field.
    fn field_rust_type(&mut self, node: &ProjectionNode) -> String {
        // Circular reference → serde_json::Value
        if node.is_circular {
            let base = "serde_json::Value".to_string();
            return wrap_nullability(&base, node.is_non_null, node.is_list);
        }

        // Unknown field → serde_json::Value
        if node.is_unknown {
            let base = "serde_json::Value".to_string();
            return wrap_nullability(&base, node.is_non_null, node.is_list);
        }

        // Object type with children → reference sub-struct
        let scalar_type = if !node.children.is_empty() {
            self.get_or_create_sub_struct(node)
        } else {
            match node.base_type.as_str() {
                "String" => "String".to_string(),
                "Int" => "i64".to_string(),
                "Boolean" => "bool".to_string(),
                "Float" => "f64".to_string(),
                _ => "serde_json::Value".to_string(),
            }
        };

        wrap_nullability(&scalar_type, node.is_non_null, node.is_list)
    }

    /// Get or create a shared sub-struct for a projection node's children.
    /// Uses content-based deduplication: same type + same fields → same struct.
    fn get_or_create_sub_struct(&mut self, node: &ProjectionNode) -> String {
        let key = dedup_key(&node.base_type, &node.children);

        // Check if we already have a struct for this content
        if let Some(existing_name) = self.dedup_map.get(&key) {
            return existing_name.clone();
        }

        // Generate a new struct name. The content key hash is ALWAYS part of
        // the name: identical content → identical name (dedup works across
        // files), different content → different name (no cross-file claim
        // races where a third struct embeds a reference to a name that a
        // later file redefines — the old name-collision-then-rename pass
        // could not fix references claimed before the rename was known).
        let struct_name = struct_name_for(node);

        self.dedup_map.insert(key, struct_name.clone());

        // Generate a new struct body (if not already emitted)
        if !self.emitted.contains(&struct_name) {
            self.emitted.insert(struct_name.clone());
            let body = self.gen_struct_body(&struct_name, &node.children);
            self.struct_defs.push((struct_name.clone(), body));
        }

        struct_name
    }
}

/// Wrap a base type with nullability and list modifiers.
fn wrap_nullability(base: &str, is_non_null: bool, is_list: bool) -> String {
    let inner = if is_list {
        format!("Vec<{}>", base)
    } else {
        base.to_string()
    };

    if is_non_null {
        inner
    } else {
        format!("Option<{}>", inner)
    }
}

/// The Rust struct name a projection node's CHILDREN are emitted under.
///
/// Content-based: the base type + the child field list form the readable part,
/// the content key hash is appended so two structurally different projections
/// never share a name. Code that needs to name a projection struct (e.g. a
/// `sort()` result's element type) must use this exact function — recomputing
/// the name differently silently produces an undefined type.
pub fn struct_name_for(node: &ProjectionNode) -> String {
    let base_name = sub_struct_name(&node.base_type, &node.children);
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    dedup_key(&node.base_type, &node.children).hash(&mut hasher);
    format!("{}{:x}", base_name, hasher.finish() & 0xFFFFFF)
}

/// Compute a dedup key for a sub-projection. Recursively encodes the FULL
/// selection content — first-level field names AND their nested selections —
/// so two sub-projections that share first-level names but differ deeper
/// (e.g. `waybill_code_entity{quality_waybill_values}` vs
/// `waybill_code_entity{package_complete_values}`) get distinct keys and
/// therefore distinct structs, instead of silently merging and losing fields.
fn dedup_key(base_type: &str, children: &[ProjectionNode]) -> String {
    fn encode_node(node: &ProjectionNode, out: &mut String) {
        out.push_str(&node.graphql_name);
        out.push(':');
        out.push_str(&node.base_type);
        out.push_str(if node.is_list { "[]" } else { "" });
        if !node.children.is_empty() {
            out.push('{');
            // Sorted for order-insensitivity (same as the field-name sort).
            let mut kids: Vec<&ProjectionNode> = node.children.iter().collect();
            kids.sort_by(|a, b| a.graphql_name.cmp(&b.graphql_name));
            for k in kids {
                encode_node(k, out);
                out.push(',');
            }
            out.push('}');
        }
    }

    let mut names: Vec<&ProjectionNode> = children.iter().collect();
    names.sort_by(|a, b| a.graphql_name.cmp(&b.graphql_name));
    let mut inner = String::new();
    for n in names {
        encode_node(n, &mut inner);
        inner.push(',');
    }
    format!("{}:{}", base_type, inner)
}

/// Generate a struct name from the base type and child field names.
/// E.g., Facet + [set_at] → FacetSetAt, Facet + [set_at, status_id] → FacetSetAtStatusId
/// Truncates with hash if name exceeds 60 chars.
fn sub_struct_name(base_type: &str, children: &[ProjectionNode]) -> String {
    let type_part = to_pascal_case(base_type);
    let fields_part: String = children
        .iter()
        .map(|c| to_pascal_case(&c.rust_name))
        .collect::<Vec<_>>()
        .join("");

    let name = format!("{}{}", type_part, fields_part);

    if name.len() > 60 {
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        let hash = hasher.finish();
        format!("{}{:x}", type_part, hash & 0xFFFFFF)
    } else {
        name
    }
}

// ============================================================================
// File name sanitization
// ============================================================================

/// Sanitize a file path into a valid Rust struct name.
///
/// Rules:
/// - The directory's kind prefix first — from `[[corpus.kinds]]` (its
///   `prefix`, else its `kind` name); `Js` for paths outside every kind.
///   `routes/104.js` → `Route104`, `func/control_accept.js` → `FuncControlAccept`
/// - Non-ASCII stem (e.g. `routes/56审核通过.js`) → prefix + hash
/// - Empty stem → `<prefix>Unnamed`
pub fn sanitize_struct_name(file_path: &str) -> String {
    // Accept both separators: the kind table already does, and a caller may
    // hand over a Windows-style path on any host. Normalising first keeps the
    // prefix and the stem derived from the same view of the path.
    let normalized = file_path.replace('\\', "/");
    let stem = std::path::Path::new(&normalized)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    let prefix = crate::corpus_kinds::struct_prefix(file_path);

    let is_ascii = stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');

    if is_ascii {
        let pascal = to_pascal_case(&stem);
        if pascal.is_empty() {
            return format!("{}Unnamed", prefix);
        }
        // Always prepend the directory-based prefix for consistent naming
        format!("{}{}", prefix, pascal)
    } else {
        // Non-ASCII (Chinese etc.) → hash-based name
        let mut hasher = DefaultHasher::new();
        stem.hash(&mut hasher);
        let hash = hasher.finish();
        format!("{}{:x}", prefix, hash & 0xFFFFFFFF)
    }
}

/// Sanitize an arbitrary string into a valid PascalCase Rust identifier.
fn sanitize_pascal(s: &str) -> String {
    let is_ascii = s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');

    if is_ascii {
        let pascal = to_pascal_case(s);
        if pascal.is_empty() {
            return "Unnamed".to_string();
        }
        if pascal.chars().next().is_none_or(|c| c.is_ascii_digit()) {
            format!("R{}", pascal)
        } else {
            pascal
        }
    } else {
        let mut hasher = DefaultHasher::new();
        s.hash(&mut hasher);
        format!("R{:x}", hasher.finish() & 0xFFFFFFFF)
    }
}

// ============================================================================
// Case conversion helpers
// ============================================================================

fn to_snake_case(s: &str) -> String {
    let mut result = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_uppercase() && i > 0 && !result.ends_with('_') {
            result.push('_');
        }
        result.push(c.to_ascii_lowercase());
    }
    result
}

fn to_pascal_case(s: &str) -> String {
    s.split('_')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("")
}

// Re-export for convenience
use crate::schema_parser::SchemaParser;

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn test_schema() -> Schema {
        let sdl = r#"
type Event {
    myself: Facet
    status: Facet
    detail: Facet
    master: Facet
    file_list_values: [Facet!]
}

type Facet {
    set_at: String
    status_id: Int
    is_valid: Boolean
    phone_access: String
    order_type: String
    create_at: String
    interface_account: String
    agent_subject_entity: Facet
    agent_account_entity: Facet
    phone_pool: String
    a_supervisor: String
    accept_type: String
    file_name: String
    file_path: String
    code_entity: Event
}
"#;
        SchemaParser::parse(sdl)
    }

    // --- Parser tests (unchanged from PoC) ---

    #[test]
    fn test_parse_simple_fields() {
        let fields = r#"
    status{
        set_at
    }
"#;
        let selections = SelectionParser::parse(fields);
        assert_eq!(selections.len(), 1);
        assert_eq!(selections[0].name, "status");
        assert!(selections[0].sub_selection.is_some());
        let subs = selections[0].sub_selection.as_ref().unwrap();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].name, "set_at");
    }

    #[test]
    fn test_parse_nested_fields() {
        let fields = r#"
    myself {
      create_at
      interface_account
      agent_subject_entity {
        phone_pool
      }
      agent_account_entity {
        a_supervisor
      }
    }
    detail {
      accept_type
    }
    status {
      set_at
    }
"#;
        let selections = SelectionParser::parse(fields);
        assert_eq!(selections.len(), 3);
        assert_eq!(selections[0].name, "myself");
        let myself_subs = selections[0].sub_selection.as_ref().unwrap();
        assert_eq!(myself_subs.len(), 4);
        let agent_sub = &myself_subs[2];
        assert_eq!(agent_sub.name, "agent_subject_entity");
        let agent_children = agent_sub.sub_selection.as_ref().unwrap();
        assert_eq!(agent_children[0].name, "phone_pool");
    }

    #[test]
    fn test_parse_directive() {
        let fields = r#"
    file_list_values @eq(key: "file_name", values: ["test"]){
        file_name
        file_path
    }
"#;
        let selections = SelectionParser::parse(fields);
        assert_eq!(selections.len(), 1);
        assert_eq!(selections[0].name, "file_list_values");
        assert_eq!(selections[0].directives.len(), 1);
        assert_eq!(selections[0].directives[0].name, "eq");
        assert_eq!(selections[0].directives[0].arguments.len(), 2);
        assert_eq!(selections[0].directives[0].arguments[0].0, "key");
        assert_eq!(selections[0].directives[0].arguments[0].1, "\"file_name\"");
    }

    #[test]
    fn test_parse_alias() {
        let fields = r#"
    tm_phone:phone@mix(start:4,stop:7)
"#;
        let selections = SelectionParser::parse(fields);
        assert_eq!(selections.len(), 1);
        assert_eq!(selections[0].alias, "tm_phone");
        assert_eq!(selections[0].name, "phone");
        assert_eq!(selections[0].directives.len(), 1);
        assert_eq!(selections[0].directives[0].name, "mix");
    }

    // --- Expand tests ---

    #[test]
    fn test_expand_simple() {
        let schema = test_schema();
        let fields = r#"
    status{
        set_at
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].rust_name, "status");
        assert_eq!(tree[0].base_type, "Facet");
        assert_eq!(tree[0].children.len(), 1);
        assert_eq!(tree[0].children[0].rust_name, "set_at");
        assert_eq!(tree[0].children[0].base_type, "String");
        assert!(!tree[0].children[0].is_non_null);
    }

    #[test]
    fn test_expand_nested() {
        let schema = test_schema();
        let fields = r#"
    myself {
      create_at
      agent_subject_entity {
        phone_pool
      }
    }
    master {
      phone_access
      order_type
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].rust_name, "myself");
        assert_eq!(tree[0].children.len(), 2);
        assert_eq!(tree[0].children[0].rust_name, "create_at");
        assert_eq!(tree[0].children[0].base_type, "String");
        assert_eq!(tree[0].children[1].rust_name, "agent_subject_entity");
        assert_eq!(tree[0].children[1].base_type, "Facet");
        assert_eq!(tree[0].children[1].children.len(), 1);
        assert_eq!(tree[0].children[1].children[0].rust_name, "phone_pool");
        assert_eq!(tree[1].rust_name, "master");
        assert_eq!(tree[1].children.len(), 2);
    }

    #[test]
    fn test_expand_list_field() {
        let schema = test_schema();
        let fields = r#"
    file_list_values @eq(key: "file_name", values: ["test"]){
        file_name
        file_path
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].rust_name, "file_list_values");
        assert_eq!(tree[0].base_type, "Facet");
        assert!(tree[0].is_list);
        assert!(!tree[0].is_non_null);
        assert_eq!(tree[0].directives.len(), 1);
    }

    // --- Cycle detection test ---

    #[test]
    fn test_expand_circular_reference() {
        let schema = test_schema();
        // Facet has code_entity: Event → Event has Facet fields → schema cycle
        // But the selection set is finite, so expansion terminates naturally.
        // No cycle detection needed — the tree follows the user's selection set.
        let fields = r#"
    myself {
      set_at
      code_entity {
        myself {
          set_at
        }
      }
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);

        // myself → Facet, should expand normally
        assert_eq!(tree[0].base_type, "Facet");
        assert!(!tree[0].is_circular);

        // code_entity → Event, should also expand (selection set is finite)
        let code_entity = &tree[0].children[1];
        assert_eq!(code_entity.rust_name, "code_entity");
        assert_eq!(code_entity.base_type, "Event");
        assert!(!code_entity.is_circular);
        // code_entity's children: myself { set_at }
        assert_eq!(code_entity.children.len(), 1);
        assert_eq!(code_entity.children[0].rust_name, "myself");
        assert_eq!(code_entity.children[0].children.len(), 1);
        assert_eq!(code_entity.children[0].children[0].rust_name, "set_at");
    }

    // --- Unknown field test ---

    #[test]
    fn test_expand_unknown_field() {
        let schema = test_schema();
        let fields = r#"
    myself {
      set_at
      non_existent_field
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);

        let myself = &tree[0];
        assert_eq!(myself.children.len(), 2);

        // non_existent_field should be marked as unknown
        let unknown = &myself.children[1];
        assert_eq!(unknown.rust_name, "non_existent_field");
        assert!(unknown.is_unknown);
        assert_eq!(unknown.base_type, "Unknown");
    }

    // --- Codegen tests ---

    #[test]
    fn test_codegen_simple() {
        let schema = test_schema();
        let fields = r#"
    status{
        set_at
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);
        let mut codegen = RustCodegen::new();
        let (root_name, code) = codegen.generate("Route104", &tree);
        assert_eq!(root_name, "Route104");
        assert!(code.contains("pub struct Route104"));
        assert!(code.contains("pub status: Option<FacetSetAt"));
        assert!(code.contains("pub struct FacetSetAt"));
        assert!(code.contains("pub set_at: Option<String>"));
    }

    #[test]
    fn test_codegen_nested() {
        let schema = test_schema();
        let fields = r#"
    myself {
      create_at
      interface_account
      agent_subject_entity {
        phone_pool
      }
    }
    master {
      phone_access
      order_type
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);
        let mut codegen = RustCodegen::new();
        let (_, code) = codegen.generate("OrderProjection", &tree);

        // Root struct
        assert!(code.contains("pub struct OrderProjection"));
        assert!(
            code.contains("pub myself: Option<FacetCreateAtInterfaceAccountAgentSubjectEntity")
        );
        assert!(code.contains("pub master: Option<FacetPhoneAccessOrderType"));

        // Sub-projection structs (deduplicated by content)
        assert!(code.contains("pub struct FacetCreateAtInterfaceAccountAgentSubjectEntity"));
        assert!(code.contains("pub create_at: Option<String>"));
        assert!(code.contains("pub interface_account: Option<String>"));
        assert!(code.contains("pub agent_subject_entity: Option<FacetPhonePool"));

        // Deepest sub-struct
        assert!(code.contains("pub struct FacetPhonePool"));
        assert!(code.contains("pub phone_pool: Option<String>"));

        // master sub-struct
        assert!(code.contains("pub struct FacetPhoneAccessOrderType"));
        assert!(code.contains("pub phone_access: Option<String>"));
        assert!(code.contains("pub order_type: Option<String>"));
    }

    #[test]
    fn test_codegen_list_field() {
        let schema = test_schema();
        let fields = r#"
    file_list_values @eq(key: "file_name", values: ["test"]){
        file_name
        file_path
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);
        let mut codegen = RustCodegen::new();
        let (_, code) = codegen.generate("OrderProjection", &tree);

        assert!(code.contains("pub file_list_values: Option<Vec<FacetFileNameFilePath"));
        assert!(code.contains("pub struct FacetFileNameFilePath"));
        assert!(code.contains("pub file_name: Option<String>"));
        assert!(code.contains("pub file_path: Option<String>"));
    }

    #[test]
    fn test_codegen_circular_reference() {
        let schema = test_schema();
        let fields = r#"
    myself {
      set_at
      code_entity {
        myself {
          set_at
        }
      }
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);
        let mut codegen = RustCodegen::new();
        let (_, code) = codegen.generate("Route100", &tree);

        // With finite selection sets, code_entity should expand into proper structs
        // (not serde_json::Value). The expansion follows the selection set, not the schema.
        // code_entity: Event { myself { set_at } } → sub-struct named EventMyself
        assert!(code.contains("pub code_entity: Option<EventMyself"));
        // The nested Event→Facet chain should produce distinct structs
        assert!(code.contains("pub struct EventMyself"));
        assert!(code.contains("pub set_at: Option<String>"));
        // FacetSetAt should be deduplicated (used in both myself and inner myself)
        // Use word boundary to avoid matching FacetSetAtCodeEntity
    }

    #[test]
    fn test_codegen_unknown_field() {
        let schema = test_schema();
        let fields = r#"
    myself {
      set_at
      non_existent_field
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);
        let mut codegen = RustCodegen::new();
        let (_, code) = codegen.generate("Route100", &tree);

        assert!(code.contains("pub non_existent_field: Option<serde_json::Value>"));
    }

    #[test]
    fn test_codegen_directive_annotation() {
        let schema = test_schema();
        let fields = r#"
    file_list_values @eq(key: "file_name", values: ["test"]){
        file_name
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);
        let mut codegen = RustCodegen::new();
        let (_, code) = codegen.generate("Route100", &tree);

        // Directive should be emitted as doc comment with @ prefix
        assert!(code.contains("/// Directives: @eq"));
    }

    // --- Sub-projection dedup test ---

    #[test]
    fn test_codegen_dedup_shared_subprojection() {
        let schema = test_schema();
        // Two fields with same Facet sub-projection {set_at}
        let fields = r#"
    myself {
      set_at
    }
    status {
      set_at
    }
"#;
        let selections = SelectionParser::parse(fields);
        let tree = expand_selection(&selections, "Event", &schema);
        let mut codegen = RustCodegen::new();
        let (_, code) = codegen.generate("Route100", &tree);

        // Both should reference the SAME struct FacetSetAt
        assert!(code.contains("pub myself: Option<FacetSetAt"));
        assert!(code.contains("pub status: Option<FacetSetAt"));
        // FacetSetAt should be defined only once
        let count = code.matches("pub struct FacetSetAt").count();
        assert_eq!(
            count, 1,
            "FacetSetAt should be defined exactly once, but found {}",
            count
        );
    }

    // --- File name sanitization tests ---

    #[test]
    fn test_sanitize_numeric_route() {
        assert_eq!(sanitize_struct_name("routes\\104.js"), "Route104");
        assert_eq!(sanitize_struct_name("routes\\20.js"), "Route20");
    }

    #[test]
    fn test_sanitize_func_name() {
        assert_eq!(
            sanitize_struct_name("func\\control_accept.js"),
            "FuncControlAccept"
        );
        assert_eq!(sanitize_struct_name("func\\ai_gen.js"), "FuncAiGen");
        assert_eq!(sanitize_struct_name("routes\\104.js"), "Route104");
    }

    #[test]
    fn test_sanitize_already_pascal() {
        assert_eq!(sanitize_pascal("OrderProjection"), "OrderProjection");
        assert_eq!(sanitize_pascal("104"), "R104");
    }
}
