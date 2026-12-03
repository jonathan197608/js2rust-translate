use std::collections::HashMap;

/// A single field in a GraphQL type definition.
#[derive(Debug, Clone)]
pub struct SchemaField {
    /// Field name (e.g. "myself", "status", "set_at")
    pub name: String,
    /// GraphQL type without modifiers (e.g. "String", "Facet", "Int", "Boolean")
    pub base_type: String,
    /// True if the field is a list ([...] — including [Facet!] etc.)
    pub is_list: bool,
    /// True if the field (or list element) is non-null (!)
    pub is_non_null: bool,
}

/// A GraphQL type definition (object type).
#[derive(Debug, Clone)]
pub struct SchemaType {
    /// Type name (e.g. "Event", "Facet", "AddressLabel")
    pub name: String,
    /// Ordered list of fields
    pub fields: Vec<SchemaField>,
    /// Quick lookup: field name -> index in `fields`
    pub field_map: HashMap<String, usize>,
}

/// Parsed GraphQL schema — collection of all type definitions.
#[derive(Debug, Clone)]
pub struct Schema {
    pub types: HashMap<String, SchemaType>,
}

/// Parser for GraphQL SDL schema files.
pub struct SchemaParser;

impl SchemaParser {
    /// Parse a GraphQL SDL string into a Schema.
    ///
    /// Handles:
    /// - `type Name { field: Type, field2: [Type!]!, ... }`
    /// - scalar definitions (skipped — not needed for field lookup)
    /// - directives (skipped)
    /// - schema { query: ... mutation: ... } blocks (skipped)
    pub fn parse(content: &str) -> Schema {
        let mut types = HashMap::new();
        let lines: Vec<&str> = content.lines().collect();
        let mut i = 0;

        while i < lines.len() {
            let line = lines[i].trim();

            // Match "type TypeName {"
            if let Some(type_name) = Self::parse_type_header(line) {
                let mut fields = Vec::new();
                let mut field_map = HashMap::new();
                i += 1; // move past the header line

                // Read fields until closing brace
                while i < lines.len() {
                    let field_line = lines[i].trim();
                    if field_line == "}" {
                        i += 1;
                        break;
                    }
                    if field_line.is_empty() {
                        i += 1;
                        continue;
                    }
                    // Try to parse a field line: "field_name: GraphQLType"
                    if let Some(field) = Self::parse_field_line(field_line) {
                        let idx = fields.len();
                        field_map.insert(field.name.clone(), idx);
                        fields.push(field);
                    }
                    i += 1;
                }

                types.insert(
                    type_name.clone(),
                    SchemaType {
                        name: type_name,
                        fields,
                        field_map,
                    },
                );
            } else {
                i += 1;
            }
        }

        Schema { types }
    }

    /// Check if a line is a type definition header like "type Event {".
    /// Returns the type name if so.
    fn parse_type_header(line: &str) -> Option<String> {
        let line = line.trim();
        if line.starts_with("type ") && line.ends_with("{") {
            let middle = &line[5..line.len() - 1].trim();
            // "type Event {" → middle = "Event"
            Some(middle.to_string())
        } else {
            None
        }
    }

    /// Parse a field definition line like "field_name: String!" or "myself: Facet" or "values: [Facet!]".
    fn parse_field_line(line: &str) -> Option<SchemaField> {
        let line = line.trim();
        // Find the first colon that separates field name from type
        let colon_pos = line.find(':')?;
        let name = line[..colon_pos].trim().to_string();
        if name.is_empty() || name.starts_with('#') {
            return None;
        }
        let type_str = line[colon_pos + 1..].trim().to_string();

        // Parse the type string
        // Possible forms:
        //   String, String!, Int, Int!, Boolean, Boolean!
        //   [String], [String!], [String!]!, [Facet], [Facet!]
        //   Facet, Event
        let is_list = type_str.starts_with('[');
        // is_non_null means the field itself is non-null (trailing ! after any [] wrapper)
        // [Facet!] → element is non-null, but field is nullable → is_non_null=false
        // [Facet!]! → field is non-null → is_non_null=true
        // String! → is_non_null=true
        let is_non_null = if is_list {
            // For list types, check if there's a '!' after the closing ']'
            type_str.ends_with("]!")
        } else {
            type_str.ends_with('!')
        };

        // Strip list brackets and non-null marks to get base type.
        // GraphQL type names only contain [A-Za-z0-9_], so we can safely
        // filter out '[', ']', '!' and whitespace.
        // Handles all modifier combinations:
        //   String        → "String"
        //   String!       → "String"
        //   [Facet!]       → "Facet"
        //   [Facet!]!      → "Facet"
        //   [CompositeAttr!]! → "CompositeAttr"
        let base_type: String = type_str
            .chars()
            .filter(|c| *c != '[' && *c != ']' && *c != '!' && !c.is_whitespace())
            .collect();

        Some(SchemaField {
            name,
            base_type,
            is_list,
            is_non_null,
        })
    }

    /// Check if a type name is a known schema type.
    pub fn has_type(schema: &Schema, name: &str) -> bool {
        schema.types.contains_key(name)
    }

    /// Look up a field in a type, returns None if type or field not found.
    pub fn lookup_field<'a>(
        schema: &'a Schema,
        type_name: &str,
        field_name: &str,
    ) -> Option<&'a SchemaField> {
        let ty = schema.types.get(type_name)?;
        let idx = ty.field_map.get(field_name)?;
        Some(&ty.fields[*idx])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_schema() {
        let sdl = r#"
type Event {
    myself: Facet
    status: Facet
    accept_complete_values: [Facet!]
}

type Facet {
    set_at: String
    phone_access: String
    amount: Int
    is_valid: Boolean
}
"#;
        let schema = SchemaParser::parse(sdl);
        assert!(schema.types.contains_key("Event"));
        assert!(schema.types.contains_key("Facet"));

        let event = &schema.types["Event"];
        assert_eq!(event.fields.len(), 3);
        assert_eq!(event.fields[0].name, "myself");
        assert_eq!(event.fields[0].base_type, "Facet");
        assert!(!event.fields[0].is_list);
        assert!(!event.fields[0].is_non_null);

        assert_eq!(event.fields[2].name, "accept_complete_values");
        assert!(event.fields[2].is_list);
        // [Facet!] — element is non-null, but field is nullable
        assert!(!event.fields[2].is_non_null);
    }

    #[test]
    fn test_parse_list_non_null_element_and_field() {
        // [CompositeAttr!]! — both element and field are non-null
        let sdl = r#"
type Event {
    attr_list: [CompositeAttr!]!
}
type CompositeAttr {
    attr_code: String
    attr_name: String
}
"#;
        let schema = SchemaParser::parse(sdl);
        let field = SchemaParser::lookup_field(&schema, "Event", "attr_list").unwrap();
        assert_eq!(field.base_type, "CompositeAttr");
        assert!(field.is_list);
        assert!(field.is_non_null);

        // Verify the base_type correctly resolves to CompositeAttr in schema
        assert!(schema.types.contains_key(&field.base_type));
        let ca = &schema.types[&field.base_type];
        assert_eq!(ca.fields.len(), 2);
        assert_eq!(ca.fields[0].name, "attr_code");
    }

    #[test]
    fn test_parse_real_schema_fragment() {
        let sdl = r#"
type AddressLabel {
    code: String!
    desc: String!
    name: String!
    value: Int!
}
"#;
        let schema = SchemaParser::parse(sdl);
        let ty = &schema.types["AddressLabel"];
        assert_eq!(ty.fields.len(), 4);
        assert!(ty.fields[0].is_non_null);
        assert_eq!(ty.fields[3].name, "value");
        assert_eq!(ty.fields[3].base_type, "Int");
        assert!(ty.fields[3].is_non_null);
    }

    #[test]
    fn test_lookup_field() {
        let sdl = r#"
type Event {
    myself: Facet
    status: Facet
}
"#;
        let schema = SchemaParser::parse(sdl);
        let field = SchemaParser::lookup_field(&schema, "Event", "myself");
        assert!(field.is_some());
        assert_eq!(field.unwrap().base_type, "Facet");

        let missing = SchemaParser::lookup_field(&schema, "Event", "nonexistent");
        assert!(missing.is_none());
    }
}
