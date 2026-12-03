//! The **L2 relaxation tier** and the boundary resolution entry point.
//!
//! L1 is the ordinary static translation ([`super::expr::translate_expr`]).
//! When L1 rejects an expression that only failed because a *strongly typed*
//! inference ruled it out while the JSON dynamic path could have handled it,
//! L2 retries the very same translation with [`L2Flags::all`] set. The five
//! relaxation points read those flags — `translate_expr`'s main control flow
//! never does, so the blast radius is exactly those five `unsupported(...)`
//! sites and turning the flags off restores the old behaviour byte for byte.
//!
//! (The L3 Rhai expression tier was removed: the project translates to Rust
//! only, so an expression L1 and L2 both reject fails the file outright.)

use oxc::ast::ast::Expression;

use super::env::{RouteCtx, Scope};
use super::error::TranslateError;
use super::expr::translate_expr;
use super::jsvalue::JsValue;

/// Toggles for the five targeted relaxation points. All `false` = the L1
/// behaviour (the rollback switch); `all()` = the L2 retry.
///
/// The five points; L2-4 (`member_on_non_projection_local`) is NOT
/// implemented here: the arm it targets only ever sees roots that are *not*
/// `serde_json::Value`
/// (`Opaque` is documented as exactly that), so relaxing it would emit
/// `.get(..)` on non-`Value` Rust types. The one corpus sample is blocked by
/// a var-decl typing gap, not by the member arm — a P1.5 pre-scan, not a
/// flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct L2Flags {
    /// L2-1: object-literal value positions accept a less-typed `v.ty` and
    /// fall back to `serde_json::to_value(&(code))`.
    pub json_object_value: bool,
    /// L2-2 / L2-3: `obj[key]` (plain and inside a nested `ChainExpression`)
    /// accepts a runtime key of a JSON-ish type, normalized to a string.
    pub json_dynamic_key: bool,
    /// L2-5: `obj[a][b] = v` on a JSON-ish local root.
    pub json_assign_root: bool,
}

impl L2Flags {
    /// Every relaxation on — the L2 retry.
    pub fn all() -> Self {
        Self {
            json_object_value: true,
            json_dynamic_key: true,
            json_assign_root: true,
        }
    }

    /// Every relaxation off — L1 behaviour.
    pub fn none() -> Self {
        Self::default()
    }
}

/// Per-translation boundary configuration.
#[derive(Debug, Clone, Copy)]
pub struct DeferCtx {
    /// Allow the L1 → L2 retry in [`resolve_expr_owned`].
    pub l2_enabled: bool,
}

impl Default for DeferCtx {
    fn default() -> Self {
        // L2 is the P1 deliverable — on by default.
        Self { l2_enabled: true }
    }
}

/// Boundary entry point for a JS expression that becomes a Rust value.
///
/// L1 first; on failure — and only when `ctx.defer.l2_enabled` — turn every
/// [`L2Flags`] on and retry. The flags are restored either way, so the caller
/// sees the *L1* error when L2 cannot rescue the expression and every later
/// translation in the same fn runs at L1.
///
/// The scope is `&Scope` (not `&mut`): [`translate_expr`] itself cannot
/// declare, so an L2 retry has no scope side effects to roll back.
pub fn resolve_expr_owned(
    expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    let l1_err = match translate_expr(expr, ctx, scope) {
        Ok(v) => return Ok(v),
        Err(e) => e,
    };

    if ctx.defer.l2_enabled {
        let prev = ctx.l2.replace(L2Flags::all());
        let retried = translate_expr(expr, ctx, scope);
        ctx.l2.set(prev);
        if let Ok(v) = retried {
            return Ok(v);
        }
    }

    Err(l1_err)
}

/// Statement-scoped variant of [`resolve_expr_owned`]: the same L1 → L2
/// boundary, with the scope snapshot/restored around the retry (statement
/// translation CAN declare, so a failed first pass must leave no locals
/// behind).
pub fn resolve_stmt_owned<T>(
    ctx: &RouteCtx,
    scope: &mut Scope,
    f: impl Fn(&RouteCtx, &mut Scope) -> Result<T, TranslateError>,
) -> Result<T, TranslateError> {
    let snap = scope.clone();
    let l1_err = match f(ctx, scope) {
        Ok(v) => return Ok(v),
        Err(e) => e,
    };

    if ctx.defer.l2_enabled {
        *scope = snap.clone();
        let prev = ctx.l2.replace(L2Flags::all());
        let retried = f(ctx, scope);
        ctx.l2.set(prev);
        match retried {
            Ok(v) => return Ok(v),
            Err(_) => *scope = snap,
        }
    }

    Err(l1_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust_translator::env::VarKind;
    use crate::rust_translator::expr::translate_expr;
    use crate::rust_translator::jsvalue::JsType;
    use crate::rust_translator::stmt::translate_stmt;
    use oxc::allocator::Allocator;
    use oxc::ast::ast::Statement;
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    /// Translate `src`'s single top-level expression statement through
    /// `resolve_expr_owned`, with the given locals pre-declared.
    fn resolve_expr(
        src: &str,
        locals: &[(&str, VarKind)],
    ) -> (Result<(String, JsType), String>, L2Flags) {
        let allocator = Allocator::default();
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let ret = Parser::new(&allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "parse: {:?}", ret.diagnostics);
        let stmt: &Statement = ret.program.body.first().expect("one statement");
        let Statement::ExpressionStatement(es) = stmt else {
            panic!("expected an expression statement");
        };

        let ctx = RouteCtx::new("routes/probe.js", src, None);
        let mut scope = Scope::new();
        for (n, k) in locals {
            scope.declare(n, k.clone());
        }

        let out = resolve_expr_owned(&es.expression, &ctx, &scope)
            .map(|v| (v.code, v.ty.clone()))
            .map_err(|e| e.to_string());
        (out, ctx.l2.get())
    }

    /// The L1-only outcome for the same input (L2 switched off).
    fn l1_error(src: &str, locals: &[(&str, VarKind)]) -> String {
        let allocator = Allocator::default();
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let ret = Parser::new(&allocator, src, stype).parse();
        let stmt: &Statement = ret.program.body.first().expect("one statement");
        let Statement::ExpressionStatement(es) = stmt else {
            panic!("expected an expression statement");
        };
        let mut ctx = RouteCtx::new("routes/probe.js", src, None);
        ctx.defer.l2_enabled = false;
        let mut scope = Scope::new();
        for (n, k) in locals {
            scope.declare(n, k.clone());
        }
        translate_expr(&es.expression, &ctx, &scope)
            .expect_err("L1 must reject this shape")
            .to_string()
    }

    #[test]
    fn l2_2_computed_dynamic_key_is_relaxed() {
        // `mapping[status_id]` — the key reads back as Option<i64>.
        let src = "mapping[status_id]";
        let locals = [
            ("mapping", VarKind::JsonValue),
            ("status_id", VarKind::OptNum),
        ];
        let l1 = l1_error(src, &locals);
        assert!(l1.contains("computed_member_dynamic_key"), "{l1}");

        let (out, flags) = resolve_expr(src, &locals);
        let (code, ty) = out.expect("L2 must relax the optional-numeric key");
        assert_eq!(ty, JsType::Json);
        assert!(code.contains("status_id"), "{code}");
        assert_eq!(flags, L2Flags::none(), "flags must be restored");
    }

    /// G1 (2026-11-29): `Math.sin(optionalNumeric)` is FAIL-CLOSED. The old
    /// arm emitted `x.unwrap_or(0) as f64.sin()` — invalid Rust, and the two
    /// "obvious" repairs both lie (unwrap_or(0) turns JS NaN into 0.0;
    /// unwrapping hides an absent value). No corpus site passes an optional
    /// numeric, so the arm rejects instead of choosing a lie.
    #[test]
    fn math_trig_rejects_optional_numeric_argument() {
        let locals = [("status_id", VarKind::OptNum)];
        let (out, _flags) = resolve_expr("Math.sin(status_id)", &locals);
        let err = out.expect_err("OptNum argument must be rejected");
        assert!(err.contains("Math.sin"), "{err}");
        assert!(err.contains("OptNum"), "{err}");
        // The other trig arms share the branch.
        let (out, _flags) = resolve_expr("Math.asin(status_id)", &locals);
        assert!(out.is_err(), "asin must reject as well");
    }

    #[test]
    fn l2_3_chain_runtime_key_is_relaxed() {
        // `data?.file_map[file_name]` — the runtime key sits INSIDE the
        // optional chain (a different rejection site from L2-2).
        let src = "data?.file_map[file_name]";
        let locals = [("data", VarKind::JsonValue), ("file_name", VarKind::Str)];
        let l1 = l1_error(src, &locals);
        assert!(l1.contains("chain_computed_dynamic"), "{l1}");

        let (out, flags) = resolve_expr(src, &locals);
        let (code, ty) = out.expect("L2 must relax the chained runtime key");
        assert_eq!(ty, JsType::Json);
        assert!(code.contains(r#""file_map""#), "{code}");
        assert_eq!(flags, L2Flags::none(), "flags must be restored");
    }

    #[test]
    fn l2_1_object_value_accepts_json_shaped_value() {
        // `({k: list})` — a `Vec<serde_json::Value>` value in an object
        // literal. N19/G4 promoted `JsonVec` to an L1 shape (the corpus
        // needs it for `{号码类型: xs}`, routes/54.js), so the value now
        // serializes at L1 instead of waiting for the L2 relaxation; the
        // emitted lowering is the same borrow-serialize.
        let src = "({k: list})";
        let locals = [("list", VarKind::JsonVec)];

        let (out, _) = resolve_expr(src, &locals);
        let (code, ty) = out.expect("the JSON-shaped value must serialize");
        assert_eq!(ty, JsType::Json);
        // `sv` is the one-symbol borrow-serialize the relaxation lowers to.
        assert_eq!(code, r#"o([("k", sv(&(list)))])"#, "{code}");
    }

    #[test]
    fn nested_member_target_is_flattened() {
        // `signingParam.extraData[item.Key] = item.Value;` — a two-level
        // target whose root identifier IS a Value local. The bracket path is
        // emitted for every identifier-rooted JSON target, not only under the
        // L2 retry: `serde_json`'s `IndexMut` inserts missing keys, which is
        // exactly JS property assignment.
        let src = "signingParam.extraData[item.Key] = item.Value;";
        let locals = [
            ("signingParam", VarKind::JsonValue),
            ("item", VarKind::JsonValue),
        ];
        let allocator = Allocator::default();
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let ret = Parser::new(&allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "{:?}", ret.diagnostics);
        let stmt: &Statement = ret.program.body.first().expect("one statement");

        let mut scope = Scope::new();
        for (n, k) in &locals {
            scope.declare(n, k.clone());
        }

        // L1 already flattens it (same code the L2 retry would produce).
        let mut l1_ctx = RouteCtx::new("routes/probe.js", src, None);
        l1_ctx.defer.l2_enabled = false;
        let mut l1_scope = scope.clone();
        let l1_code = translate_stmt(stmt, &l1_ctx, &mut l1_scope, &None)
            .expect("L1 must flatten the nested target");
        assert!(
            l1_code.contains(r#"signing_param["extraData"][&(u(g(&(item), &[K("Key")]))"#),
            "{l1_code}"
        );
        assert_eq!(l1_ctx.l2.get(), L2Flags::none(), "flags must stay off");

        // L2 on -> the identical lowering, and the flags are restored after.
        let ctx = RouteCtx::new("routes/probe.js", src, None);
        let code =
            translate_stmt(stmt, &ctx, &mut scope, &None).expect("L2 must flatten the target");
        assert!(
            code.contains(r#"signing_param["extraData"][&(u(g(&(item), &[K("Key")]))"#),
            "{code}"
        );
        assert_eq!(code, l1_code, "the target path must not depend on L2");
        assert_eq!(ctx.l2.get(), L2Flags::none(), "flags must be restored");
    }

    #[test]
    fn failed_l2_retry_returns_the_l1_error_and_restores_flags() {
        // An undeclared identifier: both L1 and the L2 retry fail, so the
        // caller must see the L1 error and the flags must be back to none.
        let src = "nope[nope2]";
        let (out, flags) = resolve_expr(src, &[]);
        let err = out.expect_err("both tiers must fail");
        assert!(err.contains("nope"), "{err}");
        assert_eq!(flags, L2Flags::none(), "flags must be restored on failure");
    }

    #[test]
    fn default_flags_are_off() {
        let f = L2Flags::default();
        assert_eq!(f, L2Flags::none());
        assert!(!f.json_object_value);
        assert!(!f.json_dynamic_key);
        assert!(!f.json_assign_root);
    }

    #[test]
    fn all_flags_are_on() {
        let f = L2Flags::all();
        assert!(f.json_object_value && f.json_dynamic_key && f.json_assign_root);
    }

    #[test]
    fn defer_ctx_enables_l2_only() {
        let d = DeferCtx::default();
        assert!(d.l2_enabled, "L2 is the P1 deliverable — on by default");
    }
}
