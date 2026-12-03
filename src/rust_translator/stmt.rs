//! Statement translation: the route function body -> Rust statements.
//!
//! M1 covered statement forms:
//! - `const order = await load(code, fields)` -> typed projection deserialize
//! - `let x = <expr>` (str/num/bool locals)
//! - `if (cond) { ... } else if ... else { ... }`
//! - `return <route-constructing expr>`
//! - `await pushLog(code, "msg")` (expression statement)
//! - `await save(code, input)` (M1: static input only; otherwise unsupported)
//! - comments skipped (oxc drops them from the AST)
//!
//! The function must end with a return or fall back: if control flow may
//! reach the end (e.g. ends with if/else where both return), the translator
//! emits a final unreachable panic guard. If the JS body ends without a
//! trailing return, JS semantics = undefined -> we emit a runtime error
//! (matching the rquickjs behaviour of a Route built from undefined being
//! a JSON conversion error).

use oxc::ast::ast::*;
use oxc::span::GetSpan;

use super::env::{
    BlockRetCapture, Breakable, ConstLookupInfo, FnLookupInfo, RouteCtx, Scope, VarKind,
};
use super::error::TranslateError;
use super::expr::{rust_ident, translate_expr};
use super::jsvalue::{JsType, JsValue, rust_string_lit};
use super::line_of;

mod assign;
mod core;
mod decl;
mod definite_init;
mod loop_stmt;
mod misc;
mod program;
mod scan;
mod switch;

use self::assign::*;
pub(crate) use self::core::*;
use self::decl::*;
pub(crate) use self::decl::{alias_writeback_stmt, append_alias_writeback, try_merge_late_init};
pub(crate) use self::definite_init::bare_definite_inits;
pub(crate) use self::definite_init::dead_init_decls;
pub(crate) use self::definite_init::foldable_init_decls;

pub(crate) use self::loop_stmt::*;
pub(crate) use self::misc::*;
pub(crate) use self::program::*;
pub(crate) use self::scan::*;
pub(crate) use self::switch::switch_all_arms_single_return;
use self::switch::*;

/// N38: JS default parameter values for this file's functions — JS fn name ->
/// per-position `serde_json::Value` expression for a LITERAL default (None =
/// no default). A helper call site that omits trailing args must pass the
/// default rather than JSON null: the helper's unified binding pops its
/// params in REVERSE, so a single missing trailing arg would shift every
/// slot (`findLatestByKeyword(list, keywords, timeKey = "at")`).
pub(crate) fn scan_fn_defaults(
    program: &Program<'_>,
) -> std::collections::HashMap<String, Vec<Option<String>>> {
    use std::collections::HashMap;
    let mut out: HashMap<String, Vec<Option<String>>> = HashMap::new();
    let defaults = |params: &FormalParameters<'_>| -> Vec<Option<String>> {
        params
            .items
            .iter()
            .map(|p| p.initializer.as_ref().and_then(|i| default_value_json(i)))
            .collect()
    };
    for stmt in &program.body {
        match stmt {
            Statement::FunctionDeclaration(fd) => {
                if let Some(id) = &fd.id {
                    out.insert(id.name.to_string(), defaults(&fd.params));
                }
            }
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::FunctionDeclaration(fd) => {
                    if let Some(id) = &fd.id {
                        out.insert(id.name.to_string(), defaults(&fd.params));
                    }
                }
                Declaration::VariableDeclaration(vd) => {
                    for d in &vd.declarations {
                        if let (Some(name), Some(Expression::ArrowFunctionExpression(a))) =
                            (d.id.get_identifier_name(), d.init.as_ref())
                        {
                            out.insert(name.to_string(), defaults(&a.params));
                        }
                    }
                }
                _ => {}
            },
            Statement::VariableDeclaration(vd) => {
                for d in &vd.declarations {
                    if let (Some(name), Some(Expression::ArrowFunctionExpression(a))) =
                        (d.id.get_identifier_name(), d.init.as_ref())
                    {
                        out.insert(name.to_string(), defaults(&a.params));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// A DEFAULT-PARAM initializer as a `serde_json::Value` expression. Only
/// literal defaults are modelled; anything else (a computed default) leaves
/// the slot `None` — the call site then passes JSON null, exactly the old
/// contract.
fn default_value_json(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::StringLiteral(s) => Some(format!(
            "serde_json::Value::String({:?}.to_string())",
            s.value
        )),
        Expression::NumericLiteral(n) if n.value.fract() == 0.0 => {
            Some(format!("serde_json::Value::from({}i64)", n.value as i64))
        }
        Expression::NumericLiteral(n) => Some(format!("serde_json::Value::from({}f64)", n.value)),
        Expression::BooleanLiteral(b) => Some(format!("serde_json::Value::Bool({})", b.value)),
        Expression::NullLiteral(_) => Some("serde_json::Value::Null".to_string()),
        _ => None,
    }
}

/// Extract `const fields = \`...\`` at module top level.
pub(crate) fn find_fields_literal(program: &Program<'_>) -> Option<String> {
    for stmt in &program.body {
        if let Statement::VariableDeclaration(decl) = stmt {
            for d in &decl.declarations {
                if d.id.get_identifier_name().map(|n| n.as_str()) == Some("fields") {
                    if let Some(Expression::TemplateLiteral(tl)) = &d.init {
                        if tl.expressions.is_empty() {
                            let s: String =
                                tl.quasis.iter().map(|q| q.value.raw.as_str()).collect();
                            return Some(s);
                        }
                    }
                    if let Some(Expression::StringLiteral(lit)) = &d.init {
                        return Some(lit.value.to_string());
                    }
                }
            }
        }
        if let Statement::ExportDeclaration(exp) = stmt {
            if let Declaration::VariableDeclaration(decl) = &exp.declaration {
                for d in &decl.declarations {
                    if d.id.get_identifier_name().map(|n| n.as_str()) == Some("fields") {
                        if let Some(Expression::TemplateLiteral(tl)) = &d.init {
                            if tl.expressions.is_empty() {
                                let s: String =
                                    tl.quasis.iter().map(|q| q.value.raw.as_str()).collect();
                                return Some(s);
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

/// Extract the module-level constant a `pair_split` mapping inlines: a
/// `const <name> = {...}` whose name is one of the installed `literal_const`
/// values. Returns the JSON text of the literal, or None.
pub(crate) fn find_literal_const_text(program: &Program<'_>) -> Option<String> {
    let names = crate::host_table::literal_consts();
    if names.is_empty() {
        return None;
    }
    for stmt in &program.body {
        let decls: Vec<&VariableDeclarator<'_>> = match stmt {
            Statement::VariableDeclaration(decl) => decl.declarations.iter().collect(),
            Statement::ExportDeclaration(exp) => {
                if let Declaration::VariableDeclaration(decl) = &exp.declaration {
                    decl.declarations.iter().collect()
                } else {
                    vec![]
                }
            }
            _ => vec![],
        };
        for d in decls {
            let Some(dname) = d.id.get_identifier_name().map(|n| n.as_str().to_string()) else {
                continue;
            };
            if !names.contains(&dname.as_str()) {
                continue;
            }
            // Skip this declarator on failure — do NOT bail out of the whole
            // search. `const fieldMapping = {…}` sits after `const fields =
            // \`…\`` and other unrelated declarations; an early `?` here made
            // every later constant unreachable (routes/32订单修改.js).
            let Some(init) = d.init.as_ref() else {
                continue;
            };
            // Serialize the literal through the same JSON path the host arg
            // marshaller uses (static_json_literal) so the text is exactly
            // what the host call would receive.
            if let Ok(json) = super::expr::static_json_literal(init, &RouteCtx::new("", "", None)) {
                return Some(json);
            }
        }
    }
    None
}
