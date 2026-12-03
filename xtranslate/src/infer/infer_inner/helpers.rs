//! Free helpers over the AST/types shared by the builder and the scanners:
//! projection-leaf unwrapping, callee naming, value-origin classification and
//! same-file callee resolution. Pure move out of `infer.rs` (Q1a-2a);
//! behaviour frozen.

use super::*;

/// The struct name behind a struct-typed projection leaf, unwrapping the
/// Option/Vec wrappers an element path or nullable chain adds. `None` for
/// scalar/array-of-scalar leaves — those carry no shape to align.
pub(super) fn proj_obj_name(t: &Ty) -> Option<&str> {
    match t {
        Ty::Obj(n) => Some(n),
        Ty::Opt(inner) | Ty::Array(inner) => proj_obj_name(inner),
        _ => None,
    }
}

/// The query text of an `await graphql(...)` / `await graphqlThrow(...)` /
/// `await gql(...)` / `await gql_complete(...)` initializer. Interpolations
/// become `${}` placeholders: their runtime value is unknown, so the schema
/// reader stops there.
pub(super) fn graphql_query_text(init: &Expression<'_>) -> Option<String> {
    let Expression::AwaitExpression(a) = init else {
        return None;
    };
    let Expression::CallExpression(c) = &a.argument else {
        return None;
    };
    let callee = callee_display(&c.callee);
    if !matches!(
        callee.as_str(),
        "graphql" | "graphqlThrow" | "gql" | "gql_complete"
    ) {
        return None;
    }
    match c.arguments.first()?.as_expression()? {
        Expression::TemplateLiteral(t) => {
            let mut s = String::new();
            for (i, q) in t.quasis.iter().enumerate() {
                if let Some(cooked) = q.value.cooked.as_deref() {
                    s.push_str(cooked);
                }
                if i + 1 < t.quasis.len() {
                    s.push_str("${}");
                }
            }
            Some(s)
        }
        Expression::StringLiteral(s) => Some(s.value.to_string()),
        _ => None,
    }
}

/// Display name of a callee expression (`graphql`, `Math.floor`, `<expr>`).
pub(super) fn callee_display(callee: &Expression<'_>) -> String {
    match callee {
        Expression::Identifier(id) => id.name.to_string(),
        Expression::StaticMemberExpression(m) => {
            if let Expression::Identifier(o) = &m.object {
                format!("{}.{}", o.name, m.property.name)
            } else {
                m.property.name.to_string()
            }
        }
        _ => "<expr>".into(),
    }
}

/// Where a value came from, at the granularity the JSDoc draft pipeline needs:
/// `await graphql(...)` responses take their type from the schema,
/// `await load(...)` from the caller's query, `new X()` from the class shape,
/// `literal:object` from its own fields.
pub(super) fn rhs_source(e: &Expression<'_>) -> String {
    match e {
        Expression::AwaitExpression(a) => match &a.argument {
            Expression::CallExpression(c) => format!("await:{}", callee_display(&c.callee)),
            _ => "await:expr".into(),
        },
        Expression::CallExpression(c) => format!("call:{}", callee_display(&c.callee)),
        Expression::NewExpression(n) => format!("new:{}", callee_display(&n.callee)),
        Expression::ObjectExpression(_) => "literal:object".into(),
        Expression::ArrayExpression(_) => "literal:array".into(),
        Expression::StringLiteral(_)
        | Expression::NumericLiteral(_)
        | Expression::BooleanLiteral(_)
        | Expression::NullLiteral(_)
        | Expression::TemplateLiteral(_) => "literal:scalar".into(),
        Expression::Identifier(_) => "ident".into(),
        Expression::ConditionalExpression(_) => "cond".into(),
        Expression::LogicalExpression(_) => "logical".into(),
        _ => "expr".into(),
    }
}

/// Resolve a callee to a corpus function's unique name, using the file's own
/// top-level fns first and then its import bindings.
pub(crate) fn resolve_callee_in(
    st: &SymbolTable,
    imports: &HashMap<String, (String, String)>,
    local_fns: &HashMap<String, String>,
    callee: &Expression<'_>,
) -> Option<String> {
    match callee {
        Expression::Identifier(id) => {
            let name = id.name.as_str();
            if let Some(u) = local_fns.get(name) {
                return Some(u.clone());
            }
            if let Some((module, imported)) = imports.get(name) {
                return st.fn_by(module, imported).map(|f| f.unique_name.clone());
            }
            None
        }
        Expression::StaticMemberExpression(m) => {
            // `SyncPub.diff(...)` — object must be an imported alias.
            let Expression::Identifier(obj) = &m.object else {
                return None;
            };
            let (module, _) = imports.get(obj.name.as_str())?;
            let prop = m.property.name.as_str();
            st.fn_by(module, prop).map(|f| f.unique_name.clone())
        }
        _ => None,
    }
}
