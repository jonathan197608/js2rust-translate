use crate::projection::ProjectionNode;
use crate::rust_translator::env::{RouteCtx, Scope, VarKind};
use crate::rust_translator::jsvalue::{JsType, JsValue};
use oxc::allocator::Allocator;
use oxc::ast::ast::Statement;
use oxc::parser::Parser;
use oxc::span::SourceType;

/// Minimal GraphQL schema: `order` is an `Event` projection whose card
/// slots (`slave1`, `detail`) are `Facet`s with a couple of string leaves.
const SDL: &str = r#"
type Event {
    slave1: Facet
    detail: Facet
}
type Facet {
    warehouse_serial_num: String
    accept_type: String
}
"#;

/// A projection-tree node (schema-known, non-list, nullable).
fn pnode(rust: &str, gql: &str, base: &str, children: Vec<ProjectionNode>) -> ProjectionNode {
    ProjectionNode {
        rust_name: rust.to_string(),
        graphql_name: gql.to_string(),
        base_type: base.to_string(),
        is_list: false,
        is_non_null: false,
        directives: Vec::new(),
        children,
        is_circular: false,
        is_unknown: false,
    }
}

/// Leaf node helper (a scalar field).
fn leaf(rust: &str, base: &str) -> ProjectionNode {
    pnode(rust, rust, base, Vec::new())
}

/// Translate `src`'s single expression statement against the given
/// projection tree, with `order` bound as the route projection.
fn translate_with_projection<'a>(
    src: &'a str,
    schema: &'a crate::schema_parser::Schema,
    tree: Vec<ProjectionNode>,
    locals: &[(&str, VarKind)],
) -> Result<JsValue, String> {
    let allocator = Allocator::default();
    let stype = SourceType::from_path("probe.js").unwrap_or_default();
    let ret = Parser::new(&allocator, src, stype).parse();
    assert!(ret.diagnostics.is_empty(), "{:?}", ret.diagnostics);
    let stmt: &Statement = ret.program.body.first().expect("one statement");
    let Statement::ExpressionStatement(es) = stmt else {
        panic!("expected an expression statement");
    };

    let mut ctx = RouteCtx::new("routes/probe.js", src, Some("OrderProj"));
    ctx.schema = Some(schema);
    ctx.projection_tree = Some(tree);

    let mut scope = Scope::new();
    scope.declare(
        "order",
        VarKind::Projection {
            struct_name: "OrderProj".to_string(),
        },
    );
    for (n, k) in locals {
        scope.declare(n, k.clone());
    }

    // Via the L2 boundary entry: `order?.[k]` is rejected at L1
    // (`chain_computed_dynamic`, the L2-3 gate) and only reaches the
    // projection match on the L2 retry — same path a real route takes.
    crate::rust_translator::defer::resolve_expr_owned(&es.expression, &ctx, &scope)
        .map_err(|e| e.to_string())
}

#[test]
fn dynamic_key_leaf_lowered_to_typed_match() {
    // `order[slot]?.warehouse_serial_num` (94.js shape). `slot` selects
    // one card slot; only `slave1` carries the field, so `detail` must
    // NOT produce an arm — it stays `_ => None`, exactly like JS
    // `undefined` for a slot the route never queried.
    let schema = crate::schema_parser::SchemaParser::parse(SDL);
    let tree = vec![
        pnode(
            "slave1",
            "slave1",
            "Facet",
            vec![leaf("warehouse_serial_num", "String")],
        ),
        pnode(
            "detail",
            "detail",
            "Facet",
            vec![leaf("accept_type", "String")],
        ),
    ];
    let v = translate_with_projection(
        "order[slot]?.warehouse_serial_num",
        &schema,
        tree,
        &[("slot", VarKind::Str)],
    )
    .expect("a dynamic key whose candidates carry the leaf lowers to a match");

    // Leaf type comes from the schema (String), not from serializing the
    // projection — this is the whole point of the match over chain_via_json.
    assert_eq!(v.ty, JsType::OptStr, "{}", v.code);
    assert!(
        v.code.starts_with("(match AsRef::<str>::as_ref(&("),
        "{}",
        v.code
    );
    assert!(v.code.contains(" \"slave1\" => "), "{}", v.code);
    assert!(v.code.contains("warehouse_serial_num"), "{}", v.code);
    assert!(v.code.contains("_ => None"), "{}", v.code);
    // `detail` has no warehouse_serial_num -> no arm for it.
    assert!(!v.code.contains("\"detail\" =>"), "{}", v.code);
    // No whole-projection serialization.
    assert!(!v.code.contains("serde_json::to_value"), "{}", v.code);
}

#[test]
fn bare_dynamic_key_falls_back_to_the_json_walk() {
    // `order?.[business_number]` (32删除副卡 shape) — a single KeyDyn
    // whose arms are projection STRUCTS. A struct arm records its source
    // chain (`proj_chain`), which a `match` cannot carry, so this stays
    // on the JSON walk (Option<Value>), whose is_some truthiness matches
    // JS `undefined` for an unqueried slot.
    let schema = crate::schema_parser::SchemaParser::parse(SDL);
    let tree = vec![pnode(
        "slave1",
        "slave1",
        "Facet",
        vec![leaf("warehouse_serial_num", "String")],
    )];
    let v = translate_with_projection(
        "order?.[business_number]",
        &schema,
        tree,
        &[("business_number", VarKind::OptStr)],
    )
    .expect("a bare dynamic key still translates (via the JSON walk)");

    assert_eq!(v.ty, JsType::OptJson, "{}", v.code);
    assert!(v.code.contains("serde_json::to_value"), "{}", v.code);
    assert!(!v.code.starts_with("(match "), "{}", v.code);
}

#[test]
fn dynamic_key_with_no_matching_candidate_uses_the_json_walk() {
    // No candidate carries the rest of the chain -> the match builder
    // rejects, and the caller keeps its JSON-walk fallback (never a hard
    // error, never a match with zero arms).
    let schema = crate::schema_parser::SchemaParser::parse(SDL);
    let tree = vec![pnode(
        "detail",
        "detail",
        "Facet",
        vec![leaf("accept_type", "String")],
    )];
    let v = translate_with_projection(
        "order[slot]?.warehouse_serial_num",
        &schema,
        tree,
        &[("slot", VarKind::Str)],
    )
    .expect("an unresolved dynamic key still translates via the JSON walk");

    assert_eq!(v.ty, JsType::OptJson, "{}", v.code);
    assert!(v.code.contains("serde_json::to_value"), "{}", v.code);
    assert!(!v.code.starts_with("(match "), "{}", v.code);
}

#[test]
fn option_equality_with_null_asks_for_absence() {
    // routes/79.js `rawAmount == null`: the Option is absent exactly when JS
    // sees null/undefined. Before the null_compare split this emitted
    // is_some(), so a PRESENT amount took the null branch.
    let schema = crate::schema_parser::SchemaParser::parse(SDL);
    let v = translate_with_projection(
        "maybe == null",
        &schema,
        Vec::new(),
        &[("maybe", VarKind::OptStr)],
    )
    .expect("an Option compared against null translates");
    assert!(v.code.contains("maybe.is_none()"), "{}", v.code);
    assert!(!v.code.contains("is_some()"), "{}", v.code);

    // The literal may sit on either side (`null == x`).
    let v = translate_with_projection(
        "null == maybe",
        &schema,
        Vec::new(),
        &[("maybe", VarKind::OptStr)],
    )
    .expect("a mirrored null compare translates");
    assert!(v.code.contains("maybe.is_none()"), "{}", v.code);
}

#[test]
fn option_inequality_with_null_asks_for_presence() {
    let schema = crate::schema_parser::SchemaParser::parse(SDL);
    let v = translate_with_projection(
        "maybe != null",
        &schema,
        Vec::new(),
        &[("maybe", VarKind::OptStr)],
    )
    .expect("an Option compared against null translates");
    assert!(v.code.contains("maybe.is_some()"), "{}", v.code);
    assert!(!v.code.contains("is_none()"), "{}", v.code);
}
