//! The typing visitor: what one corpus function body declares, reads, calls
//! and throws, plus the small structs the inventory stage consumes. Pure move
//! out of `sv_typing.rs` (Q1b-2); behaviour frozen.

use std::collections::BTreeMap;

use oxc::ast::ast::*;
use oxc::ast_visit::Visit;
use oxc::span::GetSpan;
use oxc::syntax::scope::ScopeFlags;

use super::jsdoc_text::{jsdoc_before, jsdoc_params, jsdoc_returns};
use crate::infer::typing;

/// Coarse expression classification for inventory purposes.
pub(crate) fn expr_kind(e: &Expression<'_>) -> &'static str {
    match e {
        Expression::NumericLiteral(_) => "number",
        Expression::StringLiteral(_) => "string",
        Expression::TemplateLiteral(_) => "template",
        Expression::BooleanLiteral(_) => "bool",
        Expression::NullLiteral(_) => "null",
        Expression::Identifier(_) => "ident",
        Expression::ArrayExpression(_) => "array",
        Expression::ObjectExpression(_) => "object",
        Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => "function",
        Expression::CallExpression(_) => "call",
        Expression::AwaitExpression(_) => "await",
        Expression::BinaryExpression(_) | Expression::LogicalExpression(_) => "binary",
        Expression::UnaryExpression(_) => "unary",
        Expression::ConditionalExpression(_) => "ternary",
        Expression::StaticMemberExpression(_) | Expression::ComputedMemberExpression(_) => "member",
        _ => "other",
    }
}

// ---------------------------------------------------------------------------
// Inventory visitor
// ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct FnInfo {
    pub(crate) file: String,
    pub(crate) name: String,
    pub(crate) line: usize,
    pub(crate) params: Vec<(String, Option<String>)>,
    pub(crate) jsdoc_returns: Option<String>,
    pub(crate) returns: usize,
    pub(crate) throws: usize,
    pub(crate) has_await: bool,
}

pub(crate) struct DynKey {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) object: String,
    pub(crate) key: String,
    /// Coarse shape of the key expression (`ident` / `call` / `member` / …).
    pub(crate) expr_kind: &'static str,
    /// Heuristic pre-classification (M2 refines with dataflow):
    /// `array_index_like` when the key identifier looks like a counter,
    /// `object_dynamic` otherwise.
    pub(crate) guess: &'static str,
}

pub(crate) struct ObjStatic {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) kind: &'static str, // values | entries
    pub(crate) arg: String,
}

pub(crate) struct ThrowSite {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) form: &'static str, // string | template | new | other
}

pub(crate) struct TypingVisitor<'a> {
    pub(crate) source: &'a str,
    pub(crate) file: &'a str,
    pub(crate) lines: typing::LineIndex,
    pub(crate) fn_stack: Vec<String>,
    /// Name of a `const X = function () {}` binding, consumed by the next
    /// `visit_function` so anonymous function expressions get a stable name.
    pub(crate) pending_name: Option<String>,
    pub(crate) functions: Vec<FnInfo>,
    pub(crate) dynamic_keys: Vec<DynKey>,
    pub(crate) object_statics: Vec<ObjStatic>,
    pub(crate) throws: Vec<ThrowSite>,
    pub(crate) calls: BTreeMap<String, usize>,
    pub(crate) static_keys: usize,
}

impl<'a> TypingVisitor<'a> {
    pub(crate) fn new(source: &'a str, file: &'a str) -> Self {
        Self {
            source,
            file,
            lines: typing::LineIndex::new(source),
            fn_stack: Vec::new(),
            pending_name: None,
            functions: Vec::new(),
            dynamic_keys: Vec::new(),
            object_statics: Vec::new(),
            throws: Vec::new(),
            calls: BTreeMap::new(),
            static_keys: 0,
        }
    }

    fn push_fn(&mut self, name: String, params: Vec<(String, Option<String>)>, start: u32) {
        let block = jsdoc_before(self.source, start);
        let doc_params = block.map(jsdoc_params).unwrap_or_default();
        let doc_ret = block.and_then(jsdoc_returns);
        let params = params
            .into_iter()
            .map(|(n, _)| {
                let ty = doc_params.get(&n).cloned();
                (n, ty)
            })
            .collect();
        self.functions.push(FnInfo {
            file: self.file.to_string(),
            name,
            line: self.lines.line_of(start),
            params,
            jsdoc_returns: doc_ret,
            returns: 0,
            throws: 0,
            has_await: false,
        });
    }

    fn bump_current(&mut self, f: impl FnOnce(&mut FnInfo)) {
        if let Some(info) = self.functions.last_mut() {
            f(info);
        }
    }
}

pub(crate) fn ident_name(e: &Expression<'_>) -> Option<String> {
    match e {
        Expression::Identifier(i) => Some(i.name.to_string()),
        Expression::StaticMemberExpression(m) => Some(m.property.name.to_string()),
        _ => None,
    }
}

impl<'a> Visit<'a> for TypingVisitor<'a> {
    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        // Every `Function` node pushes/pops so nested return/throw/await counts
        // stay attributed to the innermost fn. Declarations use their own id;
        // anonymous function expressions inherit the `const` name captured by
        // `visit_variable_declarator`.
        let name = match it.r#type {
            FunctionType::FunctionDeclaration => it
                .id
                .as_ref()
                .map(|i| i.name.to_string())
                .unwrap_or_else(|| "<anon>".into()),
            _ => it
                .id
                .as_ref()
                .map(|i| i.name.to_string())
                .or_else(|| self.pending_name.take())
                .unwrap_or_else(|| "<anon>".into()),
        };
        self.pending_name = None;
        let params: Vec<(String, Option<String>)> = it
            .params
            .items
            .iter()
            .filter_map(|p| {
                p.pattern
                    .get_identifier_name()
                    .map(|n| (n.to_string(), None))
            })
            .collect();
        self.push_fn(name.clone(), params, it.span.start);
        self.bump_current(|f| f.has_await = f.has_await || it.r#async);
        self.fn_stack.push(name);
        oxc::ast_visit::walk::walk_function(self, it, flags);
        self.fn_stack.pop();
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        // `const f = () => {}` is an ArrowFunctionExpression (not a `Function`
        // node) → named entry pushed here. `const f = function () {}` is left
        // to `visit_function`, which picks the name up via `pending_name`.
        let mut pushed_arrow = false;
        if let Some(init) = &it.init {
            match init {
                Expression::ArrowFunctionExpression(a) => {
                    if let Some(name) = it.id.get_identifier_name() {
                        let params = a
                            .params
                            .items
                            .iter()
                            .filter_map(|p| {
                                p.pattern
                                    .get_identifier_name()
                                    .map(|n| (n.to_string(), None))
                            })
                            .collect();
                        self.push_fn(name.to_string(), params, it.span.start);
                        self.bump_current(|f| f.has_await = f.has_await || a.r#async);
                        self.fn_stack.push(name.to_string());
                        pushed_arrow = true;
                    }
                }
                Expression::FunctionExpression(_) => {
                    if let Some(name) = it.id.get_identifier_name() {
                        self.pending_name = Some(name.to_string());
                    }
                }
                _ => {}
            }
        }
        oxc::ast_visit::walk::walk_variable_declarator(self, it);
        if pushed_arrow {
            self.fn_stack.pop();
        }
        self.pending_name = None;
    }

    fn visit_return_statement(&mut self, it: &ReturnStatement<'a>) {
        self.bump_current(|f| f.returns += 1);
        oxc::ast_visit::walk::walk_return_statement(self, it);
    }

    fn visit_throw_statement(&mut self, it: &ThrowStatement<'a>) {
        self.bump_current(|f| f.throws += 1);
        let form = match &it.argument {
            Expression::StringLiteral(_) => "string",
            Expression::TemplateLiteral(_) => "template",
            Expression::NewExpression(_) => "new",
            _ => "other",
        };
        self.throws.push(ThrowSite {
            file: self.file.to_string(),
            line: self.lines.line_of(it.span.start),
            form,
        });
        oxc::ast_visit::walk::walk_throw_statement(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        // Object.values / Object.entries sites.
        if let Expression::StaticMemberExpression(m) = &it.callee {
            if let Expression::Identifier(obj) = &m.object {
                if obj.name == "Object" {
                    let prop = m.property.name.as_str();
                    if prop == "values" || prop == "entries" {
                        let arg = it
                            .arguments
                            .first()
                            .and_then(|a| a.as_expression())
                            .map(|e| {
                                e.span()
                                    .source_text(self.source)
                                    .to_string()
                                    .replace(['\n', '\r'], " ")
                            })
                            .unwrap_or_default();
                        self.object_statics.push(ObjStatic {
                            file: self.file.to_string(),
                            line: self.lines.line_of(it.span.start),
                            kind: if prop == "values" {
                                "values"
                            } else {
                                "entries"
                            },
                            arg,
                        });
                    }
                }
            }
        }
        let callee = ident_name(&it.callee).unwrap_or_else(|| "<expr>".into());
        *self.calls.entry(callee).or_insert(0) += 1;
        oxc::ast_visit::walk::walk_call_expression(self, it);
    }

    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
        match &it.expression {
            Expression::StringLiteral(_) | Expression::NumericLiteral(_) => {
                self.static_keys += 1;
            }
            other => {
                let object = it.object.span().source_text(self.source).to_string();
                let key = other.span().source_text(self.source).to_string();
                let guess = if matches!(
                    key.as_str(),
                    "i" | "j" | "k" | "idx" | "index" | "n" | "pos"
                ) || key.ends_with("Index")
                    || key.ends_with("_i")
                {
                    "array_index_like"
                } else {
                    "object_dynamic"
                };
                self.dynamic_keys.push(DynKey {
                    file: self.file.to_string(),
                    line: self.lines.line_of(it.span.start),
                    object,
                    key,
                    expr_kind: expr_kind(other),
                    guess,
                });
            }
        }
        oxc::ast_visit::walk::walk_computed_member_expression(self, it);
    }

    fn visit_await_expression(&mut self, it: &AwaitExpression<'a>) {
        self.bump_current(|f| f.has_await = true);
        oxc::ast_visit::walk::walk_await_expression(self, it);
    }
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------
