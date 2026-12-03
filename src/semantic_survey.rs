//! semantic_survey.rs — corpus syntax survey (semantic verification S0).
//!
//! Static census over the translator's own oxc (0.149) frontend, answering
//! "which language elements does the corpus actually exercise?" so that the
//! semantic verification scope (expressions + builtins; statements are
//! covered by compilation under fail-closed) can be DEFINED instead of
//! guessed. See the workspace doc《js2rust 语义验证方案 v3》§ S0 and the
//! verdict record in the roadmap plan (PLAN_next_steps.md, private corpus repo).
//!
//! What is counted (three families, mirroring the translator's taxonomy):
//! 1. `expressions` — oxc expression variants (`exp:<Kind>`) plus finer
//!    operator maps: binary (incl. bitwise), logical (short-circuit),
//!    unary, update (pre/post), assignment (incl. logical assignments).
//! 2. calls/builtins — identifier calls (bare `parseInt`, host fns) and
//!    static-path calls (`Math.round`), property-name calls on unknown
//!    receivers (`.map`, `.includes`), plus `new:X` constructors and
//!    non-call property reads.
//! 3. `interweave` — statement × expression timing/ordering points that are
//!    explicitly part of the verification scope per the v3 plan: hoisting
//!    surface (`var` declarations, function declarations), closures,
//!    for-of/for-in iteration, try/catch/finally, getters/setters, optional
//!    chains, spread, tagged templates, sequence expressions.
//!
//! Every key carries per-file origins, so the report can be re-projected
//! under any exclusion set (the active verdict excludes `js/realname.js`
//! until the corpus remediation item §11 problem 1/2 lands, private corpus repo). Use
//! [`SurveyReport::projection`] / [`diff_exclusions`] for the two views.
//!
//! The module is intentionally KB-free: it never reads js2rust.toml, so the
//! census stays a pure function of the corpus files passed in.

use std::collections::BTreeMap;

use oxc::allocator::Allocator;
use oxc::ast::ast::*;
use oxc::ast_visit::{Visit, walk};
use oxc::parser::Parser;
use oxc::span::SourceType;

use interweave_keys as iw;

// ---------------------------------------------------------------------------
// Report types
// ---------------------------------------------------------------------------

/// One counted key: total count plus per-file origins.
#[derive(Debug, Clone, Default)]
pub struct Counted {
    pub count: u64,
    /// rel corpus path -> occurrences in that file.
    pub origins: BTreeMap<String, u64>,
}

impl Counted {
    fn bump(&mut self, file: &str) {
        self.count += 1;
        *self.origins.entry(file.to_string()).or_insert(0) += 1;
    }
}

/// The survey report. All maps are key-ordered; keys are stable identifiers
/// (not display strings) so golden pins survive formatting churn.
#[derive(Debug, Clone, Default)]
pub struct SurveyReport {
    /// Expression variants, keyed `exp:<Variant>` (e.g. `exp:ChainExpression`).
    pub expressions: BTreeMap<String, Counted>,
    /// Binary operators, plain symbol (`+`, `==`, `&`, `<<`, ...).
    pub binary_ops: BTreeMap<String, Counted>,
    /// Logical operators `&&` / `||` / `??` (short-circuit family).
    pub logical_ops: BTreeMap<String, Counted>,
    /// Unary operators `!` / `-` / `~` / `+` / `typeof` / `void` / `delete`.
    pub unary_ops: BTreeMap<String, Counted>,
    /// Update `++`/`--` with pre/post folded into the symbol (`++x`, `x++`).
    pub update_ops: BTreeMap<String, Counted>,
    /// Assignment operator family (`=`, `+=`, logical assignments `&&=` ...).
    pub assign_ops: BTreeMap<String, Counted>,
    /// Calls whose callee is an identifier path: bare identifiers
    /// (`parseInt`, `save`) keyed as-is; static builtins keyed `Math.round`.
    pub calls: BTreeMap<String, Counted>,
    /// Property-name calls on non-identifier receivers, keyed by method
    /// name (`.map` -> `map`), including computed-call marker `<computed>`.
    pub method_calls: BTreeMap<String, Counted>,
    /// `new X(...)`, keyed `new:X`.
    pub news: BTreeMap<String, Counted>,
    /// Non-call property reads, keyed by property name (`length`, ...).
    pub prop_reads: BTreeMap<String, Counted>,
    /// Interweave/timing keys (`hoist:var_decl`, `iter:for_of`, ...).
    pub interweave: BTreeMap<String, Counted>,
}

impl SurveyReport {
    /// Files actually surveyed (any parsed file that contributed a count).
    pub fn files(&self) -> BTreeMap<String, u64> {
        let mut files = BTreeMap::new();
        for m in self.maps() {
            for c in m.values() {
                for (f, n) in &c.origins {
                    *files.entry(f.clone()).or_insert(0) += n;
                }
            }
        }
        files
    }

    fn maps(&self) -> [&BTreeMap<String, Counted>; 9] {
        [
            &self.expressions,
            &self.binary_ops,
            &self.logical_ops,
            &self.unary_ops,
            &self.update_ops,
            &self.assign_ops,
            &self.calls,
            &self.method_calls,
            &self.interweave,
        ]
    }

    fn maps_for_diff(&self) -> [&BTreeMap<String, Counted>; 11] {
        [
            &self.expressions,
            &self.binary_ops,
            &self.logical_ops,
            &self.unary_ops,
            &self.update_ops,
            &self.assign_ops,
            &self.calls,
            &self.method_calls,
            &self.news,
            &self.prop_reads,
            &self.interweave,
        ]
    }

    /// Re-project onto a smaller corpus: keep only files accepted by `keep`.
    pub fn projection(&self, keep: &dyn Fn(&str) -> bool) -> SurveyReport {
        let mut out = SurveyReport::default();
        let proj = |src: &BTreeMap<String, Counted>, dst: &mut BTreeMap<String, Counted>| {
            for (k, c) in src {
                let mut pc = Counted::default();
                for (f, n) in &c.origins {
                    if keep(f) {
                        pc.count += n;
                        pc.origins.insert(f.clone(), *n);
                    }
                }
                if pc.count > 0 {
                    dst.insert(k.clone(), pc);
                }
            }
        };
        proj(&self.expressions, &mut out.expressions);
        proj(&self.binary_ops, &mut out.binary_ops);
        proj(&self.logical_ops, &mut out.logical_ops);
        proj(&self.unary_ops, &mut out.unary_ops);
        proj(&self.update_ops, &mut out.update_ops);
        proj(&self.assign_ops, &mut out.assign_ops);
        proj(&self.calls, &mut out.calls);
        proj(&self.method_calls, &mut out.method_calls);
        proj(&self.news, &mut out.news);
        proj(&self.prop_reads, &mut out.prop_reads);
        proj(&self.interweave, &mut out.interweave);
        out
    }
}

/// The stable interweave key namespace (statement × expression timing).
pub mod interweave_keys {
    pub const VAR_DECL: &str = "hoist:var_decl";
    pub const FN_DECL: &str = "hoist:fn_decl";
    pub const CLOSURE_FN_EXPR: &str = "closure:fn_expr";
    pub const CLOSURE_ARROW: &str = "closure:arrow";
    pub const FOR_OF: &str = "iter:for_of";
    pub const FOR_IN: &str = "iter:for_in";
    pub const TRY_CATCH: &str = "eval:try_catch";
    pub const FINALLY: &str = "eval:finally";
    pub const LABELED: &str = "eval:labeled_stmt";
    pub const GETTER: &str = "eval:object_getter";
    pub const SETTER: &str = "eval:object_setter";
    pub const OBJ_METHOD: &str = "eval:object_method";
    pub const OPTIONAL_CHAIN_CALL: &str = "chain:optional_call";
    pub const OPTIONAL_CHAIN_READ: &str = "chain:optional_read";
    pub const SPREAD_ELEM: &str = "eval:spread_element";
    pub const SEQ_EXPR: &str = "eval:sequence_expr";
    pub const TAGGED_TEMPLATE: &str = "eval:tagged_template";
    pub const COMPUTED_MEMBER: &str = "eval:computed_member";
    pub const TEMPLATE_EXPR: &str = "eval:template_expr";
    pub const PAREN_EXPR: &str = "eval:paren_expr";
    pub const REGEX_LITERAL: &str = "value:regex_literal";
    pub const AWAIT_EXPR: &str = "eval:await_expr";
}

// ---------------------------------------------------------------------------
// Census visitor
// ---------------------------------------------------------------------------

struct Census<'f> {
    file: &'f str,
    rep: SurveyReport,
}

impl<'a, 'f> Visit<'a> for Census<'f> {
    fn visit_expression(&mut self, it: &Expression<'a>) {
        let kind = match it {
            Expression::BooleanLiteral(_)
            | Expression::NullLiteral(_)
            | Expression::NumericLiteral(_)
            | Expression::BigIntLiteral(_)
            | Expression::StringLiteral(_) => "exp:Literal",
            Expression::TemplateLiteral(_) => "exp:TemplateLiteral",
            Expression::RegExpLiteral(_) => "exp:RegExpLiteral",
            Expression::Identifier(_) => "exp:Identifier",
            Expression::Super(_) => "exp:Super",
            Expression::ArrayExpression(_) => "exp:ArrayExpression",
            Expression::ArrowFunctionExpression(_) => "exp:ArrowFunction",
            Expression::AssignmentExpression(_) => "exp:Assignment",
            Expression::AwaitExpression(_) => "exp:Await",
            Expression::BinaryExpression(_) => "exp:Binary",
            Expression::CallExpression(_) => "exp:Call",
            Expression::ChainExpression(_) => "exp:Chain",
            Expression::ClassExpression(_) => "exp:Class",
            Expression::ConditionalExpression(_) => "exp:Conditional",
            Expression::FunctionExpression(_) => "exp:FunctionExpr",
            Expression::ImportExpression(_) => "exp:Import",
            Expression::LogicalExpression(_) => "exp:Logical",
            Expression::NewExpression(_) => "exp:New",
            Expression::ObjectExpression(_) => "exp:ObjectLiteral",
            Expression::ParenthesizedExpression(_) => "exp:Paren",
            Expression::SequenceExpression(_) => "exp:Sequence",
            Expression::TaggedTemplateExpression(_) => "exp:TaggedTemplate",
            Expression::ThisExpression(_) => "exp:This",
            Expression::UnaryExpression(_) => "exp:Unary",
            Expression::UpdateExpression(_) => "exp:Update",
            Expression::PrivateInExpression(_) => "exp:PrivateIn",
            Expression::ComputedMemberExpression(_) => "exp:ComputedMember",
            Expression::StaticMemberExpression(_) => "exp:StaticMember",
            Expression::YieldExpression(_) => "exp:Yield",
            // TS variants only exist in the AST for TS sources; this is a JS
            // corpus, so they cannot occur — kept as one bucket instead of a
            // wildcard so a future Expression variant addition stays loud.
            _ => "exp:TS",
        };
        self.rep
            .expressions
            .entry(kind.to_string())
            .or_default()
            .bump(self.file);
        match it {
            Expression::ArrowFunctionExpression(_) => {
                self.rep
                    .interweave
                    .entry(iw::CLOSURE_ARROW.to_string())
                    .or_default()
                    .bump(self.file);
            }
            Expression::FunctionExpression(_) => {
                self.rep
                    .interweave
                    .entry(iw::CLOSURE_FN_EXPR.to_string())
                    .or_default()
                    .bump(self.file);
            }
            Expression::SequenceExpression(_) => {
                self.rep
                    .interweave
                    .entry(iw::SEQ_EXPR.to_string())
                    .or_default()
                    .bump(self.file);
            }
            Expression::TaggedTemplateExpression(_) => {
                self.rep
                    .interweave
                    .entry(iw::TAGGED_TEMPLATE.to_string())
                    .or_default()
                    .bump(self.file);
            }
            Expression::ParenthesizedExpression(_) => {
                self.rep
                    .interweave
                    .entry(iw::PAREN_EXPR.to_string())
                    .or_default()
                    .bump(self.file);
            }
            Expression::RegExpLiteral(_) => {
                self.rep
                    .interweave
                    .entry(iw::REGEX_LITERAL.to_string())
                    .or_default()
                    .bump(self.file);
            }
            Expression::AwaitExpression(_) => {
                self.rep
                    .interweave
                    .entry(iw::AWAIT_EXPR.to_string())
                    .or_default()
                    .bump(self.file);
            }
            Expression::TemplateLiteral(t) if !t.expressions.is_empty() => {
                self.rep
                    .interweave
                    .entry(iw::TEMPLATE_EXPR.to_string())
                    .or_default()
                    .bump(self.file);
            }
            _ => {}
        }
        walk::walk_expression(self, it);
    }

    fn visit_binary_expression(&mut self, it: &BinaryExpression<'a>) {
        let op = op_str::binary(it.operator);
        self.rep
            .binary_ops
            .entry(op.to_string())
            .or_default()
            .bump(self.file);
        walk::walk_binary_expression(self, it);
    }

    fn visit_logical_expression(&mut self, it: &LogicalExpression<'a>) {
        let op = op_str::logical(it.operator);
        self.rep
            .logical_ops
            .entry(op.to_string())
            .or_default()
            .bump(self.file);
        walk::walk_logical_expression(self, it);
    }

    fn visit_unary_expression(&mut self, it: &UnaryExpression<'a>) {
        let op = op_str::unary(it.operator);
        self.rep
            .unary_ops
            .entry(op.to_string())
            .or_default()
            .bump(self.file);
        walk::walk_unary_expression(self, it);
    }

    fn visit_update_expression(&mut self, it: &UpdateExpression<'a>) {
        let op = op_str::update(it.operator, it.prefix);
        self.rep
            .update_ops
            .entry(op.to_string())
            .or_default()
            .bump(self.file);
        walk::walk_update_expression(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        let op = op_str::assign(it.operator);
        self.rep
            .assign_ops
            .entry(op.to_string())
            .or_default()
            .bump(self.file);
        walk::walk_assignment_expression(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if it.optional {
            self.rep
                .interweave
                .entry(iw::OPTIONAL_CHAIN_CALL.to_string())
                .or_default()
                .bump(self.file);
        }
        match &it.callee {
            Expression::Identifier(id) => {
                self.rep
                    .calls
                    .entry(id.name.to_string())
                    .or_default()
                    .bump(self.file);
            }
            Expression::StaticMemberExpression(m) => {
                if let Expression::Identifier(obj) = &m.object {
                    let key = format!("{}.{}", obj.name, m.property.name);
                    self.rep.calls.entry(key).or_default().bump(self.file);
                } else {
                    self.rep
                        .method_calls
                        .entry(m.property.name.to_string())
                        .or_default()
                        .bump(self.file);
                }
            }
            Expression::ComputedMemberExpression(_) => {
                self.rep
                    .method_calls
                    .entry("<computed>".to_string())
                    .or_default()
                    .bump(self.file);
            }
            _ => {}
        }
        if it
            .arguments
            .iter()
            .any(|arg| matches!(arg, Argument::SpreadElement(_)))
        {
            self.rep
                .interweave
                .entry(iw::SPREAD_ELEM.to_string())
                .or_default()
                .bump(self.file);
        }
        walk::walk_call_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        match &it.callee {
            Expression::Identifier(id) => {
                let key = format!("new:{}", id.name);
                self.rep.news.entry(key).or_default().bump(self.file);
            }
            Expression::StaticMemberExpression(m) => {
                if let Expression::Identifier(obj) = &m.object {
                    let key = format!("new:{}.{}", obj.name, m.property.name);
                    self.rep.news.entry(key).or_default().bump(self.file);
                }
            }
            _ => {}
        }
        walk::walk_new_expression(self, it);
    }

    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        self.rep
            .prop_reads
            .entry(it.property.name.to_string())
            .or_default()
            .bump(self.file);
        if it.optional {
            self.rep
                .interweave
                .entry(iw::OPTIONAL_CHAIN_READ.to_string())
                .or_default()
                .bump(self.file);
        }
        walk::walk_static_member_expression(self, it);
    }

    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
        self.rep
            .interweave
            .entry(iw::COMPUTED_MEMBER.to_string())
            .or_default()
            .bump(self.file);
        walk::walk_computed_member_expression(self, it);
    }

    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        if it.kind.is_var() {
            self.rep
                .interweave
                .entry(iw::VAR_DECL.to_string())
                .or_default()
                .bump(self.file);
        }
        walk::walk_variable_declaration(self, it);
    }

    fn visit_declaration(&mut self, it: &Declaration<'a>) {
        if let Declaration::FunctionDeclaration(_) = it {
            self.rep
                .interweave
                .entry(iw::FN_DECL.to_string())
                .or_default()
                .bump(self.file);
        }
        walk::walk_declaration(self, it);
    }

    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
        self.rep
            .interweave
            .entry(iw::FOR_OF.to_string())
            .or_default()
            .bump(self.file);
        walk::walk_for_of_statement(self, it);
    }

    fn visit_for_in_statement(&mut self, it: &ForInStatement<'a>) {
        self.rep
            .interweave
            .entry(iw::FOR_IN.to_string())
            .or_default()
            .bump(self.file);
        walk::walk_for_in_statement(self, it);
    }

    fn visit_try_statement(&mut self, it: &TryStatement<'a>) {
        self.rep
            .interweave
            .entry(iw::TRY_CATCH.to_string())
            .or_default()
            .bump(self.file);
        if it.finalizer.is_some() {
            self.rep
                .interweave
                .entry(iw::FINALLY.to_string())
                .or_default()
                .bump(self.file);
        }
        walk::walk_try_statement(self, it);
    }

    fn visit_labeled_statement(&mut self, it: &LabeledStatement<'a>) {
        self.rep
            .interweave
            .entry(iw::LABELED.to_string())
            .or_default()
            .bump(self.file);
        walk::walk_labeled_statement(self, it);
    }

    fn visit_object_property(&mut self, it: &ObjectProperty<'a>) {
        match it.kind {
            PropertyKind::Get => {
                self.rep
                    .interweave
                    .entry(iw::GETTER.to_string())
                    .or_default()
                    .bump(self.file);
            }
            PropertyKind::Set => {
                self.rep
                    .interweave
                    .entry(iw::SETTER.to_string())
                    .or_default()
                    .bump(self.file);
            }
            PropertyKind::Init => {}
        }
        walk::walk_object_property(self, it);
    }

    fn visit_method_definition(&mut self, it: &MethodDefinition<'a>) {
        if matches!(it.kind, MethodDefinitionKind::Method) {
            self.rep
                .interweave
                .entry(iw::OBJ_METHOD.to_string())
                .or_default()
                .bump(self.file);
        }
        walk::walk_method_definition(self, it);
    }

    fn visit_array_expression(&mut self, it: &ArrayExpression<'a>) {
        if it
            .elements
            .iter()
            .any(|el| matches!(el, ArrayExpressionElement::SpreadElement(_)))
        {
            self.rep
                .interweave
                .entry(iw::SPREAD_ELEM.to_string())
                .or_default()
                .bump(self.file);
        }
        walk::walk_array_expression(self, it);
    }
}

// ---------------------------------------------------------------------------
// Operator naming (stable symbol strings; variant names match oxc 0.149)
// ---------------------------------------------------------------------------

mod op_str {
    use oxc::ast::ast::*;

    pub fn binary(op: BinaryOperator) -> &'static str {
        match op {
            BinaryOperator::Addition => "+",
            BinaryOperator::Subtraction => "-",
            BinaryOperator::Multiplication => "*",
            BinaryOperator::Division => "/",
            BinaryOperator::Remainder => "%",
            BinaryOperator::Exponential => "**",
            BinaryOperator::StrictEquality => "===",
            BinaryOperator::StrictInequality => "!==",
            BinaryOperator::Equality => "==",
            BinaryOperator::Inequality => "!=",
            BinaryOperator::LessThan => "<",
            BinaryOperator::LessEqualThan => "<=",
            BinaryOperator::GreaterThan => ">",
            BinaryOperator::GreaterEqualThan => ">=",
            BinaryOperator::BitwiseAnd => "&",
            BinaryOperator::BitwiseOR => "|",
            BinaryOperator::BitwiseXOR => "^",
            BinaryOperator::ShiftLeft => "<<",
            BinaryOperator::ShiftRight => ">>",
            BinaryOperator::ShiftRightZeroFill => ">>>",
            BinaryOperator::In => "in",
            BinaryOperator::Instanceof => "instanceof",
        }
    }

    pub fn logical(op: LogicalOperator) -> &'static str {
        match op {
            LogicalOperator::And => "&&",
            LogicalOperator::Or => "||",
            LogicalOperator::Coalesce => "??",
        }
    }

    pub fn unary(op: UnaryOperator) -> &'static str {
        match op {
            UnaryOperator::UnaryNegation => "-",
            UnaryOperator::UnaryPlus => "+",
            UnaryOperator::LogicalNot => "!",
            UnaryOperator::BitwiseNot => "~",
            UnaryOperator::Typeof => "typeof",
            UnaryOperator::Void => "void",
            UnaryOperator::Delete => "delete",
        }
    }

    pub fn update(op: UpdateOperator, prefix: bool) -> &'static str {
        match (op, prefix) {
            (UpdateOperator::Increment, true) => "++x",
            (UpdateOperator::Increment, false) => "x++",
            (UpdateOperator::Decrement, true) => "--x",
            (UpdateOperator::Decrement, false) => "x--",
        }
    }

    pub fn assign(op: AssignmentOperator) -> &'static str {
        match op {
            AssignmentOperator::Assign => "=",
            AssignmentOperator::Addition => "+=",
            AssignmentOperator::Subtraction => "-=",
            AssignmentOperator::Multiplication => "*=",
            AssignmentOperator::Division => "/=",
            AssignmentOperator::Remainder => "%=",
            AssignmentOperator::Exponential => "**=",
            AssignmentOperator::ShiftLeft => "<<=",
            AssignmentOperator::ShiftRight => ">>=",
            AssignmentOperator::ShiftRightZeroFill => ">>>=",
            AssignmentOperator::BitwiseOR => "|=",
            AssignmentOperator::BitwiseXOR => "^=",
            AssignmentOperator::BitwiseAnd => "&=",
            AssignmentOperator::LogicalOr => "||=",
            AssignmentOperator::LogicalAnd => "&&=",
            AssignmentOperator::LogicalNullish => "??=",
        }
    }
}

// ---------------------------------------------------------------------------
// Survey entry + rendering + diff
// ---------------------------------------------------------------------------

/// Survey a set of corpus files. `files` is (rel_path, js source) pairs; a
/// parse failure is returned instead of silently dropping the file (the
/// census must never be quieter than the translator about broken input).
pub fn survey_files(files: &[(String, String)]) -> Result<SurveyReport, Vec<(String, String)>> {
    let mut rep = SurveyReport::default();
    let mut errors: Vec<(String, String)> = Vec::new();
    for (rel, src) in files {
        let allocator = Allocator::default();
        let source_type = SourceType::from_path(rel).unwrap_or_default();
        let ret = Parser::new(&allocator, src.as_str(), source_type).parse();
        if ret.fatal_error || !ret.diagnostics.is_empty() {
            let first = ret
                .diagnostics
                .iter()
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
                .join("; ");
            errors.push((rel.clone(), first));
            continue;
        }
        let mut census = Census {
            file: rel.as_str(),
            rep: std::mem::take(&mut rep),
        };
        oxc::ast_visit::Visit::visit_program(&mut census, &ret.program);
        rep = census.rep;
    }
    if errors.is_empty() {
        Ok(rep)
    } else {
        Err(errors)
    }
}

/// Render the report as markdown section sets keyed tables.
pub fn render_markdown(rep: &SurveyReport, heading: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let w = &mut out;

    let _ = writeln!(w, "## {heading}");
    let _ = writeln!(w);
    let _ = writeln!(
        w,
        "Surveyed source files: {} (parse failures are errors, never silent).",
        rep.files().len()
    );
    let _ = writeln!(w);

    let table = |w: &mut String, title: &str, m: &BTreeMap<String, Counted>| {
        let _ = writeln!(w, "### {title}");
        let _ = writeln!(w);
        if m.is_empty() {
            let _ = writeln!(w, "(none)");
            let _ = writeln!(w);
            return;
        }
        let _ = writeln!(w, "| key | count | distinct files |");
        let _ = writeln!(w, "|---|---:|---:|");
        for (k, c) in m {
            let _ = writeln!(w, "| `{k}` | {} | {} |", c.count, c.origins.len());
        }
        let _ = writeln!(w);
    };

    table(w, "表达式变体（exp:*）", &rep.expressions);
    table(w, "二元运算符（含位运算）", &rep.binary_ops);
    table(w, "逻辑运算符（短路族）", &rep.logical_ops);
    table(w, "一元运算符", &rep.unary_ops);
    table(w, "更新表达式（前/后缀分立）", &rep.update_ops);
    table(w, "赋值运算符（含逻辑赋值）", &rep.assign_ops);
    table(w, "调用（calls：裸标识符与 X.Y 静态形态）", &rep.calls);
    table(w, "属性名调用（method_calls）", &rep.method_calls);
    table(w, "new 构造（new:X）", &rep.news);
    table(w, "属性读取（prop_reads）", &rep.prop_reads);
    table(w, "交织点（interweave）", &rep.interweave);
    out
}

/// Keys whose counts shrink when projecting `full` down to files accepted
/// by `keep` — i.e. what the exclusion genuinely removes. Empty result
/// means the exclusion is verified-subset-neutral.
pub fn diff_exclusions(full: &SurveyReport, keep: &dyn Fn(&str) -> bool) -> BTreeMap<String, u64> {
    let mut dropped = BTreeMap::new();
    for m in full.maps_for_diff() {
        for (k, c) in m {
            let kept: u64 = c
                .origins
                .iter()
                .filter(|(f, _)| keep(f))
                .map(|(_, n)| *n)
                .sum();
            if c.count > kept {
                dropped.insert(k.clone(), c.count - kept);
            }
        }
    }
    dropped
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn census_counts_and_keys() {
        let src = r#"
import { graphql } from "lib";
var hoisted = 1;
const s = `x${1 + 2}y`;
async function main() {
  const out = await graphql(`m`);
  const arr = [1, 2, ...rest];
  for (const x of arr) {
    if (x ?? 0) { out.push(x); } else { let y = out?.push?.(0); y++; }
  }
  try { Math.round(1.5); } catch (e) { parseInt("3"); } finally { JSON.parse("{}"); }
  const o = { get a() { return 1; }, b() { return 2; }, set c(v) {} };
  out.map(v => v ** 2).filter(Boolean).forEach(function cb(x) { return x; });
  const tag = String.raw`a${1}`;
}
"#;
        let rep = survey_files(&[("routes/probe.js".to_string(), src.to_string())])
            .expect("probe parses");
        assert_eq!(rep.expressions.get("exp:Await").unwrap().count, 1);
        assert!(rep.expressions.get("exp:ArrowFunction").unwrap().count >= 1);
        // `x ?? 0` — one logical coalesce; `out?.push?.(0)` is an optional
        // chain, NOT a ?? operator, so it must not double-count here.
        assert_eq!(rep.logical_ops.get("??").unwrap().count, 1);
        assert_eq!(rep.binary_ops.get("**").unwrap().count, 1);
        assert_eq!(rep.calls.get("graphql").unwrap().count, 1);
        assert_eq!(rep.calls.get("Math.round").unwrap().count, 1);
        assert_eq!(rep.calls.get("parseInt").unwrap().count, 1);
        assert_eq!(rep.calls.get("JSON.parse").unwrap().count, 1);
        assert_eq!(
            rep.interweave
                .get(interweave_keys::TAGGED_TEMPLATE)
                .unwrap()
                .count,
            1,
            "String.raw`...` is a tagged template, not a CallExpression"
        );
        assert!(
            !rep.calls.contains_key("String.raw"),
            "tagged templates must not enter the calls map"
        );
        // Receiver taxonomy: `out.map(...)` — receiver is an Identifier, so
        // it lands in `calls` as "out.map"; chain layers whose receiver is a
        // prior call result land in `method_calls` by bare name.
        assert_eq!(rep.calls.get("out.map").unwrap().count, 1);
        assert_eq!(rep.method_calls.get("filter").unwrap().count, 1);
        assert_eq!(rep.method_calls.get("forEach").unwrap().count, 1);
        // Update-op keys are SYNTAX SHAPE symbols ("x++" = postfix on,
        // "++x" = prefix on a placeholder operand), not source-level names.
        assert_eq!(rep.update_ops.get("x++").unwrap().count, 1);
        assert_eq!(rep.update_ops.get("++x").map(|c| c.count).unwrap_or(0), 0);
        assert_eq!(
            rep.calls.get("out.push").unwrap().count,
            2,
            "`out.push(x)` and the optional-chain `out?.push?.(0)` share the callee `out.push`"
        );
        assert!(
            rep.interweave
                .contains_key(interweave_keys::OPTIONAL_CHAIN_CALL)
        );
        // One spread site (array literal), none in call args of this probe.
        assert_eq!(
            rep.interweave
                .get(interweave_keys::SPREAD_ELEM)
                .unwrap()
                .count,
            1
        );
        assert_eq!(
            rep.interweave.get(interweave_keys::VAR_DECL).unwrap().count,
            1
        );
        // Only `x${1+2}y` is a plain TemplateLiteral with interpolation;
        // ``String.raw`a${1}`` is a TaggedTemplateExpression whose quasi
        // never passes visit_expression (TAGGED_TEMPLATE covers it).
        assert_eq!(
            rep.interweave
                .get(interweave_keys::TEMPLATE_EXPR)
                .unwrap()
                .count,
            1
        );
        // projection + diff: keeping this very file drops nothing; keeping
        // nothing drops everything (single-file report).
        let dropped = diff_exclusions(&rep, &|f| f == "routes/probe.js");
        assert!(dropped.is_empty());
        let dropped = diff_exclusions(&rep, &|_| false);
        assert!(!dropped.is_empty());
    }

    #[test]
    fn parse_failure_is_an_error() {
        let err = survey_files(&[("routes/bad.js".to_string(), "function (".to_string())])
            .map(|_| ())
            .unwrap_err();
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].0, "routes/bad.js");
    }
}
