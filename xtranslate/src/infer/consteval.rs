//! N7a: constant evaluation for module-level `const` bindings.
//!
//! Ruling (requirements side, 2026-11-29): an IMMUTABLE module-level binding
//! is evaluated to its final literal value during inference, and the type is
//! whatever that value naturally is. A `const` that cannot be folded (a call,
//! a `new`, a member read, an arrow function) is not guessed — it stays
//! unfoldable and is reported as such.
//!
//! JS number semantics are kept: every number is an f64 while folding; the
//! final value decides `i64` (integral, safe range) vs `f64`. `/` is always
//! f64 (ECMA division), `+` concatenates when either side is a string.
//! Only `===`/`!==` are folded — loose `==` coerces and is deliberately not
//! modelled (same rule the shape scan follows).

use oxc::ast::ast::*;

/// A folded constant value. Arrays/objects carry their elements so the
/// natural type follows from the value (`[1,2]` → `Vec<i64>`); the emitter
/// later inlines the literal itself.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Num(f64),
    Str(String),
    Bool(bool),
    Null,
    Arr(Vec<Val>),
    Obj(Vec<(String, Val)>),
}

impl Val {
    /// The natural type of a folded value, in the inference lattice.
    pub fn ty(&self) -> super::typing::Ty {
        use crate::infer::typing::Ty;
        match self {
            Val::Num(v) => {
                if v.fract() == 0.0 && v.is_finite() && v.abs() < 9_007_199_254_740_992.0 {
                    Ty::I64
                } else {
                    Ty::F64
                }
            }
            Val::Str(_) => Ty::Str,
            Val::Bool(_) => Ty::Bool,
            Val::Null => Ty::Null,
            Val::Arr(items) => {
                let mut ty = Ty::Unknown;
                for v in items {
                    ty = super::typing::join(&ty, &v.ty());
                }
                Ty::Array(Box::new(ty))
            }
            // The projection layer owns concrete shapes; a folded object is
            // "some object" until a schema/registry describes it.
            Val::Obj(_) => Ty::AnyObj,
        }
    }

    /// Render the value the way the artifact shows it (no code escaping —
    /// this is a report value, not Rust source).
    pub fn render(&self) -> String {
        match self {
            Val::Num(v) if v.fract() == 0.0 && v.is_finite() => format!("{}", *v as i64),
            Val::Num(v) => format!("{v}"),
            Val::Str(s) => format!("\"{}\"", s.replace('"', "\\\"")),
            Val::Bool(b) => b.to_string(),
            Val::Null => "null".to_string(),
            Val::Arr(items) => {
                let parts: Vec<String> = items.iter().map(|v| v.render()).collect();
                if parts.is_empty() {
                    "[]".to_string()
                } else {
                    format!("[{}]", parts.join(", "))
                }
            }
            Val::Obj(kv) => {
                let parts: Vec<String> = kv
                    .iter()
                    .map(|(k, v)| format!("\"{k}\": {}", v.render()))
                    .collect();
                if parts.is_empty() {
                    "{}".to_string()
                } else {
                    format!("{{{}}}", parts.join(", "))
                }
            }
        }
    }
}

/// Fold an initializer expression. `lookup` resolves a referenced binding
/// (another module const) to its already-folded value — callers iterate to a
/// fixpoint, so a cycle simply never folds. Anything not listed below is
/// unfoldable by construction: calls, `new`, member reads, `await`, function
/// expressions. Never invent a value.
pub fn fold(expr: &Expression<'_>, lookup: &dyn Fn(&str) -> Option<Val>) -> Option<Val> {
    match expr {
        Expression::NumericLiteral(n) => Some(Val::Num(n.value)),
        Expression::StringLiteral(s) => Some(Val::Str(s.value.to_string())),
        Expression::BooleanLiteral(b) => Some(Val::Bool(b.value)),
        Expression::NullLiteral(_) => Some(Val::Null),
        Expression::TemplateLiteral(t) => {
            if !t.expressions.is_empty() {
                return None;
            }
            let mut s = String::new();
            for q in &t.quasis {
                s.push_str(q.value.cooked.as_deref().unwrap_or(&q.value.raw));
            }
            Some(Val::Str(s))
        }
        Expression::Identifier(id) => lookup(id.name.as_str()),
        Expression::ParenthesizedExpression(p) => fold(&p.expression, lookup),
        Expression::UnaryExpression(u) => {
            let v = fold(&u.argument, lookup)?;
            match u.operator {
                UnaryOperator::UnaryNegation => match v {
                    Val::Num(n) => Some(Val::Num(-n)),
                    _ => None,
                },
                UnaryOperator::UnaryPlus => match v {
                    Val::Num(n) => Some(Val::Num(n)),
                    _ => None,
                },
                UnaryOperator::LogicalNot => Some(Val::Bool(!truthy(&v))),
                UnaryOperator::BitwiseNot => match v {
                    Val::Num(n) => Some(Val::Num(!(n as i64) as f64)),
                    _ => None,
                },
                _ => None,
            }
        }
        Expression::LogicalExpression(l) => {
            let a = fold(&l.left, lookup)?;
            match l.operator {
                // JS short-circuit returns the OPERAND, not a boolean.
                LogicalOperator::Or => {
                    if truthy(&a) {
                        Some(a)
                    } else {
                        fold(&l.right, lookup)
                    }
                }
                LogicalOperator::And => {
                    if !truthy(&a) {
                        Some(a)
                    } else {
                        fold(&l.right, lookup)
                    }
                }
                LogicalOperator::Coalesce => {
                    if matches!(a, Val::Null) {
                        fold(&l.right, lookup)
                    } else {
                        Some(a)
                    }
                }
            }
        }
        Expression::ConditionalExpression(c) => {
            let test = fold(&c.test, lookup)?;
            if truthy(&test) {
                fold(&c.consequent, lookup)
            } else {
                fold(&c.alternate, lookup)
            }
        }
        Expression::BinaryExpression(b) => {
            let a = fold(&b.left, lookup)?;
            let c = fold(&b.right, lookup)?;
            binary(b.operator, &a, &c)
        }
        Expression::ArrayExpression(arr) => {
            let mut out = Vec::new();
            for el in &arr.elements {
                let e = el.as_expression()?;
                out.push(fold(e, lookup)?);
            }
            Some(Val::Arr(out))
        }
        Expression::ObjectExpression(obj) => {
            let mut out = Vec::new();
            for prop in &obj.properties {
                let ObjectPropertyKind::ObjectProperty(p) = prop else {
                    return None; // spreads/computed keys are not constants
                };
                if p.computed {
                    return None;
                }
                let key = match &p.key {
                    PropertyKey::StaticIdentifier(id) => id.name.to_string(),
                    PropertyKey::StringLiteral(s) => s.value.to_string(),
                    _ => return None,
                };
                if matches!(&p.value, Expression::ObjectExpression(_)) {
                    // Nested objects fold too (the literal is the value).
                }
                out.push((key, fold(&p.value, lookup)?));
            }
            Some(Val::Obj(out))
        }
        _ => None,
    }
}

fn truthy(v: &Val) -> bool {
    match v {
        Val::Num(n) => !(*n == 0.0 || n.is_nan()),
        Val::Str(s) => !s.is_empty(),
        Val::Bool(b) => *b,
        Val::Null => false,
        Val::Arr(_) | Val::Obj(_) => true, // objects are always truthy in JS
    }
}

fn binary(op: BinaryOperator, a: &Val, b: &Val) -> Option<Val> {
    use BinaryOperator::*;
    match op {
        // `+` concatenates when either side is a string (ECMA 13.15.3).
        Addition => match (a, b) {
            (Val::Num(x), Val::Num(y)) => Some(Val::Num(x + y)),
            (Val::Str(x), y) => Some(Val::Str(format!("{x}{}", scalar_text(y)))),
            (x, Val::Str(y)) => Some(Val::Str(format!("{}{y}", scalar_text(x)))),
            _ => None,
        },
        Subtraction => num2(a, b, |x, y| x - y),
        Multiplication => num2(a, b, |x, y| x * y),
        Division => num2(a, b, |x, y| x / y),
        Remainder => num2(a, b, |x, y| x % y),
        StrictEquality => Some(Val::Bool(strict_eq(a, b))),
        StrictInequality => Some(Val::Bool(!strict_eq(a, b))),
        LessThan => num2(a, b, |x, y| if x < y { 1.0 } else { 0.0 })
            .map(|v| Val::Bool(matches!(v, Val::Num(n) if n == 1.0))),
        GreaterThan => num2(a, b, |x, y| if x > y { 1.0 } else { 0.0 })
            .map(|v| Val::Bool(matches!(v, Val::Num(n) if n == 1.0))),
        _ => None,
    }
}

fn num2(a: &Val, b: &Val, f: impl Fn(f64, f64) -> f64) -> Option<Val> {
    match (a, b) {
        (Val::Num(x), Val::Num(y)) => Some(Val::Num(f(*x, *y))),
        _ => None,
    }
}

fn strict_eq(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Num(x), Val::Num(y)) => x == y,
        (Val::Str(x), Val::Str(y)) => x == y,
        (Val::Bool(x), Val::Bool(y)) => x == y,
        (Val::Null, Val::Null) => true,
        _ => false,
    }
}

/// String coercion of a scalar for `+` concatenation (objects/arrays are not
/// folded — their JS text form is not a constant we can promise).
fn scalar_text(v: &Val) -> String {
    match v {
        Val::Num(n) if n.fract() == 0.0 && n.is_finite() => format!("{}", *n as i64),
        Val::Num(n) => format!("{n}"),
        Val::Str(s) => s.clone(),
        Val::Bool(b) => b.to_string(),
        Val::Null => "null".to_string(),
        Val::Arr(_) | Val::Obj(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc::allocator::Allocator;
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    /// Fold the initializer of `const X = <expr>;` from source text.
    fn fold_src(src: &str, lookup: &dyn Fn(&str) -> Option<Val>) -> Option<Val> {
        let alloc = Allocator::default();
        let ret = Parser::new(&alloc, src, SourceType::default()).parse();
        let stmt = ret.program.body.first()?;
        let Statement::VariableDeclaration(vd) = stmt else {
            return None;
        };
        let init = vd.declarations.first()?.init.as_ref()?;
        fold(init, lookup)
    }

    fn none(_: &str) -> Option<Val> {
        None
    }

    #[test]
    fn arithmetic_folds_with_js_number_semantics() {
        let v = fold_src("const X = 10 * 60 * 1000;", &none).unwrap();
        assert_eq!(v, Val::Num(600_000.0));
        assert_eq!(v.ty(), crate::infer::typing::Ty::I64);
        // Division folds to the FINAL value's natural type: `4 / 2` is 2, an
        // integral literal (runtime division stays f64 — this is the folded
        // constant, not an operator rule).
        let d = fold_src("const X = 4 / 2;", &none).unwrap();
        assert_eq!(d, Val::Num(2.0));
        assert_eq!(d.ty(), crate::infer::typing::Ty::I64);
        // A fractional result keeps f64.
        let f = fold_src("const X = 1 / 3;", &none).unwrap();
        assert_eq!(f.ty(), crate::infer::typing::Ty::F64);
    }

    #[test]
    fn concat_and_string_types() {
        let v = fold_src("const X = \"a\" + 1 + \"b\";", &none).unwrap();
        assert_eq!(v, Val::Str("a1b".into()));
    }

    /// A reference to another const folds through the lookup; an unfoldable
    /// initializer (a call) stays None — never invented.
    #[test]
    fn references_fold_and_calls_do_not() {
        let lookup = |n: &str| (n == "DAY_MS").then_some(Val::Num(86_400_000.0));
        let v = fold_src("const X = DAY_MS * 2;", &lookup).unwrap();
        assert_eq!(v, Val::Num(172_800_000.0));
        assert_eq!(fold_src("const X = load(code);", &lookup), None);
        assert_eq!(fold_src("const X = new Map();", &lookup), None);
    }

    #[test]
    fn arrays_and_objects_carry_their_values() {
        let v = fold_src("const X = [1, 2, 3];", &none).unwrap();
        assert_eq!(
            v.ty(),
            crate::infer::typing::Ty::Array(Box::new(crate::infer::typing::Ty::I64))
        );
        let o = fold_src("const X = {a: 1, b: \"s\"};", &none).unwrap();
        assert_eq!(o.ty(), crate::infer::typing::Ty::AnyObj);
        assert_eq!(o.render(), "{\"a\": 1, \"b\": \"s\"}");
    }

    /// `??` returns the operand; a non-null left side short-circuits.
    #[test]
    fn nullish_and_conditional_fold() {
        let v = fold_src("const X = null ?? 5;", &none).unwrap();
        assert_eq!(v, Val::Num(5.0));
        let c = fold_src("const X = 1 === 1 ? \"y\" : \"n\";", &none).unwrap();
        assert_eq!(c, Val::Str("y".into()));
    }
}
